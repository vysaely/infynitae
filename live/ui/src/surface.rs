//! Shared Wayland SHM + Cairo + HiDPI fractional-scale surface presenter for Infynitae UI apps
//! (`files` picker, `files` manager, `tasks`, `shot-rs`).

use smithay_client_toolkit::compositor::FrameCallbackData;
use smithay_client_toolkit::shm::slot::SlotPool;
use wayland_client::protocol::{wl_callback, wl_shm, wl_surface};
use wayland_client::{Dispatch, QueueHandle};
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;

/// Computes the physical pixel size for a logical window size at `wp_fractional_scale_v1`
/// numerator `scale_120` (where 120 = 1.0x, 150 = 1.25x, 180 = 1.5x, 240 = 2.0x).
pub fn physical_size(logical_w: u32, logical_h: u32, scale_120: u32) -> (u32, u32) {
    let lw = logical_w.max(1);
    let lh = logical_h.max(1);
    let s = scale_120.max(1) as u64;
    let phys_w = ((lw as u64 * s + 60) / 120).max(1) as u32;
    let phys_h = ((lh as u64 * s + 60) / 120).max(1) as u32;
    (phys_w, phys_h)
}

/// Logical-to-physical scale factor (at least 1.0) from `scale_120`.
pub fn scale_factor(scale_120: u32) -> f64 {
    (scale_120 as f64 / 120.0).max(1.0)
}

/// Allocates a Wayland SHM buffer from `pool`, renders `paint` into it with Cairo scaled for
/// fractional HiDPI (`scale_120` + optional `wp_viewport`), requests an optional frame callback,
/// attaches the buffer, damages the surface, and commits it.
#[allow(clippy::too_many_arguments)]
pub fn draw_shm_frame<T, D, F>(
    pool: &mut SlotPool,
    wl_surf: &wl_surface::WlSurface,
    viewport: Option<&WpViewport>,
    frame_qh: Option<&QueueHandle<D>>,
    logical_w: u32,
    logical_h: u32,
    scale_120: u32,
    paint: F,
) -> Result<T, String>
where
    D: Dispatch<wl_callback::WlCallback, FrameCallbackData> + 'static,
    F: FnOnce(&cairo::Context, f64, f64) -> T,
{
    let lw = logical_w.max(1);
    let lh = logical_h.max(1);
    let (phys_w, phys_h) = physical_size(lw, lh, scale_120);
    let stride = (phys_w * 4) as i32;

    let (buffer, canvas) = pool
        .create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            wl_shm::Format::Argb8888,
        )
        .map_err(|e| format!("shm buffer failed: {e}"))?;

    let need = (stride as usize) * (phys_h as usize);
    if canvas.len() < need {
        return Err("shm buffer smaller than requested stride * height".into());
    }

    let result = {
        // SAFETY: Cairo draws straight into the SHM slice with no second buffer. `canvas` is at
        // least `stride * phys_h` bytes, and both `cr` and `surface` are dropped before this
        // block ends while `canvas` is still alive.
        let surface = unsafe {
            cairo::ImageSurface::create_for_data_unsafe(
                canvas.as_mut_ptr(),
                cairo::Format::ARgb32,
                phys_w as i32,
                phys_h as i32,
                stride,
            )
        }
        .map_err(|e| format!("drawing surface failed: {e}"))?;
        let cr = cairo::Context::new(&surface).map_err(|e| format!("drawing failed: {e}"))?;
        cr.scale(phys_w as f64 / lw as f64, phys_h as f64 / lh as f64);
        let out = paint(&cr, lw as f64, lh as f64);
        drop(cr);
        surface.flush();
        out
    };

    if let Some(vp) = viewport {
        vp.set_destination(lw as i32, lh as i32);
    } else {
        wl_surf.set_buffer_scale(((scale_120 + 60) / 120).max(1) as i32);
    }
    wl_surf.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
    if let Some(qh) = frame_qh {
        wl_surf.frame(qh, FrameCallbackData(wl_surf.clone()));
    }
    buffer
        .attach_to(wl_surf)
        .map_err(|e| format!("attaching the buffer failed: {e}"))?;
    wl_surf.commit();
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_size_handles_standard_and_fractional_scales() {
        assert_eq!(physical_size(1280, 720, 120), (1280, 720));
        assert_eq!(physical_size(1280, 720, 150), (1600, 900));
        assert_eq!(physical_size(1280, 720, 180), (1920, 1080));
        assert_eq!(physical_size(1280, 720, 240), (2560, 1440));
        assert_eq!(physical_size(0, 0, 0), (1, 1));
    }

    #[test]
    fn scale_factor_clamps_to_at_least_one() {
        assert!((scale_factor(0) - 1.0).abs() < 1e-9);
        assert!((scale_factor(120) - 1.0).abs() < 1e-9);
        assert!((scale_factor(180) - 1.5).abs() < 1e-9);
    }
}
