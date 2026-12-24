//! Bare-metal Multi-Monitor DRM/KMS + `DrmCompositor` + `libseat` + `udev` + `libinput` backend.
//!
//! Features:
//! - Auto-selects the DRM GPU with connected displays (handles hybrid i915 + NVIDIA)
//! - **Multi-Monitor DRM/KMS + Per-Monitor `[[output]]` Config**: honors custom resolution/Hz,
//!   fractional scaling, logical layout coordinates, VRR policy, and picks highest Hz by default
//! - **Live Monitor Hotplug (`UdevBackend`)**: dynamically attaches/detaches external monitors on `calloop`
//! - **Hardware Night Light (`drm.set_gamma`)**: zero-cost (0.00 ms GPU) CRTC gamma LUT color temperature
//! - **Hardware DRM DPMS Sleep + Idle Auto-Lock**: 0% idle CPU/GPU power save with instant input wake
//! - **Hardware DRM Cursor Plane** (`Kind::Cursor`, 0.00 ms GPU mouse motion!)
//! - **Output Damage Tracking** + hollow focus-ring culling (0.00 ms Glass GPU during typing/gaming!)
//! - **Zero-Copy Direct Scanout** + automatic **DRM VRR** for fullscreen games
//! - **Kernel-eventfd NVIDIA Explicit Sync** (`wp_linux_drm_syncobj_manager_v1` + `DrmSyncPointBlocker`)
//! - **v4 DMA-BUF Feedback** (`main_device` GPU matching)
//! - **Native Smithay `XWayland` + `X11Wm`** (Wine/Proton/Steam/X11)
//! - Clean `Ctrl+Alt+F1..F7` VT switching & clean drop order (`outputs`/`drm` before `session`)

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

use smithay::{
    backend::{
        allocator::{
            Format as DrmFormat, Fourcc,
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
        },
        drm::{
            DrmDevice, DrmDeviceFd, DrmEvent, DrmNode, VrrSupport,
            compositor::{DrmCompositor, FrameFlags},
            exporter::gbm::GbmFramebufferExporter,
        },
        egl::{EGLContext, EGLDisplay},
        input::InputEvent,
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{Color32F, ImportDma, glow::GlowRenderer},
        session::{Event as SessionEvent, Session, libseat::LibSeatSession},
        udev::{UdevBackend, UdevEvent},
    },
    output::{Mode as OutputMode, Output, PhysicalProperties, Scale as OutputScale, Subpixel},
    reexports::{
        calloop::EventLoop,
        drm::control::{Device as ControlDevice, Mode as DrmMode, ModeTypeFlags, connector, crtc},
        input::Libinput,
        rustix::fs::OFlags,
        wayland_server::{Display, ListeningSocket, backend::GlobalId},
    },
    utils::{DeviceFd, Logical, Physical, Point, Size, Transform},
};
use tracing::{error, info, warn};

use crate::audio::SystemBridge;
use crate::auth::AuthBridge;
use crate::config::{InputSection, OutputRule, VitraConfig};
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VrrPolicy {
    Auto,
    On,
    Off,
}

impl VrrPolicy {
    fn from_opt(s: Option<&str>) -> Self {
        match s.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("on") | Some("always") | Some("true") => Self::On,
            Some("off") | Some("never") | Some("false") => Self::Off,
            _ => Self::Auto,
        }
    }
}

struct DiscoveredDisplay {
    connector: connector::Handle,
    name: String,
    mode: DrmMode,
    crtc: crtc::Handle,
    phys_mm: (i32, i32),
    scale: f64,
    explicit_origin: Option<(i32, i32)>,
    vrr_policy: VrrPolicy,
}

/// Per-monitor DRM/KMS output state (multi-monitor + hotplug capable!).
struct DrmOutputState {
    compositor: VitraDrmCompositor,
    output: Output,
    output_global: GlobalId,
    connector: connector::Handle,
    crtc: crtc::Handle,
    phys_size: Size<i32, Physical>,
    scale: f64,
    logical_origin: Point<i32, Logical>,
    vblank_pending: bool,
    vrr_supported: bool,
    vrr_policy: VrrPolicy,
    vrr_enabled: bool,
    last_primary_commit: smithay::backend::renderer::utils::CommitCounter,
}

/// IMPORTANT: Field order controls Rust drop order!
/// `rt`, `outputs`, `renderer`, `gbm`, `drm`, and `libinput` MUST be declared BEFORE `session`
/// so DRM atomic state restores while the `libseat` session still holds DRM master!
struct DrmApp {
    rt: VitraRuntime,
    outputs: Vec<DrmOutputState>,
    renderer: GlowRenderer,
    gbm: GbmDevice<DrmDeviceFd>,
    drm_node: Option<DrmNode>,
    render_formats: HashSet<DrmFormat>,
    drm: DrmDevice,
    libinput: Libinput,
    input_devices: Vec<smithay::reexports::input::Device>,
    session: LibSeatSession,
    session_active: bool,
    dpms_sleeping: bool,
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

    // 3. Discover ALL connected displays & assign unique CRTCs (honoring [[output]] rules!).
    let discovered = pick_connected_displays(&drm, &cfg.config)?;
    let render_formats: HashSet<DrmFormat> = renderer.dmabuf_formats().into_iter().collect();
    let mut drm_outputs: Vec<DrmOutputState> = Vec::with_capacity(discovered.len());
    let mut x_offset: i32 = 0;

    for disp in discovered {
        let origin: Point<i32, Logical> = match disp.explicit_origin {
            Some((x, y)) => (x, y).into(),
            None => (x_offset, 0).into(),
        };
        if let Some(out_state) = create_drm_output_state(
            &mut drm,
            &gbm,
            drm_node,
            &render_formats,
            &dh,
            &disp,
            origin,
            drm_outputs.len(),
        ) {
            let logical_w = (out_state.phys_size.w as f64 / out_state.scale).round() as i32;
            x_offset = x_offset.max(origin.x + logical_w);
            drm_outputs.push(out_state);
        }
    }

    if drm_outputs.is_empty() {
        return Err("no usable DRM displays could be initialized".into());
    }

    let primary_output = drm_outputs[0].output.clone();
    let primary_scale = drm_outputs[0].scale;
    let primary_logical_w = (drm_outputs[0].phys_size.w as f64 / primary_scale) as f32;
    let primary_logical_h = (drm_outputs[0].phys_size.h as f64 / primary_scale) as f32;

    // 4. Initialize shared Vitra runtime, secondary outputs, v4 DMA-BUF feedback, and explicit sync!
    let (sys, initial_volume) = SystemBridge::start();
    let (dbus, dbus_rx) = DbusHandle::start(cfg.replace_notifications);
    let (auth, auth_rx) = AuthBridge::new();
    let enable_xwayland = cfg.enable_xwayland || cfg.config.general.xwayland;
    let mut state = VitraState::new(
        dh.clone(),
        socket_name.clone(),
        primary_output,
        primary_logical_w,
        primary_logical_h,
        cfg.comp_mod,
        initial_volume,
        cfg.config,
        cfg.config_path.clone(),
    );
    for sec in drm_outputs.iter().skip(1) {
        state.add_secondary_output(sec.output.clone(), sec.logical_origin);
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
    rt.output_scale = primary_scale;
    rt.ipc_server = ipc_server;
    rt.ui_server = ui_server;
    rt.attach_icon_wakeup(&event_loop, |a: &mut DrmApp| &mut a.rt)?;
    rt.state.export_session_environment();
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
        match &event {
            InputEvent::DeviceAdded { device } => {
                let mut dev = device.clone();
                apply_input_device_config(&mut dev, &app.rt.state.config.input);
                app.input_devices.push(dev);
            }
            InputEvent::DeviceRemoved { device } => {
                app.input_devices.retain(|d| d != device);
            }
            _ => {}
        }
        if !app.session_active {
            return;
        }
        // Wake displays immediately from hardware DPMS sleep on any real input!
        if app.dpms_sleeping
            && !matches!(event, InputEvent::DeviceAdded { .. } | InputEvent::DeviceRemoved { .. })
        {
            wake_dpms_outputs(app);
            app.rt.last_user_activity = Instant::now();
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

    // 6. Live DRM/KMS monitor hotplug via udev (0% idle CPU!).
    match UdevBackend::new(&seat_name) {
        Ok(udev_backend) => {
            event_loop.handle().insert_source(udev_backend, |event, _, app: &mut DrmApp| {
                if app.session_active
                    && matches!(event, UdevEvent::Changed { .. } | UdevEvent::Added { .. })
                {
                    reconcile_hotplug_outputs(app);
                }
            })?;
            info!("DRM: live monitor hotplug enabled via udev");
        }
        Err(err) => warn!("DRM: udev hotplug disabled: {err}"),
    }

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
            for out in &mut app.outputs {
                if let Err(err) = out.compositor.reset_state() {
                    warn!("DRM: compositor reset_state error: {err}");
                }
                out.compositor.reset_buffers();
                out.vblank_pending = false;
                set_connector_dpms(&app.drm, out.connector, true);
            }
            if let Err(err) = app.libinput.resume() {
                error!("DRM: failed to resume libinput: {err:?}");
            }
            app.dpms_sleeping = false;
            app.session_active = true;
            app.rt.last_user_activity = Instant::now();
            app.rt.state.gamma_dirty = true;
            app.rt.mark_shell_dirty();
            app.rt.state.cursor_dirty = true;
        }
    })?;

    // 8. Per-CRTC VSync page-flip completion handler (multi-monitor!).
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
    info!(" Engine: DrmCompositor · HW Cursor · Direct Scanout · VRR · Hotplug · HW Night Light");
    info!(" Active Modifier: {m} · VT Switch: Ctrl + Alt + F1..F7");
    info!("   App Launcher : {m} + Space   · Control Center : {m} + C   · Perf HUD : {m} + P");
    info!("   Fullscreen   : {m} + F       · Lock Screen    : {m} + Shift + L");
    info!("   Terminal     : {m} + Enter   · Close / Quit   : {m} + Q / {m} + Esc");
    info!("===================================================================");

    let mut app = DrmApp {
        rt,
        outputs: drm_outputs,
        renderer,
        gbm,
        drm_node,
        render_formats,
        drm,
        libinput,
        input_devices: Vec::new(),
        session,
        session_active: true,
        dpms_sleeping: false,
    };

    if cfg.spawn_on_start {
        app.rt.state.spawn_terminal();
    }

    let mut animating = false;
    while app.rt.state.running {
        if std::mem::take(&mut app.rt.state.input_config_dirty) {
            for dev in &mut app.input_devices {
                apply_input_device_config(dev, &app.rt.state.config.input);
            }
        }
        if app.session_active && !app.dpms_sleeping && std::mem::take(&mut app.rt.state.gamma_dirty) {
            let enabled = app.rt.state.config.display.night_light;
            let temp = app.rt.state.config.display.night_light_temp;
            for out in &app.outputs {
                apply_crtc_gamma(&app.drm, out.crtc, enabled, temp);
            }
        }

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
        let timeout = if !app.session_active || app.dpms_sleeping {
            None
        } else {
            app.rt.idle_timeout_drm(animating, !any_ready, app.dpms_sleeping)
        };

        event_loop.dispatch(timeout, &mut app)?;

        if !app.session_active || app.dpms_sleeping {
            continue;
        }

        // Idle Auto-Lock & Hardware DRM DPMS Monitor Sleep (respects zwp_idle_inhibit_v1!).
        app.rt.check_idle_lock();
        if app.rt.should_dpms_sleep() {
            info!(
                "DRM: displays entering hardware DPMS power-save after {}s idle",
                app.rt.state.config.display.idle_dpms_secs
            );
            for out in &app.outputs {
                set_connector_dpms(&app.drm, out.connector, false);
            }
            app.dpms_sleeping = true;
            continue;
        }

        // Per-output DRM VRR (FreeSync / G-Sync) honoring `[[output]] vrr` policy!
        let fullscreen_game = app.rt.state.has_fullscreen()
            && !app.rt.state.shell.has_visible_overlay()
            && !app.rt.state.is_locked();
        let mut any_vrr = false;
        for (idx, out) in app.outputs.iter_mut().enumerate() {
            if !out.vrr_supported {
                continue;
            }
            let want_vrr = match out.vrr_policy {
                VrrPolicy::On => true,
                VrrPolicy::Off => false,
                VrrPolicy::Auto => idx == 0 && fullscreen_game,
            };
            if want_vrr != out.vrr_enabled {
                if out.compositor.use_vrr(want_vrr).is_ok() {
                    out.vrr_enabled = want_vrr;
                    info!(
                        "DRM: VRR on {} -> {}",
                        out.output.name(),
                        if want_vrr { "ON" } else { "OFF" }
                    );
                }
            }
            any_vrr |= out.vrr_enabled;
        }
        app.rt.vrr_active = any_vrr;

        let logical_w = (app.outputs[0].phys_size.w as f64 / app.outputs[0].scale) as f32;
        let logical_h = (app.outputs[0].phys_size.h as f64 / app.outputs[0].scale) as f32;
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

#[allow(clippy::too_many_arguments)]
fn create_drm_output_state(
    drm: &mut DrmDevice,
    gbm: &GbmDevice<DrmDeviceFd>,
    drm_node: Option<DrmNode>,
    render_formats: &HashSet<DrmFormat>,
    dh: &smithay::reexports::wayland_server::DisplayHandle,
    disp: &DiscoveredDisplay,
    origin: Point<i32, Logical>,
    idx: usize,
) -> Option<DrmOutputState> {
    let (mw, mh) = disp.mode.size();
    let phys_size: Size<i32, Physical> = (mw as i32, mh as i32).into();
    let refresh_mhz = disp.mode.vrefresh() as i32 * 1000;

    let out_mode = OutputMode {
        size: phys_size,
        refresh: refresh_mhz.max(60_000),
    };
    let output = Output::new(
        disp.name.clone(),
        PhysicalProperties {
            size: disp.phys_mm.into(),
            subpixel: Subpixel::Unknown,
            make: "Vitra".into(),
            model: disp.name.clone(),
        },
    );
    let output_global = output.create_global::<VitraState>(dh);
    output.change_current_state(
        Some(out_mode),
        Some(Transform::Normal),
        Some(OutputScale::Fractional(disp.scale)),
        Some(origin),
    );
    output.set_preferred(out_mode);

    let drm_surface = match drm.create_surface(disp.crtc, disp.mode, &[disp.connector]) {
        Ok(s) => s,
        Err(err) => {
            warn!("DRM: skipping display {} (surface error: {err})", disp.name);
            dh.remove_global::<VitraState>(output_global);
            return None;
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
            warn!("DRM: skipping display {} (DrmCompositor error: {err})", disp.name);
            dh.remove_global::<VitraState>(output_global);
            return None;
        }
    };

    let vrr_supported = matches!(
        compositor.vrr_supported(disp.connector),
        Ok(VrrSupport::Supported)
    );
    info!(
        "DRM: output #{idx} {} ({mw}x{mh} @ {} Hz, scale={:.2}x, origin=({},{}), vrr={} [{:?}]) · cursor {}x{}",
        disp.name,
        disp.mode.vrefresh(),
        disp.scale,
        origin.x,
        origin.y,
        vrr_supported,
        disp.vrr_policy,
        drm.cursor_size().w,
        drm.cursor_size().h,
    );

    Some(DrmOutputState {
        compositor,
        output,
        output_global,
        connector: disp.connector,
        crtc: disp.crtc,
        phys_size,
        scale: disp.scale,
        logical_origin: origin,
        vblank_pending: false,
        vrr_supported,
        vrr_policy: disp.vrr_policy,
        vrr_enabled: false,
        last_primary_commit: smithay::backend::renderer::utils::CommitCounter::default(),
    })
}

/// Live DRM/KMS hotplug reconciliation: attaches newly connected monitors & detaches unplugged
/// secondary monitors cleanly without restarting the compositor!
fn reconcile_hotplug_outputs(app: &mut DrmApp) {
    let Ok(res) = app.drm.resource_handles() else {
        return;
    };

    let mut connected_set: HashSet<connector::Handle> = HashSet::new();
    for &conn_h in res.connectors() {
        if let Ok(info) = app.drm.get_connector(conn_h, true) {
            if info.state() == connector::State::Connected {
                connected_set.insert(conn_h);
            }
        }
    }

    // 1. Remove any unplugged secondary outputs cleanly.
    let dh = app.rt.display.handle();
    let mut idx = 1;
    let mut changed = false;
    while idx < app.outputs.len() {
        if !connected_set.contains(&app.outputs[idx].connector) {
            let removed = app.outputs.remove(idx);
            info!("DRM hotplug: detached monitor {}", removed.output.name());
            app.rt.state.remove_secondary_output(&removed.output);
            dh.remove_global::<VitraState>(removed.output_global);
            changed = true;
        } else {
            idx += 1;
        }
    }

    // 2. Attach any newly connected monitors that are not yet tracked.
    let existing_conns: HashSet<connector::Handle> =
        app.outputs.iter().map(|o| o.connector).collect();
    let mut used_crtcs: HashSet<crtc::Handle> = app.outputs.iter().map(|o| o.crtc).collect();
    let mut next_x: i32 = app
        .outputs
        .iter()
        .map(|o| o.logical_origin.x + (o.phys_size.w as f64 / o.scale).round() as i32)
        .max()
        .unwrap_or(0);

    for &conn_h in &connected_set {
        if existing_conns.contains(&conn_h) {
            continue;
        }
        let Ok(info) = app.drm.get_connector(conn_h, false) else {
            continue;
        };
        let name = format!("{}-{}", info.interface().as_str(), info.interface_id());
        let rule = app.rt.state.config.find_output_rule(&name).cloned();
        let Some(mode) = select_mode_for_connector(info.modes(), rule.as_ref()) else {
            continue;
        };
        let Some(crtc_h) = find_free_crtc(&app.drm, &res, &info, &used_crtcs) else {
            warn!("DRM hotplug: no free CRTC for newly connected {name}");
            continue;
        };
        used_crtcs.insert(crtc_h);

        let (pw, ph) = info.size().unwrap_or((0, 0));
        let scale = rule
            .as_ref()
            .and_then(|r| r.scale)
            .unwrap_or(1.0)
            .clamp(0.5, 3.0);
        let explicit_origin = rule
            .as_ref()
            .and_then(|r| match (r.x, r.y) {
                (Some(x), Some(y)) => Some((x, y)),
                _ => None,
            });
        let origin: Point<i32, Logical> = match explicit_origin {
            Some((x, y)) => (x, y).into(),
            None => (next_x, 0).into(),
        };
        let disp = DiscoveredDisplay {
            connector: conn_h,
            name: name.clone(),
            mode,
            crtc: crtc_h,
            phys_mm: (pw as i32, ph as i32),
            scale,
            explicit_origin,
            vrr_policy: VrrPolicy::from_opt(rule.as_ref().and_then(|r| r.vrr.as_deref())),
        };
        if let Some(out_state) = create_drm_output_state(
            &mut app.drm,
            &app.gbm,
            app.drm_node,
            &app.render_formats,
            &dh,
            &disp,
            origin,
            app.outputs.len(),
        ) {
            let logical_w = (out_state.phys_size.w as f64 / out_state.scale).round() as i32;
            next_x = next_x.max(origin.x + logical_w);
            app.rt
                .state
                .add_secondary_output(out_state.output.clone(), out_state.logical_origin);
            apply_crtc_gamma(
                &app.drm,
                out_state.crtc,
                app.rt.state.config.display.night_light,
                app.rt.state.config.display.night_light_temp,
            );
            info!("DRM hotplug: attached monitor {name}");
            app.outputs.push(out_state);
            changed = true;
        }
    }

    if changed {
        app.rt.mark_shell_dirty();
        app.rt.state.cursor_dirty = true;
    }
}

fn wake_dpms_outputs(app: &mut DrmApp) {
    info!("DRM: waking displays from hardware DPMS power-save");
    for out in &mut app.outputs {
        set_connector_dpms(&app.drm, out.connector, true);
        out.vblank_pending = false;
    }
    app.dpms_sleeping = false;
    app.rt.state.gamma_dirty = true;
    app.rt.mark_shell_dirty();
    app.rt.state.cursor_dirty = true;
}

/// Toggles hardware DRM DPMS on a connector (`0 = DRM_MODE_DPMS_ON`, `3 = DRM_MODE_DPMS_OFF`).
fn set_connector_dpms(drm: &DrmDevice, conn: connector::Handle, on: bool) {
    let Ok(props) = drm.get_properties(conn) else {
        return;
    };
    for &prop_h in props.as_props_and_values().0 {
        if let Ok(info) = drm.get_property(prop_h) {
            if info.name().to_str() == Ok("DPMS") {
                let val = if on { 0u64 } else { 3u64 };
                if let Err(err) = drm.set_property(conn, prop_h, val) {
                    warn!("DRM: failed to set DPMS={} on {:?}: {err}", on, conn);
                }
                return;
            }
        }
    }
}

/// Applies Hardware Night Light color temperature (`2700K..=6500K`) directly to the CRTC's
/// hardware Gamma LUT (`0.00 ms` GPU overhead, works even during zero-copy Direct Scanout!).
fn apply_crtc_gamma(drm: &DrmDevice, crtc_h: crtc::Handle, enabled: bool, temp_kelvin: u32) {
    let gamma_len = match drm.get_crtc(crtc_h) {
        Ok(info) => info.gamma_length() as usize,
        Err(_) => return,
    };
    if gamma_len < 2 || gamma_len > 65536 {
        return;
    }
    let (mr, mg, mb) = if enabled && temp_kelvin < 6500 {
        kelvin_to_rgb(temp_kelvin)
    } else {
        (1.0, 1.0, 1.0)
    };
    let denom = (gamma_len - 1) as f64;
    let mut r = Vec::with_capacity(gamma_len);
    let mut g = Vec::with_capacity(gamma_len);
    let mut b = Vec::with_capacity(gamma_len);
    for i in 0..gamma_len {
        let base = (i as f64 / denom) * 65535.0;
        r.push((base * mr).round().clamp(0.0, 65535.0) as u16);
        g.push((base * mg).round().clamp(0.0, 65535.0) as u16);
        b.push((base * mb).round().clamp(0.0, 65535.0) as u16);
    }
    if let Err(err) = drm.set_gamma(crtc_h, &r, &g, &b) {
        warn!("DRM: set_gamma failed on CRTC {:?}: {err}", crtc_h);
    }
}

/// Tanner Helland Kelvin-to-RGB color temperature approximation (`2700K..=6500K`).
fn kelvin_to_rgb(kelvin: u32) -> (f64, f64, f64) {
    let t = (kelvin.clamp(2700, 6500) as f64) / 100.0;
    let r = 1.0_f64;
    let g = ((99.4708025861 * t.ln() - 161.1195681661) / 255.0).clamp(0.0, 1.0);
    let b = if t >= 66.0 {
        1.0
    } else {
        ((138.5177312231 * (t - 10.0).ln() - 305.0447927307) / 255.0).clamp(0.0, 1.0)
    };
    (r, g, b)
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

/// Picks the best DRM mode for a connector: honors `[[output]] mode = "WxH@Hz"`, otherwise
/// selects the highest refresh rate available at the monitor's preferred resolution!
fn select_mode_for_connector(modes: &[DrmMode], rule: Option<&OutputRule>) -> Option<DrmMode> {
    if modes.is_empty() {
        return None;
    }
    if let Some((rw, rh, rhz)) = rule.and_then(|r| r.parsed_mode()) {
        let matching: Vec<DrmMode> = modes
            .iter()
            .copied()
            .filter(|m| m.size() == (rw, rh))
            .collect();
        if !matching.is_empty() {
            return match rhz {
                Some(target_hz) => matching
                    .into_iter()
                    .min_by_key(|m| m.vrefresh().abs_diff(target_hz)),
                None => matching.into_iter().max_by_key(|m| m.vrefresh()),
            };
        }
    }
    if let Some(pref) = modes
        .iter()
        .find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED))
        .copied()
    {
        let pref_size = pref.size();
        return modes
            .iter()
            .copied()
            .filter(|m| m.size() == pref_size)
            .max_by_key(|m| m.vrefresh())
            .or(Some(pref));
    }
    modes.first().copied()
}

fn find_free_crtc(
    drm: &DrmDevice,
    res: &smithay::reexports::drm::control::ResourceHandles,
    info: &connector::Info,
    used_crtcs: &HashSet<crtc::Handle>,
) -> Option<crtc::Handle> {
    for &enc_h in info.encoders() {
        if let Ok(enc) = drm.get_encoder(enc_h) {
            if let Some(c) = enc.crtc() {
                if !used_crtcs.contains(&c) {
                    return Some(c);
                }
            }
            for c in res.filter_crtcs(enc.possible_crtcs()) {
                if !used_crtcs.contains(&c) {
                    return Some(c);
                }
            }
        }
    }
    None
}

/// Discovers ALL connected DRM displays, honoring `[[output]]` rules & assigning unique CRTCs.
fn pick_connected_displays(
    drm: &DrmDevice,
    cfg: &VitraConfig,
) -> Result<Vec<DiscoveredDisplay>, Box<dyn std::error::Error>> {
    let res = drm.resource_handles()?;
    let mut used_crtcs: HashSet<crtc::Handle> = HashSet::new();
    let mut found = Vec::new();

    for &conn_h in res.connectors() {
        let info = drm.get_connector(conn_h, false)?;
        if info.state() != connector::State::Connected {
            continue;
        }
        let name = format!("{}-{}", info.interface().as_str(), info.interface_id());
        let rule = cfg.find_output_rule(&name);
        let Some(mode) = select_mode_for_connector(info.modes(), rule) else {
            continue;
        };

        let Some(crtc_h) = find_free_crtc(drm, &res, &info, &used_crtcs) else {
            warn!("DRM: no free CRTC for connector {name}");
            continue;
        };
        used_crtcs.insert(crtc_h);

        let (pw, ph) = info.size().unwrap_or((0, 0));
        let scale = rule.and_then(|r| r.scale).unwrap_or(1.0).clamp(0.5, 3.0);
        let explicit_origin = rule.and_then(|r| match (r.x, r.y) {
            (Some(x), Some(y)) => Some((x, y)),
            _ => None,
        });
        let vrr_policy = VrrPolicy::from_opt(rule.and_then(|r| r.vrr.as_deref()));

        found.push(DiscoveredDisplay {
            connector: conn_h,
            name,
            mode,
            crtc: crtc_h,
            phys_mm: (pw as i32, ph as i32),
            scale,
            explicit_origin,
            vrr_policy,
        });
    }

    if found.is_empty() {
        Err("no connected DRM display found".into())
    } else {
        Ok(found)
    }
}

/// Applies `[input]` preferences live to a connected `libinput` pointer or touchpad device.
fn apply_input_device_config(dev: &mut smithay::reexports::input::Device, cfg: &InputSection) {
    use smithay::reexports::input::AccelProfile;

    if dev.config_accel_is_available() {
        let _ = dev.config_accel_set_speed(cfg.mouse_sensitivity.clamp(-1.0, 1.0));
        let profile = if cfg.mouse_flat_accel {
            AccelProfile::Flat
        } else {
            AccelProfile::Adaptive
        };
        if dev.config_accel_profiles().contains(&profile) {
            let _ = dev.config_accel_set_profile(profile);
        }
    }
    if dev.config_tap_finger_count() > 0 {
        let _ = dev.config_tap_set_enabled(cfg.tap_to_click);
    }
    if dev.config_scroll_has_natural_scroll() {
        let _ = dev.config_scroll_set_natural_scroll_enabled(cfg.natural_scroll);
    }
}
