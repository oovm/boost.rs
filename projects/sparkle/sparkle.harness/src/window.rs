//! 进程树外的窗口创建观测。
//!
//! 无头验证不能只看进程自我报告的窗口数量；本模块在 Windows 上安装进程外 WinEvent 钩子，
//! 观察目标进程及其后代创建的顶层或隐藏窗口。其他平台明确返回不支持，不伪造零窗口结论。

use crate::HarnessError;

/// 窗口事件类别。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowEventKind {
    /// 窗口对象被创建。
    Create,
    /// 窗口对象被销毁。
    Destroy,
    /// 窗口被显示。
    Show,
    /// 窗口被隐藏。
    Hide,
}

/// 一次外部观察到的窗口事件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowEvent {
    /// 事件类别。
    pub kind: WindowEventKind,
    /// 拥有窗口的进程 ID。
    pub pid: u32,
    /// 原生窗口句柄数值。
    pub hwnd: u64,
    /// 事件发生时的可见状态。
    pub visible: bool,
    /// 窗口标题。
    pub title: String,
    /// 窗口类名。
    pub class_name: String,
}

/// 进程树外窗口观察器。
///
/// `start` 之后在独立线程中安装钩子并驱动消息循环；`stop` 或丢弃时卸载钩子并返回已收集事件。
pub struct WindowObserver {
    inner: Option<ObserverInner>,
    #[cfg(windows)]
    thread: Option<std::thread::JoinHandle<()>>,
    events: std::sync::Arc<std::sync::Mutex<Vec<WindowEvent>>>,
}

struct ObserverInner {
    #[cfg(windows)]
    thread_id: u32,
}

impl WindowObserver {
    /// 开始观察 `root_pid` 及其全部后代进程的窗口事件。
    pub fn start(root_pid: u32) -> Result<Self, HarnessError> {
        let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::<WindowEvent>::new()));
        #[cfg(not(windows))]
        {
            let _ = root_pid;
            Err(HarnessError::Unsupported("window observation is only implemented on Windows".to_string()))
        }
        #[cfg(windows)]
        {
            imp::start(root_pid, events)
        }
    }

    /// 返回当前已收集事件的快照，不停止观察。
    pub fn events(&self) -> Vec<WindowEvent> {
        self.events.lock().map(|guard| guard.clone()).unwrap_or_default()
    }

    /// 只返回窗口创建事件。
    pub fn creations(&self) -> Vec<WindowEvent> {
        self.events().into_iter().filter(|event| event.kind == WindowEventKind::Create).collect()
    }

    /// 停止观察并返回完整事件列表。
    pub fn stop(mut self) -> Vec<WindowEvent> {
        self.shutdown();
        self.events()
    }

    fn shutdown(&mut self) {
        #[cfg(windows)]
        if let Some(inner) = self.inner.take() {
            imp::post_quit(inner.thread_id);
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for WindowObserver {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(not(windows))]
impl WindowObserver {
    /// 非 Windows 平台构造占位观察器。
    #[allow(dead_code)]
    pub(crate) fn unsupported(events: std::sync::Arc<std::sync::Mutex<Vec<WindowEvent>>>) -> Self {
        Self { inner: None, events }
    }
}

#[cfg(windows)]
mod imp {
    use super::{ObserverInner, WindowEvent, WindowEventKind, WindowObserver};
    use crate::HarnessError;
    use std::{
        cell::RefCell,
        sync::{Arc, Mutex, mpsc},
        time::{Duration, Instant},
    };

    type Hwnd = isize;
    type Handle = isize;

    const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;
    const EVENT_OBJECT_CREATE: u32 = 0x8000;
    const EVENT_OBJECT_DESTROY: u32 = 0x8001;
    const EVENT_OBJECT_SHOW: u32 = 0x8002;
    const EVENT_OBJECT_HIDE: u32 = 0x8003;
    const OBJID_WINDOW: i32 = 0;
    const CHILDID_SELF: i32 = 0;
    const WM_QUIT: u32 = 0x0012;
    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const INVALID_HANDLE_VALUE: isize = -1;

    #[repr(C)]
    struct Msg {
        hwnd: Hwnd,
        message: u32,
        wparam: usize,
        lparam: isize,
        time: u32,
        pt_x: i32,
        pt_y: i32,
    }

    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; 260],
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetWinEventHook(
            event_min: u32,
            event_max: u32,
            hmod_win_event_proc: isize,
            pfn_win_event_proc: Option<unsafe extern "system" fn(Handle, u32, Hwnd, i32, i32, u32, u32)>,
            id_process: u32,
            id_thread: u32,
            flags: u32,
        ) -> Handle;
        fn UnhookWinEvent(hook: Handle) -> i32;
        fn GetWindowThreadProcessId(hwnd: Hwnd, process_id: *mut u32) -> u32;
        fn IsWindowVisible(hwnd: Hwnd) -> i32;
        fn GetClassNameW(hwnd: Hwnd, class_name: *mut u16, max_count: i32) -> i32;
        fn SendMessageTimeoutW(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize, flags: u32, timeout: u32, result: *mut usize) -> isize;
        fn GetMessageW(msg: *mut Msg, hwnd: Hwnd, filter_min: u32, filter_max: u32) -> i32;
        fn PeekMessageW(msg: *mut Msg, hwnd: Hwnd, filter_min: u32, filter_max: u32, remove: u32) -> i32;
        fn TranslateMessage(msg: *const Msg) -> i32;
        fn DispatchMessageW(msg: *const Msg) -> isize;
        fn PostThreadMessageW(thread_id: u32, msg: u32, wparam: usize, lparam: isize) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadId() -> u32;
        fn CreateToolhelp32Snapshot(flags: u32, process_id: u32) -> Handle;
        fn Process32FirstW(snapshot: Handle, entry: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(snapshot: Handle, entry: *mut ProcessEntry32W) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
        fn OpenThread(access: u32, inherit_handle: i32, thread_id: u32) -> Handle;
        fn GetProcessIdOfThread(thread: Handle) -> u32;
        fn GetLastError() -> u32;
    }

    struct CallbackState {
        events: Arc<Mutex<Vec<WindowEvent>>>,
        root_pid: u32,
        parents: Vec<(u32, u32)>,
        last_refresh: Option<Instant>,
    }

    impl CallbackState {
        fn refresh_parents(&mut self) {
            let stale = self.last_refresh.is_none_or(|instant| instant.elapsed() >= Duration::from_millis(200));
            if stale {
                if let Some(parents) = process_parents() {
                    self.parents = parents;
                }
                self.last_refresh = Some(Instant::now());
            }
        }

        fn contains_process(&mut self, pid: u32) -> bool {
            if pid == self.root_pid {
                return true;
            }
            self.refresh_parents();
            is_in_process_tree(self.root_pid, pid, &self.parents)
        }
    }

    thread_local! {
        static CALLBACK_STATE: RefCell<Option<CallbackState>> = const { RefCell::new(None) };
    }

    pub(super) fn start(root_pid: u32, events: Arc<Mutex<Vec<WindowEvent>>>) -> Result<WindowObserver, HarnessError> {
        let (tx, rx) = mpsc::channel::<Result<u32, String>>();
        let thread_events = Arc::clone(&events);
        let handle = std::thread::Builder::new()
            .name("sparkle-window-observer".to_string())
            .spawn(move || hook_thread(root_pid, thread_events, tx))
            .map_err(|error| HarnessError::Runtime(format!("failed to spawn window observer thread: {error}")))?;
        let thread_id = match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(thread_id)) => thread_id,
            Ok(Err(message)) => {
                let _ = handle.join();
                return Err(HarnessError::Runtime(message));
            }
            Err(_) => {
                let _ = handle.join();
                return Err(HarnessError::Runtime("window observer thread did not become ready".to_string()));
            }
        };
        Ok(WindowObserver { inner: Some(ObserverInner { thread_id }), thread: Some(handle), events })
    }

    pub(super) fn post_quit(thread_id: u32) {
        // SAFETY: `PostThreadMessageW` 只向观察线程队列投递退出消息。
        let _ = unsafe { PostThreadMessageW(thread_id, WM_QUIT, 0, 0) };
    }

    fn hook_thread(root_pid: u32, events: Arc<Mutex<Vec<WindowEvent>>>, ready: mpsc::Sender<Result<u32, String>>) {
        // SAFETY: 查询当前线程 ID 无前置条件。
        let thread_id = unsafe { GetCurrentThreadId() };
        let mut init_msg = Msg { hwnd: 0, message: 0, wparam: 0, lparam: 0, time: 0, pt_x: 0, pt_y: 0 };
        // SAFETY: 先创建本线程消息队列，确保后续 `PostThreadMessageW` 与钩子回调可送达。
        unsafe {
            PeekMessageW(&mut init_msg, 0, 0, 0, 0);
        }
        CALLBACK_STATE.with(|cell| {
            *cell.borrow_mut() = Some(CallbackState { events: Arc::clone(&events), root_pid, parents: Vec::new(), last_refresh: None });
        });
        // SAFETY: 钩子限定为窗口对象创建/销毁/显示/隐藏事件，回调与线程生命周期覆盖钩子有效期。
        let hook = unsafe { SetWinEventHook(EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE, 0, Some(win_event_proc), 0, 0, WINEVENT_OUTOFCONTEXT) };
        if hook == 0 {
            // SAFETY: 仅读取线程错误码用于报告启动失败。
            let code = unsafe { GetLastError() };
            CALLBACK_STATE.with(|cell| {
                cell.borrow_mut().take();
            });
            let _ = ready.send(Err(format!("SetWinEventHook failed with Win32 error {code}")));
            return;
        }
        if ready.send(Ok(thread_id)).is_err() {
            // SAFETY: 对已安装钩子做配对卸载。
            unsafe {
                UnhookWinEvent(hook);
            }
            CALLBACK_STATE.with(|cell| {
                cell.borrow_mut().take();
            });
            return;
        }
        let mut msg = Msg { hwnd: 0, message: 0, wparam: 0, lparam: 0, time: 0, pt_x: 0, pt_y: 0 };
        loop {
            // SAFETY: `msg` 在循环期间保持有效，消息队列由本线程创建。
            let result = unsafe { GetMessageW(&mut msg, 0, 0, 0) };
            if result <= 0 {
                if result < 0 {
                    // SAFETY: 读取 Win32 错误码供诊断。
                    let _ = unsafe { GetLastError() };
                }
                break;
            }
            // SAFETY: 与 `GetMessageW` 填充的消息结构配套调用。
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        // SAFETY: 与安装成功的钩子配对卸载。
        unsafe {
            UnhookWinEvent(hook);
        }
        CALLBACK_STATE.with(|cell| {
            cell.borrow_mut().take();
        });
    }

    unsafe extern "system" fn win_event_proc(
        _hook: Handle,
        event: u32,
        hwnd: Hwnd,
        id_object: i32,
        id_child: i32,
        event_thread: u32,
        _time: u32,
    ) {
        if hwnd == 0 || id_object != OBJID_WINDOW || id_child != CHILDID_SELF {
            return;
        }
        let kind = match event {
            EVENT_OBJECT_CREATE => WindowEventKind::Create,
            EVENT_OBJECT_DESTROY => WindowEventKind::Destroy,
            EVENT_OBJECT_SHOW => WindowEventKind::Show,
            EVENT_OBJECT_HIDE => WindowEventKind::Hide,
            _ => return,
        };
        let mut pid = 0u32;
        // SAFETY: 窗口句柄由事件回调提供，`pid` 为本栈有效可写指针。
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
        }
        if pid == 0 && event_thread != 0 {
            pid = process_id_from_thread(event_thread);
        }
        if pid == 0 {
            return;
        }
        let matched = CALLBACK_STATE.with(|cell| {
            let mut borrow = cell.borrow_mut();
            borrow.as_mut().is_some_and(|state| state.contains_process(pid))
        });
        if !matched {
            return;
        }
        let mut title_buffer = [0u16; 512];
        let mut class_buffer = [0u16; 256];
        // 目标窗口可能属于尚未泵消息的线程，标题用有界超时读取，超时记为空串。
        let mut copied = 0usize;
        // SAFETY: 缓冲区有效且长度与 WM_GETTEXT 的 wParam 一致，超时避免阻塞钩子线程。
        unsafe {
            SendMessageTimeoutW(hwnd, 0x000D, title_buffer.len(), title_buffer.as_mut_ptr() as isize, 0x0002, 40, &mut copied);
        }
        let title = decode_wide(&title_buffer, copied.min(title_buffer.len()));
        // SAFETY: 类名由内核窗口对象提供，缓冲区大小以元素个数传入。
        let class_len = unsafe { GetClassNameW(hwnd, class_buffer.as_mut_ptr(), class_buffer.len() as i32) };
        let class_name = decode_wide(&class_buffer, class_len.max(0) as usize);
        // SAFETY: 仅查询给定窗口句柄的可见状态。
        let visible = unsafe { IsWindowVisible(hwnd) } != 0;
        CALLBACK_STATE.with(|cell| {
            let mut borrow = cell.borrow_mut();
            let Some(state) = borrow.as_mut()
            else {
                return;
            };
            let record = WindowEvent { kind, pid, hwnd: hwnd as u64, visible, title, class_name };
            if let Ok(mut guard) = state.events.lock() {
                guard.push(record);
            }
        });
    }

    fn decode_wide(buffer: &[u16], len: usize) -> String {
        let end = len.min(buffer.len());
        String::from_utf16_lossy(&buffer[..end])
    }

    fn process_id_from_thread(thread_id: u32) -> u32 {
        const THREAD_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        // SAFETY: 以有限查询权限打开事件线程，句柄在本函数内配对关闭。
        let handle = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, thread_id) };
        if handle == 0 {
            return 0;
        }
        // SAFETY: 句柄有效时查询线程所属进程 ID。
        let pid = unsafe { GetProcessIdOfThread(handle) };
        // SAFETY: 与成功打开的线程句柄配对关闭。
        unsafe {
            CloseHandle(handle);
        }
        pid
    }

    fn is_in_process_tree(root_pid: u32, pid: u32, parents: &[(u32, u32)]) -> bool {
        let mut current = pid;
        for _ in 0..32 {
            let Some(parent) = parents.iter().find_map(|&(candidate, parent)| (candidate == current).then_some(parent))
            else {
                return false;
            };
            if parent == root_pid {
                return true;
            }
            if parent == 0 || parent == current {
                return false;
            }
            current = parent;
        }
        false
    }

    fn process_parents() -> Option<Vec<(u32, u32)>> {
        // SAFETY: 创建只读进程快照，返回句柄在后文配对关闭。
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == 0 || snapshot == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry = ProcessEntry32W {
            dw_size: std::mem::size_of::<ProcessEntry32W>() as u32,
            cnt_usage: 0,
            th32_process_id: 0,
            th32_default_heap_id: 0,
            th32_module_id: 0,
            cnt_threads: 0,
            th32_parent_process_id: 0,
            pc_pri_class_base: 0,
            dw_flags: 0,
            sz_exe_file: [0; 260],
        };
        let mut parents = Vec::new();
        // SAFETY: `entry` 已设置结构大小，快照句柄有效。
        let mut ok = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
        while ok {
            parents.push((entry.th32_process_id, entry.th32_parent_process_id));
            // SAFETY: 继续迭代同一个快照，结构体由 API 填充。
            ok = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
        }
        // SAFETY: 与成功打开的句柄配对关闭。
        unsafe {
            CloseHandle(snapshot);
        }
        Some(parents)
    }
}
