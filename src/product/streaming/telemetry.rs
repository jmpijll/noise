//! Short-lived, self-reported video diagnostics for the owner's health view.
//! Samples never drive the allocator. No payloads or client-supplied strings.
use super::{State, access, forbidden, invalid};
use crate::product::Product;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
};

const RETENTION_MS: i64 = 5 * 60 * 1000;
const MAX_SAMPLES: usize = 240;
// Report admission must survive eviction from the much smaller display ring.
// Only retain a timestamp and ordinal per (connection, publication, track).
type LegKey = (u64, u64, u8);
const MAX_LEGS: usize = 4096;
const REPORT_INTERVAL_MS: i64 = 3000;

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Path {
    Browser,
    Nvenc,
    Viewer,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum BrowserReason {
    Pending,
    HelperMissing,
    ProbeFailed,
    BridgeOutdated,
    CheckFailed,
    Compatibility,
    Disabled,
    NativeRetry,
    UnsupportedCodec,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum StateCode {
    Cpu,
    Bandwidth,
    None,
    Other,
    Active,
    Hidden,
    Paused,
    Stalled,
    Waiting,
    Startup,
    Static,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Metric {
    Width,
    Height,
    Fps,
    Kbps,
    CaptureWidth,
    CaptureHeight,
    CaptureFps,
    CompositorFps,
    RequestedFps,
    RequestedKbps,
    GrantKbps,
    TargetKbps,
    AvailableKbps,
    ViewerKbps,
    UplinkKbps,
    ScalePct,
    EncodeUs,
    DecodeUs,
    RttMs,
    LossBp,
    MaxLossBp,
    JitterMs,
    BufferMs,
    BufferTargetMs,
    BufferMinMs,
    PacketDelayMs,
    MaxPacketDelayMs,
    H264Qp,
    Dropped,
    PlaybackDropped,
    PlaybackTotal,
    Freezes,
    FreezeMs,
    FrameAgeMs,
    PresentationAgeMs,
    Keyframes,
    Plis,
    Nacks,
    RtxPackets,
    PlayoutMs,
    MinFps,
    MaxFrameAgeMs,
    MaxCallbackGapMs,
    GameJitterMs,
    GameBufferMs,
    GameConcealedMs,
    GameLost,
}

impl Metric {
    fn limit(self) -> u32 {
        match self {
            Self::Fps
            | Self::CaptureFps
            | Self::CompositorFps
            | Self::RequestedFps
            | Self::MinFps => 1000,
            Self::Width | Self::Height | Self::CaptureWidth | Self::CaptureHeight => 16384,
            Self::LossBp | Self::MaxLossBp => 10000,
            Self::H264Qp => 51,
            Self::GameJitterMs | Self::GameBufferMs | Self::GameConcealedMs | Self::GameLost => 10_000,
            _ => 100_000_000,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Sample {
    path: Path,
    /// Opaque host-issued handle for disambiguating overlapping watches.
    /// The owner sees only the short-lived history ordinal.
    #[serde(skip_serializing)]
    watch_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    browser_reason: Option<BrowserReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    state: Option<StateCode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hardware: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pipeline: Option<crate::share_bridge::NativePipeline>,
    metrics: BTreeMap<Metric, u32>,
}

#[derive(Clone, Serialize)]
pub(crate) struct Entry {
    at_ms: i64,
    track: u8,
    generation: u64,
    codec: &'static str,
    // Derived from the admitted watch, never supplied by a reporting client.
    #[serde(skip_serializing_if = "Option::is_none")]
    viewer_transport: Option<&'static str>,
    // Transport IDs are internal. Expose a short-lived ordinal only.
    #[serde(skip)]
    peer: u64,
    leg: u64,
    #[serde(flatten)]
    sample: Sample,
}

#[derive(Default)]
pub(super) struct History {
    entries: VecDeque<Entry>,
    legs: BTreeMap<LegKey, (i64, u64)>,
    ages: BTreeSet<(i64, LegKey)>,
    serial: u64,
}

impl History {
    fn expire(&mut self, now: i64) {
        while self
            .entries
            .front()
            .is_some_and(|e| now.saturating_sub(e.at_ms) >= RETENTION_MS)
        {
            self.entries.pop_front();
        }
        while let Some(&(time, key)) = self.ages.first() {
            if now.saturating_sub(time) < RETENTION_MS {
                break;
            }
            self.ages.pop_first();
            self.legs.remove(&key);
        }
    }

    fn record(&mut self, mut entry: Entry) {
        self.expire(entry.at_ms);
        let key = (entry.peer, entry.generation, entry.track);
        if let Some(&(time, leg)) = self.legs.get(&key) {
            if entry.at_ms.saturating_sub(time) < REPORT_INTERVAL_MS {
                return;
            }
            self.ages.remove(&(time, key));
            entry.leg = leg;
        } else {
            if self.legs.len() == MAX_LEGS {
                let &(time, oldest) = self.ages.first().unwrap();
                // Never evict a still-throttled leg to admit a new one.
                if entry.at_ms.saturating_sub(time) < REPORT_INTERVAL_MS {
                    return;
                }
                self.ages.pop_first();
                self.legs.remove(&oldest);
            }
            self.serial = self.serial.wrapping_add(1);
            entry.leg = self.serial;
        }
        self.legs.insert(key, (entry.at_ms, entry.leg));
        self.ages.insert((entry.at_ms, key));
        if self.entries.len() >= MAX_SAMPLES {
            self.entries.pop_front();
        }
        self.entries.push_back(entry);
    }
}

impl State {
    // Drop retained samples even if everyone has left and the owner never
    // opens Health. Reads and writes still enforce the exact TTL themselves.
    pub(crate) fn expire_quality(&self, now: i64) {
        self.samples.lock().unwrap().expire(now);
    }

    pub(crate) fn recent_quality(&self, now: i64, wall_ms: i64) -> Vec<Entry> {
        let mut history = self.samples.lock().unwrap();
        history.expire(now);
        // The presence clock is process-relative. Convert only on export so
        // wall-clock corrections cannot change expiry or reporting cadence.
        history
            .entries
            .iter()
            .cloned()
            .map(|mut entry| {
                // A report may win the lock after the reader sampled now.
                entry.at_ms = wall_ms.saturating_sub(now.saturating_sub(entry.at_ms).max(0));
                entry
            })
            .collect()
    }

    pub(super) async fn report_quality(
        self: &Arc<Self>,
        product: &Arc<Product>,
        session: String,
        channel: i64,
        track: u8,
        generation: u64,
        sample: Sample,
    ) -> Result<Value> {
        let prod = product.clone();
        let state = self.clone();
        product
            .with_read_db(move |db| {
                access(db, &session, channel)?;
                match (
                    sample.metrics.get(&Metric::PlaybackTotal),
                    sample.metrics.get(&Metric::PlaybackDropped),
                ) {
                    (None, None) => {}
                    (Some(&total), Some(&dropped))
                        if sample.path == Path::Viewer && total > 0 && dropped <= total => {}
                    _ => return Err(invalid()),
                }
                // Reserve the existing overview envelope. A native report
                // uses 13 common counters plus a fixed, numeric breakdown.
                if sample.metrics.is_empty()
                    || sample.pipeline.is_some_and(|p| {
                        sample.path != Path::Nvenc || sample.metrics.len() > 16
                            || p.span_ms == 0 || p.late > p.delivered
                            || p.peak.is_some_and(|peak| {
                                [peak.rate_us, peak.input_us, peak.submit_us, peak.output_us]
                                    .into_iter().map(u64::from).sum::<u64>() > u64::from(peak.total_us)
                            })
                    })
                    || (sample.path != Path::Viewer
                        && [
                            Metric::MaxCallbackGapMs,
                            Metric::GameJitterMs,
                            Metric::GameBufferMs,
                            Metric::GameConcealedMs,
                            Metric::GameLost,
                        ].iter().any(|metric| sample.metrics.contains_key(metric)))
                    || (sample.path != Path::Browser && sample.browser_reason.is_some())
                    || (sample.path != Path::Browser
                        && (sample.metrics.contains_key(&Metric::MaxPacketDelayMs)
                            || sample.metrics.contains_key(&Metric::MaxLossBp)
                            || sample.metrics.contains_key(&Metric::H264Qp)))
                    || [
                        (Metric::PacketDelayMs, Metric::MaxPacketDelayMs),
                        (Metric::LossBp, Metric::MaxLossBp),
                        (Metric::FrameAgeMs, Metric::MaxFrameAgeMs),
                        (Metric::MinFps, Metric::Fps),
                    ].iter().any(|(low, high)| {
                        matches!((sample.metrics.get(low), sample.metrics.get(high)),
                            (Some(a), Some(b)) if a > b)
                    })
                    || (sample.path != Path::Viewer && sample.watch_id.is_some())
                    || sample
                        .metrics
                        .iter()
                        .any(|(metric, value)| *value > metric.limit())
                {
                    return Err(invalid());
                }
                let (peer, codec, viewer_transport) = {
                    let live = prod.live.lock().unwrap();
                    let (&publisher_id, publisher) = live
                        .iter()
                        .find(|(_, p)| {
                            p.channel == channel
                                && p.track == Some((track, "video"))
                                && p.generation == generation
                                && p.connection.close_reason().is_none()
                        })
                        .ok_or_else(forbidden)?;
                    let (id, transport) = match sample.path {
                        Path::Viewer => {
                            let mut matching = live.values().filter(|p| {
                                p.channel == channel
                                    && p.session == session
                                    && sample.watch_id.is_none_or(|id| p.reporting_id == id)
                                    && !p.worker
                                    && p.receiving
                                    && p.watching.contains(&track)
                                    && (p.watched_registrations.is_empty()
                                        || p.watched_registrations.contains(&publisher_id))
                                    && p.connection.close_reason().is_none()
                            });
                            let watch = matching.next().ok_or_else(forbidden)?;
                            // Legacy clients can report only unambiguous watches.
                            if matching.next().is_some() {
                                return Err(forbidden());
                            }
                            let gateway = prod.health.is_gateway_leg(watch.connection.remote_address());
                            (watch.reporting_id, Some(if gateway { "webrtc" } else { "native" }))
                        }
                        Path::Nvenc | Path::Browser
                            if publisher.session == session && !publisher.worker =>
                        {
                            (publisher.reporting_id, None)
                        }
                        _ => return Err(forbidden()),
                    };
                    (id, publisher.codec.unwrap_or("unknown"), transport)
                };
                if sample.metrics.contains_key(&Metric::H264Qp) && codec != "h264" {
                    return Err(invalid());
                }
                state.samples.lock().unwrap().record(Entry {
                    at_ms: prod.now_ms(),
                    track,
                    generation,
                    codec,
                    viewer_transport,
                    peer,
                    leg: 0,
                    sample,
                });
                Ok(json!({}))
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(at_ms: i64, peer: usize) -> Entry {
        Entry {
            at_ms,
            peer: peer as u64,
            leg: 0,
            track: 12,
            generation: 1,
            codec: "h264",
            viewer_transport: None,
            sample: serde_json::from_value(json!({
                "path":"browser","browser_reason":"probe_failed","state":"cpu",
                "metrics":{"fps":0,"min_fps":0,"capture_fps":60,"encode_us":24555}
            }))
            .unwrap(),
        }
    }

    #[test]
    fn history_expires_and_limits_reports_per_connection() {
        let mut h = History::default();
        h.record(entry(0, 7));
        h.record(entry(2999, 7));
        h.record(entry(3000, 7));
        h.record(entry(3001, 8));
        assert_eq!(h.entries.len(), 3);
        assert_eq!(h.entries[0].leg, h.entries[1].leg);
        assert_ne!(h.entries[1].leg, h.entries[2].leg);
        h.expire(RETENTION_MS);
        assert_eq!(h.entries.len(), 2);
        h.expire(RETENTION_MS + 3001);
        assert!(h.entries.is_empty());
        for id in 0..MAX_SAMPLES + 3 {
            h.record(entry(400_000, id));
        }
        assert_eq!(h.entries.len(), MAX_SAMPLES);
        assert_eq!(h.entries[0].peer, 3);
        let visible = serde_json::to_value(&h.entries[0]).unwrap();
        assert!(visible.get("peer").is_none());
        assert_eq!(visible["metrics"]["fps"], 0);
    }

    #[test]
    fn throttle_and_ordinals_survive_history_churn_and_distinguish_tracks() {
        let mut h = History::default();
        h.record(entry(0, 0));
        let first = h.entries[0].leg;
        let mut second = entry(0, 0);
        second.track += 1;
        h.record(second);
        assert_ne!(h.entries[1].leg, first);
        for id in 1..MAX_SAMPLES {
            h.record(entry(0, id));
        }
        h.record(entry(1, 0));
        assert_eq!(h.entries.back().unwrap().peer, (MAX_SAMPLES - 1) as u64);
        h.record(entry(3000, 0));
        assert_eq!(h.entries.back().unwrap().leg, first);
        for id in MAX_SAMPLES..MAX_LEGS + MAX_SAMPLES + 5 {
            h.record(entry(3001, id));
        }
        assert_eq!(h.legs.len(), MAX_LEGS);
        assert_eq!(h.ages.len(), MAX_LEGS);
        let serial = h.serial;
        h.record(entry(3002, MAX_LEGS + MAX_SAMPLES + 6));
        assert_eq!(h.serial, serial);
        h.expire(RETENTION_MS + 3002);
        assert!(h.legs.is_empty() && h.ages.is_empty() && h.entries.is_empty());
    }

    #[test]
    fn idle_quality_sweep_expires_entries_without_an_owner_read() {
        let state = State::new();
        let mut history = state.samples.lock().unwrap();
        history.record(entry(1, 7));
        history.record(entry(2, 8));
        drop(history);
        state.expire_quality(RETENTION_MS + 1);
        assert_eq!(state.samples.lock().unwrap().entries.len(), 1);
        state.expire_quality(RETENTION_MS + 2);
        assert!(state.samples.lock().unwrap().entries.is_empty());
    }

    #[test]
    fn concurrent_read_does_not_evict_a_just_arrived_sample() {
        let state = State::new();
        state.samples.lock().unwrap().record(entry(2500, 7));
        let current = state.recent_quality(2499, 100_000);
        assert_eq!(current[0].at_ms, 100_000);
        assert_eq!(state.recent_quality(3500, 101_000)[0].at_ms, 100_000);
    }

    #[test]
    fn full_client_and_relay_history_fit_the_owner_overview_envelope() {
        use crate::product::{MAX_REQUEST, MAX_RESPONSE, response_bytes};

        let state = State::new();
        let mut history = state.samples.lock().unwrap();
        // Even a report with all accepted metrics at their limits must
        // leave room for the rest of the owner's overview.
        use Metric::*;
        let metrics = [
            Width,
            Height,
            Fps,
            Kbps,
            CaptureWidth,
            CaptureHeight,
            CaptureFps,
            CompositorFps,
            RequestedFps,
            RequestedKbps,
            GrantKbps,
            TargetKbps,
            AvailableKbps,
            ViewerKbps,
            UplinkKbps,
            ScalePct,
            EncodeUs,
            DecodeUs,
            RttMs,
            LossBp,
            MaxLossBp,
            JitterMs,
            BufferMs,
            BufferTargetMs,
            BufferMinMs,
            PacketDelayMs,
            MaxPacketDelayMs,
            H264Qp,
            Dropped,
            PlaybackDropped,
            PlaybackTotal,
            Freezes,
            FreezeMs,
            FrameAgeMs,
            PresentationAgeMs,
            Keyframes,
            Plis,
            Nacks,
            RtxPackets,
            PlayoutMs,
            MinFps,
            MaxFrameAgeMs,
            MaxCallbackGapMs,
            GameJitterMs,
            GameBufferMs,
            GameConcealedMs,
            GameLost,
        ];
        let sample = Sample {
            path: Path::Browser,
            browser_reason: Some(BrowserReason::UnsupportedCodec),
            state: Some(StateCode::Bandwidth),
            hardware: Some(false),
            pipeline: None,
            watch_id: None,
            metrics: metrics
                .into_iter()
                .map(|metric| (metric, metric.limit()))
                .collect(),
        };
        // Even the longest 16 metric names plus the native extension
        // must fit within the all-metrics report used for this bound.
        let mut native = sample.clone();
        native.path = Path::Nvenc;
        native.browser_reason = None;
        let mut fields: Vec<_> = native.metrics.into_iter().collect();
        fields.sort_by_cached_key(|pair| std::cmp::Reverse(serde_json::to_vec(pair).unwrap().len()));
        native.metrics = fields.into_iter().take(16).collect();
        let mut pipeline = serde_json::to_value(crate::share_bridge::NativePipeline {
            peak: Some(Default::default()), ..Default::default()
        }).unwrap();
        for value in pipeline.as_object_mut().unwrap().values_mut() {
            if let Some(peak) = value.as_object_mut() {
                for stage in peak.values_mut() { *stage = json!(u32::MAX); }
            } else {
                *value = json!(u32::MAX);
            }
        }
        pipeline["minimized"] = json!(false);
        native.pipeline = Some(serde_json::from_value(pipeline).unwrap());
        assert!(serde_json::to_vec(&native).unwrap().len() <= serde_json::to_vec(&sample).unwrap().len());
        for i in 0..MAX_SAMPLES + 6 {
            let mut item = entry(5000 * (i / 6) as i64, i % 6);
            item.generation = 4_000_000_000_000_001;
            item.sample = sample.clone();
            history.record(item);
        }
        drop(history);
        let recent = state.recent_quality(210_000, 1_790_000_000_000);
        assert_eq!(recent.len(), MAX_SAMPLES);
        let relay = crate::health::StreamMetrics::default();
        for i in 0..256 {
            relay.sample(crate::health::WatchSample {
                at_ms: 1_790_000_000_000 + i,
                leg: u64::MAX - i,
                track: u8::MAX,
                viewer_kbps: Some(u32::MAX),
                queue_ms: u64::MAX,
                peak_queue_ms: u64::MAX,
                queued_frames: usize::MAX,
                shedding: false,
                discarded: u64::MAX,
                write_failures: u64::MAX,
                keyframe_requests: u64::MAX,
                last_keyframe_bytes: usize::MAX,
            });
        }
        let overview = json!({"video":{"client_samples":recent,"watch_samples":relay.recent(1_790_000_000_256)}});
        let size = serde_json::to_vec(&overview).unwrap().len();
        eprintln!("full synthetic history {size} bytes");
        assert!(size > MAX_REQUEST);
        assert!(size + MAX_REQUEST <= MAX_RESPONSE);
        let req = br#"{"request":{"area":"health","command":{"op":"overview"}}}"#;
        let serialized = response_bytes(Ok(overview.clone()), req);
        assert!(serialized.len() <= MAX_RESPONSE);
        let reply: Value = serde_json::from_slice(&serialized).unwrap();
        assert_eq!(reply["ok"], true, "{}", reply["error"]);
        assert_eq!(reply["result"], overview);
        let other = br#"{"request":{"area":"health","command":{"op":"other"}}}"#;
        let refused: Value = serde_json::from_slice(&response_bytes(Ok(overview), other)).unwrap();
        assert_eq!(refused["ok"], false);
    }

    #[test]
    fn sample_rejects_arbitrary_strings_or_extra_fields() {
        for v in [
            json!({"path":"browser","title":"private","metrics":{"fps":30}}),
            json!({"path":"viewer","metrics":{"window_id":13}}),
            json!({"path":"browser","browser_reason":"private","metrics":{"fps":30}}),
            json!({"path":"viewer","metrics":{"fps":"unknown"}}),
        ] {
            assert!(serde_json::from_value::<Sample>(v).is_err());
        }
    }
}
