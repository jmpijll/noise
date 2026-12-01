use anyhow::{Context, Result, bail, ensure};
use noise_relay::{client::Login, offline::Device};
use std::{ffi::OsString, io::Read, path::Path};

pub async fn run(args: &[OsString]) -> Result<()> {
    let [db, member, op, rest @ ..] = args else {
        bail!(
            "usage: noise-probe offline <device.db> <member.json> <sync|follow|history|preview|queue|queue-media|queue-image|outbox|send|discard|save-draft|save-file|usage|budget|sign-out> [arguments]"
        )
    };
    let login = Login::load(Path::new(member))?;

    let num = |v: &OsString| -> Result<i64> { Ok(v.to_str().context("invalid number")?.parse()?) };
    if let (Some("preview"), [channel, id, size, sha]) = (op.to_str(), rest) {
        return noise_relay::offline::fetch_inline(
            &login,
            num(channel)?,
            id.to_str().context("invalid ID")?,
            num(size)?,
            sha.to_str().context("invalid digest")?,
            &mut std::io::stdout().lock(),
        )
        .await;
    }
    let device = Device::open(Path::new(db))?;
    match (op.to_str(), rest) {
        (Some("follow"), []) => {
            let stop = tokio::signal::ctrl_c();
            tokio::pin!(stop);
            loop {
                tokio::select! {
                    stopped = &mut stop => { stopped?; break; }
                    result = device.sync(&login, None) => match result {
                        Ok(snapshot) => println!("synced {} text channels",
                            snapshot["text_channels"].as_array().map_or(0, Vec::len)),
                        Err(error) => eprintln!("sync: {error}"),
                    }
                }
                tokio::select! {
                    stopped = &mut stop => { stopped?; break; }
                    _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => (),
                }
            }
        }
        (Some("sync"), []) => println!("{}", device.sync(&login, None).await?),
        (Some("history"), [c, more @ ..]) if more.len() <= 1 => println!(
            "{}",
            device.history(
                &login,
                num(c)?,
                more.first().map(num).transpose()?.unwrap_or(0)
            )?
        ),
        (Some("queue-image"), [c, mime, file]) => {
            let mut body = String::new();
            std::io::stdin()
                .take(noise_relay::history::MAX_MESSAGE_BODY_BYTES as u64 + 1)
                .read_to_string(&mut body)?;
            let image = noise_relay::offline::DraftFile {
                path: Path::new(file),
                content_type: mime.to_str().context("invalid image MIME type")?,
                inline: true,
            };
            println!("{}", device.queue_files(&login, num(c)?, &body, &[image])?);
        }
        (Some("outbox"), []) => println!("{}", device.outbox(&login)?),
        (Some(kind @ ("queue" | "queue-media")), [c, files @ ..]) => {
            let mut body = String::new();
            std::io::stdin()
                .take(noise_relay::history::MAX_MESSAGE_BODY_BYTES as u64 + 1)
                .read_to_string(&mut body)?;
            let paths = files.iter().map(Path::new).collect::<Vec<_>>();
            if kind == "queue-media" {
                let files = paths
                    .into_iter()
                    .map(|path| {
                        let mime = match path
                            .extension()
                            .and_then(|e| e.to_str())
                            .unwrap_or_default()
                            .to_ascii_lowercase()
                            .as_str()
                        {
                            "png" => "image/png",
                            "jpg" | "jpeg" => "image/jpeg",
                            "gif" => "image/gif",
                            "webp" => "image/webp",
                            "avif" => "image/avif",
                            _ => "application/octet-stream",
                        };
                        noise_relay::offline::DraftFile {
                            path,
                            content_type: mime,
                            inline: mime.starts_with("image/"),
                        }
                    })
                    .collect::<Vec<_>>();
                println!("{}", device.queue_files(&login, num(c)?, &body, &files)?);
            } else {
                println!("{}", device.enqueue(&login, num(c)?, &body, &paths)?);
            }
        }
        (Some("send"), [id]) => println!("{}", device.sync(&login, Some(num(id)?)).await?),
        (Some("discard"), [id]) => device.discard(&login, num(id)?)?,
        (Some("save-file"), [channel, attachment, path]) => device.export(
            &login,
            num(channel)?,
            attachment.to_str().context("invalid attachment ID")?,
            Path::new(path),
        )?,
        (Some("save-draft"), [id, path]) => {
            device.export_draft(&login, num(id)?, Path::new(path))?
        }
        (Some("budget"), [bytes]) => device.set_budget(num(bytes)?)?,
        (Some("usage"), []) => println!("{}", device.usage()?),
        (Some("sign-out"), []) => println!("{}", device.pause_sign_out(&login, true)?),
        (Some("sign-out"), [cancel]) if cancel == "--cancel" => {
            device.pause_sign_out(&login, false)?;
        }
        (Some("sign-out"), [confirm]) => {
            ensure!(
                confirm == "--confirm",
                "inspect the outbox with sign-out, then use sign-out --confirm to end the session and clear local data"
            );
            let confirmed = device.sign_out(&login).await?;
            super::native::clear_saved_session(Path::new(member), &login)?;
            println!(
                "{}",
                serde_json::json!({"local_signed_out":true,"host_confirmed":confirmed})
            );
        }
        _ => bail!("invalid offline command or arguments"),
    }
    Ok(())
}
