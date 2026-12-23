//! Blocking, zero-idle-CPU client handle for connecting native apps to Vitra's
//! shared Liquid Glass UI server (`$VITRA_UI_SOCK` or `$XDG_RUNTIME_DIR/vitra-ui-*.sock`).

use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use crate::{Node, UiClientMsg, UiServerEvent, WindowSpec};

/// Connected native Vitra UI application session.
///
/// Uses a single blocking Unix socket (0% idle CPU, ~1–2 MiB RSS, zero GPU context).
pub struct VitraApp {
    writer: UnixStream,
    reader: BufReader<UnixStream>,
    line_buf: String,
    pub surface_id: u64,
    pub darkness: f32,
}

impl VitraApp {
    /// Connects to the running Vitra compositor and opens a hosted Liquid Glass window.
    pub fn open(spec: WindowSpec, root: Node) -> io::Result<Self> {
        let sock = find_ui_socket().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "no running Vitra UI socket found (set VITRA_UI_SOCK or run inside Vitra)",
            )
        })?;
        Self::open_on(&sock, spec, root)
    }

    /// Connects to an explicit Vitra UI socket path.
    pub fn open_on(path: &Path, spec: WindowSpec, root: Node) -> io::Result<Self> {
        let stream = UnixStream::connect(path)?;
        let reader_stream = stream.try_clone()?;
        let mut app = Self {
            writer: stream,
            reader: BufReader::new(reader_stream),
            line_buf: String::with_capacity(256),
            surface_id: 0,
            darkness: 1.0,
        };
        app.send(&UiClientMsg::Open { spec, root })?;
        if let Some(UiServerEvent::Ready { surface_id, darkness }) = app.next_event()? {
            app.surface_id = surface_id;
            app.darkness = darkness;
        }
        Ok(app)
    }

    /// Pushes a new declarative layout tree to Vitra (live widget springs are preserved).
    pub fn update(&mut self, root: Node) -> io::Result<()> {
        self.send(&UiClientMsg::Update { root })
    }

    /// Updates the hosted window header title.
    pub fn set_title(&mut self, title: impl Into<String>) -> io::Result<()> {
        self.send(&UiClientMsg::SetTitle { title: title.into() })
    }

    /// Gracefully closes the hosted window.
    pub fn close(&mut self) -> io::Result<()> {
        self.send(&UiClientMsg::Close)
    }

    /// Blocks with 0% CPU until the next user interaction event from Vitra.
    /// Returns `Ok(None)` when the compositor closes the connection.
    pub fn next_event(&mut self) -> io::Result<Option<UiServerEvent>> {
        loop {
            self.line_buf.clear();
            let n = self.reader.read_line(&mut self.line_buf)?;
            if n == 0 {
                return Ok(None);
            }
            let trimmed = self.line_buf.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<UiServerEvent>(trimmed) {
                Ok(evt) => return Ok(Some(evt)),
                Err(err) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("invalid vitra-ui event JSON: {err}"),
                    ));
                }
            }
        }
    }

    fn send(&mut self, msg: &UiClientMsg) -> io::Result<()> {
        let mut json = serde_json::to_string(msg)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        json.push('\n');
        self.writer.write_all(json.as_bytes())?;
        self.writer.flush()
    }
}

/// Discovers the active Vitra UI socket (`$VITRA_UI_SOCK`, `$XDG_RUNTIME_DIR/vitra-ui-$WAYLAND_DISPLAY.sock`, or newest `vitra-ui-*.sock`).
pub fn find_ui_socket() -> Option<PathBuf> {
    if let Ok(sock) = std::env::var("VITRA_UI_SOCK") {
        let p = PathBuf::from(sock);
        if p.exists() {
            return Some(p);
        }
    }
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    if let Ok(wd) = std::env::var("WAYLAND_DISPLAY") {
        let p = PathBuf::from(&runtime_dir).join(format!("vitra-ui-{wd}.sock"));
        if p.exists() {
            return Some(p);
        }
    }
    let entries = std::fs::read_dir(&runtime_dir).ok()?;
    let mut socks: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("vitra-ui-") && n.ends_with(".sock"))
        })
        .collect();
    socks.sort();
    socks.pop()
}
