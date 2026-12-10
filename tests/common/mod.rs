//! Shared helpers for D-Bus integration tests: a private `dbus-daemon`, so tests
//! never touch the user's real session bus (real players, the real GNOME Shell
//! `org.gnome.Shell.TrayLyric`).

#![allow(dead_code)]

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use gtk::glib;

pub struct PrivateBus {
    child: Child,
    pub address: String,
}

impl PrivateBus {
    /// Start a private session bus and point `DBUS_SESSION_BUS_ADDRESS` at it.
    /// Must be called before anything connects to the session bus, from the only
    /// test in its binary (it mutates the process environment). `None` if
    /// `dbus-daemon` or `gdbus` is missing.
    pub fn start() -> Option<PrivateBus> {
        if Command::new("gdbus").arg("help").output().is_err() {
            return None;
        }
        let mut child = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--nopidfile", "--print-address=1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut line = String::new();
        BufReader::new(child.stdout.take()?).read_line(&mut line).ok()?;
        let address = line.trim().to_string();
        if address.is_empty() {
            let _ = child.kill();
            return None;
        }
        // SAFETY: called at the start of the only test in this binary, before any
        // other thread reads the environment.
        unsafe { std::env::set_var("DBUS_SESSION_BUS_ADDRESS", &address) };
        Some(PrivateBus { child, address })
    }
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Run a command off the main loop and return stdout+stderr.
pub async fn sh(args: Vec<String>) -> String {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let out = Command::new(&args[0]).args(&args[1..]).output();
        let s = match out {
            Ok(o) => format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)),
            Err(e) => format!("spawn error: {e}"),
        };
        let _ = tx.send_blocking(s);
    });
    rx.recv().await.unwrap()
}

/// Poll `f` on the main loop until it returns true (or panic after `secs`).
pub async fn wait_until(what: &str, secs: u64, f: impl Fn() -> bool) {
    for _ in 0..secs * 20 {
        if f() {
            return;
        }
        glib::timeout_future(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

/// Let pending main-loop work and D-Bus round trips settle.
pub async fn settle(ms: u64) {
    glib::timeout_future(Duration::from_millis(ms)).await;
}
