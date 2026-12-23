//! Bare-metal DRM/KMS + `DrmCompositor` + `libseat` + `udev` + `libinput` backend for Vitra.
//!
//! Designed for daily-driver Arch Linux + NVIDIA GTX 1060 TTY sessions (`Ctrl+Alt+F3`):
//! - Auto-selects the DRM GPU that has connected displays (handles hybrid i915 + NVIDIA!)
//! - Smithay `DrmCompositor`:
//!   - **Hardware DRM Cursor Plane** (mouse movement = 0.00 ms GPU & zero primary-plane redraws!)
//!   - **Output Damage Tracking** (only damaged pixels repaint; tiled typing = 0.00 ms Glass GPU!)
//!   - **Zero-Copy Direct Scanout** (fullscreen apps/games bypass OpenGL completely!)
//! - Advertises `wp_linux_drm_syncobj_manager_v1` (NVIDIA explicit sync)
//! - Clean `Ctrl+Alt+F1..F7` VT switching via `LibSeatSession` with pause/resume
//! - VBlank-locked pacing (zero 125 Hz timer wakeups) + 0% idle CPU when nothing changes
//! - Clean shutdown drop order (`compositor` & `drm` drop BEFORE `session` so TTY restores cleanly!)

use std::path::{Path, PathBuf};

use smithay::{
    backend::{
        allocator::{
            Fourcc,
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
        },
        drm::{
            DrmDevice, DrmDeviceFd, DrmEvent, DrmNode, VrrSupport,
            compositor::{DrmCompositor, FrameFlags},
            exporter::gbm::GbmFramebufferExporter,
        },
        egl::{EGLContext, EGLDisplay},
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{Color32F, ImportDma, glow::GlowRenderer},
        session::{Event as SessionEvent, Session, libseat::LibSeatSession},
    },
    output::{Mode as OutputMode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::EventLoop,
        drm::control::{Device as ControlDevice, connector, crtc},
        input::Libinput,
        rustix::fs::OFlags,
        wayland_server::{Display, ListeningSocket},
    },
    utils::{DeviceFd, Physical, Size, Transform},
};
use tracing::{error, info, warn};

use crate::audio::SystemBridge;
use crate::config::VitraConfig;
use crate::dbus::DbusHandle;
use crate::runtime::VitraRuntime;
use crate::state::{CompMod, VitraState};

pub struct DrmConfig<'a> {
    pub comp_mod: CompMod,
    pub spawn_on_start: bool,
    pub replace_notifications: bool,
    pub enable_xwayland: bool,
    pub wallpaper_path: Option<&'a Path>,
    pub preferred_drm_device: Option<&'a Path>,
    pub config: VitraConfig,
    pub config_path: PathBuf,
}

type VitraDrmCompositor = DrmCompositor<
    GbmAllocator<DrmDeviceFd>,
    GbmFramebufferExporter<DrmDeviceFd>,
    (),
    DrmDeviceFd,
>;

/// IMPORTANT: Field order controls Rust drop order!
/// `rt`, `compositor`, `renderer`, `drm`, and `libinput` MUST be declared BEFORE `session`
/// so DRM atomic state restores while the `libseat` session still holds DRM master!
struct DrmApp {
    rt: VitraRuntime,
    compositor: VitraDrmCompositor,
    renderer: GlowRenderer,
    drm: DrmDevice,
    libinput: Libinput,
    session: LibSeatSession,
    crtc: crtc::Handle,
    phys_size: Size<i32, Physical>,
    vblank_pending: bool,
    session_active: bool,
    vrr_supported: bool,
    vrr_enabled: bool,
    last_primary_commit: smithay::backend::renderer::utils::CommitCounter,
}

crate::delegate_vitra_xwm!(DrmApp, |a| &mut a.rt.state);

pub fn run(cfg: DrmConfig<'_>) -> Result<(), Box<dyn std::error::Error>> {
    let mut event_loop: EventLoop<DrmApp> = EventLoop::try_new()?;
    let mut display: Display<VitraState> = Display::new()?;
    let dh = display.handle();

    let socket = ListeningSocket::bind_auto("wayland", 1..33)?;
    let socket_name = socket
        .socket_name()
        .and_then(|s| s.to_str().map(str::to_owned))
        .expect("valid wayland socket name");

    // 1. Acquire seat via libseat (systemd-logind or seatd on Arch Linux).
    let (mut session, session_notifier) = LibSeatSession::new()?;
    let seat_name = session.seat();
    info!("DRM: acquired libseat session on seat `{seat_name}`");

    // 2. Select DRM card with connected displays (e.g. `/dev/dri/card2` NVIDIA over disconnected `card1`).
    let gpu_path = select_drm_device(cfg.preferred_drm_device)?;
    let drm_node = DrmNode::from_path(&gpu_path).ok();
    info!("DRM: opening GPU device {}", gpu_path.display());

    let fd = session.open(
        &gpu_path,
        OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
    )?;
    let drm_fd = DrmDeviceFd::new(DeviceFd::from(fd));

    let (mut drm, drm_notifier) = DrmDevice::new(drm_fd.clone(), true)?;
    let gbm = GbmDevice::new(drm_fd.clone())?;
    let egl_display = unsafe { EGLDisplay::new(gbm.clone())? };
    let egl_context = EGLContext::new(&egl_display)?;
    let mut renderer = unsafe { GlowRenderer::new(egl_context)? };

    // 3. Pick first connected connector, preferred mode, and available CRTC.
    let (conn_handle, conn_name, drm_mode, crtc_handle, phys_mm) = pick_connected_display(&drm)?;
    let (mw, mh) = drm_mode.size();
    let phys_size: Size<i32, Physical> = (mw as i32, mh as i32).into();
    let refresh_mhz = drm_mode.vrefresh() as i32 * 1000;
    info!(
        "DRM: active display {conn_name} ({mw}x{mh} @ {} Hz) · cursor plane {}x{}",
        drm_mode.vrefresh(),
        drm.cursor_size().w,
        drm.cursor_size().h,
    );

    let out_mode = OutputMode {
        size: phys_size,
        refresh: refresh_mhz.max(60_000),
    };
    let output = Output::new(
        conn_name.clone(),
        PhysicalProperties {
            size: phys_mm.into(),
            subpixel: Subpixel::Unknown,
            make: "Vitra".into(),
            model: conn_name,
        },
    );
    let _output_global = output.create_global::<VitraState>(&dh);
    output.change_current_state(Some(out_mode), Some(Transform::Normal), None, Some((0, 0).into()));
    output.set_preferred(out_mode);

    // 4. Create Smithay `DrmCompositor` (hardware cursor plane + damage tracking + direct scanout!).
    let drm_surface = drm.create_surface(crtc_handle, drm_mode, &[conn_handle])?;
    let allocator = GbmAllocator::new(
        gbm.clone(),
        GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
    );
    let exporter = GbmFramebufferExporter::new(gbm.clone(), drm_node);
    let render_formats = renderer.dmabuf_formats();
    let compositor = DrmCompositor::new(
        &output,
        drm_surface,
        None,
        allocator,
        exporter,
        [Fourcc::Argb8888, Fourcc::Xrgb8888],
        render_formats,
        drm.cursor_size(),
        Some(gbm),
    )?;
    let vrr_supported = matches!(compositor.vrr_supported(conn_handle), Ok(VrrSupport::Supported));
    if vrr_supported {
        info!("DRM: display supports VRR (auto-enabled for fullscreen games!)");
    }

    // 5. Initialize shared Vitra runtime, v4 DMA-BUF feedback, and kernel-eventfd explicit sync!
    let (sys, initial_volume) = SystemBridge::start();
    let (dbus, dbus_rx) = DbusHandle::start(cfg.replace_notifications);
    let enable_xwayland = cfg.enable_xwayland || cfg.config.general.xwayland;
    let mut state = VitraState::new(
        dh.clone(),
        socket_name.clone(),
        output,
        phys_size.w as f32,
        phys_size.h as f32,
        cfg.comp_mod,
        initial_volume,
        cfg.config,
        cfg.config_path.clone(),
    );
    state.init_dmabuf_with_node(&renderer, drm_node);
    state.init_explicit_sync(drm_fd);

    let ipc_server = VitraRuntime::register_common_sources(
        &event_loop,
        socket,
        &mut display,
        dbus_rx,
        &socket_name,
        &cfg.config_path,
        |a: &mut DrmApp| &mut a.rt,
    )?;
    if let Some(ref srv) = ipc_server {
        state.ipc_socket_path = Some(srv.path.clone());
    }

    if enable_xwayland {
        crate::xwayland::spawn_native_xwayland(&dh, event_loop.handle(), |a: &mut DrmApp| {
            &mut a.rt.state
        });
    }

    let mut rt = VitraRuntime::init(
        display,
        state,
        &mut renderer,
        cfg.wallpaper_path,
        sys,
        dbus,
    )?;
    rt.ipc_server = ipc_server;
    rt.state.exec_startup_commands();

    // 6. Initialize libinput on the active seat.
    let mut libinput = Libinput::new_with_udev::<LibinputSessionInterface<LibSeatSession>>(
        session.clone().into(),
    );
    libinput
        .udev_assign_seat(&seat_name)
        .map_err(|_| "failed to assign udev seat to libinput")?;
    let libinput_backend = LibinputInputBackend::new(libinput.clone());

    event_loop.handle().insert_source(libinput_backend, |event, _, app: &mut DrmApp| {
        if !app.session_active {
            return;
        }
        let phys = app.phys_size;
        let mut vt_target = None;
        app.rt.handle_input(event, phys, |vt| {
            vt_target = Some(vt);
        });
        if let Some(vt) = vt_target {
            info!("DRM: switching to VT {vt}");
            if let Err(err) = app.session.change_vt(vt) {
                warn!("DRM: VT switch to {vt} failed: {err}");
            }
        }
    })?;

    // 7. Handle libseat pause/resume cleanly on Ctrl+Alt+F1..F7 VT switch!
    event_loop.handle().insert_source(session_notifier, |event, _, app: &mut DrmApp| match event {
        SessionEvent::PauseSession => {
            info!("DRM: pausing session (VT switched away)");
            app.session_active = false;
            app.rt.flush_stuck_keys();
            app.libinput.suspend();
            app.drm.pause();
        }
        SessionEvent::ActivateSession => {
            info!("DRM: resuming session (VT active)");
            if let Err(err) = app.drm.activate(false) {
                error!("DRM: failed to reactivate device: {err}");
            }
            if let Err(err) = app.compositor.reset_state() {
                warn!("DRM: compositor reset_state error: {err}");
            }
            app.compositor.reset_buffers();
            if let Err(err) = app.libinput.resume() {
                error!("DRM: failed to resume libinput: {err:?}");
            }
            app.session_active = true;
            app.vblank_pending = false;
            app.rt.mark_shell_dirty();
            app.rt.state.cursor_dirty = true;
        }
    })?;

    // 8. VSync page-flip completion handler.
    event_loop.handle().insert_source(drm_notifier, |event, _, app: &mut DrmApp| match event {
        DrmEvent::VBlank(crtc) if crtc == app.crtc => {
            if let Err(err) = app.compositor.frame_submitted() {
                warn!("DRM: frame_submitted error: {err}");
            }
            app.vblank_pending = false;
            app.rt.send_frame_callbacks();
        }
        DrmEvent::VBlank(_) => {}
        DrmEvent::Error(err) => error!("DRM device error: {err}"),
    })?;

    let m = cfg.comp_mod.label();
    info!("===================================================================");
    info!(" Vitra Bare-Metal DRM/KMS running on WAYLAND_DISPLAY={socket_name}");
    info!(" Features: DrmCompositor · Hardware Cursor · Damage Tracking · Direct Scanout");
    info!(" Active Modifier: {m} · VT Switch back to Hyprland: Ctrl + Alt + F1/F2");
    info!("   App Launcher Spotlight : {m} + Space   · Control Center : {m} + C");
    info!("   Fullscreen toggle      : {m} + F       · Spawn terminal : {m} + Enter");
    info!("   Close window           : {m} + Q       · Quit Vitra     : {m} + Esc");
    info!("===================================================================");

    let mut app = DrmApp {
        rt,
        compositor,
        renderer,
        drm,
        libinput,
        session,
        crtc: crtc_handle,
        phys_size,
        vblank_pending: false,
        session_active: true,
        vrr_supported,
        vrr_enabled: false,
        last_primary_commit: smithay::backend::renderer::utils::CommitCounter::default(),
    };

    if cfg.spawn_on_start {
        app.rt.state.spawn_terminal();
    }

    let mut animating = false;
    while app.rt.state.running {
        // Register any newly created NVIDIA explicit-sync kernel eventfd sources on calloop!
        if !app.rt.state.pending_sync_sources.is_empty() {
            let sources: Vec<_> = app.rt.state.pending_sync_sources.drain(..).collect();
            for (client, src) in sources {
                if let Err(err) = event_loop.handle().insert_source(src, move |_, _, app: &mut DrmApp| {
                    let dh = app.rt.display.handle();
                    if let Some(cs) = client.get_data::<crate::state::ClientState>() {
                        cs.compositor_state.blocker_cleared(&mut app.rt.state, &dh);
                    } else if let Some(xwl) =
                        client.get_data::<smithay::xwayland::XWaylandClientData>()
                    {
                        xwl.compositor_state.blocker_cleared(&mut app.rt.state, &dh);
                    }
                    app.rt.state.needs_redraw = true;
                    Ok(())
                }) {
                    warn!("Explicit sync: failed to register eventfd source: {err}");
                }
            }
        }

        let timeout = if !app.session_active {
            None
        } else {
            app.rt.idle_timeout_drm(animating, app.vblank_pending)
        };

        event_loop.dispatch(timeout, &mut app)?;

        if !app.session_active {
            continue;
        }

        // Auto-toggle DRM VRR (FreeSync / G-Sync) for fullscreen games!
        if app.vrr_supported {
            let want_vrr = app.rt.state.has_fullscreen() && !app.rt.state.shell.has_visible_overlay();
            if want_vrr != app.vrr_enabled {
                if app.compositor.use_vrr(want_vrr).is_ok() {
                    app.vrr_enabled = want_vrr;
                    info!("DRM: VRR -> {}", if want_vrr { "ON (fullscreen)" } else { "OFF" });
                }
            }
        }

        let logical_w = (app.phys_size.w as f64 / app.rt.output_scale) as f32;
        let logical_h = (app.phys_size.h as f64 / app.rt.output_scale) as f32;
        if !app.vblank_pending {
            animating = app.rt.tick(logical_w, logical_h);
        }

        if (app.rt.state.needs_redraw || app.rt.state.cursor_dirty) && !app.vblank_pending {
            app.rt.state.needs_redraw = false;
            app.rt.state.cursor_dirty = false;
            render_drm_frame(&mut app);
        }

        app.rt.flush_and_refresh();
    }

    info!("Vitra DRM/KMS shutting down cleanly.");
    Ok(())
}

fn render_drm_frame(app: &mut DrmApp) {
    let phys_size = app.phys_size;
    let (primary_redrawn, direct_scanout, submitted) = {
        let elements = app.rt.build_drm_elements(&mut app.renderer, phys_size);
        match app.compositor.render_frame(
            &mut app.renderer,
            &elements,
            Color32F::new(0.05, 0.08, 0.14, 1.0),
            FrameFlags::DEFAULT,
        ) {
            Ok(res) => {
                use smithay::backend::drm::compositor::PrimaryPlaneElement;
                let (prim_redrawn, is_direct) = match res.primary_element {
                    PrimaryPlaneElement::Element(_) => (false, true),
                    PrimaryPlaneElement::Swapchain(ref s) => {
                        let cur = s.damage.current_commit();
                        let changed = cur != app.last_primary_commit;
                        app.last_primary_commit = cur;
                        (changed, false)
                    }
                };
                let queued = if !res.is_empty {
                    match app.compositor.queue_frame(()) {
                        Ok(()) => {
                            app.vblank_pending = true;
                            true
                        }
                        Err(err) => {
                            warn!("DRM: queue_frame failed: {err}");
                            app.vblank_pending = false;
                            false
                        }
                    }
                } else {
                    false
                };
                (prim_redrawn, is_direct, queued)
            }
            Err(err) => {
                error!("DRM: render_frame failed: {err}");
                (false, false, false)
            }
        }
    };

    if submitted {
        app.rt.record_drm_frame_diag(primary_redrawn, direct_scanout);
    } else {
        // Never leave clients (Electron/Chromium/GTK) stalled waiting on `wl_surface.frame`
        // when `render_frame` produced an empty commit (no VBlank queued)!
        app.rt.send_frame_callbacks();
    }
    app.rt.maybe_log_drm_perf(phys_size, direct_scanout);
}

/// Selects the best `/dev/dri/card*` device: prefers `--drm-device`, otherwise picks
/// the first card that has at least one `connected` connector in `/sys/class/drm`.
fn select_drm_device(preferred: Option<&Path>) -> Result<PathBuf, Box<dyn std::error::Error>> {
    if let Some(p) = preferred {
        return Ok(p.to_path_buf());
    }
    let mut fallback = None;
    if let Ok(entries) = std::fs::read_dir("/sys/class/drm") {
        let mut cards: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("card") && !n.contains('-'))
            })
            .collect();
        cards.sort();

        for card_sys in cards {
            let name = card_sys.file_name().unwrap().to_string_lossy();
            let dev_path = PathBuf::from(format!("/dev/dri/{name}"));
            if !dev_path.exists() {
                continue;
            }
            if fallback.is_none() {
                fallback = Some(dev_path.clone());
            }
            if let Ok(conns) = std::fs::read_dir(&card_sys) {
                for conn in conns.flatten() {
                    let status_path = conn.path().join("status");
                    if let Ok(st) = std::fs::read_to_string(status_path) {
                        if st.trim() == "connected" {
                            return Ok(dev_path);
                        }
                    }
                }
            }
        }
    }
    fallback.ok_or_else(|| "no /dev/dri/card* GPU device found".into())
}

fn pick_connected_display(
    drm: &DrmDevice,
) -> Result<
    (
        connector::Handle,
        String,
        smithay::reexports::drm::control::Mode,
        crtc::Handle,
        (i32, i32),
    ),
    Box<dyn std::error::Error>,
> {
    let res = drm.resource_handles()?;
    for &conn_h in res.connectors() {
        let info = drm.get_connector(conn_h, false)?;
        if info.state() != connector::State::Connected {
            continue;
        }
        let modes = info.modes();
        let mode = modes
            .iter()
            .find(|m| m.mode_type().contains(smithay::reexports::drm::control::ModeTypeFlags::PREFERRED))
            .or_else(|| modes.first())
            .copied()
            .ok_or("connected DRM connector has no modes")?;

        let crtc_h = info
            .encoders()
            .iter()
            .filter_map(|&enc_h| drm.get_encoder(enc_h).ok())
            .find_map(|enc| res.filter_crtcs(enc.possible_crtcs()).into_iter().next())
            .or_else(|| res.crtcs().first().copied())
            .ok_or("no CRTC available for connected display")?;

        let name = format!("{}-{}", info.interface().as_str(), info.interface_id());
        let (pw, ph) = info.size().unwrap_or((0, 0));
        return Ok((conn_h, name, mode, crtc_h, (pw as i32, ph as i32)));
    }
    Err("no connected DRM display found on selected GPU".into())
}
