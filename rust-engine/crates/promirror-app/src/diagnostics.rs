//! Log files, which are written in the background and never grow past a fixed size.

use promirror_core::rotating_log::{log_dir, LogSink};

const APP_LOG_BYTES: u64 = 4 * 1024 * 1024;
const METRICS_BYTES: u64 = 8 * 1024 * 1024;

/// Sends the program's messages to `%LOCALAPPDATA%\ProMirror\app.log`; it has no console.
pub fn init_logging() {
    let sink = LogSink::open(log_dir().join("app.log"), APP_LOG_BYTES);
    let panics = sink.clone();
    std::panic::set_hook(Box::new(move |info| {
        panics.line(&format!("PANIC {info}"));
        panics.flush();
    }));
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(move || sink.clone())
        .try_init();
}

/// Takes one line a second for each phone.
pub fn metrics_log() -> LogSink {
    LogSink::open(log_dir().join("live_metrics.log"), METRICS_BYTES)
}
