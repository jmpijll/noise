//! Share only the item returned by the interactive Windows Graphics Capture picker.
use anyhow::{Context, Result, ensure};
use noise_relay::{
    client::Login,
    native_audio::{self, Source},
    window_capture::{
        selected::SelectedSource,
        share::{CaptureColor, ShareRateControl, ShareRateMode, ShareSettings},
    },
};
use std::{ffi::OsString, path::Path, time::Duration};
use tokio::sync::{oneshot, watch};
use windows::{
    Win32::{
        Foundation::HWND,
        System::WinRT::{RO_INIT_SINGLETHREADED, RoInitialize, RoUninitialize},
        UI::WindowsAndMessaging::*,
    },
    core::w,
};

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() }
    }
}
struct Window(HWND);
impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

async fn pick(
    commands: &mut tokio::sync::mpsc::Receiver<String>,
) -> Result<Option<SelectedSource>> {
    // The helper's main thread owns the picker and its parent. The WinForms
    // process remains independently responsive throughout the user's selection.
    let owner = Window(unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("STATIC"),
            w!("Noise — Choose a screen or window"),
            WS_OVERLAPPED | WS_CAPTION | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            360,
            64,
            None,
            None,
            None,
            None,
        )?
    });
    unsafe {
        let _ = SetForegroundWindow(owner.0);
    }
    let selection = SelectedSource::pick(owner.0)?;
    tokio::pin!(selection);
    let mut messages = tokio::time::interval(Duration::from_millis(12));
    loop {
        tokio::select! {
            answer = &mut selection => return answer,
            _ = commands.recv() => return Ok(None),
            _ = messages.tick() => unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT { return Ok(None); }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
    }
}

pub async fn run(args: &[OsString]) -> Result<()> {
    let [member, channel, track, color, fps, kbps, mode, extra @ ..] = args else {
        anyhow::bail!(
            "share-picker <membership> <channel> <video-track> <sdr|hdr> <fps> <kbps> <auto|manual> [audio-track process-id]"
        );
    };
    let login = if member == "-" {
        use std::io::{BufRead, Read};
        // Stdin owns its shared line buffer. The command reader can consume any
        // bytes already buffered after the login line.
        let mut line = Vec::new();
        std::io::stdin()
            .lock()
            .take(4097)
            .read_until(b'\n', &mut line)?;
        ensure!(
            line.len() <= 4096 && line.ends_with(b"\n"),
            "invalid stdin login line"
        );
        serde_json::from_slice::<Login>(&line)
            .map_err(|_| anyhow::anyhow!("invalid stdin login JSON"))?
    } else {
        Login::load(Path::new(member))?
    };
    fn number<T: std::str::FromStr>(v: &OsString) -> Result<T> {
        v.to_str()
            .and_then(|s| s.parse().ok())
            .context("invalid numeric argument")
    }
    let channel = number(channel)?;
    let track = number(track)?;
    let color = match color.to_str() {
        Some("sdr") => CaptureColor::Sdr,
        Some("hdr") => CaptureColor::Hdr,
        _ => anyhow::bail!("choose SDR or HDR"),
    };
    let mode = match mode.to_str() {
        Some("auto") => ShareRateMode::Auto,
        Some("manual") => ShareRateMode::Manual,
        _ => anyhow::bail!("choose Auto or Manual"),
    };
    let settings = ShareSettings {
        fps: number(fps)?,
        requested_kbps: number(kbps)?,
        color,
    };
    let game = match extra {
        [] => None,
        [audio, pid] => {
            let audio = number(audio)?;
            let pid = number(pid)?;
            ensure!(
                audio != track && pid != 0,
                "choose a separate audio track and a process"
            );
            Some((audio, pid))
        }
        _ => anyhow::bail!("select one game-audio process"),
    };
    unsafe {
        RoInitialize(RO_INIT_SINGLETHREADED)?;
    }
    let _apartment = Apartment;
    let mut commands = super::audio::desktop_commands();
    println!("picking");
    let Some(source) = pick(&mut commands).await? else {
        println!("cancelled");
        return Ok(());
    };
    let (stop, cancelled) = watch::channel(false);
    let (ready, initialized) = oneshot::channel();
    let (announce, announced) = oneshot::channel();
    let sharing = source.publish_with_control(
        &login,
        channel,
        track,
        settings,
        cancelled,
        ShareRateControl {
            mode,
            status: None,
            publication: Some(announce),
            ready: Some(ready),
        },
    );
    tokio::pin!(sharing);
    let sound = async {
        if initialized.await.is_err() {
            return Ok(());
        }
        println!("ready");
        if let Some((track, pid)) = game {
            let publication = announced.await.context("missing game audio publication")?;
            native_audio::publish_game(
                &login,
                channel,
                track,
                publication,
                Source::ProcessTree(pid),
                std::future::pending(),
            )
            .await?;
        }
        Ok::<(), anyhow::Error>(())
    };
    tokio::pin!(sound);
    let mut sound_running = true;
    loop {
        tokio::select! {
            report = &mut sharing => { report?; return Ok(()); }
            result = &mut sound, if sound_running => {
                sound_running = false;
                if result.is_err() { println!("audio-unavailable"); }
            }
            _ = commands.recv() => { stop.send_replace(true); sharing.await?; return Ok(()); }
        }
    }
}
