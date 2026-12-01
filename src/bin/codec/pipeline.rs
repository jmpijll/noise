//! Authenticated two-publisher -> QUIC relay -> one-viewer codec transport pipeline
//! with frame sequencing, reorder preservation, and real control-plane keyframe recovery.

use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufWriter, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use noise_relay::{
    control, frame,
    identity::{self, RoomKey},
    relay::{self, Role},
    transport,
};
use quinn::{ClientConfig, Connection, Endpoint};
use serde::Serialize;
use tokio::{
    task::JoinSet,
    time::{Instant, interval, sleep_until},
};

use crate::{
    ffmpeg::{EncodeSummary, PreEncodedFixture, StreamedEncoderHandle, VideoSpec},
    ivf::{
        CodecPacket, FLAG_KEYFRAME, FLAG_RECOVERY, FLAG_SEQ_HEADER, FLAG_WARMUP, IvfFrame,
        IvfHeader, SizeStats, extract_sequence_header_obu, percentile_u64,
    },
};

pub const ON_TIME_BUDGET_MS: u64 = 75;
pub const MAX_GAP_BUDGET_US: u64 = 250_000;
pub const ON_TIME_BUDGET: Duration = Duration::from_millis(ON_TIME_BUDGET_MS);
const DRAIN_AFTER_END: Duration = Duration::from_millis(500);
const KEYFRAME_REQ_COOLDOWN: Duration = Duration::from_millis(100);
pub const VOICE_TRACK: u8 = 3;
pub const VOICE_PPS: u32 = 50;
pub const VOICE_PACKET_BYTES: usize = 160;

// An early transport error or outer timeout must also release subprocess
// channels and QUIC connections owned by the timed producer tasks.
struct StopTasks(Vec<tokio::task::AbortHandle>);

impl Drop for StopTasks {
    fn drop(&mut self) {
        for handle in &self.0 {
            handle.abort();
        }
    }
}

#[cfg(windows)]
pub(crate) struct TimerResolution;

#[cfg(windows)]
impl TimerResolution {
    pub(crate) fn acquire() -> Result<Self> {
        ensure!(
            unsafe { windows_sys::Win32::Media::timeBeginPeriod(1) } == 0,
            "cannot request 1 ms timer resolution"
        );
        Ok(Self)
    }
}

#[cfg(windows)]
impl Drop for TimerResolution {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::Media::timeEndPeriod(1) };
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceMode {
    PreEncoded,
    Streamed,
    Clocked,
}

#[derive(Debug, Clone, Copy)]
pub struct PipelineConfig {
    pub mode: SourceMode,
    pub spec: VideoSpec,
    pub seconds: u32,
    pub warmup_seconds: u32,
    pub reorder_window_ms: u64,
    pub inject_drop_seq: Option<u32>,
    pub share_voice_carrier: bool,
    pub separate_voice_receiver: bool,
    pub shared_viewer: bool,
}

impl PipelineConfig {
    pub fn warmup_frames(self) -> u32 {
        self.warmup_seconds * self.spec.fps
    }

    pub fn measured_frames(self) -> u32 {
        self.seconds * self.spec.fps
    }

    pub fn total_frames(self) -> u32 {
        (self.warmup_seconds + self.seconds) * self.spec.fps
    }

    pub fn due(self, start: Instant, seq: u32) -> Instant {
        start + Duration::from_nanos(u64::from(seq) * 1_000_000_000 / u64::from(self.spec.fps))
    }
}

pub enum PublisherSource {
    PreEncoded(Box<PreEncodedFixture>),
    Streamed(StreamedEncoderHandle),
}

#[derive(Debug, Clone, Serialize)]
pub struct PublisherTransportStats {
    pub first_encoder_output_after_start_us: Option<u64>,
    pub first_encoded_frame_bytes: Option<usize>,
    pub track: u8,
    pub scheduled_frames: u32,
    pub sent_frames_total: u32,
    pub sent_frames_measured: u32,
    pub send_failures: u64,
    pub confirmed_during_ack_grace: u64,
    pub submitted_bytes_per_second: Vec<u64>,
    pub submitted_frames_over_nominal_size: u32,
    pub backpressure_drops: u64,
    pub injected_drops: u64,
    pub initial_keyframe_signal_received: bool,
    pub midstream_keyframe_requests_received: u64,
    pub recovery_keyframes_emitted: u64,
    pub generation_lag_p95_us: Option<u64>,
    pub generation_lag_max_us: Option<u64>,
    pub encoder_output_to_submission_p95_us: Option<u64>,
    pub source_to_encoder_output_p95_us: Option<u64>,
    pub source_schedule_lag_p95_us: Option<u64>,
    pub source_schedule_lag_max_us: Option<u64>,
    pub source_max_gap_us: Option<u64>,
    pub source_late_one_period: Option<u32>,
    pub rtt_us: u128,
    pub cwnd_bytes: u64,
    pub path_mtu: u16,
    pub lost_packets: u64,
    pub congestion_events: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct TrackTransportReport {
    pub track: u8,
    pub scheduled_frames: u32,
    pub received_frames: u32,
    pub lost_frames: u32,
    pub on_time_scheduled_75ms: u32,
    pub on_time_wire_75ms: u32,
    pub out_of_order_frames: u64,
    pub scheduled_latency_p50_us: Option<u64>,
    pub scheduled_latency_p95_us: Option<u64>,
    pub scheduled_latency_max_us: Option<u64>,
    pub wire_transit_p50_us: Option<u64>,
    pub wire_transit_p95_us: Option<u64>,
    pub wire_transit_max_us: Option<u64>,
    pub max_progress_gap_us: u64,
    pub received_mbps: f64,
    pub received_size_stats: SizeStats,
    pub emitted_to_decoder_total: u32,
    pub emitted_to_decoder_measured: u32,
    pub first_decodable_submit_after_start_us: Option<u64>,
    pub first_decodable_arrival_after_start_us: Option<u64>,
    pub first_decoder_input_after_start_us: Option<u64>,
    pub first_decoder_input_sequence: Option<u32>,
    pub decoder_input_on_time_75ms: u32,
    pub decoder_input_wire_on_time_75ms: u32,
    pub decoder_input_latency_p50_us: Option<u64>,
    pub decoder_input_latency_p95_us: Option<u64>,
    /// Nearest rank over all scheduled ticks, including ticks that never reached the decoder.
    pub all_scheduled_to_decoder_input_p95_us: Option<u64>,
    pub source_to_decoder_input_p95_us: Option<u64>,
    pub decoder_input_latency_max_us: Option<u64>,
    pub decoder_input_max_gap_us: u64,
    pub decoder_input_max_gap_start_us: u64,
    pub keyframes_received_total: u64,
    pub keyframes_received_measured: u64,
    pub recovery_keyframes_received: u64,
    pub gaps_detected: u64,
    pub keyframe_requests_sent: u64,
    pub recovery_events: u64,
    pub recovery_latency_max_us: Option<u64>,
    pub discarded_awaiting_keyframe: u64,
    pub discarded_late_after_skip: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ViewerTransportStats {
    pub video_receive_connections: u8,
    pub receiver_join_us: u128,
    pub second_video_rtt_us: Option<u128>,
    pub receive_task_timer_lag_max_us: u64,
    pub rtt_us: u128,
    pub path_lost_packets: u64,
    pub path_mtu: u16,
    pub path_congestion_events: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct VoiceTransportReport {
    pub timing_scope: &'static str,
    pub shares_publisher_endpoint: bool,
    pub separate_receive_endpoint: bool,
    pub first_marker_latency_us: Option<u64>,
    pub cold_first_second_on_time: u32,
    pub track: u8,
    pub packet_bytes: usize,
    pub rate_hz: u32,
    pub expected_markers: u32,
    pub received_markers: u32,
    pub lost_markers: u32,
    pub on_time_scheduled_75ms: u32,
    pub on_time_wire_75ms: u32,
    pub scheduled_latency_p50_us: Option<u64>,
    pub scheduled_latency_p95_us: Option<u64>,
    pub scheduled_latency_max_us: Option<u64>,
    pub wire_transit_p50_us: Option<u64>,
    pub wire_transit_p95_us: Option<u64>,
    pub wire_transit_max_us: Option<u64>,
    pub send_errors: u64,
}

pub struct TransportOutput {
    #[cfg(feature = "opus-audio")]
    pub opus_voice: Option<[crate::opus_voice::Report; 2]>,
    pub live_decode: Option<[crate::live_decode::Report; 2]>,
    pub encode_summaries: [EncodeSummary; 2],
    pub publishers: [PublisherTransportStats; 2],
    pub tracks: [TrackTransportReport; 2],
    pub voice: VoiceTransportReport,
    pub viewer: ViewerTransportStats,
    pub received_ivf_paths: [PathBuf; 2],
    pub transport_wall_ms: f64,
}

struct BufferedFrame {
    packet: CodecPacket,
    arrived_at: Instant,
}

pub(crate) trait DecoderInput {
    fn submit(&mut self, pts: u64, payload: Bytes) -> Result<()>;
}

#[cfg(test)]
impl DecoderInput for Vec<u8> {
    fn submit(&mut self, pts: u64, payload: Bytes) -> Result<()> {
        IvfFrame::write_raw(self, pts, &payload)
    }
}

// Archiving the decoder input is an instrument of the benchmark. Disk I/O
// must never suspend the receiver that timestamps both video tracks and voice.
// `watch-live --verify-offline` reuses the same bounded writer.
pub(crate) struct Recording {
    live: Option<crate::live_decode::Decoder>,
    frames: tokio::sync::mpsc::Sender<(u64, Bytes)>,
    writer: tokio::task::JoinHandle<Result<u32>>,
}

impl Recording {
    pub(crate) fn open(path: &Path, mut header: IvfHeader) -> Result<Self> {
        let mut file = BufWriter::new(File::create(path)?);
        header.frame_count = 0;
        header.write(&mut file)?;
        let (frames, mut queue) = tokio::sync::mpsc::channel::<(u64, Bytes)>(64);
        let writer = tokio::task::spawn_blocking(move || {
            let mut count = 0;
            while let Some((pts, payload)) = queue.blocking_recv() {
                IvfFrame::write_raw(&mut file, pts, &payload)?;
                count += 1;
            }
            file.flush()?;
            IvfHeader::patch_frame_count(file.get_mut(), count)?;
            file.get_mut().flush()?;
            Ok(count)
        });
        Ok(Self {
            frames,
            writer,
            live: None,
        })
    }

    pub(crate) async fn finish(self, expected: u32) -> Result<()> {
        drop(self.frames);
        ensure!(
            self.writer.await?? == expected,
            "incomplete decoder input recording"
        );
        Ok(())
    }
}

impl DecoderInput for Recording {
    fn submit(&mut self, pts: u64, payload: Bytes) -> Result<()> {
        if let Some(live) = &mut self.live {
            live.submit(pts, payload.clone());
        }
        self.frames
            .try_send((pts, payload))
            .map_err(|error| match error {
                tokio::sync::mpsc::error::TrySendError::Full(_) => {
                    anyhow::anyhow!("decoder input recording cannot keep up with received video")
                }
                tokio::sync::mpsc::error::TrySendError::Closed(_) => {
                    anyhow::anyhow!("decoder input writer exited")
                }
            })
    }
}

pub struct TrackReassembler {
    source_times: Option<crate::clocked::SourceTimes>,
    source_to_decoder_input_us: Vec<u64>,
    track: u8,
    cfg: PipelineConfig,
    start: Instant,
    reorder_window: Duration,
    seen: Vec<bool>,
    highest_received_seq: Option<u32>,
    out_of_order_frames: u64,
    measured_received: u32,
    on_time_scheduled: u32,
    on_time_wire: u32,
    scheduled_latencies_us: Vec<u64>,
    wire_latencies_us: Vec<u64>,
    measured_bytes: u64,
    measured_size_samples: Vec<(usize, bool)>,
    last_progress: Instant,
    newest_measured: Option<u32>,
    max_progress_gap: Duration,
    reorder_buf: BTreeMap<u32, BufferedFrame>,
    next_decode_seq: u32,
    in_sync: bool,
    cached_seq_header: Option<Bytes>,
    gaps_detected: u64,
    keyframe_requests_sent: u64,
    last_kf_request_at: Option<Instant>,
    gap_started_at: Option<Instant>,
    recovery_events: u64,
    recovery_latencies_us: Vec<u64>,
    keyframes_received_total: u64,
    keyframes_received_measured: u64,
    recovery_keyframes_received: u64,
    emitted_total: u32,
    emitted_measured: u32,
    first_decoder_input: Option<(Instant, u32)>,
    first_decodable_wire: Option<(u64, Instant)>,
    decoder_input_on_time: u32,
    decoder_input_wire_on_time: u32,
    decoder_input_latencies_us: Vec<u64>,
    last_decoder_input_progress: Instant,
    decoder_input_max_gap: Duration,
    decoder_input_max_gap_start: Instant,
    discarded_awaiting_keyframe: u64,
    discarded_late_after_skip: u64,
}

impl TrackReassembler {
    pub fn new(track: u8, cfg: PipelineConfig, start: Instant) -> Self {
        let total = cfg.total_frames() as usize;
        let measured = cfg.measured_frames() as usize;
        Self {
            source_times: None,
            source_to_decoder_input_us: Vec::new(),
            track,
            cfg,
            start,
            reorder_window: Duration::from_millis(cfg.reorder_window_ms),
            seen: vec![false; total],
            highest_received_seq: None,
            out_of_order_frames: 0,
            measured_received: 0,
            on_time_scheduled: 0,
            on_time_wire: 0,
            scheduled_latencies_us: Vec::with_capacity(measured),
            wire_latencies_us: Vec::with_capacity(measured),
            measured_bytes: 0,
            measured_size_samples: Vec::with_capacity(measured),
            last_progress: cfg.due(start, cfg.warmup_frames()),
            newest_measured: None,
            max_progress_gap: Duration::ZERO,
            reorder_buf: BTreeMap::new(),
            next_decode_seq: 0,
            in_sync: false,
            cached_seq_header: None,
            gaps_detected: 0,
            keyframe_requests_sent: 0,
            last_kf_request_at: None,
            gap_started_at: None,
            recovery_events: 0,
            recovery_latencies_us: Vec::new(),
            keyframes_received_total: 0,
            keyframes_received_measured: 0,
            recovery_keyframes_received: 0,
            emitted_total: 0,
            emitted_measured: 0,
            first_decoder_input: None,
            first_decodable_wire: None,
            decoder_input_on_time: 0,
            decoder_input_wire_on_time: 0,
            decoder_input_latencies_us: Vec::with_capacity(measured),
            last_decoder_input_progress: cfg.due(start, cfg.warmup_frames()),
            decoder_input_max_gap: Duration::ZERO,
            decoder_input_max_gap_start: cfg.due(start, cfg.warmup_frames()),
            discarded_awaiting_keyframe: 0,
            discarded_late_after_skip: 0,
        }
    }

    pub fn observe(&mut self, packet: CodecPacket, now: Instant) -> Result<()> {
        let seq = packet.sequence;
        let idx = seq as usize;
        ensure!(
            idx < self.seen.len(),
            "track {}: sequence {seq} out of range {}",
            self.track,
            self.seen.len()
        );
        if self.seen[idx] {
            return Ok(());
        }
        self.seen[idx] = true;

        if self.cached_seq_header.is_none()
            && packet.has_sequence_header()
            && let Some(seq_hdr) = extract_sequence_header_obu(&packet.payload)
        {
            self.cached_seq_header = Some(seq_hdr);
        }

        let is_measured = seq >= self.cfg.warmup_frames();
        if packet.is_keyframe() {
            self.keyframes_received_total += 1;
            if is_measured {
                self.keyframes_received_measured += 1;
            }
            if packet.is_recovery() {
                self.recovery_keyframes_received += 1;
            }
        }

        if let Some(high) = self.highest_received_seq {
            if seq < high && is_measured {
                self.out_of_order_frames += 1;
            }
            if seq > high {
                self.highest_received_seq = Some(seq);
            }
        } else {
            self.highest_received_seq = Some(seq);
        }

        if is_measured {
            self.measured_received += 1;
            self.measured_bytes += packet.payload.len() as u64;
            self.measured_size_samples
                .push((packet.payload.len(), packet.is_keyframe()));

            let due = self.cfg.due(self.start, seq);
            let sched_lat = now.saturating_duration_since(due);
            if sched_lat <= ON_TIME_BUDGET {
                self.on_time_scheduled += 1;
            }
            self.scheduled_latencies_us
                .push(sched_lat.as_micros() as u64);

            let sent_at = self.start + Duration::from_micros(packet.send_offset_us);
            let wire_lat = now.saturating_duration_since(sent_at);
            if wire_lat <= ON_TIME_BUDGET {
                self.on_time_wire += 1;
            }
            self.wire_latencies_us.push(wire_lat.as_micros() as u64);

            if self.newest_measured.is_none_or(|n| seq > n) {
                let sample_end = self.cfg.due(self.start, self.cfg.total_frames());
                let progress = now.min(sample_end);
                self.max_progress_gap = self
                    .max_progress_gap
                    .max(progress.saturating_duration_since(self.last_progress));
                self.last_progress = progress;
                self.newest_measured = Some(seq);
            }
        }

        if !self.in_sync
            && packet.is_keyframe()
            && self.cached_seq_header.is_some()
            && (self.emitted_total == 0 || seq > self.next_decode_seq)
        {
            // Deltas discarded before the first picture cannot make its
            // original keyframe stale. Once decoding, never rewind output.
            let buffered = self.reorder_buf.len();
            self.reorder_buf.retain(|prior, _| *prior >= seq);
            self.discarded_awaiting_keyframe += (buffered - self.reorder_buf.len()) as u64;
            self.next_decode_seq = seq;
        } else if seq < self.next_decode_seq {
            self.discarded_late_after_skip += 1;
            return Ok(());
        }
        self.reorder_buf.insert(
            seq,
            BufferedFrame {
                packet,
                arrived_at: now,
            },
        );
        Ok(())
    }

    /// Drains ready frames in strict sequence order into the IVF writer.
    /// Returns true when a new or still-unanswered keyframe request is due.
    fn drain(
        &mut self,
        now: Instant,
        flush_all: bool,
        writer: &mut impl DecoderInput,
    ) -> Result<bool> {
        loop {
            if let Some(item) = self.reorder_buf.remove(&self.next_decode_seq) {
                self.process_in_order(item, now, writer)?;
                self.next_decode_seq += 1;
                continue;
            }
            // A delta discarded before the initial keyframe can't arrive again.
            if self.seen.get(self.next_decode_seq as usize) == Some(&true) {
                if self.in_sync {
                    self.in_sync = false;
                    self.gaps_detected += 1;
                    self.gap_started_at = Some(now);
                }
                self.next_decode_seq += 1;
                continue;
            }
            let Some((&first_seq, first_item)) = self.reorder_buf.iter().next() else {
                break;
            };
            let waited = now.saturating_duration_since(first_item.arrived_at);
            if !flush_all && waited < self.reorder_window {
                break;
            }
            // Gap confirmed: [next_decode_seq .. first_seq) are lost.
            if self.in_sync {
                self.in_sync = false;
                self.gaps_detected += 1;
                self.gap_started_at = Some(now);
            }
            self.next_decode_seq = first_seq;
        }
        // The initial keyframe or a requested replacement can also be lost.
        // Retry from the periodic drain even if no subsequent frame arrives.
        let request = !flush_all
            && !self.in_sync
            && (self.next_decode_seq != 0
                || now.saturating_duration_since(self.start) >= KEYFRAME_REQ_COOLDOWN)
            && self
                .last_kf_request_at
                .is_none_or(|t| now.saturating_duration_since(t) >= KEYFRAME_REQ_COOLDOWN);
        if request {
            self.last_kf_request_at = Some(now);
            self.keyframe_requests_sent += 1;
        }
        Ok(request)
    }

    fn process_in_order(
        &mut self,
        item: BufferedFrame,
        now: Instant,
        writer: &mut impl DecoderInput,
    ) -> Result<()> {
        let pkt = item.packet;
        if !self.in_sync {
            if !pkt.is_keyframe() || self.cached_seq_header.is_none() {
                self.discarded_awaiting_keyframe += 1;
                return Ok(());
            }
            self.in_sync = true;
            if let Some(gap_at) = self.gap_started_at.take() {
                self.recovery_events += 1;
                self.recovery_latencies_us
                    .push(now.saturating_duration_since(gap_at).as_micros() as u64);
            }
        }

        // Emit frame in strict monotonic sequence order. If a recovery keyframe
        // lacks an inline OBU_SEQUENCE_HEADER, prepend our cached sequence header.
        let pts = u64::from(pkt.sequence);
        if pkt.is_keyframe()
            && !pkt.has_sequence_header()
            && let Some(seq_hdr) = &self.cached_seq_header
        {
            let mut combined = Vec::with_capacity(seq_hdr.len() + pkt.payload.len());
            if pkt.payload.starts_with(&[0x12, 0x00]) {
                combined.extend_from_slice(&pkt.payload[..2]);
                combined.extend_from_slice(seq_hdr);
                combined.extend_from_slice(&pkt.payload[2..]);
            } else {
                combined.extend_from_slice(seq_hdr);
                combined.extend_from_slice(&pkt.payload);
            }
            writer.submit(pts, Bytes::from(combined))?;
        } else {
            writer.submit(pts, pkt.payload)?;
        }

        self.first_decoder_input.get_or_insert((now, pkt.sequence));
        self.first_decodable_wire
            .get_or_insert((pkt.send_offset_us, item.arrived_at));
        self.emitted_total += 1;
        if pkt.sequence >= self.cfg.warmup_frames() {
            self.emitted_measured += 1;
            let due = self.cfg.due(self.start, pkt.sequence);
            let dec_in_sched = now.saturating_duration_since(due);
            if let Some(times) = &self.source_times {
                let created = times.at(pkt.sequence)?;
                self.source_to_decoder_input_us
                    .push(now.duration_since(created).as_micros() as u64);
            }
            if dec_in_sched <= ON_TIME_BUDGET {
                self.decoder_input_on_time += 1;
            }
            self.decoder_input_latencies_us
                .push(dec_in_sched.as_micros() as u64);

            let sent_at = self.start + Duration::from_micros(pkt.send_offset_us);
            if now.saturating_duration_since(sent_at) <= ON_TIME_BUDGET {
                self.decoder_input_wire_on_time += 1;
            }

            let sample_end = self.cfg.due(self.start, self.cfg.total_frames());
            let progress = now.min(sample_end);
            self.record_decoder_gap(progress);
        }
        Ok(())
    }

    fn record_decoder_gap(&mut self, at: Instant) {
        let gap = at.saturating_duration_since(self.last_decoder_input_progress);
        if gap > self.decoder_input_max_gap {
            self.decoder_input_max_gap = gap;
            self.decoder_input_max_gap_start = self.last_decoder_input_progress;
        }
        self.last_decoder_input_progress = at;
    }

    pub fn into_report(mut self) -> TrackTransportReport {
        self.scheduled_latencies_us.sort_unstable();
        self.wire_latencies_us.sort_unstable();
        self.decoder_input_latencies_us.sort_unstable();
        self.source_to_decoder_input_us.sort_unstable();
        self.recovery_latencies_us.sort_unstable();

        let scheduled = self.cfg.measured_frames();
        let lost = scheduled.saturating_sub(self.measured_received);
        let sample_end = self.cfg.due(self.start, self.cfg.total_frames());
        let max_gap = self
            .max_progress_gap
            .max(sample_end.saturating_duration_since(self.last_progress))
            .as_micros() as u64;
        self.record_decoder_gap(sample_end);
        let received_mbps =
            self.measured_bytes as f64 * 8.0 / f64::from(self.cfg.seconds) / 1_000_000.0;

        TrackTransportReport {
            track: self.track,
            scheduled_frames: scheduled,
            received_frames: self.measured_received,
            lost_frames: lost,
            on_time_scheduled_75ms: self.on_time_scheduled,
            on_time_wire_75ms: self.on_time_wire,
            out_of_order_frames: self.out_of_order_frames,
            scheduled_latency_p50_us: percentile_u64(&self.scheduled_latencies_us, 50),
            scheduled_latency_p95_us: percentile_u64(&self.scheduled_latencies_us, 95),
            scheduled_latency_max_us: self.scheduled_latencies_us.last().copied(),
            wire_transit_p50_us: percentile_u64(&self.wire_latencies_us, 50),
            wire_transit_p95_us: percentile_u64(&self.wire_latencies_us, 95),
            wire_transit_max_us: self.wire_latencies_us.last().copied(),
            max_progress_gap_us: max_gap,
            received_mbps,
            received_size_stats: SizeStats::from_samples(&self.measured_size_samples),
            emitted_to_decoder_total: self.emitted_total,
            emitted_to_decoder_measured: self.emitted_measured,
            first_decodable_submit_after_start_us: self.first_decodable_wire.map(|(sent, _)| sent),
            first_decodable_arrival_after_start_us: self.first_decodable_wire.map(
                |(_, received)| received.saturating_duration_since(self.start).as_micros() as u64,
            ),
            first_decoder_input_after_start_us: self
                .first_decoder_input
                .map(|(t, _)| t.saturating_duration_since(self.start).as_micros() as u64),
            first_decoder_input_sequence: self.first_decoder_input.map(|(_, seq)| seq),
            decoder_input_on_time_75ms: self.decoder_input_on_time,
            decoder_input_wire_on_time_75ms: self.decoder_input_wire_on_time,
            decoder_input_latency_p50_us: percentile_u64(&self.decoder_input_latencies_us, 50),
            decoder_input_latency_p95_us: percentile_u64(&self.decoder_input_latencies_us, 95),
            all_scheduled_to_decoder_input_p95_us: crate::ivf::scheduled_p95(
                &self.decoder_input_latencies_us,
                scheduled,
            ),
            source_to_decoder_input_p95_us: percentile_u64(&self.source_to_decoder_input_us, 95),
            decoder_input_latency_max_us: self.decoder_input_latencies_us.last().copied(),
            decoder_input_max_gap_us: self.decoder_input_max_gap.as_micros() as u64,
            decoder_input_max_gap_start_us: self
                .decoder_input_max_gap_start
                .saturating_duration_since(self.start)
                .as_micros() as u64,
            keyframes_received_total: self.keyframes_received_total,
            keyframes_received_measured: self.keyframes_received_measured,
            recovery_keyframes_received: self.recovery_keyframes_received,
            gaps_detected: self.gaps_detected,
            keyframe_requests_sent: self.keyframe_requests_sent,
            recovery_events: self.recovery_events,
            recovery_latency_max_us: self.recovery_latencies_us.last().copied(),
            discarded_awaiting_keyframe: self.discarded_awaiting_keyframe,
            discarded_late_after_skip: self.discarded_late_after_skip,
        }
    }
}

async fn connect(
    endpoint: &Endpoint,
    address: SocketAddr,
    key: &RoomKey,
    role: Role,
) -> Result<Connection> {
    let connection = endpoint.connect(address, identity::SERVER_NAME)?.await?;
    relay::join(&connection, &role, key).await?;
    Ok(connection)
}

fn publisher_endpoint(server: SocketAddr, port: u16, config: ClientConfig) -> Result<Endpoint> {
    if std::env::var_os("NOISE_PROBE_FIXED_PORTS").is_some() {
        let ip = if server.is_ipv4() { "0.0.0.0" } else { "::" };
        transport::client_bound(SocketAddr::new(ip.parse()?, port), config)
    } else {
        transport::client(server, config)
    }
}

async fn run_publisher(
    conn: Connection,
    track: u8,
    cfg: PipelineConfig,
    start: Instant,
    source: PublisherSource,
) -> Result<(PublisherTransportStats, EncodeSummary)> {
    let pending_keyframe = Arc::new(AtomicBool::new(false));
    let initial_kf_seen = Arc::new(AtomicBool::new(false));
    let midstream_kf_reqs = Arc::new(AtomicU64::new(0));
    let sending_started = Arc::new(AtomicBool::new(false));

    // Control-plane listener: receives automatic join + explicit viewer keyframe requests.
    let kf_task = tokio::spawn({
        let force = match &source {
            PublisherSource::Streamed(handle) => handle
                .clocked
                .as_ref()
                .and_then(|clock| clock.force_keyframe.clone()),
            PublisherSource::PreEncoded(_) => None,
        };
        let conn = conn.clone();
        let pending = pending_keyframe.clone();
        let init_seen = initial_kf_seen.clone();
        let mid_reqs = midstream_kf_reqs.clone();
        let started = sending_started.clone();
        async move {
            while control::next_keyframe(&conn).await.is_ok() {
                if !started.load(Ordering::Acquire) {
                    init_seen.store(true, Ordering::Release);
                } else {
                    mid_reqs.fetch_add(1, Ordering::AcqRel);
                    pending.store(true, Ordering::Release);
                    if let Some(force) = &force {
                        force.store(true, Ordering::Release);
                    }
                }
            }
        }
    });

    let total_frames = cfg.total_frames();
    let _stop_control = StopTasks(vec![kf_task.abort_handle()]);
    let warmup_frames = cfg.warmup_frames();
    let mut sends: JoinSet<Result<bool>> = JoinSet::new();
    let mut wake_lag_us: Vec<u64> = Vec::with_capacity(cfg.measured_frames() as usize);
    let mut encoder_output_to_submission_us = Vec::new();
    let mut source_to_encoder_output_us = Vec::new();
    let mut first_encoder_output_after_start_us = None;
    let mut first_encoded_frame_bytes = None;
    let mut source_schedule_lag_us = Vec::new();
    let mut source_max_gap_us: Option<u64> = None;
    let mut sent_total = 0u32;
    let mut sent_measured = 0u32;
    let mut send_failures = 0u64;
    let mut confirmed_during_ack_grace = 0u64;
    // Include the calibration envelope; the last bucket also counts any
    // frames submitted after the scheduled end. QUIC/TCP headers are separate.
    let mut submitted_bytes_per_second =
        vec![0u64; (cfg.warmup_seconds + cfg.seconds + 1) as usize];
    let mut submitted_frames_over_nominal_size = 0;
    let mut record_submission = |bytes: usize| {
        let elapsed = Instant::now().saturating_duration_since(start).as_secs() as usize;
        let bin = elapsed.min(submitted_bytes_per_second.len() - 1);
        submitted_bytes_per_second[bin] += bytes as u64;
        let payload_bytes = bytes.saturating_sub(crate::ivf::WIRE_HEADER_LEN) as u64;
        submitted_frames_over_nominal_size += u32::from(
            payload_bytes * 8 * u64::from(cfg.spec.fps) > u64::from(cfg.spec.mbps) * 1_000_000,
        );
    };
    let mut record_send = |result| match result {
        Ok(Ok(true)) => confirmed_during_ack_grace += 1,
        Ok(Ok(false)) => (),
        _ => send_failures += 1,
    };
    let mut backpressure_drops = 0u64;
    let mut injected_drops = 0u64;
    let mut recovery_keyframes_emitted = 0u64;
    let mut epoch = 0u32;

    let encode_summary = match source {
        PublisherSource::PreEncoded(fixture) => {
            let frames = fixture.frames;
            let keyframe_positions: Vec<usize> = frames
                .iter()
                .enumerate()
                .filter_map(|(i, f)| f.is_keyframe.then_some(i))
                .collect();
            let mut src_idx = 0usize;

            for seq in 0..total_frames {
                let due = cfg.due(start, seq);
                sleep_until(due).await;
                let now = Instant::now();
                if seq == 0 {
                    sending_started.store(true, Ordering::Release);
                }
                if seq >= warmup_frames {
                    wake_lag_us.push(now.saturating_duration_since(due).as_micros() as u64);
                }

                let mut is_recovery = false;
                if seq > 0 && pending_keyframe.swap(false, Ordering::AcqRel) {
                    if !frames[src_idx].is_keyframe {
                        // Jump to the next real keyframe in the fixture (or wrap to 0)
                        // so recovery starts at a genuine AV1 random-access point.
                        let next_kf = keyframe_positions
                            .iter()
                            .copied()
                            .find(|&p| p > src_idx)
                            .unwrap_or(0);
                        src_idx = next_kf;
                    }
                    is_recovery = true;
                    recovery_keyframes_emitted += 1;
                }

                let ivf_frame = &frames[src_idx];
                src_idx = (src_idx + 1) % frames.len();
                if ivf_frame.is_keyframe {
                    epoch += 1;
                }

                if cfg.inject_drop_seq == Some(seq) && track == 1 {
                    injected_drops += 1;
                    continue;
                }

                let mut flags = 0u8;
                if ivf_frame.is_keyframe {
                    flags |= FLAG_KEYFRAME;
                }
                if ivf_frame.has_sequence_header {
                    flags |= FLAG_SEQ_HEADER;
                }
                if is_recovery {
                    flags |= FLAG_RECOVERY;
                }
                if seq < warmup_frames {
                    flags |= FLAG_WARMUP;
                }

                let wire = CodecPacket {
                    track,
                    flags,
                    sequence: seq,
                    epoch,
                    pts: ivf_frame.pts,
                    send_offset_us: now.saturating_duration_since(start).as_micros() as u64,
                    payload: ivf_frame.payload.clone(),
                }
                .encode()?;

                while let Some(res) = sends.try_join_next() {
                    record_send(res);
                }
                if sends.len() < 16 {
                    let sender = conn.clone();
                    let mut deadline = due + ON_TIME_BUDGET;
                    if seq == 0 && flags & FLAG_KEYFRAME != 0 {
                        deadline += frame::FIRST_KEYFRAME_GRACE;
                    }
                    sent_total += 1;
                    record_submission(wire.len());
                    if seq >= warmup_frames {
                        sent_measured += 1;
                    }
                    sends.spawn(async move {
                        frame::send_video_confirmed(&sender, wire, deadline).await
                    });
                } else {
                    backpressure_drops += 1;
                }
            }
            fixture.summary
        }
        PublisherSource::Streamed(mut handle) => {
            let mut first_reference_deadline = None;
            let clock = if let Some(clock) = handle.clocked.take() {
                clock
                    .start
                    .send(start)
                    .map_err(|_| anyhow::anyhow!("clocked encoder closed"))?;
                Some(clock.times)
            } else {
                None
            };
            for seq in 0..total_frames {
                let output = handle.rx.recv().await.with_context(|| {
                    format!("track {track}: streamed encoder ended early at seq {seq}")
                })??;
                let ivf_frame = output.frame;
                if seq == 0 {
                    first_encoder_output_after_start_us = Some(
                        output
                            .ready
                            .saturating_duration_since(start.into_std())
                            .as_micros() as u64,
                    );
                    first_encoded_frame_bytes = Some(ivf_frame.payload.len());
                }
                let due = cfg.due(start, seq);
                if let Some(times) = &clock
                    && seq >= warmup_frames
                {
                    let source = times.at(seq)?;
                    let previous = if seq == warmup_frames {
                        due
                    } else {
                        times.at(seq - 1)?
                    };
                    let gap_us = source.saturating_duration_since(previous).as_micros() as u64;
                    source_max_gap_us = Some(source_max_gap_us.unwrap_or_default().max(gap_us));
                    source_to_encoder_output_us
                        .push(output.ready.duration_since(source.into_std()).as_micros() as u64);
                    source_schedule_lag_us.push(source.duration_since(due).as_micros() as u64);
                }
                let after_enc = Instant::now();
                if after_enc < due {
                    sleep_until(due).await;
                }
                let send_now = Instant::now();
                if seq == 0 {
                    sending_started.store(true, Ordering::Release);
                }
                if seq >= warmup_frames {
                    wake_lag_us.push(send_now.saturating_duration_since(due).as_micros() as u64);
                }

                let mut is_recovery = false;
                if ivf_frame.is_keyframe {
                    first_reference_deadline = (clock.is_some() && seq == 0)
                        .then(|| send_now + ON_TIME_BUDGET + frame::FIRST_KEYFRAME_GRACE);
                    epoch += 1;
                    if seq > 0 && pending_keyframe.swap(false, Ordering::AcqRel) {
                        is_recovery = true;
                        recovery_keyframes_emitted += 1;
                    }
                }

                if cfg.inject_drop_seq == Some(seq) && track == 1 {
                    injected_drops += 1;
                    continue;
                }

                let mut flags = 0u8;
                if ivf_frame.is_keyframe {
                    flags |= FLAG_KEYFRAME;
                }
                if ivf_frame.has_sequence_header {
                    flags |= FLAG_SEQ_HEADER;
                }
                if is_recovery {
                    flags |= FLAG_RECOVERY;
                }
                if seq < warmup_frames {
                    flags |= FLAG_WARMUP;
                }

                // Timestamp send_offset_us right at QUIC submission so transport transit
                // latency stays cleanly separated from live encode time.
                let wire = CodecPacket {
                    track,
                    flags,
                    sequence: seq,
                    epoch,
                    pts: ivf_frame.pts,
                    send_offset_us: send_now.saturating_duration_since(start).as_micros() as u64,
                    payload: ivf_frame.payload,
                }
                .encode()?;

                while let Some(res) = sends.try_join_next() {
                    record_send(res);
                }
                if sends.len() < 16 {
                    let sender = conn.clone();
                    // A first delta can leave the encoder while its reference
                    // is still in flight. Keep that dependency alive until the
                    // first independent keyframe's deadline, within this GOP.
                    let deadline = if clock.is_some() {
                        let due_deadline = due + ON_TIME_BUDGET;
                        first_reference_deadline
                            .unwrap_or(due_deadline)
                            .max(due_deadline)
                    } else if seq == 0 && flags & FLAG_KEYFRAME != 0 {
                        send_now + ON_TIME_BUDGET + frame::FIRST_KEYFRAME_GRACE
                    } else {
                        send_now + ON_TIME_BUDGET
                    };
                    sent_total += 1;
                    record_submission(wire.len());
                    if seq >= warmup_frames {
                        sent_measured += 1;
                        let buffered = Instant::now().into_std().duration_since(output.ready);
                        encoder_output_to_submission_us.push(buffered.as_micros() as u64);
                    }
                    sends.spawn(async move {
                        frame::send_video_confirmed(&sender, wire, deadline).await
                    });
                } else {
                    backpressure_drops += 1;
                }
            }
            handle
                .summary_rx
                .await
                .context("streamed encoder summary channel dropped")??
        }
    };

    // Wait for in-flight frame sends to complete before drain ends.
    let end = cfg.due(start, total_frames) + DRAIN_AFTER_END;
    while let Some(res) = sends.join_next().await {
        record_send(res);
    }
    if Instant::now() < end {
        sleep_until(end).await;
    }

    kf_task.abort();
    let _ = kf_task.await;

    wake_lag_us.sort_unstable();
    encoder_output_to_submission_us.sort_unstable();
    source_to_encoder_output_us.sort_unstable();
    source_schedule_lag_us.sort_unstable();
    let stats = conn.stats();
    let pub_stats = PublisherTransportStats {
        first_encoder_output_after_start_us,
        first_encoded_frame_bytes,
        track,
        scheduled_frames: cfg.measured_frames(),
        sent_frames_total: sent_total,
        sent_frames_measured: sent_measured,
        send_failures,
        confirmed_during_ack_grace,
        submitted_bytes_per_second,
        submitted_frames_over_nominal_size,
        backpressure_drops,
        injected_drops,
        initial_keyframe_signal_received: initial_kf_seen.load(Ordering::Acquire),
        midstream_keyframe_requests_received: midstream_kf_reqs.load(Ordering::Acquire),
        recovery_keyframes_emitted,
        generation_lag_p95_us: percentile_u64(&wake_lag_us, 95),
        generation_lag_max_us: wake_lag_us.last().copied(),
        encoder_output_to_submission_p95_us: percentile_u64(&encoder_output_to_submission_us, 95),
        source_to_encoder_output_p95_us: percentile_u64(&source_to_encoder_output_us, 95),
        source_schedule_lag_p95_us: percentile_u64(&source_schedule_lag_us, 95),
        source_schedule_lag_max_us: source_schedule_lag_us.last().copied(),
        source_max_gap_us,
        source_late_one_period: source_max_gap_us.map(|_| {
            source_schedule_lag_us
                .iter()
                .filter(|&&lag| lag * u64::from(cfg.spec.fps) >= 1_000_000)
                .count() as u32
        }),
        rtt_us: conn.rtt().as_micros(),
        cwnd_bytes: stats.path.cwnd,
        path_mtu: stats.path.current_mtu,
        lost_packets: stats.path.lost_packets,
        congestion_events: stats.path.congestion_events,
    };

    Ok((pub_stats, encode_summary))
}

async fn publish_voice(conn: Connection, cfg: PipelineConfig, start: Instant) -> Result<u64> {
    let total_markers = (cfg.warmup_seconds + cfg.seconds) * VOICE_PPS;
    let mut packet = [0u8; VOICE_PACKET_BYTES];
    packet[0] = VOICE_TRACK;
    let mut send_errors = 0u64;
    for id in 0..total_markers {
        let due = start + Duration::from_millis(u64::from(id) * 20);
        sleep_until(due).await;
        let now = Instant::now();
        packet[1..5].copy_from_slice(&id.to_be_bytes());
        let send_offset_us = now.saturating_duration_since(start).as_micros() as u64;
        packet[5..13].copy_from_slice(&send_offset_us.to_be_bytes());
        if conn.send_datagram(Bytes::copy_from_slice(&packet)).is_err() {
            send_errors += 1;
        }
    }
    let end = cfg.due(start, cfg.total_frames()) + DRAIN_AFTER_END;
    if Instant::now() < end {
        sleep_until(end).await;
    }
    Ok(send_errors)
}

pub struct TransportRequest<'a> {
    #[cfg(feature = "opus-audio")]
    pub opus_voice: bool,
    pub setup_started: Instant,
    pub live_decoder: Option<crate::ffmpeg::DecoderBackend>,
    pub native_decode: bool,
    pub viewer_endpoint: &'a Endpoint,
    pub config: ClientConfig,
    pub server: SocketAddr,
    pub key: &'a RoomKey,
    pub cfg: PipelineConfig,
    pub headers: [IvfHeader; 2],
    pub sources: [PublisherSource; 2],
    pub temp_dir: &'a Path,
}

pub async fn run_transport(req: TransportRequest<'_>) -> Result<TransportOutput> {
    let TransportRequest {
        #[cfg(feature = "opus-audio")]
        opus_voice,
        setup_started,
        live_decoder,
        native_decode,
        viewer_endpoint,
        config,
        server,
        key,
        cfg,
        headers,
        sources,
        temp_dir,
    } = req;
    #[cfg(windows)]
    let _timer = TimerResolution::acquire()?;

    let path_a = temp_dir.join("received_track_1.ivf");
    let path_b = temp_dir.join("received_track_2.ivf");
    let mut writers = [
        Recording::open(&path_a, headers[0])?,
        Recording::open(&path_b, headers[1])?,
    ];
    if let Some(backend) = live_decoder {
        for (i, writer) in writers.iter_mut().enumerate() {
            writer.live = Some(if native_decode {
                crate::live_decode::Decoder::native((i + 1) as u8, headers[i], cfg.total_frames())?
            } else {
                crate::live_decode::Decoder::new(
                    (i + 1) as u8,
                    backend,
                    headers[i],
                    cfg.total_frames(),
                )?
            });
        }
    }

    let split_video = transport::NativeTransport::configured()? == transport::NativeTransport::Tcp
        && !cfg.shared_viewer;
    let mut watched = if split_video { vec![1] } else { vec![1, 2] };
    let voice_endpoint = if split_video || cfg.separate_voice_receiver {
        Some(transport::client(server, config.clone())?)
    } else {
        watched.push(VOICE_TRACK);
        None
    };
    let join_receivers = async {
        let join_started = Instant::now();
        let connections = tokio::try_join!(
            connect(viewer_endpoint, server, key, Role::WatchFrames(watched)),
            async {
                if !split_video {
                    return Ok(None);
                }
                let endpoint = transport::client(server, config.clone())?;
                let connection =
                    connect(&endpoint, server, key, Role::WatchFrames(vec![2])).await?;
                Ok(Some((endpoint, connection)))
            },
            async {
                match &voice_endpoint {
                    Some(ep) => connect(ep, server, key, Role::Watch(vec![VOICE_TRACK]))
                        .await
                        .map(Some),
                    None => Ok(None),
                }
            }
        )?;
        anyhow::Ok((connections, join_started.elapsed().as_micros()))
    };
    let ep_a = publisher_endpoint(server, 40101, config.clone())?;
    let ep_b = publisher_endpoint(server, 40102, config.clone())?;
    let ep_voice = if cfg.share_voice_carrier {
        None
    } else {
        Some(transport::client(server, config.clone())?)
    };
    let join_publishers = async {
        tokio::try_join!(
            connect(&ep_a, server, key, Role::PublishVideo(1)),
            connect(&ep_b, server, key, Role::PublishVideo(2)),
            connect(
                ep_voice.as_ref().unwrap_or(&ep_a),
                server,
                key,
                Role::Publish(VOICE_TRACK)
            ),
        )
    };
    let (((viewer, second, voice), receiver_join_us), (conn_a, conn_b, conn_voice)) =
        if cfg.mode == SourceMode::Clocked {
            tokio::try_join!(join_receivers, join_publishers)?
        } else {
            (join_receivers.await?, join_publishers.await?)
        };
    let second_video = second.as_ref().map(|(_, connection)| connection);
    let video_controls = [&viewer, second_video.unwrap_or(&viewer)];
    let voice_viewer = voice.unwrap_or_else(|| viewer.clone());

    let source_clocks = sources.each_ref().map(|source| match source {
        PublisherSource::Streamed(handle) => {
            handle.clocked.as_ref().map(|clock| clock.times.clone())
        }
        PublisherSource::PreEncoded(_) => None,
    });
    let [src_a, src_b] = sources;
    // The two call directions each have a dedicated receiving and sending
    // connection. Join before the common start so all six media sources and
    // sinks can score against the same clock.
    #[cfg(feature = "opus-audio")]
    let audio_session = if opus_voice {
        let join = |track| {
            let config = &config;
            async move {
                let publisher = transport::client(server, config.clone())?;
                let viewer = transport::client(server, config.clone())?;
                let pair = tokio::try_join!(
                    connect(&publisher, server, key, Role::Publish(track)),
                    connect(&viewer, server, key, Role::Watch(vec![track])),
                )?;
                anyhow::Ok(([publisher, viewer], pair))
            }
        };
        let (a, b) = tokio::try_join!(join(4), join(5))?;
        Some(([a.0, b.0], [a.1, b.1]))
    } else {
        None
    };
    let start = Instant::now() + Duration::from_millis(120);
    let wall_started = Instant::now();

    let mut pub_a = tokio::spawn(run_publisher(conn_a, 1, cfg, start, src_a));
    let mut pub_b = tokio::spawn(run_publisher(conn_b, 2, cfg, start, src_b));
    let mut result_a = None;
    let mut result_b = None;
    let voice_task = tokio::spawn(publish_voice(conn_voice, cfg, start));
    #[cfg(feature = "opus-audio")]
    let opus_task = audio_session.map(|(endpoints, paths)| {
        tokio::spawn(async move {
            let measured =
                crate::opus_voice::measure(paths, start, cfg.warmup_seconds, cfg.seconds).await;
            for endpoint in endpoints.iter().flatten() {
                endpoint.close(0u8.into(), b"call complete");
            }
            for endpoint in endpoints.iter().flatten() {
                endpoint.wait_idle().await;
            }
            measured
        })
    });
    #[cfg(feature = "opus-audio")]
    let _stop_opus = StopTasks(opus_task.iter().map(|t| t.abort_handle()).collect());
    let _stop_media = StopTasks(vec![
        pub_a.abort_handle(),
        pub_b.abort_handle(),
        voice_task.abort_handle(),
    ]);

    let total_voice_markers = ((cfg.warmup_seconds + cfg.seconds) * VOICE_PPS) as usize;
    let mut voice_sched_us: Vec<Option<u64>> = vec![None; total_voice_markers];
    let mut voice_wire_us: Vec<Option<u64>> = vec![None; total_voice_markers];

    let mut tracks = [
        TrackReassembler::new(1, cfg, start),
        TrackReassembler::new(2, cfg, start),
    ];
    for (track, times) in tracks.iter_mut().zip(source_clocks) {
        track.source_times = times;
    }

    let end = cfg.due(start, cfg.total_frames()) + DRAIN_AFTER_END;
    // Extra slack for streamed mode in case live encode ran slightly slower than real-time.
    let hard_end = match cfg.mode {
        SourceMode::PreEncoded => end,
        SourceMode::Streamed | SourceMode::Clocked => end + Duration::from_secs(10),
    };

    let mut reads: JoinSet<std::result::Result<Bytes, quinn::ReadToEndError>> = JoinSet::new();
    let mut kf_requests: JoinSet<()> = JoinSet::new();
    let mut tick = interval(Duration::from_millis(5));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let sample_start = cfg.due(start, cfg.warmup_frames());
    let sample_end = cfg.due(start, cfg.total_frames());
    let mut receiver_timer_lag = Duration::ZERO;
    let mut last_packet_at = start;

    loop {
        tokio::select! {
            biased;
            _ = sleep_until(hard_end) => break,
            result = &mut pub_a, if result_a.is_none() => result_a = Some(result??),
            result = &mut pub_b, if result_b.is_none() => result_b = Some(result??),
            scheduled_tick = tick.tick() => {
                let now = Instant::now();
                if (sample_start..sample_end).contains(&scheduled_tick) {
                    receiver_timer_lag = receiver_timer_lag.max(now.saturating_duration_since(scheduled_tick));
                }
                for (i, reassembler) in tracks.iter_mut().enumerate() {
                    if reassembler.drain(now, false, &mut writers[i])? {
                        let v = video_controls[i].clone();
                        let t = (i + 1) as u8;
                        kf_requests.spawn(async move {
                            let _ = control::request_keyframe(&v, t).await;
                        });
                    }
                }
                while kf_requests.try_join_next().is_some() {}
                // In streamed mode, exit once scheduled end passed and publishers stopped sending.
                if cfg.mode != SourceMode::PreEncoded
                    && now >= end
                    && now.saturating_duration_since(last_packet_at) >= DRAIN_AFTER_END
                    && result_a.is_some()
                    && result_b.is_some()
                    && voice_task.is_finished()
                    && reads.is_empty()
                {
                    break;
                }
            }
            Some(result) = reads.join_next(), if !reads.is_empty() => {
                let data = match result? {
                    Ok(data) => data,
                    Err(quinn::ReadToEndError::Read(quinn::ReadError::Reset(_))) => continue,
                    Err(e) => return Err(e.into()),
                };
                let now = Instant::now();
                last_packet_at = now;
                let pkt = CodecPacket::decode(data)?;
                let idx = usize::from(pkt.track - 1);
                tracks[idx].observe(pkt, now)?;
                if tracks[idx].drain(now, false, &mut writers[idx])? {
                    let v = video_controls[idx].clone();
                    let t = (idx + 1) as u8;
                    kf_requests.spawn(async move {
                        let _ = control::request_keyframe(&v, t).await;
                    });
                }
            }
            recv = frame::accept(&viewer, second_video), if reads.len() < 32 => {
                let mut stream = recv?;
                reads.spawn(async move {
                    stream.read_to_end(frame::MAX_FRAME).await.map(Bytes::from)
                });
            }
            recv = voice_viewer.read_datagram() => {
                let data = recv?;
                let now = Instant::now();
                last_packet_at = now;
                ensure!(
                    data.len() == VOICE_PACKET_BYTES && data[0] == VOICE_TRACK,
                    "invalid voice marker datagram (len={}, track={})",
                    data.len(),
                    data.first().copied().unwrap_or(0)
                );
                let id = u32::from_be_bytes(data[1..5].try_into()?);
                let send_offset_us = u64::from_be_bytes(data[5..13].try_into()?);
                let idx = id as usize;
                ensure!(idx < voice_sched_us.len(), "voice marker id {id} out of range");
                if voice_sched_us[idx].is_none() {
                    let due = start + Duration::from_millis(u64::from(id) * 20);
                    let sent = start + Duration::from_micros(send_offset_us);
                    voice_sched_us[idx] =
                        Some(now.saturating_duration_since(due).as_micros() as u64);
                    voice_wire_us[idx] =
                        Some(now.saturating_duration_since(sent).as_micros() as u64);
                }
            }
        }
    }

    let now = Instant::now();
    for (i, reassembler) in tracks.iter_mut().enumerate() {
        let _ = reassembler.drain(now, true, &mut writers[i])?;
    }
    let [mut record_a, mut record_b] = writers;
    let live_decode = if let (Some(a), Some(b)) = (record_a.live.take(), record_b.live.take()) {
        let clock_a = tracks[0]
            .source_times
            .clone()
            .context("live decode requires clocked source A")?;
        let clock_b = tracks[1]
            .source_times
            .clone()
            .context("live decode requires clocked source B")?;
        let (a, b) = tokio::try_join!(
            a.finish(cfg, start, setup_started, clock_a),
            b.finish(cfg, start, setup_started, clock_b)
        )?;
        Some([a, b])
    } else {
        None
    };
    tokio::try_join!(
        record_a.finish(tracks[0].emitted_total),
        record_b.finish(tracks[1].emitted_total)
    )?;

    let (pub_a_stats, enc_a) = match result_a {
        Some(result) => result,
        None => pub_a.await??,
    };
    let (pub_b_stats, enc_b) = match result_b {
        Some(result) => result,
        None => pub_b.await??,
    };
    let voice_send_errors = voice_task.await??;

    kf_requests.abort_all();
    while kf_requests.join_next().await.is_some() {}

    let v_stats = viewer.stats();
    let viewer_stats = ViewerTransportStats {
        receiver_join_us,
        video_receive_connections: if split_video { 2 } else { 1 },
        second_video_rtt_us: second_video.map(|connection| connection.rtt().as_micros()),
        receive_task_timer_lag_max_us: receiver_timer_lag.as_micros() as u64,
        rtt_us: viewer.rtt().as_micros(),
        path_lost_packets: v_stats.path.lost_packets
            + second_video.map_or(0, |c| c.stats().path.lost_packets),
        path_mtu: v_stats.path.current_mtu,
        path_congestion_events: v_stats.path.congestion_events
            + second_video.map_or(0, |c| c.stats().path.congestion_events),
    };

    let voice_warmup = (cfg.warmup_seconds * VOICE_PPS) as usize;
    let expected_markers = cfg.seconds * VOICE_PPS;
    let mut measured_voice_sched: Vec<u64> = voice_sched_us[voice_warmup..]
        .iter()
        .flatten()
        .copied()
        .collect();
    let mut measured_voice_wire: Vec<u64> = voice_wire_us[voice_warmup..]
        .iter()
        .flatten()
        .copied()
        .collect();
    measured_voice_sched.sort_unstable();
    measured_voice_wire.sort_unstable();
    let on_time_budget_us = ON_TIME_BUDGET.as_micros() as u64;
    let received_markers = measured_voice_sched.len() as u32;
    let voice_report = VoiceTransportReport {
        timing_scope: "synthetic-transport-timing (160B/50Hz QUIC datagram markers; separate from physical/acoustic voice)",
        shares_publisher_endpoint: cfg.share_voice_carrier,
        separate_receive_endpoint: voice_endpoint.is_some(),
        first_marker_latency_us: voice_sched_us[0],
        cold_first_second_on_time: voice_sched_us[..VOICE_PPS as usize]
            .iter()
            .filter(|latency| latency.is_some_and(|us| us <= on_time_budget_us))
            .count() as u32,
        track: VOICE_TRACK,
        packet_bytes: VOICE_PACKET_BYTES,
        rate_hz: VOICE_PPS,
        expected_markers,
        received_markers,
        lost_markers: expected_markers.saturating_sub(received_markers),
        on_time_scheduled_75ms: measured_voice_sched.partition_point(|&us| us <= on_time_budget_us)
            as u32,
        on_time_wire_75ms: measured_voice_wire.partition_point(|&us| us <= on_time_budget_us)
            as u32,
        scheduled_latency_p50_us: percentile_u64(&measured_voice_sched, 50),
        scheduled_latency_p95_us: percentile_u64(&measured_voice_sched, 95),
        scheduled_latency_max_us: measured_voice_sched.last().copied(),
        wire_transit_p50_us: percentile_u64(&measured_voice_wire, 50),
        wire_transit_p95_us: percentile_u64(&measured_voice_wire, 95),
        wire_transit_max_us: measured_voice_wire.last().copied(),
        send_errors: voice_send_errors,
    };

    ep_a.close(0u8.into(), b"publisher complete");
    ep_b.close(0u8.into(), b"publisher complete");
    if let Some(ep) = &ep_voice {
        ep.close(0u8.into(), b"voice publisher complete");
    }
    ep_a.wait_idle().await;
    ep_b.wait_idle().await;
    if let Some((endpoint, _)) = second {
        endpoint.close(0u8.into(), b"video viewer complete");
        endpoint.wait_idle().await;
    }
    if let Some(ep) = voice_endpoint {
        ep.close(0u8.into(), b"voice viewer complete");
        ep.wait_idle().await;
    }
    if let Some(ep) = &ep_voice {
        ep.wait_idle().await;
    }

    let transport_wall_ms = wall_started.elapsed().as_secs_f64() * 1000.0;
    let [r_a, r_b] = tracks;

    Ok(TransportOutput {
        #[cfg(feature = "opus-audio")]
        opus_voice: match opus_task {
            Some(run) => Some(run.await??),
            None => None,
        },
        live_decode,
        encode_summaries: [enc_a, enc_b],
        publishers: [pub_a_stats, pub_b_stats],
        tracks: [r_a.into_report(), r_b.into_report()],
        voice: voice_report,
        viewer: viewer_stats,
        received_ivf_paths: [path_a, path_b],
        transport_wall_ms,
    })
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use crate::ivf::IvfFrame;

    fn test_cfg() -> PipelineConfig {
        PipelineConfig {
            mode: SourceMode::PreEncoded,
            spec: VideoSpec {
                width: 640,
                height: 360,
                fps: 100,
                mbps: 10,
                gop: 10,
            },
            seconds: 1,
            warmup_seconds: 0,
            reorder_window_ms: 25,
            inject_drop_seq: None,
            share_voice_carrier: false,
            separate_voice_receiver: false,
            shared_viewer: false,
        }
    }

    fn make_packet(seq: u32, is_kf: bool) -> CodecPacket {
        let payload = if is_kf {
            Bytes::from_static(&[0x12, 0x00, 0x0A, 0x02, 0xAA, 0xBB, 0x1A, 0x02, 0x00, 0x01])
        } else {
            Bytes::from_static(&[0x12, 0x00, 0x1A, 0x02, 0x30, 0x02])
        };
        CodecPacket {
            track: 1,
            flags: if is_kf {
                FLAG_KEYFRAME | FLAG_SEQ_HEADER
            } else {
                0
            },
            sequence: seq,
            epoch: 1,
            pts: u64::from(seq),
            send_offset_us: u64::from(seq) * 10_000,
            payload,
        }
    }

    #[test]
    fn reorder_buffer_preserves_decode_order_without_false_loss() -> Result<()> {
        let cfg = test_cfg();
        let start = Instant::now();
        let mut r = TrackReassembler::new(1, cfg, start);
        let mut out = Vec::new();

        // Arrive: 0, 2, 1, 3 within reorder window (5ms apart)
        r.observe(make_packet(0, true), start)?;
        assert!(!r.drain(start, false, &mut out)?);
        r.observe(make_packet(2, false), start + Duration::from_millis(12))?;
        assert!(!r.drain(start + Duration::from_millis(12), false, &mut out)?);
        r.observe(make_packet(1, false), start + Duration::from_millis(18))?;
        assert!(!r.drain(start + Duration::from_millis(18), false, &mut out)?);
        r.observe(make_packet(3, false), start + Duration::from_millis(30))?;
        assert!(!r.drain(start + Duration::from_millis(30), false, &mut out)?);

        let mut cursor = Cursor::new(out);
        let mut pts_list = Vec::new();
        while let Some(f) = IvfFrame::read_next(&mut cursor, 1024)? {
            pts_list.push(f.pts);
        }
        assert_eq!(pts_list, vec![0, 1, 2, 3]);
        let rep = r.into_report();
        assert_eq!(rep.out_of_order_frames, 1);
        assert_eq!(rep.gaps_detected, 0);
        assert_eq!(rep.keyframe_requests_sent, 0);
        assert_eq!(rep.emitted_to_decoder_total, 4);
        assert_eq!(rep.decoder_input_on_time_75ms, 4);
        assert!(rep.decoder_input_latency_max_us.is_some());
        Ok(())
    }

    #[test]
    fn cold_decoder_skips_missing_deltas_only_with_a_usable_keyframe() -> Result<()> {
        let start = Instant::now();
        let mut r = TrackReassembler::new(1, test_cfg(), start);
        let mut output = Vec::new();
        let mut headerless = make_packet(3, true);
        headerless.payload = Bytes::from_static(&[0x1a, 0x02, 0x00, 0x01]);
        headerless.flags = FLAG_KEYFRAME;
        r.observe(headerless, start)?;
        r.observe(make_packet(4, false), start)?;
        r.drain(start, false, &mut output)?;
        assert!(output.is_empty());
        assert_eq!(r.next_decode_seq, 0);
        let now = start + Duration::from_millis(90);
        r.observe(make_packet(7, true), now)?;
        r.drain(now, false, &mut output)?;
        let report = r.into_report();
        assert_eq!(report.first_decoder_input_sequence, Some(7));
        assert_eq!(report.first_decoder_input_after_start_us, Some(90_000));
        assert_eq!(report.discarded_awaiting_keyframe, 2);
        Ok(())
    }

    #[test]
    fn zero_warmup_counts_the_initial_blackout_against_both_deadlines() -> Result<()> {
        let start = Instant::now();
        for warmup_seconds in [0, 1] {
            let cfg = PipelineConfig {
                warmup_seconds,
                ..test_cfg()
            };
            let mut track = TrackReassembler::new(1, cfg, start);
            let mut out = Vec::new();
            for seq in 30..cfg.total_frames() {
                let now = cfg.due(start, seq);
                track.observe(make_packet(seq, seq == 30), now)?;
                track.drain(now, false, &mut out)?;
            }
            let report = track.into_report();
            assert_eq!(report.first_decoder_input_after_start_us, Some(300_000));
            assert_eq!(report.scheduled_frames, 100);
            let (on_time, gap_us) = if warmup_seconds == 0 {
                (70, 300_000)
            } else {
                (100, 10_000)
            };
            assert_eq!(report.on_time_scheduled_75ms, on_time);
            assert_eq!(report.decoder_input_on_time_75ms, on_time);
            assert_eq!(report.max_progress_gap_us, gap_us);
            assert_eq!(report.decoder_input_max_gap_us, gap_us);
            if warmup_seconds == 0 {
                assert_eq!(report.decoder_input_max_gap_start_us, 0);
            }
        }
        Ok(())
    }

    #[test]
    fn retries_a_missing_initial_keyframe_until_decoder_input_recovers() -> Result<()> {
        let start = Instant::now();
        let mut track = TrackReassembler::new(1, test_cfg(), start);
        let mut output = Vec::new();
        for ms in [100, 200] {
            assert!(track.drain(start + Duration::from_millis(ms), false, &mut output)?);
            assert!(!track.drain(start + Duration::from_millis(ms + 1), false, &mut output)?);
        }
        track.observe(make_packet(0, true), start + Duration::from_millis(210))?;
        assert!(!track.drain(start + Duration::from_millis(210), false, &mut output)?);
        assert!(!track.drain(start + Duration::from_millis(310), false, &mut output)?);
        let report = track.into_report();
        assert_eq!(report.emitted_to_decoder_total, 1);
        assert_eq!(report.first_decoder_input_after_start_us, Some(210_000));
        Ok(())
    }

    #[test]
    fn a_keyframe_that_outlasts_the_initial_reorder_window_still_starts_the_decoder() -> Result<()>
    {
        let start = Instant::now();
        let mut track = TrackReassembler::new(1, test_cfg(), start);
        let mut output = Vec::new();
        track.observe(make_packet(1, false), start)?;
        track.drain(start + Duration::from_millis(60), false, &mut output)?;
        assert!(output.is_empty());
        let now = start + Duration::from_millis(80);
        track.observe(make_packet(0, true), now)?;
        track.drain(now, false, &mut output)?;
        assert_eq!(track.gaps_detected, 1);
        assert_eq!(track.next_decode_seq, 2);
        let report = track.into_report();
        assert_eq!(report.first_decoder_input_sequence, Some(0));
        assert_eq!(report.first_decoder_input_after_start_us, Some(80_000));
        assert_eq!(report.decoder_input_on_time_75ms, 0);
        Ok(())
    }

    #[test]
    fn lost_frame_triggers_keyframe_request_and_discards_broken_inter_frames() -> Result<()> {
        let cfg = test_cfg();
        let start = Instant::now();
        let mut r = TrackReassembler::new(1, cfg, start);
        let mut out = Vec::new();

        // Frame 0 (KF) and 1 (inter) arrive cleanly.
        r.observe(make_packet(0, true), start)?;
        r.drain(start, false, &mut out)?;
        r.observe(make_packet(1, false), start + Duration::from_millis(10))?;
        r.drain(start + Duration::from_millis(10), false, &mut out)?;

        // Frame 2 is lost; frames 3 & 4 (inter) arrive.
        r.observe(make_packet(3, false), start + Duration::from_millis(30))?;
        r.observe(make_packet(4, false), start + Duration::from_millis(40))?;
        // Still within 25ms reorder window of frame 3 (arrived at 30ms):
        assert!(!r.drain(start + Duration::from_millis(50), false, &mut out)?);
        // Past 25ms reorder window: gap confirmed, requests keyframe, discards 3 & 4!
        assert!(r.drain(start + Duration::from_millis(60), false, &mut out)?);

        // Recovery keyframe arrives at seq 5, followed by inter seq 6.
        r.observe(make_packet(5, true), start + Duration::from_millis(65))?;
        assert!(!r.drain(start + Duration::from_millis(65), false, &mut out)?);
        r.observe(make_packet(6, false), start + Duration::from_millis(75))?;
        assert!(!r.drain(start + Duration::from_millis(75), false, &mut out)?);

        let mut cursor = Cursor::new(out);
        let mut pts_list = Vec::new();
        while let Some(f) = IvfFrame::read_next(&mut cursor, 1024)? {
            pts_list.push(f.pts);
        }
        // Only clean decodable frames (0, 1, 5, 6) are emitted! Broken 3 & 4 are discarded!
        assert_eq!(pts_list, vec![0, 1, 5, 6]);
        let rep = r.into_report();
        assert_eq!(rep.gaps_detected, 1);
        assert_eq!(rep.keyframe_requests_sent, 1);
        assert_eq!(rep.recovery_events, 1);
        assert_eq!(rep.discarded_awaiting_keyframe, 2);
        assert_eq!(rep.emitted_to_decoder_total, 4);
        assert_eq!(rep.decoder_input_on_time_75ms, 4);
        // Frame 1 emitted at 10ms, recovery keyframe 5 emitted at 65ms => >= 55ms decoder-input gap.
        assert!(rep.decoder_input_max_gap_us >= 55_000);
        Ok(())
    }
}
