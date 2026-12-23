//! Native Smithay `XWayland` + `X11Wm` integration for Vitra.
//!
//! Spawns `/usr/bin/Xwayland` directly (no `xwayland-satellite` needed!) and manages
//! X11 windows (Wine/Proton games like Genshin Impact, Steam, X11 Electron apps,
//! and override-redirect popups/menus) seamlessly inside `VitraState`'s `Space` and
//! `vitra-layout` BSP tiling engine.

use std::process::Stdio;

use smithay::{
    desktop::Window,
    reexports::{
        calloop::LoopHandle,
        wayland_server::DisplayHandle,
    },
    utils::{Logical, Rectangle},
    wayland::xwayland_shell::XWaylandShellHandler,
    xwayland::{
        X11Surface, X11Wm, XWayland, XWaylandEvent, XwmHandler,
        xwm::{Reorder, ResizeEdge, WmWindowProperty, WmWindowType, X11Window, XwmId},
    },
};
use tracing::{error, info, warn};
use vitra_layout::WindowId;

use crate::state::VitraState;

/// Spawns native `/usr/bin/Xwayland` and attaches Smithay's `X11Wm` to `event_loop`.
///
/// Works identically for both `DrmApp` (bare-metal TTY) and `WinitApp` (nested).
pub fn spawn_native_xwayland<T: XwmHandler + XWaylandShellHandler + 'static>(
    dh: &DisplayHandle,
    handle: LoopHandle<'static, T>,
    get_state: fn(&mut T) -> &mut VitraState,
) {
    let (xwayland, client) = match XWayland::spawn(
        dh,
        None,
        std::iter::empty::<(String, String)>(),
        true,
        Stdio::null(),
        Stdio::null(),
        |_| {},
    ) {
        Ok(pair) => pair,
        Err(err) => {
            warn!("XWayland unavailable (is `xorg-xwayland` installed?): {err}");
            return;
        }
    };

    let wm_handle = handle.clone();
    if let Err(err) = handle.insert_source(xwayland, move |event, _, data: &mut T| match event {
        XWaylandEvent::Ready {
            x11_socket,
            display_number,
        } => {
            match X11Wm::start_wm(wm_handle.clone(), x11_socket, client.clone()) {
                Ok(wm) => {
                    let state = get_state(data);
                    let disp = format!(":{display_number}");
                    info!("XWayland: ready on DISPLAY={disp} (native Smithay X11Wm)");
                    state.xwayland_display = Some(disp);
                    state.xwm = Some(wm);
                    state.needs_redraw = true;
                }
                Err(err) => error!("XWayland: failed to start X11Wm: {err}"),
            }
        }
        XWaylandEvent::Error => {
            warn!("XWayland: server exited unexpectedly");
            let state = get_state(data);
            state.xwm = None;
            state.xwayland_display = None;
        }
    }) {
        error!("XWayland: failed to register event source: {err}");
    }
}

/// Returns `true` if an X11 window should default to floating (dialogs, splashes, fixed-size launchers, popups).
fn should_float_x11(surface: &X11Surface) -> bool {
    if surface.is_popup() || surface.is_transient_for().is_some() {
        return true;
    }
    if let Some(wt) = surface.window_type() {
        if matches!(
            wt,
            WmWindowType::Dialog
                | WmWindowType::Splash
                | WmWindowType::Utility
                | WmWindowType::Toolbar
                | WmWindowType::Menu
                | WmWindowType::PopupMenu
                | WmWindowType::DropdownMenu
                | WmWindowType::Tooltip
                | WmWindowType::Notification
        ) {
            return true;
        }
    }
    if let (Some(min), Some(max)) = (surface.min_size(), surface.max_size()) {
        if min.w > 0 && min.h > 0 && min == max {
            return true;
        }
    }
    false
}

impl VitraState {
    pub fn find_window_id_by_x11(&self, x11: &X11Surface) -> Option<WindowId> {
        self.windows.iter().find_map(|(&id, w)| {
            w.x11_surface()
                .is_some_and(|s| s == x11)
                .then_some(id)
        })
    }

    pub fn xwm_state_mut(&mut self, _xwm: XwmId) -> &mut X11Wm {
        self.xwm.as_mut().expect("X11Wm must be active during XwmHandler callback")
    }

    pub fn xwm_new_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    pub fn xwm_new_override_redirect_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    pub fn xwm_map_window_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Err(err) = window.set_mapped(true) {
            warn!("XWayland: set_mapped(true) failed: {err}");
            return;
        }

        // Avoid double-registering if an app re-maps an existing X11 window.
        if let Some(id) = self.find_window_id_by_x11(&window) {
            self.layout.set_focus(Some(id));
            self.sync_layout();
            return;
        }

        let id = WindowId(self.next_window_id);
        self.next_window_id += 1;

        let wants_float = should_float_x11(&window);
        let wants_fs = window.is_fullscreen();
        let initial_geo = window.geometry();
        let title = window.title();
        let class = window.class();

        let wrapped = Window::new_x11_window(window.clone());
        self.windows.insert(id, wrapped);
        self.layout.insert_window(id);

        if wants_float && !wants_fs {
            self.layout.toggle_floating(id);
            // Respect the X11 dialog/splash's requested dimensions if reasonable!
            if initial_geo.size.w >= 120 && initial_geo.size.h >= 80 {
                let ow = self.output_logical_size().0;
                let oh = self.output_logical_size().1;
                let w = initial_geo.size.w.min(ow - 40);
                let h = initial_geo.size.h.min(oh - 80);
                let x = ((ow - w) / 2).max(0);
                let y = ((oh - h) / 2).max(48);
                self.layout.set_floating_rect(id, vitra_layout::LayoutRect::new(x, y, w, h));
            }
        }
        if wants_fs {
            self.layout.set_fullscreen(id, true);
        }

        info!(
            "XWayland: mapped `{}` (class=`{}`, id={}, float={}, fs={})",
            title, class, id.0, wants_float, wants_fs
        );
        self.maybe_apply_window_rules(id);
        self.sync_layout();
    }

    pub fn xwm_mapped_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        let loc = window.geometry().loc;
        let wrapped = Window::new_x11_window(window);
        self.space.map_element(wrapped.clone(), loc, false);
        self.space.raise_element(&wrapped, false);
        self.override_redirect_windows.push(wrapped);
        self.needs_redraw = true;
    }

    pub fn xwm_unmapped_window(&mut self, _xwm: XwmId, window: X11Surface) {
        if window.is_override_redirect() {
            self.override_redirect_windows.retain(|w| {
                let matches = w.x11_surface().is_some_and(|s| s == &window);
                if matches {
                    self.space.unmap_elem(w);
                }
                !matches
            });
            self.needs_redraw = true;
            return;
        }

        if let Some(id) = self.find_window_id_by_x11(&window) {
            self.remove_managed_window(id);
        }
        if !window.is_override_redirect() {
            let _ = window.set_mapped(false);
        }
    }

    pub fn xwm_destroyed_window(&mut self, _xwm: XwmId, window: X11Surface) {
        self.override_redirect_windows.retain(|w| {
            let matches = w.x11_surface().is_some_and(|s| s == &window);
            if matches {
                self.space.unmap_elem(w);
            }
            !matches
        });
        if let Some(id) = self.find_window_id_by_x11(&window) {
            self.remove_managed_window(id);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn xwm_configure_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        x: Option<i32>,
        y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        _reorder: Option<Reorder>,
    ) {
        if let Some(id) = self.find_window_id_by_x11(&window) {
            if self.layout.is_floating(id) && !self.layout.is_fullscreen(id) {
                let cur = window.geometry();
                let rect = Rectangle::new(
                    (x.unwrap_or(cur.loc.x), y.unwrap_or(cur.loc.y)).into(),
                    (
                        w.map(|v| v as i32).unwrap_or(cur.size.w).max(64),
                        h.map(|v| v as i32).unwrap_or(cur.size.h).max(48),
                    )
                        .into(),
                );
                let _ = window.configure(rect);
                self.layout.set_floating_rect(
                    id,
                    vitra_layout::LayoutRect::new(rect.loc.x, rect.loc.y, rect.size.w, rect.size.h),
                );
                self.sync_layout();
                return;
            }
            // Tiled or fullscreen: re-assert the layout-assigned geometry so games/apps agree with Vitra.
            if let Some(pl) = self.cached_placements.iter().find(|p| p.id == id) {
                let _ = window.configure(Rectangle::new(
                    (pl.rect.x, pl.rect.y).into(),
                    (pl.rect.w, pl.rect.h).into(),
                ));
                return;
            }
        }
        // Unmapped or override-redirect window: grant requested geometry cleanly.
        let mut geo = window.geometry();
        if let Some(nx) = x {
            geo.loc.x = nx;
        }
        if let Some(ny) = y {
            geo.loc.y = ny;
        }
        if let Some(nw) = w {
            geo.size.w = (nw as i32).max(1);
        }
        if let Some(nh) = h {
            geo.size.h = (nh as i32).max(1);
        }
        let _ = window.configure(geo);
    }

    pub fn xwm_configure_notify(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        geometry: Rectangle<i32, Logical>,
        _above: Option<X11Window>,
    ) {
        if window.is_override_redirect() {
            if let Some(w) = self
                .override_redirect_windows
                .iter()
                .find(|w| w.x11_surface().is_some_and(|s| s == &window))
                .cloned()
            {
                self.space.map_element(w.clone(), geometry.loc, false);
                self.space.raise_element(&w, false);
                self.needs_redraw = true;
            }
        }
    }

    pub fn xwm_property_notify(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        property: WmWindowProperty,
    ) {
        if matches!(property, WmWindowProperty::Title | WmWindowProperty::Class) {
            if let Some(id) = self.find_window_id_by_x11(&window) {
                if self.layout.focused_window() == Some(id) {
                    self.refresh_focused_title();
                }
                self.maybe_apply_window_rules(id);
                self.needs_redraw = true;
            }
        }
    }

    pub fn xwm_fullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(id) = self.find_window_id_by_x11(&window) {
            let _ = window.set_fullscreen(true);
            self.layout.set_fullscreen(id, true);
            self.sync_layout();
            info!("XWayland: window {:?} entered fullscreen", id);
        }
    }

    pub fn xwm_unfullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(id) = self.find_window_id_by_x11(&window) {
            let _ = window.set_fullscreen(false);
            self.layout.set_fullscreen(id, false);
            self.sync_layout();
            info!("XWayland: window {:?} exited fullscreen", id);
        }
    }

    pub fn xwm_maximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        // In a BSP tiler, keep tiled geometry cleanly.
        if let Some(id) = self.find_window_id_by_x11(&window) {
            if let Some(pl) = self.cached_placements.iter().find(|p| p.id == id) {
                let _ = window.configure(Rectangle::new(
                    (pl.rect.x, pl.rect.y).into(),
                    (pl.rect.w, pl.rect.h).into(),
                ));
            }
        }
    }

    pub fn xwm_move_request(&mut self, _xwm: XwmId, _window: X11Surface, _button: u32) {}

    pub fn xwm_resize_request(
        &mut self,
        _xwm: XwmId,
        _window: X11Surface,
        _button: u32,
        _resize_edge: ResizeEdge,
    ) {
    }
}

/// Implements `smithay::xwayland::XwmHandler` on any backend App wrapper (`DrmApp` / `WinitApp`)
/// by forwarding directly to its embedded `VitraState`.
#[macro_export]
macro_rules! delegate_vitra_xwm {
    ($app:ty, |$arg:ident| $state_expr:expr) => {
        impl smithay::wayland::xwayland_shell::XWaylandShellHandler for $app {
            fn xwayland_shell_state(
                &mut self,
            ) -> &mut smithay::wayland::xwayland_shell::XWaylandShellState {
                let $arg = self;
                &mut ($state_expr).xwayland_shell_state
            }

            fn surface_associated(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                wl_surface: smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
                surface: smithay::xwayland::X11Surface,
            ) {
                let $arg = self;
                smithay::wayland::xwayland_shell::XWaylandShellHandler::surface_associated(
                    $state_expr,
                    xwm,
                    wl_surface,
                    surface,
                );
            }
        }

        impl smithay::xwayland::XwmHandler for $app {
            fn xwm_state(&mut self, xwm: smithay::xwayland::xwm::XwmId) -> &mut smithay::xwayland::X11Wm {
                let $arg = self;
                ($state_expr).xwm_state_mut(xwm)
            }
            fn new_window(&mut self, xwm: smithay::xwayland::xwm::XwmId, window: smithay::xwayland::X11Surface) {
                let $arg = self;
                ($state_expr).xwm_new_window(xwm, window);
            }
            fn new_override_redirect_window(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
            ) {
                let $arg = self;
                ($state_expr).xwm_new_override_redirect_window(xwm, window);
            }
            fn map_window_request(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
            ) {
                let $arg = self;
                ($state_expr).xwm_map_window_request(xwm, window);
            }
            fn mapped_override_redirect_window(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
            ) {
                let $arg = self;
                ($state_expr).xwm_mapped_override_redirect_window(xwm, window);
            }
            fn unmapped_window(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
            ) {
                let $arg = self;
                ($state_expr).xwm_unmapped_window(xwm, window);
            }
            fn destroyed_window(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
            ) {
                let $arg = self;
                ($state_expr).xwm_destroyed_window(xwm, window);
            }
            fn configure_request(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
                x: Option<i32>,
                y: Option<i32>,
                w: Option<u32>,
                h: Option<u32>,
                reorder: Option<smithay::xwayland::xwm::Reorder>,
            ) {
                let $arg = self;
                ($state_expr).xwm_configure_request(xwm, window, x, y, w, h, reorder);
            }
            fn configure_notify(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
                geometry: smithay::utils::Rectangle<i32, smithay::utils::Logical>,
                above: Option<smithay::xwayland::xwm::X11Window>,
            ) {
                let $arg = self;
                ($state_expr).xwm_configure_notify(xwm, window, geometry, above);
            }
            fn property_notify(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
                property: smithay::xwayland::xwm::WmWindowProperty,
            ) {
                let $arg = self;
                ($state_expr).xwm_property_notify(xwm, window, property);
            }
            fn maximize_request(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
            ) {
                let $arg = self;
                ($state_expr).xwm_maximize_request(xwm, window);
            }
            fn fullscreen_request(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
            ) {
                let $arg = self;
                ($state_expr).xwm_fullscreen_request(xwm, window);
            }
            fn unfullscreen_request(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
            ) {
                let $arg = self;
                ($state_expr).xwm_unfullscreen_request(xwm, window);
            }
            fn move_request(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
                button: u32,
            ) {
                let $arg = self;
                ($state_expr).xwm_move_request(xwm, window, button);
            }
            fn resize_request(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
                button: u32,
                resize_edge: smithay::xwayland::xwm::ResizeEdge,
            ) {
                let $arg = self;
                ($state_expr).xwm_resize_request(xwm, window, button, resize_edge);
            }
        }
    };
}
