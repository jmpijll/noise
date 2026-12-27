//! Pick the public ICE candidate from operator configuration or the same
//! DNS the host already uses. No requests to address discovery services.
use std::{
    ffi::OsStr,
    net::{Ipv4Addr, SocketAddr},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use tokio::time::{sleep, timeout};

use crate::{health, rtc::Gateway, web::IpNet};

const REFRESH: Duration = Duration::from_secs(300);
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

fn no_address(code: i32) -> bool {
    #[cfg(windows)]
    return matches!(code, 11001 | 11004); // WSAHOST_NOT_FOUND / WSANO_DATA
    #[cfg(unix)]
    return code == libc::EAI_NONAME || code == libc::EAI_NODATA;
}

#[cfg(windows)]
fn ipv4_answers(host: &str, port: u16) -> Result<Vec<SocketAddr>, i32> {
    use std::net::ToSocketAddrs;
    (host, port)
        .to_socket_addrs()
        .map(|addresses| addresses.collect())
        .map_err(|e| e.raw_os_error().unwrap_or_default())
}

// Unix std::net turns EAI_* into localized text. Ask the same system
// resolver for IPv4 directly so absence and transient failure stay distinct.
#[cfg(unix)]
fn ipv4_answers(host: &str, port: u16) -> Result<Vec<SocketAddr>, i32> {
    let name = std::ffi::CString::new(host).map_err(|_| libc::EAI_NONAME)?;
    // SAFETY: zero initializes the optional pointers and flags. The name
    // and hints stay alive and getaddrinfo initializes the output on success.
    let mut hints: libc::addrinfo = unsafe { std::mem::zeroed() };
    hints.ai_family = libc::AF_INET;
    hints.ai_socktype = libc::SOCK_DGRAM;
    let mut first = std::ptr::null_mut();
    let rc = unsafe { libc::getaddrinfo(name.as_ptr(), std::ptr::null(), &hints, &mut first) };
    if rc != 0 {
        return Err(rc);
    }
    let mut answers = Vec::new();
    let mut current = first;
    // SAFETY: traverse only the returned list before freeing it once.
    // Every AF_INET entry with a full sockaddr_in contains a network-order IP.
    unsafe {
        while let Some(entry) = current.as_ref() {
            if entry.ai_family == libc::AF_INET
                && !entry.ai_addr.is_null()
                && entry.ai_addrlen as usize >= std::mem::size_of::<libc::sockaddr_in>()
            {
                let ip = (*entry.ai_addr.cast::<libc::sockaddr_in>()).sin_addr.s_addr;
                answers.push(SocketAddr::from((ip.to_ne_bytes(), port)));
            }
            current = entry.ai_next;
        }
        if !first.is_null() {
            libc::freeaddrinfo(first);
        }
    }
    Ok(answers)
}

// Cloudflare's published proxy networks (https://www.cloudflare.com/ips/).
// This is a setup diagnostic, not a way to grant or deny access.
const PROXY_NETWORKS: &[&str] = &[
    "103.21.244.0/22",
    "103.22.200.0/22",
    "103.31.4.0/22",
    "104.16.0.0/13",
    "104.24.0.0/14",
    "108.162.192.0/18",
    "131.0.72.0/22",
    "141.101.64.0/18",
    "162.158.0.0/15",
    "172.64.0.0/13",
    "173.245.48.0/20",
    "188.114.96.0/20",
    "190.93.240.0/20",
    "197.234.240.0/22",
    "198.41.128.0/17",
];

fn usable(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    health::vantage(ip.into()) == "outside"
        && (1..224).contains(&a)
        && !ip.is_documentation()
        && !matches!((a, b, c), (192, 0, 0) | (192, 88, 99) | (198, 18..=19, _))
        && !PROXY_NETWORKS.iter().any(|net| {
            IpNet::parse(net)
                .expect("static IPv4 CIDR")
                .contains(ip.into())
        })
}

#[derive(Debug)]
pub(in crate::product) struct Lookup {
    host: String,
    port: u16,
}

/// A concrete override always wins, including LAN and loopback addresses.
/// Native IPv6 and local setups without an HTTPS origin keep using the
/// listener as before. Compose maps the published port to a fixed inner one.
pub(super) fn configure(
    listen: SocketAddr,
    origin: Option<&str>,
    advertised: Option<&OsStr>,
    published: Option<&OsStr>,
) -> Result<(SocketAddr, Option<Lookup>)> {
    ensure!(listen.port() != 0, "NOISE_RTC_ADDR needs a nonzero port");
    let public = if let Some(value) = advertised.filter(|s| !s.is_empty()) {
        value
            .to_str()
            .context("invalid NOISE_RTC_PUBLIC_ADDR")?
            .parse::<SocketAddr>()
            .context("invalid NOISE_RTC_PUBLIC_ADDR")?
    } else if let Some(origin) = origin.filter(|_| listen.is_ipv4()) {
        let url = url::Url::parse(origin)?;
        let host = url.host_str().context("missing web host")?.to_owned();
        let port = match published.filter(|s| !s.is_empty()) {
            None => listen.port(),
            Some(raw) => raw
                .to_str()
                .and_then(|v| v.rsplit(':').next()?.parse().ok())
                .filter(|&p| p != 0)
                .context("NOISE_RTC_PORT needs a nonzero UDP port")?,
        };
        let lookup = Lookup { host, port };
        return Ok((lookup.pending(), Some(lookup)));
    } else {
        listen
    };
    ensure!(
        !public.ip().is_unspecified()
            && !public.ip().is_multicast()
            && public.port() != 0
            && public.is_ipv4() == listen.is_ipv4(),
        "configure a concrete NOISE_RTC_PUBLIC_ADDR and nonzero ports of the same address family"
    );
    Ok((public, None))
}

impl Lookup {
    fn pending(&self) -> SocketAddr {
        (Ipv4Addr::UNSPECIFIED, self.port).into()
    }

    fn choose(
        &self,
        answers: impl Iterator<Item = SocketAddr>,
        previous: SocketAddr,
    ) -> SocketAddr {
        let mut selected = None;
        for answer in answers {
            if let std::net::IpAddr::V4(ip) = answer.ip()
                && usable(ip)
            {
                let address = SocketAddr::new(ip.into(), self.port);
                if address == previous {
                    return address;
                }
                selected.get_or_insert(address);
            }
        }
        selected.unwrap_or_else(|| self.pending())
    }

    // None is a temporary error. An authoritative negative is a real
    // answer and immediately suspends offers to the retired address.
    fn answer(
        &self,
        result: Result<Vec<SocketAddr>, i32>,
        previous: SocketAddr,
    ) -> Option<SocketAddr> {
        match result {
            Ok(answers) => Some(self.choose(answers.into_iter(), previous)),
            Err(code) if no_address(code) => Some(self.pending()),
            Err(_) => None,
        }
    }

    pub(super) async fn resolve(&self, previous: SocketAddr) -> Option<SocketAddr> {
        let host = self.host.clone();
        let port = self.port;
        let lookup = tokio::task::spawn_blocking(move || ipv4_answers(&host, port));
        self.answer(timeout(LOOKUP_TIMEOUT, lookup).await.ok()?.ok()?, previous)
    }

    pub(super) fn warn(&self) {
        eprintln!(
            "DNS didn’t give Noise a direct public IPv4 address for calls, so set NOISE_RTC_PUBLIC_ADDR=<your public IPv4>:{}.",
            self.port
        );
    }

    pub(in crate::product) async fn refresh(self, gateway: &Gateway) {
        loop {
            sleep(REFRESH).await;
            let previous = gateway.public_addr();
            if let Some(next) = self.resolve(previous).await {
                if previous != next && next.ip().is_unspecified() {
                    self.warn();
                }
                gateway.dns_answer(next, std::time::Instant::now());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_name_and_no_data_differ_from_temporary_dns_failures() {
        #[cfg(windows)]
        let (absent, temporary) = ([11001, 11004], [11002, 11003]);
        #[cfg(unix)]
        let (absent, temporary) = (
            [libc::EAI_NONAME, libc::EAI_NODATA],
            [libc::EAI_AGAIN, libc::EAI_FAIL],
        );
        let lookup = Lookup {
            host: "noise.example".into(),
            port: 47991,
        };
        let previous = "8.8.8.8:47991".parse().unwrap();
        for code in absent {
            assert_eq!(lookup.answer(Err(code), previous), Some(lookup.pending()));
        }
        assert_eq!(lookup.answer(Ok(vec![]), previous), Some(lookup.pending()));
        for code in temporary {
            assert_eq!(lookup.answer(Err(code), previous), None);
        }
    }

    #[test]
    fn explicit_value_wins_without_dns_or_port_parsing() {
        let listen = "0.0.0.0:47991".parse().unwrap();
        let (addr, lookup) = configure(
            listen,
            Some("https://noise.example"),
            Some(OsStr::new("10.0.0.9:5000")),
            Some(OsStr::new("not a port")),
        )
        .unwrap();
        assert_eq!(addr.to_string(), "10.0.0.9:5000");
        assert!(lookup.is_none());
        for invalid in [
            "broken",
            "0.0.0.0:5",
            "[::1]:123",
            "224.1.1.1:99",
            "127.0.0.1:0",
        ] {
            assert!(
                configure(
                    listen,
                    Some("https://noise.example"),
                    Some(OsStr::new(invalid)),
                    None
                )
                .is_err()
            );
        }
        let v6 = "[::1]:47991".parse().unwrap();
        let (addr, lookup) = configure(v6, Some("https://noise.example"), None, None).unwrap();
        assert_eq!(addr, v6);
        assert!(lookup.is_none());
    }

    #[test]
    fn changes_follow_dns_without_flapping_on_answer_order() {
        let (pending, lookup) = configure(
            "0.0.0.0:47991".parse().unwrap(),
            Some("https://noise.example:8443"),
            Some(OsStr::new("")),
            Some(OsStr::new("48991")),
        )
        .unwrap();
        let lookup = lookup.unwrap();
        assert_eq!(lookup.host, "noise.example");
        let choose = |answers: &[&str], previous| {
            lookup.choose(answers.iter().map(|s| s.parse().unwrap()), previous)
        };
        let first = choose(&["[2001:db8::1]:443", "93.184.216.34:443"], pending);
        assert_eq!(first.to_string(), "93.184.216.34:48991");
        assert_eq!(
            choose(&["93.184.216.35:443", "93.184.216.34:443"], first),
            first
        );
        assert_eq!(
            choose(&["93.184.216.35:443"], first).to_string(),
            "93.184.216.35:48991"
        );
        for unusable in [
            "10.0.0.2:1",
            "127.0.0.1:1",
            "100.72.1.2:1",
            "169.254.1.2:1",
            "0.0.0.0:1",
            "192.168.10.1:1",
            "255.255.255.255:1",
            "224.0.2.3:1",
            "104.16.1.2:1",
            "104.27.255.255:1",
            "172.67.11.3:1",
            "198.41.128.1:1",
        ] {
            assert_eq!(choose(&[unusable], first), pending, "{unusable}");
        }
        assert_eq!(choose(&[], first), pending);
        assert_eq!(choose(&["10.0.0.1:1", "93.184.216.34:1"], pending), first);
    }
}
