//! Local secret-redacted Crash Reporter (`P7-09`).
//!
//! Writes panic diagnostics solely to `~/.local/share/rudmes/logs/crash-*.log`
//! with `0600` permissions — never transmits telemetry or query literals externally.

use rudmes_core::redact_secrets;
use rudmes_storage::{default_data_dir, ensure_secure_dir, ensure_secure_file};
use std::io::Write;
use std::time::{SystemTime, UNIX_EPOCH};

/// Installs a panic hook that persists a redacted local crash diagnostic file.
pub fn install_crash_reporter() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let msg = redact_secrets(&info.to_string());
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Ok(base) = default_data_dir() {
            let log_dir = base.join("logs");
            let _ = ensure_secure_dir(&log_dir);
            let path = log_dir.join(format!("crash-{ts}.log"));
            if let Ok(mut f) = std::fs::File::create(&path) {
                let report = format!(
                    "rudmes crash report\nversion={}\nos={}\narch={}\ntimestamp={ts}\ndetail={msg}\n",
                    env!("CARGO_PKG_VERSION"),
                    std::env::consts::OS,
                    std::env::consts::ARCH,
                );
                let _ = f.write_all(report.as_bytes());
                let _ = ensure_secure_file(&path);
            }
        }
        prev(info);
    }));
}
