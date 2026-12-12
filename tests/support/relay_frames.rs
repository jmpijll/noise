//! Frame readers shared by the relay integration targets.
use std::collections::HashSet;

use anyhow::{Result, ensure};
use bytes::Bytes;
use noise_relay::frame;
use quinn::Connection;
use tokio::task::JoinSet;

pub async fn recv_frames(conn: &Connection, count: usize) -> Result<HashSet<Bytes>> {
    let mut reads = JoinSet::new();
    let mut received = HashSet::with_capacity(count);
    let mut accepted = 0usize;
    while received.len() < count {
        tokio::select! {
            stream = conn.accept_uni(), if accepted < count => {
                let mut stream = stream?;
                accepted += 1;
                reads.spawn(async move {
                    stream.read_to_end(frame::MAX_FRAME).await.map(Bytes::from)
                });
            }
            Some(result) = reads.join_next(), if !reads.is_empty() => {
                let frame = result??;
                ensure!(received.insert(frame), "duplicate frame received");
            }
        }
    }
    Ok(received)
}

pub async fn recv_one_frame(conn: &Connection) -> Result<Bytes> {
    let mut stream = conn.accept_uni().await?;
    Ok(Bytes::from(stream.read_to_end(frame::MAX_FRAME).await?))
}
