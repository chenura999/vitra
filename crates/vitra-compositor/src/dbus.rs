//! Event-driven `zbus` D-Bus services for Vitra (zero Tokio, 0% idle CPU):
//! - `org.freedesktop.Notifications` (graceful fallback to `org.vitra.Notifications` when nested)
//! - Live MPRIS (`org.mpris.MediaPlayer2.*`) media watcher + Prev/PlayPause/Next controls
//! - Wakes the compositor's `calloop` epoll loop immediately via `calloop::channel`

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::thread;

use smithay::reexports::calloop::channel::{self, Channel, Sender};
use tracing::{debug, info, warn};
use vitra_shell::{IncomingNotification, MediaStatus};
use zbus::fdo::{DBusProxy, RequestNameFlags, RequestNameReply};
use zbus::names::WellKnownName;
use zbus::{Connection, MatchRule, MessageStream, OwnedVariant, Variant, interface};

/// Events pushed from the D-Bus worker straight into the compositor's `calloop` loop.
#[derive(Clone, Debug)]
pub enum DbusEvent {
    Notify(IncomingNotification),
    CloseNotification(u32),
    MediaChanged(MediaStatus),
}

/// Commands sent from the compositor UI to the D-Bus worker.
#[derive(Clone, Copy, Debug)]
pub enum MediaCmd {
    Previous,
    PlayPause,
    Next,
}

/// Non-blocking handle held by the compositor to invoke MPRIS controls.
pub struct DbusHandle {
    cmd_tx: std::sync::mpsc::Sender<MediaCmd>,
}

impl DbusHandle {
    pub fn start(replace_notifications: bool) -> (Self, Channel<DbusEvent>) {
        let (evt_tx, evt_rx) = channel::channel::<DbusEvent>();
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<MediaCmd>();

        let _ = thread::Builder::new()
            .name("vitra-dbus".into())
            .spawn(move || {
                if let Err(err) = zbus::block_on(run_dbus(evt_tx, cmd_rx, replace_notifications)) {
                    warn!("Vitra D-Bus worker exited: {err}");
                }
            });

        (Self { cmd_tx }, evt_rx)
    }

    pub fn send_media(&self, cmd: MediaCmd) {
        let _ = self.cmd_tx.send(cmd);
    }
}

/// Freedesktop Notifications D-Bus object (`/org/freedesktop/Notifications`).
struct NotificationsService {
    next_id: AtomicU32,
    tx: Sender<DbusEvent>,
}

#[interface(name = "org.freedesktop.Notifications")]
impl NotificationsService {
    fn get_capabilities(&self) -> Vec<String> {
        vec!["body".into(), "persistence".into()]
    }

    fn get_server_information(&self) -> (String, String, String, String) {
        ("Vitra".into(), "Vitra".into(), env!("CARGO_PKG_VERSION").into(), "1.2".into())
    }

    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app_name: String,
        replaces_id: u32,
        app_icon: String,
        summary: String,
        body: String,
        _actions: Vec<String>,
        _hints: HashMap<String, Variant<'_>>,
        expire_timeout: i32,
    ) -> u32 {
        let id = if replaces_id != 0 {
            replaces_id
        } else {
            self.next_id.fetch_add(1, Ordering::Relaxed)
        };
        let _ = self.tx.send(DbusEvent::Notify(IncomingNotification {
            id,
            app_name: if app_name.is_empty() { "Notification".into() } else { app_name },
            app_icon,
            summary,
            body,
            timeout_ms: expire_timeout,
        }));
        id
    }

    fn close_notification(&self, id: u32) {
        let _ = self.tx.send(DbusEvent::CloseNotification(id));
    }
}

async fn run_dbus(
    evt_tx: Sender<DbusEvent>,
    cmd_rx: std::sync::mpsc::Receiver<MediaCmd>,
    replace_notifications: bool,
) -> zbus::Result<()> {
    let conn = Connection::session().await?;

    // 1. Register Freedesktop Notifications object on session bus.
    let service = NotificationsService {
        next_id: AtomicU32::new(1),
        tx: evt_tx.clone(),
    };
    conn.object_server()
        .at("/org/freedesktop/Notifications", service)
        .await?;

    let fdo = DBusProxy::new(&conn).await?;
    let flags = if replace_notifications {
        RequestNameFlags::DO_NOT_QUEUE
            | RequestNameFlags::ALLOW_REPLACEMENT
            | RequestNameFlags::REPLACE_EXISTING
    } else {
        RequestNameFlags::DO_NOT_QUEUE | RequestNameFlags::ALLOW_REPLACEMENT
    };
    let fdo_name = WellKnownName::from_static_str_unchecked("org.freedesktop.Notifications");
    match fdo.request_name(fdo_name, flags).await {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => {
            info!("D-Bus: claimed org.freedesktop.Notifications");
        }
        Ok(_) => {
            info!(
                "D-Bus: org.freedesktop.Notifications owned by host shell (pass --replace-notifications or run on TTY); serving on org.vitra.Notifications"
            );
        }
        Err(err) => warn!("D-Bus: could not request org.freedesktop.Notifications: {err}"),
    }

    // Always claim `org.vitra.Notifications` so Vitra notifications are reachable even nested.
    let vitra_name = WellKnownName::from_static_str_unchecked("org.vitra.Notifications");
    let _ = fdo
        .request_name(
            vitra_name,
            RequestNameFlags::DO_NOT_QUEUE | RequestNameFlags::REPLACE_EXISTING,
        )
        .await;

    // 2. Shared active MPRIS player name for Prev/PlayPause/Next command worker.
    let active_player: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

    // Initial MPRIS scan.
    refresh_mpris(&conn, &fdo, &active_player, &evt_tx).await;

    // Dedicated lightweight command relay thread (sleeps on `cmd_rx.recv()` = 0% idle CPU).
    let cmd_conn = conn.clone();
    let cmd_player = Arc::clone(&active_player);
    let _ = thread::Builder::new()
        .name("vitra-mpris-cmd".into())
        .spawn(move || {
            while let Ok(cmd) = cmd_rx.recv() {
                let target = cmd_player.lock().ok().and_then(|g| g.clone());
                let Some(dest) = target else { continue };
                let method = match cmd {
                    MediaCmd::Previous => "Previous",
                    MediaCmd::PlayPause => "PlayPause",
                    MediaCmd::Next => "Next",
                };
                let _ = zbus::block_on(cmd_conn.call_method(
                    Some(dest.as_str()),
                    "/org/mpris/MediaPlayer2",
                    Some("org.mpris.MediaPlayer2.Player"),
                    method,
                    &(),
                ));
            }
        });

    // 3. Event-driven MPRIS signal watchers (PropertiesChanged + NameOwnerChanged -> 0% idle CPU!).
    let props_rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .path("/org/mpris/MediaPlayer2")
        .interface("org.freedesktop.DBus.Properties")
        .member("PropertiesChanged")
        .build()?;
    let mut props_stream = MessageStream::for_match_rule(props_rule, &conn, None).await?;

    let owner_rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("org.freedesktop.DBus")
        .member("NameOwnerChanged")
        .arg0ns("org.mpris.MediaPlayer2")
        .build()?;
    let mut owner_stream = MessageStream::for_match_rule(owner_rule, &conn, None).await?;

    loop {
        match next_either(&mut props_stream, &mut owner_stream).await {
            Some(Ok(_msg)) => {
                refresh_mpris(&conn, &fdo, &active_player, &evt_tx).await;
            }
            Some(Err(err)) => {
                debug!("MPRIS signal stream err: {err}");
            }
            None => break,
        }
    }

    Ok(())
}

async fn next_either(
    a: &mut MessageStream,
    b: &mut MessageStream,
) -> Option<zbus::Result<zbus::Message>> {
    use zbus::export::futures_core::Stream;
    std::future::poll_fn(|cx| {
        if let Poll::Ready(item) = Pin::new(&mut *a).poll_next(cx) {
            return Poll::Ready(item);
        }
        if let Poll::Ready(item) = Pin::new(&mut *b).poll_next(cx) {
            return Poll::Ready(item);
        }
        Poll::Pending
    })
    .await
}

async fn refresh_mpris(
    conn: &Connection,
    fdo: &DBusProxy<'_>,
    active_player: &Arc<Mutex<Option<String>>>,
    evt_tx: &Sender<DbusEvent>,
) {
    let Ok(names) = fdo.list_names().await else { return };
    let players: Vec<String> = names
        .into_iter()
        .map(|n| n.to_string())
        .filter(|n| n.starts_with("org.mpris.MediaPlayer2.") && !n.ends_with(".playerctld"))
        .collect();

    let mut chosen: Option<(String, MediaStatus)> = None;
    for bus_name in players {
        if let Some(status) = read_player_status(conn, &bus_name).await {
            let is_playing = status.playing;
            if is_playing || chosen.is_none() {
                chosen = Some((bus_name, status));
                if is_playing {
                    break;
                }
            }
        }
    }

    match chosen {
        Some((bus_name, status)) => {
            if let Ok(mut g) = active_player.lock() {
                *g = Some(bus_name);
            }
            let _ = evt_tx.send(DbusEvent::MediaChanged(status));
        }
        None => {
            if let Ok(mut g) = active_player.lock() {
                *g = None;
            }
            let _ = evt_tx.send(DbusEvent::MediaChanged(MediaStatus::default()));
        }
    }
}

async fn read_player_status(conn: &Connection, bus_name: &str) -> Option<MediaStatus> {
    let status_reply = conn
        .call_method(
            Some(bus_name),
            "/org/mpris/MediaPlayer2",
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &("org.mpris.MediaPlayer2.Player", "PlaybackStatus"),
        )
        .await
        .ok()?;
    let playback: OwnedVariant = status_reply.body().deserialize().ok()?;
    let playback_str = match &*playback {
        Variant::Str(s) => s.as_str(),
        _ => "",
    };
    let playing = playback_str == "Playing";

    let mut title = String::new();
    let mut artist = String::new();

    if let Ok(meta_reply) = conn
        .call_method(
            Some(bus_name),
            "/org/mpris/MediaPlayer2",
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &("org.mpris.MediaPlayer2.Player", "Metadata"),
        )
        .await
    {
        if let Ok(meta_val) = meta_reply.body().deserialize::<OwnedVariant>() {
            if let Ok(map) = HashMap::<String, OwnedVariant>::try_from(meta_val) {
                if let Some(t_val) = map.get("xesam:title") {
                    if let Variant::Str(s) = &**t_val {
                        title = s.to_string();
                    }
                }
                if let Some(a_val) = map.get("xesam:artist") {
                    if let Variant::Array(arr) = &**a_val {
                        let parts: Vec<String> = arr
                            .iter()
                            .filter_map(|v| match v {
                                Variant::Str(s) => Some(s.to_string()),
                                _ => None,
                            })
                            .collect();
                        artist = parts.join(", ");
                    }
                }
            }
        }
    }

    let short_player = bus_name
        .strip_prefix("org.mpris.MediaPlayer2.")
        .unwrap_or(bus_name)
        .split('.')
        .next()
        .unwrap_or("Media")
        .to_string();

    Some(MediaStatus {
        active: true,
        player: short_player,
        title,
        artist,
        playing,
    })
}
