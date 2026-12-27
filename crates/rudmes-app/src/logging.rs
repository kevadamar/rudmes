//! Structured rotating logging (`tracing` + `tracing-appender`) with secret redaction.

use anyhow::Result;
use rudmes_core::redact_secrets;
use rudmes_storage::{default_data_dir, ensure_secure_dir};
use std::io::{self, Write};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;

/// Holds the background writer guard alive for the lifetime of the application.
#[derive(Debug)]
pub struct LoggingGuard {
    _file_guard: Option<WorkerGuard>,
}

/// Wrapper writer that scrubs secrets on every emitted log line.
struct RedactingWriter<W>(W);

impl<W: Write> Write for RedactingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let text = String::from_utf8_lossy(buf);
        let scrubbed = redact_secrets(&text);
        self.0.write_all(scrubbed.as_bytes())?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// `MakeWriter` factory producing [`RedactingWriter`] around an inner maker.
#[derive(Clone)]
struct RedactingMakeWriter<M>(M);

impl<'a, M> MakeWriter<'a> for RedactingMakeWriter<M>
where
    M: MakeWriter<'a>,
{
    type Writer = RedactingWriter<M::Writer>;

    fn make_writer(&'a self) -> Self::Writer {
        RedactingWriter(self.0.make_writer())
    }
}

/// Initializes structured tracing with secret redaction and daily rotating file logs.
pub fn init_logging() -> Result<LoggingGuard> {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,rudmes=debug,gpui=warn"));

    let log_dir = default_data_dir().map(|d| d.join("logs"));
    let file_guard = match log_dir {
        Ok(dir) => {
            if ensure_secure_dir(&dir).is_ok() {
                let appender = tracing_appender::rolling::daily(&dir, "rudmes.log");
                let (non_blocking, guard) = tracing_appender::non_blocking(appender);
                let _ = tracing_subscriber::fmt()
                    .with_env_filter(filter)
                    .with_ansi(false)
                    .with_target(true)
                    .with_writer(RedactingMakeWriter(non_blocking))
                    .try_init();
                Some(guard)
            } else {
                init_stderr_fallback(filter);
                None
            }
        }
        Err(_) => {
            init_stderr_fallback(filter);
            None
        }
    };

    tracing::info!("rudmes structured logging initialized (secret redaction active)");
    Ok(LoggingGuard {
        _file_guard: file_guard,
    })
}

fn init_stderr_fallback(filter: EnvFilter) {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(RedactingMakeWriter(io::stderr))
        .try_init();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacting_writer_scrubs_credentials() {
        let mut buf = Vec::new();
        {
            let mut writer = RedactingWriter(&mut buf);
            writer
                .write_all(b"connect postgres://alice:topsecret@localhost/db\n")
                .unwrap();
        }
        let out = String::from_utf8(buf).unwrap();
        assert!(!out.contains("topsecret"));
        assert!(out.contains("[REDACTED]"));
    }
}
