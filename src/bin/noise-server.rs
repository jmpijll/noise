use std::{env, path::Path};

use anyhow::{Context, Result, bail, ensure};
use noise_relay::{accounts, identity, invite, product, relay, transport, web};

#[path = "server/lifecycle.rs"]
mod lifecycle;

fn video_budget(upload: Option<u32>, payload: Option<u32>) -> Result<Option<u32>> {
    if let (Some(cap), Some(video)) = (upload, payload) {
        ensure!(
            video <= cap,
            "video payload budget exceeds the configured server upload"
        );
    }
    // Reserve room for packet headers, voice and bursts when an operator
    // supplies total link capacity. An explicit payload budget is authoritative.
    Ok(payload.or_else(|| upload.map(|cap| cap - cap.div_ceil(10))))
}

fn configured_kbps(name: &str) -> Result<Option<u32>> {
    // Empty means unset: compose.yaml passes `${VAR:-}` through.
    env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(|value| {
            value
                .to_str()
                .and_then(|s| s.parse().ok())
                .with_context(|| format!("invalid {name} in decimal kbps"))
        })
        .transpose()
}

async fn shutdown() -> Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut terminate = signal(SignalKind::terminate())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result?,
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [cmd, dir, hostname] if cmd == "web-cert" => {
            identity::web_certificate(
                Path::new(dir),
                hostname.to_str().context("invalid host name")?,
            )?;
            println!(
                "Created cert.pem and key.pem. Browsers need to trust this self-signed certificate."
            );
        }
        [cmd, dir] if cmd == "init" => {
            identity::initialize(Path::new(dir))?;
            println!("Created server identity and calibration credentials.");
        }
        [cmd, dir] if cmd == "fingerprint" => {
            let pin = identity::fingerprint(&Path::new(dir).join("client"))?;
            println!("{}", noise_relay::invite::format_pin(&pin));
        }
        [cmd, rest @ ..] if cmd == "bootstrap" => {
            let json = rest.iter().any(|a| a == "--json");
            let mut args = rest.iter().filter(|a| *a != "--json");
            let dir = Path::new(args.next().context("missing identity directory")?);
            product::check_no_pending_restore(dir)?;
            let pin = identity::fingerprint(&dir.join("client"))?;
            let transport = transport::NativeTransport::configured()?;
            let address = args
                .next()
                .map(|s| s.to_str().context("invalid address"))
                .transpose()?;
            ensure!(
                args.next().is_none(),
                "expected at most one public host and port"
            );
            if let Some(addr) = address {
                ensure!(
                    invite::valid_address(addr),
                    "expected a public host and port"
                );
            }
            let origins = env::var_os(web::ENV_ORIGINS)
                .filter(|s| !s.is_empty())
                .or_else(|| env::var_os(web::ENV_PUBLIC_ORIGIN))
                .unwrap_or_default();
            let origins = web::parse_origins(origins.to_str().context("invalid web origin")?)?;
            product::setup::prepare(dir)?;
            let mut db = product::open_store(dir, false)?;
            let mut result = product::setup::manual_bootstrap(dir, &mut db)?;
            if let Some(origin) = web::public_https_origin(&origins) {
                let link = invite::owner_link(
                    origin,
                    &pin,
                    result["invite"].as_str().context("missing invite")?,
                );
                result["web_url"] = link.into();
            }
            // Legacy native-only callers have no HTTPS address to print.
            if let Some(addr) = address {
                result["url"] = invite::Invite::new(
                    addr,
                    pin,
                    result["invite"].as_str().context("missing invite")?,
                )?
                .with_transport(transport)
                .link()
                .into();
            }
            ensure!(
                accounts::publish_if_current(&mut db, &result, || {
                    if !json && let Some(link) = result["web_url"].as_str() {
                        invite::print_owner_link(link);
                    } else {
                        println!("{result}");
                    }
                })?,
                "A newer owner link was made. Use the latest bootstrap output."
            );
        }
        [cmd, dir] if cmd == "admin" => {
            let input = product::read_request(std::io::stdin().lock())?;
            let command = serde_json::from_slice(&input)?;
            let result = product::local_admin(Path::new(dir), command).await?;
            println!("{result}");
            ensure!(result["ok"] == true, "operator request failed");
        }
        [cmd, dir] if cmd == "host-status" => {
            println!("{}", lifecycle::status(Path::new(dir)).await?);
        }
        [cmd, dir] if cmd == "host-stop" => {
            println!("{}", lifecycle::stop(Path::new(dir)).await?);
        }
        [cmd, dir, rest @ ..] if cmd == "restore" => {
            use noise_relay::health::restore;
            let rest = rest
                .iter()
                .map(|a| a.to_str().context("invalid argument"))
                .collect::<Result<Vec<_>>>()?;
            let parsed = restore::parse_args(&rest)?;
            let options = parsed.options();
            match restore::run(Path::new(dir), &parsed.action, &options) {
                Ok(report) => println!("{}", report["message"].as_str().unwrap_or_default()),
                Err(err) => {
                    if let Some(code) = restore::exit_code(&err) {
                        eprintln!("{err:#}");
                        std::process::exit(code);
                    }
                    return Err(err);
                }
            }
        }
        [cmd, dir, address] if cmd == "host-start" => {
            let addr = address
                .to_str()
                .context("invalid listen address")?
                .parse()?;
            println!("{}", lifecycle::start(Path::new(dir), addr).await?);
        }
        [cmd, dir, address] if cmd == "check" => {
            let addr = address.to_str().context("invalid address")?.parse()?;
            let endpoint = transport::client(
                addr,
                identity::client_config(&Path::new(dir).join("client"))?,
            )?;
            let conn = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                endpoint.connect(addr, identity::SERVER_NAME)?,
            )
            .await??;
            ensure!(
                product::request(&conn, b"PING").await? == b"PONG",
                "unexpected health response"
            );
            endpoint.close(0u8.into(), b"health check complete");
            endpoint.wait_idle().await;
            println!("Ready");
        }
        [cmd, dir, address] if cmd == "serve" || cmd == "host" => {
            let dir = Path::new(dir);
            if cmd == "host" {
                // Check for a pending restore journal before reading any state
                // files (such as client/server.der), so recovery instructions
                // are never hidden behind a missing-certificate error.
                product::setup::prepare(dir)?;
            }
            let addr = address
                .to_str()
                .context("invalid listen address")?
                .parse()?;
            let native = transport::NativeTransport::configured()?;
            let endpoint = native.server(addr, identity::server_config_for(dir, native)?)?;
            let upload = configured_kbps("NOISE_SERVER_UPLOAD_KBPS")?;
            let budget = video_budget(upload, configured_kbps("NOISE_VIDEO_BUDGET_KBPS")?)?;
            if let (Some(upload), Some(video)) = (upload, budget) {
                println!(
                    "Configured server upload {upload} kbps, video payload budget {video} kbps"
                );
            }
            let listen = endpoint.local_addr()?;
            let protocol = match native {
                transport::NativeTransport::Udp => "QUIC/UDP",
                transport::NativeTransport::Tcp => "native encrypted TCP",
            };
            if cmd == "host" {
                println!("Starting the Noise host on {listen} ({protocol})");
                product::serve_until(endpoint, native, dir, budget, shutdown()).await?;
            } else {
                println!("Noise calibration relay listening on {listen} ({protocol})");
                let key = identity::room_key(&dir.join("client"))?;
                tokio::select! {
                    () = relay::serve_with_budget(endpoint.clone(), key, budget) => {},
                    result = shutdown() => result?,
                }
                endpoint.close(5u8.into(), b"server stopping");
                endpoint.wait_idle().await;
            }
        }
        _ => bail!(
            "usage: noise-server init|fingerprint|admin|host-status|host-stop <directory> | bootstrap <directory> [host:port] [--json] | restore <directory> <backup.tgz> [--check] [--if-schema-newer-than <schema-version>] | host|host-start|serve|check <directory> <ip:port> | web-cert <new-directory> <host>"
        ),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::video_budget;

    #[test]
    fn video_budget_preserves_explicit_payload_and_reserves_part_of_total_upload() {
        assert_eq!(video_budget(None, None).unwrap(), None);
        assert_eq!(video_budget(None, Some(75_000)).unwrap(), Some(75_000));
        assert_eq!(video_budget(Some(75_000), None).unwrap(), Some(67_500));
        assert_eq!(
            video_budget(Some(75_000), Some(60_000)).unwrap(),
            Some(60_000)
        );
        assert_eq!(video_budget(Some(75_000), Some(0)).unwrap(), Some(0));
        assert!(video_budget(Some(75_000), Some(75_001)).is_err());
        assert_eq!(
            video_budget(Some(u32::MAX), None).unwrap(),
            Some(3_865_470_565)
        );
    }
}
