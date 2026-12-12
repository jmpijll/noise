//! Raw HTTP JSON exchange shared by the streaming and voice_preview targets.
//! The including target supplies its own `WAIT`.
use std::net::SocketAddr;

use anyhow::{Context, Result};
use serde_json::{Value, json};
use tokio::time::timeout;

use super::WAIT;

/// One HTTP request to the API; (status, raw headers, body).
pub async fn http(
    addr: SocketAddr,
    session: &str,
    area: &str,
    command: Value,
    pin: Option<&str>,
) -> Result<(u16, String, Value)> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let body = serde_json::to_string(&json!({
        "session": session,
        "request": { "area": area, "command": command }
    }))?;
    let pin = pin.map_or(String::new(), |p| format!("x-noise-server-pin: {p}\r\n"));
    let request = format!(
        "POST /api/v1/request HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Type: application/json\r\n{pin}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut conn = tokio::net::TcpStream::connect(addr).await?;
    conn.write_all(request.as_bytes()).await?;
    let mut reply = Vec::new();
    timeout(WAIT, conn.read_to_end(&mut reply)).await??;
    let text = String::from_utf8_lossy(&reply).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").context("http reply")?;
    let status = head
        .split_whitespace()
        .nth(1)
        .context("status")?
        .parse()?;
    Ok((status, head.to_ascii_lowercase(), serde_json::from_str(body)?))
}
