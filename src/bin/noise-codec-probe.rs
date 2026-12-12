//! Bounded native AV1 codec payload probe for `noise-relay`.
//!
//! Encodes two distinct synthetic SDR high-motion video fixtures to IVF AV1 via FFmpeg
//! (either offline pre-encoded or live streamed), routes complete encoded frames over two
//! authenticated video publishers through the QUIC relay to one `WatchFrames`
//! viewer with sequence/reorder/keyframe-recovery semantics, and verifies that both
//! received bitstreams decode cleanly (preferring hardware decode) with distinct frames.
//!
//! Clocked inputs can also be checked against pixel IDs in the live decoded output.
//! Display scanout and capture-device timing require separate measurements.

use std::{
    env,
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use noise_relay::{identity, relay, transport};
use quinn::Endpoint;
use serde::Serialize;
use tempfile::TempDir;
use tokio::time::timeout;

#[cfg(all(windows, feature = "native-nvidia", feature = "opus-audio"))]
#[path = "codec/audio_start.rs"]
mod audio_start;
#[cfg(all(windows, feature = "windows-capture"))]
#[path = "codec/capture_windows.rs"]
mod capture_windows;
#[path = "codec/clocked.rs"]
mod clocked;
#[path = "codec/ffmpeg.rs"]
mod ffmpeg;
#[path = "codec/ivf.rs"]
mod ivf;
#[path = "codec/live_decode.rs"]
mod live_decode;
#[cfg(all(windows, feature = "native-nvidia"))]
#[path = "codec/local_clock.rs"]
mod local_clock;
#[cfg(feature = "opus-audio")]
#[path = "codec/opus_voice.rs"]
mod opus_voice;
#[path = "codec/pipeline.rs"]
mod pipeline;
#[cfg(all(windows, feature = "windows-capture", feature = "native-nvidia"))]
#[path = "codec/quality_samples.rs"]
mod quality_samples;
#[cfg(all(windows, feature = "native-nvidia"))]
#[path = "codec/route_timing.rs"]
mod route_timing;
#[cfg(all(windows, feature = "native-nvidia"))]
#[path = "codec/scene_math.rs"]
mod scene_math;
#[cfg(windows)]
#[path = "probe/timer.rs"]
mod timer;
#[path = "codec/share.rs"]
mod share;
#[cfg(all(windows, feature = "native-nvidia"))]
#[path = "codec/share_live.rs"]
mod share_live;
#[cfg(all(windows, feature = "native-nvidia"))]
#[path = "codec/watch_live.rs"]
mod watch_live;
#[cfg(all(windows, feature = "windows-capture"))]
#[path = "codec/windows_load.rs"]
mod windows_load;

#[cfg(all(windows, feature = "native-nvidia"))]
#[path = "codec/native_scene.rs"]
mod native_scene;

use ffmpeg::{
    DecodeReport, DecoderChoice, EncodeSummary, EncoderChoice, ToolVersions, VideoSpec,
    available_decoders, available_encoders, check_tools, preencode_fixture, spawn_streamed_encoder,
    verify_received_ivf,
};
use pipeline::{
    MAX_GAP_BUDGET_US, ON_TIME_BUDGET_MS, PipelineConfig, PublisherSource, PublisherTransportStats,
    SourceMode, TrackTransportReport, TransportRequest, ViewerTransportStats, VoiceTransportReport,
    run_transport,
};

const MAX_PREENCODE_TRACK_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone)]
enum RelayTarget {
    Local {
        budget_kbps: Option<u32>,
    },
    External {
        client_dir: PathBuf,
        server: SocketAddr,
    },
}

#[derive(Debug, Clone)]
struct CliOptions {
    target: RelayTarget,
    mode: SourceMode,
    live_decode: bool,
    native_detail: bool,
    native_decode: bool,
    native_encode: bool,
    opus_voice: bool,
    spec: VideoSpec,
    seconds: u32,
    warmup_seconds: u32,
    fixture_seconds: Option<u32>,
    reorder_window_ms: u64,
    encoder: EncoderChoice,
    decoder: DecoderChoice,
    inject_drop_seq: Option<u32>,
    share_voice_carrier: bool,
    separate_voice_receiver: bool,
    shared_viewer: bool,
    json: bool,
}

fn usage() -> &'static str {
    "\
Usage:
  noise-codec-probe share <member-file> <voice-channel> <track> <AV1-input.ivf>
  noise-codec-probe share-live <member-file> <voice-channel> <track> <width> <height> <fps> <kbps> <seconds> [--auto-uplink]
  noise-codec-probe capture-windows <width> <height> <fps> <seconds> [--single] [--assert-cadence] [--render-only] [--resources]
  noise-codec-probe share-window <member-file> <voice-channel> <track> <width> <height> <fps> <kbps> <seconds> [--auto-uplink] [--game-audio-track <6|7>]
  noise-codec-probe source-baseline <width> <height> <fps> <seconds>
  noise-codec-probe watch-live <member-file> <voice-channel> <track[,track]> <seconds> [--verify-offline] [--voice-peer <member-file> [--voice-tracks <forward,reverse>]] [--game-sources <member-A> <member-B> | --external-game-audio] [--present-tiles] [--observe-tiles] [--pair-ms <0..4> | --pace-ms <0..16>]
  noise-codec-probe share-live-hdr <member-file> <voice-channel> <track> <width> <height> <fps> <kbps> <seconds> [--auto-uplink]
  noise-codec-probe watch-mixed <hdr-viewer-file> <sdr-viewer-file> <voice-channel> <track-a> <track-b> <seconds> [--present-sdr|--present-both]
  noise-codec-probe --local-relay [options]
  noise-codec-probe --client-dir <dir> --server <ip:port> [options]

Options:
  --local-relay                        Start a private local QUIC relay in a fresh temp dir
  --client-dir <path>                  Client credential directory for an external relay
  --server <ip:port>                   External native relay address (NOISE_NATIVE_TRANSPORT selects udp or tcp)
  --mode <preencoded|streamed|clocked> Source mode (clocked produces numbered pixels on their deadlines)
  --live-decode                        Score checked pixel IDs at real-time decoder output (clocked mode)
  --native-detail                      Generate texture and movement at the encoded resolution (clocked mode)
  --native-decode                      Use in-process Windows NVDEC for pixel measurement
  --native-encode                      Generate native-resolution NV12 and encode with in-process Windows NVENC
  --width <u16>                        Frame width 320..=3840 even (default: 3840)
  --height <u16>                       Frame height 240..=2160 even (default: 2160)
  --fps <u32>                          Target framerate 15..=120 (default: 120)
  --mbps <u32>                         Target video bitrate Mbps/track 1..=150 (default: 50)
  --seconds <u32>                      Measured sample duration 1..=120 (default: 3)
  --warmup-seconds <u32>               Warmup duration 0..=30 (default: 1)
  --fixture-seconds <u32>              Optional pre-encoded fixture length 1..=30 (cycles cleanly at GOP)
  --gop <u32>                          Keyframe interval in frames 1..=600 (clocked default ≈125 ms; others 60 frames)
  --reorder-window-ms <u64>            Viewer reorder wait before loss/recovery 0..=200 (default: 25)
  --encoder <auto|nvenc|svtav1|aom>    AV1 encoder backend (default: auto)
  --decoder <auto|cuvid|d3d11va|dav1d|av1>  AV1 decoder backend (default: auto)
  --inject-drop-seq <u32>              Diagnostic: drop one frame on track 1 to test keyframe recovery
  --share-voice-carrier                Reuse video publisher A's endpoint for the voice connection
  --opus-voice                         Measure synthetic callouts through Opus and decoded PCM in both directions
  --shared-viewer                      Receive both videos on one endpoint (default for UDP)
  --separate-voice-receiver            Receive voice on its own endpoint, outside the video socket
  --video-budget-kbps <u32>            Optional relay egress budget (only with --local-relay)
  --json                               Emit machine-readable JSON report to stdout
  -h, --help                           Show this help message"
}

fn parse_args() -> Result<Option<CliOptions>> {
    let mut args = env::args().skip(1);
    let mut local_relay = false;
    let mut client_dir: Option<PathBuf> = None;
    let mut server: Option<SocketAddr> = None;
    let mut mode = SourceMode::PreEncoded;
    let mut live_decode = false;
    let mut native_detail = false;
    let mut native_decode = false;
    let mut native_encode = false;
    let mut opus_voice = false;
    let mut width: u16 = 3840;
    let mut height: u16 = 2160;
    let mut fps: u32 = 120;
    let mut mbps: u32 = 50;
    let mut seconds: u32 = 3;
    let mut warmup_seconds: u32 = 1;
    let mut fixture_seconds: Option<u32> = None;
    let mut gop: Option<u32> = None;
    let mut reorder_window_ms: u64 = 25;
    let mut encoder = EncoderChoice::Auto;
    let mut decoder = DecoderChoice::Auto;
    let mut inject_drop_seq: Option<u32> = None;
    let mut share_voice_carrier = false;
    let mut separate_voice_receiver = false;
    let mut shared_viewer = false;
    let mut budget_kbps: Option<u32> = None;
    let mut json = false;

    while let Some(arg) = args.next() {
        let mut next_val = |flag: &str| -> Result<String> {
            args.next()
                .ok_or_else(|| anyhow!("missing value for {flag}"))
        };
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{}", usage());
                return Ok(None);
            }
            "--local-relay" => local_relay = true,
            "--live-decode" => live_decode = true,
            "--native-detail" => native_detail = true,
            "--opus-voice" => opus_voice = true,
            "--native-encode" => {
                native_encode = true;
                native_detail = true;
            }
            "--native-decode" => {
                native_decode = true;
                live_decode = true;
            }
            "--share-voice-carrier" => share_voice_carrier = true,
            "--separate-voice-receiver" => separate_voice_receiver = true,
            "--shared-viewer" => shared_viewer = true,
            "--client-dir" => client_dir = Some(PathBuf::from(next_val("--client-dir")?)),
            "--server" => {
                server = Some(
                    next_val("--server")?
                        .parse()
                        .context("invalid --server address")?,
                )
            }
            "--mode" => {
                mode = match next_val("--mode")?.as_str() {
                    "preencoded" => SourceMode::PreEncoded,
                    "streamed" => SourceMode::Streamed,
                    "clocked" => SourceMode::Clocked,
                    other => {
                        bail!("invalid --mode '{other}', expected preencoded, streamed or clocked")
                    }
                };
            }
            "--width" => width = next_val("--width")?.parse().context("invalid --width")?,
            "--height" => height = next_val("--height")?.parse().context("invalid --height")?,
            "--fps" => fps = next_val("--fps")?.parse().context("invalid --fps")?,
            "--mbps" => mbps = next_val("--mbps")?.parse().context("invalid --mbps")?,
            "--seconds" => {
                seconds = next_val("--seconds")?
                    .parse()
                    .context("invalid --seconds")?
            }
            "--warmup-seconds" => {
                warmup_seconds = next_val("--warmup-seconds")?
                    .parse()
                    .context("invalid --warmup-seconds")?;
            }
            "--fixture-seconds" => {
                fixture_seconds = Some(
                    next_val("--fixture-seconds")?
                        .parse()
                        .context("invalid --fixture-seconds")?,
                );
            }
            "--gop" => gop = Some(next_val("--gop")?.parse().context("invalid --gop")?),
            "--reorder-window-ms" => {
                reorder_window_ms = next_val("--reorder-window-ms")?
                    .parse()
                    .context("invalid --reorder-window-ms")?;
            }
            "--encoder" => {
                encoder = match next_val("--encoder")?.as_str() {
                    "auto" => EncoderChoice::Auto,
                    "nvenc" => EncoderChoice::Nvenc,
                    "svtav1" => EncoderChoice::SvtAv1,
                    "aom" => EncoderChoice::Aom,
                    other => bail!("invalid --encoder '{other}'"),
                };
            }
            "--decoder" => {
                decoder = match next_val("--decoder")?.as_str() {
                    "auto" => DecoderChoice::Auto,
                    "cuvid" => DecoderChoice::Cuvid,
                    "d3d11va" => DecoderChoice::D3d11va,
                    "dav1d" => DecoderChoice::Dav1d,
                    "av1" => DecoderChoice::Av1,
                    other => bail!("invalid --decoder '{other}'"),
                };
            }
            "--inject-drop-seq" => {
                inject_drop_seq = Some(
                    next_val("--inject-drop-seq")?
                        .parse()
                        .context("invalid --inject-drop-seq")?,
                );
            }
            "--video-budget-kbps" => {
                budget_kbps = Some(
                    next_val("--video-budget-kbps")?
                        .parse()
                        .context("invalid --video-budget-kbps")?,
                );
            }
            "--json" => json = true,
            other => bail!("unknown argument '{other}'\n\n{}", usage()),
        }
    }

    let target = if local_relay {
        ensure!(
            client_dir.is_none() && server.is_none(),
            "--local-relay cannot be combined with --client-dir or --server"
        );
        RelayTarget::Local { budget_kbps }
    } else {
        ensure!(
            budget_kbps.is_none(),
            "--video-budget-kbps is only valid with --local-relay"
        );
        let dir = client_dir.ok_or_else(|| {
            anyhow!(
                "specify either --local-relay or both --client-dir and --server\n\n{}",
                usage()
            )
        })?;
        let srv = server.ok_or_else(|| {
            anyhow!(
                "specify both --client-dir and --server (or use --local-relay)\n\n{}",
                usage()
            )
        })?;
        RelayTarget::External {
            client_dir: dir,
            server: srv,
        }
    };

    ensure!(
        (320..=3840).contains(&width) && width.is_multiple_of(2),
        "--width must be an even integer in 320..=3840"
    );
    ensure!(
        (240..=2160).contains(&height) && height.is_multiple_of(2),
        "--height must be an even integer in 240..=2160"
    );
    ensure!((15..=120).contains(&fps), "--fps must be in 15..=120");
    ensure!((1..=150).contains(&mbps), "--mbps must be in 1..=150");
    ensure!((1..=120).contains(&seconds), "--seconds must be in 1..=120");
    ensure!(
        (0..=30).contains(&warmup_seconds),
        "--warmup-seconds must be in 0..=30"
    );
    let gop = gop.unwrap_or(if mode == SourceMode::Clocked {
        fps.div_ceil(8)
    } else {
        60
    });
    ensure!((1..=600).contains(&gop), "--gop must be in 1..=600");
    ensure!(
        reorder_window_ms <= 200,
        "--reorder-window-ms must be in 0..=200"
    );
    if let Some(fs) = fixture_seconds {
        ensure!(
            (1..=30).contains(&fs),
            "--fixture-seconds must be in 1..=30"
        );
        ensure!(
            mode == SourceMode::PreEncoded,
            "--fixture-seconds is only valid in --mode preencoded"
        );
    }
    let total_frames = (warmup_seconds + seconds) * fps;
    if let Some(drop_seq) = inject_drop_seq {
        ensure!(
            drop_seq > 0 && drop_seq < total_frames,
            "--inject-drop-seq must be in 1..{total_frames}"
        );
    }

    ensure!(
        !live_decode || mode == SourceMode::Clocked,
        "--live-decode requires --mode clocked"
    );
    ensure!(
        !native_detail || mode == SourceMode::Clocked,
        "--native-detail requires --mode clocked"
    );
    Ok(Some(CliOptions {
        target,
        mode,
        live_decode,
        native_detail,
        native_decode,
        native_encode,
        opus_voice,
        spec: VideoSpec {
            width,
            height,
            fps,
            mbps,
            gop,
        },
        seconds,
        warmup_seconds,
        fixture_seconds,
        reorder_window_ms,
        encoder,
        decoder,
        inject_drop_seq,
        share_voice_carrier,
        separate_voice_receiver,
        shared_viewer,
        json,
    }))
}

struct LocalRelay {
    server_endpoint: Endpoint,
    server_addr: SocketAddr,
    client_dir: PathBuf,
    task: tokio::task::JoinHandle<()>,
}

impl LocalRelay {
    fn start(temp_root: &Path, budget_kbps: Option<u32>) -> Result<Self> {
        let state = temp_root.join("relay-identity");
        identity::initialize(&state)?;
        let client_dir = state.join("client");
        let key = identity::room_key(&client_dir)?;
        let bind: SocketAddr = "127.0.0.1:0".parse()?;
        let server_endpoint = transport::server(bind, identity::server_config(&state)?)?;
        let server_addr = server_endpoint.local_addr()?;
        let task = tokio::spawn(relay::serve_with_budget(
            server_endpoint.clone(),
            key,
            budget_kbps,
        ));
        Ok(Self {
            server_endpoint,
            server_addr,
            client_dir,
            task,
        })
    }

    async fn shutdown(self) -> Result<()> {
        self.server_endpoint.close(0u8.into(), b"probe complete");
        self.server_endpoint.wait_idle().await;
        self.task.await?;
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize)]
struct DeadlineThresholds {
    on_time_budget_ms: u64,
    max_gap_us: u64,
    min_on_time_percent: u32,
    min_video_on_time_frames: u32,
    video_scheduled_frames_per_track: u32,
    min_voice_on_time_markers: u32,
    voice_expected_markers: u32,
}

#[derive(Debug, Serialize)]
struct ProbeReport {
    scope: &'static str,
    relay_mode: String,
    relay_address: String,
    native_transport: transport::NativeTransport,
    source_mode: SourceMode,
    tools: ToolVersions,
    video_spec: VideoSpec,
    warmup_seconds: u32,
    sample_seconds: u32,
    reorder_window_ms: u64,
    preencoded_fixture_frames: Option<u32>,
    inject_drop_seq: Option<u32>,
    phase_1_encode: [EncodeSummary; 2],
    phase_2_transport_wall_ms: f64,
    phase_2_publishers: [PublisherTransportStats; 2],
    phase_2_tracks: [TrackTransportReport; 2],
    phase_2_voice: VoiceTransportReport,
    #[cfg(feature = "opus-audio")]
    #[serde(skip_serializing_if = "Option::is_none")]
    opus_voice: Option<[opus_voice::Report; 2]>,
    phase_2_viewer: ViewerTransportStats,
    live_decode: Option<[live_decode::Report; 2]>,
    live_pixel_deadline_met: Option<bool>,
    phase_3_decode: [DecodeReport; 2],
    cross_track_shared_hashes: usize,
    decoded_frame_hash_algorithm: &'static str,
    cross_track_distinct: bool,
    decode_integrity_ok: bool,
    relay_deadline_met: bool,
    video_transport_deadline_met: bool,
    video_decoder_input_deadline_met: bool,
    voice_deadline_met: bool,
    thresholds: DeadlineThresholds,
    failure_reasons: Vec<String>,
    notes: Vec<String>,
}

fn compute_preencode_frames(opts: &CliOptions) -> u32 {
    let total_frames = (opts.warmup_seconds + opts.seconds) * opts.spec.fps;
    if let Some(fs) = opts.fixture_seconds {
        return (fs * opts.spec.fps).min(total_frames).max(opts.spec.gop);
    }
    let bytes_per_sec = u64::from(opts.spec.mbps) * 1_000_000 / 8;
    let total_secs = u64::from(opts.warmup_seconds + opts.seconds);
    if bytes_per_sec.saturating_mul(total_secs) <= MAX_PREENCODE_TRACK_BYTES {
        return total_frames;
    }
    // Cap fixture at a clean GOP multiple under MAX_PREENCODE_TRACK_BYTES.
    let max_secs = (MAX_PREENCODE_TRACK_BYTES / bytes_per_sec.max(1)).max(1) as u32;
    let max_frames = max_secs * opts.spec.fps;
    let gop = opts.spec.gop;
    (max_frames / gop).max(1) * gop
}

fn fmt_opt_us(v: Option<u64>) -> String {
    v.map_or_else(|| "n/a".into(), |n| n.to_string())
}

fn print_human_report(report: &ProbeReport) {
    println!("=== Noise Codec Payload Probe ===");
    println!("scope={}", report.scope);
    println!(
        "relay_mode={} relay_addr={} source_mode={:?} resolution={}x{} fps={} target_mbps={} gop={} warmup_s={} sample_s={} reorder_window_ms={}",
        report.relay_mode,
        report.relay_address,
        report.source_mode,
        report.video_spec.width,
        report.video_spec.height,
        report.video_spec.fps,
        report.video_spec.mbps,
        report.video_spec.gop,
        report.warmup_seconds,
        report.sample_seconds,
        report.reorder_window_ms
    );

    println!(
        "\n--- Phase 1: Encode ({}) ---",
        match report.source_mode {
            SourceMode::PreEncoded => "offline pre-encode, excluded from transport latency",
            SourceMode::Streamed => "live streamed encode, separated from wire transit latency",
            SourceMode::Clocked => "timestamped raw synthetic input through a live encoder",
        }
    );
    for enc in &report.phase_1_encode {
        let s = &enc.size_stats;
        println!(
            "track={} fixture={} encoder={} hw={} frames={} encode_ms={:.1} encode_fps={:.1} achieved_mbps={:.2}",
            enc.track,
            enc.fixture,
            enc.encoder,
            enc.hardware_encoded,
            enc.encoded_frames,
            enc.encode_duration_ms,
            enc.encode_fps,
            enc.achieved_mbps
        );
        println!(
            "  frame_sizes_bytes: min={} mean={:.0} p50={} p95={} max={} spike_max_to_mean={:.2}x | keyframes={} (mean={:.0} max={}) inter={} (mean={:.0} max={})",
            s.min_bytes,
            s.mean_bytes,
            s.p50_bytes,
            s.p95_bytes,
            s.max_bytes,
            s.spike_ratio_max_to_mean,
            s.keyframe_count,
            s.keyframe_mean_bytes,
            s.keyframe_max_bytes,
            s.inter_count,
            s.inter_mean_bytes,
            s.inter_max_bytes
        );
    }

    println!(
        "\n--- Phase 2: QUIC Relay Transport (wall={:.1}ms, 2 video + 1 voice publishers -> relay -> 1 viewer) ---",
        report.phase_2_transport_wall_ms
    );
    for (p, t) in report.phase_2_publishers.iter().zip(&report.phase_2_tracks) {
        println!(
            "track={} scheduled={} sent={} received={} lost={} on_time_sched_75ms={}/{} on_time_wire_75ms={}/{} out_of_order={} received_mbps={:.2}",
            t.track,
            t.scheduled_frames,
            p.sent_frames_measured,
            t.received_frames,
            t.lost_frames,
            t.on_time_scheduled_75ms,
            t.scheduled_frames,
            t.on_time_wire_75ms,
            t.scheduled_frames,
            t.out_of_order_frames,
            t.received_mbps
        );
        println!(
            "  latency_us: sched_p50={} sched_p95={} sched_max={} | wire_p50={} wire_p95={} wire_max={} | max_progress_gap_us={}",
            fmt_opt_us(t.scheduled_latency_p50_us),
            fmt_opt_us(t.scheduled_latency_p95_us),
            fmt_opt_us(t.scheduled_latency_max_us),
            fmt_opt_us(t.wire_transit_p50_us),
            fmt_opt_us(t.wire_transit_p95_us),
            fmt_opt_us(t.wire_transit_max_us),
            t.max_progress_gap_us
        );
        println!(
            "  decoder_input (pre-decode, post-reorder): emitted_measured={}/{} on_time_75ms={}/{} wire_on_time_75ms={}/{} lat_p50_us={} lat_p95_us={} lat_max_us={} max_gap_us={}",
            t.emitted_to_decoder_measured,
            t.scheduled_frames,
            t.decoder_input_on_time_75ms,
            t.scheduled_frames,
            t.decoder_input_wire_on_time_75ms,
            t.scheduled_frames,
            fmt_opt_us(t.decoder_input_latency_p50_us),
            fmt_opt_us(t.decoder_input_latency_p95_us),
            fmt_opt_us(t.decoder_input_latency_max_us),
            t.decoder_input_max_gap_us
        );
        println!(
            "  first_decoder_input: sequence={} after_source_start_us={}",
            t.first_decoder_input_sequence
                .map_or_else(|| "none".into(), |seq| seq.to_string()),
            fmt_opt_us(t.first_decoder_input_after_start_us)
        );
        println!(
            "  recovery: emitted_total={} emitted_measured={} kf_rx={} kf_recovery_rx={} gaps={} kf_req_sent={} kf_req_rx_midstream={} kf_recovery_emitted={} recoveries={} recovery_max_us={} discarded_await_kf={} discarded_late={}",
            t.emitted_to_decoder_total,
            t.emitted_to_decoder_measured,
            t.keyframes_received_total,
            t.recovery_keyframes_received,
            t.gaps_detected,
            t.keyframe_requests_sent,
            p.midstream_keyframe_requests_received,
            p.recovery_keyframes_emitted,
            t.recovery_events,
            fmt_opt_us(t.recovery_latency_max_us),
            t.discarded_awaiting_keyframe,
            t.discarded_late_after_skip
        );
        println!(
            "  publisher_quic: init_kf_signal={} gen_lag_p95_us={} send_failures={} backpressure_drops={} injected_drops={} rtt_us={} cwnd_bytes={} lost_packets={} congestion_events={}",
            p.initial_keyframe_signal_received,
            fmt_opt_us(p.generation_lag_p95_us),
            p.send_failures,
            p.backpressure_drops,
            p.injected_drops,
            p.rtt_us,
            p.cwnd_bytes,
            p.lost_packets,
            p.congestion_events
        );
        if let Some(us) = p.encoder_output_to_submission_p95_us {
            println!("  encoder_output_to_submission_p95_us={us}");
        }
    }
    let v = &report.phase_2_voice;
    println!(
        "voice_track={} timing_scope=\"{}\"",
        v.track, v.timing_scope
    );
    println!(
        "  voice_received={}/{} voice_lost={} voice_within_75ms={}/{} voice_wire_within_75ms={}/{} packet_bytes={} rate_hz={} send_errors={}",
        v.received_markers,
        v.expected_markers,
        v.lost_markers,
        v.on_time_scheduled_75ms,
        v.expected_markers,
        v.on_time_wire_75ms,
        v.expected_markers,
        v.packet_bytes,
        v.rate_hz,
        v.send_errors
    );
    println!(
        "  voice_latency_us: sched_p50={} sched_p95={} sched_max={} | wire_p50={} wire_p95={} wire_max={}",
        fmt_opt_us(v.scheduled_latency_p50_us),
        fmt_opt_us(v.scheduled_latency_p95_us),
        fmt_opt_us(v.scheduled_latency_max_us),
        fmt_opt_us(v.wire_transit_p50_us),
        fmt_opt_us(v.wire_transit_p95_us),
        fmt_opt_us(v.wire_transit_max_us)
    );
    println!(
        "viewer_quic: rtt_us={} path_lost_packets={} path_congestion_events={}",
        report.phase_2_viewer.rtt_us,
        report.phase_2_viewer.path_lost_packets,
        report.phase_2_viewer.path_congestion_events
    );

    println!("\n--- Phase 3: Offline Bitstream Decode & Verification ---");
    for d in &report.phase_3_decode {
        println!(
            "track={} decode_ok={} decoder={} hw={} probed={} {}x{} ({}) decoded_frames={} distinct_frames={} decoded_size={}x{} raw_frame_bytes={} decode_ms={:.1} decode_fps={:.1}",
            d.track,
            d.decode_ok,
            d.decoder,
            d.hardware_decoded,
            d.probed_codec,
            d.probed_width,
            d.probed_height,
            d.probed_pix_fmt,
            d.decoded_frames,
            d.distinct_decoded_frames,
            d.decoded_width,
            d.decoded_height,
            d.decoded_frame_size_bytes,
            d.decode_duration_ms,
            d.decode_fps
        );
        if let Some(err) = &d.error {
            println!("  decode_error: {err}");
        }
    }
    println!(
        "cross_track_distinct={} shared_decoded_frame_hashes={}",
        report.cross_track_distinct, report.cross_track_shared_hashes
    );
    for note in &report.notes {
        println!("note: {note}");
    }

    println!("\nBenchmark verdict ({})", report.scope);
    println!("decode_integrity_ok={}", report.decode_integrity_ok);
    println!(
        "relay_deadline_met={} (video_transport={} video_decoder_input={} voice_synthetic={})",
        report.relay_deadline_met,
        report.video_transport_deadline_met,
        report.video_decoder_input_deadline_met,
        report.voice_deadline_met
    );
    println!(
        "thresholds: on_time_budget_ms={} max_gap_us={} min_video_on_time={}/{} min_voice_on_time={}/{}",
        report.thresholds.on_time_budget_ms,
        report.thresholds.max_gap_us,
        report.thresholds.min_video_on_time_frames,
        report.thresholds.video_scheduled_frames_per_track,
        report.thresholds.min_voice_on_time_markers,
        report.thresholds.voice_expected_markers
    );
    for reason in &report.failure_reasons {
        println!("failure_reason: {reason}");
    }
}

fn main() -> Result<()> {
    // Free-threaded capture has Windows callbacks as well as Rust workers.
    // Keep the process MTA alive through teardown of both the pool and runtime.
    #[cfg(all(windows, feature = "windows-capture"))]
    let capture_mta = {
        let command = env::args_os().nth(1);
        let captures = matches!(
            command.as_ref().and_then(|s| s.to_str()),
            Some("capture-windows" | "share-window")
        ) || (command.as_deref() == Some(std::ffi::OsStr::new("watch-live"))
            && env::args_os().any(|s| s == "--observe-tiles"));
        // SAFETY: called during application startup, before capture workers exist.
        captures
            .then(|| unsafe { windows::Win32::System::Com::CoIncrementMTAUsage() })
            .transpose()?
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(run());
    // A blocked vendor driver call cannot be cancelled from another thread.
    // A failed probe must still return its diagnostic and release the process.
    runtime.shutdown_timeout(Duration::from_secs(2));
    #[cfg(all(windows, feature = "windows-capture"))]
    if let Some(cookie) = capture_mta {
        // SAFETY: balances the successful process-level increment.
        unsafe { windows::Win32::System::Com::CoDecrementMTAUsage(cookie) }?;
    }
    result
}

async fn run() -> Result<()> {
    #[cfg(all(windows, feature = "native-nvidia", feature = "opus-audio"))]
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("score-game-audio")) {
        let stages = audio_start::TRACKS
            .map(audio_start::score)
            .into_iter()
            .collect::<Result<Vec<_>>>()?;
        println!("{}", serde_json::to_string(&stages)?);
        return Ok(());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("score-capture")) {
        #[cfg(all(windows, feature = "windows-capture", feature = "native-nvidia"))]
        {
            let scores = env::args()
                .skip(2)
                .map(|track| local_clock::capture_scores(track.parse()?))
                .collect::<Result<Vec<_>>>()?;
            ensure!(
                !scores.is_empty(),
                "score-capture requires at least one track"
            );
            println!("{}", serde_json::to_string(&scores)?);
            return Ok(());
        }
        #[cfg(not(all(windows, feature = "windows-capture", feature = "native-nvidia")))]
        bail!("score-capture requires windows-capture and native-nvidia on Windows");
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("capture-windows")) {
        #[cfg(all(windows, feature = "windows-capture"))]
        return capture_windows::run(&env::args().skip(2).collect::<Vec<_>>());
        #[cfg(not(all(windows, feature = "windows-capture")))]
        bail!("capture-windows requires the windows-capture feature on Windows");
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("watch-mixed")) {
        #[cfg(all(windows, feature = "native-nvidia", feature = "opus-audio"))]
        {
            let mut args = env::args_os().skip(2).collect::<Vec<_>>();
            use watch_live::mixed::Present;
            let present = match args.last().and_then(|s| s.to_str()) {
                Some("--present-sdr") => {
                    args.pop();
                    Present::Sdr
                }
                Some("--present-both") => {
                    args.pop();
                    Present::Both
                }
                _ => Present::None,
            };
            let [hdr, sdr, channel, a, b, seconds] = args.as_slice() else {
                bail!("{}", usage());
            };
            return watch_live::mixed::run(
                [Path::new(hdr), Path::new(sdr)],
                channel.to_str().context("invalid channel")?.parse()?,
                [
                    a.to_str().context("invalid first track")?.parse()?,
                    b.to_str().context("invalid second track")?.parse()?,
                ],
                seconds.to_str().context("invalid duration")?.parse()?,
                present,
            )
            .await;
        }
        #[cfg(not(all(windows, feature = "native-nvidia", feature = "opus-audio")))]
        bail!("watch-mixed requires the Windows native-nvidia and opus-audio probe features");
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("watch-live")) {
        #[cfg(all(windows, feature = "native-nvidia"))]
        {
            let mut args = env::args_os().skip(2).collect::<Vec<_>>();
            let verify_offline = args.iter().any(|arg| arg == "--verify-offline");
            let present_tiles = args.iter().any(|arg| arg == "--present-tiles");
            let observe_tiles = args.iter().any(|arg| arg == "--observe-tiles");
            let mut duration_arg = |flag: &str| -> Result<u32> {
                let Some(i) = args.iter().position(|a| a == flag) else {
                    return Ok(0);
                };
                ensure!(i + 1 < args.len(), "{flag} requires milliseconds");
                args.remove(i);
                Ok(args
                    .remove(i)
                    .to_str()
                    .context("invalid tile timing")?
                    .parse()?)
            };
            let pair_window_ms = duration_arg("--pair-ms")?;
            let pace_buffer_ms = duration_arg("--pace-ms")?;
            let external_game_audio = args.iter().any(|arg| arg == "--external-game-audio");
            args.retain(|arg| arg != "--external-game-audio");
            args.retain(|arg| {
                arg != "--verify-offline" && arg != "--present-tiles" && arg != "--observe-tiles"
            });
            let game_sources = if let Some(i) = args.iter().position(|arg| arg == "--game-sources")
            {
                ensure!(i + 2 < args.len(), "--game-sources needs two member files");
                let sources = [
                    PathBuf::from(args.remove(i + 1)),
                    PathBuf::from(args.remove(i + 1)),
                ];
                args.remove(i);
                Some(sources)
            } else {
                None
            };
            let mut voice_peer = None;
            if let Some(i) = args.iter().position(|arg| arg == "--voice-peer") {
                ensure!(i + 1 < args.len(), "--voice-peer needs a member file");
                voice_peer = Some(PathBuf::from(args.remove(i + 1)));
                args.remove(i);
            }
            let voice_tracks = if let Some(i) = args.iter().position(|arg| arg == "--voice-tracks")
            {
                ensure!(
                    voice_peer.is_some() && i + 1 < args.len(),
                    "--voice-tracks requires --voice-peer and two track IDs"
                );
                args.remove(i);
                let value = args.remove(i);
                let (a, b) = value
                    .to_str()
                    .and_then(|s| s.split_once(','))
                    .context("expected two comma-separated voice track IDs")?;
                Some([a.parse()?, b.parse()?])
            } else {
                None
            };
            let [login, channel, tracks, seconds] = args.as_slice() else {
                bail!("{}", usage());
            };
            let tracks = tracks
                .to_str()
                .context("invalid tracks")?
                .split(',')
                .map(str::parse::<u8>)
                .collect::<std::result::Result<Vec<_>, _>>()?;
            return watch_live::run(
                Path::new(login),
                channel.to_str().context("invalid channel")?.parse()?,
                &tracks,
                seconds.to_str().context("invalid duration")?.parse()?,
                watch_live::Options {
                    verify_offline,
                    voice_peer: voice_peer.as_deref(),
                    voice_tracks,
                    present_tiles,
                    observe_tiles,
                    pair_window_ms,
                    pace_buffer_ms,
                    external_game_audio,
                    game_sources: game_sources
                        .as_ref()
                        .map(|[a, b]| [a.as_path(), b.as_path()]),
                },
            )
            .await;
        }
        #[cfg(not(all(windows, feature = "native-nvidia")))]
        bail!("watch-live requires the native-nvidia feature on Windows");
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("source-baseline")) {
        #[cfg(all(windows, feature = "native-nvidia"))]
        {
            let args = env::args().skip(2).collect::<Vec<_>>();
            let [width, height, fps, seconds] = args.as_slice() else {
                bail!("{}", usage());
            };
            return native_scene::baseline(
                width.parse()?,
                height.parse()?,
                fps.parse()?,
                seconds.parse()?,
            );
        }
        #[cfg(not(all(windows, feature = "native-nvidia")))]
        bail!("source-baseline requires the Windows native-nvidia probe build");
    }
    if matches!(
        env::args_os().nth(1).as_deref().and_then(|s| s.to_str()),
        Some("share-live" | "share-live-hdr" | "share-window")
    ) {
        #[cfg(all(windows, feature = "native-nvidia"))]
        {
            let mut args = env::args_os().skip(2).collect::<Vec<_>>();
            let auto_upload = args.iter().skip(8).position(|s| s == "--auto-uplink");
            if let Some(i) = auto_upload {
                args.remove(i + 8);
            }
            let auto_upload = auto_upload.is_some();
            let [
                login,
                channel,
                track,
                width,
                height,
                fps,
                kbps,
                seconds,
                extra @ ..,
            ] = args.as_slice()
            else {
                bail!("{}", usage())
            };
            let fps: u32 = fps.to_str().context("invalid fps")?.parse()?;
            let config = noise_relay::native_video::encoder::EncoderConfig {
                width: width.to_str().context("invalid width")?.parse()?,
                height: height.to_str().context("invalid height")?.parse()?,
                fps,
                kbps: kbps.to_str().context("invalid bitrate")?.parse()?,
                // Bound the time to an independent reference even if a repair
                // request and its response are themselves delayed.
                gop: fps.div_ceil(8),
            };
            let channel = channel.to_str().context("invalid channel")?.parse()?;
            let track = track.to_str().context("invalid track")?.parse()?;
            let seconds = seconds.to_str().context("invalid duration")?.parse()?;
            if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("share-window")) {
                #[cfg(all(feature = "windows-capture", feature = "opus-audio"))]
                if let [flag, game_track] = extra {
                    ensure!(flag == "--game-audio-track", "{}", usage());
                    let audio = audio_start::GameAudioSource::start(
                        Path::new(login),
                        channel,
                        game_track
                            .to_str()
                            .context("invalid game-audio track")?
                            .parse()?,
                        track,
                        seconds,
                    )
                    .await?;
                    let video = share_live::run_window(
                        Path::new(login),
                        channel,
                        track,
                        config,
                        seconds,
                        auto_upload,
                    )
                    .await;
                    match (video, audio.finish().await) {
                        (video, Ok(stats)) => {
                            println!("game_audio_source={stats}");
                            return video;
                        }
                        (Ok(()), Err(err)) => return Err(err.context("finishing game audio")),
                        (Err(video), Err(audio)) => {
                            return Err(video
                                .context(format!("game audio teardown also failed: {audio:#}")));
                        }
                    }
                }
                ensure!(
                    extra.is_empty(),
                    "unsupported share-window options: {}",
                    usage()
                );
                #[cfg(feature = "windows-capture")]
                return share_live::run_window(
                    Path::new(login),
                    channel,
                    track,
                    config,
                    seconds,
                    auto_upload,
                )
                .await;
                #[cfg(not(feature = "windows-capture"))]
                bail!("share-window requires the windows-capture feature");
            }
            ensure!(extra.is_empty(), "{}", usage());
            return if env::args_os().nth(1).as_deref()
                == Some(std::ffi::OsStr::new("share-live-hdr"))
            {
                share_live::run_hdr(
                    Path::new(login),
                    channel,
                    track,
                    config,
                    seconds,
                    auto_upload,
                )
                .await
            } else {
                share_live::run(
                    Path::new(login),
                    channel,
                    track,
                    config,
                    seconds,
                    auto_upload,
                )
                .await
            };
        }
        #[cfg(not(all(windows, feature = "native-nvidia")))]
        bail!("share-live requires the native-nvidia feature on Windows");
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("share")) {
        let args = env::args_os().skip(2).collect::<Vec<_>>();
        let [login, channel, track, input] = args.as_slice() else {
            bail!("{}", usage())
        };
        return share::run(
            Path::new(login),
            channel.to_str().context("invalid channel")?.parse()?,
            track.to_str().context("invalid track")?.parse()?,
            Path::new(input),
        )
        .await;
    }
    let Some(opts) = parse_args()? else {
        return Ok(());
    };
    ensure!(
        !opts.opus_voice || cfg!(feature = "opus-audio"),
        "rebuild with --features opus-audio for --opus-voice"
    );

    let tools = check_tools()?;
    let mut encoder_backends = if opts.native_encode {
        vec![ffmpeg::EncoderBackend::Av1Nvenc]
    } else {
        available_encoders(opts.encoder)?
    };
    let mut decoder_backends = available_decoders(opts.decoder)?;

    let temp_dir: TempDir = tempfile::Builder::new()
        .prefix("noise-codec-probe-")
        .tempdir()
        .context("creating temporary working directory")?;

    let (local_relay, client_dir, server_addr, relay_mode) = match &opts.target {
        RelayTarget::Local { budget_kbps } => {
            let local = LocalRelay::start(temp_dir.path(), *budget_kbps)?;
            let dir = local.client_dir.clone();
            let addr = local.server_addr;
            (Some(local), dir, addr, "local-private-tempdir".to_string())
        }
        RelayTarget::External { client_dir, server } => (
            None,
            client_dir.clone(),
            *server,
            "external-relay".to_string(),
        ),
    };

    let client_cfg = identity::client_config(&client_dir)?;
    let room_key = identity::room_key(&client_dir)?;
    let viewer_endpoint = transport::client(server_addr, client_cfg.clone())?;

    let pipeline_cfg = PipelineConfig {
        mode: opts.mode,
        spec: opts.spec,
        seconds: opts.seconds,
        warmup_seconds: opts.warmup_seconds,
        reorder_window_ms: opts.reorder_window_ms,
        inject_drop_seq: opts.inject_drop_seq,
        share_voice_carrier: opts.share_voice_carrier,
        separate_voice_receiver: opts.separate_voice_receiver,
        shared_viewer: opts.shared_viewer,
    };

    let mut notes = Vec::new();
    if opts.native_decode {
        notes.push("Native NVDEC decodes each full-resolution frame, downscales to 640x360 and reads the 512x16 luma marker (including row padding during the device copy). The FFmpeg CUVID control downloads the full 640x360 surface before cropping. Both observations precede presentation.".into());
    }
    if opts.native_encode {
        notes.push("Two independent full-resolution NV12 sources use separately seeded moving textures and sprites. Each source and its NVENC session have two reusable input surfaces. All setup before scheduled frame zero is reported separately in setup_to_first_pixel_us.".into());
    }
    let setup_started = tokio::time::Instant::now();
    // Explicit hardware selections start cold. Auto checks the actual frame
    // path, including the device and filters, before starting the publishers.
    if !opts.native_encode
        && opts.mode == SourceMode::Clocked
        && (opts.encoder == EncoderChoice::Auto
            || (opts.live_decode && !opts.native_decode && opts.decoder == DecoderChoice::Auto))
    {
        let mut sample = None;
        for &backend in &encoder_backends {
            match timeout(
                Duration::from_secs(10),
                clocked::sample(opts.spec, backend, opts.native_detail),
            )
            .await
            {
                Ok(Ok(frame)) => {
                    sample = Some((backend, frame));
                    break;
                }
                Ok(Err(err)) => {
                    notes.push(format!("{} encoder preflight: {err:#}", backend.name()))
                }
                Err(_) => notes.push(format!("{} encoder preflight timed out", backend.name())),
            }
        }
        let (encoder, (header, frame)) = sample.with_context(|| notes.join("\n"))?;
        encoder_backends = vec![encoder];
        if opts.live_decode && !opts.native_decode && opts.decoder == DecoderChoice::Auto {
            let mut selected = None;
            for &backend in &decoder_backends {
                match timeout(
                    Duration::from_secs(10),
                    live_decode::Decoder::check_backend(backend, header, frame.payload.clone()),
                )
                .await
                {
                    Ok(Ok(())) => {
                        selected = Some(backend);
                        break;
                    }
                    Ok(Err(err)) => {
                        notes.push(format!("{} decoder preflight: {err:#}", backend.name()))
                    }
                    Err(_) => notes.push(format!("{} decoder preflight timed out", backend.name())),
                }
            }
            decoder_backends = vec![selected.with_context(|| notes.join("\n"))?];
        }
        notes.push(format!("Automatic codec selection used a synthetic frame. Setup time includes its {} ms preflight.", setup_started.elapsed().as_millis()));
    }
    let (preencoded_fixture_frames, headers, mut sources) = match opts.mode {
        SourceMode::PreEncoded => {
            let fixture_frames = compute_preencode_frames(&opts);
            let total_frames = pipeline_cfg.total_frames();
            if fixture_frames < total_frames {
                notes.push(format!(
                    "Pre-encoded fixture capped at {fixture_frames} frames ({:.2} cycles across {total_frames} scheduled frames) to stay within temp file bounds; distinct decoded frame count is bounded by fixture_frames.",
                    total_frames as f64 / fixture_frames as f64
                ));
            }
            let dir_a = temp_dir.path().to_path_buf();
            let enc_a = encoder_backends.clone();
            let spec = opts.spec;
            let fix_a = tokio::task::spawn_blocking(move || {
                preencode_fixture(1, spec, fixture_frames, &enc_a, &dir_a)
            })
            .await??;

            let dir_b = temp_dir.path().to_path_buf();
            let enc_b = encoder_backends.clone();
            let fix_b = tokio::task::spawn_blocking(move || {
                preencode_fixture(2, spec, fixture_frames, &enc_b, &dir_b)
            })
            .await??;

            (
                Some(fixture_frames),
                [fix_a.header, fix_b.header],
                [
                    PublisherSource::PreEncoded(Box::new(fix_a)),
                    PublisherSource::PreEncoded(Box::new(fix_b)),
                ],
            )
        }
        SourceMode::Streamed | SourceMode::Clocked => {
            let total_frames = pipeline_cfg.total_frames();
            let spec = opts.spec;
            let prepare = |track| {
                let encoders = encoder_backends.clone();
                let mode = opts.mode;
                async move {
                    if opts.native_encode {
                        #[cfg(all(windows, feature = "native-nvidia"))]
                        return clocked::prepare_native(track, spec, total_frames);
                        #[cfg(not(all(windows, feature = "native-nvidia")))]
                        bail!("build on Windows with --features native-nvidia");
                    }
                    if mode == SourceMode::Clocked {
                        return clocked::prepare(
                            track,
                            spec,
                            total_frames,
                            encoders[0],
                            opts.native_detail,
                        );
                    }
                    tokio::task::spawn_blocking(move || {
                        spawn_streamed_encoder(track, spec, total_frames, &encoders)
                    })
                    .await?
                }
            };
            let (h_a, h_b) = tokio::try_join!(prepare(1), prepare(2))?;
            if h_a.backend != h_b.backend {
                notes.push(format!(
                    "Track 1 used {} while Track 2 used {}.",
                    h_a.backend.name(),
                    h_b.backend.name()
                ));
            }
            (
                None,
                [h_a.header, h_b.header],
                [
                    PublisherSource::Streamed(h_a),
                    PublisherSource::Streamed(h_b),
                ],
            )
        }
    };

    let encoder_workers: Vec<_> = sources
        .iter_mut()
        .filter_map(|source| match source {
            PublisherSource::Streamed(handle) => handle.worker.take(),
            PublisherSource::PreEncoded(_) => None,
        })
        .collect();
    let run_timeout = Duration::from_secs(u64::from(opts.warmup_seconds + opts.seconds) + 35);
    let transport_res = timeout(
        run_timeout,
        run_transport(TransportRequest {
            #[cfg(feature = "opus-audio")]
            opus_voice: opts.opus_voice,
            setup_started,
            viewer_endpoint: &viewer_endpoint,
            config: client_cfg,
            server: server_addr,
            key: &room_key,
            cfg: pipeline_cfg,
            headers,
            live_decoder: opts.live_decode.then(|| decoder_backends[0]),
            native_decode: opts.native_decode,
            sources,
            temp_dir: temp_dir.path(),
        }),
    )
    .await
    .context("codec transport phase timed out");

    viewer_endpoint.close(0u8.into(), b"probe complete");
    viewer_endpoint.wait_idle().await;
    if let Some(local) = local_relay {
        local.shutdown().await?;
    }
    let cleanup_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    for mut worker in encoder_workers {
        if let Ok(joined) = tokio::time::timeout_at(cleanup_deadline, &mut worker).await {
            joined.context("clocked encoder cleanup")?;
        } else {
            worker.abort();
            bail!("clocked encoder did not shut down after the measurement");
        }
    }
    let transport_out = transport_res??;

    // Phase 3: Offline decode & verification (clearly separated from transport).
    // Never abort before printing the full CI-legible report even on empty/corrupt streams.
    let [path_a, path_b] = transport_out.received_ivf_paths;
    let dec_a_backends = decoder_backends.clone();
    let dec_b_backends = decoder_backends;
    let emitted_a = transport_out.tracks[0].emitted_to_decoder_total;
    let emitted_b = transport_out.tracks[1].emitted_to_decoder_total;

    let decode_track = |track: u8,
                        path: PathBuf,
                        emitted: u32,
                        backends: Vec<ffmpeg::DecoderBackend>| async move {
        if emitted == 0 {
            return DecodeReport {
                track,
                decode_ok: false,
                decoder: backends.first().map_or("none", |b| b.name()).into(),
                hardware_decoded: false,
                probed_codec: "none".into(),
                probed_width: 0,
                probed_height: 0,
                probed_pix_fmt: "none".into(),
                decoded_frames: 0,
                distinct_decoded_frames: 0,
                decoded_width: 0,
                decoded_height: 0,
                decoded_frame_size_bytes: 0,
                decode_duration_ms: 0.0,
                decode_fps: 0.0,
                error: Some(
                    "0 frames emitted to decoder (stream never achieved keyframe sync)".into(),
                ),
                frame_hashes: Default::default(),
            };
        }
        let fallback_name = backends.first().map_or("none", |b| b.name()).to_string();
        match verify_received_ivf(track, path, &backends).await {
            Ok(report) => report,
            Err(e) => DecodeReport {
                track,
                decode_ok: false,
                decoder: fallback_name,
                hardware_decoded: false,
                probed_codec: "unknown".into(),
                probed_width: 0,
                probed_height: 0,
                probed_pix_fmt: "unknown".into(),
                decoded_frames: 0,
                distinct_decoded_frames: 0,
                decoded_width: 0,
                decoded_height: 0,
                decoded_frame_size_bytes: 0,
                decode_duration_ms: 0.0,
                decode_fps: 0.0,
                error: Some(format!("{e:#}")),
                frame_hashes: Default::default(),
            },
        }
    };

    let decode_a = decode_track(1, path_a, emitted_a, dec_a_backends).await;
    let decode_b = decode_track(2, path_b, emitted_b, dec_b_backends).await;

    let shared_hashes = decode_a
        .frame_hashes
        .intersection(&decode_b.frame_hashes)
        .count();
    let cross_track_distinct = shared_hashes == 0
        && decode_a.distinct_decoded_frames > 0
        && decode_b.distinct_decoded_frames > 0;

    let mut failure_reasons = Vec::new();
    let mut decode_dimensions_ok = true;
    for (d, t) in [
        (&decode_a, &transport_out.tracks[0]),
        (&decode_b, &transport_out.tracks[1]),
    ] {
        if !d.decode_ok {
            decode_dimensions_ok = false;
            failure_reasons.push(format!(
                "track {} decode_ok=false ({})",
                d.track,
                d.error.as_deref().unwrap_or("unknown decode error")
            ));
        }
        if d.decoded_width != u32::from(opts.spec.width)
            || d.decoded_height != u32::from(opts.spec.height)
        {
            decode_dimensions_ok = false;
            failure_reasons.push(format!(
                "track {} decoded dimensions {}x{} != expected {}x{}",
                d.track, d.decoded_width, d.decoded_height, opts.spec.width, opts.spec.height
            ));
        }
        if d.decoded_frames == 0 || d.decoded_frames != t.emitted_to_decoder_total {
            decode_dimensions_ok = false;
            failure_reasons.push(format!(
                "track {} decoded_frames={} != emitted_to_decoder_total={}",
                d.track, d.decoded_frames, t.emitted_to_decoder_total
            ));
        }
    }
    if !cross_track_distinct {
        failure_reasons.push(format!(
            "cross_track_distinct=false (shared_decoded_frame_hashes={shared_hashes}, t1_distinct={}, t2_distinct={})",
            decode_a.distinct_decoded_frames, decode_b.distinct_decoded_frames
        ));
    }
    let decode_integrity_ok = decode_dimensions_ok && cross_track_distinct;

    // Deadline evaluation uses ALL scheduled frames / expected markers as the denominator.
    let scheduled_per_track = pipeline_cfg.measured_frames();
    let min_video_on_time = (u64::from(scheduled_per_track) * 95).div_ceil(100) as u32;
    let voice_expected = transport_out.voice.expected_markers;
    let min_voice_on_time = (u64::from(voice_expected) * 95).div_ceil(100) as u32;

    let mut video_transport_deadline_met = true;
    let mut video_decoder_input_deadline_met = true;
    for t in &transport_out.tracks {
        if t.on_time_scheduled_75ms < min_video_on_time {
            video_transport_deadline_met = false;
            failure_reasons.push(format!(
                "track {} transport on_time_scheduled_75ms={}/{} < required {} (received={}, lost={})",
                t.track,
                t.on_time_scheduled_75ms,
                t.scheduled_frames,
                min_video_on_time,
                t.received_frames,
                t.lost_frames
            ));
        }
        if t.max_progress_gap_us > MAX_GAP_BUDGET_US {
            video_transport_deadline_met = false;
            failure_reasons.push(format!(
                "track {} transport max_progress_gap_us={} > {} us limit",
                t.track, t.max_progress_gap_us, MAX_GAP_BUDGET_US
            ));
        }
        if t.decoder_input_on_time_75ms < min_video_on_time {
            video_decoder_input_deadline_met = false;
            failure_reasons.push(format!(
                "track {} decoder_input_on_time_75ms={}/{} < required {} (received={}, emitted_measured={}, discarded_await_kf={}, discarded_late={})",
                t.track,
                t.decoder_input_on_time_75ms,
                t.scheduled_frames,
                min_video_on_time,
                t.received_frames,
                t.emitted_to_decoder_measured,
                t.discarded_awaiting_keyframe,
                t.discarded_late_after_skip
            ));
        }
        if t.decoder_input_max_gap_us > MAX_GAP_BUDGET_US {
            video_decoder_input_deadline_met = false;
            failure_reasons.push(format!(
                "track {} decoder_input_max_gap_us={} > {} us limit",
                t.track, t.decoder_input_max_gap_us, MAX_GAP_BUDGET_US
            ));
        }
    }

    let voice_deadline_met = transport_out.voice.on_time_scheduled_75ms >= min_voice_on_time;
    #[cfg(feature = "opus-audio")]
    if let Some(directions) = &transport_out.opus_voice {
        for (index, direction) in directions.iter().enumerate() {
            if !opts.json {
                println!(
                    "Opus direction {}: matched {}/{}, within 75 ms {}, input to PCM p95 {:?} us",
                    index + 1,
                    direction.matched,
                    direction.scheduled,
                    direction.on_time_75ms,
                    direction.input_to_pcm_p95_us
                );
            }
            if !direction.deadline_met {
                failure_reasons.push(format!("Opus direction {}: only {}/{} scheduled callouts reached verified PCM within 75 ms",
                    index + 1, direction.on_time_75ms, direction.scheduled));
            }
        }
    }
    if !voice_deadline_met {
        failure_reasons.push(format!(
            "voice synthetic on_time_scheduled_75ms={}/{} < required {} (received={}, lost={})",
            transport_out.voice.on_time_scheduled_75ms,
            voice_expected,
            min_voice_on_time,
            transport_out.voice.received_markers,
            transport_out.voice.lost_markers
        ));
    }

    let relay_deadline_met =
        video_transport_deadline_met && video_decoder_input_deadline_met && voice_deadline_met;
    let live_pixel_deadline_met = transport_out.live_decode.as_ref().map(|tracks| {
        let mut passed = true;
        for t in tracks {
            if t.timestamp_mismatches.unwrap_or(0) > 0 {
                failure_reasons.push(format!("track {} NVDEC timestamp disagreed with the decoded pixel ID on {} pictures", t.track, t.timestamp_mismatches.unwrap_or(0)));
                passed = false;
            }
            if let Some(error) = &t.error {
                failure_reasons.push(format!("track {} live decoder: {error}", t.track));
                passed = false;
            }
            if !t.pixel_ids_match_input || t.scheduled_on_time_75ms < min_video_on_time || t.source_on_time_75ms < min_video_on_time || t.max_progress_gap_us > MAX_GAP_BUDGET_US {
                passed = false;
                failure_reasons.push(format!("track {} decoded pixels: matched IDs={}, scheduled on time={}/{}, source on time={}, gap={} us", t.track, t.pixel_ids_match_input, t.scheduled_on_time_75ms, t.scheduled, t.source_on_time_75ms, t.max_progress_gap_us));
            }
        }
        passed
    });

    if let Some(drop_seq) = opts.inject_drop_seq {
        let t1 = &transport_out.tracks[0];
        let p1 = &transport_out.publishers[0];
        notes.push(format!(
            "Diagnostic drop injected at track 1 seq {drop_seq}: gaps={} kf_req_sent={} kf_req_rx={} recoveries={} discarded_await_kf={}.",
            t1.gaps_detected,
            t1.keyframe_requests_sent,
            p1.midstream_keyframe_requests_received,
            t1.recovery_events,
            t1.discarded_awaiting_keyframe
        ));
    }

    let thresholds = DeadlineThresholds {
        on_time_budget_ms: ON_TIME_BUDGET_MS,
        max_gap_us: MAX_GAP_BUDGET_US,
        min_on_time_percent: 95,
        min_video_on_time_frames: min_video_on_time,
        video_scheduled_frames_per_track: scheduled_per_track,
        min_voice_on_time_markers: min_voice_on_time,
        voice_expected_markers: voice_expected,
    };

    let report = ProbeReport {
        scope: if opts.live_decode {
            "scheduled and actual synthetic source ID to live decoded pixel readback through the relay, excluding OS capture, physical display and acoustic voice"
        } else {
            "codec-transport-decoder-input-and-offline-decode-only (real-time decoder, capture, display, and physical voice remain separate)"
        },
        relay_mode,
        relay_address: server_addr.to_string(),
        native_transport: transport::NativeTransport::configured()?,
        source_mode: opts.mode,
        tools,
        video_spec: opts.spec,
        warmup_seconds: opts.warmup_seconds,
        sample_seconds: opts.seconds,
        reorder_window_ms: opts.reorder_window_ms,
        preencoded_fixture_frames,
        inject_drop_seq: opts.inject_drop_seq,
        phase_1_encode: transport_out.encode_summaries,
        phase_2_transport_wall_ms: transport_out.transport_wall_ms,
        phase_2_publishers: transport_out.publishers,
        phase_2_tracks: transport_out.tracks,
        phase_2_voice: transport_out.voice,
        #[cfg(feature = "opus-audio")]
        opus_voice: transport_out.opus_voice,
        phase_2_viewer: transport_out.viewer,
        live_decode: transport_out.live_decode,
        live_pixel_deadline_met,
        phase_3_decode: [decode_a, decode_b],
        cross_track_shared_hashes: shared_hashes,
        decoded_frame_hash_algorithm: "murmur3-128",
        cross_track_distinct,
        decode_integrity_ok,
        relay_deadline_met,
        video_transport_deadline_met,
        video_decoder_input_deadline_met,
        voice_deadline_met,
        thresholds,
        failure_reasons: failure_reasons.clone(),
        notes,
    };

    if opts.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_human_report(&report);
        if let Some(tracks) = &report.live_decode {
            for t in tracks {
                println!(
                    "track={} source_to_pixel_p95_us={} scheduled_to_pixel_p95_us={} source_on_time={} scheduled_on_time={}/{} max_gap_us={} IDs_match={}",
                    t.track,
                    fmt_opt_us(t.source_to_pixel_p95_us),
                    fmt_opt_us(t.scheduled_to_pixel_p95_us),
                    t.source_on_time_75ms,
                    t.scheduled_on_time_75ms,
                    t.scheduled,
                    t.max_progress_gap_us,
                    t.pixel_ids_match_input
                );
            }
            println!(
                "live_pixel_deadline_met={}",
                live_pixel_deadline_met == Some(true)
            );
        }
    }

    // Explicitly drop temp_dir last after all files are closed.
    drop(temp_dir);

    ensure!(
        decode_integrity_ok
            && relay_deadline_met
            && live_pixel_deadline_met != Some(false)
            && failure_reasons.is_empty(),
        "codec probe failed (decode_integrity_ok={decode_integrity_ok}, relay_deadline_met={relay_deadline_met}): {}",
        failure_reasons.join("; ")
    );
    Ok(())
}
