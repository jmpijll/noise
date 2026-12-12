use super::*;
use noise_relay::history;

async fn history_call(client: &Client, token: &str, cmd: Value) -> Result<Value> {
    Ok(ok(client.call(Some(token), "history", cmd).await?))
}

fn stage(channel: i64, size: usize, nonce: &str) -> Value {
    json!({"op":"start_upload","channel_id":channel,"filename":"sample.bin",
           "client_upload_id":nonce,"content_type":"application/octet-stream","size_bytes":size})
}

#[test]
fn opening_a_legacy_host_reconciles_unreachable_staging() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("host");
    identity::initialize(&dir)?;
    let legacy = rusqlite::Connection::open(dir.join("noise.sqlite3"))?;
    accounts::schema(&legacy)?;
    history::schema(&legacy)?;
    legacy.execute_batch("
        INSERT INTO members(id,display_name,rank,joined_at) VALUES (10,'Past member','member',0), (11,'Member','member',0);
        INSERT INTO channels(id,name,kind,private) VALUES (3,'documents','text',1);
        INSERT INTO history_uploads(id,channel_id,member_id,filename,content_type,size_bytes,state,created_at_ms,updated_at_ms,expires_at_ms)
          VALUES ('removed',1,10,'a.txt','text/plain',8,'staging',0,0,9999999999999),
                 ('revoked',3,11,'b.txt','text/plain',9,'staging',0,0,9999999999999),
                 ('resumable',1,11,'c.txt','text/plain',7,'staging',0,0,9999999999999);
        UPDATE members SET removed_at=1 WHERE id=10;
    ")?;
    drop(legacy);
    for _ in 0..2 {
        let db = product::open_store(&dir, false)?;
        let remaining: (String, i64) = db.query_row(
            "SELECT group_concat(id), (SELECT reserved FROM history_usage) FROM history_uploads",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(remaining, ("resumable".into(), 7));
    }
    Ok(())
}

async fn policy(client: &Client, token: &str) -> Result<Value> {
    Ok(history_call(
        client,
        token,
        json!({"op":"get_policy","channel_id":accounts::GENERAL_TEXT}),
    )
    .await?["policy"]
        .clone())
}

#[tokio::test]
async fn last_grant_and_removal_release_only_unpublished_uploads() -> Result<()> {
    let (_temp, host, client, owner) = owned_host(None).await?;
    let (guest, member) = new_member(&host, &client, &owner, "Uploader").await?;
    let general = accounts::GENERAL_TEXT;
    let private = acct(
        &client,
        &owner,
        json!({"op":"create_channel","kind":"text","name":"projects","private":true}),
    )
    .await?["channel_id"]
        .as_i64()
        .unwrap();
    let mut roles = Vec::new();
    for label in ["docs", "team"] {
        let role =
            acct(&client, &owner, json!({"op":"create_role","name":label})).await?["role_id"]
                .as_i64()
                .unwrap();
        acct(
            &client,
            &owner,
            json!({"op":"set_channel_overrides","channel_id":private,"target_type":"role","target_id":role,"allow":["view_channels"],"deny":[]}),
        )
        .await?;
        acct(
            &client,
            &owner,
            json!({"op":"assign_role","role_id":role,"member_id":member}),
        )
        .await?;
        roles.push(role);
    }
    let base_used = policy(&client, &owner).await?["used_bytes"]
        .as_u64()
        .unwrap();
    let mut db = product::open_store(&host.dir, false)?;
    history::configure(
        &mut db,
        history::ConfigUpdate {
            max_total_bytes: Some(base_used + 100),
            ..Default::default()
        },
    )?;
    let chunk = |channel, id: &Value| json!({"op":"upload_chunk","channel_id":channel,"upload_id":id,"data_b64":"QUJDRA==","offset":0});
    let saved =
        history_call(&client, &guest, stage(general, 4, "posted")).await?["upload_id"].clone();
    history_call(&client, &guest, chunk(general, &saved)).await?;
    let posted = history_call(&client,&guest,json!({"op":"send_message","channel_id":general,"client_message_id":"file","body":"","upload_ids":[saved]})).await?;
    let attachment = &posted["message"]["attachments"][0]["attachment_id"];
    let _public_work = history_call(&client, &guest, stage(general, 5, "public-wip")).await?;
    let _owner_work = history_call(&client, &owner, stage(general, 1, "owner-wip")).await?;
    let private_work =
        history_call(&client, &guest, stage(private, 90, "private-wip")).await?["upload_id"]
            .clone();
    history_call(&client, &guest, chunk(private, &private_work)).await?;
    assert_eq!(policy(&client, &owner).await?["reserved_bytes"], 96);
    let text = json!({"op":"send_message","channel_id":general,"client_message_id":"public-text","body":"hello"});
    denied(
        &client.call(Some(&owner), "history", text.clone()).await?,
        "insufficient_space",
    );
    // One of two grants is removed. The other still authorizes the transfer.
    acct(
        &client,
        &owner,
        json!({"op":"unassign_role","role_id":roles[0],"member_id":member}),
    )
    .await?;
    let pending = history_call(&client, &guest, stage(private, 90, "private-wip")).await?;
    assert_eq!(pending["upload_id"], private_work);
    assert_eq!(pending["received_bytes"], 4);
    acct(
        &client,
        &owner,
        json!({"op":"set_channel_overrides","channel_id":private,"target_type":"role","target_id":roles[1],"allow":[],"deny":[]}),
    )
    .await?;
    denied(
        &client
            .call(Some(&guest), "history", chunk(private, &private_work))
            .await?,
        "forbidden",
    );
    assert_eq!(policy(&client, &owner).await?["reserved_bytes"], 6);
    history_call(&client, &owner, text).await?;
    let orphan_chunks: i64 = db.query_row(
        "SELECT COUNT(*) FROM history_chunks WHERE upload_id=?",
        [private_work.as_str().unwrap()],
        |r| r.get(0),
    )?;
    assert_eq!(orphan_chunks, 0);
    acct(
        &client,
        &owner,
        json!({"op":"set_channel_overrides","channel_id":private,"target_type":"role","target_id":roles[1],"allow":["view_channels"],"deny":[]}),
    )
    .await?;
    let new_work = history_call(&client, &guest, stage(private, 80, "private-wip")).await?;
    assert_ne!(new_work["upload_id"], private_work);
    assert_eq!(new_work["received_bytes"], 0);
    acct(
        &client,
        &owner,
        json!({"op":"delete_role","role_id":roles[1]}),
    )
    .await?;
    assert_eq!(policy(&client, &owner).await?["reserved_bytes"], 6);
    acct(
        &client,
        &owner,
        json!({"op":"kick_member","member_id":member}),
    )
    .await?;
    let final_policy = policy(&client, &owner).await?;
    assert_eq!(final_policy["reserved_bytes"], 1);
    assert_eq!(final_policy["used_bytes"], base_used + 9);
    let download = history_call(
        &client,
        &owner,
        json!({"op":"download_chunk","channel_id":general,"attachment_id":attachment}),
    )
    .await?;
    assert_eq!(download["data_b64"], "QUJDRA==");
    client.close();
    host.stop().await
}

/// A DM is private with no grants: its two members may stage uploads in it
/// whatever roles they gain or lose, and a restart keeps them.
#[tokio::test]
async fn a_staged_dm_upload_survives_role_changes_and_restarts() -> Result<()> {
    let (_temp, host, client, owner) = owned_host(None).await?;
    let (guest, member) = new_member(&host, &client, &owner, "Sender").await?;
    let owner_id = acct(&client, &owner, json!({"op":"whoami"})).await?["member_id"]
        .as_i64()
        .unwrap();
    let dm = acct(&client, &guest, json!({"op":"open_dm","member_id":owner_id})).await?["channel_id"]
        .as_i64()
        .unwrap();
    let role = acct(&client, &owner, json!({"op":"create_role","name":"helpers"})).await?["role_id"]
        .as_i64()
        .unwrap();
    acct(&client, &owner, json!({"op":"assign_role","role_id":role,"member_id":member})).await?;
    let work = history_call(&client, &guest, stage(dm, 8, "dm-wip")).await?;
    history_call(
        &client,
        &guest,
        json!({"op":"upload_chunk","channel_id":dm,"upload_id":work["upload_id"],"data_b64":"QUJDRA==","offset":0}),
    )
    .await?;
    // An unrelated role goes: the DM upload stays, with its bytes.
    acct(&client, &owner, json!({"op":"unassign_role","role_id":role,"member_id":member})).await?;
    let resumed = history_call(&client, &guest, stage(dm, 8, "dm-wip")).await?;
    assert_eq!(resumed["upload_id"], work["upload_id"]);
    assert_eq!(resumed["received_bytes"], 4);
    // So does a restart's reconciliation.
    drop(product::open_store(&host.dir, false)?);
    let resumed = history_call(&client, &guest, stage(dm, 8, "dm-wip")).await?;
    assert_eq!(resumed["upload_id"], work["upload_id"]);
    assert_eq!(resumed["received_bytes"], 4);
    client.close();
    host.stop().await
}
