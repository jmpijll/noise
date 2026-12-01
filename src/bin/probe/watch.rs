//! Run a receiving-only native viewer until the sources end or the user stops it.
use anyhow::{Context, Result, ensure};
use noise_relay::{
    client::{
        Login,
        playback::{NativeVideoReceiver, Publication},
        publish::VideoColor,
    },
    native_video::decoder::{PresentationColor, PresentationConfig, PresentationSink, Slot},
};
use std::{ffi::OsString, path::Path, time::Duration};
use tokio::{sync::watch, task::JoinSet};

pub async fn run(args: &[OsString]) -> Result<()> {
    let [member, channel, tracks, options @ ..] = args else {
        anyhow::bail!(
            "watch <member-file> <voice-channel> <video-track[,video-track]> [--generations N[,N]] [--hdr-output|--sdr-output] [--seconds N] [--embed PANEL]"
        );
    };
    let login = Login::load(Path::new(member))?;
    let channel = channel.to_str().context("invalid channel")?.parse()?;
    let tracks = tracks
        .to_str()
        .context("invalid tracks")?
        .split(',')
        .map(str::parse::<u8>)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    ensure!(
        matches!(tracks.len(), 1 | 2) && tracks.first() != tracks.get(1),
        "select one or two distinct video tracks"
    );
    let mut hdr = None;
    let mut seconds = None;
    let mut generations = None;
    let mut panel = None;
    let mut options = options.iter();
    while let Some(option) = options.next() {
        match option.to_str() {
            Some("--embed") => {
                ensure!(panel.is_none(), "playback panel supplied twice");
                let handle = options
                    .next()
                    .and_then(|v| v.to_str())
                    .context("missing playback panel")?
                    .parse::<usize>()?;
                ensure!(handle != 0, "invalid playback panel");
                panel = Some(handle);
            }
            Some("--generations") => {
                ensure!(generations.is_none(), "generations supplied twice");
                let values = options
                    .next()
                    .and_then(|v| v.to_str())
                    .context("missing publication generations")?
                    .split(',')
                    .map(str::parse::<u64>)
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                ensure!(
                    values.len() == tracks.len(),
                    "supply one generation per track"
                );
                generations = Some(values);
            }
            Some("--hdr-output" | "--sdr-output") => {
                ensure!(hdr.is_none(), "choose one output colour mode");
                hdr = Some(option == "--hdr-output");
            }
            Some("--seconds") => {
                let duration = options
                    .next()
                    .and_then(|v| v.to_str())
                    .context("missing duration")?
                    .parse::<u32>()?;
                ensure!(duration > 0, "duration must be positive");
                seconds = Some(duration);
            }
            _ => anyhow::bail!("unknown watch option"),
        }
    }
    let open = async |index: usize| {
        let track = tracks[index];
        match &generations {
            Some(values) => {
                NativeVideoReceiver::watch_publication(
                    &login,
                    channel,
                    Publication {
                        track,
                        generation: values[index],
                    },
                )
                .await
            }
            None => NativeVideoReceiver::watch(&login, channel, track).await,
        }
    };
    let left = open(0);
    let right = async {
        match tracks.get(1) {
            Some(_) => Ok(Some(open(1).await?)),
            None => Ok::<_, anyhow::Error>(None),
        }
    };
    let (left, right) = tokio::try_join!(left, right)?;
    let inputs = [
        left.color(),
        right
            .as_ref()
            .map_or(VideoColor::Sdr, NativeVideoReceiver::color),
    ];
    let codecs = [Some(left.codec), right.as_ref().map(|r| r.codec)];
    let config = PresentationConfig {
        tracks: [tracks[0], tracks.get(1).copied().unwrap_or(tracks[0])],
        pace_buffer_ms: 6,
        ..Default::default()
    };
    let tile_count = tracks.len() as u32;
    let mut sink = tokio::task::spawn_blocking(move || {
        let pq = match hdr {
            Some(required) => required,
            None if inputs.contains(&VideoColor::Hdr) => {
                PresentationSink::active_hdr_output_available()?
            }
            None => false,
        };
        let color = if pq {
            PresentationColor::Pq2020
        } else {
            PresentationColor::Sdr709
        };
        let config = PresentationConfig { color, ..config };
        match panel {
            Some(panel) => {
                PresentationSink::open_embedded_playback(config, inputs, panel, tile_count)
            }
            None => PresentationSink::open_playback(config, inputs),
        }
    })
    .await??;
    let (stop, token) = watch::channel(false);
    let mut tasks = JoinSet::new();
    let started = std::time::Instant::now();
    let left_tap = sink.take_tap(Slot::Left)?;
    let left_stop = token.clone();
    let report_size = move |track: u8| {
        move |(width, height)| {
            if panel.is_some() {
                println!("video-size {track} {width} {height}");
            }
        }
    };
    let left_report = report_size(tracks[0]);
    tasks.spawn(async move {
        (
            0,
            left.present_with_size(left_tap, left_stop, left_report)
                .await,
        )
    });
    if let Some(right) = right {
        let tap = sink.take_tap(Slot::Right)?;
        let report = report_size(tracks[1]);
        tasks.spawn(async move { (1, right.present_with_size(tap, token, report).await) });
    }
    let limit = async {
        match seconds {
            Some(s) => tokio::time::sleep(Duration::from_secs(s.into())).await,
            None => std::future::pending().await,
        }
    };
    tokio::pin!(limit);
    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);
    let mut ending = false;
    let mut pictures = [0u64; 2];
    let mut ended_ms = [0u64; 2];
    let mut errors = Vec::new();
    while !tasks.is_empty() {
        tokio::select! {
            _ = sink.stopped(), if !ending => {ending=true;stop.send_replace(true);}
            signal=&mut ctrl_c, if !ending => {signal?;ending=true;stop.send_replace(true);}
            _=&mut limit, if !ending => {ending=true;stop.send_replace(true);}
            Some(result) = tasks.join_next() => {
                let (index, result) = result?;
                ended_ms[index] = started.elapsed().as_millis() as u64;
                match result {
                    Ok(count) => pictures[index] = count,
                    Err(error) => {
                        eprintln!("video watch on track {} ended: {error}", tracks[index]);
                        errors.push(error);
                    }
                }
            }
        }
    }
    let report = tokio::task::spawn_blocking(move || sink.finish()).await??;
    let tiles: Vec<_> = tracks.iter().enumerate().map(|(idx, track)| {
        let slot = &report.slots[idx];
        serde_json::json!({"track":track, "codec":codecs[idx], "decoded_pictures":pictures[idx],
            "presented_updates":slot.presented_updates, "ended_ms":ended_ms[idx],
            "last_present_ms":slot.last_update_at.map(|at| at.saturating_duration_since(started).as_millis())})
    }).collect();
    println!(
        "{}",
        serde_json::json!({"tracks":tiles, "output_color":report.color, "decoded_pictures":pictures.iter().sum::<u64>(),"successful_presents":report.successful_presents,
        "occluded_presents":report.occluded_presents,"failed_presents":report.failed_presents})
    );
    if let Some(error) = errors.into_iter().next() {
        return Err(error);
    }
    Ok(())
}
