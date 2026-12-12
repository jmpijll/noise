use super::*;
use noise_relay::{client::Login, offline::Device, transport::NativeTransport};

#[tokio::test]
async fn native_outbox_and_backfill_share_live_hosts_on_udp_and_tcp() -> Result<()> {
    for mode in [NativeTransport::Udp, NativeTransport::Tcp] {
        bounded(exercise(mode)).await?;
    }
    Ok(())
}

async fn exercise(mode: NativeTransport) -> Result<()> {
    let (root, directory, invite) = bootstrap()?;
    let pin = identity::fingerprint(&directory.join("client"))?;
    let listener = mode.server(
        "127.0.0.1:0".parse()?,
        identity::server_config_for(&directory, mode)?,
    )?;
    let address = listener.local_addr()?;
    let serving = listener.clone();
    let state = directory.clone();
    let host =
        tokio::spawn(
            async move { product::serve_with_transport(serving, mode, &state, None).await },
        );
    let owner = Client::connect_with(address, pin, mode).await?;
    let session = random_secret();
    ok(owner
        .call(None, "account", join_command(&invite, &session, "Owner"))
        .await?);
    let store = Device::open(&root.path().join("offline.db"))?;
    let login = Login {
        pin: noise_relay::invite::format_pin(&pin),
        session: session.clone(),
        address: address.to_string(),
        invite_hash: String::new(),
        transport: mode,
    };
    store.sync(&login, None).await?;
    let data: Vec<u8> = (0..71_111).map(|n| (n % 251) as u8).collect();
    let source = root.path().join("source.bin");
    std::fs::write(&source, &data)?;
    let queued = store.enqueue(&login, accounts::GENERAL_TEXT, "queued", &[&source])?;

    let publisher = Client::connect_with(address, pin, mode).await?;
    let viewer = Client::connect_with(address, pin, mode).await?;
    ok(publisher
        .call(
            Some(&session),
            "media",
            media_command(accounts::GENERAL_VOICE, json!({"kind":"audio","track":3})),
        )
        .await?);
    ok(viewer
        .call(
            Some(&session),
            "media",
            media_command(
                accounts::GENERAL_VOICE,
                json!({"kind":"watch","tracks":[3]}),
            ),
        )
        .await?);
    let live = async {
        for id in 0..5 {
            let packet = Bytes::from(vec![3, id]);
            publisher.conn.send_datagram(packet.clone())?;
            assert_eq!(timeout(WAIT, viewer.conn.read_datagram()).await??, packet);
            sleep(Duration::from_millis(20)).await;
        }
        Ok::<_, anyhow::Error>(())
    };
    // Advance only this draft's age after the host has accepted a chunk. This
    // crosses the one-hour boundary in a real transfer on both transports.
    let host_db = rusqlite::Connection::open(directory.join("noise.sqlite3"))?;
    let age_during_upload = async {
        while !host_db.query_row(
            "SELECT EXISTS(SELECT 1 FROM history_uploads WHERE state='staging' AND received_bytes>0)",
            [], |r| r.get::<_, bool>(0),
        )? {
            sleep(Duration::from_millis(2)).await;
        }
        let device_db = rusqlite::Connection::open(root.path().join("offline.db"))?;
        assert_eq!(
            device_db.execute("UPDATE pending SET created=0 WHERE id=?", [queued])?,
            1
        );
        Ok::<_, anyhow::Error>(())
    };
    tokio::try_join!(store.sync(&login, None), live, age_during_upload)?;
    assert_eq!(store.outbox(&login)?[0]["state"], "review");
    let before_msgs = store.history(&login, accounts::GENERAL_TEXT, 0)?;
    assert!(
        before_msgs["messages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["kind"] == "join"),
        "{before_msgs}"
    );
    store.sync(&login, Some(queued)).await?;
    let messages = store.history(&login, accounts::GENERAL_TEXT, 0)?;
    let sent_msgs: Vec<_> = messages["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m.get("kind").is_none())
        .collect();
    assert_eq!(sent_msgs.len(), 1);
    let attachment = sent_msgs[0]["attachments"][0]["attachment_id"]
        .as_str()
        .context("missing attachment")?;
    let downloaded = root.path().join("download.bin");
    store.export(&login, accounts::GENERAL_TEXT, attachment, &downloaded)?;
    assert_eq!(std::fs::read(downloaded)?, data);
    let db = rusqlite::Connection::open(directory.join("noise.sqlite3"))?;
    let (largest, count): (usize, usize) = db.query_row(
        "SELECT MAX(byte_len),COUNT(*) FROM history_chunks",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    // B-14 / W1: uploads stay at full 64 KiB chunks during live calls (paced
    // per member by `NOISE_UPLOAD_KBPS`), while legacy `download_chunk` keeps
    // its 8 KiB live-call cap below.
    assert_eq!(
        (largest, count),
        (
            noise_relay::history::MAX_CHUNK_BYTES,
            data.len().div_ceil(noise_relay::history::MAX_CHUNK_BYTES)
        )
    );
    let get = || json!({"op":"download_chunk","channel_id":accounts::GENERAL_TEXT,"attachment_id":attachment});
    let response = ok(owner.call(Some(&session), "history", get()).await?);
    assert_eq!(response["next_offset"], 8192);
    viewer.close();
    publisher.close();
    // Return to the larger transfer size only after media registration ends.
    timeout(WAIT, async {
        loop {
            let presence = ok(owner
                .call(
                    Some(&session),
                    "presence",
                    json!({"channel":accounts::GENERAL_VOICE}),
                )
                .await?);
            if presence["members"] == json!([]) {
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    assert_eq!(
        ok(owner.call(Some(&session), "history", get()).await?)["next_offset"],
        65536
    );
    owner.close();
    listener.close(0u8.into(), b"done");
    host.await??;
    Ok(())
}
