//! Core Smithay Wayland compositor state integrating `vitra-layout` and `vitra-shell`.
//!
//! Battle-tested daily-driver Wayland protocols enabled:
//! - `wl_compositor` / `wl_shm` / `zwp_linux_dmabuf_v1` / `wp_linux_drm_syncobj_manager_v1`
//! - `xdg-shell` (toplevels, fullscreen, maximize, and full `PopupManager` grabs + unconstraining)
//! - `xdg-decoration` (server-side mode for clean tiling)
//! - `wp_viewporter` + `wp_fractional_scale_manager_v1`
//! - `zwp_primary_selection_device_manager_v1` (middle-click paste)
//! - `xdg_activation_v1` (focus handoff across apps)
//! - `wp_cursor_shape_manager_v1` + client surface/hidden cursors
//! - `zwp_relative_pointer_manager_v1` + `zwp_pointer_constraints_v1` (3D apps & games)

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use smithay::{
    backend::{
        allocator::dmabuf::Dmabuf,
        drm::{DrmDeviceFd, DrmNode},
        renderer::{glow::GlowRenderer, sync::Fence},
    },
    delegate_compositor, delegate_cursor_shape, delegate_data_control, delegate_data_device,
    delegate_dmabuf, delegate_drm_syncobj, delegate_ext_data_control, delegate_fractional_scale,
    delegate_idle_inhibit, delegate_keyboard_shortcuts_inhibit, delegate_layer_shell,
    delegate_output, delegate_pointer_constraints, delegate_pointer_gestures,
    delegate_primary_selection, delegate_relative_pointer, delegate_seat, delegate_session_lock,
    delegate_shm, delegate_viewporter, delegate_xdg_activation, delegate_xdg_decoration,
    delegate_xdg_shell, delegate_xwayland_shell,
    desktop::{
        LayerSurface as DesktopLayerSurface, PopupKeyboardGrab, PopupKind, PopupManager,
        PopupPointerGrab, PopupUngrabStrategy, Space, Window, find_popup_root_surface,
        get_popup_toplevel_coords, layer_map_for_output,
    },
    input::{
        Seat, SeatHandler, SeatState,
        keyboard::{Keycode, ModifiersState, XkbConfig},
        pointer::{CursorImageStatus, PointerHandle},
    },
    output::Output,
    reexports::{
        wayland_protocols::xdg::{
            decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode,
            shell::server::xdg_toplevel,
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
            backend::{ClientData, ClientId, DisconnectReason, GlobalId, ObjectId},
            protocol::{wl_buffer, wl_output, wl_seat, wl_surface::WlSurface},
        },
    },
    utils::{IsAlive, Logical, Point, Rectangle, SERIAL_COUNTER, Serial, Size},
    wayland::{
        buffer::BufferHandler,
        compositor::{
            BufferAssignment, CompositorClientState, CompositorHandler, CompositorState,
            SurfaceAttributes, add_blocker, add_pre_commit_hook, get_parent, is_sync_subsurface,
            with_states,
        },
        cursor_shape::CursorShapeManagerState,
        dmabuf::{
            DmabufFeedbackBuilder, DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier,
        },
        drm_syncobj::{
            DrmSyncPointSource, DrmSyncobjCachedState, DrmSyncobjHandler, DrmSyncobjState,
            supports_syncobj_eventfd,
        },
        idle_inhibit::{IdleInhibitHandler, IdleInhibitManagerState},
        keyboard_shortcuts_inhibit::{
            KeyboardShortcutsInhibitHandler, KeyboardShortcutsInhibitState,
            KeyboardShortcutsInhibitor, KeyboardShortcutsInhibitorSeat,
        },
        pointer_gestures::PointerGesturesState,
        fractional_scale::{
            FractionalScaleHandler, FractionalScaleManagerState, with_fractional_scale,
        },
        output::{OutputHandler, OutputManagerState},
        pointer_constraints::{
            PointerConstraintsHandler, PointerConstraintsState, with_pointer_constraint,
        },
        relative_pointer::RelativePointerManagerState,
        selection::{
            SelectionHandler, SelectionSource, SelectionTarget,
            data_device::{
                ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
                request_data_device_client_selection, set_data_device_selection,
            },
            ext_data_control::{
                DataControlHandler as ExtDataControlHandler,
                DataControlState as ExtDataControlState,
            },
            primary_selection::{PrimarySelectionHandler, PrimarySelectionState},
            wlr_data_control::{
                DataControlHandler as WlrDataControlHandler,
                DataControlState as WlrDataControlState,
            },
        },
        session_lock::{
            LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker,
        },
        shell::{
            wlr_layer::{
                Layer as WlrLayer, LayerSurface as WlrLayerSurface, WlrLayerShellHandler,
                WlrLayerShellState,
            },
            xdg::{
                PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
                XdgToplevelSurfaceData,
                decoration::{XdgDecorationHandler, XdgDecorationState},
            },
        },
        shm::{ShmHandler, ShmState},
        viewporter::ViewporterState,
        xdg_activation::{
            XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
        },
        xwayland_shell::{XWaylandShellHandler, XWaylandShellState},
    },
    xwayland::{X11Surface, X11Wm, XWaylandClientData, XwmHandler, xwm::{Reorder, ResizeEdge, WmWindowProperty, X11Window, XwmId}},
};
use tracing::{info, warn};
use vitra_glass::{Spring2d, Tuning, vec2};
use vitra_layout::{Direction, LayoutRect, WindowId, WindowPlacement, WorkspaceManager};
use vitra_shell::LiquidShell;

use crate::config::VitraConfig;
use crate::screencopy::{PendingScreencopy, create_screencopy_global};

#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowDragKind {
    Move,
    Resize { initial_size: Size<i32, Logical> },
}

pub struct WindowDrag {
    pub id: WindowId,
    pub kind: WindowDragKind,
    pub initial_window_loc: Point<i32, Logical>,
    pub initial_pointer_loc: Point<f64, Logical>,
}

/// Primary compositor modifier key (`Alt` in nested Hyprland mode, `Super` on bare-metal TTY).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompMod {
    Alt,
    Super,
}

impl CompMod {
    #[inline]
    pub fn is_held(self, mods: &ModifiersState) -> bool {
        match self {
            CompMod::Alt => mods.alt,
            CompMod::Super => mods.logo,
        }
    }

    #[inline]
    pub fn label(self) -> &'static str {
        match self {
            CompMod::Alt => "Alt",
            CompMod::Super => "Super",
        }
    }
}

pub struct VitraState {
    pub display_handle: DisplayHandle,
    pub socket_name: String,
    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    #[allow(dead_code)]
    pub xdg_decoration_state: XdgDecorationState,
    pub shm_state: ShmState,
    pub dmabuf_state: DmabufState,
    pub dmabuf_global: Option<DmabufGlobal>,
    pub drm_syncobj_state: Option<DrmSyncobjState>,
    #[allow(dead_code)]
    pub output_manager_state: OutputManagerState,
    pub seat_state: SeatState<Self>,
    pub data_device_state: DataDeviceState,
    pub primary_selection_state: PrimarySelectionState,
    pub wlr_data_control_state: WlrDataControlState,
    pub ext_data_control_state: ExtDataControlState,
    pub keyboard_shortcuts_inhibit_state: KeyboardShortcutsInhibitState,
    #[allow(dead_code)]
    pub idle_inhibit_state: IdleInhibitManagerState,
    #[allow(dead_code)]
    pub pointer_gestures_state: PointerGesturesState,
    pub idle_inhibitors: HashSet<ObjectId>,
    pub input_config_dirty: bool,
    pub gamma_dirty: bool,
    pub xdg_activation_state: XdgActivationState,
    #[allow(dead_code)]
    pub viewporter_state: ViewporterState,
    #[allow(dead_code)]
    pub fractional_scale_state: FractionalScaleManagerState,
    #[allow(dead_code)]
    pub cursor_shape_state: CursorShapeManagerState,
    #[allow(dead_code)]
    pub relative_pointer_state: RelativePointerManagerState,
    #[allow(dead_code)]
    pub pointer_constraints_state: PointerConstraintsState,
    pub xwayland_shell_state: XWaylandShellState,
    pub layer_shell_state: WlrLayerShellState,
    pub session_lock_state: SessionLockManagerState,
    pub xwm: Option<X11Wm>,
    /// External `ext-session-lock-v1` locker state (`swaylock` / `hyprlock`).
    pub external_lock_active: bool,
    pub external_locker: Option<SessionLocker>,
    pub external_lock_surfaces: HashMap<String, LockSurface>,
    #[allow(dead_code)]
    pub blur_manager_global: GlobalId,
    #[allow(dead_code)]
    pub screencopy_global: GlobalId,
    /// `wl_surface` object IDs that requested native Liquid Glass backdrop via `org_kde_kwin_blur_manager` or `[[window_rule]]`.
    pub blurred_surfaces: HashSet<ObjectId>,
    pub pending_screencopies: Vec<PendingScreencopy>,
    pub pending_screenshots: Vec<PathBuf>,
    /// Pending explicit-sync `(Client, DrmSyncPointSource)` eventfds to register on `calloop`!
    pub pending_sync_sources: Vec<(Client, DrmSyncPointSource)>,
    /// Unmanaged X11 override-redirect windows (tooltips, dropdown menus, Wine/Steam popups).
    pub override_redirect_windows: Vec<Window>,

    pub seat: Seat<Self>,
    pub space: Space<Window>,
    pub popups: PopupManager,
    pub output: Output,
    /// All active outputs (multi-monitor DRM/KMS support; `outputs[0]` is the primary output).
    pub outputs: Vec<Output>,
    pub xwayland_display: Option<String>,
    pub ipc_socket_path: Option<PathBuf>,
    pub ui_socket_path: Option<PathBuf>,

    /// Live hot-reloadable configuration (`~/.config/vitra/vitra.toml`).
    pub config: VitraConfig,
    pub config_path: PathBuf,

    /// Modular layout engine + built-in Liquid Glass shell.
    pub layout: WorkspaceManager,
    pub shell: LiquidShell,

    /// Bidirectional tracking between `vitra-layout::WindowId` and Smithay `Window`.
    pub(crate) windows: HashMap<WindowId, Window>,
    /// Tracks Wayland toplevels that have committed at least one real non-null buffer
    /// (so an explicit null-buffer unmap removes ghost tiles cleanly!).
    mapped_toplevels: HashSet<WindowId>,
    window_springs: HashMap<WindowId, Spring2d>,
    rules_applied: HashSet<WindowId>,
    last_configured: HashMap<WindowId, (LayoutRect, bool, bool, bool)>,
    pub(crate) next_window_id: u64,
    pub cached_placements: Vec<WindowPlacement>,
    /// Live rendered placements locked 1:1 to each mapped window's actual `Space`
    /// location and committed `Window::geometry()` (never stale target rects!).
    pub rendered_placements: Vec<WindowPlacement>,
    pub windows_animating: bool,
    pub focused_title_cache: String,

    pub pointer_location: Point<f64, Logical>,
    pub cursor_status: CursorImageStatus,
    pub cursor_dirty: bool,
    pub window_drag: Option<WindowDrag>,
    pub comp_mod: CompMod,
    pub mod_held: bool,
    pub suppressed_keys: HashSet<Keycode>,
    /// Pointer buttons whose `Pressed` event was forwarded to a Wayland client
    /// (prevents stray button-release warnings when a press was consumed by the shell).
    pub client_pressed_buttons: HashSet<u32>,
    pub running: bool,
    pub needs_redraw: bool,
    /// Set whenever window layout, focus, title, or workspace occupancy changes so DRM
    /// immediately repaints focus rings & the top bar (prevents ghost focus rings on close!).
    pub shell_dirty: bool,
    /// Active harmonized dark-theme preference exported to spawned GTK/Qt/Electron apps.
    pub prefer_dark: bool,
    /// Active synchronized desktop accent color (tracks wallpaper palette when Auto-Theme is ON).
    pub accent: vitra_glass::Color,
    /// Channel feeding newly copied client clipboard text into Vitra's built-in Clipboard History.
    pub clipboard_tx: Option<smithay::reexports::calloop::channel::Sender<String>>,

    pub dmabuf_import_fn: Option<Box<dyn FnMut(Dmabuf) -> bool>>,
}

impl VitraState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        display_handle: DisplayHandle,
        socket_name: String,
        output: Output,
        width: f32,
        height: f32,
        comp_mod: CompMod,
        initial_volume: f32,
        config: VitraConfig,
        config_path: PathBuf,
    ) -> Self {
        let compositor_state = CompositorState::new::<Self>(&display_handle);
        let xdg_shell_state = XdgShellState::new::<Self>(&display_handle);
        let xdg_decoration_state = XdgDecorationState::new::<Self>(&display_handle);
        let shm_state = ShmState::new::<Self>(&display_handle, vec![]);
        let dmabuf_state = DmabufState::new();
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&display_handle);
        let data_device_state = DataDeviceState::new::<Self>(&display_handle);
        let primary_selection_state = PrimarySelectionState::new::<Self>(&display_handle);
        let wlr_data_control_state = WlrDataControlState::new::<Self, _>(
            &display_handle,
            Some(&primary_selection_state),
            |_| true,
        );
        let ext_data_control_state = ExtDataControlState::new::<Self, _>(
            &display_handle,
            Some(&primary_selection_state),
            |_| true,
        );
        let keyboard_shortcuts_inhibit_state =
            KeyboardShortcutsInhibitState::new::<Self>(&display_handle);
        let idle_inhibit_state = IdleInhibitManagerState::new::<Self>(&display_handle);
        let pointer_gestures_state = PointerGesturesState::new::<Self>(&display_handle);
        let xdg_activation_state = XdgActivationState::new::<Self>(&display_handle);
        let viewporter_state = ViewporterState::new::<Self>(&display_handle);
        let fractional_scale_state = FractionalScaleManagerState::new::<Self>(&display_handle);
        let cursor_shape_state = CursorShapeManagerState::new::<Self>(&display_handle);
        let relative_pointer_state = RelativePointerManagerState::new::<Self>(&display_handle);
        let pointer_constraints_state = PointerConstraintsState::new::<Self>(&display_handle);
        let xwayland_shell_state = XWaylandShellState::new::<Self>(&display_handle);
        let layer_shell_state = WlrLayerShellState::new::<Self>(&display_handle);
        let session_lock_state = SessionLockManagerState::new::<Self, _>(&display_handle, |_| true);
        let blur_manager_global = display_handle.create_global::<
            Self,
            wayland_protocols_plasma::blur::server::org_kde_kwin_blur_manager::OrgKdeKwinBlurManager,
            _,
        >(1, ());
        let screencopy_global = create_screencopy_global(&display_handle);

        let mut seat_state = SeatState::new();
        let mut seat = seat_state.new_wl_seat(&display_handle, "vitra-seat0");
        let xkb_layout = config.input.xkb_layout.clone();
        let repeat_rate = config.input.repeat_rate.clamp(15, 60);
        let repeat_delay = config.input.repeat_delay.clamp(150, 600);
        let xkb = XkbConfig {
            layout: xkb_layout.as_str(),
            ..XkbConfig::default()
        };
        seat.add_keyboard(xkb, repeat_delay, repeat_rate)
            .expect("failed to initialize XKB keyboard");
        seat.add_pointer();

        let mut space = Space::default();
        space.map_output(&output, (0, 0));

        let layout_cfg = config.layout.to_layout_config();
        let initial_frost = config.glass.frost.clamp(0.0, 1.0);

        Self {
            display_handle,
            socket_name,
            compositor_state,
            xdg_shell_state,
            xdg_decoration_state,
            shm_state,
            dmabuf_state,
            dmabuf_global: None,
            drm_syncobj_state: None,
            output_manager_state,
            seat_state,
            data_device_state,
            primary_selection_state,
            wlr_data_control_state,
            ext_data_control_state,
            keyboard_shortcuts_inhibit_state,
            idle_inhibit_state,
            pointer_gestures_state,
            idle_inhibitors: HashSet::new(),
            input_config_dirty: true,
            gamma_dirty: true,
            xdg_activation_state,
            viewporter_state,
            fractional_scale_state,
            cursor_shape_state,
            relative_pointer_state,
            pointer_constraints_state,
            xwayland_shell_state,
            layer_shell_state,
            session_lock_state,
            xwm: None,
            external_lock_active: false,
            external_locker: None,
            external_lock_surfaces: HashMap::new(),
            blur_manager_global,
            screencopy_global,
            blurred_surfaces: HashSet::new(),
            pending_screencopies: Vec::new(),
            pending_screenshots: Vec::new(),
            pending_sync_sources: Vec::new(),
            override_redirect_windows: Vec::new(),
            seat,
            space,
            popups: PopupManager::default(),
            outputs: vec![output.clone()],
            output,
            xwayland_display: None,
            ipc_socket_path: None,
            ui_socket_path: None,
            config,
            config_path,
            layout: WorkspaceManager::new(width.round() as i32, height.round() as i32, layout_cfg),
            shell: LiquidShell::new(width, height, initial_volume, initial_frost),
            windows: HashMap::new(),
            mapped_toplevels: HashSet::new(),
            window_springs: HashMap::new(),
            rules_applied: HashSet::new(),
            last_configured: HashMap::new(),
            next_window_id: 1,
            cached_placements: Vec::new(),
            rendered_placements: Vec::new(),
            windows_animating: false,
            focused_title_cache: String::new(),
            pointer_location: Point::from((width as f64 * 0.5, height as f64 * 0.5)),
            cursor_status: CursorImageStatus::default_named(),
            cursor_dirty: true,
            window_drag: None,
            comp_mod,
            mod_held: false,
            suppressed_keys: HashSet::new(),
            client_pressed_buttons: HashSet::new(),
            running: true,
            needs_redraw: true,
            shell_dirty: true,
            prefer_dark: true,
            accent: vitra_glass::Color::rgb(0.18, 0.56, 1.0),
            clipboard_tx: None,
            dmabuf_import_fn: None,
        }
    }

    pub fn init_dmabuf(&mut self, renderer: &GlowRenderer) {
        let formats = smithay::backend::renderer::ImportDma::dmabuf_formats(renderer);
        let global = self
            .dmabuf_state
            .create_global::<Self>(&self.display_handle, formats);
        self.dmabuf_global = Some(global);
    }

    /// Advertises `zwp_linux_dmabuf_v1` v4 with explicit `DmabufFeedback` `main_device`
    /// so hybrid iGPU/dGPU clients (Electron, Chromium, Vulkan, Wine) allocate buffers on
    /// the exact GPU driving the display!
    pub fn init_dmabuf_with_node(&mut self, renderer: &GlowRenderer, drm_node: Option<DrmNode>) {
        let formats = smithay::backend::renderer::ImportDma::dmabuf_formats(renderer);
        if let Some(node) = drm_node {
            let render_node = node
                .node_with_type(smithay::backend::drm::NodeType::Render)
                .and_then(|r| r.ok())
                .unwrap_or(node);
            if let Ok(feedback) = DmabufFeedbackBuilder::new(render_node.dev_id(), formats.clone()).build() {
                let global = self
                    .dmabuf_state
                    .create_global_with_default_feedback::<Self>(&self.display_handle, &feedback);
                self.dmabuf_global = Some(global);
                info!("Wayland: advertised zwp_linux_dmabuf_v1 v4 feedback (main_device={render_node})");
                return;
            }
        }
        self.init_dmabuf(renderer);
    }

    /// Advertises `wp_linux_drm_syncobj_manager_v1` (explicit sync) ONLY when the kernel
    /// DRM driver supports `syncobj_eventfd` (paired with `DrmSyncPointBlocker` in `new_surface`).
    pub fn init_explicit_sync(&mut self, drm_fd: DrmDeviceFd) {
        if supports_syncobj_eventfd(&drm_fd) {
            self.drm_syncobj_state = Some(DrmSyncobjState::new::<Self>(&self.display_handle, drm_fd));
            info!("Wayland: advertised wp_linux_drm_syncobj_manager_v1 (kernel eventfd explicit sync)");
        } else {
            warn!("DRM device lacks syncobj_eventfd; keeping implicit DMA-BUF sync");
        }
    }

    pub fn output_logical_size(&self) -> (i32, i32) {
        let mode = self.output.current_mode().map(|m| m.size).unwrap_or((1920, 1080).into());
        let scale = self.output.current_scale().fractional_scale();
        (
            (mode.w as f64 / scale).round() as i32,
            (mode.h as f64 / scale).round() as i32,
        )
    }

    /// Maps an additional connected DRM monitor into `Space` at its logical `origin`.
    pub fn add_secondary_output(&mut self, output: Output, origin: Point<i32, Logical>) {
        self.space.map_output(&output, origin);
        self.outputs.push(output);
    }

    /// Cleanly removes an unplugged secondary monitor from `Space` and `outputs`.
    pub fn remove_secondary_output(&mut self, output: &Output) {
        if self.outputs.len() <= 1 || &self.outputs[0] == output {
            return;
        }
        self.space.unmap_output(output);
        self.outputs.retain(|o| o != output);
        self.needs_redraw = true;
    }

    /// Combined logical `(width, height)` bounding box across all connected outputs.
    pub fn total_logical_bounds(&self) -> (f64, f64) {
        let mut max_x = 0.0_f64;
        let mut max_y = 0.0_f64;
        for out in &self.outputs {
            if let Some(geo) = self.space.output_geometry(out) {
                max_x = max_x.max((geo.loc.x + geo.size.w) as f64);
                max_y = max_y.max((geo.loc.y + geo.size.h) as f64);
            }
        }
        if max_x <= 0.0 || max_y <= 0.0 {
            let (w, h) = self.output_logical_size();
            (w as f64, h as f64)
        } else {
            (max_x, max_y)
        }
    }

    /// Returns `true` if the session is locked by either Vitra's Liquid Glass Lock Screen
    /// or an external `ext-session-lock-v1` client (`swaylock` / `hyprlock`).
    #[inline]
    pub fn is_locked(&self) -> bool {
        self.shell.is_locked() || self.external_lock_active
    }

    /// Confirms any pending `ext-session-lock-v1` `SessionLocker` after a cleared lock frame.
    pub fn confirm_external_lock_if_pending(&mut self) {
        if let Some(locker) = self.external_locker.take() {
            locker.lock();
            info!("SessionLock: confirmed ext-session-lock-v1 lock to client");
        }
    }

    /// Extracts the underlying `WlSurface` for both Wayland `xdg_toplevel` and XWayland `X11Surface` windows.
    #[inline]
    pub fn window_wl_surface(win: &Window) -> Option<WlSurface> {
        if let Some(tl) = win.toplevel() {
            Some(tl.wl_surface().clone())
        } else if let Some(x11) = win.x11_surface() {
            x11.wl_surface()
        } else {
            None
        }
    }

    /// Cleanly removes a managed Wayland or X11 window from `Space`, layout, and caches.
    pub fn remove_managed_window(&mut self, id: WindowId) {
        if let Some(win) = self.windows.remove(&id) {
            if let Some(surf) = Self::window_wl_surface(&win) {
                self.blurred_surfaces.remove(&surf.id());
            }
            self.space.unmap_elem(&win);
        }
        self.mapped_toplevels.remove(&id);
        self.window_springs.remove(&id);
        self.rules_applied.remove(&id);
        self.last_configured.remove(&id);
        self.layout.remove_window(id);
        if self.window_drag.as_ref().is_some_and(|d| d.id == id) {
            self.window_drag = None;
        }
        self.sync_layout();
    }

    /// Prunes any dead Wayland or unmapped X11 windows whose clients disconnected abruptly,
    /// guaranteeing zero empty ghost tiles in `vitra-layout`!
    pub fn prune_dead_windows(&mut self) -> bool {
        let dead: Vec<WindowId> = self
            .windows
            .iter()
            .filter_map(|(&id, win)| {
                let alive = win.alive()
                    && win.x11_surface().map(|x| x.is_mapped()).unwrap_or(true);
                (!alive).then_some(id)
            })
            .collect();
        if dead.is_empty() {
            return false;
        }
        for id in dead {
            self.remove_managed_window(id);
        }
        true
    }

    pub fn on_output_resized(&mut self, w: i32, h: i32) {
        self.layout.set_output_size(w, h);
        // Notify existing fractional-scale surfaces of the updated output scale.
        let frac_scale = self.output.current_scale().fractional_scale();
        for win in self.windows.values() {
            if let Some(tl) = win.toplevel() {
                with_states(tl.wl_surface(), |states| {
                    with_fractional_scale(states, |fs| {
                        fs.set_preferred_scale(frac_scale);
                    });
                });
            }
        }
        self.sync_layout();
    }

    #[inline]
    pub fn has_fullscreen(&self) -> bool {
        self.layout.active_fullscreen().is_some()
    }

    /// Synchronizes `Space`, `xdg_toplevel` configure sizes, and keyboard focus
    /// with the active workspace in `vitra-layout`.
    pub fn sync_layout(&mut self) {
        let placements = self.layout.active_placements();
        let visible: HashSet<WindowId> = placements.iter().map(|p| p.id).collect();

        // 1. Unmap windows belonging to inactive workspaces (or occluded by fullscreen) from `Space`.
        for (&id, win) in &self.windows {
            if !visible.contains(&id) {
                self.space.unmap_elem(win);
            }
        }

        // 2. Map & position visible windows (tiled first, then floating/fullscreen on top) and configure sizes.
        let mut focused_surface: Option<WlSurface> = None;
        let animate = self.config.layout.animate_windows;
        for pl in &placements {
            let Some(win) = self.windows.get(&pl.id).cloned() else { continue };
            let target_pos = vec2(pl.rect.x as f32, pl.rect.y as f32);
            let is_dragged = self.window_drag.as_ref().is_some_and(|d| d.id == pl.id);
            let map_pos = if animate && !is_dragged && !pl.fullscreen {
                let sp = self.window_springs.entry(pl.id).or_insert_with(|| {
                    // Subtle upward spring entrance on brand-new windows.
                    Spring2d::new(vec2(target_pos.x, target_pos.y + 18.0))
                });
                (sp.x.value.round() as i32, sp.y.value.round() as i32)
            } else {
                self.window_springs.insert(pl.id, Spring2d::new(target_pos));
                (pl.rect.x, pl.rect.y)
            };
            self.space.map_element(win.clone(), map_pos, false);
            if pl.floating || pl.fullscreen {
                self.space.raise_element(&win, false);
            }

            if let Some(toplevel) = win.toplevel() {
                if pl.focused {
                    focused_surface = Some(toplevel.wl_surface().clone());
                }
                let key = (pl.rect, pl.floating, pl.focused, pl.fullscreen);
                if self.last_configured.get(&pl.id) != Some(&key) {
                    self.last_configured.insert(pl.id, key);
                    toplevel.with_pending_state(|st| {
                        st.size = Some((pl.rect.w, pl.rect.h).into());
                        if pl.focused {
                            st.states.set(xdg_toplevel::State::Activated);
                        } else {
                            st.states.unset(xdg_toplevel::State::Activated);
                        }
                        if pl.fullscreen {
                            st.states.set(xdg_toplevel::State::Fullscreen);
                        } else {
                            st.states.unset(xdg_toplevel::State::Fullscreen);
                        }
                        if !pl.floating && !pl.fullscreen {
                            st.states.set(xdg_toplevel::State::TiledLeft);
                            st.states.set(xdg_toplevel::State::TiledRight);
                            st.states.set(xdg_toplevel::State::TiledTop);
                            st.states.set(xdg_toplevel::State::TiledBottom);
                        } else {
                            st.states.unset(xdg_toplevel::State::TiledLeft);
                            st.states.unset(xdg_toplevel::State::TiledRight);
                            st.states.unset(xdg_toplevel::State::TiledTop);
                            st.states.unset(xdg_toplevel::State::TiledBottom);
                        }
                    });
                    toplevel.send_configure();
                }
            } else if let Some(x11) = win.x11_surface() {
                if pl.focused {
                    focused_surface = x11.wl_surface();
                    if let Some(xwm) = &mut self.xwm {
                        let _ = xwm.raise_window(x11);
                    }
                }
                let key = (pl.rect, pl.floating, pl.focused, pl.fullscreen);
                if self.last_configured.get(&pl.id) != Some(&key) {
                    self.last_configured.insert(pl.id, key);
                    let _ = x11.configure(Rectangle::new(
                        (pl.rect.x, pl.rect.y).into(),
                        (pl.rect.w, pl.rect.h).into(),
                    ));
                    let _ = x11.set_activated(pl.focused);
                    let _ = x11.set_fullscreen(pl.fullscreen);
                }
            }
        }

        // Keep X11 override-redirect popups/menus stacked above normal windows.
        for or_win in &self.override_redirect_windows {
            self.space.raise_element(or_win, false);
        }

        // 3. Sync Wayland keyboard focus to the layout's focused window.
        if let Some(kb) = self.seat.get_keyboard() {
            if kb.current_focus() != focused_surface {
                let serial = SERIAL_COUNTER.next_serial();
                kb.set_focus(self, focused_surface, serial);
            }
        }

        self.cached_placements = placements;
        self.refresh_rendered_placements();
        self.refresh_focused_title();
        self.shell_dirty = true;
        self.needs_redraw = true;
    }

    /// Rebuilds [`Self::rendered_placements`] from each window's **actual** `Space`
    /// location and committed `Window::geometry()` so overlays (like the subtle tiled
    /// focus hairline) never detach, overshoot, or swing away from the real window.
    /// Returns `true` if the rendered list changed.
    pub fn refresh_rendered_placements(&mut self) -> bool {
        let suppress_focus = self.windows_animating || self.window_drag.is_some();
        let mut next = Vec::with_capacity(self.cached_placements.len());
        for pl in &self.cached_placements {
            let Some(win) = self.windows.get(&pl.id) else { continue };
            let Some(loc) = self.space.element_location(win) else { continue };
            let geo = win.geometry();
            if geo.size.w <= 0 || geo.size.h <= 0 {
                continue;
            }
            next.push(WindowPlacement {
                id: pl.id,
                rect: LayoutRect::new(loc.x, loc.y, geo.size.w, geo.size.h),
                floating: pl.floating,
                fullscreen: pl.fullscreen,
                focused: pl.focused && !suppress_focus,
            });
        }
        if next != self.rendered_placements {
            self.rendered_placements = next;
            true
        } else {
            false
        }
    }

    pub(crate) fn refresh_focused_title(&mut self) {
        self.focused_title_cache.clear();
        let Some(id) = self.layout.focused_window() else { return };
        let Some(win) = self.windows.get(&id) else { return };
        if let Some(toplevel) = win.toplevel() {
            with_states(toplevel.wl_surface(), |states| {
                if let Some(d) = states.data_map.get::<XdgToplevelSurfaceData>() {
                    let guard = d.lock().unwrap();
                    if let Some(s) = guard.title.as_deref().or(guard.app_id.as_deref()) {
                        self.focused_title_cache.push_str(s);
                    }
                }
            });
        } else if let Some(x11) = win.x11_surface() {
            let t = x11.title();
            if !t.is_empty() {
                self.focused_title_cache.push_str(&t);
            } else {
                self.focused_title_cache.push_str(&x11.class());
            }
        }
    }

    pub fn switch_workspace(&mut self, ws: u8) {
        if self.layout.switch_workspace(ws) {
            self.shell.set_active_workspace(ws);
            self.sync_layout();
            info!("Switched to workspace {ws}");
        }
    }

    pub fn move_focused_to_workspace(&mut self, ws: u8) {
        if let Some(id) = self.layout.focused_window() {
            if self.layout.move_window_to_workspace(id, ws) {
                self.sync_layout();
                info!("Moved window {:?} -> workspace {ws}", id);
            }
        }
    }

    pub fn focus_direction(&mut self, dir: Direction) {
        if self.layout.focus_direction(dir).is_some() {
            self.sync_layout();
        }
    }

    pub fn swap_direction(&mut self, dir: Direction) {
        if self.layout.swap_direction(dir) {
            self.sync_layout();
        }
    }

    pub fn resize_focused(&mut self, delta: f32) {
        if self.layout.resize_focused(delta) {
            self.sync_layout();
        }
    }

    pub fn toggle_floating_focused(&mut self) {
        if let Some(id) = self.layout.focused_window() {
            if self.layout.toggle_floating(id) {
                self.sync_layout();
            }
        }
    }

    pub fn toggle_fullscreen_focused(&mut self) {
        if let Some(id) = self.layout.focused_window() {
            if self.layout.toggle_fullscreen(id) {
                self.sync_layout();
                info!(
                    "Window {:?} fullscreen -> {}",
                    id,
                    self.layout.is_fullscreen(id)
                );
            }
        }
    }

    pub fn toggle_scratchpad(&mut self) {
        if self.layout.toggle_scratchpad() {
            self.sync_layout();
            info!("Toggled scratchpad ({} windows)", self.layout.scratchpad_count());
        }
    }

    pub fn toggle_window_in_scratchpad(&mut self) {
        if let Some(id) = self.layout.focused_window() {
            if self.layout.toggle_window_in_scratchpad(id) {
                self.sync_layout();
                info!("Moved window {:?} <-> scratchpad", id);
            }
        }
    }

    /// Applies updated `vitra.toml` settings live without restarting the compositor!
    pub fn apply_config(&mut self, cfg: VitraConfig) {
        self.layout.set_config(cfg.layout.to_layout_config());
        self.config = cfg;
        self.sync_layout();
    }

    /// Advances analytic spring-animated window positions. Returns `true` while any window is moving.
    pub fn tick_window_springs(&mut self, dt: f32) -> bool {
        if !self.config.layout.animate_windows {
            return false;
        }
        let mut moving = false;
        let tune = Tuning::new(0.24, 0.88);
        for pl in &self.cached_placements {
            if pl.fullscreen || self.window_drag.as_ref().is_some_and(|d| d.id == pl.id) {
                continue;
            }
            let Some(win) = self.windows.get(&pl.id).cloned() else { continue };
            let target = vec2(pl.rect.x as f32, pl.rect.y as f32);
            let sp = self
                .window_springs
                .entry(pl.id)
                .or_insert_with(|| Spring2d::new(target));
            let m = sp.x.step(target.x, tune, dt) | sp.y.step(target.y, tune, dt);
            if m {
                self.space
                    .map_element(win, (sp.x.value.round() as i32, sp.y.value.round() as i32), false);
                moving = true;
            }
        }
        if moving {
            self.needs_redraw = true;
        }
        if moving != self.windows_animating {
            self.windows_animating = moving;
            if self.refresh_rendered_placements() {
                self.shell_dirty = true;
            }
        }
        moving
    }

    /// Evaluates `[[window_rule]]` entries for `id` once its `app_id` / `class` or `title` is available.
    pub(crate) fn maybe_apply_window_rules(&mut self, id: WindowId) {
        if self.rules_applied.contains(&id) {
            return;
        }
        let Some(win) = self.windows.get(&id) else { return };
        let (surf_id, app_id, title) = if let Some(tl) = win.toplevel() {
            let sid = Some(tl.wl_surface().id());
            let (a, t) = with_states(tl.wl_surface(), |states| {
                states
                    .data_map
                    .get::<XdgToplevelSurfaceData>()
                    .map(|d| {
                        let g = d.lock().unwrap();
                        (
                            g.app_id.clone().unwrap_or_default(),
                            g.title.clone().unwrap_or_default(),
                        )
                    })
                    .unwrap_or_default()
            });
            (sid, a, t)
        } else if let Some(x11) = win.x11_surface() {
            let sid = x11.wl_surface().map(|s| s.id());
            (sid, x11.class(), x11.title())
        } else {
            return;
        };
        if app_id.is_empty() && title.is_empty() {
            return;
        }
        self.rules_applied.insert(id);

        let matched = self.config.match_rules(&app_id, &title);
        let mut changed = false;
        if let Some(ws) = matched.workspace {
            if self.layout.move_window_to_workspace(id, ws) {
                changed = true;
            }
        }
        if matched.floating == Some(true) && !self.layout.is_floating(id) {
            if self.layout.toggle_floating(id) {
                changed = true;
            }
        }
        if let Some(fs) = matched.fullscreen {
            if self.layout.set_fullscreen(id, fs) {
                changed = true;
            }
        }
        if let (Some(blur), Some(sid)) = (matched.glass_blur, surf_id) {
            if blur && self.config.glass.app_blur {
                if self.blurred_surfaces.insert(sid) {
                    info!("Window Rule: enabled native Liquid Glass blur for `{app_id}`");
                    self.needs_redraw = true;
                }
            } else if !blur {
                self.blurred_surfaces.remove(&sid);
            }
        }
        if changed {
            self.sync_layout();
        }
    }

    /// Serializes all tracked windows into JSON for `vitrac windows`.
    pub fn windows_json(&self) -> serde_json::Value {
        let active_focused = self.layout.focused_window();
        let mut list = Vec::with_capacity(self.windows.len());
        for (&id, win) in &self.windows {
            let (app_id, title, blurred, is_x11) = if let Some(tl) = win.toplevel() {
                let b = self.blurred_surfaces.contains(&tl.wl_surface().id());
                let (a, t) = with_states(tl.wl_surface(), |states| {
                    states
                        .data_map
                        .get::<XdgToplevelSurfaceData>()
                        .map(|d| {
                            let g = d.lock().unwrap();
                            (
                                g.app_id.clone().unwrap_or_default(),
                                g.title.clone().unwrap_or_default(),
                            )
                        })
                        .unwrap_or_default()
                });
                (a, t, b, false)
            } else if let Some(x11) = win.x11_surface() {
                let b = x11
                    .wl_surface()
                    .is_some_and(|s| self.blurred_surfaces.contains(&s.id()));
                (x11.class(), x11.title(), b, true)
            } else {
                (String::new(), String::new(), false, false)
            };
            let rect = self
                .cached_placements
                .iter()
                .find(|p| p.id == id)
                .map(|p| [p.rect.x, p.rect.y, p.rect.w, p.rect.h]);
            list.push(serde_json::json!({
                "id": id.0,
                "workspace": self.layout.workspace_of(id),
                "app_id": app_id,
                "title": title,
                "rect": rect,
                "floating": self.layout.is_floating(id),
                "fullscreen": self.layout.is_fullscreen(id),
                "focused": active_focused == Some(id),
                "glass_blur": blurred,
                "xwayland": is_x11,
            }));
        }
        serde_json::Value::Array(list)
    }

    /// Executes `general.exec_once` commands from `vitra.toml` once at startup.
    pub fn exec_startup_commands(&self) {
        for cmd in &self.config.general.exec_once {
            if !cmd.trim().is_empty() {
                self.launch_app(cmd, false);
            }
        }
    }

    pub fn find_window_id(&self, win: &Window) -> Option<WindowId> {
        self.windows.iter().find_map(|(&id, w)| (w == win).then_some(id))
    }

    pub fn find_window_id_by_surface(&self, surface: &WlSurface) -> Option<WindowId> {
        self.windows.iter().find_map(|(&id, w)| {
            Self::window_wl_surface(w)
                .is_some_and(|s| &s == surface)
                .then_some(id)
        })
    }

    pub fn focused_is_floating(&self) -> bool {
        self.layout
            .focused_window()
            .is_some_and(|id| self.layout.is_floating(id))
    }

    pub fn surface_under(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        // When externally locked (`ext-session-lock-v1`), route pointer strictly to the lock surface!
        if self.external_lock_active {
            for out in &self.outputs {
                if let Some(geo) = self.space.output_geometry(out) {
                    if pos.x >= geo.loc.x as f64
                        && pos.y >= geo.loc.y as f64
                        && pos.x < (geo.loc.x + geo.size.w) as f64
                        && pos.y < (geo.loc.y + geo.size.h) as f64
                    {
                        if let Some(ls) = self.external_lock_surfaces.get(&out.name()) {
                            return Some((ls.wl_surface().clone(), geo.loc.to_f64()));
                        }
                    }
                }
            }
            return None;
        }
        if self.shell.is_locked() {
            return None;
        }

        // 1. Check `Overlay` and `Top` wlr-layer-shell surfaces above normal windows.
        for out in &self.outputs {
            if let Some(geo) = self.space.output_geometry(out) {
                let rel = pos - geo.loc.to_f64();
                let map = layer_map_for_output(out);
                for layer in [WlrLayer::Overlay, WlrLayer::Top] {
                    if let Some(ls) = map.layer_under(layer, rel) {
                        if let Some(lgeo) = map.layer_geometry(ls) {
                            if let Some((s, sloc)) = ls.surface_under(
                                rel - lgeo.loc.to_f64(),
                                smithay::desktop::WindowSurfaceType::ALL,
                            ) {
                                return Some((s, (geo.loc + lgeo.loc + sloc).to_f64()));
                            }
                        }
                    }
                }
            }
        }

        // 2. Normal Wayland & XWayland windows in `Space`.
        if let Some(hit) = self.space.element_under(pos).and_then(|(window, location)| {
            window
                .surface_under(pos - location.to_f64(), smithay::desktop::WindowSurfaceType::ALL)
                .map(|(s, surface_loc)| (s, (location + surface_loc).to_f64()))
        }) {
            return Some(hit);
        }

        // 3. Check `Bottom` and `Background` wlr-layer-shell surfaces underneath windows.
        for out in &self.outputs {
            if let Some(geo) = self.space.output_geometry(out) {
                let rel = pos - geo.loc.to_f64();
                let map = layer_map_for_output(out);
                for layer in [WlrLayer::Bottom, WlrLayer::Background] {
                    if let Some(ls) = map.layer_under(layer, rel) {
                        if let Some(lgeo) = map.layer_geometry(ls) {
                            if let Some((s, sloc)) = ls.surface_under(
                                rel - lgeo.loc.to_f64(),
                                smithay::desktop::WindowSurfaceType::ALL,
                            ) {
                                return Some((s, (geo.loc + lgeo.loc + sloc).to_f64()));
                            }
                        }
                    }
                }
            }
        }
        None
    }

    pub fn focus_window_under(&mut self, pos: Point<f64, Logical>) {
        if let Some((window, _)) = self.space.element_under(pos).map(|(w, l)| (w.clone(), l)) {
            if let Some(id) = self.find_window_id(&window) {
                self.layout.set_focus(Some(id));
                self.sync_layout();
            }
        }
    }

    pub fn close_focused_window(&mut self) {
        let Some(id) = self.layout.focused_window() else { return };
        if let Some(window) = self.windows.get(&id) {
            if let Some(toplevel) = window.toplevel() {
                toplevel.send_close();
            } else if let Some(x11) = window.x11_surface() {
                let _ = x11.close();
            }
        }
    }

    /// Ensures a newly created popup stays within the active output's logical bounds.
    fn unconstrain_popup(&self, popup: &PopupSurface) {
        let Ok(root) = find_popup_root_surface(&PopupKind::Xdg(popup.clone())) else {
            return;
        };
        let Some(window) = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == &root))
        else {
            return;
        };
        let Some(output_geo) = self.space.output_geometry(&self.output) else { return };
        let Some(window_geo) = self.space.element_geometry(window) else { return };

        let mut target: Rectangle<i32, Logical> = output_geo;
        target.loc -= get_popup_toplevel_coords(&PopupKind::Xdg(popup.clone()));
        target.loc -= window_geo.loc;

        popup.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(target);
        });
    }

    /// Activates any pending pointer constraint (lock / confine) on the focused pointer surface.
    pub fn maybe_activate_pointer_constraint(&self, surface: &WlSurface) {
        let Some(pointer) = self.seat.get_pointer() else { return };
        with_pointer_constraint(surface, &pointer, |constraint| {
            if let Some(constraint) = constraint {
                if !constraint.is_active() {
                    constraint.activate();
                }
            }
        });
    }

    /// Returns `true` if the current pointer surface has an active locked pointer constraint.
    pub fn has_locked_pointer(&self) -> bool {
        let Some(pointer) = self.seat.get_pointer() else { return false };
        let Some(focus) = pointer.current_focus() else { return false };
        let mut locked = false;
        with_pointer_constraint(&focus, &pointer, |constraint| {
            if let Some(c) = constraint {
                if c.is_active()
                    && matches!(
                        &*c,
                        smithay::wayland::pointer_constraints::PointerConstraint::Locked(_)
                    )
                {
                    locked = true;
                }
            }
        });
        locked
    }

    /// Populates `out` with native Liquid Glass backdrop panels for every visible
    /// Wayland window that requested blur via `org_kde_kwin_blur_manager` or `[[window_rule]]`
    /// (plus Vitra's synchronized Liquid Glass terminals!).
    pub fn collect_blurred_window_glass(&self, out: &mut Vec<vitra_glass::Glass>) {
        out.clear();
        if !self.config.glass.app_blur {
            return;
        }
        let radius = self.config.glass.window_corner_radius.clamp(0.0, 24.0);
        for pl in &self.cached_placements {
            let Some(win) = self.windows.get(&pl.id) else { continue };
            let Some(surf) = Self::window_wl_surface(win) else { continue };
            let auto_term_blur = if let Some(tl) = win.toplevel() {
                with_states(tl.wl_surface(), |states| {
                    states
                        .data_map
                        .get::<XdgToplevelSurfaceData>()
                        .and_then(|d| {
                            d.lock().ok().and_then(|g| {
                                g.app_id.as_deref().map(|a| {
                                    matches!(
                                        a.to_ascii_lowercase().as_str(),
                                        "foot" | "footclient" | "kitty" | "ghostty" | "alacritty"
                                    )
                                })
                            })
                        })
                        .unwrap_or(false)
                })
            } else {
                false
            };
            if self.blurred_surfaces.contains(&surf.id()) || auto_term_blur {
                let (x, y) = self
                    .window_springs
                    .get(&pl.id)
                    .map(|sp| (sp.x.value, sp.y.value))
                    .unwrap_or((pl.rect.x as f32, pl.rect.y as f32));
                let geo = win.geometry();
                let (bw, bh) = if geo.size.w > 0 && geo.size.h > 0 {
                    (geo.size.w as f32, geo.size.h as f32)
                } else {
                    (pl.rect.w as f32, pl.rect.h as f32)
                };
                let r = vitra_glass::Rect::from_min_size(
                    vitra_glass::vec2(x, y),
                    vitra_glass::vec2(bw, bh),
                );
                let corner = if pl.fullscreen {
                    vitra_glass::Corner::Radius(0.0)
                } else {
                    vitra_glass::Corner::Radius(radius)
                };
                out.push(
                    vitra_glass::Glass::new(r, corner, vitra_glass::Material::REGULAR)
                        .id(10_000 + pl.id.0),
                );
            }
        }
    }

    /// Runtime directory for Vitra's generated terminal configs (avoids triggering
    /// `inotify` hot-reload on `~/.config/vitra/vitra.toml`!).
    fn terminal_config_dir() -> PathBuf {
        std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"))
    }

    /// Generates synchronized Liquid Glass configs for `foot` (`alpha=0.0`) & `kitty`
    /// (`background_opacity 0.0`) so Vitra's compositor Liquid Glass IS the terminal background,
    /// with readable Dark/Light + dynamic wallpaper-accent palette (free of host Caelestia overrides).
    pub fn sync_terminal_theme(&self) {
        let dir = Self::terminal_config_dir();
        let _ = std::fs::create_dir_all(&dir);

        let user_shell = std::env::var("SHELL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "/bin/sh".to_string());
        let acc = self.accent;
        let hex = |c: vitra_glass::Color| -> String {
            format!(
                "{:02x}{:02x}{:02x}",
                (c.r.clamp(0.0, 1.0) * 255.0).round() as u8,
                (c.g.clamp(0.0, 1.0) * 255.0).round() as u8,
                (c.b.clamp(0.0, 1.0) * 255.0).round() as u8,
            )
        };
        let acc_hex = hex(acc);
        let acc_soft_hex = hex(acc.lerp(vitra_glass::Color::WHITE, 0.25));

        let (fg, bg, sel_bg, sel_fg, c0, c7, c8, c15) = if self.prefer_dark {
            ("f2f5fa", "0b1019", acc_hex.as_str(), "ffffff", "1e2532", "dde4f0", "6b778d", "ffffff")
        } else {
            ("141a24", "f4f7fc", acc_hex.as_str(), "ffffff", "141a24", "4a5568", "68758a", "0b0f17")
        };

        let foot_ini = format!(
            "# Auto-generated by Vitra (Liquid Glass synchronized terminal)\n\
             shell={user_shell}\n\
             title=Vitra Terminal\n\
             font=JetBrains Mono Nerd Font:size=11.5\n\
             pad=18x16\n\
             dpi-aware=no\n\
             \n\
             [scrollback]\n\
             lines=10000\n\
             \n\
             [cursor]\n\
             style=beam\n\
             beam-thickness=1.6\n\
             \n\
             [colors-dark]\n\
             alpha=0.0\n\
             foreground={fg}\n\
             background={bg}\n\
             cursor={bg} {acc_hex}\n\
             selection-foreground={sel_fg}\n\
             selection-background={sel_bg}\n\
             regular0={c0}\n\
             regular1=f25f5c\n\
             regular2=42d392\n\
             regular3=f7b84b\n\
             regular4={acc_hex}\n\
             regular5=c084fc\n\
             regular6={acc_soft_hex}\n\
             regular7={c7}\n\
             bright0={c8}\n\
             bright1=ff7b78\n\
             bright2=67e8ae\n\
             bright3=ffd075\n\
             bright4={acc_soft_hex}\n\
             bright5=d8b4fe\n\
             bright6={acc_soft_hex}\n\
             bright7={c15}\n"
        );
        let _ = std::fs::write(dir.join("vitra-foot-glass.ini"), foot_ini);

        let kitty_conf = format!(
            "# Auto-generated by Vitra (Liquid Glass synchronized terminal)\n\
             shell {user_shell}\n\
             font_family JetBrains Mono Nerd Font\n\
             font_size 11.5\n\
             window_padding_width 16\n\
             background_opacity 0.0\n\
             foreground #{fg}\n\
             background #{bg}\n\
             cursor #{acc_hex}\n\
             selection_foreground #{sel_fg}\n\
             selection_background #{sel_bg}\n\
             color4 #{acc_hex}\n\
             color6 #{acc_soft_hex}\n"
        );
        let _ = std::fs::write(dir.join("vitra-kitty-glass.conf"), kitty_conf);
    }

    fn apply_session_env(&self, cmd: &mut Command) {
        // Strip leaked host compositor IPC variables so nested/migrated apps stay strictly inside Vitra!
        cmd.env_remove("HYPRLAND_INSTANCE_SIGNATURE")
            .env_remove("HYPRLAND_CMD")
            .env_remove("SWAYSOCK")
            .env_remove("I3SOCK")
            .env_remove("NIRI_SOCKET")
            .env("VITRA_SESSION", "1")
            .env("WAYLAND_DISPLAY", &self.socket_name)
            .env("XDG_SESSION_TYPE", "wayland")
            .env("XDG_CURRENT_DESKTOP", "Vitra")
            .env("ELECTRON_OZONE_PLATFORM_HINT", "auto")
            .env("NIXOS_OZONE_WL", "1")
            .env("GDK_BACKEND", "wayland,x11")
            .env("QT_QPA_PLATFORM", "wayland;xcb")
            .env("SDL_VIDEODRIVER", "wayland,x11")
            .env("MOZ_ENABLE_WAYLAND", "1")
            .env("_JAVA_AWT_WM_NONREPARENTING", "1")
            .env(
                "GTK_THEME",
                if self.prefer_dark { "adw-gtk3-dark" } else { "adw-gtk3" },
            )
            .env("XCURSOR_SIZE", self.config.general.cursor_size.clamp(18, 48).to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(ipc) = &self.ipc_socket_path {
            cmd.env("VITRA_IPC_SOCK", ipc);
        }
        if let Some(ui) = &self.ui_socket_path {
            cmd.env("VITRA_UI_SOCK", ui);
        }
        if let Some(d) = &self.xwayland_display {
            cmd.env("DISPLAY", d);
        } else {
            cmd.env_remove("DISPLAY");
        }
    }

    /// Returns `true` when any client (e.g. fullscreen video/game) holds a `zwp_idle_inhibitor_v1`.
    #[allow(dead_code)]
    #[inline]
    pub fn is_idle_inhibited(&self) -> bool {
        !self.idle_inhibitors.is_empty()
    }

    /// Returns `true` when the currently keyboard-focused surface has an active
    /// `zwp_keyboard_shortcuts_inhibitor_v1` (e.g. QEMU/VirtualBox/Sunshine/game).
    pub fn shortcuts_inhibited_for_focused(&self) -> bool {
        let Some(kb) = self.seat.get_keyboard() else {
            return false;
        };
        let Some(surf) = kb.current_focus() else {
            return false;
        };
        self.seat
            .keyboard_shortcuts_inhibitor_for_surface(&surf)
            .is_some_and(|inh| inh.is_active())
    }

    /// Propagates Vitra's Wayland/XWayland/IPC environment to `dbus` and `systemd --user`
    /// on a background thread so portals, polkit agents, and user services work seamlessly.
    pub fn export_session_environment(&self) {
        let wd = self.socket_name.clone();
        let x11 = self.xwayland_display.clone();
        let ipc = self.ipc_socket_path.clone();
        let ui = self.ui_socket_path.clone();
        std::thread::spawn(move || {
            let mut cmd = Command::new("dbus-update-activation-environment");
            cmd.arg("--systemd")
                .arg(format!("WAYLAND_DISPLAY={wd}"))
                .arg("XDG_CURRENT_DESKTOP=Vitra")
                .arg("XDG_SESSION_TYPE=wayland");
            if let Some(d) = x11 {
                cmd.arg(format!("DISPLAY={d}"));
            }
            if let Some(p) = ipc {
                cmd.arg(format!("VITRA_IPC_SOCK={}", p.display()));
            }
            if let Some(p) = ui {
                cmd.arg(format!("VITRA_UI_SOCK={}", p.display()));
            }
            let _ = cmd
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        });
    }

    pub fn spawn_terminal(&self) {
        self.sync_terminal_theme();
        let cfg_dir = Self::terminal_config_dir();
        let configured = self.config.general.terminal.as_str();
        let candidates = [configured, "foot", "kitty"];
        for bin in candidates {
            if bin.is_empty() {
                continue;
            }
            let mut cmd = Command::new(bin);
            match bin {
                "foot" => {
                    let p = cfg_dir.join("vitra-foot-glass.ini");
                    if p.is_file() {
                        cmd.arg("--config").arg(p);
                    }
                }
                "kitty" => {
                    let p = cfg_dir.join("vitra-kitty-glass.conf");
                    if p.is_file() {
                        cmd.arg("--config").arg(p);
                    }
                }
                _ => {}
            }
            self.apply_session_env(&mut cmd);
            match cmd.spawn() {
                Ok(_) => {
                    info!("Spawned Liquid Glass `{bin}` on WAYLAND_DISPLAY={}", self.socket_name);
                    return;
                }
                Err(_) => continue,
            }
        }
        warn!(
            "Could not spawn terminal — launch any Wayland app with WAYLAND_DISPLAY={}",
            self.socket_name
        );
    }

    /// Launches a `.desktop` application directly inside Vitra's Wayland + XWayland session.
    pub fn launch_app(&self, exec: &str, terminal: bool) {
        let mut cmd = if terminal {
            self.sync_terminal_theme();
            let cfg_dir = Self::terminal_config_dir();
            let bin = self.config.general.terminal.as_str();
            let mut c = Command::new(bin);
            if bin == "foot" {
                let p = cfg_dir.join("vitra-foot-glass.ini");
                if p.is_file() {
                    c.arg("--config").arg(p);
                }
            } else if bin == "kitty" {
                let p = cfg_dir.join("vitra-kitty-glass.conf");
                if p.is_file() {
                    c.arg("--config").arg(p);
                }
            }
            c.args(["-e", "sh", "-c", exec]);
            c
        } else {
            let mut c = Command::new("sh");
            c.args(["-c", exec]);
            c
        };
        self.apply_session_env(&mut cmd);
        match cmd.spawn() {
            Ok(_) => info!(
                "Launched `{exec}` on WAYLAND_DISPLAY={} DISPLAY={}",
                self.socket_name,
                self.xwayland_display.as_deref().unwrap_or("<none>")
            ),
            Err(err) => warn!("Failed to launch `{exec}`: {err}"),
        }
    }

    /// Sets Vitra's compositor-owned clipboard selection from Clipboard History (zero daemons!).
    pub fn set_compositor_clipboard(&mut self, text: String) {
        self.shell.push_clipboard_entry(text.clone());
        set_data_device_selection(
            &self.display_handle,
            &self.seat,
            vec![
                "text/plain;charset=utf-8".into(),
                "text/plain".into(),
                "UTF8_STRING".into(),
            ],
            Some(text),
        );
    }
}

impl CompositorHandler for VitraState {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        if let Some(cs) = client.get_data::<ClientState>() {
            &cs.compositor_state
        } else if let Some(xwl) = client.get_data::<XWaylandClientData>() {
            &xwl.compositor_state
        } else {
            panic!("unknown Wayland client data attached to client")
        }
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        // Attach a zero-busy-wait kernel eventfd explicit-sync blocker (`DrmSyncPointBlocker`)
        // to every surface that uses `wp_linux_drm_syncobj_manager_v1` (NVIDIA Electron/Chromium/Vulkan!).
        add_pre_commit_hook::<Self, _>(surface, |state, _dh, surface| {
            let maybe_acquire = with_states(surface, |states| {
                let mut cached = states.cached_state.get::<DrmSyncobjCachedState>();
                cached.pending().acquire_point.clone()
            });
            if let Some(acquire) = maybe_acquire {
                if !acquire.is_signaled() {
                    if let Some(client) = surface.client() {
                        match acquire.generate_blocker() {
                            Ok((blocker, source)) => {
                                add_blocker(surface, blocker);
                                state.pending_sync_sources.push((client, source));
                            }
                            Err(err) => {
                                warn!("Explicit sync: generate_blocker failed: {err}");
                            }
                        }
                    }
                }
            }
        });
    }

    fn commit(&mut self, surface: &WlSurface) {
        smithay::backend::renderer::utils::on_commit_buffer_handler::<Self>(surface);
        if !is_sync_subsurface(surface) {
            let mut root = surface.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }
            if let Some(window) = self
                .space
                .elements()
                .find(|w| Self::window_wl_surface(w).as_ref() == Some(&root))
            {
                window.on_commit();
            }
        }

        // Update popup commits and initial popup configures.
        self.popups.commit(surface);
        if let Some(PopupKind::Xdg(ref popup)) = self.popups.find_popup(surface) {
            let initial_configure_sent = with_states(surface, |states| {
                states
                    .data_map
                    .get::<smithay::wayland::shell::xdg::XdgPopupSurfaceData>()
                    .map(|d| d.lock().unwrap().initial_configure_sent)
                    .unwrap_or(false)
            });
            if !initial_configure_sent {
                let _ = popup.send_configure();
            }
        }

        // Update wlr-layer-shell initial configure & arrangement.
        for out in &self.outputs {
            let mut map = layer_map_for_output(out);
            let layer_surf = map.layers().find(|l| l.wl_surface() == surface).cloned();
            if let Some(layer_surf) = layer_surf {
                let initial_configure_sent = with_states(surface, |states| {
                    states
                        .data_map
                        .get::<smithay::wayland::shell::wlr_layer::LayerSurfaceData>()
                        .map(|d| d.lock().unwrap().initial_configure_sent)
                        .unwrap_or(false)
                });
                if !initial_configure_sent {
                    layer_surf.layer_surface().send_configure();
                }
                map.arrange();
            }
        }

        // Send initial toplevel configure if not sent yet, detect null-buffer unmap, and refresh title.
        let matching = self
            .windows
            .iter()
            .find_map(|(&id, w)| {
                w.toplevel()
                    .is_some_and(|t| t.wl_surface() == surface)
                    .then(|| (id, w.clone()))
            });
        if let Some((id, window)) = matching {
            let buffer_state = with_states(surface, |states| {
                let mut attrs = states.cached_state.get::<SurfaceAttributes>();
                match attrs.current().buffer {
                    Some(BufferAssignment::NewBuffer(_)) => 1u8,
                    Some(BufferAssignment::Removed) => 2u8,
                    None => 0u8,
                }
            });
            if buffer_state == 1 {
                self.mapped_toplevels.insert(id);
            } else if buffer_state == 2 && self.mapped_toplevels.contains(&id) {
                // Client explicitly attached a null buffer to unmap/hide this window
                // (e.g. closing to tray or dismissing a dialog) — remove tile immediately!
                self.remove_managed_window(id);
                return;
            }

            if let Some(toplevel) = window.toplevel() {
                let initial_configure_sent = with_states(surface, |states| {
                    states
                        .data_map
                        .get::<XdgToplevelSurfaceData>()
                        .map(|d| d.lock().unwrap().initial_configure_sent)
                        .unwrap_or(false)
                });
                if !initial_configure_sent {
                    toplevel.send_configure();
                }
            }
            if self.layout.focused_window() == Some(id) {
                let prev_len = self.focused_title_cache.len();
                let prev = self.focused_title_cache.clone();
                self.refresh_focused_title();
                if self.focused_title_cache.len() != prev_len || self.focused_title_cache != prev {
                    self.shell_dirty = true;
                }
            }
            if self.refresh_rendered_placements() {
                self.shell_dirty = true;
            }
            self.maybe_apply_window_rules(id);
        }

        // Mark cursor dirty if this surface is currently used as a client pointer cursor.
        if let CursorImageStatus::Surface(ref cur_surf) = self.cursor_status {
            if cur_surf == surface {
                self.cursor_dirty = true;
            }
        }

        self.needs_redraw = true;
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        self.blurred_surfaces.remove(&surface.id());
        if let Some(id) = self.find_window_id_by_surface(surface) {
            self.remove_managed_window(id);
        }
    }
}

impl BufferHandler for VitraState {
    fn buffer_destroyed(&mut self, _buffer: &wl_buffer::WlBuffer) {}
}

impl ShmHandler for VitraState {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl DmabufHandler for VitraState {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(
        &mut self,
        _global: &DmabufGlobal,
        dmabuf: Dmabuf,
        notifier: ImportNotifier,
    ) {
        let ok = self
            .dmabuf_import_fn
            .as_mut()
            .map(|f| f(dmabuf))
            .unwrap_or(true);
        if ok {
            let _ = notifier.successful::<Self>();
        } else {
            notifier.failed();
        }
    }
}

impl DrmSyncobjHandler for VitraState {
    fn drm_syncobj_state(&mut self) -> Option<&mut DrmSyncobjState> {
        self.drm_syncobj_state.as_mut()
    }
}

impl XdgShellHandler for VitraState {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let frac_scale = self.output.current_scale().fractional_scale();
        with_states(surface.wl_surface(), |states| {
            with_fractional_scale(states, |fs| {
                fs.set_preferred_scale(frac_scale);
            });
        });

        let id = WindowId(self.next_window_id);
        self.next_window_id += 1;

        let window = Window::new_wayland_window(surface);
        self.windows.insert(id, window);
        self.layout.insert_window(id);
        self.sync_layout();
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        self.unconstrain_popup(&surface);
        let kind = PopupKind::Xdg(surface);
        if let Err(err) = self.popups.track_popup(kind) {
            warn!("Failed to track xdg_popup: {err:?}");
        }
        self.needs_redraw = true;
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        self.blurred_surfaces.remove(&surface.wl_surface().id());
        if let Some(id) = self.find_window_id_by_surface(surface.wl_surface()) {
            self.remove_managed_window(id);
        }
    }

    fn fullscreen_request(
        &mut self,
        surface: ToplevelSurface,
        _output: Option<wl_output::WlOutput>,
    ) {
        if let Some(id) = self.find_window_id_by_surface(surface.wl_surface()) {
            self.layout.set_fullscreen(id, true);
            self.sync_layout();
        } else {
            surface.send_configure();
        }
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        if let Some(id) = self.find_window_id_by_surface(surface.wl_surface()) {
            self.layout.set_fullscreen(id, false);
            self.sync_layout();
        }
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        // In a BSP tiler, tiled windows fill their assigned tile cleanly; acknowledge configure.
        surface.send_configure();
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        surface.send_configure();
    }

    fn grab(&mut self, surface: PopupSurface, seat: wl_seat::WlSeat, serial: Serial) {
        let seat = Seat::from_resource(&seat).unwrap_or_else(|| self.seat.clone());
        let kind = PopupKind::Xdg(surface);
        let Ok(root) = find_popup_root_surface(&kind) else {
            return;
        };
        if let Ok(mut grab) = self.popups.grab_popup(root, kind, &seat, serial) {
            if let Some(keyboard) = seat.get_keyboard() {
                if keyboard.is_grabbed()
                    && !(keyboard.has_grab(serial)
                        || keyboard.has_grab(grab.previous_serial().unwrap_or(serial)))
                {
                    grab.ungrab(PopupUngrabStrategy::All);
                    return;
                }
                keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
            }
            if let Some(pointer) = seat.get_pointer() {
                if pointer.is_grabbed()
                    && !(pointer.has_grab(serial)
                        || pointer.has_grab(grab.previous_serial().unwrap_or(serial)))
                {
                    grab.ungrab(PopupUngrabStrategy::All);
                    return;
                }
                pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, smithay::input::pointer::Focus::Keep);
            }
        }
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        self.unconstrain_popup(&surface);
        surface.send_repositioned(token);
        self.needs_redraw = true;
    }
}

impl XdgDecorationHandler for VitraState {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(DecorationMode::ServerSide);
        });
        toplevel.send_configure();
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, _mode: DecorationMode) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(DecorationMode::ServerSide);
        });
        toplevel.send_configure();
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(DecorationMode::ServerSide);
        });
        toplevel.send_configure();
    }
}

impl SeatHandler for VitraState {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        self.cursor_status = image;
        self.cursor_dirty = true;
        self.needs_redraw = true;
    }

    fn focus_changed(&mut self, _seat: &Seat<Self>, _focused: Option<&Self::KeyboardFocus>) {}
}

impl SelectionHandler for VitraState {
    type SelectionUserData = Option<String>;

    fn new_selection(
        &mut self,
        ty: SelectionTarget,
        source: Option<SelectionSource>,
        seat: Seat<Self>,
    ) {
        if ty != SelectionTarget::Clipboard {
            return;
        }
        let Some(src) = source else { return };
        let Some(tx) = self.clipboard_tx.clone() else { return };
        let mimes = src.mime_types();
        let wanted = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"]
            .into_iter()
            .find(|m| mimes.iter().any(|avail| avail == m));
        let Some(mime) = wanted else { return };

        if let Ok((r_fd, w_fd)) = smithay::reexports::rustix::pipe::pipe() {
            if request_data_device_client_selection(&seat, mime.to_string(), w_fd).is_ok() {
                std::thread::spawn(move || {
                    use std::io::Read;
                    let mut file = std::fs::File::from(r_fd);
                    let mut buf = Vec::with_capacity(256);
                    let mut chunk = [0u8; 1024];
                    while buf.len() < 8192 {
                        match file.read(&mut chunk) {
                            Ok(0) => break,
                            Ok(n) => {
                                let take = n.min(8192 - buf.len());
                                buf.extend_from_slice(&chunk[..take]);
                            }
                            Err(_) => break,
                        }
                    }
                    if let Ok(text) = String::from_utf8(buf) {
                        if !text.trim().is_empty() {
                            let _ = tx.send(text);
                        }
                    }
                });
            }
        }
    }

    fn send_selection(
        &mut self,
        ty: SelectionTarget,
        _mime_type: String,
        fd: std::os::unix::io::OwnedFd,
        _seat: Seat<Self>,
        user_data: &Self::SelectionUserData,
    ) {
        if ty != SelectionTarget::Clipboard {
            return;
        }
        if let Some(text) = user_data.clone() {
            std::thread::spawn(move || {
                use std::io::Write;
                let mut file = std::fs::File::from(fd);
                let _ = file.write_all(text.as_bytes());
            });
        }
    }
}

impl DataDeviceHandler for VitraState {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}

impl PrimarySelectionHandler for VitraState {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.primary_selection_state
    }
}

impl XdgActivationHandler for VitraState {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.xdg_activation_state
    }

    fn request_activation(
        &mut self,
        _token: XdgActivationToken,
        _token_data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        if let Some(id) = self.find_window_id_by_surface(&surface) {
            self.layout.set_focus(Some(id));
            self.sync_layout();
        }
    }
}

impl FractionalScaleHandler for VitraState {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        let scale = self.output.current_scale().fractional_scale();
        with_states(&surface, |states| {
            with_fractional_scale(states, |fs| {
                fs.set_preferred_scale(scale);
            });
        });
    }
}

impl PointerConstraintsHandler for VitraState {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        if pointer.current_focus().as_ref() == Some(surface) {
            with_pointer_constraint(surface, pointer, |constraint| {
                if let Some(constraint) = constraint {
                    constraint.activate();
                }
            });
        }
    }

    fn cursor_position_hint(
        &mut self,
        _surface: &WlSurface,
        _pointer: &PointerHandle<Self>,
        location: Point<f64, Logical>,
    ) {
        self.pointer_location = location;
        self.cursor_dirty = true;
    }
}

impl GlobalDispatch<
    wayland_protocols_plasma::blur::server::org_kde_kwin_blur_manager::OrgKdeKwinBlurManager,
    (),
> for VitraState
{
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<
            wayland_protocols_plasma::blur::server::org_kde_kwin_blur_manager::OrgKdeKwinBlurManager,
        >,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<
    wayland_protocols_plasma::blur::server::org_kde_kwin_blur_manager::OrgKdeKwinBlurManager,
    (),
> for VitraState
{
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &wayland_protocols_plasma::blur::server::org_kde_kwin_blur_manager::OrgKdeKwinBlurManager,
        request: wayland_protocols_plasma::blur::server::org_kde_kwin_blur_manager::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        use wayland_protocols_plasma::blur::server::org_kde_kwin_blur_manager::Request;
        match request {
            Request::Create { id, surface } => {
                let sid = surface.id();
                info!("Glass Blur: surface {sid:?} requested native Liquid Glass backdrop");
                data_init.init(id, sid.clone());
                state.blurred_surfaces.insert(sid);
                state.needs_redraw = true;
            }
            Request::Unset { surface } => {
                if state.blurred_surfaces.remove(&surface.id()) {
                    info!("Glass Blur: surface {:?} unset native backdrop", surface.id());
                    state.needs_redraw = true;
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wayland_protocols_plasma::blur::server::org_kde_kwin_blur::OrgKdeKwinBlur, ObjectId>
    for VitraState
{
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &wayland_protocols_plasma::blur::server::org_kde_kwin_blur::OrgKdeKwinBlur,
        request: wayland_protocols_plasma::blur::server::org_kde_kwin_blur::Request,
        surface_id: &ObjectId,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        use wayland_protocols_plasma::blur::server::org_kde_kwin_blur::Request;
        match request {
            Request::Commit => {
                state.blurred_surfaces.insert(surface_id.clone());
                state.needs_redraw = true;
            }
            Request::SetRegion { .. } => {}
            Request::Release => {
                state.blurred_surfaces.remove(surface_id);
                state.needs_redraw = true;
            }
            _ => {}
        }
    }
}

impl XWaylandShellHandler for VitraState {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.xwayland_shell_state
    }

    fn surface_associated(&mut self, _xwm: XwmId, wl_surface: WlSurface, surface: X11Surface) {
        if let Some(id) = self.find_window_id_by_x11(&surface) {
            if self.layout.focused_window() == Some(id) {
                if let Some(kb) = self.seat.get_keyboard() {
                    let serial = SERIAL_COUNTER.next_serial();
                    kb.set_focus(self, Some(wl_surface), serial);
                }
            }
            self.maybe_apply_window_rules(id);
            self.needs_redraw = true;
        }
    }
}

impl XwmHandler for VitraState {
    fn xwm_state(&mut self, xwm: XwmId) -> &mut X11Wm {
        self.xwm_state_mut(xwm)
    }
    fn new_window(&mut self, xwm: XwmId, window: X11Surface) {
        self.xwm_new_window(xwm, window);
    }
    fn new_override_redirect_window(&mut self, xwm: XwmId, window: X11Surface) {
        self.xwm_new_override_redirect_window(xwm, window);
    }
    fn map_window_request(&mut self, xwm: XwmId, window: X11Surface) {
        self.xwm_map_window_request(xwm, window);
    }
    fn mapped_override_redirect_window(&mut self, xwm: XwmId, window: X11Surface) {
        self.xwm_mapped_override_redirect_window(xwm, window);
    }
    fn unmapped_window(&mut self, xwm: XwmId, window: X11Surface) {
        self.xwm_unmapped_window(xwm, window);
    }
    fn destroyed_window(&mut self, xwm: XwmId, window: X11Surface) {
        self.xwm_destroyed_window(xwm, window);
    }
    fn configure_request(
        &mut self,
        xwm: XwmId,
        window: X11Surface,
        x: Option<i32>,
        y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        reorder: Option<Reorder>,
    ) {
        self.xwm_configure_request(xwm, window, x, y, w, h, reorder);
    }
    fn configure_notify(
        &mut self,
        xwm: XwmId,
        window: X11Surface,
        geometry: Rectangle<i32, Logical>,
        above: Option<X11Window>,
    ) {
        self.xwm_configure_notify(xwm, window, geometry, above);
    }
    fn property_notify(&mut self, xwm: XwmId, window: X11Surface, property: WmWindowProperty) {
        self.xwm_property_notify(xwm, window, property);
    }
    fn maximize_request(&mut self, xwm: XwmId, window: X11Surface) {
        self.xwm_maximize_request(xwm, window);
    }
    fn fullscreen_request(&mut self, xwm: XwmId, window: X11Surface) {
        self.xwm_fullscreen_request(xwm, window);
    }
    fn unfullscreen_request(&mut self, xwm: XwmId, window: X11Surface) {
        self.xwm_unfullscreen_request(xwm, window);
    }
    fn move_request(&mut self, xwm: XwmId, window: X11Surface, button: u32) {
        self.xwm_move_request(xwm, window, button);
    }
    fn resize_request(
        &mut self,
        xwm: XwmId,
        window: X11Surface,
        button: u32,
        resize_edge: ResizeEdge,
    ) {
        self.xwm_resize_request(xwm, window, button, resize_edge);
    }
}

impl WlrLayerShellHandler for VitraState {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: WlrLayerSurface,
        wl_output: Option<wl_output::WlOutput>,
        layer: WlrLayer,
        namespace: String,
    ) {
        let output = wl_output
            .as_ref()
            .and_then(Output::from_resource)
            .unwrap_or_else(|| self.output.clone());
        let mut map = layer_map_for_output(&output);
        let desktop_layer = DesktopLayerSurface::new(surface, namespace.clone());
        if let Err(err) = map.map_layer(&desktop_layer) {
            warn!("LayerShell: failed to map `{namespace}`: {err:?}");
            return;
        }
        map.arrange();
        desktop_layer.layer_surface().send_configure();
        info!(
            "LayerShell: mapped `{namespace}` on {} (layer={layer:?})",
            output.name()
        );
        self.needs_redraw = true;
    }

    fn layer_destroyed(&mut self, surface: WlrLayerSurface) {
        for out in &self.outputs {
            let mut map = layer_map_for_output(out);
            let found = map
                .layers()
                .find(|l| l.layer_surface() == &surface)
                .cloned();
            if let Some(l) = found {
                map.unmap_layer(&l);
                map.arrange();
                self.needs_redraw = true;
            }
        }
    }
}

impl SessionLockHandler for VitraState {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.session_lock_state
    }

    fn lock(&mut self, confirmation: SessionLocker) {
        info!("SessionLock: external ext-session-lock-v1 client requested lock");
        self.external_lock_active = true;
        self.external_locker = Some(confirmation);
        self.external_lock_surfaces.clear();
        self.shell.close_overlays();
        if let Some(kb) = self.seat.get_keyboard() {
            let serial = SERIAL_COUNTER.next_serial();
            kb.set_focus(self, None, serial);
        }
        self.needs_redraw = true;
    }

    fn unlock(&mut self) {
        info!("SessionLock: external ext-session-lock-v1 client unlocked session");
        self.external_lock_active = false;
        self.external_locker = None;
        self.external_lock_surfaces.clear();
        self.sync_layout();
    }

    fn new_surface(&mut self, surface: LockSurface, wl_output: wl_output::WlOutput) {
        let output = Output::from_resource(&wl_output).unwrap_or_else(|| self.output.clone());
        let size = output
            .current_mode()
            .map(|m| m.size)
            .unwrap_or((1920, 1080).into());
        let scale = output.current_scale().fractional_scale();
        let lw = (size.w as f64 / scale).round().max(1.0) as u32;
        let lh = (size.h as f64 / scale).round().max(1.0) as u32;
        surface.with_pending_state(|st| {
            st.size = Some((lw, lh).into());
        });
        surface.send_configure();
        if let Some(kb) = self.seat.get_keyboard() {
            let serial = SERIAL_COUNTER.next_serial();
            kb.set_focus(self, Some(surface.wl_surface().clone()), serial);
        }
        self.external_lock_surfaces.insert(output.name(), surface);
        self.needs_redraw = true;
    }
}

impl WlrDataControlHandler for VitraState {
    fn data_control_state(&self) -> &WlrDataControlState {
        &self.wlr_data_control_state
    }
}

impl ExtDataControlHandler for VitraState {
    fn data_control_state(&self) -> &ExtDataControlState {
        &self.ext_data_control_state
    }
}

impl KeyboardShortcutsInhibitHandler for VitraState {
    fn keyboard_shortcuts_inhibit_state(&mut self) -> &mut KeyboardShortcutsInhibitState {
        &mut self.keyboard_shortcuts_inhibit_state
    }

    fn new_inhibitor(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        info!("KeyboardShortcutsInhibit: activating inhibitor for client surface");
        inhibitor.activate();
    }
}

impl IdleInhibitHandler for VitraState {
    fn inhibit(&mut self, surface: WlSurface) {
        self.idle_inhibitors.insert(surface.id());
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        self.idle_inhibitors.remove(&surface.id());
    }
}

impl smithay::wayland::tablet_manager::TabletSeatHandler for VitraState {}
impl ClientDndGrabHandler for VitraState {}
impl ServerDndGrabHandler for VitraState {}
impl OutputHandler for VitraState {}

delegate_compositor!(VitraState);
delegate_shm!(VitraState);
delegate_dmabuf!(VitraState);
delegate_drm_syncobj!(VitraState);
delegate_xdg_shell!(VitraState);
delegate_xdg_decoration!(VitraState);
delegate_xwayland_shell!(VitraState);
delegate_layer_shell!(VitraState);
delegate_session_lock!(VitraState);
delegate_seat!(VitraState);
delegate_data_device!(VitraState);
delegate_data_control!(VitraState);
delegate_ext_data_control!(VitraState);
delegate_primary_selection!(VitraState);
delegate_keyboard_shortcuts_inhibit!(VitraState);
delegate_idle_inhibit!(VitraState);
delegate_pointer_gestures!(VitraState);
delegate_xdg_activation!(VitraState);
delegate_viewporter!(VitraState);
delegate_fractional_scale!(VitraState);
delegate_cursor_shape!(VitraState);
delegate_relative_pointer!(VitraState);
delegate_pointer_constraints!(VitraState);
delegate_output!(VitraState);
