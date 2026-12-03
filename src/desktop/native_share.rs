use std::{
    io::{BufRead, BufReader, Write},
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use tao::event_loop::EventLoopProxy;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

use super::{UserEvent, config::url_origin};

pub(super) fn helper() -> Option<PathBuf> {
    let path = std::env::current_exe()
        .ok()?
        .with_file_name("noise-probe.exe");
    path.is_file().then_some(path)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Options {
    channel: i64,
    track: u8,
    fps: u16,
    kbps: u32,
    mode: String,
    color: String,
    audio_track: Option<u8>,
    audio_pid: Option<u32>,
    pin: String,
    session: String,
}

fn relay_address(active: &str, origin: &str) -> Result<String> {
    let active_origin = url_origin(active).context("No active server")?;
    ensure!(
        url_origin(origin).as_ref() == Some(&active_origin)
            && !matches!(
                active_origin.as_str(),
                "http://noise.localhost" | "https://noise.localhost"
            ),
        "Choose the active Noise server first"
    );
    let uri = active_origin.parse::<wry::http::Uri>()?;
    let host = uri.host().context("Missing active server hostname")?;
    Ok(format!("{host}:47990"))
}

pub(super) struct NativeShare {
    pub id: u64,
    child: Child,
    input: Option<ChildStdin>,
}

impl NativeShare {
    pub fn start(
        id: u64,
        payload: &Value,
        active: &str,
        origin: &str,
        proxy: EventLoopProxy<UserEvent>,
    ) -> Result<Self> {
        let address = relay_address(active, origin)?;
        let opts = Options::deserialize(payload)
            .map_err(|_| anyhow::anyhow!("Invalid native share options"))?;
        ensure!(
            opts.channel > 0
                && (1..=120).contains(&opts.fps)
                && (1..=1_000_000).contains(&opts.kbps)
                && matches!(opts.color.as_str(), "sdr" | "hdr")
                && matches!(opts.mode.as_str(), "auto" | "manual"),
            "Invalid capture settings"
        );
        let mut command = Command::new(helper().context("Native capture helper is missing")?);
        command.args(["share-picker", "-"]).args([
            opts.channel.to_string(),
            opts.track.to_string(),
            opts.color,
            opts.fps.to_string(),
            opts.kbps.to_string(),
            opts.mode,
        ]);
        match (opts.audio_track, opts.audio_pid) {
            (Some(track), Some(pid)) if pid > 0 && track != opts.track => {
                command.args([track.to_string(), pid.to_string()]);
            }
            (None, None) => {}
            _ => anyhow::bail!("Choose a separate audio track and process"),
        }
        let login = serde_json::to_vec(
            &json!({"address": address, "pin": opts.pin, "session": opts.session}),
        )?;
        ensure!(
            !opts.pin.is_empty() && !opts.session.is_empty() && login.len() < 4096,
            "Invalid native login"
        );
        let mut child = command
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("Could not launch native capture")?;
        let mut share = Self {
            id,
            input: child.stdin.take(),
            child,
        };
        let input = share
            .input
            .as_mut()
            .context("Missing native capture input")?;
        input.write_all(&login)?;
        input.write_all(b"\n")?;
        input.flush()?;

        let stdout = share
            .child
            .stdout
            .take()
            .context("Missing native capture output")?;
        let mut stderr = share
            .child
            .stderr
            .take()
            .context("Missing native capture diagnostics")?;
        // Never copy raw child diagnostics (which can include remote errors) into web content or logs.
        thread::spawn(move || {
            let _ = std::io::copy(&mut stderr, &mut std::io::sink());
        });
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let state = match line.as_str() {
                    "picking" => "picking",
                    "ready" => "ready",
                    "cancelled" => "cancelled",
                    _ => continue,
                };
                if proxy
                    .send_event(UserEvent::ShareStatus { id, state })
                    .is_err()
                {
                    return;
                }
            }
            let _ = proxy.send_event(UserEvent::ShareExit(id));
        });
        Ok(share)
    }

    pub fn wait(&mut self) -> bool {
        self.child.wait().is_ok_and(|status| status.success())
    }
}

impl Drop for NativeShare {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_some() {
            return;
        }
        if let Some(mut input) = self.input.take() {
            let _ = input.write_all(b"stop\n");
        }
        let deadline = Instant::now() + Duration::from_millis(750);
        while Instant::now() < deadline {
            if self.child.try_wait().ok().flatten().is_some() {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_capture_uses_only_the_active_server_host() {
        let active = "https://room.example:4433/client/#invite";
        assert_eq!(
            relay_address(active, "https://room.example:4433/client/").unwrap(),
            "room.example:47990"
        );
        assert!(relay_address(active, "https://room.example/").is_err());
        assert!(relay_address(active, "https://other.example/").is_err());
        assert!(relay_address(super::super::LAUNCHER_URL, super::super::LAUNCHER_URL).is_err());
    }
}
