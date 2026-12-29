//! Asynchronous GPU render-time probe via native EGL `sync_file` fences + `calloop`.
//!
//! CPU submission duration (`submitted - started`) misses GPU work that finishes after
//! `queue_frame()` returns (e.g. when the GPU is busy with games or compute). By exporting a
//! native `EGLFence` (`sync_file` fd) right after composited rendering and watching it with a
//! one-shot `calloop` `Generic` source, the compositor records the real GPU completion duration
//! asynchronously with zero `unsafe`, zero `glFinish()`, and graceful fallback when native fences
//! are unavailable.

use std::time::Duration;

use infynitae_core::output::OutputId;
use smithay::backend::egl::fence::EGLFence;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{Interest, LoopHandle, Mode, PostAction};

use super::LoopData;

/// Maximum in-flight GPU completion watchers per screen so sources can never accumulate.
const MAX_IN_FLIGHT: u8 = 4;
/// Discard implausible durations (e.g. across suspend/resume or driver reset).
const MAX_GPU_SAMPLE: Duration = Duration::from_millis(100);

/// Tracks how many async GPU fence watchers are currently registered for a screen.
#[derive(Default)]
pub(crate) struct GpuProbe {
    in_flight: u8,
}

impl GpuProbe {
    /// Exports a native `EGLFence` after a composited frame is queued and registers a one-shot
    /// `calloop` watcher to feed real GPU completion time into `FrameSchedule::record_gpu_sample`.
    pub(crate) fn watch_submit(
        &mut self,
        screen_id: OutputId,
        renderer: &mut GlesRenderer,
        loop_handle: &LoopHandle<'static, LoopData>,
        started: Duration,
    ) {
        if self.in_flight >= MAX_IN_FLIGHT {
            return;
        }
        let display = renderer.egl_context().display().clone();
        let fd = renderer
            .with_context(|_gl| {
                let fence = EGLFence::create(&display).ok()?;
                if !fence.is_native() {
                    return None;
                }
                // Passing `flush = true` with a zero timeout flushes the GL command stream in
                // Smithay without blocking or using `unsafe`.
                let already_done = fence
                    .client_wait(Some(Duration::ZERO), true)
                    .unwrap_or(false);
                if already_done {
                    return None;
                }
                fence.export().ok()
            })
            .ok()
            .flatten();

        let Some(fd) = fd else {
            return;
        };
        let source = Generic::new(fd, Interest::READ, Mode::OneShot);
        if loop_handle
            .insert_source(source, move |_, _, data| {
                let finished = infynitae_wayland::presentation_clock_now();
                if let Some(s) = data.screens.iter_mut().find(|s| s.id == screen_id) {
                    s.gpu_probe.in_flight = s.gpu_probe.in_flight.saturating_sub(1);
                    if let Some(dur) = compute_gpu_duration(started, finished) {
                        s.schedule.record_gpu_sample(dur);
                    }
                }
                Ok(PostAction::Remove)
            })
            .is_ok()
        {
            self.in_flight = self.in_flight.saturating_add(1);
        }
    }
}

fn compute_gpu_duration(started: Duration, finished: Duration) -> Option<Duration> {
    let dur = finished.checked_sub(started)?;
    (dur <= MAX_GPU_SAMPLE).then_some(dur)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_gpu_duration_filters_underflow_and_outliers() {
        let start = Duration::from_millis(1_000);
        // Normal 2.5 ms GPU completion
        assert_eq!(
            compute_gpu_duration(start, Duration::from_micros(1_002_500)),
            Some(Duration::from_micros(2_500))
        );
        // Clock skew / finish before start -> None
        assert_eq!(
            compute_gpu_duration(start, Duration::from_millis(999)),
            None
        );
        // Suspend/resume outlier (>100 ms) -> None
        assert_eq!(
            compute_gpu_duration(start, Duration::from_millis(1_250)),
            None
        );
    }
}
