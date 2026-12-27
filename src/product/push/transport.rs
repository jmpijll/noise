//! The only outbound route for subscriptions. Reject noncanonical authority
//! spellings before parsing, then send only the path and query over pinned TLS.
use super::*;
use bytes::Bytes;
use http_body_util::Full;
use hyper::{Request, StatusCode, client::conn::http1};
use hyper_util::rt::TokioIo;
use std::net::{IpAddr, SocketAddr};
use tokio::net::TcpStream;
use tokio_rustls::{TlsConnector, client::TlsStream};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) enum Provider {
    Apple,
    Google,
    Mozilla,
    Microsoft,
}

pub(super) struct Target<'a> {
    pub provider: Provider,
    host: &'a str,
    path: &'a str,
}

fn label(s: &str) -> bool {
    (1..=63).contains(&s.len())
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn family(host: &str, suffix: &str) -> bool {
    host.strip_suffix(suffix).is_some_and(|prefix| {
        let mut labels = prefix.split('.');
        labels.next().is_some_and(label)
            && labels.next().is_none_or(label)
            && labels.next().is_none()
    })
}

// Only the operator's configured public origin can enter the signed VAPID
// contact. Never disclose a private IP, a bare host or a local DNS name.
pub(super) fn contact(origins: &[String]) -> Option<&str> {
    origins.iter().map(String::as_str).find(|origin| {
        let Ok(url) = url::Url::parse(origin) else {
            return false;
        };
        if url.scheme() != "https" || url.origin().ascii_serialization() != **origin {
            return false;
        }
        match url.host() {
            Some(url::Host::Ipv4(ip)) => public(ip.into()),
            Some(url::Host::Ipv6(ip)) => public(ip.into()),
            Some(url::Host::Domain(host)) => {
                host.contains('.')
                    && host.split('.').all(label)
                    && !matches!(
                        host.rsplit('.').next(),
                        Some(
                            "localhost"
                                | "local"
                                | "lan"
                                | "home"
                                | "internal"
                                | "localdomain"
                                | "arpa"
                                | "invalid"
                                | "test"
                                | "example"
                                | "onion"
                        )
                    )
            }
            None => false,
        }
    })
}

pub(super) fn target(endpoint: &str) -> Option<Target<'_>> {
    if endpoint.len() > 2048
        || !endpoint.bytes().all(|b| b.is_ascii_graphic())
        || endpoint.contains(['\\', '#'])
    {
        return None;
    }
    let rest = endpoint.strip_prefix("https://")?;
    let (authority, path) = rest.split_at(rest.find('/')?);
    let host = authority.strip_suffix(":443").unwrap_or(authority);
    let (provider, token) = match host {
        "fcm.googleapis.com" => (
            Provider::Google,
            path.strip_prefix("/fcm/send/")
                .or_else(|| path.strip_prefix("/wp/"))?,
        ),
        "updates.push.services.mozilla.com" => (
            Provider::Mozilla,
            path.strip_prefix("/wpush/v2/")
                .or_else(|| path.strip_prefix("/wpush/v1/"))?,
        ),
        _ if family(host, ".push.apple.com") => (Provider::Apple, path.strip_prefix('/')?),
        _ if family(host, ".notify.windows.com") => {
            (Provider::Microsoft, path.strip_prefix("/w/?token=")?)
        }
        _ => return None,
    };
    // Autopush v1/v2 tokens can include the URL-safe base64 padding.
    let token = if provider == Provider::Mozilla {
        token
            .strip_suffix("==")
            .or_else(|| token.strip_suffix('='))
            .unwrap_or(token)
    } else {
        token
    };
    if token.is_empty()
        || !token.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(b, b'-' | b'_')
                || (provider == Provider::Google && b == b':')
                || (provider == Provider::Microsoft
                    && matches!(b, b'%' | b'+' | b'/' | b'=' | b'.' | b'~'))
        })
    {
        return None;
    }
    if provider == Provider::Microsoft {
        let mut bytes = token.bytes();
        while let Some(b) = bytes.next() {
            if b == b'%'
                && !(bytes.next()?.is_ascii_hexdigit() && bytes.next()?.is_ascii_hexdigit())
            {
                return None;
            }
        }
    }
    let url = url::Url::parse(endpoint).ok()?;
    if url.host_str()? != host || &url[url::Position::BeforePath..] != path {
        return None;
    }
    path.parse::<hyper::http::uri::PathAndQuery>().ok()?;
    Some(Target {
        provider,
        host,
        path,
    })
}

fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !(ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_documentation()
                || a == 0
                || a >= 224
                || (a == 100 && (64..=127).contains(&b))
                || (a == 198 && (18..=19).contains(&b))
                || (a == 192 && ((b == 0 && c == 0) || (b == 88 && c == 99))))
        }
        IpAddr::V6(ip) => {
            // Global unicast only. Excludes mapped IPv4, NAT64, ULA, site-
            // and link-local, multicast, then tunnels and special-use ranges.
            let [a, b, ..] = ip.segments();
            (0x2000..=0x3fff).contains(&a)
                && !(a == 0x2001 && (b < 0x200 || b == 0xdb8))
                && a != 0x2002
                && !(a == 0x3fff && b < 0x1000)
        }
    }
}

fn checked(addresses: impl Iterator<Item = SocketAddr>) -> Result<Vec<SocketAddr>> {
    let mut list = Vec::new();
    for addr in addresses {
        ensure!(
            public(addr.ip()) && addr.port() == 443 && list.len() < 64,
            "invalid push address"
        );
        list.push(addr);
    }
    ensure!(!list.is_empty(), "missing push address");
    list.sort_by_key(SocketAddr::is_ipv6);
    Ok(list)
}

async fn resolve(host: &str, provider: Provider) -> Result<(Vec<SocketAddr>, TlsConnector)> {
    // Absolute DNS name, no local search suffixes. Reject the entire answer
    // if even one address is unsafe. Never hand a name back to connect().
    let absolute = format!("{host}.");
    // A timed-out OS resolver can keep running. Hold the permit on that
    // blocking thread so a stalled company cannot accumulate DNS workers.
    static DNS: [Semaphore; 4] = [const { Semaphore::const_new(2) }; 4];
    let permit = DNS[provider as usize].try_acquire()?;
    let addresses = tokio::task::spawn_blocking(move || {
        use std::net::ToSocketAddrs;
        let _permit = permit;
        checked((absolute.as_str(), 443).to_socket_addrs()?)
    })
    .await??;
    Ok((addresses, crate::health::web_tls()?))
}

pub(super) struct Alert {
    pub data: Vec<u8>,
    pub ttl: u64,
    pub urgent: bool,
    pub topic: String,
}

#[derive(Default)]
pub(super) struct Transport {
    #[cfg(test)]
    pub local: Option<(SocketAddr, TlsConnector)>,
}

impl Transport {
    async fn connect(&self, host: &str, _provider: Provider) -> Result<TlsStream<TcpStream>> {
        #[cfg(not(test))]
        let (addresses, tls) = resolve(host, _provider).await?;
        #[cfg(test)]
        let (addresses, tls) = {
            let (addr, tls) = self
                .local
                .clone()
                .context("test needs a local push service")?;
            ensure!(addr.ip().is_loopback(), "nonlocal test service");
            (vec![addr], tls)
        };
        let mut tcp = None;
        for addr in addresses.into_iter().take(3) {
            if let Ok(Ok(stream)) = timeout(Duration::from_secs(2), TcpStream::connect(addr)).await
            {
                tcp = Some(stream);
                break;
            }
        }
        let name = rustls::pki_types::ServerName::try_from(host.to_owned())?;
        Ok(tls.connect(name, tcp.context("push connection")?).await?)
    }

    pub async fn post<F: Future<Output = Result<Alert>>>(
        &self,
        identity: &crypto::Identity,
        endpoint: &str,
        fresh: F,
    ) -> Result<StatusCode> {
        let Target {
            host,
            path,
            provider,
        } = target(endpoint).context("invalid push endpoint")?;
        timeout(Duration::from_secs(10), async {
            let stream = self.connect(host, provider).await?;
            let (mut client, connection) = http1::Builder::new()
                .max_buf_size(8192)
                .max_headers(40)
                .handshake(TokioIo::new(stream))
                .await?;
            let authorization = identity.authorization(host, now_ms() / 1000)?;
            // This future first runs AFTER DNS, TCP and certificate validation.
            // No network wait between the final permission snapshot and POST.
            let alert = fresh.await?;
            let request = Request::post(path)
                .header("Host", host)
                .header("Authorization", authorization)
                .header("TTL", alert.ttl)
                .header("Urgency", if alert.urgent { "high" } else { "normal" })
                .header("Topic", alert.topic)
                .header("Content-Encoding", "aes128gcm")
                .header("Content-Type", "application/octet-stream")
                .header("Connection", "close")
                .body(Full::new(Bytes::from(alert.data)))?;
            // Drive this one exchange inline. Stop at bounded response
            // headers. No response body, redirect handling or detached task.
            let response = client.send_request(request);
            tokio::pin!(response);
            let response = tokio::select! {
                reply = &mut response => reply?,
                closed = connection => { closed?; response.await? }
            };
            Ok(response.status())
        })
        .await?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_authority_and_service_paths_only() {
        for endpoint in [
            "https://web.push.apple.com/Qabc",
            "https://other.push.apple.com/Qabc",
            "https://test-1.x.push.apple.com/Qabc",
            "https://fake.notify.windows.com/w/?token=abc",
            "https://region.wns2-par02p.notify.windows.com/w/?token=abc%2Bdef",
            "https://fcm.googleapis.com/wp/abc-DEF",
            "https://updates.push.services.mozilla.com/wpush/v2/abc-DEF",
            "https://updates.push.services.mozilla.com/wpush/v1/abc_DEF==",
            "https://fcm.googleapis.com:443/fcm/send/abc:e_F",
            "https://wns2-db5p.notify.windows.com/w/?token=abc%2Fdef",
        ] {
            assert!(target(endpoint).is_some());
        }
        for endpoint in [
            "http://web.push.apple.com/Qabc",
            "https://push.apple.com/Qabc",
            "https://a.b.c.push.apple.com/Qabc",
            "https://Bad.push.apple.com/Qabc",
            "https://-bad.push.apple.com/Qabc",
            "https://bad-.push.apple.com/Qabc",
            "https://bad_.push.apple.com/Qabc",
            "https://bad..push.apple.com/Qabc",
            "https://web.push.apple.com/Qabc%2Fdef",
            "https://web.push.apple.com/Qabc?x=y",
            "https://test.fcm.googleapis.com/wp/abc",
            "https://test.updates.push.services.mozilla.com/wpush/v2/Qabc",
            "https://web.push.apple.com.evil.example/Qabc",
            "https://evilwebpush.apple.com/Qabc",
            "https://updates.push.services.mozilla.com/wpush/v1/a=b",
            "https://web.push.apple.com./Qabc",
            "https://web.push.apple.com:444/Qabc",
            "https://web.push.apple.com:/Qabc",
            "https://web.push.apple.com@localhost/Qabc",
            "https://@web.push.apple.com/Qabc",
            "https://user:pass@web.push.apple.com/Qabc",
            "https://evil\\@web.push.apple.com/Qabc",
            "https://web.push.apple.com/Qabc#fragment",
            "https://web.push.apple.com/%2e%2e",
            "https://fcm.googleapis.com/fcm/send/a\r\nX: bad",
            "https://fcm.googleapis.com/v1/projects/x",
            "https://web.push.apple.com//example.net",
            "https://fake.notify.windows.com/w/?token=abc&extra",
            "https://test.notify.windows.com/w/?token=%xz",
            "https://test.notify.windows.com./w/?token=abc",
            "https://a.b.c.notify.windows.com/w/?token=abc",
            "https://test.notify.windows.com/v1/abc",
            "https://127.0.0.1/x",
            "https://[::1]/x",
            "https://web%2epush.apple.com/Qabc",
        ] {
            assert!(target(endpoint).is_none());
        }
        assert!(target(&format!("https://web.push.apple.com/{}", "a".repeat(2048))).is_none());
    }

    #[test]
    fn mixed_dns_and_non_public_addresses_never_connect() {
        let valid: SocketAddr = "8.8.8.8:443".parse().unwrap();
        assert_eq!(checked([valid].into_iter()).unwrap(), [valid]);
        assert!(public("2606:4700:4700::1111".parse().unwrap()));
        assert!(checked(std::iter::empty()).is_err());
        for ip in [
            "0.1.2.3",
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.0.1",
            "100.64.0.1",
            "100.127.255.255",
            "169.254.169.254",
            "192.0.2.1",
            "224.1.1.1",
            "255.255.255.255",
            "::",
            "::1",
            "fc00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "ff02::1",
            "64:ff9b::a00:1",
            "2002:7f00:1::1",
            "2001:db8::1",
        ] {
            let invalid = SocketAddr::new(ip.parse().unwrap(), 443);
            assert!(checked([valid, invalid].into_iter()).is_err());
        }
        // Keep the production resolver type-checked without invoking DNS.
        let _ = resolve;
    }
}
