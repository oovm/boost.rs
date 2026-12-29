//! Windowed 2D entry points backed by Boost's D3D12 presenter.
//!
//! `run_window_2d` accepts any [`WindowPump2d`] (product host or test double);
//! `run_runtime_with` wires a [`SparkRuntime`] into [`RuntimeHost2d`] with the
//! supplied fixed-step loop configuration.  Both functions own the Win32
//! message pump and the D3D12 swap-chain submission; games keep only gameplay
//! and draw-list authorship.

use std::time::Instant;

use sparkle_input::Input;
use sparkle_renderer::{
    DrawList, FrameCtx, FrameTiming, UiRenderBatch, WindowConfig, WindowPump2d, WindowRenderer2d,
};
use sparkle_types::Color;

use crate::{FrameLoopConfig, RuntimeHost2d, SparkRuntime};

/// Runs a 2D window pump until the window closes or the pump requests exit.
///
/// # Errors
/// Returns an error string when the D3D12 window/swap-chain cannot be created,
/// a texture upload is unsupported, or presentation fails.
pub fn run_window_2d<P>(window: WindowConfig, pump: P) -> Result<(), String>
where
    P: WindowPump2d,
{
    run_window_2d_inner(window, pump, true)
}

fn run_window_2d_inner<P>(window: WindowConfig, mut pump: P, visible: bool) -> Result<(), String>
where
    P: WindowPump2d,
{
    let mut renderer = WindowRenderer2d::open_with_visibility(&window, visible)?;
    let clear = Color::rgba(
        window.clear_color[0] as f32,
        window.clear_color[1] as f32,
        window.clear_color[2] as f32,
        window.clear_color[3] as f32,
    );
    let mut input = Input::default();
    let mut last = Instant::now();
    let mut timing = FrameTiming::default();

    loop {
        if !renderer.pump_messages() {
            break;
        }
        let now = Instant::now();
        let elapsed = now.checked_duration_since(last).unwrap_or_default();
        last = now;
        let dt_ns = elapsed.as_nanos().min(u64::MAX as u128) as u64;
        let dt = dt_ns as f32 / 1_000_000_000.0;
        let (width, height) = renderer.refresh_client_size();
        input.begin_frame();
        renderer.pump_input(&mut input);

        let update_start = Instant::now();
        let frame = FrameCtx {
            input: &input,
            dt,
            dt_ns,
            screen_w: width as f32,
            screen_h: height as f32,
            dpi_scale: 1.0,
            timing,
        };
        pump.simulate(&frame);
        let update_secs = update_start.elapsed().as_secs_f32();
        renderer.set_cursor_grab(pump.cursor_grab());
        renderer.set_cursor_visible(pump.cursor_visible());

        let draw_start = Instant::now();
        let mut draw = DrawList::new(clear);
        let mut ui = UiRenderBatch::new();
        pump.present_world(&mut draw);
        pump.present_ui(&mut ui);
        let draw_secs = draw_start.elapsed().as_secs_f32();

        let render_start = Instant::now();
        renderer.begin_frame(draw.clear);
        renderer.push_world(&draw)?;
        renderer.push_ui(&ui)?;
        renderer.present()?;
        let render_secs = render_start.elapsed().as_secs_f32();

        timing = FrameTiming {
            frame_sec: elapsed.as_secs_f32(),
            update_ms: update_secs * 1000.0,
            draw_ms: draw_secs * 1000.0,
            render_ms: render_secs * 1000.0,
        };

        if pump.should_exit() {
            break;
        }
    }
    Ok(())
}

/// Wraps `runtime` in [`RuntimeHost2d`] and runs it in a real 2D window.
///
/// # Errors
/// Returns an error string from window/GPU creation or presentation.
pub fn run_runtime_with(
    window: WindowConfig,
    runtime: SparkRuntime,
    loop_config: FrameLoopConfig,
) -> Result<(), String> {
    let host = RuntimeHost2d::new(runtime.with_loop_config(loop_config.clone()), loop_config);
    run_window_2d(window, host)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sparkle_renderer::WindowConfig;
    use sparkle_types::Rect;

    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    struct TwoFramePump {
        frames: Arc<AtomicU32>,
        textured_frames: Arc<AtomicU32>,
    }

    impl WindowPump2d for TwoFramePump {
        fn simulate(&mut self, _frame: &FrameCtx<'_>) {
            self.frames.fetch_add(1, Ordering::SeqCst);
        }

        fn present_world(&mut self, draw: &mut DrawList) {
            draw.fill_rect(Rect::new(4.0, 4.0, 32.0, 24.0), Color::rgba(0.9, 0.2, 0.1, 1.0));
            let texture = draw
                .create_texture(2, 2, vec![255, 255, 255, 255, 0, 255, 0, 255, 0, 255, 0, 255, 0, 255, 0, 255])
                .expect("2x2 texture upload");
            draw.tex_rect(texture, Rect::new(40.0, 4.0, 24.0, 24.0), Rect::new(0.0, 0.0, 1.0, 1.0), Color::rgba(1.0, 1.0, 1.0, 1.0));
            draw.text(4.0, 34.0, 16.0, Color::rgba(1.0, 1.0, 1.0, 1.0), "Factorio 界面 42");
            self.textured_frames.fetch_add(1, Ordering::SeqCst);
        }

        fn should_exit(&self) -> bool {
            self.frames.load(Ordering::SeqCst) >= 2
        }

        fn cursor_grab(&self) -> bool {
            true
        }
    }

    #[test]
    fn public_window_entry_signatures_match_host_contract() {
        let _window_entry: fn(WindowConfig, RuntimeHost2d) -> Result<(), String> = run_window_2d;
        let _runtime_entry: fn(WindowConfig, SparkRuntime, FrameLoopConfig) -> Result<(), String> = run_runtime_with;
    }

    #[test]
    fn hidden_window_runs_two_frames_with_texture_upload() {
        let config = WindowConfig {
            title: "sparkle-runtime-hidden-window-test".into(),
            width: 96,
            height: 64,
            clear_color: [0.05, 0.06, 0.10, 1.0],
        };
        let frames = Arc::new(AtomicU32::new(0));
        let textured = Arc::new(AtomicU32::new(0));
        let pump = TwoFramePump { frames: frames.clone(), textured_frames: textured.clone() };
        // The test drives a hidden window so it never steals desktop focus.
        run_window_2d_inner(config, pump, false).expect("hidden window run must succeed");
        assert_eq!(frames.load(Ordering::SeqCst), 2);
        assert_eq!(textured.load(Ordering::SeqCst), 2);
    }
}