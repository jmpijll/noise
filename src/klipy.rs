//! Server-side KLIPY GIF search and trending proxy with in-memory TTL caching.
//!
//! Keeps `NOISE_KLIPY_API_KEY` private on the server, avoids exposing client IPs
//! directly to third-party search endpoints, and normalizes KLIPY API v1 payloads
//! into clean HTTPS GIF entries for both Web and Windows Desktop clients.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use http_body_util::{BodyExt, Empty};
use hyper::{Request, StatusCode, Uri};
use hyper_util::rt::TokioIo;
use ring::digest::{Context as Sha256Context, SHA256};
use rustls::{ClientConfig, RootCertStore, pki_types::ServerName};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::{net::TcpStream, time::timeout};
use tokio_rustls::TlsConnector;

const DEFAULT_BASE_URL: &str = "https://api.klipy.com";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_CACHE_ENTRIES: usize = 128;
const TRENDING_TTL: Duration = Duration::from_secs(120);
const SEARCH_TTL: Duration = Duration::from_secs(300);

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct GifItem {
    pub id: String,
    pub title: String,
    pub preview_url: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

#[derive(Clone)]
struct CachedPage {
    expires_at: Instant,
    items: Vec<GifItem>,
    has_next: bool,
}

pub struct KlipyClient {
    api_key: Option<String>,
    base_url: String,
    tls: TlsConnector,
    cache: Mutex<HashMap<String, CachedPage>>,
}

impl KlipyClient {
    pub fn from_env() -> Self {
        let api_key = std::env::var("NOISE_KLIPY_API_KEY")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let base_url = std::env::var("NOISE_KLIPY_BASE_URL")
            .ok()
            .map(|s| s.trim().trim_end_matches('/').to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_owned());
        Self::new(api_key, base_url)
    }

    pub fn new(api_key: Option<String>, base_url: String) -> Self {
        let mut roots = RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let config = ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("default rustls protocol versions are valid")
        .with_root_certificates(roots)
        .with_no_client_auth();
        Self {
            api_key: api_key
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            base_url: base_url.trim().trim_end_matches('/').to_owned(),
            tls: TlsConnector::from(Arc::new(config)),
            cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.api_key.is_some()
    }

    pub fn status(&self) -> Value {
        json!({
            "enabled": self.is_enabled(),
            "provider": "klipy",
        })
    }

    pub async fn trending(&self, member_id: i64, page: u32, per_page: u32) -> Result<Value> {
        let page = page.clamp(1, 20);
        let per_page = per_page.clamp(1, 36);
        let Some(ref key) = self.api_key else {
            return Ok(json!({
                "enabled": false,
                "provider": "klipy",
                "page": page,
                "has_next": false,
                "items": [],
            }));
        };
        let cache_key = format!("trending:{page}:{per_page}");
        if let Some(hit) = self.cache_get(&cache_key) {
            return Ok(json!({
                "enabled": true,
                "provider": "klipy",
                "page": page,
                "has_next": hit.has_next,
                "items": hit.items,
            }));
        }
        let cid = anonymous_customer_id(member_id);
        let url = format!(
            "{}/api/v1/{}/gifs/trending?page={}&per_page={}&customer_id={}",
            self.base_url,
            encode_component(key),
            page,
            per_page,
            cid
        );
        let body = self.fetch_json(&url).await?;
        let (items, has_next) = parse_klipy_response(&body);
        self.cache_put(cache_key, items.clone(), has_next, TRENDING_TTL);
        Ok(json!({
            "enabled": true,
            "provider": "klipy",
            "page": page,
            "has_next": has_next,
            "items": items,
        }))
    }

    pub async fn search(
        &self,
        member_id: i64,
        query: &str,
        page: u32,
        per_page: u32,
    ) -> Result<Value> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return self.trending(member_id, page, per_page).await;
        }
        let limited: String = trimmed.chars().take(120).collect();
        let page = page.clamp(1, 20);
        let per_page = per_page.clamp(1, 36);
        let Some(ref key) = self.api_key else {
            return Ok(json!({
                "enabled": false,
                "provider": "klipy",
                "query": limited,
                "page": page,
                "has_next": false,
                "items": [],
            }));
        };
        let normalized = limited.to_lowercase();
        let cache_key = format!("search:{normalized}:{page}:{per_page}");
        if let Some(hit) = self.cache_get(&cache_key) {
            return Ok(json!({
                "enabled": true,
                "provider": "klipy",
                "query": limited,
                "page": page,
                "has_next": hit.has_next,
                "items": hit.items,
            }));
        }
        let cid = anonymous_customer_id(member_id);
        let url = format!(
            "{}/api/v1/{}/gifs/search?q={}&page={}&per_page={}&customer_id={}",
            self.base_url,
            encode_component(key),
            encode_component(&limited),
            page,
            per_page,
            cid
        );
        let body = self.fetch_json(&url).await?;
        let (items, has_next) = parse_klipy_response(&body);
        self.cache_put(cache_key, items.clone(), has_next, SEARCH_TTL);
        Ok(json!({
            "enabled": true,
            "provider": "klipy",
            "query": limited,
            "page": page,
            "has_next": has_next,
            "items": items,
        }))
    }

    fn cache_get(&self, key: &str) -> Option<CachedPage> {
        let mut cache = self.cache.lock().unwrap();
        let now = Instant::now();
        if let Some(entry) = cache.get(key) {
            if entry.expires_at > now {
                return Some(entry.clone());
            }
            cache.remove(key);
        }
        None
    }

    fn cache_put(&self, key: String, items: Vec<GifItem>, has_next: bool, ttl: Duration) {
        let mut cache = self.cache.lock().unwrap();
        let now = Instant::now();
        cache.retain(|_, v| v.expires_at > now);
        if cache.len() >= MAX_CACHE_ENTRIES
            && let Some(oldest_key) = cache
                .iter()
                .min_by_key(|(_, v)| v.expires_at)
                .map(|(k, _)| k.clone())
        {
            cache.remove(&oldest_key);
        }
        cache.insert(
            key,
            CachedPage {
                expires_at: now + ttl,
                items,
                has_next,
            },
        );
    }

    async fn fetch_json(&self, url: &str) -> Result<Value> {
        let uri: Uri = url
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid KLIPY endpoint URL"))?;
        let scheme = uri.scheme_str().unwrap_or("https");
        let host = uri
            .host()
            .ok_or_else(|| anyhow::anyhow!("missing KLIPY host"))?
            .to_owned();
        let is_https = match scheme {
            "https" => true,
            "http" if host == "127.0.0.1" || host == "localhost" => false,
            _ => bail!("KLIPY endpoint must use HTTPS"),
        };
        let port = uri.port_u16().unwrap_or(if is_https { 443 } else { 80 });
        let host_header = if (is_https && port == 443) || (!is_https && port == 80) {
            host.clone()
        } else {
            format!("{host}:{port}")
        };
        let path_and_query = uri
            .path_and_query()
            .map(|pq| pq.as_str().to_owned())
            .unwrap_or_else(|| "/".to_owned());

        let work = async {
            let tcp = TcpStream::connect((host.as_str(), port))
                .await
                .context("could not connect to KLIPY")?;
            let req = Request::builder()
                .method("GET")
                .uri(&path_and_query)
                .header("Host", &host_header)
                .header("Accept", "application/json")
                .header("Accept-Encoding", "identity")
                .header("Connection", "close")
                .header("User-Agent", concat!("Noise/", env!("CARGO_PKG_VERSION")))
                .body(Empty::<Bytes>::new())
                .map_err(|_| anyhow::anyhow!("failed to construct KLIPY request"))?;

            let resp = if is_https {
                let server_name = ServerName::try_from(host.clone())
                    .map_err(|_| anyhow::anyhow!("invalid KLIPY TLS server name"))?;
                let tls_stream = self
                    .tls
                    .connect(server_name, tcp)
                    .await
                    .context("KLIPY TLS handshake failed")?;
                let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(
                    tls_stream,
                ))
                .await
                .context("KLIPY HTTP handshake failed")?;
                tokio::spawn(async move {
                    let _ = conn.await;
                });
                sender
                    .send_request(req)
                    .await
                    .context("KLIPY request failed")?
            } else {
                let (mut sender, conn) =
                    hyper::client::conn::http1::handshake(TokioIo::new(tcp))
                        .await
                        .context("KLIPY HTTP handshake failed")?;
                tokio::spawn(async move {
                    let _ = conn.await;
                });
                sender
                    .send_request(req)
                    .await
                    .context("KLIPY request failed")?
            };

            let status = resp.status();
            let mut body = resp.into_body();
            let mut buf = Vec::new();
            while let Some(frame) = body.frame().await {
                let frame = frame.context("error reading KLIPY response body")?;
                if let Some(chunk) = frame.data_ref() {
                    if buf.len() + chunk.len() > MAX_RESPONSE_BYTES {
                        bail!("KLIPY response exceeded size limit");
                    }
                    buf.extend_from_slice(chunk);
                }
            }
            if status != StatusCode::OK {
                bail!("KLIPY returned HTTP {}", status.as_u16());
            }
            serde_json::from_slice::<Value>(&buf).context("KLIPY returned invalid JSON")
        };

        timeout(REQUEST_TIMEOUT, work)
            .await
            .map_err(|_| anyhow::anyhow!("KLIPY request timed out"))?
    }
}

fn anonymous_customer_id(member_id: i64) -> String {
    let mut ctx = Sha256Context::new(&SHA256);
    ctx.update(b"noise-klipy-customer-v1:");
    ctx.update(&member_id.to_le_bytes());
    let digest = ctx.finish();
    let mut out = String::with_capacity(16);
    for b in &digest.as_ref()[..8] {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            use std::fmt::Write;
            let _ = write!(&mut out, "%{byte:02X}");
        }
    }
    out
}

fn valid_https_url(val: Option<&Value>) -> Option<String> {
    let s = val?.as_str()?.trim();
    if s.starts_with("https://") && s.len() <= 1024 && !s.chars().any(char::is_whitespace) {
        Some(s.to_owned())
    } else {
        None
    }
}

fn pick_url(candidates: &[Option<&Value>]) -> Option<String> {
    for c in candidates {
        if let Some(url) = valid_https_url(*c) {
            return Some(url);
        }
    }
    None
}

fn parse_dim(val: Option<&Value>) -> Option<u32> {
    val?.as_u64().and_then(|n| u32::try_from(n).ok()).filter(|&n| n > 0 && n <= 8192)
}

pub fn parse_klipy_response(root: &Value) -> (Vec<GifItem>, bool) {
    let (array, has_next) = if let Some(inner) = root.get("data").and_then(Value::as_object) {
        let arr = inner.get("data").and_then(Value::as_array);
        let next = inner
            .get("has_next")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        (arr, next)
    } else {
        let arr = root.get("data").and_then(Value::as_array);
        let next = root
            .get("pagination")
            .and_then(Value::as_object)
            .and_then(|p| {
                let cur = p.get("current_page")?.as_u64()?;
                let tot = p.get("total_pages")?.as_u64()?;
                Some(cur < tot)
            })
            .unwrap_or(false);
        (arr, next)
    };

    let Some(entries) = array else {
        return (Vec::new(), false);
    };

    let mut items = Vec::with_capacity(entries.len());
    for entry in entries {
        // Skip programmatic ad objects if any appear in the feed.
        if entry.get("type").and_then(Value::as_str) == Some("ad") {
            continue;
        }
        let file = entry.get("file");
        let files = entry.get("files");
        let full_url = pick_url(&[
            file.and_then(|f| f.pointer("/hd/gif/url")),
            file.and_then(|f| f.pointer("/md/gif/url")),
            file.and_then(|f| f.pointer("/sm/gif/url")),
            file.and_then(|f| f.pointer("/hd/webp/url")),
            files.and_then(|f| f.pointer("/gif/url")),
            files.and_then(|f| f.pointer("/webp/url")),
        ]);
        let Some(url) = full_url else { continue };
        let preview_url = pick_url(&[
            file.and_then(|f| f.pointer("/sm/gif/url")),
            file.and_then(|f| f.pointer("/sm/webp/url")),
            file.and_then(|f| f.pointer("/xs/gif/url")),
            file.and_then(|f| f.pointer("/xs/webp/url")),
            file.and_then(|f| f.pointer("/md/gif/url")),
            file.and_then(|f| f.pointer("/md/webp/url")),
            entry.pointer("/preview/url"),
            files.and_then(|f| f.pointer("/gif/url")),
            files.and_then(|f| f.pointer("/webp/url")),
        ])
        .unwrap_or_else(|| url.clone());

        let id = match entry.get("id") {
            Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_owned(),
            Some(Value::Number(n)) => n.to_string(),
            _ => entry
                .get("slug")
                .and_then(Value::as_str)
                .unwrap_or("gif")
                .to_owned(),
        };
        let title = entry
            .get("title")
            .and_then(Value::as_str)
            .or_else(|| entry.get("slug").and_then(Value::as_str))
            .unwrap_or("GIF")
            .trim()
            .chars()
            .take(80)
            .collect();

        let width = parse_dim(file.and_then(|f| f.pointer("/hd/gif/width")))
            .or_else(|| parse_dim(file.and_then(|f| f.pointer("/md/gif/width"))))
            .or_else(|| parse_dim(files.and_then(|f| f.pointer("/gif/width"))));
        let height = parse_dim(file.and_then(|f| f.pointer("/hd/gif/height")))
            .or_else(|| parse_dim(file.and_then(|f| f.pointer("/md/gif/height"))))
            .or_else(|| parse_dim(files.and_then(|f| f.pointer("/gif/height"))));

        items.push(GifItem {
            id,
            title,
            preview_url,
            url,
            width,
            height,
        });
    }
    (items, has_next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn parses_nested_klipy_v1_payload_and_skips_ads() {
        let payload = json!({
            "result": true,
            "data": {
                "has_next": true,
                "data": [
                    {
                        "id": 8041071659142944i64,
                        "slug": "hello-hi-662",
                        "title": "Hello Wave",
                        "file": {
                            "hd": { "gif": { "url": "https://static.klipy.com/hd/hello.gif", "width": 480, "height": 270 } },
                            "sm": { "webp": { "url": "https://static.klipy.com/sm/hello.webp", "width": 220, "height": 124 } }
                        }
                    },
                    {
                        "type": "ad",
                        "id": "ad-1",
                        "title": "Sponsored"
                    }
                ]
            }
        });
        let (items, has_next) = parse_klipy_response(&payload);
        assert!(has_next);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "8041071659142944");
        assert_eq!(items[0].title, "Hello Wave");
        assert_eq!(items[0].url, "https://static.klipy.com/hd/hello.gif");
        assert_eq!(
            items[0].preview_url,
            "https://static.klipy.com/sm/hello.webp"
        );
        assert_eq!(items[0].width, Some(480));
        assert_eq!(items[0].height, Some(270));
    }

    #[test]
    fn parses_flat_klipy_payload() {
        let payload = json!({
            "data": [
                {
                    "id": "abc",
                    "title": "Party",
                    "files": { "gif": { "url": "https://static.klipy.com/party.gif", "width": 320, "height": 320 } },
                    "preview": { "url": "https://static.klipy.com/party-sm.webp" }
                }
            ],
            "pagination": { "current_page": 1, "total_pages": 3 }
        });
        let (items, has_next) = parse_klipy_response(&payload);
        assert!(has_next);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].preview_url, "https://static.klipy.com/party-sm.webp");
        assert_eq!(items[0].url, "https://static.klipy.com/party.gif");
    }

    #[tokio::test]
    async fn disabled_client_returns_empty_without_network() {
        let client = KlipyClient::new(None, "https://api.klipy.com".into());
        assert!(!client.is_enabled());
        let res = client.search(7, "cat", 1, 12).await.unwrap();
        assert_eq!(res["enabled"], false);
        assert_eq!(res["items"].as_array().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn mock_klipy_search_encodes_query_and_caches_results() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                hits_srv.fetch_add(1, Ordering::SeqCst);
                let mut req_buf = [0u8; 2048];
                let n = sock.read(&mut req_buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&req_buf[..n]);
                assert!(req_str.contains("/api/v1/test-key-123/gifs/search?q=happy%20cat"));
                let body = r#"{"result":true,"data":{"has_next":false,"data":[{"id":1,"title":"Happy Cat","file":{"hd":{"gif":{"url":"https://static.klipy.com/cat.gif"}},"sm":{"gif":{"url":"https://static.klipy.com/cat-sm.gif"}}}}]}}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let client = KlipyClient::new(
            Some("test-key-123".into()),
            format!("http://127.0.0.1:{}", addr.port()),
        );
        let first = client.search(42, "happy cat", 1, 10).await.unwrap();
        assert_eq!(first["enabled"], true);
        assert_eq!(first["items"][0]["url"], "https://static.klipy.com/cat.gif");
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Second identical search (different case) hits TTL cache without hitting upstream.
        let second = client.search(99, "HAPPY CAT", 1, 10).await.unwrap();
        assert_eq!(second["items"][0]["url"], "https://static.klipy.com/cat.gif");
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        server.abort();
    }
}
