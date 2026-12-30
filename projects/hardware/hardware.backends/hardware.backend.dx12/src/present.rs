//! Windowed 2D presentation on the Direct3D 12 backend.
//!
//! This module owns only the Win32 window, DXGI flip-model swap chain, a
//! triangle-list 2D pipeline and texture residency.  Command translation
//! (`DrawList` / `UiRenderBatch` -> vertices and batches) stays in the
//! Sparkle renderer and converts pixels, UVs and colours into the neutral
//! [`PresentFrame2d`] contract below.  No third-party GPU stack is involved:
//! only system D3D12, DXGI, User32 and the inbox FXC compiler are used.

#![allow(unsafe_op_in_unsafe_fn)]

/// Configuration for opening a 2D window.
#[derive(Debug, Clone)]
pub struct PresentConfig2d {
    /// Window title.
    pub title: String,
    /// Initial client width in physical pixels.
    pub width: u32,
    /// Initial client height in physical pixels.
    pub height: u32,
    /// Show the window immediately.  Tests and capture hosts open it hidden.
    pub visible: bool,
}

/// One vertex of the 2D quad pipeline.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PresentVertex2d {
    /// Pixel-space position, origin top-left.
    pub position: [f32; 2],
    /// Normalised texture coordinates.
    pub uv: [f32; 2],
    /// Straight RGBA colour multiplied with the texture sample.
    pub color: [f32; 4],
}

/// A single-mip RGBA8 texture upload.
#[derive(Debug, Clone)]
pub struct TextureUpload2d {
    /// Caller-owned stable texture key.
    pub id: u64,
    /// Texture width in pixels.
    pub width: u32,
    /// Texture height in pixels.
    pub height: u32,
    /// Tightly packed RGBA8 rows (`width * height * 4` bytes).
    pub rgba: Vec<u8>,
}

/// One contiguous triangle-list draw with a single texture binding.
#[derive(Debug, Clone, Copy)]
pub struct Batch2d<'a> {
    /// Texture key previously supplied in [`PresentFrame2d::textures`];
    /// `None` binds an internal 1x1 white texture for solid-colour geometry.
    pub texture: Option<u64>,
    /// Triangle-list vertices in submission order (three per triangle).
    pub vertices: &'a [PresentVertex2d],
}

/// One complete presented frame.
#[derive(Debug, Clone)]
pub struct PresentFrame2d<'a> {
    /// Clear colour (straight RGBA in `0..=1`).
    pub clear: [f32; 4],
    /// Textures created or replaced before drawing.
    pub textures: Vec<TextureUpload2d>,
    /// Texture keys released before uploads are applied.
    pub released_textures: Vec<u64>,
    /// Draw batches in submission order; `None` selects the white texture.
    pub batches: Vec<Batch2d<'a>>,
}

/// Mouse button reported in [`WindowEvent2d`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton2d {
    /// Primary (left) button.
    Left,
    /// Secondary (right) button.
    Right,
    /// Middle button.
    Middle,
}

/// Platform-neutral window input event drained after [`Window2d::pump_messages`].
///
/// Virtual key codes are Win32 `VK_*` values; mapping them to engine keys
/// belongs to the Sparkle input adapter so this module stays input-model free.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WindowEvent2d {
    /// Keyboard key edge.
    Key {
        /// Win32 virtual-key code.
        virtual_key: u16,
        /// `true` for key down, `false` for key up.
        pressed: bool,
        /// Whether the key-down is an auto-repeat.
        repeat: bool,
    },
    /// Decoded Unicode character from `WM_CHAR` (control characters filtered).
    Text(char),
    /// Client-area pointer position in physical pixels.
    MouseMove {
        /// X in client pixels.
        x: f32,
        /// Y in client pixels.
        y: f32,
    },
    /// Mouse button edge with the pointer position at the time of the event.
    MouseButton {
        /// Which button changed.
        button: MouseButton2d,
        /// `true` for press, `false` for release.
        pressed: bool,
        /// X in client pixels.
        x: f32,
        /// Y in client pixels.
        y: f32,
    },
    /// Wheel delta in notches (positive away from the user).
    Wheel {
        /// Wheel delta in notches.
        delta: f32,
    },
    /// Window focus gained or lost.
    Focus {
        /// `true` when the window gained focus.
        focused: bool,
    },
    /// Pointer lock started or ended.
    ///
    /// While locked, mouse motion is reported as movement deltas from the
    /// client centre; the synthetic cursor position starts at the client
    /// centre (`x`, `y`) and accumulates motion so delta subtraction in the
    /// input adapter yields exact per-event movement.
    PointerGrab {
        /// `true` when the pointer became locked.
        grabbed: bool,
        /// Virtual cursor X in client pixels (centre when locking).
        x: f32,
        /// Virtual cursor Y in client pixels (centre when locking).
        y: f32,
    },
}

#[cfg(windows)]
mod imp {
    use std::cell::RefCell;
    use std::collections::{HashMap, VecDeque};
    use std::ffi::c_void;
    use std::mem::ManuallyDrop;
    use std::sync::atomic::{AtomicBool, Ordering};

    use hardware_scheduler::{Error as SchedulerError, Result};
    use windows::Win32::Foundation::{
        CloseHandle, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WAIT_OBJECT_0, WPARAM,
    };
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::{
        D3D_FEATURE_LEVEL_11_0, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
    };
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_BLEND_DESC, D3D12_BLEND_INV_SRC_ALPHA, D3D12_BLEND_ONE, D3D12_BLEND_OP_ADD,
        D3D12_BLEND_SRC_ALPHA, D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_QUEUE_DESC,
        D3D12_COMMAND_QUEUE_FLAG_NONE, D3D12_COMPARISON_FUNC_NEVER, D3D12_CPU_DESCRIPTOR_HANDLE,
        D3D12_CPU_PAGE_PROPERTY_UNKNOWN, D3D12_CULL_MODE_NONE, D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        D3D12_DEPTH_STENCIL_DESC, D3D12_DESCRIPTOR_HEAP_DESC, D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
        D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
        D3D12_DESCRIPTOR_HEAP_TYPE_RTV, D3D12_DESCRIPTOR_RANGE, D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        D3D12_FENCE_FLAG_NONE, D3D12_FILL_MODE_SOLID, D3D12_FILTER_MIN_MAG_MIP_LINEAR,
        D3D12_GPU_DESCRIPTOR_HANDLE, D3D12_GRAPHICS_PIPELINE_STATE_DESC, D3D12_HEAP_FLAG_NONE,
        D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_HEAP_TYPE_UPLOAD,
        D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA, D3D12_INPUT_ELEMENT_DESC, D3D12_INPUT_LAYOUT_DESC,
        D3D12_MEMORY_POOL_UNKNOWN, D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
        D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE, D3D12_RASTERIZER_DESC, D3D12_RESOURCE_BARRIER,
        D3D12_RESOURCE_BARRIER_0, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
        D3D12_RESOURCE_BARRIER_FLAG_NONE, D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST,
        D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATES,
        D3D12_RESOURCE_TRANSITION_BARRIER, D3D12_ROOT_CONSTANTS, D3D12_ROOT_DESCRIPTOR_TABLE,
        D3D12_ROOT_PARAMETER, D3D12_ROOT_PARAMETER_0, D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE, D3D12_ROOT_SIGNATURE_DESC,
        D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT, D3D_ROOT_SIGNATURE_VERSION_1,
        D3D12_SHADER_BYTECODE, D3D12_SHADER_RESOURCE_VIEW_DESC, D3D12_SRV_DIMENSION_TEXTURE2D,
        D3D12_STATIC_BORDER_COLOR_OPAQUE_WHITE, D3D12_STATIC_SAMPLER_DESC, D3D12_TEX2D_SRV,
        D3D12_TEXTURE_ADDRESS_MODE_CLAMP, D3D12_TEXTURE_COPY_LOCATION,
        D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        D3D12_VERTEX_BUFFER_VIEW, D3D12_VIEWPORT, D3D12CreateDevice, D3D12SerializeRootSignature,
        ID3D12CommandAllocator, ID3D12CommandList, ID3D12CommandQueue, ID3D12DescriptorHeap,
        ID3D12Device, ID3D12Fence, ID3D12GraphicsCommandList, ID3D12PipelineState, ID3D12Resource,
        ID3D12RootSignature,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_FORMAT_R32G32_FLOAT,
        DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory2, IDXGIFactory4, IDXGISwapChain1, IDXGISwapChain3,
        DXGI_CREATE_FACTORY_FLAGS, DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT, DXGI_SCALING_STRETCH,
        DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
    };
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject, INFINITE};
    use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
    use windows::Win32::UI::WindowsAndMessaging::{
        AdjustWindowRectEx, ClipCursor, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
        GetClientRect, IsWindowVisible, LoadCursorW, PeekMessageW, RegisterClassW, SetCursorPos, ShowCursor,
        ShowWindow, TranslateMessage, IDC_ARROW, MSG, PM_REMOVE, SW_HIDE, SW_SHOW, WINDOW_EX_STYLE,
        WINDOW_STYLE, WM_CHAR, WM_CLOSE, WM_DESTROY, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDOWN,
        WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_QUIT, WM_RBUTTONDOWN,
        WM_RBUTTONUP, WM_SETFOCUS, WM_SYSKEYDOWN, WM_SYSKEYUP, WNDCLASSW,
    };
    use windows::core::{s, Interface, PCSTR, PCWSTR};

    use super::{MouseButton2d, PresentConfig2d, PresentFrame2d, PresentVertex2d, WindowEvent2d};

    const FRAME_COUNT: usize = 2;
    const SRV_DESCRIPTOR_COUNT: u32 = 4096;
    const VERTEX_STRIDE: u32 = std::mem::size_of::<PresentVertex2d>() as u32;

    static WINDOW_CLOSED: AtomicBool = AtomicBool::new(false);

    fn present_err(message: impl Into<String>) -> SchedulerError {
        SchedulerError::Backend("dx12".into(), message.into())
    }

    fn dx_err(error: windows::core::Error) -> SchedulerError {
        SchedulerError::BackendHresult {
            backend: "dx12".into(),
            message: error.to_string(),
            hresult: error.code().0,
        }
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    #[derive(Default)]
    struct RawWindowState {
        events: VecDeque<WindowEvent2d>,
        pending_high_surrogate: Option<u16>,
        grab_requested: bool,
        cursor_grabbed: bool,
        virtual_x: f32,
        virtual_y: f32,
    }

    thread_local! {
        static WINDOW_STATES: RefCell<HashMap<isize, RawWindowState>> = RefCell::new(HashMap::new());
    }

    fn hwnd_key(hwnd: HWND) -> isize {
        hwnd.0 as isize
    }

    fn push_window_event(hwnd: HWND, event: WindowEvent2d) {
        WINDOW_STATES.with(|cell| {
            if let Some(state) = cell.borrow_mut().get_mut(&hwnd_key(hwnd)) {
                state.events.push_back(event);
            }
        });
    }

    fn low_word_signed(value: isize) -> i32 {
        (value & 0xFFFF) as u16 as i16 as i32
    }

    fn high_word_signed(value: isize) -> i32 {
        ((value >> 16) & 0xFFFF) as u16 as i16 as i32
    }

    fn mouse_position(lparam: LPARAM) -> (f32, f32) {
        (low_word_signed(lparam.0) as f32, high_word_signed(lparam.0) as f32)
    }

    fn client_center_metrics(hwnd: HWND) -> Option<((f32, f32), (POINT, RECT))> {
        let mut rect = RECT::default();
        unsafe { GetClientRect(hwnd, &mut rect).ok()? };
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width <= 0 || height <= 0 {
            return None;
        }
        let cx = width / 2;
        let cy = height / 2;
        let mut screen = POINT { x: cx, y: cy };
        if !unsafe { ClientToScreen(hwnd, &mut screen).as_bool() } {
            return None;
        }
        let clip = RECT {
            left: screen.x - cx,
            top: screen.y - cy,
            right: screen.x + (width - cx),
            bottom: screen.y + (height - cy),
        };
        Some(((cx as f32, cy as f32), (screen, clip)))
    }

    fn recenter_pointer(hwnd: HWND) {
        if let Some((_, (screen, clip))) = client_center_metrics(hwnd) {
            unsafe {
                let _ = ClipCursor(Some(&clip as *const RECT));
                let _ = SetCursorPos(screen.x, screen.y);
            }
        }
    }

    fn begin_pointer_grab(hwnd: HWND) {
        let Some(((cx, cy), (screen, clip))) = client_center_metrics(hwnd) else {
            return;
        };
        let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
        if visible {
            unsafe {
                let _ = ClipCursor(Some(&clip as *const RECT));
                let _ = SetCapture(hwnd);
                let _ = SetCursorPos(screen.x, screen.y);
            }
        }
        WINDOW_STATES.with(|cell| {
            if let Some(state) = cell.borrow_mut().get_mut(&hwnd_key(hwnd)) {
                if !state.cursor_grabbed {
                    state.cursor_grabbed = true;
                    state.virtual_x = cx;
                    state.virtual_y = cy;
                    state.events.push_back(WindowEvent2d::PointerGrab { grabbed: true, x: cx, y: cy });
                }
            }
        });
    }

    fn release_pointer_grab(hwnd: HWND) {
        unsafe {
            let _ = ClipCursor(None);
            let _ = ReleaseCapture();
        }
        WINDOW_STATES.with(|cell| {
            if let Some(state) = cell.borrow_mut().get_mut(&hwnd_key(hwnd)) {
                if state.cursor_grabbed {
                    state.cursor_grabbed = false;
                    state.events.push_back(WindowEvent2d::PointerGrab { grabbed: false, x: 0.0, y: 0.0 });
                }
            }
        });
    }

    fn push_text_char(hwnd: HWND, code_unit: u16) {
        let mut decoded = None;
        WINDOW_STATES.with(|cell| {
            let mut map = cell.borrow_mut();
            let Some(state) = map.get_mut(&hwnd_key(hwnd)) else {
                return;
            };
            if code_unit < 0x20 || code_unit == 0x7F {
                state.pending_high_surrogate = None;
                return;
            }
            if let Some(high) = state.pending_high_surrogate.take() {
                if (0xDC00..=0xDFFF).contains(&code_unit) {
                    let scalar = 0x1_0000u32
                        + (((high - 0xD800) as u32) << 10)
                        + (code_unit - 0xDC00) as u32;
                    decoded = char::from_u32(scalar);
                } else if (0xD800..=0xDBFF).contains(&code_unit) {
                    state.pending_high_surrogate = Some(code_unit);
                    return;
                } else {
                    decoded = char::from_u32(code_unit as u32);
                }
            } else if (0xD800..=0xDBFF).contains(&code_unit) {
                state.pending_high_surrogate = Some(code_unit);
                return;
            } else if (0xDC00..=0xDFFF).contains(&code_unit) {
                return;
            } else {
                decoded = char::from_u32(code_unit as u32);
            }
        });
        if let Some(ch) = decoded {
            push_window_event(hwnd, WindowEvent2d::Text(ch));
        }
    }

    unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            WM_CLOSE => {
                WINDOW_CLOSED.store(true, Ordering::SeqCst);
                LRESULT(0)
            }
            WM_DESTROY => {
                WINDOW_CLOSED.store(true, Ordering::SeqCst);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_QUIT => {
                WINDOW_CLOSED.store(true, Ordering::SeqCst);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                push_window_event(hwnd, WindowEvent2d::Key {
                    virtual_key: wparam.0 as u16,
                    pressed: true,
                    repeat: (lparam.0 & (1 << 30)) != 0,
                });
                LRESULT(0)
            }
            WM_KEYUP | WM_SYSKEYUP => {
                push_window_event(hwnd, WindowEvent2d::Key {
                    virtual_key: wparam.0 as u16,
                    pressed: false,
                    repeat: false,
                });
                LRESULT(0)
            }
            WM_CHAR => {
                push_text_char(hwnd, wparam.0 as u16);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let (x, y) = mouse_position(lparam);
                let grabbed_motion = client_center_metrics(hwnd).and_then(|((cx, cy), _)| {
                    let dx = x - cx;
                    let dy = y - cy;
                    if dx == 0.0 && dy == 0.0 {
                        return None;
                    }
                    WINDOW_STATES.with(|cell| {
                        let mut map = cell.borrow_mut();
                        let state = map.get_mut(&hwnd_key(hwnd))?;
                        if !state.cursor_grabbed {
                            return None;
                        }
                        state.virtual_x += dx;
                        state.virtual_y += dy;
                        Some((state.virtual_x, state.virtual_y))
                    })
                });
                if let Some((vx, vy)) = grabbed_motion {
                    if unsafe { IsWindowVisible(hwnd).as_bool() } {
                        recenter_pointer(hwnd);
                    }
                    push_window_event(hwnd, WindowEvent2d::MouseMove { x: vx, y: vy });
                } else if !WINDOW_STATES.with(|cell| {
                    cell.borrow().get(&hwnd_key(hwnd)).is_some_and(|state| state.cursor_grabbed)
                }) {
                    push_window_event(hwnd, WindowEvent2d::MouseMove { x, y });
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN | WM_MBUTTONUP => {
                let button = match msg {
                    WM_LBUTTONDOWN | WM_LBUTTONUP => MouseButton2d::Left,
                    WM_RBUTTONDOWN | WM_RBUTTONUP => MouseButton2d::Right,
                    _ => MouseButton2d::Middle,
                };
                let pressed = matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN);
                let (x, y) = mouse_position(lparam);
                push_window_event(hwnd, WindowEvent2d::MouseButton { button, pressed, x, y });
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = high_word_signed(wparam.0 as isize) as f32 / 120.0;
                push_window_event(hwnd, WindowEvent2d::Wheel { delta });
                LRESULT(0)
            }
            WM_SETFOCUS => {
                push_window_event(hwnd, WindowEvent2d::Focus { focused: true });
                let reacquire = WINDOW_STATES.with(|cell| {
                    cell.borrow()
                        .get(&hwnd_key(hwnd))
                        .is_some_and(|state| state.grab_requested && !state.cursor_grabbed)
                });
                if reacquire {
                    begin_pointer_grab(hwnd);
                }
                LRESULT(0)
            }
            WM_KILLFOCUS => {
                WINDOW_STATES.with(|cell| {
                    if let Some(state) = cell.borrow_mut().get_mut(&hwnd_key(hwnd)) {
                        state.pending_high_surrogate = None;
                    }
                });
                release_pointer_grab(hwnd);
                push_window_event(hwnd, WindowEvent2d::Focus { focused: false });
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    struct WindowState {
        hwnd: HWND,
        class_name: Vec<u16>,
        hinstance: HINSTANCE,
    }

    struct GpuTexture {
        _resource: ID3D12Resource,
        descriptor: u32,
    }

    /// A live window with a D3D12 flip-model swap chain.
    pub struct Window2d {
        window: WindowState,
        device: ID3D12Device,
        queue: ID3D12CommandQueue,
        swap: IDXGISwapChain3,
        allocator: ID3D12CommandAllocator,
        list: ID3D12GraphicsCommandList,
        fence: ID3D12Fence,
        fence_value: u64,
        fence_event: HANDLE,
        rtv_heap: ID3D12DescriptorHeap,
        rtv_handles: Vec<D3D12_CPU_DESCRIPTOR_HANDLE>,
        back_buffers: Vec<ID3D12Resource>,
        back_states: [D3D12_RESOURCE_STATES; FRAME_COUNT],
        srv_heap: ID3D12DescriptorHeap,
        srv_stride: u32,
        root: ID3D12RootSignature,
        pso: ID3D12PipelineState,
        width: u32,
        height: u32,
        textures: HashMap<u64, GpuTexture>,
        next_descriptor: u32,
        free_descriptors: Vec<u32>,
        white_descriptor: u32,
        white_ready: bool,
        frame_upload: Option<ID3D12Resource>,
        frame_upload_bytes: usize,
        closed: bool,
        cleaned_up: bool,
        cursor_hidden: bool,
        cursor_grabbed: bool,
    }

    impl Window2d {
        /// Opens a Win32 window and creates the D3D12 swap-chain presenter.
        pub fn new(config: &PresentConfig2d) -> Result<Self> {
            if config.width == 0 || config.height == 0 {
                return Err(present_err("window size must be non-zero"));
            }
            unsafe {
                WINDOW_CLOSED.store(false, Ordering::SeqCst);
                let title = wide(&config.title);
                let class_name = wide("SparkleDx12Window2d");
                let hinstance: HINSTANCE = GetModuleHandleW(None).map_err(dx_err)?.into();
                let wc = WNDCLASSW {
                    style: Default::default(),
                    lpfnWndProc: Some(wnd_proc),
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: hinstance,
                    hIcon: Default::default(),
                    hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                    hbrBackground: Default::default(),
                    lpszMenuName: PCWSTR::null(),
                    lpszClassName: PCWSTR(class_name.as_ptr()),
                };
                RegisterClassW(&wc);
                // Fixed-size overlapped window: caption + system menu + minimize box.
                let exstyle = WINDOW_EX_STYLE(0);
                let fixed_style = WINDOW_STYLE(0x00C0_0000 | 0x0008_0000 | 0x0002_0000);
                let mut client_rect = RECT {
                    left: 0,
                    top: 0,
                    right: config.width as i32,
                    bottom: config.height as i32,
                };
                AdjustWindowRectEx(&mut client_rect, fixed_style, false, exstyle).map_err(dx_err)?;
                let window_width = client_rect.right - client_rect.left;
                let window_height = client_rect.bottom - client_rect.top;
                let hwnd = CreateWindowExW(
                    exstyle,
                    PCWSTR(class_name.as_ptr()),
                    PCWSTR(title.as_ptr()),
                    fixed_style,
                    100,
                    100,
                    window_width,
                    window_height,
                    None,
                    None,
                    Some(hinstance),
                    None,
                )
                .map_err(dx_err)?;
                WINDOW_STATES.with(|cell| {
                    cell.borrow_mut().insert(hwnd_key(hwnd), RawWindowState::default());
                });
                if config.visible {
                    let _ = ShowWindow(hwnd, SW_SHOW);
                } else {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }

                let factory: IDXGIFactory4 =
                    CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(dx_err)?;
                let adapter = factory.EnumAdapters1(0).map_err(dx_err)?;
                let mut device: Option<ID3D12Device> = None;
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device).map_err(dx_err)?;
                let device = device.ok_or_else(|| present_err("D3D12CreateDevice returned null"))?;
                let queue: ID3D12CommandQueue = device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                        Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                        Priority: 0,
                        Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
                        NodeMask: 0,
                    })
                    .map_err(dx_err)?;

                let desc = DXGI_SWAP_CHAIN_DESC1 {
                    Width: config.width,
                    Height: config.height,
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    Stereo: false.into(),
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: FRAME_COUNT as u32,
                    Scaling: DXGI_SCALING_STRETCH,
                    SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                    AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                    Flags: 0,
                };
                let swap1: IDXGISwapChain1 = factory
                    .CreateSwapChainForHwnd(&queue, hwnd, &desc, None, None)
                    .map_err(dx_err)?;
                let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);
                let swap: IDXGISwapChain3 = swap1.cast().map_err(dx_err)?;

                let rtv_heap: ID3D12DescriptorHeap = device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                        NumDescriptors: FRAME_COUNT as u32,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                        NodeMask: 0,
                    })
                    .map_err(dx_err)?;
                let rtv_stride =
                    device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
                let rtv_base = rtv_heap.GetCPUDescriptorHandleForHeapStart();
                let mut rtv_handles = Vec::with_capacity(FRAME_COUNT);
                let mut back_buffers = Vec::with_capacity(FRAME_COUNT);
                for index in 0..FRAME_COUNT {
                    let buffer: ID3D12Resource =
                        swap.GetBuffer(index as u32).map_err(dx_err)?;
                    let handle = D3D12_CPU_DESCRIPTOR_HANDLE {
                        ptr: rtv_base.ptr + index * rtv_stride as usize,
                    };
                    device.CreateRenderTargetView(&buffer, None, handle);
                    rtv_handles.push(handle);
                    back_buffers.push(buffer);
                }

                let srv_heap: ID3D12DescriptorHeap = device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: SRV_DESCRIPTOR_COUNT,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
                    .map_err(dx_err)?;
                let srv_stride = device
                    .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);

                let (root, pso) = create_pipeline(&device)?;

                let allocator: ID3D12CommandAllocator = device
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                    .map_err(dx_err)?;
                let list: ID3D12GraphicsCommandList = device
                    .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
                    .map_err(dx_err)?;
                list.Close().map_err(dx_err)?;
                let fence: ID3D12Fence = device
                    .CreateFence(0, D3D12_FENCE_FLAG_NONE)
                    .map_err(dx_err)?;
                let fence_event =
                    CreateEventW(None, false, false, None).map_err(dx_err)?;

                Ok(Self {
                    window: WindowState { hwnd, class_name, hinstance },
                    device,
                    queue,
                    swap,
                    allocator,
                    list,
                    fence,
                    fence_value: 0,
                    fence_event,
                    rtv_heap,
                    rtv_handles,
                    back_buffers,
                    back_states: [D3D12_RESOURCE_STATE_COMMON; FRAME_COUNT],
                    srv_heap,
                    srv_stride,
                    root,
                    pso,
                    width: config.width,
                    height: config.height,
                    textures: HashMap::new(),
                    next_descriptor: 1,
                    free_descriptors: Vec::new(),
                    white_descriptor: 0,
                    white_ready: false,
                    frame_upload: None,
                    frame_upload_bytes: 0,
                    closed: false,
                    cleaned_up: false,
                    cursor_hidden: false,
                    cursor_grabbed: false,
                })
            }
        }

        /// Client size in physical pixels.
        pub fn size(&self) -> (u32, u32) {
            (self.width, self.height)
        }

        /// Current client rectangle size.
        pub fn client_size(&self) -> (u32, u32) {
            unsafe {
                let mut rect = RECT::default();
                if GetClientRect(self.window.hwnd, &mut rect).is_ok() {
                    let w = (rect.right - rect.left).max(0) as u32;
                    let h = (rect.bottom - rect.top).max(0) as u32;
                    if w > 0 && h > 0 {
                        return (w, h);
                    }
                }
            }
            (self.width, self.height)
        }

        /// Pump all pending Win32 messages.  Returns `false` once the window
        /// has been closed or a quit message was posted.
        pub fn pump_messages(&mut self) -> bool {
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT {
                        self.closed = true;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            if WINDOW_CLOSED.load(Ordering::SeqCst) {
                self.closed = true;
            }
            !self.closed
        }

        /// Drains input events collected by the window procedure since the
        /// previous call.
        pub fn take_events(&mut self) -> Vec<WindowEvent2d> {
            WINDOW_STATES.with(|cell| {
                cell.borrow_mut()
                    .get_mut(&hwnd_key(self.window.hwnd))
                    .map(|state| state.events.drain(..).collect())
                    .unwrap_or_default()
            })
        }

        /// Shows or hides the operating-system cursor for this window.
        pub fn set_cursor_visible(&mut self, visible: bool) {
            if visible == !self.cursor_hidden {
                return;
            }
            unsafe {
                let _ = ShowCursor(visible);
            }
            self.cursor_hidden = !visible;
        }

        /// Enables or releases pointer lock.
        ///
        /// While locked the cursor is clipped to and centred in the client
        /// area; mouse motion becomes accumulated relative movement.  Losing
        /// focus temporarily releases the OS capture and regains it on focus.
        pub fn set_cursor_grab(&mut self, grab: bool) {
            if grab == self.cursor_grabbed {
                return;
            }
            self.cursor_grabbed = grab;
            WINDOW_STATES.with(|cell| {
                if let Some(state) = cell.borrow_mut().get_mut(&hwnd_key(self.window.hwnd)) {
                    state.grab_requested = grab;
                }
            });
            if grab {
                begin_pointer_grab(self.window.hwnd);
            } else {
                release_pointer_grab(self.window.hwnd);
            }
        }

        /// Present one complete frame.
        pub fn present(&mut self, frame: &PresentFrame2d<'_>) -> Result<()> {
            if self.closed {
                return Ok(());
            }
            unsafe {
                let width = self.width.max(1);
                let height = self.height.max(1);
                let (client_w, client_h) = self.client_size();
                if client_w != width || client_h != height {
                    self.width = client_w;
                    self.height = client_h;
                }
                let width = self.width.max(1);
                let height = self.height.max(1);

                self.allocator.Reset().map_err(dx_err)?;
                self.list.Reset(&self.allocator, None).map_err(dx_err)?;

                // Upload/replace textures in submission order.
                if !self.white_ready {
                    let white = vec![255u8; 4];
                    self.upload_texture(0, 1, 1, &white, true)?;
                    self.white_ready = true;
                }
                for id in &frame.released_textures {
                    if *id == 0 {
                        continue;
                    }
                    if let Some(old) = self.textures.remove(id) {
                        self.free_descriptors.push(old.descriptor);
                    }
                }
                for upload in &frame.textures {
                    if upload.width == 0 || upload.height == 0 {
                        continue;
                    }
                    let expected = upload.width as usize * upload.height as usize * 4;
                    if upload.rgba.len() < expected {
                        return Err(present_err(format!(
                            "texture {} upload has {} bytes, expected {expected}",
                            upload.id,
                            upload.rgba.len()
                        )));
                    }
                    self.upload_texture(upload.id, upload.width, upload.height, &upload.rgba[..expected], true)?;
                }

                // Back buffer render target.
                let frame_index = self.swap.GetCurrentBackBufferIndex() as usize % FRAME_COUNT;
                let back_buffer = self.back_buffers[frame_index].clone();
                let before = self.back_states[frame_index];
                transition(&self.list, &back_buffer, before, D3D12_RESOURCE_STATE_RENDER_TARGET);
                self.back_states[frame_index] = D3D12_RESOURCE_STATE_RENDER_TARGET;
                let rtv = self.rtv_handles[frame_index];
                self.list.ClearRenderTargetView(
                    rtv,
                    &[
                        frame.clear[0].clamp(0.0, 1.0),
                        frame.clear[1].clamp(0.0, 1.0),
                        frame.clear[2].clamp(0.0, 1.0),
                        frame.clear[3].clamp(0.0, 1.0),
                    ],
                    None,
                );
                self.list.OMSetRenderTargets(1, Some(&rtv), false, None);
                let viewport = D3D12_VIEWPORT {
                    TopLeftX: 0.0,
                    TopLeftY: 0.0,
                    Width: width as f32,
                    Height: height as f32,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                };
                let scissor = RECT { left: 0, top: 0, right: width as i32, bottom: height as i32 };
                self.list.RSSetViewports(&[viewport]);
                self.list.RSSetScissorRects(&[scissor]);
                self.list.SetGraphicsRootSignature(&self.root);
                self.list.SetPipelineState(&self.pso);
                self.list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                let viewport_values = [width as f32, height as f32, 0.0f32, 0.0f32];
                self.list
                    .SetGraphicsRoot32BitConstants(0, 4, viewport_values.as_ptr().cast(), 0);
                let heaps = [Some(self.srv_heap.clone())];
                self.list.SetDescriptorHeaps(&heaps);

                // Upload all vertices for this frame in one buffer.
                let total_vertices: usize = frame.batches.iter().map(|batch| batch.vertices.len()).sum();
                if total_vertices > 0 {
                    let bytes = total_vertices * std::mem::size_of::<PresentVertex2d>();
                    let upload = self.upload_buffer(bytes.max(16))?;
                    let mut ptr = std::ptr::null_mut::<c_void>();
                    upload.Map(0, None, Some(&mut ptr)).map_err(dx_err)?;
                    let mut offset = 0usize;
                    for batch in &frame.batches {
                        if batch.vertices.is_empty() {
                            continue;
                        }
                        let src = batch.vertices.as_ptr().cast::<u8>();
                        let len = batch.vertices.len() * std::mem::size_of::<PresentVertex2d>();
                        std::ptr::copy_nonoverlapping(src, ptr.cast::<u8>().add(offset), len);
                        offset += len;
                    }
                    upload.Unmap(0, None);
                    self.frame_upload = Some(upload.clone());
                    self.frame_upload_bytes = bytes;

                    let mut vertex_offset = 0usize;
                    for batch in &frame.batches {
                        if batch.vertices.is_empty() {
                            continue;
                        }
                        let descriptor = match batch.texture {
                            Some(id) => match self.textures.get(&id) {
                                Some(texture) => texture.descriptor,
                                None => return Err(present_err(format!("texture {id} was not uploaded"))),
                            },
                            None => self.white_descriptor,
                        };
                        let gpu: D3D12_GPU_DESCRIPTOR_HANDLE = self.srv_heap.GetGPUDescriptorHandleForHeapStart();
                        let gpu = D3D12_GPU_DESCRIPTOR_HANDLE {
                            ptr: gpu.ptr + descriptor as u64 * self.srv_stride as u64,
                        };
                        let vbv = D3D12_VERTEX_BUFFER_VIEW {
                            BufferLocation: upload.GetGPUVirtualAddress() + vertex_offset as u64,
                            SizeInBytes: (batch.vertices.len() * std::mem::size_of::<PresentVertex2d>()) as u32,
                            StrideInBytes: VERTEX_STRIDE,
                        };
                        self.list.IASetVertexBuffers(0, Some(&[vbv]));
                        self.list.SetGraphicsRootDescriptorTable(1, gpu);
                        self.list.DrawInstanced(batch.vertices.len() as u32, 1, 0, 0);
                        vertex_offset += batch.vertices.len() * std::mem::size_of::<PresentVertex2d>();
                    }
                }

                transition(
                    &self.list,
                    &back_buffer,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    D3D12_RESOURCE_STATE_PRESENT,
                );
                self.back_states[frame_index] = D3D12_RESOURCE_STATE_PRESENT;
                let _ = &self.rtv_heap;
                self.list.Close().map_err(dx_err)?;
                let lists: [Option<ID3D12CommandList>; 1] =
                    [Some(self.list.cast().map_err(dx_err)?)];
                self.queue.ExecuteCommandLists(&lists);
                let present_result = self.swap.Present(1, DXGI_PRESENT(0));
                self.signal_and_wait()?;
                if let Err(error) = present_result.ok() {
                    return Err(dx_err(error));
                }
                Ok(())
            }
        }

        unsafe fn upload_buffer(&self, bytes: usize) -> Result<ID3D12Resource> {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_UPLOAD,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
                MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
                CreationNodeMask: 0,
                VisibleNodeMask: 0,
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Alignment: 0,
                Width: bytes as u64,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_NONE,
            };
            let mut resource: Option<ID3D12Resource> = None;
            self.device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut resource,
                )
                .map_err(dx_err)?;
            resource.ok_or_else(|| present_err("CreateCommittedResource returned null"))
        }

        unsafe fn upload_texture(
            &mut self,
            id: u64,
            width: u32,
            height: u32,
            rgba: &[u8],
            srgba: bool,
        ) -> Result<()> {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Alignment: 0,
                Width: width as u64,
                Height: height,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: D3D12_RESOURCE_FLAG_NONE,
            };
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
                MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
                CreationNodeMask: 0,
                VisibleNodeMask: 0,
            };
            let mut resource: Option<ID3D12Resource> = None;
            self.device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut resource,
                )
                .map_err(dx_err)?;
            let resource = resource.ok_or_else(|| present_err("texture CreateCommittedResource returned null"))?;
            
            let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut rows = 0u32;
            let mut row_size = 0u64;
            let mut total = 0u64;
            self.device.GetCopyableFootprints(
                &desc,
                0,
                1,
                0,
                Some(&mut footprint),
                Some(&mut rows),
                Some(&mut row_size),
                Some(&mut total),
            );
            let staging = self.upload_buffer(total.max(16) as usize)?;
                        let mut ptr = std::ptr::null_mut::<c_void>();
            staging.Map(0, None, Some(&mut ptr)).map_err(dx_err)?;
            let row_pitch = footprint.Footprint.RowPitch as usize;
            for y in 0..height as usize {
                let src = rgba.as_ptr().add(y * width as usize * 4);
                let dst = ptr.cast::<u8>().add(y * row_pitch);
                std::ptr::copy_nonoverlapping(src, dst, width as usize * 4);
            }
            staging.Unmap(0, None);

            let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(resource.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(staging.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: footprint,
                },
            };
            self.list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
            transition(
                &self.list,
                &resource,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
            );

            let descriptor = if let Some(existing) = self.textures.get(&id) {
                existing.descriptor
            } else if let Some(index) = self.free_descriptors.pop() {
                index
            } else {
                let index = self.next_descriptor;
                if index >= SRV_DESCRIPTOR_COUNT {
                    return Err(present_err("SRV descriptor heap exhausted"));
                }
                self.next_descriptor += 1;
                index
            };
            let cpu_base = self.srv_heap.GetCPUDescriptorHandleForHeapStart();
            let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: windows::Win32::Graphics::Direct3D12::D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV {
                        MostDetailedMip: 0,
                        MipLevels: 1,
                        PlaneSlice: 0,
                        ResourceMinLODClamp: 0.0,
                    },
                },
            };
            let cpu = D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: cpu_base.ptr + descriptor as usize * self.srv_stride as usize,
            };
            self.device.CreateShaderResourceView(&resource, Some(&srv), cpu);
            self.textures.insert(
                id,
                GpuTexture { _resource: resource.clone(), descriptor },
            );
            let _ = srgba;
            // Keep staging alive until command list submission; attach it via a
            // temporary leak-free drop after the wait below is not possible,
            // so submit immediately through a fence wait here.
            self.list.Close().map_err(dx_err)?;
            let lists: [Option<ID3D12CommandList>; 1] =
                [Some(self.list.cast().map_err(dx_err)?)];
            self.queue.ExecuteCommandLists(&lists);
            self.signal_and_wait()?;
            drop(staging);
            self.allocator.Reset().map_err(dx_err)?;
            self.list.Reset(&self.allocator, None).map_err(dx_err)?;
            Ok(())
        }

        unsafe fn signal_and_wait(&mut self) -> Result<()> {
            self.fence_value += 1;
            let value = self.fence_value;
            self.queue.Signal(&self.fence, value).map_err(dx_err)?;
            self.fence
                .SetEventOnCompletion(value, self.fence_event)
                .map_err(dx_err)?;
            let wait = WaitForSingleObject(self.fence_event, INFINITE);
            if wait != WAIT_OBJECT_0 {
                return Err(present_err("D3D12 fence wait failed"));
            }
            Ok(())
        }

        fn close(&mut self) {
            if self.cleaned_up {
                return;
            }
            self.cleaned_up = true;
            self.closed = true;
            if self.cursor_grabbed {
                release_pointer_grab(self.window.hwnd);
                self.cursor_grabbed = false;
            }
            unsafe {
                let _ = DestroyWindow(self.window.hwnd);
                if self.cursor_hidden {
                    let _ = ShowCursor(true);
                    self.cursor_hidden = false;
                }
                WINDOW_STATES.with(|cell| {
                    cell.borrow_mut().remove(&hwnd_key(self.window.hwnd));
                });
                if !self.fence_event.is_invalid() {
                    let _ = CloseHandle(self.fence_event);
                }
            }
            let _ = &self.window.class_name;
            let _ = self.window.hinstance;
        }
    }

    impl Drop for Window2d {
        fn drop(&mut self) {
            self.close();
        }
    }

    unsafe fn transition(
        list: &ID3D12GraphicsCommandList,
        resource: &ID3D12Resource,
        before: D3D12_RESOURCE_STATES,
        after: D3D12_RESOURCE_STATES,
    ) {
        if before == after {
            return;
        }
        let mut barriers = [D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: ManuallyDrop::new(Some(resource.clone())),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        }];
        list.ResourceBarrier(&barriers);
        let tx = &mut *barriers[0].Anonymous.Transition;
        ManuallyDrop::drop(&mut tx.pResource);
    }

    unsafe fn compile_shader(entry: &str, target: &str) -> Result<Vec<u8>> {
        let source = r#"
struct VsIn { float2 pos : POSITION; float2 uv : TEXCOORD0; float4 color : COLOR0; };
struct PsIn { float4 pos : SV_POSITION; float2 uv : TEXCOORD0; float4 color : COLOR0; };
cbuffer Viewport : register(b0) { float2 viewport; float2 padding; };
PsIn vs_main(VsIn i) {
    PsIn o;
    o.pos = float4(i.pos.x / max(viewport.x, 1.0) * 2.0 - 1.0,
                   1.0 - i.pos.y / max(viewport.y, 1.0) * 2.0, 0.0, 1.0);
    o.uv = i.uv;
    o.color = i.color;
    return o;
}
Texture2D tex0 : register(t0);
SamplerState samp0 : register(s0);
float4 ps_main(PsIn i) : SV_Target {
    return tex0.Sample(samp0, i.uv) * i.color;
}
"#;
        let entry = std::ffi::CString::new(entry).unwrap();
        let target = std::ffi::CString::new(target).unwrap();
        let mut blob = None;
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            PCSTR::null(),
            None,
            None,
            PCSTR(entry.as_ptr().cast::<u8>()),
            PCSTR(target.as_ptr().cast::<u8>()),
            0,
            0,
            &mut blob,
            None,
        )
        .map_err(dx_err)?;
        let blob = blob.ok_or_else(|| present_err("shader compile returned no blob"))?;
        Ok(std::slice::from_raw_parts(
            blob.GetBufferPointer().cast::<u8>(),
            blob.GetBufferSize(),
        )
        .to_vec())
    }

    fn create_pipeline(device: &ID3D12Device) -> Result<(ID3D12RootSignature, ID3D12PipelineState)> {
        unsafe {
            let vs = compile_shader("vs_main", "vs_5_1")?;
            let ps = compile_shader("ps_main", "ps_5_1")?;

            let range = D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: 1,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: 0,
            };
            let params = [
                D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        Constants: D3D12_ROOT_CONSTANTS {
                            ShaderRegister: 0,
                            RegisterSpace: 0,
                            Num32BitValues: 4,
                        },
                    },
                    ShaderVisibility: windows::Win32::Graphics::Direct3D12::D3D12_SHADER_VISIBILITY_ALL,
                },
                D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                            NumDescriptorRanges: 1,
                            pDescriptorRanges: &range,
                        },
                    },
                    ShaderVisibility: windows::Win32::Graphics::Direct3D12::D3D12_SHADER_VISIBILITY_PIXEL,
                },
            ];
            let sampler = D3D12_STATIC_SAMPLER_DESC {
                Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                MipLODBias: 0.0,
                MaxAnisotropy: 1,
                ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
                BorderColor: D3D12_STATIC_BORDER_COLOR_OPAQUE_WHITE,
                MinLOD: 0.0,
                MaxLOD: 0.0,
                ShaderRegister: 0,
                RegisterSpace: 0,
                ShaderVisibility: windows::Win32::Graphics::Direct3D12::D3D12_SHADER_VISIBILITY_PIXEL,
            };
            let root_desc = D3D12_ROOT_SIGNATURE_DESC {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: 1,
                pStaticSamplers: &sampler,
                Flags: D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT,
            };
            let mut blob = None;
            let mut error_blob = None;
            D3D12SerializeRootSignature(
                &root_desc,
                D3D_ROOT_SIGNATURE_VERSION_1,
                &mut blob,
                Some(&mut error_blob),
            )
            .map_err(dx_err)?;
            let blob = blob.ok_or_else(|| present_err("root signature serialize returned null"))?;
            let root_bytes =
                std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature =
                device.CreateRootSignature(0, root_bytes).map_err(dx_err)?;

            let input_layout = [
                D3D12_INPUT_ELEMENT_DESC {
                    SemanticName: s!("POSITION"),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 0,
                    InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
                D3D12_INPUT_ELEMENT_DESC {
                    SemanticName: s!("TEXCOORD"),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 8,
                    InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
                D3D12_INPUT_ELEMENT_DESC {
                    SemanticName: s!("COLOR"),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 16,
                    InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
            ];
            let mut pso_desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: ManuallyDrop::new(Some(root.clone())),
                VS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: vs.as_ptr().cast(),
                    BytecodeLength: vs.len(),
                },
                PS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: ps.as_ptr().cast(),
                    BytecodeLength: ps.len(),
                },
                BlendState: D3D12_BLEND_DESC {
                    AlphaToCoverageEnable: false.into(),
                    IndependentBlendEnable: false.into(),
                    RenderTarget: [Default::default(); 8],
                },
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    FrontCounterClockwise: false.into(),
                    DepthBias: 0,
                    DepthBiasClamp: 0.0,
                    SlopeScaledDepthBias: 0.0,
                    DepthClipEnable: true.into(),
                    MultisampleEnable: false.into(),
                    AntialiasedLineEnable: false.into(),
                    ForcedSampleCount: 0,
                    ConservativeRaster: windows::Win32::Graphics::Direct3D12::D3D12_CONSERVATIVE_RASTERIZATION_MODE_OFF,
                },
                DepthStencilState: D3D12_DEPTH_STENCIL_DESC {
                    DepthEnable: false.into(),
                    ..Default::default()
                },
                InputLayout: D3D12_INPUT_LAYOUT_DESC {
                    pInputElementDescs: input_layout.as_ptr(),
                    NumElements: input_layout.len() as u32,
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                NumRenderTargets: 1,
                RTVFormats: [
                    DXGI_FORMAT_R8G8B8A8_UNORM,
                    windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN,
                    windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN,
                    windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN,
                    windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN,
                    windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN,
                    windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN,
                    windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN,
                ],
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            let target = &mut pso_desc.BlendState.RenderTarget[0];
            target.BlendEnable = true.into();
            target.SrcBlend = D3D12_BLEND_SRC_ALPHA;
            target.DestBlend = D3D12_BLEND_INV_SRC_ALPHA;
            target.BlendOp = D3D12_BLEND_OP_ADD;
            target.SrcBlendAlpha = D3D12_BLEND_ONE;
            target.DestBlendAlpha = D3D12_BLEND_INV_SRC_ALPHA;
            target.BlendOpAlpha = D3D12_BLEND_OP_ADD;
            target.RenderTargetWriteMask = 0x0f;
            let pso = device.CreateGraphicsPipelineState(&pso_desc).map_err(dx_err)?;
            Ok((root, pso))
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn wnd_proc_collects_keyboard_text_mouse_and_focus_events() {
            let config = PresentConfig2d {
                title: "dx12-present-input-test".into(),
                width: 64,
                height: 48,
                visible: false,
            };
            let mut window = Window2d::new(&config).expect("hidden presenter window");
            let hwnd = window.window.hwnd;
            let mouse_lparam = LPARAM(((34isize & 0xFFFF) << 16) | (12isize & 0xFFFF));
            unsafe {
                let _ = wnd_proc(hwnd, WM_KEYDOWN, WPARAM(0x41), LPARAM(0));
                let _ = wnd_proc(hwnd, WM_CHAR, WPARAM(0x61), LPARAM(0));
                let _ = wnd_proc(hwnd, WM_MOUSEMOVE, WPARAM(0), mouse_lparam);
                let _ = wnd_proc(hwnd, WM_LBUTTONDOWN, WPARAM(0), mouse_lparam);
                let _ = wnd_proc(hwnd, WM_MOUSEWHEEL, WPARAM(120usize << 16), LPARAM(0));
                let _ = wnd_proc(hwnd, WM_KILLFOCUS, WPARAM(0), LPARAM(0));
            }
            let events = window.take_events();
            assert_eq!(events.len(), 6);
            assert_eq!(
                events[0],
                WindowEvent2d::Key { virtual_key: 0x41, pressed: true, repeat: false }
            );
            assert_eq!(events[1], WindowEvent2d::Text('a'));
            assert_eq!(events[2], WindowEvent2d::MouseMove { x: 12.0, y: 34.0 });
            assert_eq!(
                events[3],
                WindowEvent2d::MouseButton { button: MouseButton2d::Left, pressed: true, x: 12.0, y: 34.0 }
            );
            assert_eq!(events[4], WindowEvent2d::Wheel { delta: 1.0 });
            assert_eq!(events[5], WindowEvent2d::Focus { focused: false });
        }

        #[test]
        fn pointer_grab_emits_relative_motion_and_reacquires_on_focus() {
            let config = PresentConfig2d {
                title: "dx12-present-pointer-grab-test".into(),
                width: 64,
                height: 48,
                visible: false,
            };
            let mut window = Window2d::new(&config).expect("hidden presenter window");
            let hwnd = window.window.hwnd;
            let ((cx, cy), _) = client_center_metrics(hwnd).expect("hidden window has client rect");
            let (cx_i, cy_i) = (cx as usize, cy as usize);
            let lparam = |x: usize, y: usize| LPARAM((((y & 0xFFFF) << 16) | (x & 0xFFFF)) as isize);
            window.set_cursor_grab(true);
            let events = window.take_events();
            assert_eq!(events, vec![WindowEvent2d::PointerGrab { grabbed: true, x: cx, y: cy }]);

            unsafe {
                let _ = wnd_proc(hwnd, WM_MOUSEMOVE, WPARAM(0), lparam(cx_i + 8, cy_i + 6));
                let _ = wnd_proc(hwnd, WM_MOUSEMOVE, WPARAM(0), lparam(cx_i - 2, cy_i - 4));
            }
            let events = window.take_events();
            assert_eq!(
                events,
                vec![
                    WindowEvent2d::MouseMove { x: cx + 8.0, y: cy + 6.0 },
                    WindowEvent2d::MouseMove { x: cx + 6.0, y: cy + 2.0 },
                ]
            );

            unsafe {
                let _ = wnd_proc(hwnd, WM_KILLFOCUS, WPARAM(0), LPARAM(0));
                let _ = wnd_proc(hwnd, WM_SETFOCUS, WPARAM(0), LPARAM(0));
            }
            let events = window.take_events();
            assert_eq!(
                events,
                vec![
                    WindowEvent2d::PointerGrab { grabbed: false, x: 0.0, y: 0.0 },
                    WindowEvent2d::Focus { focused: false },
                    WindowEvent2d::Focus { focused: true },
                    WindowEvent2d::PointerGrab { grabbed: true, x: cx, y: cy },
                ]
            );
            window.set_cursor_grab(false);
            assert_eq!(
                window.take_events(),
                vec![WindowEvent2d::PointerGrab { grabbed: false, x: 0.0, y: 0.0 }]
            );
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use hardware_scheduler::{Error as SchedulerError, Result};

    use super::{PresentConfig2d, PresentFrame2d, WindowEvent2d};

    fn unsupported() -> SchedulerError {
        SchedulerError::Backend("dx12".into(), "DX12 window presenter requires Windows".into())
    }

    /// Non-Windows stub: no window or swap chain exists.
    pub struct Window2d;

    impl Window2d {
        /// DX12 window presentation is unavailable off Windows.
        pub fn new(_config: &PresentConfig2d) -> Result<Self> {
            Err(unsupported())
        }

        /// Placeholder size.
        pub fn size(&self) -> (u32, u32) {
            (0, 0)
        }

        /// Placeholder size.
        pub fn client_size(&self) -> (u32, u32) {
            (0, 0)
        }

        /// Always closed off Windows.
        pub fn pump_messages(&mut self) -> bool {
            false
        }

        /// No events exist off Windows.
        pub fn take_events(&mut self) -> Vec<WindowEvent2d> {
            Vec::new()
        }

        /// Cursor control is a no-op off Windows.
        pub fn set_cursor_visible(&mut self, _visible: bool) {}

        /// Pointer locking is a no-op off Windows.
        pub fn set_cursor_grab(&mut self, _grab: bool) {}

        /// DX12 presentation is unavailable off Windows.
        pub fn present(&mut self, _frame: &PresentFrame2d<'_>) -> Result<()> {
            Err(unsupported())
        }
    }
}

pub use imp::Window2d;