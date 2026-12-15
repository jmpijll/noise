use std::{env, net::SocketAddr, path::Path, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use bytes::Bytes;
use noise_relay::{
    identity,
    relay::{Role, join},
};
use quinn::{Connection, Endpoint};
use tokio::time::timeout;

#[cfg(all(windows, feature = "windows-audio", feature = "opus-audio"))]
#[path = "probe/audio.rs"]
mod audio;
#[path = "probe/load.rs"]
mod load;
#[path = "probe/native.rs"]
mod native;
#[path = "probe/offline.rs"]
mod offline;
#[cfg(windows)]
#[path = "probe/timer.rs"]
mod timer;

#[cfg(all(windows, feature = "native-nvidia", feature = "windows-capture"))]
#[path = "probe/watch.rs"]
mod watch;

#[cfg(any(
    test,
    all(windows, feature = "native-nvidia", feature = "windows-capture")
))]
#[path = "probe/watch_native.rs"]
mod watch_native;

#[cfg(all(
    windows,
    feature = "windows-audio",
    feature = "opus-audio",
    feature = "native-nvidia",
    feature = "windows-capture"
))]
#[path = "probe/share_picker.rs"]
mod share_picker;

#[cfg(all(
    windows,
    feature = "windows-audio",
    feature = "opus-audio",
    feature = "native-nvidia",
    feature = "windows-capture"
))]
#[path = "probe/share_native.rs"]
mod share_native;

fn packet(track: u8, sequence: u32) -> Bytes {
    let mut data = vec![track; 1024];
    data[1..5].copy_from_slice(&sequence.to_be_bytes());
    data.into()
}

async fn connect(
    endpoint: &Endpoint,
    address: SocketAddr,
    key: &identity::RoomKey,
    role: Role,
) -> Result<Connection> {
    let connection = endpoint.connect(address, identity::SERVER_NAME)?.await?;
    join(&connection, &role, key).await?;
    Ok(connection)
}

async fn run(endpoint: &Endpoint, address: SocketAddr, key: &identity::RoomKey) -> Result<()> {
    let viewer = connect(endpoint, address, key, Role::Watch(vec![1, 2])).await?;
    let first = connect(endpoint, address, key, Role::Publish(1)).await?;
    let second = connect(endpoint, address, key, Role::Publish(2)).await?;
    for sequence in 0..16 {
        let a = packet(1, sequence);
        let b = packet(2, sequence);
        first.send_datagram(a.clone())?;
        second.send_datagram(b.clone())?;
        let x = viewer.read_datagram().await?;
        let y = viewer.read_datagram().await?;
        ensure!(
            (x == a && y == b) || (x == b && y == a),
            "payload or routing mismatch at pair {sequence}"
        );
    }
    println!(
        "PASS: 2 authenticated publishers, 1 subscriber, 32 distinct 1024-byte datagrams verified."
    );
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    #[cfg(all(
        windows,
        feature = "windows-audio",
        feature = "opus-audio",
        feature = "native-nvidia",
        feature = "windows-capture"
    ))]
    if let [cmd, rest @ ..] = args.as_slice() {
        if cmd == "share-native" {
            return share_native::run(rest).await;
        }
        if cmd == "share-caps" {
            return share_native::caps(rest.len() == 1 && rest[0] == "--webview-adapter");
        }
    }
    if let [cmd, rest @ ..] = args.as_slice()
        && cmd == "watch"
    {
        #[cfg(all(windows, feature = "native-nvidia", feature = "windows-capture"))]
        return watch::run(rest).await;
        #[cfg(not(all(windows, feature = "native-nvidia", feature = "windows-capture")))]
        {
            let _ = rest;
            bail!("native watch requires Windows and the native-nvidia,windows-capture features");
        }
    }
    if let [cmd, rest @ ..] = args.as_slice()
        && cmd == "watch-caps"
    {
        #[cfg(all(windows, feature = "native-nvidia", feature = "windows-capture"))]
        return watch_native::caps(rest).await;
        #[cfg(not(all(windows, feature = "native-nvidia", feature = "windows-capture")))]
        {
            let _ = rest;
            bail!("native watch requires Windows and the native-nvidia,windows-capture features");
        }
    }
    if let [cmd, rest @ ..] = args.as_slice()
        && cmd == "watch-native"
    {
        #[cfg(all(windows, feature = "native-nvidia", feature = "windows-capture"))]
        return watch_native::run(rest).await;
        #[cfg(not(all(windows, feature = "native-nvidia", feature = "windows-capture")))]
        {
            let _ = rest;
            bail!("native watch requires Windows and the native-nvidia,windows-capture features");
        }
    }
    if let [cmd, rest @ ..] = args.as_slice()
        && cmd == "audio"
    {
        #[cfg(all(windows, feature = "windows-audio", feature = "opus-audio"))]
        return audio::run(rest).await;
        #[cfg(not(all(windows, feature = "windows-audio", feature = "opus-audio")))]
        {
            let _ = rest;
            bail!("native audio requires Windows and the windows-audio,opus-audio features");
        }
    }
    if let [cmd, server, destination, user] = args.as_slice()
        && cmd == "sign-in"
    {
        return native::sign_in(
            Path::new(server),
            Path::new(destination),
            user.to_str().context("invalid username")?,
        )
        .await;
    }
    if let [cmd, rest @ ..] = args.as_slice()
        && cmd == "offline"
    {
        return offline::run(rest).await;
    }
    if let [cmd, file, channel, rate, seconds, rest @ ..] = args.as_slice()
        && cmd == "media"
    {
        fn number(s: &std::ffi::OsStr) -> Result<&str> {
            s.to_str().context("invalid number")
        }
        let download = match rest {
            [] => None,
            [channel, id] => Some((
                channel.to_str().context("invalid channel")?.parse()?,
                id.to_str().context("invalid attachment")?,
            )),
            _ => bail!("expected optional text channel and attachment ID"),
        };
        return native::media(
            Path::new(file),
            number(channel)?.parse()?,
            number(rate)?.parse()?,
            number(seconds)?.parse()?,
            download,
        )
        .await;
    }
    if let [cmd, file, name] = args.as_slice()
        && cmd == "join"
    {
        return native::join(
            Path::new(file),
            name.to_str().context("invalid display name")?,
        )
        .await;
    }
    if let [cmd, file, address @ ..] = args.as_slice()
        && cmd == "call"
        && address.len() <= 1
    {
        return native::call(
            Path::new(file),
            address
                .first()
                .map(|s| s.to_str().context("invalid address"))
                .transpose()?,
        )
        .await;
    }
    if let [cmd, file, address @ ..] = args.as_slice()
        && cmd == "session"
        && address.len() <= 1
    {
        return native::session(
            Path::new(file),
            address
                .first()
                .map(|s| s.to_str().context("invalid address"))
                .transpose()?,
        )
        .await;
    }
    if let [cmd, pin, addr] = args.as_slice()
        && cmd == "rpc"
    {
        let pin = pin.to_str().context("invalid fingerprint")?;
        let digest = noise_relay::invite::parse_pin(pin)?;
        let addr: SocketAddr = addr.to_str().context("invalid address")?.parse()?;
        let bytes = noise_relay::product::read_request(std::io::stdin().lock())?;
        let endpoint =
            noise_relay::transport::client(addr, identity::pinned_client_config(digest)?)?;
        let conn = timeout(
            Duration::from_secs(5),
            endpoint.connect(addr, identity::SERVER_NAME)?,
        )
        .await??;
        let reply = noise_relay::product::request(&conn, &bytes).await?;
        let value: serde_json::Value = serde_json::from_slice(&reply)?;
        println!("{value}");
        endpoint.close(0u8.into(), b"request complete");
        ensure!(value["ok"] == true, "request denied");
        return Ok(());
    }
    let [client_dir, server, options @ ..] = args.as_slice() else {
        bail!(
            "usage: noise-probe <client-credential-dir> <server-ip:port> [load|frames <25|50|100> <seconds>]"
        );
    };
    let client_dir = Path::new(client_dir);
    let server: SocketAddr = server.to_str().context("invalid server address")?.parse()?;
    let config = identity::client_config(client_dir)?;
    let endpoint = noise_relay::transport::client(server, config.clone())?;
    let key = identity::room_key(client_dir)?;
    let result = match options {
        [] => timeout(Duration::from_secs(10), run(&endpoint, server, &key)).await,
        [mode, rate, duration] if mode == "load" || mode == "frames" => {
            let mbps = rate.to_str().context("invalid bitrate")?.parse()?;
            let seconds = duration.to_str().context("invalid duration")?.parse()?;
            ensure!(
                matches!(mbps, 25 | 50 | 100),
                "expected 25, 50 or 100 Mbps per track"
            );
            ensure!(
                (1..=120).contains(&seconds),
                "duration must be 1 through 120 seconds"
            );
            timeout(
                Duration::from_secs(u64::from(seconds) + 20),
                load::run(
                    &endpoint,
                    config,
                    server,
                    load::Access::Calibration(&key),
                    mbps,
                    seconds,
                    mode == "frames",
                ),
            )
            .await
        }
        _ => bail!("expected: load|frames <25|50|100> <seconds>"),
    };
    endpoint.close(0u8.into(), b"probe complete");
    endpoint.wait_idle().await;
    result.context("probe timed out waiting for the relay or a datagram")?
}
