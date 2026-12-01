//! Nonvisual native audio entrypoints. A listener opens only its output device.
use anyhow::{Context, Result, bail, ensure};
use noise_relay::client::playback::AudioWatch;
use noise_relay::{
    client::{
        Login,
        audio::{FRAMES, Listener, Publisher, Source, Transmit, VoiceInput},
    },
    native_audio::{
        self,
        endpoint::{Microphone, Playback},
    },
};
use std::{
    ffi::OsString,
    path::Path,
    time::{Duration, Instant},
};
use tokio::time::{MissedTickBehavior, interval};

pub async fn run(args: &[OsString]) -> Result<()> {
    if matches!(args,[cmd] if cmd=="devices") {
        println!(
            "{}",
            serde_json::to_string_pretty(&native_audio::endpoint::devices()?)?
        );
        return Ok(());
    }
    if let [cmd, input, output, processing] = args
        && cmd == "check-mic"
    {
        ensure!(
            processing == "raw" || processing == "aec",
            "choose raw or aec"
        );
        let mut microphone = Microphone::open(
            input.to_str().filter(|s| *s != "default"),
            processing == "aec",
            output.to_str().filter(|s| *s != "default"),
        )?;
        let mut commands = desktop_commands();
        let mut tick = interval(Duration::from_millis(4));
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let timeout = tokio::time::sleep(Duration::from_secs(60));
        tokio::pin!(timeout);
        let mut last = Instant::now();
        let mut peak = 0u16;
        println!("ready");
        loop {
            tokio::select! {
                _ = &mut timeout => break,
                _ = commands.recv() => break,
                _ = tick.tick() => {
                    if let Some(packet) = microphone.read()? {
                        peak = peak.max(packet.samples.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0));
                    }
                    if last.elapsed() >= Duration::from_millis(100) {
                        println!("peak {}", u32::from(peak)*100/32768);
                        peak = 0;
                        last = Instant::now();
                    }
                }
            }
        }
        return Ok(());
    }
    let [mode, file, channel, tracks, seconds, opts @ ..] = args else {
        bail!(
            "audio devices | audio <listen|focus|mic|game> <member.json> <channel> <track(s)|none> <seconds> [options]"
        )
    };
    let login = Login::load(Path::new(file))?;
    let text = |s: &OsString| {
        s.to_str()
            .context("invalid command argument")
            .map(str::to_owned)
    };
    let channel = text(channel)?.parse()?;
    let length = text(seconds)?.parse::<u64>()?;
    ensure!((1..=86400).contains(&length), "seconds must be 1–86400");
    let duration = Duration::from_secs(length);
    let tracks = text(tracks)?;
    match mode.to_str() {
        Some("mix") => {
            let (device, options) = opts
                .split_first()
                .context("mix requires an output device or default")?;
            let mut deafened = options.first().is_some_and(|s| s == "--deafened");
            let (mut voice_volume, mut game_volume) = match &options[usize::from(deafened)..] {
                [] => (100, 100),
                [flag, voice, game] if flag == "--volumes" => {
                    let v = text(voice)?.parse::<u8>()?;
                    let g = text(game)?.parse::<u8>()?;
                    ensure!(v <= 100 && g <= 100, "volume must be between 0 and 100");
                    (v, g)
                }
                _ => bail!("invalid playback options"),
            };
            let watches: Vec<AudioWatch> = serde_json::from_str(&tracks)?;
            ensure!(
                watches.len() <= noise_relay::control::MAX_TRACKS,
                "too many audio selections"
            );
            let mut mics = Vec::new();
            let mut game = None;
            let mut game_track = None;
            for selection in &watches {
                match selection {
                    AudioWatch::Microphone { audio } => mics.push(audio.track),
                    AudioWatch::Game { video, audio } => {
                        game_track = Some(audio.track);
                        ensure!(
                            game.replace(video.track).is_none(),
                            "select one game for sound"
                        );
                    }
                }
            }
            let mut listener = Listener::open_focused(&login, channel, &[], None).await?;
            let change = listener.prepare_focus(&mics, game).await?;
            ensure!(change.matches(&watches), "selected audio publication ended");
            listener.apply_focus(change)?;
            let mut output = Playback::open(device.to_str().filter(|s| *s != "default"))?;
            let mut commands = desktop_commands();
            let mut tick = interval(Duration::from_millis(3));
            tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
            let end = tokio::time::sleep(duration);
            tokio::pin!(end);
            let mut frame = [0i16; FRAMES * 2];
            let mut offset = FRAMES;
            println!("ready");
            loop {
                tokio::select! {
                    _ = &mut end => break,
                    command = commands.recv() => match command.as_deref() {
                        Some("deafen") => { deafened = true; frame.fill(0); }
                        Some("undeafen") => { deafened = false; offset = FRAMES; }
                        Some("continue") => (),
                        Some(line) if line.starts_with("volumes ") => {
                            if let Some((voice,game))=line[8..].split_once(' ')
                                && let (Ok(v),Ok(g))=(voice.parse::<u8>(),game.parse::<u8>())
                                && v<=100 && g<=100 {voice_volume=v;game_volume=g;}
                        }
                        _ => break,
                    },
                    result = listener.receive() => result?,
                    _ = tick.tick() => {
                        if offset == FRAMES {
                            frame = listener.mixer.render_with_volumes(Instant::now(),game_track,voice_volume,game_volume)?;
                            if deafened { frame.fill(0); }
                            offset = 0;
                        }
                        offset += output.write(&frame[offset*2..])?;
                    }
                }
            }
        }
        Some("game") => {
            let [video, pid] = opts else {
                bail!(
                    "game audio requires the associated video track and an explicitly selected process ID"
                )
            };
            let input = native_audio::Source::ProcessTree(text(pid)?.parse()?);
            let video = noise_relay::client::playback::PlaybackCatalog::fetch(&login, channel)
                .await?
                .video_publication(text(video)?.parse()?)?;
            let dropped = native_audio::publish_game(
                &login,
                channel,
                tracks.parse()?,
                video,
                input,
                tokio::time::sleep(duration),
            )
            .await?;
            println!("dropped_capture_packets={dropped}");
        }
        Some("mic") => {
            let controlled = opts.last().is_some_and(|s| s == "--controlled");
            let opts = if controlled {
                &opts[..opts.len() - 1]
            } else {
                opts
            };
            let (device, echo, reference) = match opts {
                [] => (None, false, None),
                [id] => (id.to_str(), false, None),
                [id, flag, out] if flag == "--aec" => (id.to_str(), true, out.to_str()),
                _ => {
                    bail!("mic accepts [input-device-id|default] [--aec output-device-id|default]")
                }
            };
            let mut publisher =
                Publisher::open(&login, channel, tracks.parse()?, Source::Microphone).await?;
            let mut microphone = Microphone::open(
                device.filter(|v| *v != "default"),
                echo,
                reference.filter(|v| *v != "default"),
            )?;
            let mut input = VoiceInput::default();
            let mut commands = controlled.then(desktop_commands);
            let mut transmit = if controlled {
                Transmit::Muted
            } else {
                Transmit::Open
            };
            let mut gain = 1.;
            if controlled {
                println!("ready");
            }
            let end = Instant::now() + duration;
            while Instant::now() < end {
                if let Some(rx) = &mut commands {
                    loop {
                        match rx.try_recv() {
                            Ok(s) if s == "mute" => transmit = Transmit::Muted,
                            Ok(s) if s == "unmute" => transmit = Transmit::Open,
                            Ok(s) if s.starts_with("gain ") => {
                                let percent: u8 = s[5..].parse()?;
                                ensure!(percent <= 200, "invalid microphone gain");
                                gain = f32::from(percent) / 100.;
                            }
                            Ok(_) | Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                                return Ok(());
                            }
                            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                        }
                    }
                }
                ensure!(!publisher.disconnected(), "voice connection closed");
                if let Some(packet) = microphone.read()? {
                    input.process_at(
                        packet.first_frame,
                        &packet.samples,
                        transmit,
                        gain,
                        packet.discontinuity,
                        |rtp, s| publisher.send(rtp, s),
                    )?;
                } else {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            }
        }
        Some("listen" | "focus") => {
            let focused = mode == "focus";
            let ids = |input: &str| {
                input
                    .split(',')
                    .map(str::parse)
                    .collect::<Result<Vec<u8>, _>>()
            };
            let (mut listener, microphones, device) = if focused {
                let [mics, device @ ..] = opts else {
                    bail!("focus requires <microphone-ids|none> [output-device]");
                };
                ensure!(device.len() <= 1, "focus accepts one output device");
                let list = text(mics)?;
                let mics = if list == "none" {
                    Vec::new()
                } else {
                    ids(&list)?
                };
                (
                    Listener::open_focused(&login, channel, &mics, focus_track(&tracks)?).await?,
                    mics,
                    device.first(),
                )
            } else {
                ensure!(opts.len() <= 1, "listen accepts one output device");
                (
                    Listener::open(&login, channel, &ids(&tracks)?).await?,
                    Vec::new(),
                    opts.first(),
                )
            };
            let mut output =
                Playback::open(device.and_then(|s| s.to_str()).filter(|s| *s != "default"))?;
            let (send, mut input) = tokio::sync::mpsc::channel(4);
            let mut read_focus = focused;
            if focused {
                // A console read can block until another line is entered. A plain
                // thread does not hold Tokio shutdown open when playback times out.
                std::thread::spawn(move || {
                    use std::io::BufRead;
                    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                        if send.blocking_send(line).is_err() {
                            break;
                        }
                    }
                });
            }
            let mut switching = tokio::task::JoinSet::new();
            let mut tick = interval(Duration::from_millis(3));
            tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
            let end = tokio::time::sleep(duration);
            tokio::pin!(end);
            let mut frame = [0i16; FRAMES * 2];
            let mut offset = FRAMES;
            loop {
                tokio::select! {
                    _=&mut end=>break,
                    result=listener.receive()=>{result?;},
                    line=input.recv(), if read_focus && switching.is_empty()=>match line {
                        None => read_focus=false,
                        Some(line) => match focus_track(line.trim()) {
                            Ok(video)=>{switching.spawn(listener.prepare_focus(&microphones, video));}
                            Err(error)=>eprintln!("focus unchanged: {error}"),
                        }
                    },
                    Some(change)=switching.join_next()=>match change?.and_then(|c| listener.apply_focus(c)) {
                        Ok(())=>{offset=FRAMES; eprintln!("audio focus changed");}
                        Err(error)=>eprintln!("focus unchanged: {error}"),
                    },
                    _=tick.tick()=>{
                        if offset==FRAMES {frame=listener.mixer.render(Instant::now())?;offset=0;}
                        offset+=output.write(&frame[offset*2..])?;
                    }
                }
            }
        }
        _ => bail!("unknown native audio command"),
    }
    Ok(())
}

pub(super) fn desktop_commands() -> tokio::sync::mpsc::Receiver<String> {
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    std::thread::spawn(move || {
        use std::io::BufRead;
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if tx.blocking_send(line).is_err() {
                break;
            }
        }
    });
    rx
}

fn focus_track(value: &str) -> Result<Option<u8>> {
    if value == "none" {
        Ok(None)
    } else {
        Ok(Some(
            value.parse().context("enter a video track ID or none")?,
        ))
    }
}
