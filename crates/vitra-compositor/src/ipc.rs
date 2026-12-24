//! Zero-overhead Unix Domain Socket IPC server for `vitrac` (event-driven via `calloop`).
//!
//! Socket path: `$XDG_RUNTIME_DIR/vitra-<WAYLAND_DISPLAY>.sock`.
//! Uses simple newline-delimited JSON requests & responses (no Tokio, 0% idle CPU).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tracing::{info, warn};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcRequest {
    Status,
    Bench,
    Windows,
    Dispatch {
        action: String,
        #[serde(default)]
        arg: Option<String>,
    },
    SetGlass {
        #[serde(default)]
        quality: Option<String>,
        #[serde(default)]
        frost: Option<f32>,
        #[serde(default)]
        theme: Option<String>,
    },
    SetWallpaper {
        #[serde(default)]
        path: Option<String>,
    },
    Notify {
        summary: String,
        #[serde(default)]
        body: String,
    },
    Screenshot {
        #[serde(default)]
        path: Option<String>,
    },
    SetNightLight {
        #[serde(default)]
        enabled: Option<bool>,
        #[serde(default)]
        temp: Option<u32>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IpcResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

impl IpcResponse {
    pub fn ok_msg(msg: impl Into<String>) -> Self {
        Self { ok: true, message: Some(msg.into()), data: None }
    }

    pub fn ok_data(data: serde_json::Value) -> Self {
        Self { ok: true, message: None, data: Some(data) }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self { ok: false, message: Some(msg.into()), data: None }
    }
}

pub struct IpcServer {
    pub path: PathBuf,
}

impl IpcServer {
    pub fn bind(wayland_display: &str) -> Result<(UnixListener, Self), String> {
        let runtime_dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
        let path = PathBuf::from(runtime_dir).join(format!("vitra-{wayland_display}.sock"));
        if path.exists() {
            let _ = std::fs::remove_file(&path);
        }
        let listener = UnixListener::bind(&path)
            .map_err(|e| format!("bind IPC socket {}: {e}", path.display()))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("IPC set_nonblocking: {e}"))?;
        info!("IPC: listening on {}", path.display());
        Ok((listener, Self { path }))
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Reads one newline-delimited JSON [`IpcRequest`], invokes `handler`, and writes the JSON [`IpcResponse`].
pub fn handle_client_stream(mut stream: UnixStream, handler: impl FnOnce(IpcRequest) -> IpcResponse) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(250)));
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_millis(250)));

    let mut line = String::new();
    let read_res = {
        let mut reader = BufReader::new(&stream);
        reader.read_line(&mut line)
    };
    let resp = match read_res {
        Ok(0) => return,
        Ok(_) => match serde_json::from_str::<IpcRequest>(line.trim()) {
            Ok(req) => handler(req),
            Err(err) => IpcResponse::err(format!("invalid JSON request: {err}")),
        },
        Err(err) => {
            warn!("IPC read error: {err}");
            return;
        }
    };

    if let Ok(mut out) = serde_json::to_string(&resp) {
        out.push('\n');
        let _ = stream.write_all(out.as_bytes());
        let _ = stream.flush();
    }
}

pub fn default_screenshot_path() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    let pics = Path::new(&home).join("Pictures");
    let dir = if pics.is_dir() { pics } else { PathBuf::from(&home) };
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    dir.join(format!("vitra-screenshot-{ts}.png"))
}
