//! Vitra — Native Rust Tiling Wayland Compositor with Built-in Liquid Glass Shell.
//!
//! Supports two backends out of the box (`--backend auto | winit | drm`):
//! - **Nested (`winit`)**: Safe development inside Hyprland/Wayland (default mod = `Alt`)
//! - **Bare-metal TTY (`drm`)**: Direct DRM/KMS + `libseat` + `libinput` + NVIDIA explicit sync
//!   (default mod = `Super`, `Ctrl+Alt+F1..F7` VT switching)

mod audio;
mod auth;
mod config;
mod dbus;
mod drm_backend;
mod ipc;
mod runtime;
mod screencopy;
mod state;
mod ui_server;
mod wallpaper;
mod xwayland;

use std::path::{Path, PathBuf};

use smithay::{
    backend::{
        renderer::glow::GlowRenderer,
        winit::{self, WinitEvent, WinitGraphicsBackend},
    },
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::EventLoop,
        wayland_server::{Display, ListeningSocket},
    },
    utils::Transform,
};
use tracing::{error, info};

use crate::audio::SystemBridge;
use crate::auth::AuthBridge;
use crate::config::{VitraConfig, default_config_path, load_or_create_config};
use crate::dbus::DbusHandle;
use crate::drm_backend::DrmConfig;
use crate::runtime::VitraRuntime;
use crate::state::{CompMod, VitraState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BackendChoice {
    Winit,
    Drm,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,smithay=warn")),
        )
        .init();

    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print_help();
        return Ok(());
    }

    let spawn_on_start = args.iter().any(|a| a == "--spawn");
    let enable_xwayland = args.iter().any(|a| a == "--xwayland");
    let config_path = flag_value(&args, "--config")
        .map(PathBuf::from)
        .unwrap_or_else(default_config_path);
    let config = load_or_create_config(&config_path);
    let wallpaper_path = flag_value(&args, "--wallpaper")
        .map(PathBuf::from)
        .or_else(|| config.resolved_wallpaper());
    let drm_device = flag_value(&args, "--drm-device").map(PathBuf::from);

    let backend = match flag_value(&args, "--backend").map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("drm") | Some("tty") => BackendChoice::Drm,
        Some("winit") | Some("nested") => BackendChoice::Winit,
        _ => {
            if std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some() {
                BackendChoice::Winit
            } else {
                BackendChoice::Drm
            }
        }
    };

    let comp_mod = match flag_value(&args, "--mod").map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("super") | Some("logo") => CompMod::Super,
        Some("alt") => CompMod::Alt,
        _ => match backend {
            BackendChoice::Winit => CompMod::Alt,
            BackendChoice::Drm => CompMod::Super,
        },
    };

    let replace_notifications =
        args.iter().any(|a| a == "--replace-notifications") || backend == BackendChoice::Drm;

    match backend {
        BackendChoice::Winit => run_winit(
            comp_mod,
            spawn_on_start,
            replace_notifications,
            enable_xwayland,
            wallpaper_path.as_deref(),
            config,
            config_path,
        ),
        BackendChoice::Drm => drm_backend::run(DrmConfig {
            comp_mod,
            spawn_on_start,
            replace_notifications,
            enable_xwayland,
            wallpaper_path: wallpaper_path.as_deref(),
            preferred_drm_device: drm_device.as_deref(),
            config,
            config_path,
        }),
    }
}

struct WinitApp {
    rt: VitraRuntime,
    backend: WinitGraphicsBackend<GlowRenderer>,
}

delegate_vitra_xwm!(WinitApp, |a| &mut a.rt.state);

fn run_winit(
    comp_mod: CompMod,
    spawn_on_start: bool,
    replace_notifications: bool,
    enable_xwayland: bool,
    wallpaper_path: Option<&Path>,
    config: VitraConfig,
    config_path: PathBuf,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut event_loop: EventLoop<WinitApp> = EventLoop::try_new()?;
    let mut display: Display<VitraState> = Display::new()?;
    let dh = display.handle();

    let socket = ListeningSocket::bind_auto("wayland", 1..33)?;
    let socket_name = socket
        .socket_name()
        .and_then(|s| s.to_str().map(str::to_owned))
        .expect("valid wayland socket name");

    let (mut backend, winit_evt_loop) = winit::init::<GlowRenderer>()?;
    let window_size = backend.window_size();
    let mode = Mode {
        size: window_size,
        refresh: 60_000,
    };

    let output = Output::new(
        "vitra-winit-0".to_string(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "Vitra".into(),
            model: "Nested Liquid Glass".into(),
        },
    );
    let _output_global = output.create_global::<VitraState>(&dh);
    output.change_current_state(Some(mode), Some(Transform::Flipped180), None, Some((0, 0).into()));
    output.set_preferred(mode);

    let (sys, initial_volume) = SystemBridge::start();
    let (dbus, dbus_rx) = DbusHandle::start(replace_notifications);
    let (auth, auth_rx) = AuthBridge::new();
    let enable_xwayland = enable_xwayland || config.general.xwayland;
    let mut state = VitraState::new(
        dh.clone(),
        socket_name.clone(),
        output,
        window_size.w as f32,
        window_size.h as f32,
        comp_mod,
        initial_volume,
        config,
        config_path.clone(),
    );
    state.init_dmabuf(backend.renderer());

    let (ipc_server, ui_server) = VitraRuntime::register_common_sources(
        &event_loop,
        socket,
        &mut display,
        dbus_rx,
        auth_rx,
        &socket_name,
        &config_path,
        |a: &mut WinitApp| &mut a.rt,
    )?;
    if let Some(ref srv) = ipc_server {
        state.ipc_socket_path = Some(srv.path.clone());
    }
    if let Some(ref srv) = ui_server {
        state.ui_socket_path = Some(srv.path.clone());
    }

    if enable_xwayland {
        xwayland::spawn_native_xwayland(&dh, event_loop.handle(), |a: &mut WinitApp| {
            &mut a.rt.state
        });
    }

    let mut rt = VitraRuntime::init(
        display,
        state,
        backend.renderer(),
        wallpaper_path,
        sys,
        dbus,
        auth,
    )?;
    rt.ipc_server = ipc_server;
    rt.ui_server = ui_server;
    rt.attach_icon_wakeup(&event_loop, |a: &mut WinitApp| &mut a.rt)?;
    rt.state.exec_startup_commands();

    event_loop.handle().insert_source(winit_evt_loop, |event, _, app: &mut WinitApp| {
        match event {
            WinitEvent::Resized { size, scale_factor } => {
                app.rt.output_scale = scale_factor;
                let mode = Mode { size, refresh: 60_000 };
                app.rt.state.output.change_current_state(
                    Some(mode),
                    Some(Transform::Flipped180),
                    Some(smithay::output::Scale::Fractional(scale_factor)),
                    None,
                );
                let lw = (size.w as f64 / scale_factor).round() as i32;
                let lh = (size.h as f64 / scale_factor).round() as i32;
                app.rt.state.on_output_resized(lw, lh);
            }
            WinitEvent::Redraw => {
                app.rt.state.needs_redraw = true;
            }
            WinitEvent::Focus(focused) => {
                if !focused {
                    app.rt.flush_stuck_keys();
                }
                app.rt.state.needs_redraw = true;
            }
            WinitEvent::CloseRequested => {
                app.rt.state.running = false;
            }
            WinitEvent::Input(input_evt) => {
                let phys = app.backend.window_size();
                app.rt.handle_input(input_evt, phys, |_| {});
            }
        }
    })?;

    let m = comp_mod.label();
    info!("===================================================================");
    info!(" Vitra Nested (winit) running on WAYLAND_DISPLAY={socket_name}");
    info!(" Active Modifier: {m}  (bare-metal TTY auto-selects DRM + Super)");
    info!("   App Launcher           : {m} + Space   · Control Center : {m} + C");
    info!("   Performance HUD        : {m} + P       · Lock Screen    : {m} + Shift + L");
    info!("   Test Liquid Toast      : {m} + N       · Spawn terminal : {m} + Enter");
    info!("   Fullscreen toggle      : {m} + F       · Floating       : {m} + V");
    info!("   Dynamic Workspaces     : Drag/scroll top-left pill or press {m} + 1..9");
    info!("   Close window / Quit    : {m} + Q       · {m} + Esc");
    info!("===================================================================");

    let mut app = WinitApp { rt, backend };
    if spawn_on_start {
        app.rt.state.spawn_terminal();
    }

    let mut animating = false;
    while app.rt.state.running {
        let timeout = app.rt.idle_timeout(animating);
        event_loop.dispatch(timeout, &mut app)?;

        let wsize = app.backend.window_size();
        let logical_w = (wsize.w as f64 / app.rt.output_scale) as f32;
        let logical_h = (wsize.h as f64 / app.rt.output_scale) as f32;
        app.rt.check_idle_lock();
        animating = app.rt.tick(logical_w, logical_h);

        if app.rt.state.needs_redraw {
            app.rt.state.needs_redraw = false;
            let size = app.backend.window_size();
            if size.w > 0 && size.h > 0 {
                let rendered = match app.backend.bind() {
                    Ok((renderer, mut framebuffer)) => {
                        if let Err(err) = app.rt.render_into_bound_framebuffer(
                            renderer,
                            &mut framebuffer,
                            size,
                            Transform::Flipped180,
                            false, // winit FBO 0 is Y-up
                            false, // host compositor draws cursor
                        ) {
                            error!("{err}");
                        }
                        true
                    }
                    Err(err) => {
                        error!("winit bind failed: {err}");
                        false
                    }
                };
                if rendered {
                    if let Err(err) = app.backend.submit(None) {
                        error!("winit submit failed: {err}");
                    }
                    app.rt.send_frame_callbacks();
                }
            }
        }

        app.rt.flush_and_refresh();
    }

    info!("Vitra shutting down cleanly.");
    Ok(())
}

fn flag_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| w[1].as_str())
}

fn print_help() {
    println!(
        "\
Vitra — Native Rust Tiling Wayland Compositor with Liquid Glass Shell

USAGE:
  vitra-compositor [OPTIONS]

OPTIONS:
  --backend <auto|winit|drm>  Display backend (default: auto — winit nested, drm on TTY)
  --mod <alt|super>           Primary modifier (default: alt on winit, super on drm)
  --wallpaper <path>          Custom PNG/JPEG/WebP wallpaper (aspect-cover)
  --drm-device <path>         Explicit DRM card path (e.g. /dev/dri/card2)
  --spawn                     Auto-spawn a terminal on startup
  --xwayland                  Force native XWayland enabled (default: on via vitra.toml)
  --replace-notifications     Claim org.freedesktop.Notifications even when nested
  -h, --help                  Show this help"
    );
}
