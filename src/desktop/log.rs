//! The desktop log: `%LOCALAPPDATA%\Noise\logs\desktop.log`, for diagnosing
//! failures the page cannot show (the capture helper's diagnostics, a
//! WebView2 process that failed or stopped answering). Local only: nothing
//! here reaches a page or leaves the machine. One file of at most
//! [`MAX_BYTES`], with the previous one kept as `desktop.log.1`.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::PathBuf,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

/// Size at which the log moves to `desktop.log.1` and starts again.
const MAX_BYTES: u64 = 1024 * 1024;
/// Longest line kept (longer ones are cut).
const MAX_LINE: usize = 2000;

static LOCK: Mutex<()> = Mutex::new(());

pub fn path() -> PathBuf {
    super::config::app_data_dir().join("logs").join("desktop.log")
}

/// Append one line from `source` ("probe", "webview", ...). Failures to
/// write are ignored: the log never stops the app.
pub fn line(source: &str, text: &str) {
    let entry = entry(now_ms(), source, text);
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = path();
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if fs::metadata(&path).is_ok_and(|m| m.len() >= MAX_BYTES) {
        let _ = fs::rename(&path, path.with_extension("log.1"));
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = file.write_all(entry.as_bytes());
    }
}

fn now_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis())
}

/// `<unix ms> [source] text\n`, on one line, control characters replaced
/// and cut at [`MAX_LINE`] characters.
fn entry(ms: u128, source: &str, text: &str) -> String {
    let clean: String = text
        .trim_end()
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_LINE)
        .collect();
    format!("{ms} [{source}] {clean}\n")
}

/// `text` with every non-empty secret replaced by `[redacted]` (the helper
/// is given the member's session and the server pin; neither belongs in a
/// file).
pub fn redact(text: &str, secrets: &[&str]) -> String {
    secrets
        .iter()
        .filter(|s| s.len() >= 4)
        .fold(text.to_owned(), |acc, secret| acc.replace(secret, "[redacted]"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_are_one_clean_line_without_secrets() {
        assert_eq!(entry(5, "probe", "relay closed\r\n"), "5 [probe] relay closed\n");
        assert_eq!(entry(5, "probe", "a\nb\tc"), "5 [probe] a b c\n");
        assert_eq!(entry(1, "x", &"y".repeat(5000)).len(), "1 [x] ".len() + MAX_LINE + 1);
        let text = "join failed for session s3cr3t-token at pin ab12-cd34";
        assert_eq!(
            redact(text, &["s3cr3t-token", "ab12-cd34", ""]),
            "join failed for session [redacted] at pin [redacted]"
        );
    }
}
