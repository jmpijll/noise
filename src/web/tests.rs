use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test]
async fn reply_guard_drops_only_after_response_bytes_flush() {
    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    // Tiny duplex buffer (32 B) forces Hyper's write/flush of a 512 B
    // response to pause until the peer drains the stream.
    let (mut client, server) = tokio::io::duplex(32);
    let dropped = Arc::new(AtomicBool::new(false));
    let handler_returned = Arc::new(AtomicBool::new(false));
    let (_stop_tx, stop_rx) = watch::channel(false);
    let tasks = Arc::new(HttpTasks::default());
    let policy = Policy {
        server_pin: None,
        tls: false,
        peer_ip: IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        trusted_proxies: Arc::from([]),
        origins: Arc::from([]),
        in_flight: Arc::new(Semaphore::new(4)),
        tasks: Arc::downgrade(&tasks),
        test_hooks: false,
        downloads: None,
        attachments: None,
        auth: ConnectionAuth::default(),
        max_connection_age: MAX_CONNECTION_AGE,
        stream_idle_timeout: STREAM_IDLE_TIMEOUT,
    };
    let payload = vec![b'x'; 512];
    let body_json = format!(
        r#"{{"ok":true,"pad":"{}"}}"#,
        std::str::from_utf8(&payload).unwrap()
    );
    let dropped_h = dropped.clone();
    let returned_h = handler_returned.clone();
    let body_h = body_json.clone();
    let conn_task = tokio::spawn(connection(
        server,
        move |_ip, _origin, _req| {
            let dropped_h = dropped_h.clone();
            let returned_h = returned_h.clone();
            let body_h = body_h.clone();
            async move {
                returned_h.store(true, Ordering::Release);
                Reply::with_guard(body_h.into_bytes(), DropFlag(dropped_h))
            }
        },
        policy,
        stop_rx,
    ));

    let req = format!(
        "POST {API_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}"
    );
    client.write_all(req.as_bytes()).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !handler_returned.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline, "handler never ran");
        sleep(Duration::from_millis(5)).await;
    }
    // Give Hyper several scheduling turns while the 32 B duplex is full:
    // the handler has returned, yet the reply bytes have not flushed.
    sleep(Duration::from_millis(50)).await;
    assert!(
        !dropped.load(Ordering::Acquire),
        "reply guard dropped before Hyper flushed response bytes"
    );

    let mut response = Vec::new();
    client.read_to_end(&mut response).await.unwrap();
    conn_task.await.unwrap();
    assert!(
        dropped.load(Ordering::Acquire),
        "reply guard must drop once Hyper flushes response bytes"
    );
    let text = String::from_utf8(response).unwrap();
    assert!(text.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(text.ends_with(&body_json));
}

struct TestConn {
    task: tokio::task::JoinHandle<()>,
    _stop: watch::Sender<bool>,
    _tasks: Arc<HttpTasks>,
}

impl TestConn {
    fn spawn(
        server: tokio::io::DuplexStream,
        in_flight: Arc<Semaphore>,
        attachments: Option<AttachmentHandler>,
        max_connection_age: Duration,
        stream_idle_timeout: Duration,
    ) -> Self {
        let (stop_tx, stop_rx) = watch::channel(false);
        let tasks = Arc::new(HttpTasks::default());
        let policy = Policy {
            server_pin: None,
            tls: false,
            peer_ip: IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            trusted_proxies: Arc::from([]),
            origins: Arc::from([]),
            in_flight,
            tasks: Arc::downgrade(&tasks),
            test_hooks: false,
            downloads: None,
            attachments,
            auth: ConnectionAuth::default(),
            max_connection_age,
            stream_idle_timeout,
        };
        let task = tokio::spawn(connection(
            server,
            |_ip, _origin, _req| async { Reply::bytes(Vec::new()) },
            policy,
            stop_rx,
        ));
        Self { task, _stop: stop_tx, _tasks: tasks }
    }

    async fn finish(self) {
        self.task.await.unwrap();
    }
}

#[tokio::test]
async fn streaming_attachment_holds_in_flight_permit_until_drained() {
    use std::sync::atomic::AtomicBool;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let (mut client, server) = tokio::io::duplex(64);
    let in_flight = Arc::new(Semaphore::new(1));
    let producer_done = Arc::new(AtomicBool::new(false));
    let payload = vec![b'a'; 1024];
    let payload_h = payload.clone();
    let done_h = producer_done.clone();

    let attachments: AttachmentHandler = Arc::new(move |req| {
        let payload_h = payload_h.clone();
        let done_h = done_h.clone();
        Box::pin(async move {
            let shared_permit = Arc::new(req.permit);
            let (tx, rx) = mpsc::channel(1);
            let producer_permit = shared_permit.clone();
            tokio::spawn(async move {
                let _permit = producer_permit;
                let _ = tx.send(Ok(Bytes::from(payload_h))).await;
                done_h.store(true, Ordering::Release);
            });
            AttachmentReply::Stream {
                etag: "\"abc\"".into(),
                sha256: "abc".into(),
                size_bytes: 1024,
                rx,
                guard: Some(Box::new(shared_permit)),
            }
        })
    });

    let conn = TestConn::spawn(
        server,
        in_flight.clone(),
        Some(attachments),
        MAX_CONNECTION_AGE,
        STREAM_IDLE_TIMEOUT,
    );

    let req = "GET /api/v1/attachments/1/att_1 HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nAuthorization: Bearer tok\r\n\r\n";
    client.write_all(req.as_bytes()).await.unwrap();

    let deadline = Instant::now() + Duration::from_secs(2);
    while !producer_done.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline, "producer did not finish");
        sleep(Duration::from_millis(5)).await;
    }
    sleep(Duration::from_millis(50)).await;
    assert_eq!(
        in_flight.available_permits(),
        0,
        "in-flight permit must remain held until the streamed response drains"
    );

    let mut response = Vec::new();
    client.read_to_end(&mut response).await.unwrap();
    conn.finish().await;
    assert_eq!(
        in_flight.available_permits(),
        1,
        "in-flight permit must be released once the streamed response drains"
    );
    let split = response
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP head");
    let head = std::str::from_utf8(&response[..split]).unwrap();
    assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
    assert_eq!(&response[split + 4..], payload.as_slice());
}

#[tokio::test]
async fn streaming_attachment_uses_idle_timeout_past_max_connection_age() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // 1. Healthy slow transfer: writes every 70 ms for ~490 ms, well past
    //    max_connection_age (220 ms), and completes cleanly.
    {
        let (mut client, server) = tokio::io::duplex(4096);
        let in_flight = Arc::new(Semaphore::new(1));
        let chunk = vec![b'z'; 64];
        let chunks = 7usize;
        let total = (chunk.len() * chunks) as u64;
        let chunk_h = chunk.clone();
        let attachments: AttachmentHandler = Arc::new(move |req| {
            let chunk_h = chunk_h.clone();
            Box::pin(async move {
                let shared_permit = Arc::new(req.permit);
                let (tx, rx) = mpsc::channel(1);
                let producer_permit = shared_permit.clone();
                tokio::spawn(async move {
                    let _permit = producer_permit;
                    for i in 0..chunks {
                        if i > 0 {
                            sleep(Duration::from_millis(70)).await;
                        }
                        if tx.send(Ok(Bytes::from(chunk_h.clone()))).await.is_err() {
                            return;
                        }
                    }
                });
                AttachmentReply::Stream {
                    etag: "\"slow\"".into(),
                    sha256: "slow".into(),
                    size_bytes: total,
                    rx,
                    guard: Some(Box::new(shared_permit)),
                }
            })
        });

        let conn = TestConn::spawn(
            server,
            in_flight.clone(),
            Some(attachments),
            Duration::from_millis(220),
            Duration::from_millis(250),
        );

        // Keep-alive request so we also verify the connection closes once
        // the stream completes because max_connection_age already elapsed.
        let req = "GET /api/v1/attachments/1/slow HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer tok\r\n\r\n";
        client.write_all(req.as_bytes()).await.unwrap();
        let mut raw = Vec::new();
        timeout(Duration::from_secs(3), client.read_to_end(&mut raw))
            .await
            .expect("slow transfer should complete and close connection")
            .unwrap();
        conn.finish().await;
        let split = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("HTTP head");
        let head = std::str::from_utf8(&raw[..split]).unwrap();
        assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
        assert_eq!(raw[split + 4..].len(), total as usize);
        assert_eq!(in_flight.available_permits(), 1);
    }

    // 2. Stalled streaming transfer: stops writing mid-body and is closed
    //    by stream_idle_timeout rather than hanging.
    {
        let (mut client, server) = tokio::io::duplex(4096);
        let in_flight = Arc::new(Semaphore::new(1));
        let attachments: AttachmentHandler = Arc::new(move |req| {
            Box::pin(async move {
                let shared_permit = Arc::new(req.permit);
                let (tx, rx) = mpsc::channel(1);
                let producer_permit = shared_permit.clone();
                tokio::spawn(async move {
                    let _permit = producer_permit;
                    let _ = tx.send(Ok(Bytes::from_static(&[b'a'; 64]))).await;
                    // Stall until the receiver closes.
                    tx.closed().await;
                });
                AttachmentReply::Stream {
                    etag: "\"stall\"".into(),
                    sha256: "stall".into(),
                    size_bytes: 128,
                    rx,
                    guard: Some(Box::new(shared_permit)),
                }
            })
        });

        let conn = TestConn::spawn(
            server,
            in_flight.clone(),
            Some(attachments),
            Duration::from_secs(60),
            Duration::from_millis(180),
        );

        let started = Instant::now();
        let req = "GET /api/v1/attachments/1/stall HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nAuthorization: Bearer tok\r\n\r\n";
        client.write_all(req.as_bytes()).await.unwrap();
        let mut raw = Vec::new();
        timeout(Duration::from_secs(2), client.read_to_end(&mut raw))
            .await
            .expect("stalled stream should time out")
            .unwrap();
        conn.finish().await;
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(140) && elapsed < Duration::from_secs(2),
            "unexpected stall timeout duration: {elapsed:?}"
        );
        let split = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("HTTP head");
        assert_eq!(raw[split + 4..].len(), 64, "body should be truncated at stall");
        // Wait briefly for the producer task to observe tx.closed() and drop its Arc clone.
        let release_deadline = Instant::now() + Duration::from_secs(1);
        while in_flight.available_permits() == 0 && Instant::now() < release_deadline {
            sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(in_flight.available_permits(), 1);
    }

    // 3. Ordinary non-streaming keep-alive connection still closes at
    //    max_connection_age.
    {
        let (mut client, server) = tokio::io::duplex(4096);
        let conn = TestConn::spawn(
            server,
            Arc::new(Semaphore::new(4)),
            None,
            Duration::from_millis(180),
            Duration::from_secs(60),
        );

        let started = Instant::now();
        let req = "GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
        client.write_all(req.as_bytes()).await.unwrap();
        let mut raw = Vec::new();
        timeout(Duration::from_secs(2), client.read_to_end(&mut raw))
            .await
            .expect("keep-alive connection should close at max_connection_age")
            .unwrap();
        conn.finish().await;
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(140) && elapsed < Duration::from_secs(2),
            "unexpected max_connection_age duration: {elapsed:?}"
        );
        assert!(std::str::from_utf8(&raw).unwrap().starts_with("HTTP/1.1 200 OK\r\n"));
    }
}

#[test]
fn collect_if_none_match_combines_multiple_header_lines() {
    let mut headers = HeaderMap::new();
    assert_eq!(collect_if_none_match(&headers), None);

    headers.append(header::IF_NONE_MATCH, HeaderValue::from_static(" \"a\" "));
    headers.append(header::IF_NONE_MATCH, HeaderValue::from_static("W/\"b\""));
    headers.append(header::IF_NONE_MATCH, HeaderValue::from_static(" * "));
    assert_eq!(
        collect_if_none_match(&headers).as_deref(),
        Some("\"a\",W/\"b\",*")
    );
}

#[test]
fn events_wait_is_recognized_with_or_without_the_byte_prefilter() {
    let wait = br#"{"session":"s","request":{"area":"events","command":{"op":"wait","since":3}}}"#;
    assert!(is_events_wait(wait));
    // Escapes can spell the words: such a body is parsed, not skipped.
    let escaped = br#"{"session":"s","request":{"area":"\u0065vents","command":{"op":"w\u0061it"}}}"#;
    assert!(is_events_wait(escaped));
    // Both words present elsewhere, but not as the area and op.
    let other = br#"{"session":"s","request":{"area":"history","command":{"op":"send_message","body":"events wait"}}}"#;
    assert!(!is_events_wait(other));
    let send = br#"{"session":"s","request":{"area":"history","command":{"op":"send_message","body":"hi"}}}"#;
    assert!(!is_events_wait(send));
    assert!(!is_events_wait(br#"{"request":{"area":"events","command":{"op":"typing"}}}"#));
    assert!(!is_events_wait(b"not json"));
}

#[test]
fn version_check_is_unversioned_and_matches_the_served_shell() {
    let (mime, data, _, immutable) = client_file("/client/version.json", false).unwrap();
    assert!(mime.starts_with("application/json") && !immutable);
    let info: serde_json::Value = serde_json::from_slice(data).unwrap();
    assert_eq!(info["build"], build().version);
    assert_eq!(info["windows"], env!("NOISE_DESKTOP_VERSION"));
    assert!(client_file(&format!("/client/v/{}/client/version.json", build().version), false).is_none());
    assert!(!std::str::from_utf8(&build().worker).unwrap().lines().next().unwrap().contains("/client/version.json"));
}

#[test]
fn the_hooked_page_names_its_build_and_its_worker_installs() {
    let version = &build().version;
    let page = std::str::from_utf8(&build().hooked_page).unwrap();
    assert!(page.contains(&format!("<head>{TEST_HOOKS_MARK}")), "first in the head");
    assert!(page.contains(&format!(r#"<meta name="noise-build" content="{version}">"#)));
    assert_eq!(build().hooked_page, with_test_hooks(&build().page));
    // The mark is not a script: the page's CSP hash still holds.
    assert_eq!(inline_script(&build().hooked_page), inline_script(&build().page));
    let shell = |worker: &[u8]| -> serde_json::Value {
        let head = std::str::from_utf8(worker).unwrap().lines().next().unwrap();
        let json = head
            .strip_prefix("self.NOISE_SHELL = ")
            .and_then(|h| h.strip_suffix(';'))
            .unwrap();
        serde_json::from_str(json).unwrap()
    };
    let (plain, hooked) = (shell(&build().worker), shell(&build().hooked_worker));
    assert_eq!(hooked["version"], plain["version"]);
    assert_eq!(hooked["files"], plain["files"]);
    let page_hash =
        crate::hex_lower(ring::digest::digest(&ring::digest::SHA256, &build().hooked_page).as_ref());
    assert_eq!(hooked["hashes"][CLIENT_PAGE].as_str(), Some(page_hash.as_str()));
    for &(path, _, _) in ASSETS.iter().filter(|(path, _, _)| *path != CLIENT_PAGE) {
        assert_eq!(hooked["hashes"][path], plain["hashes"][path], "{path}");
    }
}

fn is_lowercase_hex(value: &str) -> bool {
    value
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Every root-relative `href="/..."` and `src="/..."` attribute value in an HTML document.
fn root_relative_refs(html: &str) -> Vec<&str> {
    let mut refs = Vec::new();
    for attr in ["href=\"/", "src=\"/"] {
        let mut rest = html;
        while let Some(at) = rest.find(attr) {
            let after = &rest[at + attr.len() - 1..];
            let end = after.find('"').expect("closing quote for attribute");
            refs.push(&after[..end]);
            rest = &after[end + 1..];
        }
    }
    refs
}

#[test]
fn the_worker_names_its_shell_and_version() {
    let script = std::str::from_utf8(&build().worker).unwrap();
    let (head, rest) = script.split_once('\n').unwrap();
    let json = head
        .strip_prefix("self.NOISE_SHELL = ")
        .and_then(|h| h.strip_suffix(';'))
        .unwrap();
    let shell: serde_json::Value = serde_json::from_str(json).unwrap();
    let version = shell["version"].as_str().unwrap();
    assert_eq!(version.len(), 16);
    assert!(is_lowercase_hex(version), "{version}");
    let files: Vec<&str> = ASSETS.iter().map(|(path, _, _)| *path).collect();
    assert_eq!(shell["files"], serde_json::json!(files));
    assert_eq!(version, build().version);
    let hashes = shell["hashes"].as_object().unwrap();
    assert_eq!(hashes.len(), ASSETS.len());
    for &(path, _, _) in ASSETS {
        // The bytes served: the page and manifest as rewritten, every other file as written.
        let (_, data, _, immutable) = client_file(path, false).unwrap();
        assert!(!immutable, "{path} unversioned must not be immutable");
        let want = crate::hex_lower(ring::digest::digest(&ring::digest::SHA256, data).as_ref());
        assert_eq!(hashes[path].as_str(), Some(want.as_str()), "{path}");
        if path != CLIENT_PAGE {
            let at = format!("{BUILD_PREFIX}{version}{path}");
            let (_, vdata, _, vimmutable) = client_file(&at, false).unwrap();
            assert_eq!(vdata, data, "{at}");
            assert!(vimmutable, "{at} versioned must be immutable");
        }
    }
    assert_eq!(
        hashes[CLIENT_PAGE].as_str().unwrap(),
        crate::hex_lower(ring::digest::digest(&ring::digest::SHA256, &build().page).as_ref())
    );
    assert_eq!(
        hashes[MANIFEST_PATH].as_str().unwrap(),
        crate::hex_lower(ring::digest::digest(&ring::digest::SHA256, &build().manifest).as_ref())
    );
    let raw_manifest = browser_asset(MANIFEST_PATH).unwrap().1;
    assert_ne!(
        &build().manifest[..],
        raw_manifest,
        "manifest must be rewritten with versioned asset URLs"
    );
    assert_eq!(rest.as_bytes(), include_bytes!("../browser/sw.js"));
    assert_eq!(build().worker.as_ptr(), build().worker.as_ptr());
    assert_eq!(build().page.as_ptr(), build().page.as_ptr());
    assert_eq!(build().manifest.as_ptr(), build().manifest.as_ptr());
}

#[test]
fn build_version_is_deterministic_and_byte_sensitive() {
    let base_a = build_version(
        [
            ("/client/", "text/html; charset=utf-8", b"<html></html>".as_slice()),
            ("/client/app.mjs", "text/javascript", b"console.log(1);".as_slice()),
        ],
        b"// sw",
    );
    let base_b = build_version(
        [
            ("/client/", "text/html; charset=utf-8", b"<html></html>".as_slice()),
            ("/client/app.mjs", "text/javascript", b"console.log(1);".as_slice()),
        ],
        b"// sw",
    );
    assert_eq!(base_a, base_b);
    assert_eq!(base_a.len(), 16);
    assert!(is_lowercase_hex(&base_a), "{base_a}");

    // Any change in file bytes, MIME type, path or worker source changes the version.
    let diff_bytes = build_version(
        [
            ("/client/", "text/html; charset=utf-8", b"<html></html>".as_slice()),
            ("/client/app.mjs", "text/javascript", b"console.log(2);".as_slice()),
        ],
        b"// sw",
    );
    let diff_mime = build_version(
        [
            ("/client/", "text/html; charset=utf-8", b"<html></html>".as_slice()),
            ("/client/app.mjs", "application/javascript", b"console.log(1);".as_slice()),
        ],
        b"// sw",
    );
    let diff_path = build_version(
        [
            ("/client/", "text/html; charset=utf-8", b"<html></html>".as_slice()),
            ("/client/app2.mjs", "text/javascript", b"console.log(1);".as_slice()),
        ],
        b"// sw",
    );
    let diff_worker = build_version(
        [
            ("/client/", "text/html; charset=utf-8", b"<html></html>".as_slice()),
            ("/client/app.mjs", "text/javascript", b"console.log(1);".as_slice()),
        ],
        b"// sw2",
    );
    for (label, changed) in [
        ("bytes", diff_bytes),
        ("mime", diff_mime),
        ("path", diff_path),
        ("worker", diff_worker),
    ] {
        assert_ne!(changed, base_a, "changing {label} must change the build version");
        assert_eq!(changed.len(), 16);
        assert!(is_lowercase_hex(&changed), "{changed}");
    }
}

#[test]
fn the_page_names_its_build() {
    let version = &build().version;
    let page = std::str::from_utf8(&build().page).unwrap();
    assert!(page.contains(&format!(r#"<meta name="noise-build" content="{version}">"#)));
    assert!(!page.contains(BUILD_META));
    // No shell file at its unversioned path; no double-rewritten prefix.
    for &(path, _, _) in ASSETS.iter().filter(|(path, _, _)| *path != CLIENT_PAGE) {
        assert!(!page.contains(&format!("\"{path}\"")), "{path}");
    }
    assert!(
        !page.contains(&format!("{BUILD_PREFIX}{version}{BUILD_PREFIX}")),
        "double-rewritten build prefix"
    );
    let prefix = format!("\"{BUILD_PREFIX}{version}");
    let named: Vec<&str> = page
        .split(&prefix)
        .skip(1)
        .map(|rest| rest.split('"').next().unwrap())
        .collect();
    assert!(named.len() >= 12, "{named:?}");
    for path in &named {
        assert!(browser_asset(path).is_some() && *path != CLIENT_PAGE, "{path}");
    }
    for path in [
        "/client/app.mjs",
        "/client/pwa.mjs",
        "/client/tokens.css",
        "/client/manifest.webmanifest",
    ] {
        assert!(named.contains(&path), "{path}");
    }
    // Every root-relative href/src in the served page resolves through client_file at this build's address.
    let refs = root_relative_refs(page);
    assert_eq!(refs.len(), named.len(), "{refs:?}");
    let version_prefix = format!("{BUILD_PREFIX}{version}");
    for href in refs {
        let file = href
            .strip_prefix(&version_prefix)
            .unwrap_or_else(|| panic!("unversioned reference in served page: {href}"));
        assert!(browser_asset(file).is_some() && file != CLIENT_PAGE, "{href}");
        assert!(client_file(href, false).is_some(), "{href}");
    }
    // No unversioned client or offline path left anywhere in quotes.
    let stripped = page.replace(&prefix, "");
    assert!(!stripped.contains("\"/client/"), "an unversioned client address");
    assert!(!stripped.contains("\"/offline.mjs\""), "an unversioned offline.mjs address");
}

#[test]
fn the_page_allows_its_one_inline_script() {
    let page = std::str::from_utf8(&build().page).unwrap();
    assert_eq!(
        page.matches("<script>").count(),
        1,
        "one inline script, the shell fallback"
    );
    // Every other <script ...> tag must be an external script with src=.
    for open in page.split("<script").skip(1) {
        let tag = open.split('>').next().unwrap();
        assert!(
            tag.is_empty() || tag.contains(" src=\""),
            "unexpected inline <script{tag}>"
        );
    }
    let script = inline_script(&build().page);
    assert!(!script.contains(&b'\r'));
    let text = std::str::from_utf8(&script).unwrap();
    assert!(
        text.contains("build-gone") && text.contains("location.reload()"),
        "{text}"
    );
    let hash = BASE64.encode(ring::digest::digest(&ring::digest::SHA256, &script).as_ref());
    let csp = &build().csp;
    assert!(
        csp.contains(&format!("script-src 'self' 'wasm-unsafe-eval' 'sha256-{hash}';")),
        "{csp}"
    );
    assert!(!csp.contains('{'), "{csp}");
    // Line breaks (CRLF, lone CR, LF) are hashed as the HTML parser reads them (LF).
    assert_eq!(inline_script(b"<p><script>a\r\nb\rc\n</script>"), b"a\nb\nc\n");
}

#[test]
fn the_manifest_rewrites_shell_urls_and_keeps_identity() {
    let version = &build().version;
    let raw_bytes = browser_asset(MANIFEST_PATH).unwrap().1;
    let raw: serde_json::Value = serde_json::from_slice(raw_bytes).unwrap();
    let served: serde_json::Value = serde_json::from_slice(&build().manifest).unwrap();

    // Install identity fields stay unchanged.
    for key in ["id", "start_url", "scope"] {
        assert_eq!(served[key], raw[key], "{key} must stay stable");
        assert_eq!(served[key].as_str(), Some(CLIENT_PAGE), "{key}");
    }

    // Every asset URL in the served manifest is versioned under this build and resolves.
    let version_prefix = format!("{BUILD_PREFIX}{version}");
    let icons = served["icons"].as_array().expect("manifest icons");
    assert_eq!(icons.len(), 3, "{icons:?}");
    for icon in icons {
        let src = icon["src"].as_str().expect("icon src");
        let file = src
            .strip_prefix(&version_prefix)
            .unwrap_or_else(|| panic!("unversioned manifest icon src: {src}"));
        assert!(browser_asset(file).is_some() && file != CLIENT_PAGE, "{src}");
        assert!(client_file(src, false).is_some(), "{src}");
    }

    // Walk the entire served manifest: no unversioned shell path remains outside id/start_url/scope.
    fn assert_no_unversioned(value: &serde_json::Value, version_prefix: &str) {
        match value {
            serde_json::Value::Object(map) => {
                for (k, v) in map {
                    if matches!(k.as_str(), "id" | "start_url" | "scope") {
                        continue;
                    }
                    if k == "src" {
                        let s = v.as_str().expect("src string");
                        assert!(
                            s.starts_with(version_prefix),
                            "manifest src not versioned: {s}"
                        );
                        assert!(client_file(s, false).is_some(), "{s}");
                    }
                    assert_no_unversioned(v, version_prefix);
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    assert_no_unversioned(item, version_prefix);
                }
            }
            serde_json::Value::String(s) => {
                assert!(
                    browser_asset(s).is_none() || s == CLIENT_PAGE,
                    "unversioned shell URL left in manifest: {s}"
                );
            }
            _ => {}
        }
    }
    assert_no_unversioned(&served, &version_prefix);

    // Deterministic bytes across calls.
    assert_eq!(rewrite_manifest(raw_bytes, version), build().manifest);
    assert_eq!(
        rewrite_manifest(raw_bytes, version),
        rewrite_manifest(raw_bytes, version)
    );

    // Synthetic manifest with icons, screenshots and shortcuts: shell asset URLs
    // are rewritten while id, start_url, scope, shortcut.url and external URLs stay untouched.
    let sample = serde_json::json!({
        "id": "/client/icon-192.png",
        "start_url": "/client/app.mjs",
        "scope": "/client/",
        "icons": [{ "src": "/client/icon-192.png", "sizes": "192x192" }],
        "screenshots": [
            { "src": "/client/icon-512.png", "sizes": "512x512" },
            { "src": "https://example.invalid/shot.png", "sizes": "512x512" }
        ],
        "shortcuts": [{
            "name": "Open",
            "url": "/client/",
            "icons": [{ "src": "/client/icon-maskable-512.png", "sizes": "512x512" }]
        }]
    });
    let sample_bytes = serde_json::to_vec(&sample).unwrap();
    let rewritten_a = rewrite_manifest(&sample_bytes, "0123456789abcdef");
    let rewritten_b = rewrite_manifest(&sample_bytes, "0123456789abcdef");
    assert_eq!(rewritten_a, rewritten_b);
    let parsed: serde_json::Value = serde_json::from_slice(&rewritten_a).unwrap();
    assert_eq!(parsed["id"], "/client/icon-192.png");
    assert_eq!(parsed["start_url"], "/client/app.mjs");
    assert_eq!(parsed["scope"], "/client/");
    assert_eq!(
        parsed["icons"][0]["src"],
        "/client/v/0123456789abcdef/client/icon-192.png"
    );
    assert_eq!(
        parsed["screenshots"][0]["src"],
        "/client/v/0123456789abcdef/client/icon-512.png"
    );
    assert_eq!(
        parsed["screenshots"][1]["src"],
        "https://example.invalid/shot.png"
    );
    assert_eq!(parsed["shortcuts"][0]["url"], "/client/");
    assert_eq!(
        parsed["shortcuts"][0]["icons"][0]["src"],
        "/client/v/0123456789abcdef/client/icon-maskable-512.png"
    );
}

#[test]
fn a_build_serves_only_its_own_files() {
    let version = &build().version;
    let at = |path: &str| format!("{BUILD_PREFIX}{version}{path}");
    for &(path, _, _) in ASSETS.iter().filter(|(path, _, _)| *path != CLIENT_PAGE) {
        let expected = if path == MANIFEST_PATH {
            Some((browser_asset(path).unwrap().0, &build().manifest[..]))
        } else {
            browser_asset(path)
        };
        let versioned = client_file(&at(path), false).map(|(m, b, _, imm)| {
            assert!(imm, "{path} versioned must be immutable");
            (m, b)
        });
        assert_eq!(versioned, expected, "{path}");
        // Unversioned, for pages of older releases.
        let unversioned = client_file(path, false).map(|(m, b, _, imm)| {
            assert!(!imm, "{path} unversioned must not be immutable");
            (m, b)
        });
        assert_eq!(unversioned, expected, "{path}");
    }
    let other = if version.starts_with('0') { "1" } else { "0" }.repeat(16);
    let upper = version.to_ascii_uppercase();
    let mut refused = vec![
        format!("{BUILD_PREFIX}{other}/client/app.mjs"),
        format!("{BUILD_PREFIX}{other}/offline.mjs"),
        at(CLIENT_PAGE),
        at("/client/sw.js"),
        at("/client/nothing.mjs"),
        format!("{BUILD_PREFIX}{version}"),
        format!("{BUILD_PREFIX}{version}/"),
        format!("{BUILD_PREFIX}{}/client/app.mjs", &version[..15]),
        format!("{BUILD_PREFIX}{version}0/client/app.mjs"),
        BUILD_PREFIX.to_owned(),
    ];
    if upper != *version {
        refused.push(format!("{BUILD_PREFIX}{upper}/client/app.mjs"));
    }
    for path in refused {
        assert!(client_file(&path, false).is_none(), "{path}");
    }
    assert_eq!(client_file(CLIENT_PAGE, false).unwrap().1, &build().page[..]);
    assert_eq!(
        client_file(SERVICE_WORKER_PATH, false).unwrap().1,
        &build().worker[..]
    );
}

#[test]
fn pre_auth_tracker_buckets_ipv6_by_slash_64() {
    let tracker = PreAuthTracker::new(2);
    let a: IpAddr = "2001:db8:1234:5678::1".parse().unwrap();
    let b: IpAddr = "2001:db8:1234:5678:abcd:ef01:2345:6789".parse().unwrap();
    let c: IpAddr = "2001:db8:1234:5678::ffff".parse().unwrap();
    let other_subnet: IpAddr = "2001:db8:1234:5679::1".parse().unwrap();

    let g1 = tracker.try_acquire(a).expect("1st in /64");
    let g2 = tracker.try_acquire(b).expect("2nd in same /64");
    assert!(
        tracker.try_acquire(c).is_none(),
        "3rd address in same /64 must share the bucket and be capped"
    );
    let g_other = tracker
        .try_acquire(other_subnet)
        .expect("different /64 gets its own bucket");
    drop((g1, g2));
    assert!(
        tracker.try_acquire(c).is_some(),
        "releasing guards frees the /64 bucket"
    );
    drop(g_other);
}

#[test]
fn loopback_and_private_peer_classification() {
    for exempt in [
        "127.0.0.1",
        "127.0.1.5",
        "10.0.0.1",
        "172.18.0.2",
        "192.168.1.50",
        "169.254.1.2",
        "::1",
        "::ffff:172.18.0.2",
        "::ffff:127.0.0.1",
        "fd12:3456:789a::1",
        "fe80::1",
    ] {
        let ip: IpAddr = exempt.parse().unwrap();
        assert!(is_loopback_or_private(ip), "{exempt} should be exempt");
    }
    for public in ["8.8.8.8", "1.1.1.1", "203.0.113.5", "2001:db8::1", "::ffff:203.0.113.5"] {
        let ip: IpAddr = public.parse().unwrap();
        assert!(!is_loopback_or_private(ip), "{public} should be public");
    }
}

#[tokio::test]
async fn downloads_hash_cache_reuses_digest_and_revalidates_on_change() {
    use std::time::{Duration, SystemTime};

    // Filename validation edge cases.
    for valid in ["Noise-Setup.exe", "Noise-Windows-x64.msi", "a_b-1.0.bin"] {
        assert!(downloads::is_valid_download_name(valid), "{valid}");
    }
    for invalid in [
        "",
        ".",
        "..",
        "a..b",
        "../x",
        "sub/x",
        "sub\\x",
        "%2e%2e",
        "manifest.json",
        "has space.exe",
        "nonascii-\u{00e9}.exe",
    ] {
        assert!(!downloads::is_valid_download_name(invalid), "{invalid}");
    }

    let dir = tempfile::TempDir::new().unwrap();
    let payload_a = b"installer payload v1";
    let sha_a = crate::hex_lower(ring::digest::digest(&ring::digest::SHA256, payload_a).as_ref());
    let file_path = dir.path().join("Noise-Setup.exe");
    std::fs::write(&file_path, payload_a).unwrap();
    let manifest_path = dir.path().join("manifest.json");
    let manifest = serde_json::json!({
        "version": "2.0.0-rc.7",
        "files": [{
            "name": "Noise-Setup.exe",
            "kind": "setup",
            "size": payload_a.len(),
            "sha256": sha_a,
        }]
    });
    std::fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();

    let store = Downloads::new(dir.path().to_path_buf());
    assert!(store.has_route("/download/Noise-Setup.exe").await);
    assert_eq!(store.hash_computations.load(Ordering::Relaxed), 1);

    // Repeated requests with unchanged (mtime, size) reuse the cached hash.
    assert!(store.has_route("/download/Noise-Setup.exe").await);
    assert!(store.has_route("/download/Noise-Setup.exe").await);
    assert_eq!(
        store.hash_computations.load(Ordering::Relaxed),
        1,
        "unchanged file must not be rehashed"
    );

    // Same-size overwrite with a newer mtime invalidates the cache and fails hash check.
    let payload_b = b"installer payload v2";
    assert_eq!(payload_a.len(), payload_b.len());
    std::fs::write(&file_path, payload_b).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&file_path)
        .unwrap()
        .set_modified(SystemTime::now() + Duration::from_secs(5))
        .unwrap();
    assert!(!store.has_route("/download/Noise-Setup.exe").await);
    assert_eq!(
        store.hash_computations.load(Ordering::Relaxed),
        2,
        "mtime change must trigger rehashing"
    );
}

#[tokio::test]
async fn stalled_download_times_out_via_stream_idle_timeout() {
    let dir = tempfile::TempDir::new().unwrap();
    let payload: Vec<u8> = (0..256 * 1024).map(|i| (i % 251) as u8).collect();
    let sha = crate::hex_lower(ring::digest::digest(&ring::digest::SHA256, &payload).as_ref());
    std::fs::write(dir.path().join("Noise-Setup.exe"), &payload).unwrap();
    let manifest = serde_json::json!({
        "version": "2.0.0-rc.7",
        "files": [{
            "name": "Noise-Setup.exe",
            "kind": "setup",
            "size": payload.len(),
            "sha256": sha,
        }]
    });
    std::fs::write(
        dir.path().join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();

    // Small duplex buffer so writes stall once client stops draining.
    let (mut client, server) = tokio::io::duplex(64);
    let in_flight = Arc::new(Semaphore::new(1));
    let (stop_tx, stop_rx) = watch::channel(false);
    let tasks = Arc::new(HttpTasks::default());
    let policy = Policy {
        server_pin: None,
        tls: false,
        peer_ip: IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        trusted_proxies: Arc::from([]),
        origins: Arc::from([]),
        in_flight: in_flight.clone(),
        tasks: Arc::downgrade(&tasks),
        test_hooks: false,
        downloads: Some(Arc::new(Downloads::new(dir.path().to_path_buf()))),
        attachments: None,
        auth: ConnectionAuth::default(),
        max_connection_age: Duration::from_secs(60),
        stream_idle_timeout: Duration::from_millis(180),
    };
    let conn_task = tokio::spawn(connection(
        server,
        |_ip, _origin, _req| async { Reply::bytes(Vec::new()) },
        policy,
        stop_rx,
    ));

    let started = Instant::now();
    let req = "GET /download/Noise-Setup.exe HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
    client.write_all(req.as_bytes()).await.unwrap();
    // Do not read the body: connection must terminate via stream_idle_timeout.
    timeout(Duration::from_secs(3), conn_task)
        .await
        .expect("stalled download must time out via stream_idle_timeout")
        .unwrap();
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(140) && elapsed < Duration::from_secs(3),
        "unexpected stall timeout duration: {elapsed:?}"
    );
    drop((client, stop_tx));
    let deadline = Instant::now() + Duration::from_secs(1);
    while in_flight.available_permits() == 0 && Instant::now() < deadline {
        sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(in_flight.available_permits(), 1);
}

#[test]
fn resolve_client_ip_only_trusts_forwarded_headers_from_configured_proxies() {
    let proxy: IpAddr = "172.18.0.2".parse().unwrap();
    let other_peer: IpAddr = "198.51.100.9".parse().unwrap();
    let trusted = vec![IpNet::parse("172.16.0.0/12").unwrap()];

    let mut headers = HeaderMap::new();
    headers.insert(
        "x-forwarded-for",
        HeaderValue::from_static("1.2.3.4, 203.0.113.50, 172.18.0.5"),
    );

    let tasks = HttpTasks::default();
    tasks.observe_forwarding(proxy, &HeaderMap::new(), &[]);
    tasks.observe_forwarding(proxy, &headers, &trusted);
    assert!(!tasks.ignored_forwarding.load(Ordering::Relaxed));
    tasks.observe_forwarding(proxy, &headers, &[]);
    assert!(tasks.ignored_forwarding.load(Ordering::Relaxed));
    let public = HttpTasks::default();
    public.observe_forwarding(other_peer, &headers, &trusted);
    assert!(public.ignored_forwarding.load(Ordering::Relaxed));
    assert!(
        !HttpTasks::default()
            .ignored_forwarding
            .load(Ordering::Relaxed)
    );
    // Without trusted_proxies configured, forwarded headers are ignored even from private peers.
    assert_eq!(resolve_client_ip(proxy, &headers, &[]), proxy);
    // Untrusted peer cannot spoof X-Forwarded-For even when trusted_proxies is set.
    assert_eq!(resolve_client_ip(other_peer, &headers, &trusted), other_peer);
    // Trusted proxy picks rightmost non-trusted IP (immune to left-side client spoofing).
    assert_eq!(
        resolve_client_ip(proxy, &headers, &trusted),
        "203.0.113.50".parse::<IpAddr>().unwrap()
    );

    // X-Real-IP fallback when X-Forwarded-For is absent.
    let mut real_ip_headers = HeaderMap::new();
    real_ip_headers.insert("x-real-ip", HeaderValue::from_static("2001:db8::42"));
    assert_eq!(
        resolve_client_ip(proxy, &real_ip_headers, &trusted),
        "2001:db8::42".parse::<IpAddr>().unwrap()
    );
    assert_eq!(resolve_client_ip(proxy, &real_ip_headers, &[]), proxy);
}

#[tokio::test]
async fn root_and_client_redirect_and_tls_sets_hsts() {
    for (tls, expect_hsts) in [(false, false), (true, true)] {
        for path in ["/", "/client"] {
            let (mut client, server) = tokio::io::duplex(4096);
            let (_stop_tx, stop_rx) = watch::channel(false);
            let tasks = Arc::new(HttpTasks::default());
            let policy = Policy {
                server_pin: None,
                tls,
                peer_ip: IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                trusted_proxies: Arc::from([]),
                origins: Arc::from([]),
                in_flight: Arc::new(Semaphore::new(4)),
                tasks: Arc::downgrade(&tasks),
                test_hooks: false,
                downloads: None,
                attachments: None,
                auth: ConnectionAuth::default(),
                max_connection_age: MAX_CONNECTION_AGE,
                stream_idle_timeout: STREAM_IDLE_TIMEOUT,
            };
            let conn_task = tokio::spawn(connection(
                server,
                |_ip, _origin, _req| async { Reply::bytes(Vec::new()) },
                policy,
                stop_rx,
            ));
            let req = format!(
                "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
            );
            client.write_all(req.as_bytes()).await.unwrap();
            let mut raw = Vec::new();
            client.read_to_end(&mut raw).await.unwrap();
            conn_task.await.unwrap();
            let text = String::from_utf8(raw).unwrap();
            assert!(
                text.starts_with("HTTP/1.1 302 Found\r\n"),
                "expected 302 for {path}: {text}"
            );
            assert!(
                text.to_ascii_lowercase().contains("\r\nlocation: /client/\r\n"),
                "expected Location: /client/ for {path}: {text}"
            );
            assert_eq!(
                text.to_ascii_lowercase()
                    .contains("\r\nstrict-transport-security: max-age=31536000\r\n"),
                expect_hsts,
                "HSTS mismatch for tls={tls} path={path}: {text}"
            );
        }
    }
}
