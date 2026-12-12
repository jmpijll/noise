//! Outside reachability test for the owner's health page (owner decision 5).
//!
//! The page asks first: the member sees who requested the test and accepts
//! it in a prompt (`health.mjs`), and only then does the page call
//! `reachabilityProbe` with the request's id and the member's session. The
//! app itself accepts the request at the active server's origin and probes
//! only the endpoints that server answers with (see
//! `crate::health::probe`): nothing the page passes in is ever a target.
//! One test at a time, on a background thread; the report goes back to the
//! page, which sends it to the host.
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};

static RUNNING: AtomicBool = AtomicBool::new(false);

/// What the page passed: `{request_id, session}`, for the active server.
pub struct Request {
    pub origin: String,
    pub request_id: i64,
    session: String,
}

impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Request")
            .field("origin", &self.origin)
            .field("request_id", &self.request_id)
            .field("session", &"<redacted>")
            .finish()
    }
}

/// Read the page's payload against the active server's URL. Pure, so it
/// can be unit tested without a window. HTTPS, or plain HTTP only when the
/// server is on this machine.
pub fn request(active_url: &str, payload: &Value) -> Result<Request, String> {
    let url = url::Url::parse(active_url).map_err(|_| "No server is open".to_owned())?;
    let host = url.host_str().ok_or_else(|| "No server is open".to_owned())?;
    match url.scheme() {
        "https" => {}
        "http" if crate::health::loopback_host(host) => {}
        _ => return Err("No server is open".into()),
    }
    let request_id = payload["request_id"]
        .as_i64()
        .filter(|&id| id > 0)
        .ok_or_else(|| "The request could not be read".to_owned())?;
    let session = payload["session"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 512 && s.bytes().all(|b| b.is_ascii_graphic()))
        .ok_or_else(|| "The request could not be read".to_owned())?
        .to_owned();
    Ok(Request {
        origin: url.origin().ascii_serialization(),
        request_id,
        session,
    })
}

/// Accept, probe and call `done` with the report (or an error) on a
/// background thread. Refuses while another test runs.
pub fn start(
    active_url: &str,
    payload: &Value,
    done: impl FnOnce(Result<Value, String>) + Send + 'static,
) -> Result<(), String> {
    let request = request(active_url, payload)?;
    if RUNNING.swap(true, Ordering::SeqCst) {
        return Err("A reachability test is already running".into());
    }
    std::thread::Builder::new()
        .name("noise-reachability".into())
        .spawn(move || {
            struct RunningGuard;
            impl Drop for RunningGuard {
                fn drop(&mut self) {
                    RUNNING.store(false, Ordering::SeqCst);
                }
            }
            let _guard = RunningGuard;
            let result = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| e.to_string())
                .and_then(|rt| rt.block_on(run(&request)));
            drop(_guard);
            done(result);
        })
        .map_err(|e| {
            RUNNING.store(false, Ordering::SeqCst);
            e.to_string()
        })?;
    Ok(())
}

async fn run(request: &Request) -> Result<Value, String> {
    use crate::health::probe;
    let accepted = probe::accept(&request.origin, request.request_id, &request.session)
        .await
        .map_err(|e| e.to_string())?;
    let plan = probe::plan(&request.origin, &accepted)
        .map_err(|e| format!("The server's reply could not be read: {e}"))?;
    Ok(json!(probe::run(&plan, None).await))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_an_id_and_a_session_for_the_open_server() {
        let payload = json!({"request_id": 7, "session": "abc_DEF-123"});
        let read = request("https://afterhours.example/client/", &payload).unwrap();
        assert_eq!((read.origin.as_str(), read.request_id), ("https://afterhours.example", 7));
        // Plain HTTP only to this machine.
        assert!(request("http://127.0.0.1:8080/", &payload).is_ok());
        assert!(request("http://afterhours.example/", &payload).is_err());
        assert!(request("about:blank", &payload).is_err());
        // Endpoints in the payload are not read at all; a bad id or session
        // is refused.
        for bad in [json!({"request_id": 0, "session": "x"}), json!({"request_id": 7}),
            json!({"request_id": 7, "session": "has space"}), json!({"token": "00", "webrtc": "203.0.113.10:1"})] {
            assert!(request("https://afterhours.example/", &bad).is_err(), "{bad}");
        }
        // The session never shows in Debug output.
        assert!(!format!("{read:?}").contains("abc_DEF-123"));
    }
}
