use std::net::SocketAddr;

use crate::identity::Fingerprint;
use anyhow::{Result, anyhow, ensure};

pub fn format_pin(pin: &Fingerprint) -> String {
    crate::hex_lower(pin)
}

/// Both credentials stay in the fragment, out of HTTP request paths.
pub fn owner_link(origin: &str, pin: &Fingerprint, token: &str) -> String {
    format!("{origin}/client/#{}.{token}", format_pin(pin))
}

/// This is the only startup output that contains the single-use token.
pub fn print_owner_link(link: &str) {
    println!("Open this private link to join as the owner. It expires in 24 hours.\n{link}");
}

pub fn parse_pin(pin: &str) -> Result<Fingerprint> {
    ensure!(
        pin.len() == 64 && pin.bytes().all(|b| b.is_ascii_hexdigit()),
        "expected a SHA-256 fingerprint"
    );
    let mut bytes = [0; 32];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&pin[2 * i..2 * i + 2], 16)?;
    }
    Ok(bytes)
}

pub fn valid_address(address: &str) -> bool {
    if let Ok(addr) = address.parse::<SocketAddr>() {
        return addr.port() != 0;
    }
    let Some((host, port)) = address.rsplit_once(':') else {
        return false;
    };
    port.parse::<u16>().is_ok_and(|p| p != 0)
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

pub struct Invite<'a> {
    pub address: &'a str,
    pub pin: Fingerprint,
    pub token: &'a str,
    pub transport: crate::transport::NativeTransport,
}

impl<'a> Invite<'a> {
    pub fn new(address: &'a str, pin: Fingerprint, token: &'a str) -> Result<Self> {
        ensure!(valid_address(address), "expected a host and port");
        ensure!(
            (43..=128).contains(&token.len())
                && token
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
            "invalid invite token"
        );
        Ok(Self {
            address,
            pin,
            token,
            transport: crate::transport::NativeTransport::Udp,
        })
    }

    pub fn parse(link: &'a str) -> Result<Self> {
        let (location, fragment) = link
            .trim()
            .strip_prefix("noise://")
            .and_then(|s| s.split_once('#'))
            .ok_or_else(|| anyhow!("invalid Noise invite"))?;
        let (address, route) = location
            .split_once('/')
            .ok_or_else(|| anyhow!("invalid Noise invite"))?;
        let mode = match route {
            "join" => crate::transport::NativeTransport::Udp,
            "join?transport=tcp" => crate::transport::NativeTransport::Tcp,
            _ => anyhow::bail!("invalid Noise invite transport"),
        };
        let (pin, token) = fragment
            .split_once('.')
            .ok_or_else(|| anyhow!("missing invite fingerprint or token"))?;
        Ok(Self::new(address, parse_pin(pin)?, token)?.with_transport(mode))
    }

    pub fn with_transport(mut self, mode: crate::transport::NativeTransport) -> Self {
        self.transport = mode;
        self
    }

    pub fn link(&self) -> String {
        format!(
            "noise://{}/join{}#{}.{}",
            self.address,
            if self.transport == crate::transport::NativeTransport::Tcp {
                "?transport=tcp"
            } else {
                ""
            },
            format_pin(&self.pin),
            self.token
        )
    }
}
