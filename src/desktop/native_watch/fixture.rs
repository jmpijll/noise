//! Real WebView2 -> Watch bridge -> native child -> pinned QUIC -> NVDEC.
//! Run the ignored test binary beside the matching noise-probe.exe.
use super::*;
use crate::{
    accounts,
    client::{self, Login, playback::PlaybackCatalog, publish::member_request},
    desktop::{self, BRIDGE_JS, resolve_ipc_doc},
    frame, identity, product,
    rtc::media,
    transport, web,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use std::time::Instant;
use tao::{
    event::Event,
    event_loop::{ControlFlow, EventLoopBuilder},
    platform::{
        run_return::EventLoopExtRunReturn,
        windows::{EventLoopBuilderExtWindows, WindowExtWindows},
    },
    window::WindowBuilder,
};
use wry::{WebContext, WebViewBuilder, WebViewBuilderExtWindows};

async fn setup(dir: std::path::PathBuf) -> Result<(String, Value)> {
    identity::initialize(&dir)?;
    let invite = accounts::bootstrap(&mut product::open_store(&dir, true)?)?["invite"].clone();
    let endpoint = transport::server("127.0.0.1:0".parse()?, identity::server_config(&dir)?)?;
    let address = endpoint.local_addr()?;
    let pin = identity::fingerprint(&dir.join("client"))?;
    tokio::spawn(async move { product::serve(endpoint, &dir, None).await });
    let mode = transport::NativeTransport::Udp;
    let (ep, conn) = client::connect_with(&address.to_string(), pin, mode).await?;
    let channel = accounts::GENERAL_VOICE;
    let mut invite = invite;
    let mut tokens = Vec::new();
    for name in ["Publisher", "Viewer"] {
        let random: [u8; 32] = ring::rand::generate(&ring::rand::SystemRandom::new())
            .unwrap()
            .expose();
        let token = URL_SAFE_NO_PAD.encode(random);
        let join = json!({"session":null,"request":{"area":"account","command":{
            "op":"join","invite":invite,"join_secret":token,"display_name":name
        }}});
        let reply: Value =
            serde_json::from_slice(&product::request(&conn, &serde_json::to_vec(&join)?).await?)?;
        ensure!(reply["ok"] == true, "synthetic join failed");
        if tokens.is_empty() {
            let expires = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_secs()
                + 3600;
            invite = member_request(
                &conn,
                &token,
                "account",
                json!({"op":"create_invite","expires_at":expires,"max_uses":1}),
            )
            .await?["invite"]
                .clone();
        }
        tokens.push(token);
    }
    member_request(
        &conn,
        &tokens[0],
        "media",
        json!({"channel":channel,"role":{"kind":"video","track":21,"codec":"h264"}}),
    )
    .await?;
    let login = Login {
        address: address.to_string(),
        pin: crate::invite::format_pin(&pin),
        session: tokens.pop().unwrap(),
        invite_hash: String::new(),
        transport: mode,
    };
    let publication = PlaybackCatalog::fetch(&login, channel)
        .await?
        .video_publication(21)?;
    tokio::spawn(async move {
        let _endpoint = ep;
        let keyframe = include_bytes!("../../native_video/decoder/codecs/h264-256x192.h264");
        let mut tick = tokio::time::interval(Duration::from_millis(40));
        for n in 0..750u32 {
            tick.tick().await;
            let data = media::encode_video_codec(
                media::Codec::H264,
                21,
                n as u8,
                n * 3600,
                true,
                keyframe,
            )
            .unwrap();
            if frame::send_video(
                &conn,
                data,
                tokio::time::Instant::now() + Duration::from_secs(2),
            )
            .await
            .is_err()
            {
                break;
            }
        }
    });
    let server = web::WebConfig::new(Some("127.0.0.1:0".parse()?), None)
        .bind()
        .await?;
    let origin = format!("http://{}", server.http_addr().unwrap());
    // Stub only the HTTP endpoint discovery. The actual watch authenticates the
    // session, certificate and exact publication generation on the real host.
    tokio::spawn(server.run_with_peer(
        Some(login.pin.parse()?),
        std::sync::Arc::default(),
        move |_, _, _, _| async move {
            web::Reply::bytes(
                json!({"ok":true,"result":{"native_port":address.port()}})
                    .to_string()
                    .into_bytes(),
            )
        },
        None,
        std::future::pending(),
    ));
    Ok((
        origin,
        json!({"channel":channel,"generation":publication.generation,
        "login":{"pin":login.pin,"session":login.session}}),
    ))
}

#[test]
#[ignore = "requires WebView2 and NVDEC, disposable profile and hidden HWND"]
fn embedded_webview_watch() -> Result<()> {
    ensure!(
        helper::helper().is_some(),
        "run the test binary beside noise-probe.exe"
    );
    let tmp = tempfile::tempdir()?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let (origin, fixture) = rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(10), setup(tmp.path().join("host"))).await
    })??;
    let mut context = WebContext::new(Some(tmp.path().join("wv")));
    let mut events = EventLoopBuilder::<UserEvent>::with_user_event()
        .with_any_thread(true)
        .build();
    let proxy = events.create_proxy();
    let ipc = proxy.clone();
    let load = proxy.clone();
    let window = WindowBuilder::new()
        .with_visible(false)
        .with_inner_size(tao::dpi::LogicalSize::new(720, 420))
        .build(&events)?;
    let page = format!("{origin}/client/");
    let view = WebViewBuilder::new_with_web_context(&mut context)
        .with_additional_browser_args(desktop::BROWSER_ARGS)
        .with_initialization_script(BRIDGE_JS)
        .with_ipc_handler(move |req| {
            let _ = ipc.send_event(UserEvent::Ipc {
                page: 1,
                origin_url: req.uri().to_string(),
                body: req.into_body(),
            });
        })
        .with_on_page_load_handler(move |event, _| {
            if matches!(event, wry::PageLoadEvent::Finished) {
                let _ = load.send_event(UserEvent::NavigationFinished(1));
            }
        })
        .with_bounds(desktop::page_bounds(&window))
        .with_url(&page)
        .build_as_child(&window)?;
    let end = Instant::now() + Duration::from_secs(25);
    let mut watches = Watches::default();
    let script = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/scripts/browser/native-watch-fixture.mjs"
    ))?;
    let (mut placed, mut frames, mut done) = (false, 0, false);
    events.run_return(|event, _, flow| {
        *flow = ControlFlow::WaitUntil(end);
        if Instant::now() >= end {
            *flow = ControlFlow::Exit;
            return;
        }
        let Event::UserEvent(event) = event else {
            return;
        };
        match event {
            UserEvent::NavigationFinished(_)
                if view
                    .url()
                    .ok()
                    .and_then(|u| desktop::config::url_origin(&u))
                    .as_deref()
                    == Some(&origin) =>
            {
                view.evaluate_script(&format!("({script})({fixture})"))
                    .unwrap();
            }
            UserEvent::Ipc {
                body, origin_url, ..
            } => {
                assert_eq!(
                    desktop::streaming::Streaming::classify(&origin_url, &page),
                    Some(crate::share_bridge::DocumentClass::Host)
                );
                let msg: IpcMessage = serde_json::from_str(&body).unwrap();
                println!("watch IPC {}", msg.cmd);
                match msg.cmd.as_str() {
                    "done" | "error" => {
                        done = msg.cmd == "done";
                        if !done {
                            eprintln!("fixture: {}", msg.payload);
                        }
                        if !done {
                            *flow = ControlFlow::Exit;
                        }
                    }
                    "nativeWatchCodecs" => capabilities(&msg, 1, proxy.clone()),
                    "startNativeWatch" | "placeNativeWatch" | "stopNativeWatch" => {
                        let result = watches.command(
                            &msg,
                            desktop::native_hwnd(window.hwnd()),
                            true,
                            origin.clone(),
                            1,
                            proxy.clone(),
                        );
                        if let Err(e) = &result {
                            eprintln!("watch command: {e}");
                        }
                        if msg.cmd == "placeNativeWatch"
                            && result.is_ok()
                            && !msg.payload["layout"].is_null()
                        {
                            let panel = watches.0[0].panel.0;
                            let child = unsafe { GetWindow(panel, GW_CHILD) };
                            let hit = unsafe { SendMessageW(panel, WM_NCHITTEST, None, None) };
                            placed = child.is_ok()
                                && hit.0 == HTTRANSPARENT as isize
                                && !watches.0[0].layout.as_ref().unwrap().holes.is_empty();
                        }
                        resolve_ipc_doc(
                            &view,
                            msg.id,
                            msg.doc.as_deref(),
                            result.is_ok(),
                            &json!(true),
                        );
                    }
                    _ => resolve_ipc_doc(&view, msg.id, msg.doc.as_deref(), false, &Value::Null),
                }
            }
            UserEvent::IpcReply {
                id,
                doc_token,
                ok,
                value,
                ..
            } => resolve_ipc_doc(&view, id, doc_token.as_deref(), ok, &value),
            UserEvent::WatchReleased(token) => released(token),
            UserEvent::WatchUpdate { token, value, .. } => {
                if let Some(update) = watches.update(token, value) {
                    if update["event"] == "frame" {
                        frames += 1;
                    }
                    desktop::dispatch_window_event_for_origin(
                        &view,
                        &origin,
                        "noise-native-watch",
                        &update,
                    );
                }
            }
            _ => {}
        }
        if done && PANELS.with_borrow(|p| p.is_empty()) {
            *flow = ControlFlow::Exit;
        }
    });
    ensure!(
        done && placed
            && frames >= 2
            && watches.0.is_empty()
            && PANELS.with_borrow(|p| p.is_empty()),
        "webview done={done} panel={placed} samples={frames} watches={}",
        watches.0.len()
    );
    Ok(())
}
