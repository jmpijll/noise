//! End-to-end tests for streamed authenticated HTTP attachment downloads
//! (`GET /api/v1/attachments/{channel_id}/{attachment_id}`), including 5 MiB
//! throughput both idle and during an active voice call, caching, security
//! headers, and live access enforcement.
use super::*;
use base64::engine::general_purpose::STANDARD as BASE64;
use ring::digest::{SHA256, digest};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering::SeqCst},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

struct HttpReply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpReply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("JSON response body")
    }
}

async fn http_exchange(addr: SocketAddr, request: &str) -> Result<HttpReply> {
    let mut stream = TcpStream::connect(addr).await?;
    stream.write_all(request.as_bytes()).await?;
    stream.flush().await?;
    let mut raw = Vec::new();
    timeout(Duration::from_secs(30), stream.read_to_end(&mut raw))
        .await
        .context("HTTP read timed out")??;
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .context("no HTTP response head")?;
    let head = std::str::from_utf8(&raw[..split])?;
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .context("no status line")?
        .split(' ')
        .nth(1)
        .context("no status code")?
        .parse()?;
    let headers: Vec<_> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect();
    let body = raw[split + 4..].to_vec();
    if let Some(len) = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .map(|(_, v)| v.as_str())
    {
        let expected: usize = len.parse()?;
        ensure!(
            body.len() == expected,
            "Content-Length mismatch: header {expected}, body {}",
            body.len()
        );
    }
    Ok(HttpReply {
        status,
        headers,
        body,
    })
}

fn sha256_hex(bytes: &[u8]) -> String {
    digest(&SHA256, bytes)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A private text channel plus a role granted on it, assigned to the owner
/// (member 1) and `member_id`; returns `(channel_id, role_id)`.
async fn private_channel_with_role(
    owner: &Client,
    session: &str,
    channel: &str,
    role: &str,
    member_id: i64,
) -> Result<(i64, i64)> {
    let channel_id = acct(
        owner,
        session,
        json!({"op": "create_channel", "name": channel, "kind": "text", "private": true}),
    )
    .await?["channel_id"]
        .as_i64()
        .context("channel_id")?;
    let role_id = acct(owner, session, json!({"op": "create_role", "name": role})).await?["role_id"]
        .as_i64()
        .context("role_id")?;
    acct(
        owner,
        session,
        json!({"op": "set_channel_overrides", "channel_id": channel_id, "target_type": "role", "target_id": role_id, "allow": ["view_channels"], "deny": []}),
    )
    .await?;
    for mid in [1i64, member_id] {
        acct(
            owner,
            session,
            json!({"op": "assign_role", "role_id": role_id, "member_id": mid}),
        )
        .await?;
    }
    Ok((channel_id, role_id))
}

/// Upload `payload` into `channel_id` via `start_upload` + `append_chunk` + `send_message`
/// and return `(attachment_id, sha256_hex)`.
async fn upload_attachment(
    client: &Client,
    session: &str,
    channel_id: i64,
    filename: &str,
    content_type: &str,
    payload: &[u8],
) -> Result<(String, String)> {
    let sha = sha256_hex(payload);
    let started = ok(client
        .call(
            Some(session),
            "history",
            json!({
                "op": "start_upload",
                "channel_id": channel_id,
                "client_upload_id": format!("upl-{}", random_secret()),
                "filename": filename,
                "content_type": content_type,
                "size_bytes": payload.len(),
                "sha256": sha,
            }),
        )
        .await?);
    let upload_id = started["upload_id"]
        .as_str()
        .context("upload_id")?
        .to_owned();
    let mut offset = 0usize;
    while offset < payload.len() {
        let end = (offset + 64 * 1024).min(payload.len());
        ok(client
            .call(
                Some(session),
                "history",
                json!({
                    "op": "upload_chunk",
                    "channel_id": channel_id,
                    "upload_id": &upload_id,
                    "offset": offset,
                    "data_b64": BASE64.encode(&payload[offset..end]),
                }),
            )
            .await?);
        offset = end;
    }
    let sent = ok(client
        .call(
            Some(session),
            "history",
            json!({
                "op": "send_message",
                "channel_id": channel_id,
                "client_message_id": format!("msg-{}", random_secret()),
                "body": filename,
                "upload_ids": [&upload_id],
            }),
        )
        .await?);
    let att_id = sent["message"]["attachments"][0]["attachment_id"]
        .as_str()
        .context("attachment_id")?
        .to_owned();
    Ok((att_id, sha))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn streamed_http_attachment_downloads_fast_idle_and_in_call_and_enforces_security() -> Result<()> {
    bounded(async {
        let (_temp, dir, invite) = bootstrap()?;
        let http_addr = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
        let hooks = product::PresenceHooks::default()
            .with_web(noise_relay::web::WebConfig::new(Some(http_addr), None));
        let host = Host::start_with_hooks(&dir, None, hooks).await?;
        let pin = noise_relay::invite::format_pin(&host.fingerprint());

        let owner = Client::connect(&host).await?;
        let owner_session = random_secret();
        ok(owner
            .call(None, "account", join_command(&invite, &owner_session, "Owner"))
            .await?);
        let (alice_session, alice_id) = new_member(&host, &owner, &owner_session, "Alice").await?;
        let (bob_session, _bob_id) = new_member(&host, &owner, &owner_session, "Bob").await?;

        // 5 MiB binary attachment in #general.
        let five_mb: Vec<u8> = (0usize..(5 * 1024 * 1024))
            .map(|i| ((i.wrapping_mul(31) ^ (i >> 7)) & 0xff) as u8)
            .collect();
        let (att_id, att_sha) = upload_attachment(
            &owner,
            &owner_session,
            accounts::GENERAL_TEXT,
            "photo.png",
            "image/png",
            &five_mb,
        )
        .await?;

        // 1. Out of call: streamed GET returns exact 5 MiB fast with all required headers.
        let get_req = |path: &str, extra: &str| {
            format!(
                "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\
                 X-Noise-Server-Pin: {pin}\r\n{extra}\r\n"
            )
        };
        let path = format!("/api/v1/attachments/{}/{att_id}", accounts::GENERAL_TEXT);
        let auth = format!("Authorization: Bearer {alice_session}\r\n");

        let started_idle = Instant::now();
        let reply = http_exchange(http_addr, &get_req(&path, &auth)).await?;
        let idle_elapsed = started_idle.elapsed();
        assert_eq!(reply.status, 200);
        assert_eq!(reply.body.len(), five_mb.len());
        assert_eq!(sha256_hex(&reply.body), att_sha);
        assert_eq!(reply.body, five_mb);
        assert!(
            idle_elapsed < Duration::from_secs(2),
            "5 MiB idle HTTP download took {idle_elapsed:?} (must be < 2s)"
        );
        assert_eq!(reply.header("content-type"), Some("application/octet-stream"));
        assert_eq!(reply.header("content-disposition"), Some("attachment"));
        assert_eq!(reply.header("x-content-type-options"), Some("nosniff"));
        assert_eq!(reply.header("referrer-policy"), Some("no-referrer"));
        assert_eq!(
            reply.header("content-security-policy"),
            Some("default-src 'none'; sandbox; frame-ancestors 'none'")
        );
        assert_eq!(reply.header("cross-origin-resource-policy"), Some("same-origin"));
        assert_eq!(reply.header("cache-control"), Some("private, no-cache"));
        assert_eq!(reply.header("vary"), Some("Authorization"));
        assert_eq!(reply.header("x-noise-sha256"), Some(att_sha.as_str()));
        assert_eq!(
            reply.header("etag"),
            Some(format!("\"{att_sha}\"").as_str())
        );

        // 2. Conditional GET (`If-None-Match`) -> 304 Not Modified (strong and weak tags).
        for inm in [format!("\"{att_sha}\""), format!("W/\"{att_sha}\"")] {
            let cond = http_exchange(
                http_addr,
                &get_req(&path, &format!("{auth}If-None-Match: {inm}\r\n")),
            )
            .await?;
            assert_eq!(cond.status, 304);
            assert!(cond.body.is_empty());
            assert_eq!(cond.header("etag"), Some(format!("\"{att_sha}\"").as_str()));
            assert_eq!(cond.header("vary"), Some("Authorization"));
        }
        let miss = http_exchange(
            http_addr,
            &get_req(&path, &format!("{auth}If-None-Match: \"deadbeef\"\r\n")),
        )
        .await?;
        assert_eq!(miss.status, 200);
        assert_eq!(miss.body.len(), five_mb.len());

        // 3. During an active voice call: 5 MiB download completes smoothly (~1.3s at 32 Mbps)
        //    without dropping or stalling 20 ms voice datagrams.
        let (voice_pub, pub_resp) = join_media(
            &host,
            Some(&owner_session),
            accounts::GENERAL_VOICE,
            json!({"kind": "audio", "track": 7}),
        )
        .await?;
        ok(pub_resp);
        let (voice_sub, sub_resp) = join_media(
            &host,
            Some(&alice_session),
            accounts::GENERAL_VOICE,
            json!({"kind": "watch", "tracks": [7]}),
        )
        .await?;
        ok(sub_resp);

        let done_download = Arc::new(AtomicBool::new(false));
        let voice_stop = done_download.clone();
        let voice_task = tokio::spawn(async move {
            let mut sent = 0u32;
            let mut max_rtt = Duration::ZERO;
            while !voice_stop.load(SeqCst) || sent < 20 {
                let mut pkt = vec![7u8; 80];
                pkt[1..5].copy_from_slice(&sent.to_be_bytes());
                let t0 = Instant::now();
                voice_pub.conn.send_datagram(Bytes::from(pkt.clone()))?;
                let got = timeout(Duration::from_millis(250), voice_sub.conn.read_datagram())
                    .await
                    .context("voice datagram stalled during 5 MiB attachment download")??;
                ensure!(got.as_ref() == pkt.as_slice(), "voice datagram mismatch");
                max_rtt = max_rtt.max(t0.elapsed());
                sent += 1;
                sleep(Duration::from_millis(20)).await;
            }
            voice_pub.close();
            voice_sub.close();
            Ok::<(u32, Duration), anyhow::Error>((sent, max_rtt))
        });

        let started_call = Instant::now();
        let in_call = http_exchange(http_addr, &get_req(&path, &auth)).await?;
        let call_elapsed = started_call.elapsed();
        done_download.store(true, SeqCst);
        let (voice_packets, voice_max_rtt) = voice_task.await??;

        assert_eq!(in_call.status, 200);
        assert_eq!(in_call.body.len(), five_mb.len());
        assert_eq!(sha256_hex(&in_call.body), att_sha);
        assert!(
            call_elapsed >= Duration::from_millis(900),
            "in-call pacing was not engaged: 5 MiB took only {call_elapsed:?}"
        );
        assert!(
            call_elapsed <= Duration::from_secs(4),
            "in-call 5 MiB download took {call_elapsed:?} (target ~1.3s)"
        );
        assert!(voice_packets >= 20, "expected >=20 voice packets, got {voice_packets}");
        assert!(
            voice_max_rtt < Duration::from_millis(150),
            "voice datagram latency spiked to {voice_max_rtt:?}"
        );
        eprintln!(
            "attachment_http_bench: 5 MiB idle={idle_elapsed:?} in_call={call_elapsed:?} \
             voice_packets={voice_packets} voice_max_rtt={voice_max_rtt:?}"
        );

        // 4. Legacy `history.download_chunk` still works unchanged for older clients.
        let legacy = ok(owner
            .call(
                Some(&alice_session),
                "history",
                json!({
                    "op": "download_chunk",
                    "channel_id": accounts::GENERAL_TEXT,
                    "attachment_id": &att_id,
                    "offset": 0,
                }),
            )
            .await?);
        let first_chunk = BASE64.decode(legacy["data_b64"].as_str().context("data_b64")?)?;
        assert_eq!(first_chunk, &five_mb[..first_chunk.len()]);

        // 5. Security & protocol checks: auth, query, method, pin, cross-origin, not_found.
        let unauth = http_exchange(http_addr, &get_req(&path, "")).await?;
        assert_eq!(unauth.status, 401);
        assert_eq!(unauth.json(), json!({"ok": false, "error": "unauthenticated"}));

        let bad_scheme = http_exchange(http_addr, &get_req(&path, "Authorization: Basic abc\r\n")).await?;
        assert_eq!(bad_scheme.status, 401);

        let bad_token = http_exchange(
            http_addr,
            &get_req(&path, &format!("Authorization: Bearer {}\r\n", "Z".repeat(43))),
        )
        .await?;
        assert_eq!(bad_token.status, 401);

        let with_query = http_exchange(http_addr, &get_req(&format!("{path}?token=1"), &auth)).await?;
        assert_eq!(with_query.status, 400);
        assert_eq!(with_query.json(), json!({"ok": false, "error": "query_not_allowed"}));

        let wrong_method = http_exchange(
            http_addr,
            &format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\
                 Content-Length: 0\r\n{auth}\r\n"
            ),
        )
        .await?;
        assert_eq!(wrong_method.status, 405);
        assert_eq!(wrong_method.header("allow"), Some("GET"));

        let bad_pin = http_exchange(
            http_addr,
            &format!(
                "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\
                 X-Noise-Server-Pin: {}\r\n{auth}\r\n",
                "0".repeat(64)
            ),
        )
        .await?;
        assert_eq!(bad_pin.status, 409);
        assert_eq!(bad_pin.json(), json!({"ok": false, "error": "server_identity_changed"}));

        let cross_site = http_exchange(
            http_addr,
            &get_req(&path, &format!("{auth}Sec-Fetch-Site: cross-site\r\n")),
        )
        .await?;
        assert_eq!(cross_site.status, 403);
        assert_eq!(cross_site.json(), json!({"ok": false, "error": "cross_origin_forbidden"}));

        let missing = http_exchange(
            http_addr,
            &get_req(&format!("/api/v1/attachments/{}/att_missing", accounts::GENERAL_TEXT), &auth),
        )
        .await?;
        assert_eq!(missing.status, 404);
        assert_eq!(missing.json(), json!({"ok": false, "error": "not_found"}));

        // 6. Private channel authorization & live revocation (including with matching If-None-Match).
        let (priv_ch, role_id) =
            private_channel_with_role(&owner, &owner_session, "secret", "vault", alice_id).await?;
        let secret_bytes = b"top secret attachment bytes".to_vec();
        let (priv_att, priv_sha) = upload_attachment(
            &owner,
            &owner_session,
            priv_ch,
            "secret.txt",
            "text/plain",
            &secret_bytes,
        )
        .await?;
        let priv_path = format!("/api/v1/attachments/{priv_ch}/{priv_att}");

        // Bob has no role -> 403 forbidden.
        let bob_denied = http_exchange(
            http_addr,
            &get_req(&priv_path, &format!("Authorization: Bearer {bob_session}\r\n")),
        )
        .await?;
        assert_eq!(bob_denied.status, 403);
        assert_eq!(bob_denied.json(), json!({"ok": false, "error": "forbidden"}));

        // Alice has role -> 200 OK.
        let alice_ok = http_exchange(http_addr, &get_req(&priv_path, &auth)).await?;
        assert_eq!(alice_ok.status, 200);
        assert_eq!(alice_ok.body, secret_bytes);

        // Revoke Alice's role -> 403 even when sending matching `If-None-Match`.
        ok(owner
            .call(
                Some(&owner_session),
                "account",
                json!({"op": "unassign_role", "role_id": role_id, "member_id": alice_id}),
            )
            .await?);
        let alice_revoked = http_exchange(
            http_addr,
            &get_req(&priv_path, &format!("{auth}If-None-Match: \"{priv_sha}\"\r\n")),
        )
        .await?;
        assert_eq!(alice_revoked.status, 403);
        assert_eq!(alice_revoked.json(), json!({"ok": false, "error": "forbidden"}));

        // 7. Retention expiry -> 410 expired (even with matching `If-None-Match`).
        ok(product::local_admin(&dir, json!({"op": "set_storage", "retention_secs": 60})).await?);
        {
            let db = rusqlite::Connection::open(dir.join("noise.sqlite3"))?;
            db.execute("UPDATE history_messages SET created_at_ms = 1 WHERE channel_id = ?1", [priv_ch])?;
        }
        let owner_auth = format!("Authorization: Bearer {owner_session}\r\n");
        let expired = http_exchange(
            http_addr,
            &get_req(&priv_path, &format!("{owner_auth}If-None-Match: \"{priv_sha}\"\r\n")),
        )
        .await?;
        assert_eq!(expired.status, 410);
        assert_eq!(expired.json(), json!({"ok": false, "error": "expired"}));

        // 8. Removed member -> 403 member_removed.
        ok(owner
            .call(Some(&owner_session), "account", json!({"op": "kick_member", "member_id": alice_id}))
            .await?);
        let removed = http_exchange(http_addr, &get_req(&path, &auth)).await?;
        assert_eq!(removed.status, 403);
        assert_eq!(removed.json(), json!({"ok": false, "error": "member_removed"}));

        owner.close();
        host.stop().await
    })
    .await
}

/// Read HTTP response headers plus at least `min_body_bytes` from `stream`,
/// returning `(status, headers_text, body_so_far)`.
async fn read_head_and_prefix(
    stream: &mut TcpStream,
    min_body_bytes: usize,
) -> Result<(u16, String, Vec<u8>)> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    let split = loop {
        let n = timeout(Duration::from_secs(10), stream.read(&mut buf))
            .await
            .context("timed out reading HTTP head")??;
        ensure!(n > 0, "EOF before HTTP response head");
        raw.extend_from_slice(&buf[..n]);
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
    };
    let head = std::str::from_utf8(&raw[..split])?.to_owned();
    let status: u16 = head
        .split("\r\n")
        .next()
        .context("no status line")?
        .split(' ')
        .nth(1)
        .context("no status code")?
        .parse()?;
    let mut body = raw[split + 4..].to_vec();
    while body.len() < min_body_bytes {
        let n = timeout(Duration::from_secs(10), stream.read(&mut buf))
            .await
            .context("timed out reading HTTP body prefix")??;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&buf[..n]);
    }
    Ok((status, head, body))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paced_download_stops_on_revocation_during_pacing_wait() -> Result<()> {
    bounded(async {
        let (_temp, dir, invite) = bootstrap()?;
        let http_addr = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
        // 512 kbps -> each 64 KiB live slice paces for ~1.024 s.
        let hooks = product::PresenceHooks::default()
            .with_web(noise_relay::web::WebConfig::new(Some(http_addr), None))
            .with_attachment_kbps(512);
        let host = Host::start_with_hooks(&dir, None, hooks).await?;
        let pin = noise_relay::invite::format_pin(&host.fingerprint());

        let owner = Client::connect(&host).await?;
        let owner_session = random_secret();
        ok(owner
            .call(None, "account", join_command(&invite, &owner_session, "Owner"))
            .await?);
        let (alice_session, alice_id) = new_member(&host, &owner, &owner_session, "Alice").await?;

        // Private channel with role granted to Owner and Alice.
        let (priv_ch, role_id) =
            private_channel_with_role(&owner, &owner_session, "vault", "vip", alice_id).await?;

        // 256 KiB payload = 4 x 64 KiB paced slices.
        let payload: Vec<u8> = (0usize..(256 * 1024))
            .map(|i| ((i.wrapping_mul(17) ^ (i >> 5)) & 0xff) as u8)
            .collect();
        let (att_id, _sha) = upload_attachment(
            &owner,
            &owner_session,
            priv_ch,
            "secret.bin",
            "application/octet-stream",
            &payload,
        )
        .await?;

        // Join a voice room so in-call pacing is engaged.
        let (voice_pub, pub_resp) = join_media(
            &host,
            Some(&owner_session),
            accounts::GENERAL_VOICE,
            json!({"kind": "audio", "track": 1}),
        )
        .await?;
        ok(pub_resp);

        let mut stream = TcpStream::connect(http_addr).await?;
        let req = format!(
            "GET /api/v1/attachments/{priv_ch}/{att_id} HTTP/1.1\r\n\
             Host: 127.0.0.1\r\nConnection: close\r\n\
             X-Noise-Server-Pin: {pin}\r\n\
             Authorization: Bearer {alice_session}\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).await?;
        stream.flush().await?;

        // First 64 KiB slice arrives immediately before the ~1 s pacing wait.
        let (status, _head, mut body) = read_head_and_prefix(&mut stream, 64 * 1024).await?;
        assert_eq!(status, 200);
        assert_eq!(body.len(), 64 * 1024);

        // Revoke Alice's access while the producer is waiting on the pacer for slice 1.
        ok(owner
            .call(
                Some(&owner_session),
                "account",
                json!({"op": "unassign_role", "role_id": role_id, "member_id": alice_id}),
            )
            .await?);

        // Drain the rest of the stream: no further private bytes may be delivered.
        let mut rest = Vec::new();
        let _ = timeout(Duration::from_secs(5), stream.read_to_end(&mut rest)).await?;
        body.extend_from_slice(&rest);
        assert_eq!(
            body.len(),
            64 * 1024,
            "expected stream to stop after the first 64 KiB slice upon revocation, got {} bytes",
            body.len()
        );

        voice_pub.close();
        owner.close();
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mid_stream_read_slot_contention_waits_and_completes() -> Result<()> {
    bounded(async {
        let (_temp, dir, invite) = bootstrap()?;
        let http_addr = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;

        // Gate inside `with_read_db` (`after_presence_snapshot`) to hold all 4
        // `READ_DB_SLOTS` deterministically mid-stream.
        let gate = Arc::new((std::sync::Mutex::new((false, 0usize)), std::sync::Condvar::new()));
        let gate_hook = gate.clone();
        let hooks = product::PresenceHooks::default()
            .with_web(noise_relay::web::WebConfig::new(Some(http_addr), None))
            .with_voice_preview(true)
            .with_attachment_kbps(2048) // 64 KiB slice ~ 256 ms
            .with_after_presence_snapshot(Arc::new(move || {
                let (lock, cvar) = &*gate_hook;
                let mut state = lock.lock().unwrap();
                if !state.0 {
                    return;
                }
                state.1 += 1;
                cvar.notify_all();
                while state.0 {
                    state = cvar.wait(state).unwrap();
                }
            }));
        let host = Host::start_with_hooks(&dir, None, hooks).await?;
        let pin = noise_relay::invite::format_pin(&host.fingerprint());

        let owner = Client::connect(&host).await?;
        let owner_session = random_secret();
        ok(owner
            .call(None, "account", join_command(&invite, &owner_session, "Owner"))
            .await?);
        let (alice_session, _alice_id) = new_member(&host, &owner, &owner_session, "Alice").await?;
        let (bob_session, _bob_id) = new_member(&host, &owner, &owner_session, "Bob").await?;

        let payload: Vec<u8> = (0usize..(256 * 1024))
            .map(|i| ((i.wrapping_mul(13) ^ (i >> 3)) & 0xff) as u8)
            .collect();
        let (att_id, att_sha) = upload_attachment(
            &owner,
            &owner_session,
            accounts::GENERAL_TEXT,
            "data.bin",
            "application/octet-stream",
            &payload,
        )
        .await?;

        let (voice_pub, pub_resp) = join_media(
            &host,
            Some(&owner_session),
            accounts::GENERAL_VOICE,
            json!({"kind": "audio", "track": 2}),
        )
        .await?;
        ok(pub_resp);

        let path = format!("/api/v1/attachments/{}/{att_id}", accounts::GENERAL_TEXT);
        let req = |sess: &str| {
            format!(
                "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\
                 X-Noise-Server-Pin: {pin}\r\nAuthorization: Bearer {sess}\r\n\r\n"
            )
        };

        // Start Alice's download and read the first 64 KiB slice.
        let mut alice_stream = TcpStream::connect(http_addr).await?;
        alice_stream.write_all(req(&alice_session).as_bytes()).await?;
        alice_stream.flush().await?;
        let (status, _head, mut alice_body) =
            read_head_and_prefix(&mut alice_stream, 64 * 1024).await?;
        assert_eq!(status, 200);

        // Hold all `read_db_slots()` via concurrent presence RPCs. Guard the
        // condvar release so an assertion failure can never hang blocking threads.
        struct ReleaseGate(
            Arc<(std::sync::Mutex<(bool, usize)>, std::sync::Condvar)>,
        );
        impl Drop for ReleaseGate {
            fn drop(&mut self) {
                let (lock, cvar) = &*self.0;
                if let Ok(mut state) = lock.lock() {
                    state.0 = false;
                    cvar.notify_all();
                }
            }
        }
        let read_slots = product::read_db_slots();
        let release_guard = ReleaseGate(gate.clone());
        {
            let (lock, _) = &*gate;
            let mut state = lock.lock().unwrap();
            state.0 = true;
            state.1 = 0;
        }
        let mut blockers = Vec::new();
        for _ in 0..read_slots {
            let c = Client::connect(&host).await?;
            let sess = owner_session.clone();
            blockers.push(tokio::spawn(async move {
                let res = c
                    .call(
                        Some(&sess),
                        "presence",
                        json!({"channel": accounts::GENERAL_VOICE}),
                    )
                    .await;
                c.close();
                res
            }));
        }
        // Wait until all read slots are held.
        let wait_deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let held = gate.0.lock().unwrap().1;
            if held == read_slots {
                break;
            }
            ensure!(
                Instant::now() < wait_deadline,
                "timed out saturating read slots (held={held}/{read_slots})"
            );
            sleep(Duration::from_millis(10)).await;
        }

        // B-01: a new download starting while all read slots are busy queues
        // asynchronously up to the read-slot deadline instead of failing at
        // once; start Bob now and verify he completes once slots free.
        let bob_req = req(&bob_session);
        let bob_task = tokio::spawn(async move { http_exchange(http_addr, &bob_req).await });

        // Keep slots held past one pacing interval so Alice's producer and
        // Bob's queued open both hit read-slot contention and wait cleanly.
        sleep(Duration::from_millis(350)).await;

        // Release all read slots.
        drop(release_guard);
        for b in blockers {
            ok(b.await??);
        }

        let bob_resp = bob_task.await??;
        assert_eq!(bob_resp.status, 200);
        assert_eq!(bob_resp.body.len(), payload.len());
        assert_eq!(sha256_hex(&bob_resp.body), att_sha);

        // Alice's download must complete intact with all 256 KiB and matching SHA-256.
        let mut tail = Vec::new();
        timeout(Duration::from_secs(10), alice_stream.read_to_end(&mut tail))
            .await
            .context("timed out reading rest of Alice's download")??;
        alice_body.extend_from_slice(&tail);
        assert_eq!(alice_body.len(), payload.len());
        assert_eq!(sha256_hex(&alice_body), att_sha);

        // B-01 deadline check: holding all read slots past the bounded read
        // queue deadline (~3 s) still returns 503 server_busy with Retry-After.
        let release_guard_2 = ReleaseGate(gate.clone());
        {
            let (lock, _) = &*gate;
            let mut state = lock.lock().unwrap();
            state.0 = true;
            state.1 = 0;
        }
        let mut blockers2 = Vec::new();
        for _ in 0..read_slots {
            let c = Client::connect(&host).await?;
            let sess = owner_session.clone();
            blockers2.push(tokio::spawn(async move {
                let res = c
                    .call(
                        Some(&sess),
                        "presence",
                        json!({"channel": accounts::GENERAL_VOICE}),
                    )
                    .await;
                c.close();
                res
            }));
        }
        let wait_deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let held = gate.0.lock().unwrap().1;
            if held == read_slots {
                break;
            }
            ensure!(
                Instant::now() < wait_deadline,
                "timed out saturating read slots for deadline test (held={held}/{read_slots})"
            );
            sleep(Duration::from_millis(10)).await;
        }
        let started = Instant::now();
        let busy = http_exchange(http_addr, &req(&bob_session)).await?;
        let elapsed = started.elapsed();
        drop(release_guard_2);
        for b in blockers2 {
            ok(b.await??);
        }
        assert_eq!(busy.status, 503);
        assert_eq!(busy.json(), json!({"ok": false, "error": "server_busy"}));
        assert_eq!(busy.header("retry-after"), Some("1"));
        assert!(
            elapsed >= Duration::from_secs(2),
            "expected bounded wait before 503, got {elapsed:?}"
        );

        voice_pub.close();
        owner.close();
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelled_paced_downloads_do_not_delay_later_downloads() -> Result<()> {
    bounded(async {
        let (_temp, dir, invite) = bootstrap()?;
        let http_addr = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
        // 512 kbps -> 64 KiB slice paces for ~1.024 s. If 4 cancelled waiters
        // leaked their reservations, a follow-up download would wait ~5+ s.
        let hooks = product::PresenceHooks::default()
            .with_web(noise_relay::web::WebConfig::new(Some(http_addr), None))
            .with_attachment_kbps(512);
        let host = Host::start_with_hooks(&dir, None, hooks).await?;
        let pin = noise_relay::invite::format_pin(&host.fingerprint());

        let owner = Client::connect(&host).await?;
        let owner_session = random_secret();
        ok(owner
            .call(None, "account", join_command(&invite, &owner_session, "Owner"))
            .await?);
        let (alice_session, _alice_id) = new_member(&host, &owner, &owner_session, "Alice").await?;

        let big: Vec<u8> = vec![0x42; 128 * 1024];
        let (big_id, _) = upload_attachment(
            &owner,
            &owner_session,
            accounts::GENERAL_TEXT,
            "big.bin",
            "application/octet-stream",
            &big,
        )
        .await?;
        let small: Vec<u8> = vec![0x7f; 64 * 1024];
        let (small_id, small_sha) = upload_attachment(
            &owner,
            &owner_session,
            accounts::GENERAL_TEXT,
            "small.bin",
            "application/octet-stream",
            &small,
        )
        .await?;

        let (voice_pub, pub_resp) = join_media(
            &host,
            Some(&owner_session),
            accounts::GENERAL_VOICE,
            json!({"kind": "audio", "track": 3}),
        )
        .await?;
        ok(pub_resp);

        let make_req = |id: &str| {
            format!(
                "GET /api/v1/attachments/{}/{id} HTTP/1.1\r\n\
                 Host: 127.0.0.1\r\nConnection: close\r\n\
                 X-Noise-Server-Pin: {pin}\r\n\
                 Authorization: Bearer {alice_session}\r\n\r\n",
                accounts::GENERAL_TEXT
            )
        };

        // Start 5 concurrent downloads: the first sends slice 0 (~1.024 s pace),
        // the other 4 queue behind it on the pacer.
        let mut streams = Vec::new();
        for _ in 0..5 {
            let mut s = TcpStream::connect(http_addr).await?;
            s.write_all(make_req(&big_id).as_bytes()).await?;
            s.flush().await?;
            streams.push(s);
        }
        // Let all 5 enter the handler and queue on the pacer, then cancel all 5.
        sleep(Duration::from_millis(150)).await;
        drop(streams);
        sleep(Duration::from_millis(100)).await;

        // A fresh 64 KiB download should wait at most for the 1 slice already
        // sent (~0.8 s remaining), never for the 4 cancelled waiters (~4-5 s).
        let started = Instant::now();
        let reply = http_exchange(http_addr, &make_req(&small_id)).await?;
        let elapsed = started.elapsed();
        assert_eq!(reply.status, 200);
        assert_eq!(sha256_hex(&reply.body), small_sha);
        assert!(
            elapsed < Duration::from_secs(2),
            "cancelled downloads leaked pacing time: follow-up 64 KiB download took {elapsed:?}"
        );

        voice_pub.close();
        owner.close();
        host.stop().await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn multiple_if_none_match_header_lines_and_in_flight_permit_lifetime() -> Result<()> {
    bounded(async {
        let (_temp, dir, invite) = bootstrap()?;
        let http_addr = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
        let mut web_cfg = noise_relay::web::WebConfig::new(Some(http_addr), None);
        web_cfg.max_in_flight = 1;
        let hooks = product::PresenceHooks::default()
            .with_web(web_cfg)
            .with_attachment_kbps(1024); // 64 KiB slice ~ 512 ms
        let host = Host::start_with_hooks(&dir, None, hooks).await?;
        let pin = noise_relay::invite::format_pin(&host.fingerprint());

        let owner = Client::connect(&host).await?;
        let owner_session = random_secret();
        ok(owner
            .call(None, "account", join_command(&invite, &owner_session, "Owner"))
            .await?);
        let (alice_session, _alice_id) = new_member(&host, &owner, &owner_session, "Alice").await?;

        let payload: Vec<u8> = vec![0x33; 128 * 1024];
        let (att_id, att_sha) = upload_attachment(
            &owner,
            &owner_session,
            accounts::GENERAL_TEXT,
            "cache.bin",
            "application/octet-stream",
            &payload,
        )
        .await?;
        let path = format!("/api/v1/attachments/{}/{att_id}", accounts::GENERAL_TEXT);
        let auth = format!("Authorization: Bearer {alice_session}\r\n");
        let get_req = |extra: &str| {
            format!(
                "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\
                 X-Noise-Server-Pin: {pin}\r\n{auth}{extra}\r\n"
            )
        };

        // Multiple If-None-Match header lines: strong match on 2nd line -> 304.
        let strong_second = http_exchange(
            http_addr,
            &get_req(&format!(
                "If-None-Match: \"not-this\"\r\nIf-None-Match: \"{att_sha}\"\r\n"
            )),
        )
        .await?;
        assert_eq!(strong_second.status, 304);
        assert!(strong_second.body.is_empty());

        // Weak match on 2nd line -> 304.
        let weak_second = http_exchange(
            http_addr,
            &get_req(&format!(
                "If-None-Match: \"not-this\"\r\nIf-None-Match: W/\"{att_sha}\"\r\n"
            )),
        )
        .await?;
        assert_eq!(weak_second.status, 304);

        // Wildcard `*` on 2nd line -> 304.
        let wildcard_second = http_exchange(
            http_addr,
            &get_req("If-None-Match: \"not-this\"\r\nIf-None-Match: *\r\n"),
        )
        .await?;
        assert_eq!(wildcard_second.status, 304);

        // Non-matching across multiple lines -> 200 OK.
        let miss = http_exchange(
            http_addr,
            &get_req("If-None-Match: \"aaa\"\r\nIf-None-Match: \"bbb\"\r\n"),
        )
        .await?;
        assert_eq!(miss.status, 200);
        assert_eq!(miss.body.len(), payload.len());

        // With max_in_flight = 1 during an active paced stream, a concurrent
        // request gets 503 server_busy until the first stream drains.
        let (voice_pub, pub_resp) = join_media(
            &host,
            Some(&owner_session),
            accounts::GENERAL_VOICE,
            json!({"kind": "audio", "track": 4}),
        )
        .await?;
        ok(pub_resp);

        let mut first = TcpStream::connect(http_addr).await?;
        first.write_all(get_req("").as_bytes()).await?;
        first.flush().await?;
        let (status, _head, mut body) = read_head_and_prefix(&mut first, 64 * 1024).await?;
        assert_eq!(status, 200);

        let second_busy = http_exchange(http_addr, &get_req("")).await?;
        assert_eq!(second_busy.status, 503);
        assert_eq!(second_busy.json(), json!({"ok": false, "error": "server_busy"}));

        let mut rest = Vec::new();
        timeout(Duration::from_secs(5), first.read_to_end(&mut rest)).await??;
        body.extend_from_slice(&rest);
        assert_eq!(body.len(), payload.len());
        drop(first);

        // Wait briefly for Hyper's flush/close to drop the shared guard.
        let mut after_ok = false;
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            let r = http_exchange(http_addr, &get_req("")).await?;
            if r.status == 200 {
                assert_eq!(r.body.len(), payload.len());
                after_ok = true;
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
        assert!(after_ok, "in-flight permit was not released after stream drained");

        voice_pub.close();
        owner.close();
        host.stop().await
    })
    .await
}
