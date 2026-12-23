//! Zero-dependency asynchronous Linux password verification for Vitra's Liquid Glass Lock Screen.
//!
//! Uses the standard setuid `/usr/bin/unix_chkpwd` helper (shipped with `pam` on Arch, Fedora,
//! Debian, Ubuntu, NixOS) on a background thread so password verification never blocks the
//! compositor render loop and requires zero extra crates or root privileges.

use std::io::Write;
use std::process::{Command, Stdio};
use std::thread;

use smithay::reexports::calloop::channel::{self, Channel, Sender};
use tracing::warn;

/// Result emitted back into `calloop` after background password verification completes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthResult {
    Success,
    Failed,
}

pub struct AuthBridge {
    tx: Sender<AuthResult>,
    username: String,
}

impl AuthBridge {
    pub fn new() -> (Self, Channel<AuthResult>) {
        let (tx, rx) = channel::channel();
        let username = current_username();
        (Self { tx, username }, rx)
    }

    pub fn username(&self) -> &str {
        &self.username
    }

    /// Verifies `password` for the current user off-thread and posts [`AuthResult`] to `calloop`.
    pub fn verify_password(&self, password: String) {
        let tx = self.tx.clone();
        let user = self.username.clone();
        thread::spawn(move || {
            let ok = check_unix_chkpwd(&user, &password);
            let _ = tx.send(if ok {
                AuthResult::Success
            } else {
                AuthResult::Failed
            });
        });
    }
}

fn check_unix_chkpwd(user: &str, password: &str) -> bool {
    let candidates = ["/usr/bin/unix_chkpwd", "/sbin/unix_chkpwd", "/usr/sbin/unix_chkpwd"];
    for bin in candidates {
        let Ok(mut child) = Command::new(bin)
            .args([user, "nullok"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            continue;
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(password.as_bytes());
            let _ = stdin.write_all(&[0]);
            let _ = stdin.flush();
        }
        return child.wait().is_ok_and(|s| s.success());
    }
    warn!("Lock screen: unix_chkpwd helper not found; password check failed");
    false
}

pub fn current_username() -> String {
    if let Ok(u) = std::env::var("USER") {
        if !u.trim().is_empty() {
            return u;
        }
    }
    if let Ok(u) = std::env::var("LOGNAME") {
        if !u.trim().is_empty() {
            return u;
        }
    }
    unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if !pw.is_null() && !(*pw).pw_name.is_null() {
            if let Ok(s) = std::ffi::CStr::from_ptr((*pw).pw_name).to_str() {
                return s.to_owned();
            }
        }
    }
    "user".into()
}
