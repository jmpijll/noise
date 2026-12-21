use std::{
    collections::HashSet,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use quinn::{Connection, Endpoint};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    sync::{Mutex, watch},
    task::JoinHandle,
    time::Instant,
};

use super::{Live, Product, access, access_with_perms};
use crate::{accounts, identity, rendition, transport};

pub(super) use crate::client::publish::{VideoColor as Color, VideoFormat as Format};

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    channel: i64,
    source: u8,
    height: u16,
    fps: u16,
    kbps: u32,
}

impl Request {
    fn output_for(self, input: Format) -> Result<Format> {
        ensure!(
            (72..=input.height).contains(&self.height)
                && self.height.is_multiple_of(2)
                && (1..=input.fps).contains(&self.fps)
                && (100..=50_000).contains(&self.kbps),
            accounts::Denied::InvalidInput("rendition")
        );
        let width = ((u32::from(input.width) * u32::from(self.height) / u32::from(input.height))
            & !1) as u16;
        ensure!(width >= 128, accounts::Denied::InvalidInput("rendition"));
        Ok(Format {
            width,
            height: self.height,
            fps: self.fps,
            color: Color::Sdr,
        })
    }
}

fn geometry(input: Format, output: Format, revision: u64) -> rendition::Geometry {
    rendition::Geometry {
        input: (input.width, input.height),
        output: (output.width, output.height),
        revision,
    }
}

#[derive(Clone, Copy)]
enum Status {
    Starting,
    Ready,
    Idle,
    Failed(Instant),
}

struct Job {
    spec: Request,
    source_id: usize,
    track: u8,
    geometry: watch::Sender<rendition::Geometry>,
    ready: watch::Receiver<Option<rendition::Geometry>>,
    status: watch::Receiver<Status>,
    task: JoinHandle<()>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(super) struct Service {
    ffmpeg: PathBuf,
    detection: std::sync::Mutex<Detection>,
    upstream: LocalHost,
    jobs: Arc<Mutex<Vec<Job>>>,
}

type DetectionResult = Option<Result<rendition::Backend, (Instant, String)>>;

struct Detection {
    result: watch::Receiver<DetectionResult>,
    task: JoinHandle<()>,
}

impl Detection {
    fn start(ffmpeg: PathBuf) -> Self {
        let (tx, result) = watch::channel(None);
        let task = tokio::spawn(async move {
            let started = Instant::now();
            let detected = rendition::probe(ffmpeg)
                .await
                .map_err(|e| (Instant::now(), format!("{e:#}")));
            eprintln!(
                "rendition_backend_available={} detection_ms={}",
                detected.is_ok(),
                started.elapsed().as_millis()
            );
            match &detected {
                Ok(backend) => eprintln!(
                    "rendition_gpu_decode={} rendition_gpu_scale={}",
                    backend.gpu_decode, backend.gpu_scale
                ),
                Err((_, error)) => eprintln!("rendition detection failed: {error}"),
            }
            tx.send_replace(Some(detected));
        });
        Self { result, task }
    }

    fn subscribe(&mut self, ffmpeg: &Path) -> watch::Receiver<DetectionResult> {
        let retry = match self.result.borrow().as_ref() {
            Some(Err((at, _))) => at.elapsed() >= Duration::from_secs(30),
            None => self.task.is_finished(),
            Some(Ok(_)) => false,
        };
        if retry {
            *self = Self::start(ffmpeg.to_owned());
        }
        self.result.clone()
    }
}

impl Drop for Detection {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Clone)]
struct LocalHost {
    endpoint: Endpoint,
    operator_addr: SocketAddr,
}

impl Service {
    /// `ffmpeg` (tests) replaces `NOISE_RENDITION_FFMPEG`.
    pub(super) fn from_env(
        operator_addr: SocketAddr,
        directory: &Path,
        ffmpeg: Option<PathBuf>,
    ) -> Result<Option<Self>> {
        let Some(binary) = ffmpeg
            .map(std::ffi::OsString::from)
            .or_else(|| std::env::var_os("NOISE_RENDITION_FFMPEG"))
        else {
            return Ok(None);
        };
        let ffmpeg = PathBuf::from(binary);
        ensure!(
            ffmpeg.is_absolute() && ffmpeg.is_file(),
            "NOISE_RENDITION_FFMPEG requires the absolute path to FFmpeg"
        );
        let loopback = transport::NativeTransport::Udp;
        let endpoint = loopback.client(
            operator_addr,
            identity::pinned_client_config_for(
                identity::fingerprint(&directory.join("client"))?,
                loopback,
            )?,
        )?;
        // Hosts opt into GPU renditions explicitly. Detect once while the host
        // starts accepting members, so its first viewer can reuse the result.
        Ok(Some(Self {
            detection: std::sync::Mutex::new(Detection::start(ffmpeg.clone())),
            ffmpeg,
            upstream: LocalHost {
                endpoint,
                operator_addr,
            },
            jobs: Arc::default(),
        }))
    }

    pub(super) async fn shutdown(&self) {
        self.upstream
            .endpoint
            .close(5u8.into(), b"server stopping");
        let detection_task = {
            let guard = self
                .detection
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.task.abort();
            guard.task.abort_handle()
        };
        detection_task.abort();
        let drained: Vec<Job> = {
            let mut jobs = self.jobs.lock().await;
            std::mem::take(&mut *jobs)
        };
        for job in &drained {
            job.task.abort();
        }
        // Dropping each `Job` aborts its task; await completion with a short
        // bound so no rendition task outlives `serve_until`.
        let _ = tokio::time::timeout(Duration::from_millis(500), async move {
            for mut job in drained {
                let _ = (&mut job.task).await;
            }
        })
        .await;
    }
}

impl LocalHost {
    async fn join(&self, source: &Live, key: &str, input: u8, role: Value) -> Result<Connection> {
        let conn = tokio::time::timeout(
            Duration::from_secs(3),
            self.endpoint
                .connect(self.operator_addr, identity::SERVER_NAME)?,
        )
        .await??;
        let body = json!({"session":source.session,"request":{"area":"media","command":{
            "channel":source.channel,"role":role,"worker":{"operator":key,"source":input,
            "generation":source.generation,"input_size":source.format.map(|f|[f.width,f.height])}}}});
        let reply = super::request(&conn, &serde_json::to_vec(&body)?).await?;
        let reply: Value = serde_json::from_slice(&reply)?;
        ensure!(reply["ok"] == true, "rendition join failed");
        Ok(conn)
    }
}

/// The rendition admission path holds the jobs lock while joining its local
/// publisher. Always acquire it before `read_jobs` and the product `changes`
/// lock (global lock order: `renditions.jobs -> read_jobs -> changes -> live`).
pub(super) async fn update_source_format(
    product: &Arc<Product>,
    session: Option<String>,
    channel: i64,
    source: crate::client::playback::Publication,
    format: Format,
) -> Result<Value> {
    let session = session.ok_or(accounts::Denied::Unauthenticated)?;
    format.check()?;
    ensure!(
        format.width.is_multiple_of(2) && format.height.is_multiple_of(2),
        accounts::Denied::InvalidInput("format")
    );
    let mut jobs = match product.renditions.as_ref() {
        Some(service) => Some(service.jobs.clone().lock_owned().await),
        None => None,
    };
    let prod = product.clone();
    product
        .with_read_db(move |db| {
            let _changes = prod.lock_changes();
            access(db, &session, channel)?;
            let mut peers = prod.live.lock().unwrap();
            let publisher = peers
                .values_mut()
                .find(|p| {
                    p.channel == channel
                        && p.track == Some((source.track, "video"))
                        && p.generation == source.generation
                        && p.connection.close_reason().is_none()
                })
                .ok_or(accounts::Denied::InvalidInput("source_unavailable"))?;
            ensure!(
                publisher.session == session
                    && matches!(publisher.codec, Some("av1" | "h264" | "h265"))
                    && publisher.rendition_of.is_none(),
                accounts::Denied::Forbidden
            );
            let previous = publisher
                .format
                .ok_or(accounts::Denied::InvalidInput("format"))?;
            // The colour is fixed for the publication; the geometry and the
            // frame rate may change (a quality change while live, rc.3 F-01).
            ensure!(
                previous.color == format.color,
                accounts::Denied::InvalidInput("format")
            );
            if previous != format {
                let id = publisher.connection.stable_id();
                publisher.format = Some(format);
                let mut retained = HashSet::new();
                if let Some(jobs) = jobs.as_mut() {
                    jobs.retain(|job| {
                        if job.source_id != id {
                            return true;
                        }
                        let Ok(output) = job.spec.output_for(format) else {
                            return false;
                        };
                        let Some(worker) = peers.values_mut().find(|p| {
                            p.source_registration == Some(id)
                                && p.track == Some((job.track, "video"))
                                && p.connection.close_reason().is_none()
                        }) else {
                            return false;
                        };
                        let revision = job.geometry.borrow().revision.wrapping_add(1);
                        if job
                            .geometry
                            .send(geometry(format, output, revision))
                            .is_err()
                        {
                            return false;
                        }
                        worker.format = Some(output);
                        retained.insert(worker.connection.stable_id());
                        true
                    });
                }
                for worker in peers.values().filter(|p| {
                    p.source_registration == Some(id)
                        && p.rendition_of == Some(source.track)
                        && p.track.is_some()
                        && !retained.contains(&p.connection.stable_id())
                }) {
                    worker
                        .connection
                        .close(0u8.into(), b"rendition tier unavailable after resize");
                }
                drop(peers);
                // Streaming v1: the root's and its retained renditions'
                // advertised geometry changed on the same generation.
                if prod.streaming.is_some()
                    && let Some(preview) = &prod.preview
                {
                    preview.streaming_changed(channel);
                    prod.emit(super::ServerEvent::Presence { channel_id: channel });
                }
            }
            Ok(json!({"source":source,"format":format}))
        })
        .await
}

pub(super) async fn request(
    product: &Product,
    token: Option<String>,
    spec: Request,
) -> Result<Value> {
    let token = token.ok_or(accounts::Denied::Unauthenticated)?;
    product
        .with_read_db(move |db| {
            access_with_perms(db, &token, spec.channel, accounts::PERM_CONNECT_VOICE)
        })
        .await?;
    let service = product.renditions.as_ref().context("renditions disabled")?;
    let mut jobs = service.jobs.lock().await;
    if product.requests.is_stopping() {
        return Err(anyhow::anyhow!("server stopping"));
    }
    let (source, occupied) = {
        let peers = product.live.lock().unwrap();
        let active = peers
            .values()
            .filter(|p| p.channel == spec.channel && p.connection.close_reason().is_none());
        let source = active
            .clone()
            .find(|p| p.track == Some((spec.source, "video")) && p.rendition_of.is_none())
            .cloned()
            .ok_or(accounts::Denied::NotFound)?;
        (
            source,
            // Tracks in use, and the audio lanes roots reserve (streaming
            // v1): a rendition takes neither.
            peers
                .values()
                .filter(|p| p.channel == spec.channel)
                .flat_map(|p| p.track.map(|(id, _)| id).into_iter().chain(p.audio_lane))
                .collect::<HashSet<_>>(),
        )
    };
    let input = source.format.context("unsupported rendition source")?;
    ensure!(
        source.codec == Some("av1") && input.color == Color::Sdr,
        "unsupported rendition source"
    );
    let output = spec.output_for(input)?;
    let source_id = source.connection.stable_id();
    jobs.retain(|job| match *job.status.borrow() {
        Status::Failed(at) => at.elapsed() < Duration::from_secs(5),
        Status::Idle => false,
        _ => !job.task.is_finished(),
    });
    if let Some(job) = jobs
        .iter()
        .find(|job| job.spec == spec && job.source_id == source_id)
    {
        let status = match *job.status.borrow() {
            Status::Ready if *job.ready.borrow() == Some(*job.geometry.borrow()) => "ready",
            Status::Starting | Status::Ready => "starting",
            _ => anyhow::bail!("rendition unavailable"),
        };
        return Ok(json!({"status":status,"track":job.track,"source":spec.source,"format":output}));
    }
    ensure!(jobs.len() < 2, "server busy");
    let track = (0..=u8::MAX)
        .rev()
        .find(|id| {
            !super::soundboard::reserved_track(*id)
                && !occupied.contains(id)
                && !jobs
                    .iter()
                    .any(|job| job.spec.channel == spec.channel && job.track == *id)
        })
        .context("server busy")?;
    let room = product.room(spec.channel);
    let watch_role = json!({"kind":"watch","tracks":[spec.source]});
    let publish_role = json!({"kind":"video","track":track,"codec":"av1","format":output});
    let upstream = service.upstream.clone();
    let key = product.admin_key.clone();
    let publisher = upstream
        .join(&source, &key, spec.source, publish_role)
        .await?;
    if product.requests.is_stopping() {
        publisher.close(5u8.into(), b"server stopping");
        return Err(anyhow::anyhow!("server stopping"));
    }
    let (status_tx, status_rx) = watch::channel(Status::Starting);
    let (geometry_tx, mut geometry_rx) = watch::channel(geometry(input, output, 0));
    let (output_tx, output_rx) = watch::channel(None);
    let mut backend = service.detection.lock().unwrap().subscribe(&service.ffmpeg);
    let task = tokio::spawn(async move {
        let (ready_tx, mut ready_rx) = tokio::sync::oneshot::channel();
        let conversion = async {
            let detected = backend
                .wait_for(Option::is_some)
                .await?
                .as_ref()
                .expect("waited for detection")
                .clone()
                .map_err(|(_, message)| anyhow::Error::msg(message))?;
            // Subscribe after the cold driver probe so the relay requests a
            // fresh source keyframe when the decoder is ready to consume it.
            let subscriber = loop {
                let current = *geometry_rx.borrow_and_update();
                let mut authorized = source.clone();
                authorized.format = Some(Format {
                    width: current.input.0,
                    height: current.input.1,
                    ..input
                });
                match upstream
                    .join(&authorized, &key, spec.source, watch_role.clone())
                    .await
                {
                    Err(_) if geometry_rx.has_changed()? => continue,
                    result => break result?,
                }
            };
            let config = rendition::Config {
                backend: detected,
                source: rendition::Source {
                    track: spec.source,
                    width: input.width,
                    height: input.height,
                    fps: input.fps.into(),
                },
                output: rendition::Output {
                    track,
                    width: output.width,
                    height: output.height,
                    fps: output.fps.into(),
                    kbps: spec.kbps,
                },
            };
            rendition::run_inner(
                config,
                subscriber,
                publisher.clone(),
                Some(ready_tx),
                Some(rendition::Resize {
                    geometry: geometry_rx,
                    ready: output_tx,
                }),
            )
            .await
        };
        tokio::pin!(conversion);
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        let started = Instant::now();
        let mut last_viewer = started;
        let mut starting = true;
        let status = loop {
            tokio::select! {
                _ = source.connection.closed() => break Status::Idle,
                result = &mut conversion => {
                    if let Err(error) = result {
                        eprintln!("video rendition on track {track} stopped: {error:#}");
                        break Status::Failed(Instant::now());
                    }
                    break Status::Idle;
                },
                ready = &mut ready_rx, if starting => {
                    starting = false;
                    if ready.is_ok() {
                        last_viewer = Instant::now();
                        status_tx.send_replace(Status::Ready);
                    }
                },
                _ = tick.tick() => {
                    if starting {
                        if started.elapsed() >= Duration::from_secs(90) { break Status::Failed(Instant::now()); }
                        continue;
                    }
                    if room.has_video_viewer(track) { last_viewer = Instant::now(); }
                    else if last_viewer.elapsed() >= Duration::from_secs(15) { break Status::Idle; }
                },
            }
        };
        publisher.close(0u8.into(), b"rendition ended");
        status_tx.send_replace(status);
    });
    jobs.push(Job {
        spec,
        source_id,
        track,
        geometry: geometry_tx,
        ready: output_rx,
        status: status_rx,
        task,
    });
    Ok(json!({"status":"starting","track":track,"source":spec.source,"format":output}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requested_tier_keeps_its_height_and_checks_the_new_source_aspect_ratio() {
        let spec = Request {
            channel: 2,
            source: 21,
            height: 144,
            fps: 15,
            kbps: 1500,
        };
        let input = Format {
            width: 320,
            height: 180,
            fps: 30,
            color: Color::Sdr,
        };
        let output = |w, h| {
            spec.output_for(Format {
                width: w,
                height: h,
                ..input
            })
            .map(|f| (f.width, f.height, f.fps))
        };
        assert_eq!(output(320, 180).unwrap(), (256, 144, 15));
        assert_eq!(output(256, 192).unwrap(), (192, 144, 15));
        assert!(output(320, 120).is_err());
        assert!(output(100, 240).is_err());
    }

    #[tokio::test]
    async fn failed_detection_retries_once_after_backoff() {
        let scratch = tempfile::tempdir().unwrap();
        let missing = scratch.path().join("missing-ffmpeg");
        let failed = |at| Some(Err((at, String::from("GPU unavailable"))));
        let (tx, result) = watch::channel(failed(Instant::now()));
        let mut detection = Detection {
            result,
            task: tokio::spawn(async {}),
        };
        let original = detection.result.clone();
        assert!(original.same_channel(&detection.subscribe(&missing)));
        tx.send_replace(failed(Instant::now() - Duration::from_secs(31)));
        let mut retry = detection.subscribe(&missing);
        assert!(!original.same_channel(&retry));
        assert!(retry.same_channel(&detection.subscribe(&missing)));
        assert!(
            retry
                .wait_for(Option::is_some)
                .await
                .unwrap()
                .as_ref()
                .unwrap()
                .is_err()
        );
        assert!(retry.same_channel(&detection.subscribe(&missing)));
    }
}
