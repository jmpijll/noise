use super::*;

pub(super) const VERSION: &str = "0123456789abcdef";
const OTHER: &str = "fedcba9876543210";
const A: &str = "https://a.example";
const B: &str = "https://b.example";

pub(super) fn fixture(version: &str) -> Shell {
    let files: HashMap<String, Vec<u8>> = [
        PAGE,
        "/client/app.mjs",
        "/client/client.css",
        "/client/shell.js",
        "/client/device-session.mjs",
        "/client/pwa.mjs",
        "/offline.mjs",
    ]
    .into_iter()
    .map(|path| {
        let data = if path == PAGE {
            format!(r#"<meta name="noise-build" content="{version}">"#)
        } else {
            format!("/* {path} {version} */")
        };
        (path.to_owned(), data.into_bytes())
    })
    .collect();
    let manifest = Manifest {
        version: version.into(),
        files: files.keys().cloned().collect(),
        hashes: files
            .iter()
            .map(|(path, bytes)| (path.clone(), hash(bytes)))
            .collect(),
    };
    Shell::verified(
        Header {
            manifest,
            csp: "default-src 'self'".into(),
        },
        files,
    )
    .unwrap()
}

#[test]
fn offline_sessions_stop_at_the_saved_deadline() {
    let pin = "A".repeat(64);
    let legacy = serde_json::json!({"pin":pin,"token":"fixture"});
    let deadline = 1_800_000_000_123_i64;
    let mut saved = legacy.clone();
    saved["expiresAt"] = deadline.into();
    let raw = saved.to_string();
    assert_eq!(
        Session::parse(&raw, deadline - 1).unwrap().pin,
        pin.to_lowercase()
    );
    assert!(Session::parse(&raw, deadline).is_none());
    assert!(Session::parse(&raw, deadline + 1).is_none());
    assert!(Session::parse(&legacy.to_string(), deadline).is_some());
    saved["expiresAt"] = "invalid".into();
    assert!(Session::parse(&saved.to_string(), deadline).is_none());
}

#[test]
fn the_manifest_allows_only_static_build_routes() {
    for path in [
        "/api/v1/request",
        "/client/sw.js",
        "/client/version.json",
        "/client/app.mjs?invite=x",
        "/client/#abc",
        "/client/i.png",
        "/client/attachments/f.mjs",
        "https://b.example/client/app.mjs",
        "/client/../offline.mjs",
        "/client/%2e%2e/a.js",
        "/client/anything.webm",
        "/client/v/0123456789abcdef/client/app.mjs",
    ] {
        assert_eq!(mime(path), None, "{path}");
    }
    let mut m = fixture(VERSION).header.manifest;
    assert_eq!(m.route(PAGE), PAGE);
    assert_eq!(
        m.route("/offline.mjs"),
        format!("/client/v/{VERSION}/offline.mjs")
    );
    m.files.push("/client/app.mjs".into());
    assert!(!m.valid());
    m.files.pop();
    m.hashes.remove(PAGE);
    assert!(!m.valid());
    assert!(Manifest::parse(b"self.NOISE_SHELL = {};").is_none());
}

#[test]
fn half_saved_mixed_or_damaged_sets_do_not_open() {
    let mut data = fixture(VERSION).encode().unwrap();
    assert!(Shell::decode(&data).is_some());
    assert!(Shell::decode(&data[..data.len() - 1]).is_none());
    *data.last_mut().unwrap() ^= 1;
    assert!(Shell::decode(&data).is_none());
    let mut set = fixture(VERSION);
    set.header.manifest.version = OTHER.to_owned();
    assert!(Shell::decode(&set.encode().unwrap()).is_none());
    set.header.manifest.version = VERSION.to_owned();
    set.header.csp = "self\r\nSet-Cookie: x".into();
    assert!(Shell::decode(&set.encode().unwrap()).is_none());
    assert!(Shell::verified(fixture(VERSION).header, HashMap::new()).is_none());
}

#[test]
fn cold_start_is_bound_to_the_same_server_and_pin_and_swaps_only_complete_builds() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let pin = "a".repeat(64);
    let save = |origin, version| {
        let update = Update::begin(origin).unwrap();
        update.finish(
            dir,
            Some(stage(dir, origin, &pin, &fixture(version)).unwrap()),
        );
    };
    save(A, VERSION);
    save(B, VERSION);
    let active = read(dir, A, &pin).unwrap();
    assert!(read(dir, A, &"b".repeat(64)).is_none());
    std::fs::copy(file(dir, A), file(dir, "https://c.example")).unwrap();
    assert!(read(dir, "https://c.example", &pin).is_none());
    // Simulate exit before atomic replacement, then install the new build
    // while the offline page still holds a reference to its original files.
    drop(stage(dir, A, &pin, &fixture(OTHER)).unwrap());
    assert_eq!(read(dir, A, &pin).unwrap().header.manifest.version, VERSION);
    save(A, OTHER);
    assert_eq!(read(dir, A, &pin).unwrap().header.manifest.version, OTHER);
    assert_eq!(active.header.manifest.version, VERSION);
    let mut damaged = std::fs::read(file(dir, A)).unwrap();
    *damaged.last_mut().unwrap() ^= 1;
    std::fs::write(file(dir, A), damaged).unwrap();
    assert!(read(dir, A, &pin).is_none());
    assert!(read(dir, B, &pin).is_some());
    let late = Update::begin(B).unwrap();
    let pending = stage(dir, B, &pin, &fixture(OTHER)).unwrap();
    forget_in(dir, B);
    late.finish(dir, Some(pending));
    assert!(!file(dir, B).exists());
    assert!(read(dir, B, &pin).is_none());
}

#[test]
fn requests_stay_on_the_original_page_and_go_online_again_on_reload() {
    let url = format!("{A}{PAGE}");
    let page = Page::new(&url);
    let other = Page::new(&format!("{B}{PAGE}"));
    other.navigation(&format!("{B}{PAGE}"));
    for denied in [
        format!("{url}#invitation"),
        format!("{url}?redirect"),
        format!("{B}{PAGE}"),
    ] {
        page.navigation(&denied);
        assert!(!page.eligible());
    }
    page.navigation(&url);
    assert!(page.eligible());
    assert!(page.response("GET", &url, true).is_none());
    page.arm_checked(
        Saved {
            shell: Arc::new(fixture(VERSION)),
            pin: "a".repeat(64),
        },
        Some(&"b".repeat(64)),
    );
    assert!(page.eligible());
    assert!(page.arm_checked(
        Saved {
            shell: Arc::new(fixture(VERSION)),
            pin: "a".repeat(64)
        },
        Some(&"a".repeat(64))
    ));
    page.navigation(&url);
    assert!(page.response("POST", &url, true).is_none());
    assert!(page.response("GET", &url, false).is_none());
    let (headers, page_bytes) = page.response("GET", &url, true).unwrap();
    assert!(headers.contains("Content-Security-Policy: default-src 'self'"));
    assert!(headers.contains("Cache-Control: no-store"));
    assert_eq!(page_bytes, fixture(VERSION).files[PAGE]);
    assert!(page.response("GET", &url, true).is_none());
    assert!(other.response("GET", &format!("{B}{PAGE}"), true).is_none());
    let script = format!("{url}v/{VERSION}/offline.mjs");
    assert!(page.response("GET", &script, false).is_some());
    for path in [
        "/api/v1/request",
        "/client/version.json",
        "/client/sw.js",
        "/offline.mjs",
        "/client/v/fedcba9876543210/offline.mjs",
        "/client/v/0123456789abcdef/client/",
    ] {
        assert!(page.response("GET", &format!("{A}{path}"), false).is_none());
    }
    assert!(page.response("GET", &script.replace(A, B), false).is_none());
    assert!(
        page.response("GET", &format!("{script}?invite=x"), false)
            .is_none()
    );
    page.navigation(&url);
    assert!(page.response("GET", &script, false).is_none());
    assert!(page.response("GET", &url, true).is_none());
}
