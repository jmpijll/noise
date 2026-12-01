use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::Path,
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;

use super::{Product, access};
use crate::{accounts, identity, rtc, transport};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Signal {
    channel: i64,
    sdp: String,
    tracks: Vec<rtc::TrackMap>,
    video_target_kbps: Option<u32>,
}

pub(super) async fn bind(
    web_enabled: bool,
    native_listener: SocketAddr,
    directory: &Path,
    video_budget_kbps: Option<u32>,
) -> Result<Option<Arc<rtc::Gateway>>> {
    let listen = std::env::var_os("NOISE_RTC_ADDR");
    let advertised = std::env::var_os("NOISE_RTC_PUBLIC_ADDR");
    let Some(listen) = listen else {
        ensure!(
            advertised.is_none(),
            "NOISE_RTC_PUBLIC_ADDR requires NOISE_RTC_ADDR"
        );
        return Ok(None);
    };
    ensure!(
        web_enabled,
        "NOISE_RTC_ADDR requires an enabled web listener for signaling"
    );
    let listen: SocketAddr = listen
        .to_str()
        .context("invalid NOISE_RTC_ADDR")?
        .parse()
        .context("invalid NOISE_RTC_ADDR")?;
    let public = match advertised {
        Some(value) => value
            .to_str()
            .context("invalid NOISE_RTC_PUBLIC_ADDR")?
            .parse()
            .context("invalid NOISE_RTC_PUBLIC_ADDR")?,
        None => listen,
    };
    ensure!(
        listen.port() != 0
            && !public.ip().is_unspecified()
            && !public.ip().is_multicast()
            && public.port() != 0
            && public.is_ipv4() == listen.is_ipv4(),
        "configure a concrete NOISE_RTC_PUBLIC_ADDR and nonzero ports of the same address family"
    );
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
    config.video_budget_kbps = video_budget_kbps;
    let gateway = rtc::Gateway::bind(config, upstream).await?;
    Ok(Some(Arc::new(gateway)))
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
    product
        .with_db(move |db| access(db, &token, channel))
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
    // Each native join rechecks access. Changes after admission close the
    // member's upstream connections and terminate the browser session.
    let answer = gateway
        .answer(rtc::Offer {
            session,
            channel,
            sdp: signal.sdp,
            tracks: signal.tracks,
            video_target_kbps: signal.video_target_kbps,
        })
        .await?;
    Ok(serde_json::to_value(answer)?)
}
