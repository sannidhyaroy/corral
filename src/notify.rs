//! Desktop notifications, for the guard and the stay-awake watcher.

use std::process::{Command, Stdio};

/// A desktop notification over the session bus; without a notification service, it's silently skipped.
pub fn send(title: &str, body: &str) {
    let _ = Command::new("gdbus")
        .args([
            "call",
            "--session",
            "--dest",
            "org.freedesktop.Notifications",
            "--object-path",
            "/org/freedesktop/Notifications",
            "--method",
            "org.freedesktop.Notifications.Notify",
            "Corral",
            "0",
            "",
            title,
            body,
            "[]",
            "{}",
            "10000",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}
