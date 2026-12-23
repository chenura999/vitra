//! Bare-metal Multi-Monitor DRM/KMS + `DrmCompositor` + `libseat` + `udev` + `libinput` backend.
//!
//! Features:
//! - Auto-selects the DRM GPU with connected displays (handles hybrid i915 + NVIDIA)
//! - **Multi-Monitor DRM/KMS**: discovers all connected connectors with unique CRTCs,
//!   creating an independent `Output` + `DrmCompositor` per display mapped side-by-side in `Space`
//! - **Hardware DRM Cursor Plane** (`Kind::Cursor`, 0.00 ms GPU mouse motion!)
//! - **Output Damage Tracking** + hollow focus-ring culling (0.00 ms Glass GPU during typing/gaming!)
//! - **Zero-Copy Direct Scanout** + automatic **DRM VRR** for fullscreen games
//! - **Kernel-eventfd NVIDIA Explicit Sync** (`wp_linux_drm_syncobj_manager_v1` + `DrmSyncPointBlocker`)
//! - **v4 DMA-BUF Feedback** (`main_device` GPU matching)
//! - **Native Smithay `XWayland` + `X11Wm`** (Wine/Proton/Steam/X11)
//! - Clean `Ctrl+Alt+F1..F7` VT switching & clean drop order (`outputs`/`drm` before `session`)

use std::collections::HashSet;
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
    utils::{DeviceFd, Logical, Physical, Point, Size, Transform},
};
use tracing::{error, info, warn};

use crate::audio::SystemBridge;
use crate::auth::AuthBridge;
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

/// Per-monitor DRM/KMS output state (multi-monitor capable!).
struct DrmOutputState {
    compositor: VitraDrmCompositor,
    output: Output,
    crtc: crtc::Handle,
    phys_size: Size<i32, Physical>,
    logical_origin: Point<i32, Logical>,
    vblank_pending: bool,
    vrr_supported: bool,
    vrr_enabled: bool,
    last_primary_commit: smithay::backend::renderer::utils::CommitCounter,
}

/// IMPORTANT: Field order controls Rust drop order!
/// `rt`, `outputs`, `renderer`, `drm`, and `libinput` MUST be declared BEFORE `session`
/// so DRM atomic state restores while the `libseat` session still holds DRM master!
struct DrmApp {
    rt: VitraRuntime,
    outputs: Vec<DrmOutputState>,
    renderer: GlowRenderer,
    drm: DrmDevice,
    libinput: Libinput,
    session: LibSeatSession,
    session_active: bool,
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

    // 2. Select DRM card with connected displays.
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

    // 3. Discover ALL connected displays & assign unique CRTCs (multi-monitor!).
    let discovered = pick_connected_displays(&drm)?;
    let render_formats = renderer.dmabuf_formats();
    let mut drm_outputs: Vec<DrmOutputState> = Vec::with_capacity(discovered.len());
    let mut x_offset: i32 = 0;

    for (conn_handle, conn_name, drm_mode, crtc_handle, phys_mm) in discovered {
        let (mw, mh) = drm_mode.size();
        let phys_size: Size<i32, Physical> = (mw as i32, mh as i32).into();
        let refresh_mhz = drm_mode.vrefresh() as i32 * 1000;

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
                model: conn_name.clone(),
            },
        );
        let _output_global = output.create_global::<VitraState>(&dh);
        output.change_current_state(
            Some(out_mode),
            Some(Transform::Normal),
            None,
            Some((x_offset, 0).into()),
        );
        output.set_preferred(out_mode);

        let drm_surface = match drm.create_surface(crtc_handle, drm_mode, &[conn_handle]) {
            Ok(s) => s,
            Err(err) => {
                warn!("DRM: skipping display {conn_name} (surface error: {err})");
                continue;
            }
        };
        let allocator = GbmAllocator::new(
            gbm.clone(),
            GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
        );
        let exporter = GbmFramebufferExporter::new(gbm.clone(), drm_node);
        let compositor = match DrmCompositor::new(
            &output,
            drm_surface,
            None,
            allocator,
            exporter,
            [Fourcc::Argb8888, Fourcc::Xrgb8888],
            render_formats.clone(),
            drm.cursor_size(),
            Some(gbm.clone()),
        ) {
            Ok(c) => c,
            Err(err) => {
                warn!("DRM: skipping display {conn_name} (DrmCompositor error: {err})");
                continue;
            }
        };

        let vrr_supported = matches!(compositor.vrr_supported(conn_handle), Ok(VrrSupport::Supported));
        info!(
            "DRM: output #{} {conn_name} ({mw}x{mh} @ {} Hz, origin=({x_offset},0), vrr={}) · cursor {}x{}",
            drm_outputs.len(),
            drm_mode.vrefresh(),
            vrr_supported,
            drm.cursor_size().w,
            drm.cursor_size().h,
        );

        drm_outputs.push(DrmOutputState {
            compositor,
            output,
            crtc: crtc_handle,
            phys_size,
            logical_origin: (x_offset, 0).into(),
            vblank_pending: false,
            vrr_supported,
            vrr_enabled: false,
            last_primary_commit: smithay::backend::renderer::utils::CommitCounter::default(),
        });
        x_offset += phys_size.w;
    }

    if drm_outputs.is_empty() {
        return Err("no usable DRM displays could be initialized".into());
    }

    let primary_output = drm_outputs[0].output.clone();
    let primary_size = drm_outputs[0].phys_size;

    // 4. Initialize shared Vitra runtime, secondary outputs, v4 DMA-BUF feedback, and explicit sync!
    let (sys, initial_volume) = SystemBridge::start();
    let (dbus, dbus_rx) = DbusHandle::start(cfg.replace_notifications);
    let (auth, auth_rx) = AuthBridge::new();
    let enable_xwayland = cfg.enable_xwayland || cfg.config.general.xwayland;
    let mut state = VitraState::new(
        dh.clone(),
        socket_name.clone(),
        primary_output,
        primary_size.w as f32,
        primary_size.h as f32,
        cfg.comp_mod,
        initial_volume,
        cfg.config,
        cfg.config_path.clone(),
    );
    for sec in drm_outputs.iter().skip(1) {
        state.add_secondary_output(sec.output.clone(), sec.logical_origin.x);
    }
    state.init_dmabuf_with_node(&renderer, drm_node);
    state.init_explicit_sync(drm_fd);

    let (ipc_server, ui_server) = VitraRuntime::register_common_sources(
        &event_loop,
        socket,
        &mut display,
        dbus_rx,
        auth_rx,
        &socket_name,
        &cfg.config_path,
        |a: &mut DrmApp| &mut a.rt,
    )?;
    if let Some(ref srv) = ipc_server {
        state.ipc_socket_path = Some(srv.path.clone());
    }
    if let Some(ref srv) = ui_server {
        state.ui_socket_path = Some(srv.path.clone());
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
        auth,
    )?;
    rt.ipc_server = ipc_server;
    rt.ui_server = ui_server;
    rt.attach_icon_wakeup(&event_loop, |a: &mut DrmApp| &mut a.rt)?;
    rt.state.exec_startup_commands();

    // 5. Initialize libinput on the active seat.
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
        let phys = app.outputs[0].phys_size;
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

    // 6. Handle libseat pause/resume cleanly on Ctrl+Alt+F1..F7 VT switch!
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
            for out in &mut app.outputs {
                if let Err(err) = out.compositor.reset_state() {
                    warn!("DRM: compositor reset_state error: {err}");
                }
                out.compositor.reset_buffers();
                out.vblank_pending = false;
            }
            if let Err(err) = app.libinput.resume() {
                error!("DRM: failed to resume libinput: {err:?}");
            }
            app.session_active = true;
            app.rt.mark_shell_dirty();
            app.rt.state.cursor_dirty = true;
        }
    })?;

    // 7. Per-CRTC VSync page-flip completion handler (multi-monitor!).
    event_loop.handle().insert_source(drm_notifier, |event, _, app: &mut DrmApp| match event {
        DrmEvent::VBlank(crtc) => {
            if let Some(out) = app.outputs.iter_mut().find(|o| o.crtc == crtc) {
                if let Err(err) = out.compositor.frame_submitted() {
                    warn!("DRM: frame_submitted error: {err}");
                }
                out.vblank_pending = false;
                let output_clone = out.output.clone();
                app.rt.send_frame_callbacks_for_output(&output_clone);
            }
        }
        DrmEvent::Error(err) => error!("DRM device error: {err}"),
    })?;

    let m = cfg.comp_mod.label();
    info!("===================================================================");
    info!(
        " Vitra Bare-Metal DRM/KMS ({} display{}) · WAYLAND_DISPLAY={socket_name}",
        drm_outputs.len(),
        if drm_outputs.len() == 1 { "" } else { "s" }
    );
    info!(" Engine: DrmCompositor · HW Cursor · Direct Scanout · VRR · Explicit Sync · XWayland");
    info!(" Active Modifier: {m} · VT Switch: Ctrl + Alt + F1..F7");
    info!("   App Launcher : {m} + Space   · Control Center : {m} + C   · Perf HUD : {m} + P");
    info!("   Fullscreen   : {m} + F       · Lock Screen    : {m} + Shift + L");
    info!("   Terminal     : {m} + Enter   · Close / Quit   : {m} + Q / {m} + Esc");
    info!("===================================================================");

    let mut app = DrmApp {
        rt,
        outputs: drm_outputs,
        renderer,
        drm,
        libinput,
        session,
        session_active: true,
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

        let any_ready = app.outputs.iter().any(|o| !o.vblank_pending);
        let timeout = if !app.session_active {
            None
        } else {
            app.rt.idle_timeout_drm(animating, !any_ready)
        };

        event_loop.dispatch(timeout, &mut app)?;

        if !app.session_active {
            continue;
        }

        // Auto-toggle DRM VRR (FreeSync / G-Sync) on primary output for fullscreen games!
        if app.outputs[0].vrr_supported {
            let want_vrr = app.rt.state.has_fullscreen()
                && !app.rt.state.shell.has_visible_overlay()
                && !app.rt.state.is_locked();
            if want_vrr != app.outputs[0].vrr_enabled {
                if app.outputs[0].compositor.use_vrr(want_vrr).is_ok() {
                    app.outputs[0].vrr_enabled = want_vrr;
                    app.rt.vrr_active = want_vrr;
                    info!("DRM: VRR -> {}", if want_vrr { "ON (fullscreen)" } else { "OFF" });
                }
            }
        }

        let logical_w = (app.outputs[0].phys_size.w as f64 / app.rt.output_scale) as f32;
        let logical_h = (app.outputs[0].phys_size.h as f64 / app.rt.output_scale) as f32;
        if !app.outputs[0].vblank_pending {
            animating = app.rt.tick(logical_w, logical_h);
        }

        if app.rt.state.needs_redraw || app.rt.state.cursor_dirty {
            let mut rendered_any = false;
            let count = app.outputs.len();
            for idx in 0..count {
                if !app.outputs[idx].vblank_pending {
                    render_drm_output(&mut app, idx);
                    rendered_any = true;
                }
            }
            if rendered_any && app.outputs.iter().all(|o| o.vblank_pending || !app.rt.state.needs_redraw) {
                app.rt.state.needs_redraw = false;
                app.rt.state.cursor_dirty = false;
            }
        }

        app.rt.flush_and_refresh();
    }

    info!("Vitra DRM/KMS shutting down cleanly.");
    Ok(())
}

fn render_drm_output(app: &mut DrmApp, idx: usize) {
    let is_primary = idx == 0;
    let phys_size = app.outputs[idx].phys_size;
    let origin = app.outputs[idx].logical_origin;
    let output = app.outputs[idx].output.clone();

    let (primary_redrawn, direct_scanout, submitted) = {
        let elements = app.rt.build_drm_elements_for_output(
            &mut app.renderer,
            &output,
            origin,
            phys_size,
            is_primary,
        );
        let out = &mut app.outputs[idx];
        match out.compositor.render_frame(
            &mut app.renderer,
            &elements,
            Color32F::new(0.04, 0.06, 0.11, 1.0),
            FrameFlags::DEFAULT,
        ) {
            Ok(res) => {
                use smithay::backend::drm::compositor::PrimaryPlaneElement;
                let (prim_redrawn, is_direct) = match res.primary_element {
                    PrimaryPlaneElement::Element(_) => (false, true),
                    PrimaryPlaneElement::Swapchain(ref s) => {
                        let cur = s.damage.current_commit();
                        let changed = cur != out.last_primary_commit;
                        out.last_primary_commit = cur;
                        (changed, false)
                    }
                };
                let queued = if !res.is_empty {
                    match out.compositor.queue_frame(()) {
                        Ok(()) => {
                            out.vblank_pending = true;
                            true
                        }
                        Err(err) => {
                            warn!("DRM: queue_frame failed on {}: {err}", output.name());
                            out.vblank_pending = false;
                            false
                        }
                    }
                } else {
                    false
                };
                (prim_redrawn, is_direct, queued)
            }
            Err(err) => {
                error!("DRM: render_frame failed on {}: {err}", output.name());
                (false, false, false)
            }
        }
    };

    if is_primary {
        if app.rt.state.external_lock_active {
            app.rt.state.confirm_external_lock_if_pending();
        }
        if submitted {
            app.rt.record_drm_frame_diag(primary_redrawn, direct_scanout);
        } else {
            app.rt.send_frame_callbacks_for_output(&output);
        }
        app.rt.maybe_log_drm_perf(phys_size, direct_scanout);
    } else if !submitted {
        app.rt.send_frame_callbacks_for_output(&output);
    }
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

/// Discovers ALL connected DRM displays and assigns each a unique available CRTC.
fn pick_connected_displays(
    drm: &DrmDevice,
) -> Result<
    Vec<(
        connector::Handle,
        String,
        smithay::reexports::drm::control::Mode,
        crtc::Handle,
        (i32, i32),
    )>,
    Box<dyn std::error::Error>,
> {
    let res = drm.resource_handles()?;
    let mut used_crtcs: HashSet<crtc::Handle> = HashSet::new();
    let mut found = Vec::new();

    for &conn_h in res.connectors() {
        let info = drm.get_connector(conn_h, false)?;
        if info.state() != connector::State::Connected {
            continue;
        }
        let modes = info.modes();
        let Some(mode) = modes
            .iter()
            .find(|m| m.mode_type().contains(smithay::reexports::drm::control::ModeTypeFlags::PREFERRED))
            .or_else(|| modes.first())
            .copied()
        else {
            continue;
        };

        let mut picked_crtc = None;
        for &enc_h in info.encoders() {
            if let Ok(enc) = drm.get_encoder(enc_h) {
                if let Some(c) = enc.crtc() {
                    if !used_crtcs.contains(&c) {
                        picked_crtc = Some(c);
                        break;
                    }
                }
                for c in res.filter_crtcs(enc.possible_crtcs()) {
                    if !used_crtcs.contains(&c) {
                        picked_crtc = Some(c);
                        break;
                    }
                }
                if picked_crtc.is_some() {
                    break;
                }
            }
        }
        let Some(crtc_h) = picked_crtc else {
            warn!("DRM: no free CRTC for connector {:?}", conn_h);
            continue;
        };
        used_crtcs.insert(crtc_h);

        let name = format!("{}-{}", info.interface().as_str(), info.interface_id());
        let (pw, ph) = info.size().unwrap_or((0, 0));
        found.push((conn_h, name, mode, crtc_h, (pw as i32, ph as i32)));
    }

    if found.is_empty() {
        Err("no connected DRM display found".into())
    } else {
        Ok(found)
    }
}
