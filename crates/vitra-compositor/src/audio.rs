//! Non-blocking system control bridge (PipeWire volume, NetworkManager Wi-Fi, BlueZ Bluetooth).
//!
//! Runs a single sleeping background worker thread so dragging sliders or toggling
//! radios NEVER blocks the compositor frame loop and consumes 0% CPU when idle.

use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

#[derive(Default)]
struct PendingJobs {
    volume: Option<f32>,
    toggle_wifi: bool,
    toggle_bt: bool,
    /// Synchronizes system GTK / xdg-desktop-portal / Electron / Qt dark/light preference off-thread!
    theme_dark: Option<bool>,
}

pub struct SystemBridge {
    shared: Arc<(Mutex<PendingJobs>, Condvar)>,
    wifi_on: Arc<AtomicBool>,
    bt_on: Arc<AtomicBool>,
    prefer_dark: Arc<AtomicBool>,
}

impl SystemBridge {
    pub fn start() -> (Self, f32) {
        let initial_vol = read_current_volume().unwrap_or(0.65);
        let wifi_on = Arc::new(AtomicBool::new(read_wifi_enabled()));
        let bt_on = Arc::new(AtomicBool::new(read_bt_enabled()));
        let prefer_dark = Arc::new(AtomicBool::new(read_system_prefer_dark()));
        let shared = Arc::new((Mutex::new(PendingJobs::default()), Condvar::new()));

        let bg_shared = Arc::clone(&shared);
        let bg_wifi = Arc::clone(&wifi_on);
        let bg_bt = Arc::clone(&bt_on);
        let bg_dark = Arc::clone(&prefer_dark);

        let _ = thread::Builder::new()
            .name("vitra-sys".into())
            .spawn(move || {
                let (lock, cvar) = &*bg_shared;
                loop {
                    let jobs = {
                        let mut guard = lock.lock().unwrap();
                        while guard.volume.is_none()
                            && !guard.toggle_wifi
                            && !guard.toggle_bt
                            && guard.theme_dark.is_none()
                        {
                            guard = cvar.wait(guard).unwrap();
                        }
                        std::mem::take(&mut *guard)
                    };

                    if let Some(target) = jobs.volume {
                        let val = format!("{:.2}", target.clamp(0.0, 1.0));
                        let _ = Command::new("wpctl")
                            .args(["set-volume", "@DEFAULT_AUDIO_SINK@", &val])
                            .status();
                        thread::sleep(Duration::from_millis(32));
                    }

                    if jobs.toggle_wifi {
                        let next = !bg_wifi.load(Ordering::Relaxed);
                        let arg = if next { "on" } else { "off" };
                        if Command::new("nmcli").args(["radio", "wifi", arg]).status().is_ok() {
                            bg_wifi.store(next, Ordering::Relaxed);
                        }
                    }

                    if jobs.toggle_bt {
                        let next = !bg_bt.load(Ordering::Relaxed);
                        let arg = if next { "on" } else { "off" };
                        if Command::new("bluetoothctl").args(["power", arg]).status().is_ok() {
                            bg_bt.store(next, Ordering::Relaxed);
                        }
                    }

                    if let Some(dark) = jobs.theme_dark {
                        bg_dark.store(dark, Ordering::Relaxed);
                        apply_system_color_scheme(dark);
                    }
                }
            });

        (Self { shared, wifi_on, bt_on, prefer_dark }, initial_vol)
    }

    pub fn wifi_on(&self) -> bool {
        self.wifi_on.load(Ordering::Relaxed)
    }

    pub fn bt_on(&self) -> bool {
        self.bt_on.load(Ordering::Relaxed)
    }

    pub fn prefer_dark(&self) -> bool {
        self.prefer_dark.load(Ordering::Relaxed)
    }

    /// Synchronizes `org.gnome.desktop.interface color-scheme` & `gtk-theme` off-thread
    /// so GTK, Libadwaita, Electron, Chromium, Firefox, and portal apps harmonize live!
    pub fn set_system_theme(&self, dark: bool) {
        self.prefer_dark.store(dark, Ordering::Relaxed);
        let (lock, cvar) = &*self.shared;
        if let Ok(mut guard) = lock.lock() {
            guard.theme_dark = Some(dark);
            cvar.notify_one();
        }
    }

    pub fn set_volume(&self, vol: f32) {
        let (lock, cvar) = &*self.shared;
        if let Ok(mut guard) = lock.lock() {
            guard.volume = Some(vol.clamp(0.0, 1.0));
            cvar.notify_one();
        }
    }

    pub fn toggle_wifi(&self) {
        let (lock, cvar) = &*self.shared;
        if let Ok(mut guard) = lock.lock() {
            guard.toggle_wifi = true;
            cvar.notify_one();
        }
    }

    pub fn toggle_bluetooth(&self) {
        let (lock, cvar) = &*self.shared;
        if let Ok(mut guard) = lock.lock() {
            guard.toggle_bt = true;
            cvar.notify_one();
        }
    }
}

fn read_current_volume() -> Option<f32> {
    let out = Command::new("wpctl")
        .args(["get-volume", "@DEFAULT_AUDIO_SINK@"])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let token = text.split_whitespace().nth(1)?;
    token.parse::<f32>().ok().map(|v| v.clamp(0.0, 1.0))
}

fn read_wifi_enabled() -> bool {
    Command::new("nmcli")
        .args(["radio", "wifi"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "enabled")
        .unwrap_or(false)
}

fn read_bt_enabled() -> bool {
    Command::new("bluetoothctl")
        .arg("show")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("Powered: yes"))
        .unwrap_or(false)
}

fn read_system_prefer_dark() -> bool {
    Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "color-scheme"])
        .output()
        .map(|o| !String::from_utf8_lossy(&o.stdout).contains("prefer-light"))
        .unwrap_or(true)
}

fn apply_system_color_scheme(dark: bool) {
    let scheme = if dark { "prefer-dark" } else { "prefer-light" };
    let _ = Command::new("gsettings")
        .args(["set", "org.gnome.desktop.interface", "color-scheme", scheme])
        .status();

    // Harmonize GTK3 theme variant if the current theme follows `*-dark` naming (e.g. `adw-gtk3-dark` <-> `adw-gtk3`).
    if let Ok(out) = Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "gtk-theme"])
        .output()
    {
        let raw = String::from_utf8_lossy(&out.stdout);
        let cur = raw.trim().trim_matches('\'');
        let next = if dark {
            if cur.ends_with("-dark") || cur.ends_with("-Dark") || cur.is_empty() {
                None
            } else {
                Some(format!("{cur}-dark"))
            }
        } else if let Some(stripped) = cur.strip_suffix("-dark").or_else(|| cur.strip_suffix("-Dark")) {
            Some(stripped.to_owned())
        } else {
            None
        };
        if let Some(theme_name) = next {
            let _ = Command::new("gsettings")
                .args(["set", "org.gnome.desktop.interface", "gtk-theme", &theme_name])
                .status();
        }
    }
}
