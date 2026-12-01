//! Receive-only native encoded video, including video forwarded from a browser.
use crate::{
    av1::{
        self,
        order::{Gate, Unit},
    },
    client::{
        self, Login,
        publish::{VideoColor, VideoFormat, member_request},
    },
    control, frame, invite,
    rtc::media,
};
use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use serde_json::json;
use std::{collections::VecDeque, time::Duration};
use tokio::{
    task::JoinSet,
    time::{Instant, Interval, MissedTickBehavior},
};

pub struct NativeVideoReceiver {
    pub codec: media::Codec,
    pub declared_format: Option<VideoFormat>,
    color: VideoColor,
    size: (u32, u32),
    stream: Stream,
}

struct Stream {
    _endpoint: quinn::Endpoint,
    connection: quinn::Connection,
    track: u8,
    reads: JoinSet<Result<Bytes, quinn::ReadToEndError>>,
    requests: JoinSet<Result<()>>,
    ready: VecDeque<Unit>,
    gate: Gate,
    timer: Interval,
    next_request: Instant,
}

impl NativeVideoReceiver {
    /// Open one authenticated receiving connection for a video track. No microphone or
    /// capture device is opened. A second tile can use another independent receiver.
    pub async fn watch(login: &Login, channel: i64, track: u8) -> Result<Self> {
        Self::open(login, channel, track, false, None).await
    }

    pub async fn watch_publication(
        login: &Login,
        channel: i64,
        publication: super::Publication,
    ) -> Result<Self> {
        Self::open(login, channel, publication.track, false, Some(publication)).await
    }

    async fn open(
        login: &Login,
        channel: i64,
        track: u8,
        require_declared_av1: bool,
        publication: Option<super::Publication>,
    ) -> Result<Self> {
        let mode = login.transport.with_env_override()?;
        let pin = invite::parse_pin(&login.pin)?;
        let (endpoint, connection) = client::connect_with(&login.address, pin, mode).await?;
        let mut role = json!({"kind":"watch","tracks":[track],"until_publisher_ends":true});
        if let Some(selected) = publication {
            role["publications"] = json!([selected]);
        }
        let joined = member_request(
            &connection,
            &login.session,
            "media",
            json!({"channel":channel,"role":role}),
        )
        .await?;
        let info = joined["tracks"]
            .as_array()
            .and_then(|list| list.iter().find(|it| it["track"] == track))
            .context("video track unavailable")?;
        ensure!(info["kind"] == "video", "selected track is not video");
        if let Some(selected) = publication {
            ensure!(
                info["generation"].as_u64() == Some(selected.generation),
                "selected stream has ended or the host could not confirm its identity"
            );
        }
        let codec: media::Codec = serde_json::from_value(info["codec"].clone())?;
        ensure!(
            matches!(codec, media::Codec::Vp8 | media::Codec::Av1),
            "unsupported native video codec"
        );
        let declared_format: Option<VideoFormat> = serde_json::from_value(info["format"].clone())?;
        if require_declared_av1 {
            ensure!(
                codec == media::Codec::Av1 && declared_format.is_some(),
                "track has no declared AV1 format"
            );
        }
        let mut timer = tokio::time::interval(Duration::from_millis(10));
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut stream = Stream {
            _endpoint: endpoint,
            connection,
            track,
            reads: JoinSet::new(),
            requests: JoinSet::new(),
            ready: VecDeque::new(),
            gate: Gate::default(),
            timer,
            next_request: Instant::now() + Duration::from_millis(100),
        };
        let (size, color) = match declared_format {
            Some(format) => {
                format.check()?;
                ensure!(
                    codec != media::Codec::Vp8 || format.color != VideoColor::Hdr,
                    "VP8 cannot carry the declared HDR format"
                );
                (
                    (u32::from(format.width), u32::from(format.height)),
                    format.color,
                )
            }
            None => {
                // Legacy WebRTC joins often advertise only a codec. Keep the
                // first independent picture for the consumer after inspecting it.
                let first = tokio::time::timeout(Duration::from_secs(4), stream.next_unit(codec))
                    .await
                    .context("timed out waiting for the first independent video picture")??;
                let metadata = bitstream_format(codec, &first.payload)?;
                stream.ready.push_front(first);
                metadata
            }
        };
        Ok(Self {
            codec,
            declared_format,
            size,
            color,
            stream,
        })
    }

    pub fn color(&self) -> VideoColor {
        self.color
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    pub fn reset_decoder(&mut self) {
        self.stream.reset_decoder();
    }

    pub async fn next_unit(&mut self) -> Result<Unit> {
        self.stream.next_unit(self.codec).await
    }
}

impl Stream {
    /// The downstream decoder lost its reference picture, for example after a full
    /// decoder queue. The next returned unit will be an independently decodable keyframe.
    pub fn reset_decoder(&mut self) {
        self.ready.clear();
        self.gate.reset();
    }

    /// Return an ordered decodable unit. Safe to cancel between polls. A reset frame
    /// stream is treated as loss; terminating the member connection ends this watch.
    async fn next_unit(&mut self, codec: media::Codec) -> Result<Unit> {
        loop {
            if let Some(reason) = self.connection.close_reason() {
                return Err(reason.into());
            }
            if let Some(unit) = self.ready.pop_front() {
                return Ok(unit);
            }
            tokio::select! {
                reason = self.connection.closed() => return Err(reason.into()),
                incoming = self.connection.accept_uni(), if self.reads.len() < 16 => {
                    let mut stream = incoming?;
                    self.reads.spawn(async move {
                        stream.read_to_end(frame::MAX_FRAME).await.map(Bytes::from)
                    });
                }
                Some(completed) = self.reads.join_next() => match completed? {
                    Ok(data) => {
                        let packet = media::decode(data)?;
                        ensure!(packet.track == self.track && packet.codec == codec,
                            "unexpected media on the selected track");
                        let unit = if codec == media::Codec::Av1 { checked_av1_unit(packet)? } else { checked_vp8_unit(packet)? };
                        self.ready.extend(self.gate.push(unit, Instant::now()));
                    }
                    Err(quinn::ReadToEndError::Read(quinn::ReadError::Reset(_))) => (),
                    Err(e) => return Err(e.into()),
                },
                Some(sent) = self.requests.join_next() => sent??,
                _ = self.timer.tick() => {
                    let now = Instant::now();
                    self.gate.expire(now);
                    if !self.gate.synced() && now >= self.next_request && self.requests.is_empty() {
                        let connection = self.connection.clone();
                        let track = self.track;
                        self.requests.spawn(async move {
                            control::request_keyframe(&connection, track).await
                        });
                        self.next_request = now + Duration::from_millis(100);
                    }
                }
            }
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.connection.close(0u8.into(), b"watch ended");
    }
}

/// Compatibility API for AV1 publishers with a declared stream format.
pub struct Av1Receiver {
    pub format: VideoFormat,
    inner: NativeVideoReceiver,
}

impl Av1Receiver {
    pub async fn watch(login: &Login, channel: i64, track: u8) -> Result<Self> {
        let inner = NativeVideoReceiver::open(login, channel, track, true, None).await?;
        Ok(Self {
            format: inner
                .declared_format
                .context("AV1 publisher did not declare its format")?,
            inner,
        })
    }
    pub async fn next_unit(&mut self) -> Result<Unit> {
        self.inner.next_unit().await
    }
    pub fn reset_decoder(&mut self) {
        self.inner.reset_decoder();
    }
    #[cfg(all(windows, feature = "native-nvidia", feature = "windows-capture"))]
    pub async fn present(
        self,
        tap: crate::native_video::decoder::SurfaceTap,
        stop: tokio::sync::watch::Receiver<bool>,
    ) -> Result<u64> {
        self.inner.present(tap, stop).await
    }
}

/// Width and height are explicit in the VP8 keyframe's uncompressed header.
fn vp8_dimensions(data: &[u8]) -> Result<(u32, u32)> {
    ensure!(
        data.len() >= 10 && media::vp8_is_keyframe(data) && data[3..6] == [0x9d, 0x01, 0x2a],
        "invalid VP8 keyframe header"
    );
    let dimension =
        |offset: usize| u32::from(u16::from_le_bytes([data[offset], data[offset + 1]]) & 0x3fff);
    let size = (dimension(6), dimension(8));
    ensure!(
        (2..=3840).contains(&size.0) && (2..=2160).contains(&size.1),
        "unsupported VP8 frame dimensions {}x{}",
        size.0,
        size.1
    );
    Ok(size)
}

fn checked_vp8_unit(packet: media::Media) -> Result<Unit> {
    let data = &packet.payload;
    ensure!(
        data.len() >= 3 && (data[0] >> 1) & 7 <= 3,
        "invalid VP8 frame tag"
    );
    let keyframe = media::vp8_is_keyframe(data);
    ensure!(
        packet.keyframe == keyframe,
        "native keyframe flag disagrees with VP8 bitstream"
    );
    let start = if keyframe {
        vp8_dimensions(data)?;
        10
    } else {
        3
    };
    let partition = (u32::from_le_bytes([data[0], data[1], data[2], 0]) >> 5) as usize;
    ensure!(
        partition != 0 && start + partition <= data.len(),
        "invalid VP8 first partition"
    );
    Ok(Unit {
        sequence: packet.sequence,
        keyframe,
        rtp_time: packet.rtp_time,
        payload: packet.payload,
    })
}

fn bitstream_format(codec: media::Codec, payload: &[u8]) -> Result<((u32, u32), VideoColor)> {
    if codec == media::Codec::Vp8 {
        return Ok((vp8_dimensions(payload)?, VideoColor::Sdr));
    }
    let header = av1::SequenceHeader::find(payload).context("missing AV1 sequence header")??;
    ensure!(
        header.profile == 0 && !header.mono_chrome && header.subsampling_x && header.subsampling_y,
        "unsupported AV1 chroma format"
    );
    let color = match (
        header.bit_depth,
        header.color_primaries,
        header.transfer_characteristics,
        header.matrix_coefficients,
        header.full_range,
    ) {
        (10, 9, 16, 9, false) => VideoColor::Hdr,
        (8, 1 | 2, 1 | 2 | 6 | 13, 1 | 2, false) => VideoColor::Unspecified,
        _ => anyhow::bail!("unsupported AV1 bit depth or colour format"),
    };
    let size = (header.max_width, header.max_height);
    ensure!(
        (2..=3840).contains(&size.0) && (2..=2160).contains(&size.1),
        "unsupported AV1 sequence dimensions"
    );
    Ok((size, color))
}

#[cfg(any(
    test,
    all(windows, feature = "native-nvidia", feature = "windows-capture")
))]
fn presentation_input_size(
    codec: media::Codec,
    payload: &[u8],
    expected: VideoColor,
) -> Result<(u32, u32)> {
    let (size, color) = bitstream_format(codec, payload)?;
    ensure!(
        (color == VideoColor::Hdr) == (expected == VideoColor::Hdr),
        "new keyframe colour conflicts with the publication's output"
    );
    ensure!(
        size.0.is_multiple_of(2) && size.1.is_multiple_of(2),
        "NV12/P016 presentation requires even dimensions"
    );
    Ok(size)
}

/// Check a codec-framed native packet before giving it to the decoder's reorder gate.
pub fn checked_av1_unit(packet: media::Media) -> Result<Unit> {
    ensure!(packet.codec == media::Codec::Av1, "expected an AV1 frame");
    let info = av1::analyze_av1_temporal_unit(&packet.payload);
    ensure!(
        packet.keyframe == info.is_keyframe,
        "native keyframe flag disagrees with AV1 bitstream"
    );
    Ok(Unit {
        sequence: packet.sequence,
        keyframe: packet.keyframe && info.has_sequence_header,
        rtp_time: packet.rtp_time,
        payload: packet.payload,
    })
}

#[cfg(all(windows, feature = "native-nvidia", feature = "windows-capture"))]
impl NativeVideoReceiver {
    /// Decode onto one tile until its source ends, the viewer disconnects, or the
    /// application stops the watch. Normal source departure returns the decoded count.
    pub async fn present(
        self,
        tap: crate::native_video::decoder::SurfaceTap,
        stop: tokio::sync::watch::Receiver<bool>,
    ) -> Result<u64> {
        self.present_with_size(tap, stop, |_| {}).await
    }

    /// Notify the embedding client when decoded frames first confirm a new coded size.
    pub async fn present_with_size(
        mut self,
        tap: crate::native_video::decoder::SurfaceTap,
        mut stop: tokio::sync::watch::Receiver<bool>,
        on_size: impl Fn((u32, u32)) + Send + 'static,
    ) -> Result<u64> {
        use crate::client::publish::VideoColor;
        use crate::native_video::decoder::{Device, HdrOutput, PresentationColor};
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        struct Cancel(Arc<AtomicBool>);
        impl Drop for Cancel {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        if *stop.borrow() || stop.has_changed().is_err() {
            return Ok(0);
        }
        let coded = self.size();
        let codec = self.codec;
        let src_color = self.color();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Unit>(8);
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel = Cancel(cancelled.clone());
        let mut decode = tokio::task::spawn_blocking(move || -> Result<u64> {
            let device = Device::prepare()?;
            let mut decoder = match (src_color, tap.color()) {
                (VideoColor::Hdr, PresentationColor::Pq2020) => {
                    device.open_hdr_presented(coded, HdrOutput::Pq, tap)?
                }
                (VideoColor::Hdr, PresentationColor::PqToSdr709) => {
                    device.open_hdr_presented(coded, HdrOutput::Sdr, tap)?
                }
                (VideoColor::Sdr | VideoColor::Unspecified, PresentationColor::Sdr709) => {
                    if codec == media::Codec::Vp8 {
                        device.open_vp8_presented(coded, tap)?
                    } else {
                        device.open_presented(coded, tap, false)?
                    }
                }
                _ => anyhow::bail!(
                    "selected source and presentation output require different colour modes"
                ),
            };
            let mut pictures = 0;
            let mut input_size = coded;
            let mut reported_size = None;
            while let Some(unit) = rx.blocking_recv() {
                if cancelled.load(Ordering::Acquire) {
                    break;
                }
                if unit.keyframe {
                    // Every independent AV1 sequence independently confirms its
                    // signal class before the driver can change or allocate surfaces.
                    let size = presentation_input_size(codec, &unit.payload, src_color)?;
                    if size != input_size {
                        decoder = decoder.resize_presentation(size)?;
                        input_size = size;
                    }
                }
                let decoded = decoder.decode(&unit.payload, i64::from(unit.rtp_time))?;
                if !decoded.is_empty() && reported_size != Some(input_size) {
                    on_size(input_size);
                    reported_size = Some(input_size);
                }
                pictures += decoded.len() as u64;
            }
            Ok(pictures)
        });
        let result: Result<()> = loop {
            tokio::select! {
                _ = stop.wait_for(|value| *value) => break Ok(()),
                worker = &mut decode => return worker?,
                received = self.next_unit() => match received {
                    Err(err) => {
                        if matches!(err.downcast_ref::<quinn::ConnectionError>(),
                            Some(quinn::ConnectionError::ApplicationClosed(close))
                            if close.error_code == 0u8.into() && close.reason == b"source ended"[..]) {
                            break Ok(());
                        }
                        break Err(err);
                    }
                    Ok(unit) => match tx.try_send(unit) {
                        Ok(()) => {},
                        Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => self.reset_decoder(),
                        Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => break Ok(()),
                    }
                }
            }
        };
        drop(cancel);
        drop(tx);
        drop(self);
        let decoded = tokio::time::timeout(Duration::from_secs(3), decode)
            .await
            .context("timed out closing the video decoder")???;
        result?;
        Ok(decoded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_frame_metadata_can_be_read_without_an_announced_format() -> Result<()> {
        let (_, color) = bitstream_format(
            media::Codec::Vp8,
            &include_bytes!("../../native_video/decoder/vp8.ivf")[44..],
        )?;
        assert!(color == VideoColor::Sdr);
        let (size, color) = bitstream_format(
            media::Codec::Av1,
            &include_bytes!("../../rendition/probe.ivf")[44..],
        )?;
        assert_eq!(size, (320, 180));
        assert!(color == VideoColor::Unspecified);
        Ok(())
    }

    #[test]
    fn changed_av1_sequence_must_preserve_tile_signal_and_have_readable_geometry() -> Result<()> {
        let pq = &include_bytes!("../../native_video/decoder/resize/pq-256x192.ivf")[44..];
        let sdr = &include_bytes!("../../native_video/decoder/resize/sdr-256x192.ivf")[44..];
        assert_eq!(
            presentation_input_size(media::Codec::Av1, pq, VideoColor::Hdr)?,
            (256, 192)
        );
        assert_eq!(
            presentation_input_size(media::Codec::Av1, sdr, VideoColor::Sdr)?,
            (256, 192)
        );
        assert!(presentation_input_size(media::Codec::Av1, pq, VideoColor::Sdr).is_err());
        assert!(presentation_input_size(media::Codec::Av1, sdr, VideoColor::Hdr).is_err());
        assert!(presentation_input_size(media::Codec::Av1, &pq[..5], VideoColor::Hdr).is_err());
        Ok(())
    }

    #[test]
    fn vp8_rejects_inconsistent_flags_and_truncated_keyframes() -> Result<()> {
        let ivf = include_bytes!("../../native_video/decoder/vp8.ivf");
        let len = u32::from_le_bytes(ivf[32..36].try_into()?) as usize;
        let key = &ivf[44..44 + len];
        let packet = |flag: bool, bytes: &[u8]| -> Result<_> {
            checked_vp8_unit(media::decode(media::encode_video(
                21, 4, 6000, flag, bytes,
            )?)?)
        };
        assert!(packet(true, key)?.keyframe);
        assert!(packet(false, key).is_err());
        assert!(packet(true, &key[..10]).is_err());
        let mut incorrect = key.to_owned();
        incorrect[3] = 0;
        assert!(packet(true, &incorrect).is_err());
        incorrect.copy_from_slice(key);
        incorrect[6..8].fill(0);
        assert!(packet(true, &incorrect).is_err());
        Ok(())
    }
}
