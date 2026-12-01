//! Advertise synthetic video tracks for the hidden Windows UI check.
use std::{io::Write, path::Path, time::Duration};

use anyhow::{Context, Result};
use noise_relay::client::{
    Login,
    publish::{Av1Publisher, VideoColor, VideoFormat},
};

#[tokio::main]
async fn main() -> Result<()> {
    let path = std::env::args_os()
        .nth(1)
        .context("missing membership file")?;
    let login = Login::load(Path::new(&path))?;
    let channel = std::env::args()
        .nth(2)
        .context("missing channel")?
        .parse()?;
    let format = VideoFormat {
        width: 320,
        height: 180,
        fps: 30,
        color: VideoColor::Sdr,
    };
    let mut tracks = Vec::new();
    for id in 21..=23 {
        tracks.push(Av1Publisher::join(&login, channel, id, format, true).await?);
    }
    println!("ready");
    std::io::stdout().flush()?;
    let stop = tokio::task::spawn_blocking(|| std::io::stdin().read_line(&mut String::new()));
    tokio::time::timeout(Duration::from_secs(30), stop).await???;
    for track in tracks {
        track.endpoint.close(0u8.into(), b"fixture complete");
        track.endpoint.wait_idle().await;
    }
    Ok(())
}
