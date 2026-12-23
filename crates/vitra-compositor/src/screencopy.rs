//! `zwlr_screencopy_manager_v1` (v3) protocol support for `grim`, `slurp`, and native screenshots.
//!
//! Allows standard Wayland screenshot tools AND `vitrac screenshot` to capture Vitra's
//! rendered GLES framebuffer cleanly without external portals.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use glow::HasContext;
use smithay::{
    reexports::wayland_server::{
        Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
        backend::GlobalId,
        protocol::{wl_buffer::WlBuffer, wl_shm},
    },
    wayland::shm::with_buffer_contents_mut,
};
use tracing::{info, warn};
use wayland_protocols_wlr::screencopy::v1::server::{
    zwlr_screencopy_frame_v1::{self, Flags, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::{self, ZwlrScreencopyManagerV1},
};

use crate::state::VitraState;

/// Logical/physical region requested by a screencopy frame.
#[derive(Clone, Copy, Debug)]
pub struct ScreencopyRegion {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// Pending `zwlr_screencopy_frame_v1` waiting for the next rendered framebuffer readback.
pub struct PendingScreencopy {
    pub frame: ZwlrScreencopyFrameV1,
    pub buffer: WlBuffer,
    pub region: ScreencopyRegion,
}

pub fn create_screencopy_global(dh: &DisplayHandle) -> GlobalId {
    dh.create_global::<VitraState, ZwlrScreencopyManagerV1, _>(3, ())
}

impl GlobalDispatch<ZwlrScreencopyManagerV1, ()> for VitraState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrScreencopyManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwlrScreencopyManagerV1, ()> for VitraState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwlrScreencopyManagerV1,
        request: zwlr_screencopy_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let mode_size = state
            .output
            .current_mode()
            .map(|m| m.size)
            .unwrap_or((1920, 1080).into());
        match request {
            zwlr_screencopy_manager_v1::Request::CaptureOutput { frame, .. } => {
                let region = ScreencopyRegion { x: 0, y: 0, w: mode_size.w, h: mode_size.h };
                let f = data_init.init(frame, region);
                f.buffer(
                    wl_shm::Format::Xrgb8888,
                    region.w as u32,
                    region.h as u32,
                    (region.w * 4) as u32,
                );
                if f.version() >= 3 {
                    f.buffer_done();
                }
            }
            zwlr_screencopy_manager_v1::Request::CaptureOutputRegion {
                frame,
                x,
                y,
                width,
                height,
                ..
            } => {
                let cx = x.clamp(0, mode_size.w);
                let cy = y.clamp(0, mode_size.h);
                let cw = width.clamp(1, (mode_size.w - cx).max(1));
                let ch = height.clamp(1, (mode_size.h - cy).max(1));
                let region = ScreencopyRegion { x: cx, y: cy, w: cw, h: ch };
                let f = data_init.init(frame, region);
                f.buffer(
                    wl_shm::Format::Xrgb8888,
                    region.w as u32,
                    region.h as u32,
                    (region.w * 4) as u32,
                );
                if f.version() >= 3 {
                    f.buffer_done();
                }
            }
            zwlr_screencopy_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, ScreencopyRegion> for VitraState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrScreencopyFrameV1,
        request: zwlr_screencopy_frame_v1::Request,
        region: &ScreencopyRegion,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_screencopy_frame_v1::Request::Copy { buffer }
            | zwlr_screencopy_frame_v1::Request::CopyWithDamage { buffer } => {
                state.pending_screencopies.push(PendingScreencopy {
                    frame: resource.clone(),
                    buffer,
                    region: *region,
                });
                state.needs_redraw = true;
            }
            zwlr_screencopy_frame_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

/// Fulfills all queued `zwlr_screencopy_frame_v1` captures AND `vitrac screenshot` PNG
/// requests from the currently bound GLES framebuffer.
pub unsafe fn fulfill_captures(
    gl: &glow::Context,
    fb_w: i32,
    fb_h: i32,
    y_down_fbo: bool,
    screencopies: &mut Vec<PendingScreencopy>,
    png_paths: &mut Vec<PathBuf>,
) {
    if screencopies.is_empty() && png_paths.is_empty() {
        return;
    }

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs();
    let tv_sec_hi = (secs >> 32) as u32;
    let tv_sec_lo = (secs & 0xffff_ffff) as u32;
    let tv_nsec = now.subsec_nanos();

    // 1. Fulfill Wayland `zwlr_screencopy_frame_v1` requests (e.g., `grim` / `slurp`).
    for req in screencopies.drain(..) {
        let r = req.region;
        let rx = r.x.clamp(0, fb_w);
        let ry = r.y.clamp(0, fb_h);
        let rw = r.w.clamp(1, (fb_w - rx).max(1));
        let rh = r.h.clamp(1, (fb_h - ry).max(1));
        let gl_y = if y_down_fbo { ry } else { fb_h - ry - rh };

        let mut rgba = vec![0u8; (rw * rh * 4) as usize];
        unsafe {
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 4);
            gl.read_pixels(
                rx,
                gl_y,
                rw,
                rh,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut rgba)),
            );
        }

        let copied = with_buffer_contents_mut(&req.buffer, |ptr, pool_len, spec| {
            let stride = spec.stride as usize;
            let row_bytes = (rw as usize) * 4;
            let needed = spec.offset as usize + stride * (rh as usize);
            if needed > pool_len || stride < row_bytes {
                return false;
            }
            let dst = unsafe { std::slice::from_raw_parts_mut(ptr.add(spec.offset as usize), stride * (rh as usize)) };
            for row in 0..(rh as usize) {
                // `glReadPixels` returns bottom-to-top rows relative to GL origin:
                // - When `y_down_fbo = true` (DRM): GL y=0 is screen TOP -> rows are ALREADY top-down!
                // - When `y_down_fbo = false` (winit): GL y=0 is screen BOTTOM -> flip rows vertically!
                let src_row = if y_down_fbo { row } else { (rh as usize) - 1 - row };
                let src_off = src_row * row_bytes;
                let dst_off = row * stride;
                for x in 0..(rw as usize) {
                    let s = src_off + x * 4;
                    let d = dst_off + x * 4;
                    // RGBA -> little-endian XRGB8888 ([B, G, R, 255]).
                    dst[d] = rgba[s + 2];
                    dst[d + 1] = rgba[s + 1];
                    dst[d + 2] = rgba[s];
                    dst[d + 3] = 255;
                }
            }
            true
        })
        .unwrap_or(false);

        if copied {
            req.frame.flags(Flags::empty());
            req.frame.ready(tv_sec_hi, tv_sec_lo, tv_nsec);
        } else {
            req.frame.failed();
        }
    }

    // 2. Fulfill `vitrac screenshot [path.png]` requests (encode PNG off the compositor thread!).
    if !png_paths.is_empty() && fb_w > 0 && fb_h > 0 {
        let mut rgba = vec![0u8; (fb_w * fb_h * 4) as usize];
        unsafe {
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 4);
            gl.read_pixels(
                0,
                0,
                fb_w,
                fb_h,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut rgba)),
            );
        }
        // Flip to top-down if Y-up FBO (`winit`).
        if !y_down_fbo {
            let row_bytes = (fb_w as usize) * 4;
            for y in 0..((fb_h as usize) / 2) {
                let top = y * row_bytes;
                let bot = ((fb_h as usize) - 1 - y) * row_bytes;
                for i in 0..row_bytes {
                    rgba.swap(top + i, bot + i);
                }
            }
        }
        // Force opaque alpha for crisp PNG screenshots.
        for px in rgba.chunks_exact_mut(4) {
            px[3] = 255;
        }

        let paths: Vec<PathBuf> = png_paths.drain(..).collect();
        let w = fb_w as u32;
        let h = fb_h as u32;
        std::thread::Builder::new()
            .name("vitra-png".into())
            .spawn(move || {
                for p in paths {
                    match image::save_buffer(&p, &rgba, w, h, image::ColorType::Rgba8) {
                        Ok(()) => info!("Screenshot saved: {}", p.display()),
                        Err(err) => warn!("Failed to save screenshot {}: {err}", p.display()),
                    }
                }
            })
            .ok();
    }
}
