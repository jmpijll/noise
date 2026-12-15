//! Manual Windows graphics check. Uses a disposable WebView2 profile, no
//! desktop hooks, no external site, microphone, speakers or screen capture.

use std::{
    borrow::Cow,
    time::{Duration, Instant},
};
use tao::{
    event::Event,
    event_loop::{ControlFlow, EventLoopBuilder},
    platform::{run_return::EventLoopExtRunReturn, windows::EventLoopBuilderExtWindows},
    window::WindowBuilder,
};
use wry::{WebContext, WebViewBuilder, WebViewBuilderExtWindows, http};

#[test]
fn adapter_response_preserves_old_caps_and_rejects_non_numeric_hints() {
    let caps = "{\"codecs\":[\"h264\"]}\n";
    for (prefix, expected) in [
        ("", None),
        ("webview-adapter null\n", None),
        ("webview-adapter [-1,4294967295]\n", Some((-1, u32::MAX))),
        ("webview-adapter [0,5] --unexpected\n", None),
        ("webview-adapter [0,-1]\n", None),
    ] {
        let (tx, rx) = std::sync::mpsc::channel();
        let line = super::native_share::read_probe(format!("{prefix}{caps}").as_bytes(), tx);
        assert_eq!(line, caps);
        assert_eq!(rx.recv().ok().flatten(), expected);
    }
    // D3D fallback can succeed even if native capture is unavailable.
    let (tx, rx) = std::sync::mpsc::channel();
    let line = super::native_share::read_probe("webview-adapter [0,5]\n".as_bytes(), tx);
    assert!(line.is_empty());
    assert_eq!(rx.recv().unwrap(), Some((0, 5)));
    assert_eq!(super::browser_args(None), super::BROWSER_ARGS);
    assert!(
        super::browser_args(Some((-1, 123)))
            .ends_with("--use-angle=d3d11 --use-adapter-luid=-1,123")
    );
}

#[test]
#[ignore = "opens a synthetic WebView2 video loopback window"]
fn webview_video_loopback() {
    let tmp = tempfile::tempdir().unwrap();
    let mut context = WebContext::new(Some(tmp.path().to_owned()));
    let mut events = EventLoopBuilder::<String>::with_user_event()
        .with_any_thread(true)
        .build();
    let proxy = events.create_proxy();
    let window = WindowBuilder::new()
        .with_title("Noise • synthetic video test")
        .with_inner_size(tao::dpi::LogicalSize::new(480, 300))
        .build(&events)
        .unwrap();
    let adapter = if std::env::var_os("NOISE_TEST_DEFAULT_GRAPHICS").is_some() {
        None
    } else {
        let probe = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("noise-probe.exe");
        let start = Instant::now();
        let mut child = std::process::Command::new(probe)
            .args(["share-caps", "--webview-adapter"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let stdout = child.stdout.take().unwrap();
        let reader = std::thread::spawn(move || {
            super::native_share::read_probe(std::io::BufReader::new(stdout), tx)
        });
        let response = rx.recv_timeout(super::ADAPTER_TIMEOUT.saturating_sub(start.elapsed()));
        let elapsed = start.elapsed();
        let exit = loop {
            if let Some(exit) = child.try_wait().unwrap() {
                break exit;
            }
            if start.elapsed() > Duration::from_secs(10) {
                let _ = child.kill();
                let _ = child.wait();
                panic!("helper did not exit");
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let caps = reader.join().unwrap();
        let hint = response.expect("adapter hint deadline");
        println!("alternate={} after {:?}", hint.is_some(), elapsed);
        assert!(exit.success() || (exit.code() == Some(1) && caps.is_empty()));
        hint
    };
    let args = super::browser_args(adapter);
    let view = WebViewBuilder::new_with_web_context(&mut context)
        .with_additional_browser_args(args)
        .with_ipc_handler(move |req| {
            let _ = proxy.send_event(req.into_body());
        })
        .with_custom_protocol("noise".into(), |_, _| {
            http::Response::builder()
                .status(200)
                .header(http::header::CONTENT_TYPE, "text/html; charset=utf-8")
                .body(Cow::Borrowed(PAGE.as_bytes()))
                .unwrap()
        })
        .with_url("http://noise.localhost/")
        .build(&window)
        .unwrap();
    let end = Instant::now() + Duration::from_secs(30);
    let mut ok = false;
    events.run_return(|event, _, flow| {
        *flow = ControlFlow::WaitUntil(end);
        if let Event::UserEvent(msg) = event {
            println!("{msg}");
            ok = msg == "done";
            if ok || msg.starts_with("error") {
                *flow = ControlFlow::Exit;
            }
        }
        if Instant::now() >= end {
            *flow = ControlFlow::Exit;
        }
    });
    drop(view);
    drop(context);
    assert!(ok);
}

const PAGE: &str = r#"<!DOCTYPE html><body style="background:#151519;color:white;margin:0">
<video autoplay muted playsinline style="width:100%"></video><script>
const post = s=>window.ipc.postMessage(s);
(async()=>{
 const gl=document.createElement('canvas').getContext('webgl');
 const ext=gl?.getExtension('WEBGL_debug_renderer_info');
 const renderer=ext?gl.getParameter(ext.UNMASKED_RENDERER_WEBGL):'';
 post("renderer "+(/Intel/i.test(renderer)?'Intel':/NVIDIA/i.test(renderer)?'NVIDIA':/SwiftShader/i.test(renderer)?'SwiftShader':'other/unavailable'));
 for (const codec of ['H264','H265']) {
   const video={contentType:'video/'+codec,width:2560,height:1440,framerate:60,bitrate:15000000};
   for(const method of ['decodingInfo','encodingInfo']){
     const info=await navigator.mediaCapabilities[method]({type:'webrtc',video}).catch(()=>null);
     post(codec+' '+method+' '+JSON.stringify([info?.supported,info?.powerEfficient]));
   }
 }
 const a=new RTCPeerConnection(),b=new RTCPeerConnection();
 a.onicecandidate=e=>e.candidate&&b.addIceCandidate(e.candidate);
 b.onicecandidate=e=>e.candidate&&a.addIceCandidate(e.candidate);
 const out=document.querySelector('video');
 b.ontrack=e=>out.srcObject=new MediaStream([e.track]);
 const c=document.createElement('canvas');c.width=1280;c.height=720;
 const ctx=c.getContext('2d');let n=0;
 const draw=setInterval(()=>{ctx.fillStyle='#212226';ctx.fillRect(0,0,1280,720);
 ctx.fillStyle='#ffb95a';ctx.fillRect((n++*11)%1280,0,80,720);
 ctx.font='44px sans-serif';ctx.fillText('Noise   /   Generated motion',90,365);},1000/60);
 const stream=c.captureStream(60);
 stream.getVideoTracks()[0].contentHint='motion';
 const t=a.addTransceiver(stream.getVideoTracks()[0],{direction:'sendonly'});
 t.setCodecPreferences(RTCRtpSender.getCapabilities('video').codecs.filter(c=>/^video\/(H264|rtx)$/i.test(c.mimeType)));
 await a.setLocalDescription(await a.createOffer()); await b.setRemoteDescription(a.localDescription);
 await b.setLocalDescription(await b.createAnswer()); await a.setRemoteDescription(b.localDescription);
 const params=t.sender.getParameters();
 params.degradationPreference='maintain-resolution';
 Object.assign(params.encodings[0],{maxFramerate:60,maxBitrate:12000000});
 await t.sender.setParameters(params);
 await new Promise(r=>setTimeout(r,5500));
 for (const pc of [a,b]) {
   const stats=await pc.getStats();
   const s=[...stats.values()].find(s=>s.framesEncoded||s.framesDecoded);
   if (!s || stats.get(s.codecId)?.mimeType.toLowerCase()!=='video/h264') throw Error('missing H264');
   post(JSON.stringify({direction:s.type,frames:s.framesEncoded??s.framesDecoded,fps:s.framesPerSecond,
     powerEfficient:s.powerEfficientEncoder??s.powerEfficientDecoder,width:s.frameWidth,height:s.frameHeight}));
   if(s.frameHeight!==720||s.frameWidth!==1280||!(s.framesPerSecond>=30))throw Error('720p cadence');
 }
 if(out.videoWidth===0||out.currentTime<1)throw Error('playout');
 clearInterval(draw);stream.getTracks().forEach(t=>t.stop());a.close();b.close();post('done');
})().catch(e=>post('error '+e.name+' '+e.message));
</script>"#;
