//! Zero-overhead, event-driven `calloop` Unix Domain Socket server for `vitra-ui`.
//!
//! Socket path: `$XDG_RUNTIME_DIR/vitra-ui-<WAYLAND_DISPLAY>.sock`.
//! Maintains persistent non-blocking client streams directly inside the
//! compositor's `calloop` epoll loop (**0% idle CPU**, **0 threads per client**,
//! automatic window cleanup on client disconnect).

use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{Interest, LoopHandle, Mode as TriggerMode, PostAction};
use tracing::{debug, info, warn};
use vitra_ui::{UiClientMsg, UiServerEvent};

use crate::runtime::VitraRuntime;

/// Holds the listening socket path and removes the socket file cleanly on shutdown.
pub struct UiServer {
    pub path: PathBuf,
}

impl UiServer {
    pub fn bind(wayland_display: &str) -> Result<(UnixListener, Self), String> {
        let runtime_dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
        let path = PathBuf::from(runtime_dir).join(format!("vitra-ui-{wayland_display}.sock"));
        if path.exists() {
            let _ = std::fs::remove_file(&path);
        }
        let listener = UnixListener::bind(&path)
            .map_err(|e| format!("bind vitra-ui socket {}: {e}", path.display()))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("vitra-ui set_nonblocking: {e}"))?;
        info!("vitra-ui: listening on {}", path.display());
        Ok((listener, Self { path }))
    }
}

impl Drop for UiServer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Registers the `vitra-ui` listener on `loop_handle`, spawning a non-blocking
/// `calloop` source per connected native app client.
pub fn register_ui_server<'l, T: 'static>(
    loop_handle: LoopHandle<'l, T>,
    wayland_display: &str,
    get_rt: fn(&mut T) -> &mut VitraRuntime,
) -> Option<UiServer> {
    let (listener, server) = match UiServer::bind(wayland_display) {
        Ok(pair) => pair,
        Err(err) => {
            warn!("vitra-ui disabled: {err}");
            return None;
        }
    };

    let accept_handle = loop_handle.clone();
    if let Err(err) = loop_handle.insert_source(
        Generic::new(listener, Interest::READ, TriggerMode::Level),
        move |_, listener, _data: &mut T| {
            loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        attach_client_stream(&accept_handle, stream, get_rt);
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(err) => {
                        warn!("vitra-ui accept error: {err}");
                        break;
                    }
                }
            }
            Ok(PostAction::Continue)
        },
    ) {
        warn!("vitra-ui failed to register calloop listener: {err}");
        return None;
    }

    Some(server)
}

fn attach_client_stream<'l, T: 'static>(
    loop_handle: &LoopHandle<'l, T>,
    stream: UnixStream,
    get_rt: fn(&mut T) -> &mut VitraRuntime,
) {
    if let Err(err) = stream.set_nonblocking(true) {
        warn!("vitra-ui client set_nonblocking failed: {err}");
        return;
    }
    let writer = match stream.try_clone() {
        Ok(w) => w,
        Err(err) => {
            warn!("vitra-ui client clone failed: {err}");
            return;
        }
    };

    let mut read_buf: Vec<u8> = Vec::with_capacity(2048);
    let mut surface_id: Option<u64> = None;
    let mut writer_opt: Option<UnixStream> = Some(writer);

    let res = loop_handle.insert_source(
        Generic::new(stream, Interest::READ, TriggerMode::Level),
        move |_, reader, data: &mut T| {
            let rt = get_rt(data);
            let mut tmp = [0u8; 4096];
            let mut eof = false;

            loop {
                let mut stream_ref: &UnixStream = reader;
                match stream_ref.read(&mut tmp) {
                    Ok(0) => {
                        eof = true;
                        break;
                    }
                    Ok(n) => {
                        // Guard against runaway malformed messages (max 2 MiB per frame).
                        if read_buf.len() + n > 2 * 1024 * 1024 {
                            warn!("vitra-ui client exceeded max buffer size; disconnecting");
                            eof = true;
                            break;
                        }
                        read_buf.extend_from_slice(&tmp[..n]);
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(err) => {
                        debug!("vitra-ui client read ended: {err}");
                        eof = true;
                        break;
                    }
                }
            }

            // Process every complete newline-delimited JSON message.
            let mut close_requested = false;
            while let Some(nl) = read_buf.iter().position(|&b| b == b'\n') {
                let line_bytes: Vec<u8> = read_buf.drain(..=nl).collect();
                let line = String::from_utf8_lossy(&line_bytes);
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                match serde_json::from_str::<UiClientMsg>(trimmed) {
                    Ok(UiClientMsg::Open { spec, root }) => {
                        if let Some(old_id) = surface_id.take() {
                            rt.state.shell.close_hosted_ui(old_id);
                            if let Some(w) = rt.ui_clients.remove(&old_id) {
                                writer_opt = Some(w);
                            }
                        }
                        let (sw, sh) = rt.state.output_logical_size();
                        let w = sw as f32;
                        let h = sh as f32;
                        let title = spec.title.clone();
                        let app_id = spec.app_id.clone();
                        let sid = rt.state.shell.open_hosted_ui(spec, root, w, h);
                        surface_id = Some(sid);
                        if let Some(w_stream) = writer_opt.take() {
                            rt.ui_clients.insert(sid, w_stream);
                        }
                        let darkness = rt.glass.borrow().effective_darkness();
                        send_ui_event(
                            &mut rt.ui_clients,
                            sid,
                            &UiServerEvent::Ready { surface_id: sid, darkness },
                        );
                        info!("vitra-ui: opened surface #{sid} ({app_id}: {title})");
                        rt.mark_shell_dirty();
                    }
                    Ok(UiClientMsg::Update { root }) => {
                        if let Some(sid) = surface_id {
                            if rt.state.shell.update_hosted_ui(sid, root) {
                                rt.mark_shell_dirty();
                            }
                        }
                    }
                    Ok(UiClientMsg::SetTitle { title }) => {
                        if let Some(sid) = surface_id {
                            if rt.state.shell.set_hosted_ui_title(sid, title) {
                                rt.mark_shell_dirty();
                            }
                        }
                    }
                    Ok(UiClientMsg::Close) => {
                        close_requested = true;
                        break;
                    }
                    Err(err) => {
                        warn!("vitra-ui invalid client JSON: {err}");
                    }
                }
            }

            if eof || close_requested {
                if let Some(sid) = surface_id.take() {
                    info!("vitra-ui: closing surface #{sid}");
                    rt.state.shell.close_hosted_ui(sid);
                    rt.ui_clients.remove(&sid);
                    rt.mark_shell_dirty();
                }
                return Ok(PostAction::Remove);
            }

            Ok(PostAction::Continue)
        },
    );

    if let Err(err) = res {
        warn!("vitra-ui failed to attach client to calloop: {err}");
    }
}

/// Sends a serialized [`UiServerEvent`] line back to the client owning `surface_id`.
pub fn send_ui_event(
    clients: &mut HashMap<u64, UnixStream>,
    surface_id: u64,
    event: &UiServerEvent,
) {
    let Some(stream) = clients.get_mut(&surface_id) else {
        return;
    };
    let Ok(mut json) = serde_json::to_string(event) else {
        return;
    };
    json.push('\n');
    if let Err(err) = stream.write_all(json.as_bytes()) {
        if err.kind() != ErrorKind::WouldBlock {
            debug!("vitra-ui write failed for surface #{surface_id}: {err}");
        }
    }
}
