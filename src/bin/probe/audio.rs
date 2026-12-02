//! Nonvisual native audio entrypoints. A listener opens only its output device.
use anyhow::{Context, Result, bail, ensure};
use noise_relay::client::playback::AudioWatch;
use noise_relay::{
    client::{
        Login,
        audio::{FRAMES, Listener, Publisher, Source, Transmit, VoiceDspConfig, VoiceInput},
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

fn refill_playback(
    output: &mut Playback,
    frame: &mut [i16; FRAMES * 2],
    offset: &mut usize,
    mut render: impl FnMut() -> Result<[i16; FRAMES * 2]>,
) -> Result<()> {
    // Keep 20 ms queued when the endpoint has room. Take one padding snapshot
    // so this wake has a bounded amount of work even as WASAPI consumes it.
    let mut remaining = output.frames_to_fill(FRAMES * 2)?;
    while remaining > 0 {
        if *offset == FRAMES {
            *frame = render()?;
            *offset = 0;
        }
        let count = remaining.min(FRAMES - *offset);
        let written = output.write(&frame[*offset * 2..(*offset + count) * 2])?;
        if written == 0 {
            break;
        }
        *offset += written;
        remaining -= written;
    }
    Ok(())
}

pub async fn run(args: &[OsString]) -> Result<()> {
    if matches!(args,[cmd] if cmd=="devices") {
        println!(
            "{}",
            serde_json::to_string_pretty(&native_audio::endpoint::devices()?)?
        );
        return Ok(());
    }
    if let [cmd, path] = args
        && cmd == "encode-clip"
    {
        return encode_wav_to_opus_json(Path::new(path));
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
        if processing == "aec" && !microphone.echo_cancellation_active() {
            println!("aec-unavailable");
        }
        loop {
            tokio::select! {
                _ = &mut timeout => break,
                _ = commands.recv() => break,
                _ = tick.tick() => {
                    while let Some(packet) = microphone.read()? {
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
            let mut deafened = false;
            let (mut voice_volume, mut game_volume) = (100u8, 100u8);
            let mut track_volumes = std::collections::HashMap::<u8, u16>::new();
            let mut idx = 0;
            while idx < options.len() {
                match options[idx].to_str() {
                    Some("--deafened") => {
                        deafened = true;
                        idx += 1;
                    }
                    Some("--volumes") if idx + 2 < options.len() => {
                        let v = text(&options[idx + 1])?.parse::<u8>()?;
                        let g = text(&options[idx + 2])?.parse::<u8>()?;
                        ensure!(v <= 100 && g <= 100, "volume must be between 0 and 100");
                        voice_volume = v;
                        game_volume = g;
                        idx += 3;
                    }
                    Some("--track-volumes") if idx + 1 < options.len() => {
                        let raw = text(&options[idx + 1])?;
                        for pair in raw.split(',').filter(|s| !s.is_empty()) {
                            let (t, pct) = pair
                                .split_once('=')
                                .context("invalid track volume pair")?;
                            let track = t.parse::<u8>()?;
                            let percent = pct.parse::<u16>()?;
                            ensure!(percent <= 200, "track volume must be between 0 and 200");
                            track_volumes.insert(track, percent);
                        }
                        idx += 2;
                    }
                    _ => bail!("invalid playback options"),
                }
            }
            let watches: Vec<AudioWatch> = serde_json::from_str(&tracks)?;
            ensure!(
                watches.len() <= noise_relay::control::MAX_TRACKS,
                "too many audio selections"
            );
            let mut mics = Vec::new();
            let mut game = None;
            let mut game_track = None;
            let mut soundboard_track = None;
            for selection in &watches {
                match selection {
                    AudioWatch::Microphone { audio } => mics.push(audio.track),
                    AudioWatch::Soundboard { audio } => {
                        soundboard_track = Some(audio.track);
                        mics.push(audio.track);
                    }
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
            let mut last_speakers = Vec::<u8>::new();
            let mut last_speaker_report = Instant::now();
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
                        Some(line) if line.starts_with("track-volume ") => {
                            if let Some((track,pct))=line[13..].split_once(' ')
                                && let (Ok(t),Ok(p))=(track.parse::<u8>(),pct.parse::<u16>())
                                && p<=200 {track_volumes.insert(t,p);}
                        }
                        _ => break,
                    },
                    result = listener.receive() => result?,
                    _ = tick.tick() => {
                        let now = Instant::now();
                        refill_playback(&mut output, &mut frame, &mut offset, || {
                            let mut pcm = listener.mixer.render_with_track_volumes(
                                now, game_track, voice_volume, game_volume, &track_volumes,
                            )?;
                            if deafened { pcm.fill(0); }
                            Ok(pcm)
                        })?;
                        if last_speaker_report.elapsed() >= Duration::from_millis(90) {
                            let mut speakers = if deafened { Vec::new() } else { listener.mixer.active_speakers(now, game_track) };
                            if let Some(sb) = soundboard_track {
                                speakers.retain(|&t| t != sb);
                            }
                            if speakers != last_speakers {
                                let joined: Vec<String> = speakers.iter().map(u8::to_string).collect();
                                println!("speaking {}", joined.join(","));
                                last_speakers = speakers;
                            }
                            last_speaker_report = now;
                        }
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
            let mut controlled = false;
            let mut device: Option<&str> = None;
            let mut echo = false;
            let mut reference: Option<&str> = None;
            let mut dsp_cfg = VoiceDspConfig::default();
            let mut idx = 0;
            while idx < opts.len() {
                match opts[idx].to_str() {
                    Some("--controlled") => {
                        controlled = true;
                        idx += 1;
                    }
                    Some("--aec") if idx + 1 < opts.len() => {
                        echo = true;
                        reference = opts[idx + 1].to_str();
                        idx += 2;
                    }
                    Some("--noise-suppress") => {
                        dsp_cfg.noise_suppression = true;
                        idx += 1;
                    }
                    Some("--noise-gate") if idx + 1 < opts.len() => {
                        dsp_cfg.noise_gate_db = text(&opts[idx + 1])?.parse::<i8>()?.clamp(-100, -10);
                        idx += 2;
                    }
                    Some(id) if !id.starts_with("--") && device.is_none() => {
                        device = Some(id);
                        idx += 1;
                    }
                    _ => bail!(
                        "mic accepts [input-device-id|default] [--aec output-device-id|default] [--noise-suppress] [--noise-gate db] [--controlled]"
                    ),
                }
            }
            let mut publisher =
                Publisher::open(&login, channel, tracks.parse()?, Source::Microphone).await?;
            let mut microphone = Microphone::open(
                device.filter(|v| *v != "default"),
                echo,
                reference.filter(|v| *v != "default"),
            )?;
            let mut input = VoiceInput::default();
            input.set_dsp(dsp_cfg);
            let mut commands = controlled.then(desktop_commands);
            let mut transmit = if controlled {
                Transmit::Muted
            } else {
                Transmit::Open
            };
            let mut gain = 1.;
            let mut last_speaking = false;
            if controlled {
                println!("ready");
                if echo && !microphone.echo_cancellation_active() {
                    println!("aec-unavailable");
                }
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
                            Ok(s) if s.starts_with("dsp ") => {
                                if let Some((sup, gate)) = s[4..].split_once(' ')
                                    && let (Ok(sp), Ok(db)) = (sup.parse::<u8>(), gate.parse::<i8>())
                                {
                                    dsp_cfg.noise_suppression = sp != 0;
                                    dsp_cfg.noise_gate_db = db.clamp(-100, -10);
                                    input.set_dsp(dsp_cfg);
                                }
                            }
                            Ok(_) | Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                                return Ok(());
                            }
                            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                        }
                    }
                }
                ensure!(!publisher.disconnected(), "voice connection closed");
                let mut captured_audio = false;
                while let Some(packet) = microphone.read()? {
                    captured_audio = true;
                    input.process_capture(
                        packet.qpc_100ns,
                        &packet.samples,
                        transmit,
                        gain,
                        packet.discontinuity,
                        |rtp, s| publisher.send(rtp, s),
                    )?;
                }
                if controlled && (captured_audio || !transmit.active()) {
                    let speaking = transmit.active() && input.is_speaking();
                    if speaking != last_speaking {
                        println!("speaking {}", if speaking { 1 } else { 0 });
                        last_speaking = speaking;
                    }
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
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
                        let now = Instant::now();
                        refill_playback(&mut output, &mut frame, &mut offset, || listener.mixer.render(now))?;
                    }
                }
            }
        }
        _ => bail!("unknown native audio command"),
    }
    Ok(())
}

fn encode_wav_to_opus_json(path: &Path) -> Result<()> {
    use opus::{Application, Bitrate, Channels, Encoder};

    let bytes = std::fs::read(path).context("reading audio file")?;
    ensure!(
        bytes.len() >= 44 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE",
        "only uncompressed PCM WAV files are supported natively here (use Web client for MP3/OGG/FLAC)"
    );
    let mut pos = 12usize;
    let mut channels = 0u16;
    let mut sample_rate = 0u32;
    let mut bits_per_sample = 0u16;
    let mut audio_format = 0u16;
    let mut pcm_data: Option<&[u8]> = None;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        pos += 8;
        if pos + size > bytes.len() {
            break;
        }
        if id == b"fmt " && size >= 16 {
            audio_format = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]);
            channels = u16::from_le_bytes([bytes[pos + 2], bytes[pos + 3]]);
            sample_rate = u32::from_le_bytes([
                bytes[pos + 4],
                bytes[pos + 5],
                bytes[pos + 6],
                bytes[pos + 7],
            ]);
            bits_per_sample = u16::from_le_bytes([bytes[pos + 14], bytes[pos + 15]]);
        } else if id == b"data" {
            pcm_data = Some(&bytes[pos..pos + size]);
        }
        pos += size + (size & 1);
    }
    ensure!(
        (audio_format == 1 || audio_format == 3)
            && (channels == 1 || channels == 2)
            && sample_rate >= 8000,
        "unsupported WAV format"
    );
    let raw = pcm_data.context("missing WAV data chunk")?;
    let mut stereo_in: Vec<[f32; 2]> = Vec::new();
    match (audio_format, bits_per_sample) {
        (1, 16) => {
            let step = usize::from(channels) * 2;
            for frame in raw.chunks_exact(step) {
                let l = f32::from(i16::from_le_bytes([frame[0], frame[1]])) / 32768.0;
                let r = if channels == 2 {
                    f32::from(i16::from_le_bytes([frame[2], frame[3]])) / 32768.0
                } else {
                    l
                };
                stereo_in.push([l, r]);
            }
        }
        (3, 32) => {
            let step = usize::from(channels) * 4;
            for frame in raw.chunks_exact(step) {
                let l = f32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]).clamp(-1.0, 1.0);
                let r = if channels == 2 {
                    f32::from_le_bytes([frame[4], frame[5], frame[6], frame[7]]).clamp(-1.0, 1.0)
                } else {
                    l
                };
                stereo_in.push([l, r]);
            }
        }
        _ => bail!("expected 16-bit PCM or 32-bit float WAV"),
    }
    ensure!(!stereo_in.is_empty(), "empty WAV audio");
    let out_len = ((stereo_in.len() as u128 * 48_000) / u128::from(sample_rate)) as usize;
    let mut resampled = Vec::with_capacity(out_len * 2);
    let ratio = sample_rate as f64 / 48_000.0;
    for i in 0..out_len {
        let src = i as f64 * ratio;
        let idx = (src as usize).min(stereo_in.len() - 1);
        let next = (idx + 1).min(stereo_in.len() - 1);
        let frac = (src - idx as f64) as f32;
        let l = stereo_in[idx][0] + (stereo_in[next][0] - stereo_in[idx][0]) * frac;
        let r = stereo_in[idx][1] + (stereo_in[next][1] - stereo_in[idx][1]) * frac;
        resampled.push((l * 32767.0).round().clamp(-32768.0, 32767.0) as i16);
        resampled.push((r * 32767.0).round().clamp(-32768.0, 32767.0) as i16);
    }

    let mut enc = Encoder::new(48_000, Channels::Stereo, Application::Audio)?;
    enc.set_bitrate(Bitrate::Bits(128_000))?;
    let frame_samples = 960 * 2; // 20 ms stereo
    let mut framed = Vec::new();
    let mut packet = [0u8; 1024];
    let mut frame_count = 0u32;
    for chunk in resampled.chunks(frame_samples) {
        let mut buf = [0i16; 960 * 2];
        buf[..chunk.len()].copy_from_slice(chunk);
        let n = enc.encode(&buf, &mut packet)?;
        framed.extend_from_slice(&(n as u16).to_le_bytes());
        framed.extend_from_slice(&packet[..n]);
        frame_count += 1;
    }
    let duration_ms = u64::from(frame_count) * 20;
    let out_path = path.with_extension("noiseopus");
    std::fs::write(&out_path, &framed)?;
    println!(
        "{}",
        serde_json::json!({
            "opus_path": out_path.to_string_lossy(),
            "frame_count": frame_count,
            "duration_ms": duration_ms,
            "size_bytes": framed.len(),
        })
    );
    Ok(())
}

pub(super) fn desktop_commands() -> tokio::sync::mpsc::Receiver<String> {
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    std::thread::spawn(move || {
        use std::io::BufRead;
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            let clean = line.trim_start_matches('\u{feff}').trim_end_matches('\r').to_owned();
            if tx.blocking_send(clean).is_err() {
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
