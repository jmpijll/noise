use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::Path,
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;

use super::Product;
use crate::{accounts, identity, rtc, transport};

mod address;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Signal {
    channel: i64,
    sdp: String,
    tracks: Vec<rtc::TrackMap>,
    video_target_kbps: Option<u32>,
    voice_id: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn bind(
    web: Option<&crate::web::WebConfig>,
    native_listener: SocketAddr,
    directory: &Path,
    video_budget_kbps: Option<u32>,
    probes: Arc<crate::health::ProbeTokens>,
    egress: &'static crate::health::EgressMeter,
    stream_metrics: &'static crate::health::StreamMetrics,
    observer: Option<rtc::Observer>,
    listen_override: Option<SocketAddr>,
    uncapped_request: bool,
) -> Result<(Option<Arc<rtc::Gateway>>, Option<address::Lookup>)> {
    let listen = match listen_override {
        Some(addr) => Some(addr.to_string().into()),
        None => std::env::var_os("NOISE_RTC_ADDR"),
    };
    let advertised = std::env::var_os("NOISE_RTC_PUBLIC_ADDR").filter(|s| !s.is_empty());
    let Some(listen) = listen else {
        ensure!(
            advertised.is_none(),
            "NOISE_RTC_PUBLIC_ADDR requires NOISE_RTC_ADDR"
        );
        return Ok((None, None));
    };
    let web = web.context("NOISE_RTC_ADDR requires an enabled web listener for signaling")?;
    let listen: SocketAddr = listen
        .to_str()
        .context("invalid NOISE_RTC_ADDR")?
        .parse()
        .context("invalid NOISE_RTC_ADDR")?;
    let (mut public, lookup) = address::configure(
        listen,
        crate::web::public_https_origin(&web.allowed_origins),
        advertised.as_deref(),
        std::env::var_os("NOISE_RTC_PORT").as_deref(),
    )?;
    if let Some(source) = &lookup {
        public = source.resolve(public).await.unwrap_or(public);
        if public.ip().is_unspecified() {
            source.warn();
        }
    }
    let checked = std::time::Instant::now();
    let mut addr = native_listener;
    if addr.ip().is_unspecified() {
        addr.set_ip(match addr.ip() {
            IpAddr::V4(_) => Ipv4Addr::LOCALHOST.into(),
            IpAddr::V6(_) => Ipv6Addr::LOCALHOST.into(),
        });
    }
    let upstream = rtc::Upstream {
        endpoint: transport::NativeTransport::Udp.client(
            addr,
            identity::pinned_client_config_for(
                identity::fingerprint(&directory.join("client"))?,
                transport::NativeTransport::Udp,
            )?,
        )?,
        addr,
        server_name: identity::SERVER_NAME.to_owned(),
    };
    let mut config = rtc::RtcConfig::new(listen, public);
    config.max_sessions = max_connections(std::env::var_os("NOISE_RTC_MAX_CONNECTIONS").as_deref())?;
    config.video_budget_kbps = video_budget_kbps;
    config.probes = Some(probes);
    config.egress = Some(egress);
    config.metrics = Some(stream_metrics);
    config.observer = observer;
    config.uncapped_request = uncapped_request;
    let gateway = rtc::Gateway::bind(config, upstream).await?;
    if lookup.is_some() {
        gateway.dns_answer(public, checked);
    }
    Ok((Some(Arc::new(gateway)), lookup))
}

/// `NOISE_RTC_MAX_CONNECTIONS`: a whole number from 1 to
/// [`rtc::MAX_SESSIONS_LIMIT`], or unset or empty for
/// [`rtc::DEFAULT_MAX_SESSIONS`].
fn max_connections(value: Option<&std::ffi::OsStr>) -> Result<usize> {
    let Some(value) = value.filter(|v| !v.is_empty()) else {
        return Ok(rtc::DEFAULT_MAX_SESSIONS);
    };
    let n: usize = value
        .to_str()
        .and_then(|v| v.trim().parse().ok())
        .context("invalid NOISE_RTC_MAX_CONNECTIONS: expected a positive whole number")?;
    ensure!(
        (1..=rtc::MAX_SESSIONS_LIMIT).contains(&n),
        "NOISE_RTC_MAX_CONNECTIONS must be between 1 and {}",
        rtc::MAX_SESSIONS_LIMIT
    );
    Ok(n)
}

/// Per-room relay leg ceiling derived from `NOISE_RTC_MAX_CONNECTIONS`.
///
/// Keeps the home-server default of [`crate::relay::DEFAULT_MAX_PEERS`] (64)
/// when WebRTC is off or at/below default, and scales with a 25% margin when
/// raised so multi-leg browser publish sessions plus native peers in one room
/// never hit the relay ceiling before the configured RTC session cap.
pub(super) fn room_max_peers(rtc_max_sessions: Option<usize>) -> usize {
    match rtc_max_sessions {
        Some(n) if n > crate::relay::DEFAULT_MAX_PEERS => n.saturating_add(n / 4),
        _ => crate::relay::DEFAULT_MAX_PEERS,
    }
}

/// `(pending, active)` QUIC admission limits for the loopback `browser_endpoint`.
///
/// At default `NOISE_RTC_MAX_CONNECTIONS=64` this stays `(16, 128)`. Raising
/// `NOISE_RTC_MAX_CONNECTIONS` scales both so 32+ peer rooms (which can open
/// 1–2 loopback legs per browser session and join in bursts) are not capped by
/// the loopback acceptor.
pub(super) fn browser_accept_limits(rtc_max_sessions: usize) -> (usize, usize) {
    let pending = (rtc_max_sessions / 4).clamp(16, 128);
    let active = rtc_max_sessions.saturating_mul(2).max(128);
    (pending, active)
}

fn check_track(t: &rtc::TrackMap) -> Result<()> {
    if t.direction == rtc::Direction::Publish {
        ensure!(
            !super::soundboard::reserved_track(t.track)
                && t.audio_source != Some(rtc::AudioSource::Soundboard),
            accounts::Denied::Forbidden
        );
    }
    Ok(())
}

pub(super) async fn answer(
    product: &Product,
    gateway: Option<&rtc::Gateway>,
    session: Option<String>,
    signal: Signal,
) -> Result<Value> {
    let gateway = gateway.context("browser media disabled")?;
    let session = session.ok_or(accounts::Denied::Unauthenticated)?;
    let token = session.clone();
    let channel = signal.channel;
    let mut required_voice_perms = accounts::PERM_CONNECT_VOICE;
    for t in &signal.tracks {
        check_track(t)?;
        if t.direction != rtc::Direction::Publish {
            continue;
        }
        match (t.kind, t.audio_source) {
            (rtc::Kind::Video, _) | (rtc::Kind::Audio, Some(rtc::AudioSource::Game { .. })) => {
                required_voice_perms |= accounts::PERM_STREAM;
            }
            (rtc::Kind::Audio, _) => {
                required_voice_perms |= accounts::PERM_SPEAK;
            }
        }
    }
    let member_id = product
        .with_read_db(move |db| {
            let member = accounts::authenticate(db, &token)?;
            accounts::require_voice_permission(db, member, channel, required_voice_perms)?;
            Ok(member)
        })
        .await?;
    {
        let peers = product.live.lock().unwrap();
        for target in signal
            .tracks
            .iter()
            .filter(|t| t.direction == rtc::Direction::Watch)
        {
            if let Some(peer) = peers.values().find(|p| {
                p.channel == channel
                    && p.track.is_some_and(|(track, _)| track == target.track)
                    && p.connection.close_reason().is_none()
            }) {
                let codec = target.selected_codec().name();
                ensure!(peer.codec == Some(codec), "unsupported browser codec");
            }
        }
    }
    let watch_video_kbps = {
        let bw = product.bandwidth.lock().unwrap();
        let mut total = 0u32;
        let mut any = false;
        for target in signal
            .tracks
            .iter()
            .filter(|t| t.direction == rtc::Direction::Watch && t.kind == rtc::Kind::Video)
        {
            if let Some(kbps) = bw.requested(channel, target.track) {
                total = total.saturating_add(kbps);
                any = true;
            }
        }
        any.then_some(total)
    };
    // Each native join rechecks access. Changes after admission close the
    // member's upstream connections and terminate the browser session.
    let answer = gateway
        .answer_with_voice(rtc::Offer {
            session,
            member_id: Some(member_id),
            channel,
            sdp: signal.sdp,
            tracks: signal.tracks,
            video_target_kbps: signal.video_target_kbps,
            watch_video_kbps,
        }, signal.voice_id.as_deref())
        .await?;
    Ok(serde_json::to_value(answer)?)
}

#[cfg(test)]
mod tests {
    use super::{browser_accept_limits, max_connections, room_max_peers};
    use crate::rtc::{DEFAULT_MAX_SESSIONS, MAX_SESSIONS_LIMIT, RtcConfig};
    use std::ffi::OsStr;

    #[test]
    fn clip_tracks_are_receive_only_for_browsers() {
        use crate::rtc::{AudioSource, Direction, Kind, TrackMap};
        let mut track = TrackMap {
            mid: "0".into(),
            track: 240,
            generation: None,
            direction: Direction::Watch,
            kind: Kind::Audio,
            codec: None,
            audio_source: None,
        };
        assert!(super::check_track(&track).is_ok());
        track.direction = Direction::Publish;
        assert!(super::check_track(&track).is_err());
        track.kind = Kind::Video;
        assert!(super::check_track(&track).is_err());
        track.kind = Kind::Audio;
        track.track = 239;
        assert!(super::check_track(&track).is_ok());
        track.audio_source = Some(AudioSource::Soundboard);
        assert!(super::check_track(&track).is_err());
    }

    #[test]
    fn unset_or_empty_uses_the_default() {
        assert_eq!(max_connections(None).unwrap(), DEFAULT_MAX_SESSIONS);
        assert_eq!(max_connections(Some(OsStr::new(""))).unwrap(), DEFAULT_MAX_SESSIONS);
        let addr = "127.0.0.1:1".parse().unwrap();
        assert_eq!(RtcConfig::new(addr, addr).max_sessions, DEFAULT_MAX_SESSIONS);
    }

    #[test]
    fn a_positive_number_overrides_it() {
        assert_eq!(max_connections(Some(OsStr::new("64"))).unwrap(), 64);
        assert_eq!(max_connections(Some(OsStr::new(" 300 "))).unwrap(), 300);
        let top = MAX_SESSIONS_LIMIT.to_string();
        assert_eq!(max_connections(Some(OsStr::new(&top))).unwrap(), MAX_SESSIONS_LIMIT);
    }

    #[test]
    fn zero_or_garbage_is_rejected() {
        let over = (MAX_SESSIONS_LIMIT + 1).to_string();
        let huge = usize::MAX.to_string();
        for bad in ["0", "-1", "lots", "1.5", over.as_str(), huge.as_str()] {
            let error = max_connections(Some(OsStr::new(bad))).unwrap_err();
            assert!(format!("{error:#}").contains("NOISE_RTC_MAX_CONNECTIONS"), "{bad}: {error:#}");
        }
    }

    /// The old cap of 16 ran out with four browsers, two of them live and
    /// everyone watching. Per person: microphone, microphone receiver, one
    /// shared soundboard receiver, one per watched stream, one stream-audio
    /// receiver; plus one per sharer.
    #[test]
    fn the_default_fits_a_game_night() {
        let (people, live) = (10, 2);
        let per_person = 3 + live + 1;
        assert!(people * per_person + live <= DEFAULT_MAX_SESSIONS);
    }

    #[test]
    fn room_and_browser_accept_ceilings_follow_rtc_max_connections() {
        // Defaults remain safe for a home server.
        assert_eq!(room_max_peers(None), 64);
        assert_eq!(room_max_peers(Some(64)), 64);
        assert_eq!(browser_accept_limits(64), (16, 128));

        // Raising NOISE_RTC_MAX_CONNECTIONS=256 accommodates 32+ peer video rooms.
        assert_eq!(room_max_peers(Some(256)), 320);
        assert_eq!(browser_accept_limits(256), (64, 512));

        // Upper limit scales cleanly without overflow.
        assert_eq!(room_max_peers(Some(MAX_SESSIONS_LIMIT)), 1280);
        assert_eq!(browser_accept_limits(MAX_SESSIONS_LIMIT), (128, 2048));
    }
}
