use super::*;
use noise_relay::{client::Login, invite, offline::Device};

fn login(host: &Host, session: String) -> Login {
    Login {
        address: host.addr.to_string(),
        pin: invite::format_pin(&host.fingerprint()),
        session,
        invite_hash: String::new(),
        transport: transport::NativeTransport::configured().unwrap(),
    }
}

#[tokio::test]
async fn drafts_survive_eviction_restart_and_lost_acknowledgement() -> Result<()> {
    let (temp, host, client, token) = owned_host(None).await?;
    let member = login(&host, token);
    let path = temp.path().join("cache.db");
    let attachment = temp.path().join("source.bin");
    let bytes = vec![0x59u8; 150_001];
    std::fs::write(&attachment, &bytes)?;
    let device = Device::open(&path)?;
    device.sync(&member, None).await?;
    let item = device.enqueue(&member, 1, "hello", &[&attachment])?;
    std::fs::write(&attachment, b"replacement")?;
    device.set_budget(0)?;
    assert_eq!(Device::open(&path)?.outbox(&member)?[0]["id"], item);
    drop(device);
    let device = Device::open(&path)?;
    let pending = device.outbox(&member)?;
    assert_eq!(pending[0]["id"], item);
    let file = pending[0]["files"][0]["id"].as_i64().unwrap();
    let exported = temp.path().join("unsent");
    device.export_draft(&member, file, &exported)?;
    assert_eq!(std::fs::read(exported)?, bytes);
    device.pause_sign_out(&member, true)?;
    assert!(device.sync(&member, None).await.is_err());
    assert_eq!(device.outbox(&member)?[0]["id"], item);
    device.pause_sign_out(&member, false)?;
    device.sync(&member, None).await?;
    assert!(device.outbox(&member)?.as_array().unwrap().is_empty());
    assert_eq!(device.history(&member, 1, 0)?["messages"], json!([]));
    device.set_budget(200_000)?;
    device.sync(&member, None).await?;
    let msgs = device.history(&member, 1, 0)?;
    let first = msgs["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m.get("kind").is_none())
        .context("hello message")?;
    assert_eq!(first["body"], "hello");
    let f = &first["attachments"][0];
    assert_eq!(f["available_offline"], true);
    let saved = temp.path().join("received");
    device.export(&member, 1, f["attachment_id"].as_str().unwrap(), &saved)?;
    assert_eq!(std::fs::read(saved)?, bytes);
    let item = device.enqueue(&member, 1, "committed before lost reply", &[])?;
    let held = device.enqueue(&member, 1, "requires confirmation", &[])?;
    drop(device);
    let db = rusqlite::Connection::open(&path)?;
    let nonce: String =
        db.query_row("SELECT nonce FROM pending WHERE id=?", [item], |r| r.get(0))?;
    db.execute("UPDATE pending SET created=0", [])?;
    drop(db);
    ok(client.call(Some(&member.session),"history",json!({"op":"send_message","channel_id":1,"client_message_id":nonce,"body":"committed before lost reply"})).await?);
    let device = Device::open(&path)?;
    device.sync(&member, None).await?;
    let items = device.outbox(&member)?;
    assert_eq!(items.as_array().unwrap().len(), 1);
    assert_eq!(items[0]["id"], held);
    assert_eq!(items[0]["state"], "review");
    device.sync(&member, Some(held)).await?;
    assert_eq!(
        device.history(&member, 1, 0)?["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m.get("kind").is_none())
            .count(),
        3
    );
    device.sign_out(&member).await?;
    assert!(device.history(&member, 1, 0).is_err());
    client.close();
    host.stop().await?;
    Ok(())
}
#[tokio::test]
async fn private_history_expires_and_channel_loss_preserves_only_the_authors_draft() -> Result<()> {
    let (temp, host, owner, owner_session) = owned_host(None).await?;
    let (token, member) = new_member(&host, &owner, &owner_session, "Friend").await?;
    let user = login(&host, token);
    let c = ok(owner
        .call(
            Some(&owner_session),
            "account",
            json!({"op":"create_channel","name":"private-text","kind":"text","private":true}),
        )
        .await?)["channel_id"]
        .as_i64()
        .unwrap();
    let role = ok(owner
        .call(
            Some(&owner_session),
            "account",
            json!({"op":"create_role","name":"team"}),
        )
        .await?)["role_id"]
        .as_i64()
        .unwrap();
    ok(owner
        .call(
            Some(&owner_session),
            "account",
            json!({"op":"set_channel_overrides","channel_id":c,"target_type":"role","target_id":role,"allow":["view_channels"],"deny":[]}),
        )
        .await?);
    let assign = json!({"op":"assign_role","role_id":role,"member_id":member});
    ok(owner
        .call(Some(&owner_session), "account", assign.clone())
        .await?);
    let db_path = temp.path().join("private.db");
    let store = Device::open(&db_path)?;
    store.sync(&user, None).await?;
    store.enqueue(&user, c, "private message", &[])?;
    store.sync(&user, None).await?;
    let draft = store.enqueue(&user, c, "my unpublished text", &[])?;
    drop(store);
    let edit = rusqlite::Connection::open(&db_path)?;
    edit.execute("UPDATE channels SET deadline=0 WHERE channel=?", [c])?;
    drop(edit);
    let store = Device::open(&db_path)?;
    assert!(store.history(&user, c, 0).is_err());
    ok(owner
        .call(
            Some(&owner_session),
            "account",
            json!({"op":"unassign_role","role_id":role,"member_id":member}),
        )
        .await?);
    store.sync(&user, None).await?;
    let item = &store.outbox(&user)?[0];
    assert_eq!(item["reason"], "channel_access_removed");
    assert_eq!(item["body"], "my unpublished text");
    let inspect = rusqlite::Connection::open(&db_path)?;
    assert_eq!(
        inspect.query_row("SELECT count(*) FROM messages WHERE channel=?", [c], |r| {
            r.get::<_, i64>(0)
        })?,
        0
    );
    ok(owner.call(Some(&owner_session), "account", assign).await?);
    store.sync(&user, None).await?;
    assert_eq!(
        store.history(&user, c, 0)?["messages"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(store.sync(&user, Some(draft)).await.is_err());
    owner.close();
    host.stop().await?;
    Ok(())
}

#[tokio::test]
async fn account_recovery_holds_pending_work_until_the_same_member_confirms() -> Result<()> {
    let (temp, host, owner, session) = owned_host(None).await?;
    let (token, _) = new_member(&host, &owner, &session, "Friend").await?;
    let mut user = login(&host, token);
    let upgraded = ok(owner
        .call(
            Some(&user.session),
            "account",
            json!({"op":"upgrade","username":"recoverable","password":PASSWORD}),
        )
        .await?);
    let store = Device::open(&temp.path().join("recover.db"))?;
    store.sync(&user, None).await?;
    let item = store.enqueue(&user, 1, "queued before recovery", &[])?;
    ok(owner.call(None,"account",json!({"op":"recover","username":"recoverable","recovery_code":upgraded["recovery_code"],"new_password":"my new long passphrase"})).await?);
    assert!(store.sync(&user, None).await.is_err());
    assert!(store.history(&user, 1, 0).is_err());
    assert_eq!(store.outbox(&user)?[0]["state"], "review");
    let another = login(&host, session);
    store.sync(&another, None).await?;
    assert!(store.outbox(&another)?.as_array().unwrap().is_empty());
    assert!(store.sync(&another, Some(item)).await.is_err());
    user.session = ok(owner
        .call(
            None,
            "account",
            json!({"op":"sign_in","username":"recoverable","password":"my new long passphrase"}),
        )
        .await?)["token"]
        .as_str()
        .unwrap()
        .to_owned();
    store.sync(&user, None).await?;
    assert_eq!(store.outbox(&user)?[0]["state"], "review");
    store.sync(&user, Some(item)).await?;
    assert_eq!(
        store.history(&user, 1, 0)?["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["body"],
        "queued before recovery"
    );
    owner.close();
    host.stop().await?;
    Ok(())
}

#[tokio::test]
async fn retention_applies_while_open_and_offline_sign_out_forgets_the_session() -> Result<()> {
    let (temp, host, owner, token) = owned_host(None).await?;
    let user = login(&host, token);
    let path = temp.path().join("expiry.db");
    let store = Device::open(&path)?;
    store.sync(&user, None).await?;
    store.enqueue(&user, 1, "expiring", &[])?;
    store.sync(&user, None).await?;
    assert_eq!(
        store.history(&user, 1, 0)?["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["body"],
        "expiring"
    );
    rusqlite::Connection::open(&path)?.execute("UPDATE messages SET expires=1", [])?;
    assert_eq!(store.history(&user, 1, 0)?["messages"], json!([]));
    let draft = store.enqueue(&user, 1, "still here at sign-out", &[])?;
    assert_eq!(store.pause_sign_out(&user, true)?[0]["id"], draft);
    owner.close();
    host.stop().await?;
    assert!(!store.sign_out(&user).await?);
    assert!(store.outbox(&user).is_err());
    let retry = Device::open(&path)?.sync(&user, None).await.unwrap_err();
    assert!(retry.to_string().contains("signed out on this device"));
    Ok(())
}
