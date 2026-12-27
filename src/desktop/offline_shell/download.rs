//! Fetch only relative static routes over one verified HTTPS connection.
//! No redirects, cookies, browser cache or credentials on the static GETs.
use super::{Header, MAX_FILE, MAX_HEADER, MAX_SET, Manifest, PAGE, Session, Shell, mime};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Request, client::conn::http1, header};
use hyper_util::rt::TokioIo;
use std::collections::HashMap;

#[derive(Debug)]
pub(super) enum Error {
    Refused,
    Incomplete,
}

use Error::{Incomplete, Refused};

pub(super) async fn fetch(origin: &str, session: &Session, version: &str) -> Result<Shell, Error> {
    let url = url::Url::parse(origin).map_err(|_| Incomplete)?;
    if url.scheme() != "https" || url.origin().ascii_serialization() != origin {
        return Err(Incomplete);
    }
    let host = url.host_str().ok_or(Incomplete)?.trim_matches(['[', ']']);
    let name = rustls::pki_types::ServerName::try_from(host.to_owned()).map_err(|_| Incomplete)?;
    let tcp = tokio::net::TcpStream::connect((host, url.port().unwrap_or(443)))
        .await
        .map_err(|_| Incomplete)?;
    let tls = crate::health::web_tls()
        .map_err(|_| Incomplete)?
        .connect(name, tcp)
        .await
        .map_err(|_| Incomplete)?;
    let (sender, connection) = http1::handshake(TokioIo::new(tls))
        .await
        .map_err(|_| Incomplete)?;
    tokio::spawn(connection);
    Client {
        sender,
        authority: &origin["https://".len()..],
    }
    .download(session, version)
    .await
}

struct Client<'a> {
    sender: http1::SendRequest<Full<Bytes>>,
    authority: &'a str,
}

impl Client<'_> {
    async fn request(
        &mut self,
        path: &str,
        session: Option<&Session>,
        max: usize,
    ) -> Result<(hyper::HeaderMap, Vec<u8>), Error> {
        let mut req = Request::builder()
            .uri(path)
            .header(header::HOST, self.authority)
            .header(header::ACCEPT_ENCODING, "identity")
            .header(header::CACHE_CONTROL, "no-cache");
        let body = if let Some(session) = session {
            req = req
                .method("POST")
                .header(header::CONTENT_TYPE, "application/json")
                .header("X-Noise-Server-Pin", &session.pin);
            serde_json::to_vec(&serde_json::json!({
                "session": session.token,
                "request": { "area": "account", "command": { "op": "whoami" } }
            }))
            .map_err(|_| Incomplete)?
        } else {
            Vec::new()
        };
        let request = req
            .body(Full::new(Bytes::from(body)))
            .map_err(|_| Incomplete)?;
        let response = self
            .sender
            .send_request(request)
            .await
            .map_err(|_| Incomplete)?;
        if session.is_some() && matches!(response.status().as_u16(), 401 | 403 | 409) {
            return Err(Refused);
        }
        if response.status() != 200 {
            return Err(Incomplete);
        }
        let (parts, mut stream) = response.into_parts();
        let mut bytes = vec![];
        while let Some(frame) = stream.frame().await {
            if let Some(chunk) = frame.map_err(|_| Incomplete)?.data_ref() {
                if chunk.len() > max - bytes.len() {
                    return Err(Incomplete);
                }
                bytes.extend_from_slice(chunk);
            }
        }
        Ok((parts.headers, bytes))
    }

    async fn verify(&mut self, session: &Session) -> Result<(), Error> {
        // Only the API checks X-Noise-Server-Pin. Verify both the session
        // and the actual host pin before taking any files on this connection.
        let (_, answer) = self
            .request("/api/v1/request", Some(session), 256 * 1024)
            .await?;
        let data: serde_json::Value = serde_json::from_slice(&answer).map_err(|_| Incomplete)?;
        if data["ok"] != true {
            return Err(match data["error"].as_str() {
                Some(
                    "unauthenticated" | "member_removed" | "server_identity_changed" | "forbidden",
                ) => Refused,
                _ => Incomplete,
            });
        }
        if data["result"]["server_pin"] != session.pin {
            return Err(Refused);
        }
        Ok(())
    }

    async fn download(&mut self, session: &Session, version: &str) -> Result<Shell, Error> {
        self.verify(session).await?;
        let (_, worker) = self.request("/client/sw.js", None, MAX_HEADER).await?;
        let manifest = Manifest::parse(&worker).ok_or(Incomplete)?;
        if manifest.version != version {
            return Err(Incomplete);
        }
        let mut files = HashMap::new();
        let mut remaining = MAX_SET;
        let mut csp = String::new();
        for path in &manifest.files {
            let (headers, bytes) = self
                .request(&manifest.route(path), None, remaining.min(MAX_FILE))
                .await?;
            let ty = headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .ok_or(Incomplete)?;
            if ty.split(';').next() != mime(path).and_then(|m| m.split(';').next()) {
                return Err(Incomplete);
            }
            if path == PAGE {
                csp = headers
                    .get(header::CONTENT_SECURITY_POLICY)
                    .and_then(|v| v.to_str().ok())
                    .ok_or(Incomplete)?
                    .to_owned();
            }
            remaining -= bytes.len();
            files.insert(path.clone(), bytes);
        }
        Shell::verified(Header { manifest, csp }, files).ok_or(Incomplete)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{VERSION, fixture};
    use super::*;
    use hyper::{Response, body::Incoming, service::service_fn};
    use std::convert::Infallible;

    // Exercise the real compiled client, including its generated build
    // addresses, CSP, MIME types and manifest. Only the identity reply is
    // synthetic. The test speaks HTTP over a disposable loopback socket.
    #[tokio::test]
    async fn the_hosts_complete_current_client_round_trips() {
        use crate::web::{HttpTasks, Reply, WebConfig};
        let server = WebConfig::new(Some("127.0.0.1:0".parse().unwrap()), None)
            .bind()
            .await
            .unwrap();
        let addr = server.http_addr().unwrap();
        let pin = "f".repeat(64);
        let session = Session {
            pin: pin.clone(),
            token: "fixture".into(),
            expires_at: None,
        };
        let task = tokio::spawn(server.run_with_peer(
            Some(pin.parse().unwrap()),
            std::sync::Arc::new(HttpTasks::default()),
            move |_, _, _, _| {
                let body = serde_json::json!({"ok":true, "result":{"server_pin":pin}});
                async move { Reply::bytes(serde_json::to_vec(&body).unwrap()) }
            },
            None,
            std::future::pending(),
        ));
        let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (sender, connection) = http1::handshake(TokioIo::new(tcp)).await.unwrap();
        tokio::spawn(connection);
        let mut client = Client {
            sender,
            authority: &addr.to_string(),
        };
        let (_, data) = client
            .request("/client/version.json", None, 4096)
            .await
            .unwrap();
        let version = serde_json::from_slice::<serde_json::Value>(&data).unwrap();
        let shell = client
            .download(&session, version["build"].as_str().unwrap())
            .await
            .unwrap();
        let cold = Shell::decode(&shell.encode().unwrap()).unwrap();
        assert_eq!(cold.files, shell.files);
        task.abort();
    }

    async fn attempt(case: &'static str) -> Result<Shell, Error> {
        let session = Session {
            pin: "a".repeat(64),
            token: "temporary-test-token".into(),
            expires_at: None,
        };
        let (client, host) = tokio::io::duplex(16 * 1024);
        let service = service_fn(move |req: Request<Incoming>| async move {
            let response = Response::builder();
            let shell = fixture(VERSION);
            let path = req.uri().path().to_owned();
            let (response, body) = if path == "/api/v1/request" {
                assert_eq!(req.method(), "POST");
                assert_eq!(req.headers()["x-noise-server-pin"], "a".repeat(64));
                let body = req.into_body().collect().await.unwrap().to_bytes();
                let request: serde_json::Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(request["request"]["command"]["op"], "whoami");
                assert_eq!(request["session"], "temporary-test-token");
                let pin = if case == "pin" { "b" } else { "a" }.repeat(64);
                let body = if case == "denied" {
                    serde_json::json!({"ok":false,"error":"unauthenticated"})
                } else {
                    serde_json::json!({"ok":true,"result":{"server_pin":pin}})
                };
                (response, serde_json::to_vec(&body).unwrap())
            } else {
                assert_eq!(req.method(), "GET");
                for key in ["cookie", "authorization", "x-noise-server-pin"] {
                    assert!(!req.headers().contains_key(key));
                }
                if path == "/client/sw.js" {
                    let body = format!(
                        "self.NOISE_SHELL = {};\n// worker source",
                        serde_json::to_string(&shell.header.manifest).unwrap()
                    );
                    (response, body.into_bytes())
                } else if case == "redirect" {
                    (
                        response
                            .status(302)
                            .header("Location", "https://other.example/"),
                        vec![],
                    )
                } else {
                    let key = if path == PAGE {
                        PAGE
                    } else {
                        path.strip_prefix(&format!("/client/v/{VERSION}")).unwrap()
                    };
                    let mut body = shell.files[key].clone();
                    if case == "damaged" && key == "/offline.mjs" {
                        body.pop();
                    }
                    (
                        response
                            .header(header::CONTENT_TYPE, mime(key).unwrap())
                            .header(header::CONTENT_SECURITY_POLICY, "default-src 'self'"),
                        body,
                    )
                }
            };
            Ok::<_, Infallible>(response.body(Full::new(Bytes::from(body))).unwrap())
        });
        let server = tokio::spawn(
            hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(host), service),
        );
        let (sender, connection) = http1::handshake(TokioIo::new(client)).await.unwrap();
        tokio::spawn(connection);
        let result = Client {
            sender,
            authority: "a.example",
        }
        .download(&session, VERSION)
        .await;
        server.abort();
        result
    }

    #[tokio::test]
    async fn a_matching_server_supplies_one_build_and_only_static_files_are_kept() {
        let bytes = attempt("ok").await.unwrap().encode().unwrap();
        for secret in [
            "temporary-test-token",
            "server_pin",
            "worker source",
            "whoami",
        ] {
            assert!(!bytes.windows(secret.len()).any(|w| w == secret.as_bytes()));
        }
        assert!(matches!(attempt("pin").await, Err(Refused)));
        assert!(matches!(attempt("denied").await, Err(Refused)));
        assert!(matches!(attempt("damaged").await, Err(Incomplete)));
        assert!(matches!(attempt("redirect").await, Err(Incomplete)));
    }
}
