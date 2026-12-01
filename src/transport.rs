use std::{net::SocketAddr, sync::Arc};

use anyhow::Result;
use quinn::{ClientConfig, Endpoint, EndpointConfig, ServerConfig, TokioRuntime};
use socket2::{Domain, Protocol, Socket, Type};
mod tcp;

#[derive(Copy, Clone, Default, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NativeTransport {
    #[default]
    Udp,
    Tcp,
}

impl NativeTransport {
    pub fn configured() -> Result<Self> {
        Self::Udp.with_env_override()
    }

    pub fn with_env_override(self) -> Result<Self> {
        match std::env::var("NOISE_NATIVE_TRANSPORT").as_deref() {
            Ok("tcp") => Ok(Self::Tcp),
            Ok("udp") => Ok(Self::Udp),
            Err(std::env::VarError::NotPresent) => Ok(self),
            _ => anyhow::bail!("NOISE_NATIVE_TRANSPORT must be udp or tcp"),
        }
    }

    pub fn client(self, remote: SocketAddr, config: ClientConfig) -> Result<Endpoint> {
        let ip = if remote.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        };
        self.client_bound(ip.parse()?, config)
    }

    pub fn server(self, local: SocketAddr, config: ServerConfig) -> Result<Endpoint> {
        endpoint(local, Some(config), self)
    }

    pub fn client_bound(self, local: SocketAddr, config: ClientConfig) -> Result<Endpoint> {
        let mut ep = endpoint(local, None, self)?;
        ep.set_default_client_config(config);
        Ok(ep)
    }
}

pub(crate) const TCP_PACKET: u16 = 8192;
pub(crate) const TCP_INITIAL_PACKETS: u16 = 32;

/// Request room for short UDP bursts. The operating system may cap the sizes.
fn endpoint(
    addr: SocketAddr,
    server_config: Option<ServerConfig>,
    mode: NativeTransport,
) -> Result<Endpoint> {
    if mode == NativeTransport::Tcp {
        let socket = tcp::Carrier::bind(addr, server_config.is_some())?;
        let mut config = EndpointConfig::default();
        config.max_udp_payload_size(TCP_PACKET)?;
        return Ok(Endpoint::new_with_abstract_socket(
            config,
            server_config,
            socket,
            Arc::new(TokioRuntime),
        )?);
    }
    let socket = Socket::new(Domain::for_address(addr), Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_nonblocking(true)?;
    if addr.is_ipv6() && addr.ip().is_unspecified() {
        socket.set_only_v6(false)?;
    }
    socket.set_recv_buffer_size(4 * 1024 * 1024)?;
    socket.set_send_buffer_size(4 * 1024 * 1024)?;
    socket.bind(&addr.into())?;
    if server_config.is_some() {
        eprintln!(
            "udp_receive_bytes={} udp_send_bytes={}",
            socket.recv_buffer_size()?,
            socket.send_buffer_size()?
        );
    }
    Ok(Endpoint::new(
        EndpointConfig::default(),
        server_config,
        socket.into(),
        Arc::new(TokioRuntime),
    )?)
}

pub fn server(addr: SocketAddr, config: ServerConfig) -> Result<Endpoint> {
    NativeTransport::configured()?.server(addr, config)
}

pub fn client(server_addr: SocketAddr, config: ClientConfig) -> Result<Endpoint> {
    NativeTransport::configured()?.client(server_addr, config)
}

pub fn client_bound(addr: SocketAddr, config: ClientConfig) -> Result<Endpoint> {
    NativeTransport::configured()?.client_bound(addr, config)
}
