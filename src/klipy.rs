//! Server-side KLIPY GIF search and trending proxy with in-memory TTL caching.
//!
//! Keeps `NOISE_KLIPY_API_KEY` private on the server, avoids exposing client IPs
//! directly to third-party search endpoints, and normalizes KLIPY API v1 payloads
//! into clean HTTPS GIF entries for both Web and Windows Desktop clients.

use std::{
    collections::{HashMap, VecDeque},
    fmt,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use ring::digest::{Context as Sha256Context, SHA256};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

const DEFAULT_BASE_URL: &str = "https://api.klipy.com";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_CACHE_ENTRIES: usize = 128;
const TRENDING_TTL: Duration = Duration::from_secs(120);
const SEARCH_TTL: Duration = Duration::from_secs(300);
const MEMBER_RATE_WINDOW: Duration = Duration::from_secs(10);
const MEMBER_RATE_LIMIT: usize = 12;
const MAX_RATE_TRACKED: usize = 1024;
const MAX_OUTBOUND_CONCURRENT: usize = 8;
const OUTBOUND_ACQUIRE_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy)]
pub struct RateLimited {
    pub retry_after_ms: u64,
}

impl fmt::Display for RateLimited {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("rate_limited")
    }
}

impl std::error::Error for RateLimited {}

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
    cache: Mutex<HashMap<String, CachedPage>>,
    member_limits: Mutex<HashMap<i64, VecDeque<Instant>>>,
    outbound: Arc<Semaphore>,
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

    #[allow(clippy::needless_pass_by_value)] // Public API signature kept stable.
    pub fn new(api_key: Option<String>, base_url: String) -> Self {
        Self {
            api_key: api_key
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            base_url: base_url.trim().trim_end_matches('/').to_owned(),
            cache: Mutex::new(HashMap::new()),
            member_limits: Mutex::new(HashMap::new()),
            outbound: Arc::new(Semaphore::new(MAX_OUTBOUND_CONCURRENT)),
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
        self.fetch_page(member_id, None, page, per_page).await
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
            return self.fetch_page(member_id, None, page, per_page).await;
        }
        let limited: String = trimmed.chars().take(120).collect();
        self.fetch_page(member_id, Some(&limited), page, per_page)
            .await
    }

    async fn fetch_page(
        &self,
        member_id: i64,
        query: Option<&str>,
        page: u32,
        per_page: u32,
    ) -> Result<Value> {
        let page = page.clamp(1, 20);
        let per_page = per_page.clamp(1, 36);
        let envelope = |enabled: bool, has_next: bool, items: Vec<GifItem>| {
            let mut out = json!({
                "enabled": enabled,
                "provider": "klipy",
                "page": page,
                "has_next": has_next,
                "items": items,
            });
            if let Some(q) = query {
                out["query"] = json!(q);
            }
            out
        };
        let Some(ref key) = self.api_key else {
            return Ok(envelope(false, false, Vec::new()));
        };
        self.check_rate_limit(member_id, Instant::now())?;
        let (cache_key, ttl) = match query {
            Some(q) => (
                format!("search:{}:{page}:{per_page}", q.to_lowercase()),
                SEARCH_TTL,
            ),
            None => (format!("trending:{page}:{per_page}"), TRENDING_TTL),
        };
        if let Some(hit) = self.cache_get(&cache_key) {
            return Ok(envelope(true, hit.has_next, hit.items));
        }
        let _permit = tokio::time::timeout(
            OUTBOUND_ACQUIRE_TIMEOUT,
            self.outbound.clone().acquire_owned(),
        )
        .await
        .map_err(|_| anyhow!("server busy"))?
        .map_err(|_| anyhow!("server stopping"))?;
        if let Some(hit) = self.cache_get(&cache_key) {
            return Ok(envelope(true, hit.has_next, hit.items));
        }
        let cid = anonymous_customer_id(member_id);
        let url = match query {
            Some(q) => format!(
                "{}/api/v1/{}/gifs/search?q={}&page={}&per_page={}&customer_id={}",
                self.base_url,
                encode_component(key),
                encode_component(q),
                page,
                per_page,
                cid
            ),
            None => format!(
                "{}/api/v1/{}/gifs/trending?page={}&per_page={}&customer_id={}",
                self.base_url,
                encode_component(key),
                page,
                per_page,
                cid
            ),
        };
        let body = self.fetch_json(&url).await?;
        let (items, has_next) = parse_klipy_response(&body);
        self.cache_put(cache_key, items.clone(), has_next, ttl);
        Ok(envelope(true, has_next, items))
    }

    fn check_rate_limit(&self, member_id: i64, now: Instant) -> Result<()> {
        let mut limits = self.member_limits.lock().unwrap();
        let cutoff = now.checked_sub(MEMBER_RATE_WINDOW);
        if limits.len() >= MAX_RATE_TRACKED && !limits.contains_key(&member_id) {
            limits.retain(|_, q| {
                while let Some(&front) = q.front() {
                    if cutoff.is_some_and(|c| front <= c) {
                        q.pop_front();
                    } else {
                        break;
                    }
                }
                !q.is_empty()
            });
            if limits.len() >= MAX_RATE_TRACKED
                && let Some(evict) = limits
                    .iter()
                    .min_by_key(|(_, q)| q.back().copied())
                    .map(|(k, _)| *k)
            {
                limits.remove(&evict);
            }
        }
        let q = limits.entry(member_id).or_default();
        while let Some(&front) = q.front() {
            if cutoff.is_some_and(|c| front <= c) {
                q.pop_front();
            } else {
                break;
            }
        }
        if q.len() >= MEMBER_RATE_LIMIT {
            let retry_after_ms = q
                .front()
                .map(|oldest| {
                    MEMBER_RATE_WINDOW
                        .saturating_sub(now.saturating_duration_since(*oldest))
                        .as_millis() as u64
                })
                .unwrap_or(1000)
                .max(1);
            return Err(RateLimited { retry_after_ms }.into());
        }
        q.push_back(now);
        Ok(())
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
        fetch_json_with(url, REQUEST_TIMEOUT, MAX_RESPONSE_BYTES).await
    }
}

async fn fetch_json_with(url: &str, timeout: Duration, limit: usize) -> Result<Value> {
    let (status, buf) = crate::health::exchange_opts(
        url,
        crate::health::ExchangeOpts {
            body: None,
            accept: "application/json",
            user_agent: crate::health::NOISE_USER_AGENT,
            limit,
            timeout,
            pin: None,
        },
    )
    .await
    .context("KLIPY request failed")?;
    if status != 200 {
        bail!("KLIPY returned HTTP {status}");
    }
    serde_json::from_slice::<Value>(&buf).context("KLIPY returned invalid JSON")
}

fn anonymous_customer_id(member_id: i64) -> String {
    let mut ctx = Sha256Context::new(&SHA256);
    ctx.update(b"noise-klipy-customer-v1:");
    ctx.update(&member_id.to_le_bytes());
    let digest = ctx.finish();
    crate::hex_lower(&digest.as_ref()[..8])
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
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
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

    #[tokio::test]
    async fn klipy_enforces_user_agent_body_cap_and_timeout() {
        assert_eq!(REQUEST_TIMEOUT, Duration::from_secs(8));
        assert_eq!(MAX_RESPONSE_BYTES, 2 * 1024 * 1024);

        let (port, server) = crate::health::test_serve_ok_and_oversize(
            crate::health::NOISE_USER_AGENT.to_owned(),
            Some("application/json"),
            r#"{"data":[]}"#,
            MAX_RESPONSE_BYTES,
        )
        .await;
        let client = KlipyClient::new(Some("test-key".into()), format!("http://127.0.0.1:{port}"));
        assert_eq!(client.trending(1, 1, 10).await.unwrap()["enabled"], true);
        let err = client.search(1, "big", 1, 10).await.unwrap_err();
        assert!(format!("{err:#}").contains("response too large"), "{err:#}");
        server.await.unwrap();

        let (stall_port, hold) = crate::health::test_serve_stall().await;
        let err = fetch_json_with(
            &format!("http://127.0.0.1:{stall_port}/slow"),
            Duration::from_millis(80),
            MAX_RESPONSE_BYTES,
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("timed out"), "{err:#}");
        hold.abort();
    }

    #[tokio::test]
    async fn klipy_enforces_per_member_rate_limit_and_outbound_concurrency_cap() {
        let (stall_port, hold) = crate::health::test_serve_stall().await;
        let client = Arc::new(KlipyClient::new(
            Some("test-key".into()),
            format!("http://127.0.0.1:{stall_port}"),
        ));

        // Per-member rate limit: MEMBER_RATE_LIMIT requests allowed, next is RateLimited.
        let now = Instant::now();
        for _ in 0..MEMBER_RATE_LIMIT {
            client.check_rate_limit(10, now).unwrap();
        }
        let limited = client.check_rate_limit(10, now).unwrap_err();
        let rl = limited
            .downcast_ref::<RateLimited>()
            .expect("expected klipy::RateLimited");
        assert!(rl.retry_after_ms > 0);
        // Other member is unaffected.
        client.check_rate_limit(11, now).unwrap();
        // Window refills after MEMBER_RATE_WINDOW.
        client.check_rate_limit(10, now + MEMBER_RATE_WINDOW + Duration::from_millis(1)).unwrap();

        // Outbound concurrency cap: occupy all permits, then verify a cache-miss search
        // returns `server busy` promptly instead of waiting for REQUEST_TIMEOUT.
        let permits: Vec<_> = (0..MAX_OUTBOUND_CONCURRENT)
            .map(|_| client.outbound.clone().try_acquire_owned().unwrap())
            .collect();
        let started = Instant::now();
        let err = client.search(99, "overflow", 1, 10).await.unwrap_err();
        assert_eq!(err.to_string(), "server busy");
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(permits);
        hold.abort();
    }
}
