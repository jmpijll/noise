use super::*;

/// `area.op` of a raw request envelope, for the log (nothing else of it).
pub(super) fn request_label(data: &[u8]) -> String {
    let Ok(envelope) = serde_json::from_slice::<Value>(data) else {
        return "unparsed".into();
    };
    let request = &envelope["request"];
    let area = request["area"].as_str().unwrap_or("?");
    let command = &request["command"];
    let op = command["op"].as_str().or_else(|| command["kind"].as_str()).unwrap_or("-");
    format!("{area}.{op}")
}

/// SQLite's own word for a failure: busy or locked database files are the
/// host's request slots being full in another form (`server_busy`, safe to
/// retry: the transaction rolled back), anything else a real error.
pub(super) fn sqlite_failure(error: &anyhow::Error) -> Option<(rusqlite::ErrorCode, i32)> {
    error.chain().find_map(|cause| match cause.downcast_ref::<rusqlite::Error>() {
        Some(rusqlite::Error::SqliteFailure(failure, _)) => Some((failure.code, failure.extended_code)),
        _ => None,
    })
}

/// What the log says of an unexpected error: the request's `area.op`, the
/// SQLite code if there is one, and the error's kind. Never request or
/// message content: a JSON error is named by its category only, and other
/// causes are cut short.
pub(super) fn log_failure(label: &str, error: &anyhow::Error) {
    let sqlite = sqlite_failure(error)
        .map(|(code, extended)| format!(" sqlite={code:?}/{extended}"))
        .unwrap_or_default();
    let kind = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<serde_json::Error>().map(|e| format!("json {:?}", e.classify())))
        .unwrap_or_else(|| {
            let text = error.root_cause().to_string();
            text.chars().take(160).collect()
        });
    eprintln!("request failed: {label}{sqlite}: {kind}");
}

pub(super) fn rate_limited_retry_after_ms(error: &anyhow::Error) -> Option<u64> {
    error
        .downcast_ref::<accounts::RateLimited>()
        .map(|limited| limited.retry_after_ms)
        .or_else(|| {
            error
                .downcast_ref::<voice_preview::RateLimited>()
                .map(|limited| limited.retry_after_ms)
        })
        .or_else(|| {
            error
                .downcast_ref::<crate::klipy::RateLimited>()
                .map(|limited| limited.retry_after_ms)
        })
        .or_else(|| {
            error
                .downcast_ref::<crate::cross_dm::RateLimited>()
                .map(|limited| limited.retry_after_ms)
        })
}

pub(super) fn response_bytes(response: Result<Value>, request: &[u8]) -> Vec<u8> {
    let value = match response {
        Ok(value) => json!({"ok":true,"result":value}),
        Err(error) => {
            // Domain errors contain user-readable policy reasons. Keep storage,
            // serialization and transport internals out of network responses.
            if let Some(retry_after_ms) = rate_limited_retry_after_ms(&error) {
                let value =
                    json!({"ok":false,"error":"rate_limited","retry_after_ms":retry_after_ms});
                return serde_json::to_vec(&value).expect("JSON value is serializable");
            }
            if let Some(crate::cross_dm::Denied::DmRedirected {
                canonical_server_pin,
                canonical_channel_id,
                epoch,
                pair_id,
            }) = error.downcast_ref::<crate::cross_dm::Denied>()
            {
                let value = json!({
                    "ok": false,
                    "error": "conflict:dm_redirected",
                    "canonical_server_pin": canonical_server_pin,
                    "canonical_channel_id": canonical_channel_id,
                    "epoch": epoch,
                    "pair_id": pair_id,
                });
                return serde_json::to_vec(&value).expect("JSON value is serializable");
            }
            let mut detail: Option<&'static str> = None;
            let message = if let Some(code) = error.downcast_ref::<accounts::Denied>() {
                code.to_string()
            } else if let Some(code) = error.downcast_ref::<history::Denied>() {
                detail = code.detail();
                code.to_string()
            } else if let Some(code) = error.downcast_ref::<crate::cross_dm::Denied>() {
                code.to_string()
            } else if let Some(code) = error.downcast_ref::<crate::rtc::Error>() {
                match code {
                    crate::rtc::Error::Denied(reason) => reason.clone(),
                    _ => code.to_string(),
                }
            } else {
                match error.to_string().as_str() {
                    "server busy" => "server_busy",
                    "server stopping" => "server_stopping",
                    "authentication rate limited"
                    | "preview rate limited"
                    | "join rate limited" => "rate_limited",
                    "invalid request" => "invalid_request",
                    "request exceeds limit" => "request_too_large",
                    "unsupported browser codec" => "unsupported_codec",
                    "browser media disabled" => "browser_media_disabled",
                    "renditions disabled" => "renditions_disabled",
                    "unsupported rendition source" => "unsupported_rendition_source",
                    "rendition unavailable" | "rendition join failed" => "rendition_unavailable",
                    "track already in use" => "track_busy",
                    _ => match sqlite_failure(&error) {
                        Some((rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked, _)) => {
                            log_failure(&request_label(request), &error);
                            "server_busy"
                        }
                        _ => {
                            log_failure(&request_label(request), &error);
                            "request_failed"
                        }
                    },
                }
                .into()
            };
            if let Some(detail) = detail {
                json!({"ok":false,"error":message,"detail":detail})
            } else {
                json!({"ok":false,"error":message})
            }
        }
    };
    let mut bytes = serde_json::to_vec(&value).expect("JSON value is serializable");
    if bytes.len() > MAX_REQUEST
        && !(bytes.len() <= MAX_RESPONSE && allows_large_response(request))
    {
        bytes = br#"{"ok":false,"error":"response exceeds limit"}"#.to_vec();
    }
    bytes
}

pub(super) async fn write_reply(tx: &mut quinn::SendStream, response: Result<Value>, request: &[u8]) -> Result<()> {
    timeout(IO_TIMEOUT, tx.write_all(&response_bytes(response, request))).await??;
    tx.finish()?;
    Ok(())
}

pub(super) struct Admission {
    pub(super) pending: Option<OwnedSemaphorePermit>,
    pub(super) pool: Arc<Semaphore>,
    pub(super) admitted: Option<OwnedSemaphorePermit>,
    pub(super) deadline: Instant,
}

impl Admission {
    pub(super) fn promote(&mut self) -> Result<()> {
        if self.admitted.is_none() {
            self.admitted = Some(
                self.pool
                    .clone()
                    .try_acquire_owned()
                    .context("server busy")?,
            );
            self.pending.take();
        }
        Ok(())
    }
}

pub(super) async fn peer(
    product: Arc<Product>,
    conn: Connection,
    local_admin: bool,
    mut admission: Admission,
) -> Result<()> {
    // The connection's running waits. They are not aborted when this loop
    // ends (a wait still owes its reply during shutdown); each ends on its
    // own, at the latest when the connection is lost (`stopped`).
    struct Waits(tokio::task::JoinSet<()>);
    impl Drop for Waits {
        fn drop(&mut self) {
            self.0.detach_all();
        }
    }
    let mut waits = Waits(tokio::task::JoinSet::new());
    loop {
        let (mut tx, data) = {
            let read = async {
                let (tx, mut rx) = conn.accept_bi().await?;
                let data = timeout(IO_TIMEOUT, rx.read_to_end(MAX_LARGE_REQUEST)).await??;
                Ok::<_, anyhow::Error>((tx, data))
            };
            if admission.pending.is_some() {
                timeout_at(admission.deadline, read).await??
            } else {
                read.await?
            }
        };
        if data == b"PING" {
            if product.requests.is_stopping() {
                return Ok(());
            }
            timeout(IO_TIMEOUT, tx.write_all(b"PONG")).await??;
            tx.finish()?;
            continue;
        }
        if data.len() > MAX_REQUEST && !allows_large_request(&data) {
            write_reply(&mut tx, Err(anyhow!("request exceeds limit")), &data).await?;
            continue;
        }
        let Ok(Envelope { session, request }) = serde_json::from_slice(&data) else {
            write_reply(&mut tx, Err(anyhow!("invalid request")), &data).await?;
            continue;
        };
        // Phase 1 of shutdown: refuse new requests on existing connections
        // with a clear `server_stopping` error without entering dispatch.
        let Some(in_flight) = product.requests.try_admit() else {
            write_reply(&mut tx, Err(anyhow!("server stopping")), &data).await?;
            let _ = timeout(SHUTDOWN_REPLY_FLUSH, tx.stopped()).await;
            continue;
        };
        // Once the connection is admitted, an `events.wait` runs beside its
        // later requests (as the web transport runs a wait beside other
        // connections' requests): a long poll holds its own stream, not the
        // connection, so a parked wait never delays a request, or another
        // wait, behind it. A client that stops the stream ends its wait.
        if admission.pending.is_none() && matches!(request, Request::Events(EventsRequest::Wait { .. })) {
            while waits.0.try_join_next().is_some() {}
            let product = product.clone();
            let origin = conn.remote_address().ip();
            waits.0.spawn(async move {
                let work = CURRENT_REQUEST_COMMITS.scope(
                    in_flight.commit_token(),
                    dispatch(
                        &product,
                        Envelope { session, request },
                        local_admin,
                        origin,
                        None,
                        None,
                    ),
                );
                let result = tokio::select! {
                    result = work => result,
                    _ = tx.stopped() => return,
                };
                let written = write_reply(&mut tx, result, &data).await;
                if written.is_ok() && product.requests.is_stopping() {
                    let _ = timeout(SHUTDOWN_REPLY_FLUSH, tx.stopped()).await;
                }
                drop(in_flight);
            });
            continue;
        }
        if let Request::History(command) = &request
            && background::bulk(command)
        {
            tx.set_priority(background::PRIORITY)?;
        }
        let is_preview = matches!(
            request,
            Request::Account(accounts::Command::PreviewInvite { .. })
        );
        let stop_requested = matches!(request, Request::Admin(Operator::Host(HostCommand::Stop)));
        let result = if let Request::Media(join) = request {
            if let Some(session) = session {
                match product
                    .media(
                        &conn,
                        &mut tx,
                        session,
                        join,
                        &mut admission,
                        local_admin,
                        in_flight,
                    )
                    .await
                {
                    Ok(()) => return Ok(()),
                    Err(e) if conn.close_reason().is_some() => return Err(e),
                    Err(e) => {
                        write_reply(&mut tx, Err(e), &data).await?;
                        if product.requests.is_stopping() {
                            let _ = timeout(SHUTDOWN_REPLY_FLUSH, tx.stopped()).await;
                        }
                        continue;
                    }
                }
            } else {
                Err(accounts::Denied::Unauthenticated.into())
            }
        } else if let Request::Health(command) = request {
            // The native endpoint: the source address is the peer's own.
            let from = conn.remote_address().ip();
            CURRENT_REQUEST_COMMITS
                .scope(
                    in_flight.commit_token(),
                    health_api::request(&product, session, command, Some(from)),
                )
                .await
        } else {
            CURRENT_REQUEST_COMMITS
                .scope(
                    in_flight.commit_token(),
                    dispatch(
                        &product,
                        Envelope { session, request },
                        local_admin,
                        conn.remote_address().ip(),
                        None,
                        None,
                    ),
                )
                .await
        };
        if !is_preview && result.is_ok() {
            // Return an already committed operation even if all persistent
            // session slots filled while it ran. The initial deadline remains.
            let _ = admission.promote();
        }
        let stop_authorized = stop_requested && result.is_ok();
        if stop_authorized {
            // Flip into Phase 1 BEFORE replying so by the time the operator
            // receives `{"state":"stopping"}`, every new request is already
            // gated. `in_flight` stays held until the ack flushes so Phase 3
            // cannot close `local` underneath the operator's reply.
            product.begin_shutdown();
        }
        let written = write_reply(&mut tx, result, &data).await;
        if written.is_ok() && (stop_authorized || product.requests.is_stopping()) {
            let _ = timeout(SHUTDOWN_REPLY_FLUSH, tx.stopped()).await;
        }
        drop(in_flight);
        if stop_authorized {
            return written;
        }
        written?;
    }
}

pub(super) async fn dispatch(
    product: &Arc<Product>,
    Envelope { session, request }: Envelope,
    local_admin: bool,
    origin: std::net::IpAddr,
    auth: Option<&crate::web::ConnectionAuth>,
    approved_origin: Option<String>,
) -> Result<Value> {
    match request {
        Request::Push(command) => push::request(product, session, command, auth.is_some()).await,
        Request::Account(accounts::Command::OnlineMembers {
            client_id,
            voice_channel,
            takeover,
            voice,
        }) => {
            // Acquire the SQLite writer (`BEGIN IMMEDIATE`) BEFORE taking
            // `presence_gate` (lock order: writer_slot -> SQLite writer ->
            // presence_gate -> live -> presence). Clock values and the live-mic
            // snapshot are read AFTER both locks are held, and post-commit
            // reconciliation completes before releasing `presence_gate`.
            let prod = product.clone();
            product
                .with_write_db(move |db| {
                    let mut lease_ms = 0;
                    // Room previews: the value this join's occupancy may
                    // need, held before its lease commits (C2); a join that
                    // needs one and finds none left is refused, uncommitted.
                    let mut hold = None;
                    let (actor, reply, gate) = accounts::heartbeat_with_gate(
                        db,
                        session.as_deref(),
                        &client_id,
                        voice_channel,
                        takeover,
                        voice.as_ref(),
                        |member| {
                            let gate = prod.lock_presence_gate();
                            let now_ms = prod.now_ms();
                            lease_ms = now_ms;
                            if let Some(state) = &prod.preview {
                                let mic_live = voice_channel.is_some_and(|ch| {
                                    prod.live.lock().unwrap().values().any(|p| {
                                        p.channel == ch
                                            && p.member == member
                                            && voice_preview::is_open_mic(p)
                                    })
                                });
                                hold = Some(state.hold_join(
                                    member,
                                    session.as_deref().unwrap_or_default(),
                                    &client_id,
                                    voice_channel,
                                    now_ms,
                                    mic_live,
                                )?);
                            }
                            let join_us = accounts::workspace_presence::join_clock();
                            let mic_start = if let Some(ch) = voice_channel {
                                let peers = prod.live.lock().unwrap();
                                // The same gate protects the inverse check in media admission.
                                // Watching, including watching a different channel, is independent.
                                ensure!(!peers.values().any(|p| {
                                    p.member == member && p.channel != ch && p.is_open_share()
                                }), accounts::Denied::Conflict("voice_share_channel"));
                                earliest_live_mic(&peers, member, ch)
                            } else {
                                None
                            };
                            Ok((gate, now_ms, join_us, mic_start))
                        },
                    )?;
                    if reply["evicted_other"] == true {
                        // The joining page waits for this acknowledgement before
                        // opening media. Old offers recheck the lease under the gate.
                        prod.close_member_mics(actor);
                    }
                    if reply["voice_changed"] == true {
                        prod.emit(ServerEvent::Superseded { member_id: actor });
                    }
                    prod.reconcile_all_with_db(db, &gate);
                    let mut joined = true;
                    if let Some(state) = &prod.preview
                        && let Some(hold) = hold
                        && reply["superseded"] != true
                    {
                        // This client's join (or its move or leave) is its
                        // occupancy (C2).
                        joined = state.heartbeat(
                            &prod,
                            actor,
                            session.as_deref().unwrap_or_default(),
                            &client_id,
                            voice_channel,
                            lease_ms,
                            hold,
                        );
                    }
                    drop(gate);
                    if let Some(state) = &prod.preview {
                        // The rows of what this heartbeat changed commit
                        // before it is acknowledged (C6).
                        state.flush_and_publish(&prod, db, None)?;
                    }
                    // A join acknowledged has an occupancy its client owns.
                    ensure!(joined, "server busy");
                    Ok(reply)
                })
                .await
        }
        Request::Account(accounts::Command::LeaveWorkspace { client_id }) => {
            let prod = product.clone();
            product
                .with_write_db(move |db| {
                    let (actor, reply, gate) = accounts::leave_workspace_with_gate(
                        db,
                        session.as_deref(),
                        &client_id,
                        || prod.lock_presence_gate(),
                    )?;
                    prod.reconcile_all_with_db(db, &gate);
                    if let Some(state) = &prod.preview {
                        state.client_left(actor, session.as_deref().unwrap_or_default(), &client_id);
                    }
                    drop(gate);
                    if let Some(state) = &prod.preview {
                        // The leave rows commit before the leave is
                        // acknowledged (C6).
                        state.flush_and_publish(&prod, db, None)?;
                    }
                    Ok(reply)
                })
                .await
        }
        Request::Account(accounts::Command::DisconnectVoice { member_id }) => {
            let prod = product.clone();
            let reply = product
                .with_write_db(move |db| {
                    let (actor, (reply, gate)) = accounts::execute_disconnect_voice(
                        db, session.as_deref(), member_id, || prod.lock_presence_gate(),
                    )?;
                    let live_channel = prod.live.lock().unwrap().values()
                        .find(|p| p.member == member_id && voice_preview::is_open_mic(p))
                        .map(|p| p.channel);
                    let prev_ch = reply["previous_channel_id"].as_i64().or(live_channel);
                    prod.close_voice_media(member_id, prev_ch, b"disconnected from voice");
                    prod.reconcile_all_with_db(db, &gate);
                    drop(gate);
                    if let Some(state) = &prod.preview {
                        state.flush_and_publish(&prod, db, None)?;
                    }
                    prod.emit(ServerEvent::Moderation {
                        member_id,
                        action: "voice_disconnected".into(),
                        reason: None,
                        actor_id: actor,
                        channel_id: prev_ch,
                        target_channel_id: None,
                    });
                    Ok(reply)
                })
                .await?;
            Ok(reply)
        }
        Request::Account(accounts::Command::MoveVoiceMember {
            member_id,
            channel_id,
        }) => {
            let prod = product.clone();
            let reply = product
                .with_write_db(move |db| {
                    let (actor, (reply, gate)) = accounts::execute_move_voice_member(
                        db, session.as_deref(), member_id, channel_id, || {
                            (prod.lock_presence_gate(), prod.now_ms(), accounts::workspace_presence::join_clock())
                        },
                    )?;
                    let prev_ch = reply["previous_channel_id"].as_i64();
                    if reply["moved"] == true {
                        prod.close_voice_media(member_id, prev_ch, b"moved to another voice channel");
                        prod.reconcile_all_with_db(db, &gate);
                        drop(gate);
                        if let Some(state) = &prod.preview {
                            state.flush_and_publish(&prod, db, None)?;
                        }
                        prod.emit(ServerEvent::Moderation {
                            member_id,
                            action: "voice_moved".into(),
                            reason: None,
                            actor_id: actor,
                            channel_id: prev_ch,
                            target_channel_id: Some(channel_id),
                        });
                    }
                    Ok(reply)
                })
                .await?;
            Ok(reply)
        }
        Request::Account(accounts::Command::SetServerMute { member_id, muted }) => {
            let prod = product.clone();
            let reply = product
                .with_write_db(move |db| {
                    let (actor, reply) =
                        accounts::execute_set_server_mute(db, session.as_deref(), member_id, muted)?;
                    prod.set_member_server_muted(member_id, muted);
                    let live_ch = prod
                        .live
                        .lock()
                        .unwrap()
                        .values()
                        .find(|p| p.member == member_id && p.connection.close_reason().is_none())
                        .map(|p| p.channel);
                    let ch = reply["channel_id"].as_i64().or(live_ch);
                    prod.emit(ServerEvent::Moderation {
                        member_id,
                        action: if muted {
                            "server_muted".into()
                        } else {
                            "server_unmuted".into()
                        },
                        reason: None,
                        actor_id: actor,
                        channel_id: ch,
                        target_channel_id: None,
                    });
                    prod.emit(ServerEvent::Members);
                    if let Some(room) = ch {
                        prod.emit(ServerEvent::Presence { channel_id: room });
                        if let Some(state) = &prod.preview {
                            state.streaming_changed(room);
                        }
                    }
                    Ok(reply)
                })
                .await?;
            Ok(reply)
        }
        Request::Account(accounts::Command::InviteToVoice {
            channel_id,
            member_ids,
        }) => {
            let live_by_member: HashMap<i64, i64> = {
                let peers = product.live.lock().unwrap();
                peers
                    .values()
                    .filter(|p| p.connection.close_reason().is_none())
                    .map(|p| (p.member, p.channel))
                    .collect()
            };
            let prod = product.clone();
            product
                .with_write_db(move |db| {
                    // Validate and create the private conversations in the
                    // same snapshot, including membership and room access.
                    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                    let validated = accounts::validate_voice_invite(
                        &tx,
                        session.as_deref(),
                        channel_id,
                        &member_ids,
                        prod.now_ms(),
                        &live_by_member,
                    )?;
                    let targets: Vec<_> = validated.targets.iter().map(|(id, _)| *id).collect();
                    prod.voice_invites.lock().unwrap()
                        .admit(validated.actor_id, &targets, Instant::now())?;
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_millis() as i64);
                    let issued = accounts::store_voice_invites(&tx, &validated, channel_id, now)?;
                    let mut events = Vec::with_capacity(issued.len() * 2);
                    let mut out = Vec::with_capacity(issued.len());
                    for invite in issued {
                        events.push(ServerEvent::VoiceInvite {
                            invite_id: invite.invite_id,
                            channel_id,
                            dm_channel_id: invite.dm_channel_id,
                            channel_name: validated.channel_name.clone(),
                            inviter_id: validated.actor_id,
                            inviter_name: validated.actor_name.clone(),
                            target_id: invite.target_id,
                            expires_at_ms: invite.expires_at_ms,
                        });
                        events.push(ServerEvent::Chat {
                            channel_id: invite.dm_channel_id,
                            change_seq: invite.change_seq,
                        });
                        out.push(json!({
                            "invite_id": invite.invite_id,
                            "member_id": invite.target_id,
                            "dm_channel_id": invite.dm_channel_id,
                            "expires_at_ms": invite.expires_at_ms,
                            "offline": invite.offline,
                        }));
                    }
                    let _order = prod.commit_publish.lock().unwrap();
                    tx.commit()?;
                    if let Some(push) = &prod.push {
                        for event in &events {
                            if let ServerEvent::VoiceInvite { invite_id, .. } = event {
                                push.invite(*invite_id);
                            }
                        }
                    }
                    prod.events.emit_batch(events);
                    Ok(json!({ "channel_id": channel_id, "invites": out }))
                })
                .await
        }
        Request::Account(accounts::Command::DeclineVoiceInvite { invite_id }) => {
            let token = session
                .ok_or_else(|| anyhow::Error::from(accounts::Denied::Unauthenticated))?;
            let now_utc_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as i64);
            let (member, declined) = product
                .with_write_db(move |db| {
                    let member = accounts::authenticate(db, &token)?;
                    let declined =
                        accounts::decline_voice_invite_in_db(db, invite_id, member, now_utc_ms)?;
                    Ok((member, declined))
                })
                .await?;
            let Some((channel_id, inviter_id)) = declined else {
                return Err(accounts::Denied::NotFound.into());
            };
            product.emit(ServerEvent::VoiceInviteDeclined {
                invite_id,
                channel_id,
                target_id: member,
                inviter_id,
            });
            Ok(json!({
                "invite_id": invite_id,
                "declined": true,
            }))
        }
        Request::Account(accounts::Command::ListVoiceInvites) => {
            let live_by_member: HashMap<i64, i64> = {
                let peers = product.live.lock().unwrap();
                peers
                    .values()
                    .filter(|p| p.connection.close_reason().is_none())
                    .map(|p| (p.member, p.channel))
                    .collect()
            };
            let now_ms = product.now_ms();
            let now_utc_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as i64);
            product
                .with_read_db(move |db| {
                    accounts::list_voice_invites(
                        db,
                        session.as_deref(),
                        now_ms,
                        now_utc_ms,
                        &live_by_member,
                    )
                })
                .await
        }
        Request::Account(accounts::Command::ListVoiceInviteCandidates { channel_id }) => {
            let live_by_member: HashMap<i64, i64> = {
                let peers = product.live.lock().unwrap();
                peers
                    .values()
                    .filter(|p| p.connection.close_reason().is_none())
                    .map(|p| (p.member, p.channel))
                    .collect()
            };
            let now_ms = product.now_ms();
            product
                .with_read_db(move |db| {
                    accounts::list_voice_invite_candidates(
                        db,
                        session.as_deref(),
                        channel_id,
                        now_ms,
                        &live_by_member,
                    )
                })
                .await
        }
        Request::Account(command) => {
            use accounts::Command::*;
            let password_slot = if matches!(
                command,
                SignIn { .. }
                    | Upgrade { .. }
                    | RedeemReset { .. }
                    | Recover { .. }
                    | ChangePassword { .. }
            ) {
                Some(product.passwords.admit(origin, Instant::now())?)
            } else {
                None
            };
            let mut effects = AccountEffects::for_command(&command);
            let roster_mut = accounts::changes_rosters(&command);
            let join = matches!(command, Join { .. });
            if join {
                product.join_limits.admit(origin, Instant::now())?;
            }
            let read_only = accounts::is_read_only(&command);
            let whoami = matches!(command, Whoami);
            let list_channels = matches!(command, ListChannels);
            let server_pin = whoami.then(|| product.server_pin.clone());
            // An invite preview (work package 11) is unauthenticated: its own
            // per-IP bucket (not the password one), then a read on the read
            // pool with the live presence and stream counts.
            let preview = if matches!(command, PreviewInvite { .. }) {
                product.preview_limits.admit(origin, Instant::now())?;
                Some((product.now_ms(), product.snapshot_live_video_by_channel()))
            } else {
                None
            };
            // A first join posts its "join" row (work package 11) in the same
            // transaction as the membership, on the writer. Its chat event
            // goes out under the commit publisher's lock while the writer is
            // still held, so it keeps its place in commit order (WP6).
            let join_events = join.then(|| (product.commit_publish.clone(), product.events.clone()));
            let deleted_role = match (&command, &effects.access_scope) {
                (DeleteRole { role_id }, AccessScope::DeletedRole(rooms)) if product.preview.is_some() => {
                    Some((*role_id, rooms.clone()))
                }
                _ => None,
            };
            // B-09 & A1: decode/resize avatars & server icons and run Argon2
            // password hashing/verification outside the SQLite write slot so
            // concurrent chat writes never wait on CPU-heavy work.
            let sign_in_username = if let SignIn { ref username, .. } = command {
                Some(username.clone())
            } else {
                None
            };
            let prepared_account = match command {
                SignIn {
                    username,
                    password,
                    remember_device,
                } => {
                    let _permit = password_slot;
                    product
                        .passwords
                        .check_sign_in(&username, origin, Instant::now())?;
                    let lookup_user = username.clone();
                    let lookup_pwd = password.clone();
                    let lookup = product
                        .with_read_db(move |db| {
                            accounts::lookup_sign_in(db, &lookup_user, lookup_pwd.expose())
                        })
                        .await?;
                    let verified = tokio::task::spawn_blocking(move || {
                        accounts::verify_sign_in_lookup(lookup, password.expose())
                    })
                    .await?;
                    let (member, expected_hash) = match verified {
                        Ok(ok) => ok,
                        Err(err) => {
                            if matches!(
                                err.downcast_ref::<accounts::Denied>(),
                                Some(
                                    accounts::Denied::InvalidCredentials | accounts::Denied::Banned
                                )
                            ) {
                                product.passwords.record_sign_in_failure(
                                    &username,
                                    origin,
                                    Instant::now(),
                                );
                            }
                            return Err(err);
                        }
                    };
                    PreparedAccount::SignIn {
                        member,
                        expected_hash,
                        remember_device,
                    }
                }
                Upgrade { username, password } => {
                    let _permit = password_slot;
                    let token = session
                        .clone()
                        .ok_or_else(|| anyhow::Error::from(accounts::Denied::Unauthenticated))?;
                    let lookup_user = username.clone();
                    let lookup_pwd = password.clone();
                    let lookup = product
                        .with_read_db(move |db| {
                            accounts::lookup_upgrade(db, &token, &lookup_user, lookup_pwd.expose())
                        })
                        .await?;
                    let prepared = tokio::task::spawn_blocking(move || {
                        accounts::prepare_upgrade(lookup, username, password.expose())
                    })
                    .await??;
                    PreparedAccount::Upgrade(prepared)
                }
                Recover {
                    username,
                    recovery_code,
                    new_password,
                } => {
                    let _permit = password_slot;
                    let prep_user = username.clone();
                    let prep_code = recovery_code.clone();
                    let password_hash = tokio::task::spawn_blocking(move || {
                        accounts::prepare_recover(
                            &prep_user,
                            prep_code.expose(),
                            new_password.expose(),
                        )
                    })
                    .await??;
                    PreparedAccount::Recover {
                        username,
                        recovery_code,
                        password_hash,
                    }
                }
                RedeemReset {
                    reset_code,
                    new_password,
                    username,
                } => {
                    let _permit = password_slot;
                    let prep_code = reset_code.clone();
                    let password_hash = tokio::task::spawn_blocking(move || {
                        accounts::prepare_redeem_reset(prep_code.expose(), new_password.expose())
                    })
                    .await??;
                    PreparedAccount::RedeemReset {
                        reset_code,
                        password_hash,
                        username,
                    }
                }
                ChangePassword {
                    current_password,
                    new_password,
                } => {
                    let _permit = password_slot;
                    let token = session
                        .clone()
                        .ok_or_else(|| anyhow::Error::from(accounts::Denied::Unauthenticated))?;
                    let lookup_new = new_password.clone();
                    let lookup = product
                        .with_read_db(move |db| {
                            accounts::lookup_change_password(db, &token, lookup_new.expose())
                        })
                        .await?;
                    let prepared = tokio::task::spawn_blocking(move || {
                        accounts::prepare_change_password(
                            lookup,
                            current_password.expose(),
                            new_password.expose(),
                        )
                    })
                    .await??;
                    PreparedAccount::ChangePassword(prepared)
                }
                SetProfile {
                    display_name,
                    avatar_rgba,
                    avatar_image,
                    bio,
                } if avatar_rgba.is_some() || avatar_image.is_some() => {
                    let token = session
                        .clone()
                        .ok_or_else(|| anyhow::Error::from(accounts::Denied::Unauthenticated))?;
                    product
                        .with_read_db(move |db| accounts::authenticate(db, &token))
                        .await?;
                    if let Some(name) = display_name.as_deref() {
                        accounts::validate_profile_display_name(name)?;
                    }
                    let avatar = tokio::task::spawn_blocking(move || {
                        accounts::prepare_member_avatar(avatar_rgba.as_deref(), avatar_image)
                    })
                    .await??;
                    PreparedAccount::SetProfile {
                        display_name,
                        avatar,
                        bio,
                    }
                }
                SetServerProfile {
                    name,
                    icon: Some(Some(icon)),
                } => {
                    prepare_server_profile(
                        product,
                        session.clone(),
                        name,
                        icon.content_type,
                        icon.data_b64,
                    )
                    .await?
                }
                other => PreparedAccount::Raw(other),
            };
            let cleared_dm_routes: Arc<Mutex<Vec<i64>>> = Arc::default();
            let cleared_dm_routes_exec = cleared_dm_routes.clone();
            let evicted_sessions = Arc::new(AtomicBool::new(false));
            let evicted_sessions_exec = evicted_sessions.clone();
            let sign_in_evict_prod = product.clone();
            let execute = move |db: &mut Db| {
                if let Some((role, rooms)) = &deleted_role {
                    // Its grants, before the delete removes them.
                    *rooms.lock().unwrap() = Some(voice_preview::role_rooms(db, *role)?);
                }
                let mut result = match prepared_account {
                    PreparedAccount::SignIn {
                        member,
                        expected_hash,
                        remember_device,
                    } => {
                        let (reply, evicted) = accounts::finish_sign_in_with_eviction(
                            db,
                            member,
                            &expected_hash,
                            remember_device,
                        )?;
                        if evicted > 0 {
                            sign_in_evict_prod.close_unauthorized_live_peers(db);
                            evicted_sessions_exec.store(true, Ordering::Release);
                        }
                        reply
                    }
                    PreparedAccount::Upgrade(prepared) => {
                        let token = session
                            .as_deref()
                            .ok_or(accounts::Denied::Unauthenticated)?;
                        accounts::finish_upgrade(db, token, prepared)?
                    }
                    PreparedAccount::Recover {
                        username,
                        recovery_code,
                        password_hash,
                    } => accounts::finish_recover(
                        db,
                        &username,
                        recovery_code.expose(),
                        &password_hash,
                    )?,
                    PreparedAccount::RedeemReset {
                        reset_code,
                        password_hash,
                        username,
                    } => accounts::finish_redeem_reset(
                        db,
                        reset_code.expose(),
                        &password_hash,
                        username.as_deref(),
                    )?,
                    PreparedAccount::ChangePassword(prepared) => {
                        let token = session
                            .as_deref()
                            .ok_or(accounts::Denied::Unauthenticated)?;
                        accounts::finish_change_password(db, token, prepared)?
                    }
                    PreparedAccount::SetProfile {
                        display_name,
                        avatar,
                        bio,
                    } => accounts::execute_set_profile_prepared(
                        db,
                        session.as_deref(),
                        display_name,
                        avatar,
                        bio,
                    )?,
                    PreparedAccount::SetServerProfile { name, icon } => {
                        accounts::execute_set_server_profile_prepared(
                            db,
                            session.as_deref(),
                            name,
                            icon,
                        )?
                    }
                    PreparedAccount::Raw(PreviewInvite { invite }) => {
                        let (now_ms, live_video) = preview.unwrap_or_default();
                        accounts::preview_invite_at(db, invite.expose(), now_ms, &live_video)?
                    }
                    PreparedAccount::Raw(Join {
                        invite,
                        join_secret,
                        display_name,
                        username,
                        device_id,
                    }) => {
                        let (reply, first_join) = accounts::join_with_hook_and_username(
                            db,
                            invite.expose(),
                            join_secret.expose(),
                            &display_name,
                            username.as_deref(),
                            device_id.as_ref().map(accounts::Secret::expose),
                            history::announce_join_in_tx,
                        )?;
                        if let Some(Some((channel_id, change_seq))) = first_join
                            && let Some((commit_publish, events)) = &join_events
                        {
                            let _order = commit_publish.lock().unwrap();
                            events.emit(ServerEvent::Chat {
                                channel_id,
                                change_seq,
                            });
                        }
                        reply
                    }
                    PreparedAccount::Raw(command) => {
                        let (reply, cleared) =
                            accounts::execute_with_dm_routes(db, session.as_deref(), command)?;
                        if !cleared.is_empty() {
                            cleared_dm_routes_exec.lock().unwrap().extend(cleared);
                        }
                        reply
                    }
                };
                if list_channels {
                    // The member's read state of every channel they can read.
                    let mut read = history::execute(
                        db,
                        session.as_deref(),
                        history::Command::ReadState { channel_ids: None },
                    )?;
                    let mut states = match read["read"].take() {
                        Value::Array(states) => states,
                        _ => Vec::new(),
                    };
                    // The channel list and the read states share one reply:
                    // the states get what the list leaves.
                    let rest = json_byte_len(&result)?;
                    history::fit_read_states(
                        &mut states,
                        EVENT_PAGE_BYTES.saturating_sub(rest + 64),
                    );
                    result["read_state"] = Value::Array(states);
                }
                if let Some(pin) = server_pin {
                    result["server_pin"] = pin.into();
                    result["server_version"] = env!("CARGO_PKG_VERSION").into();
                    result["features"] = json!([
                        "single_active_client",
                        "soundboard",
                        "emojis",
                        "dms",
                        "reactions",
                        "edit_message",
                        "typing",
                        "events",
                        "read_state",
                        "threads",
                        "pins",
                        "permissions",
                        "moderation",
                        "voice_invites",
                        "channel_management",
                        "password_self_service",
                        "offline_voice_invites",
                        "cross_server_dms"
                    ]);
                }
                Ok(result)
            };
            let reply_result = if effects.revokes {
                product.change(execute).await
            } else if read_only {
                product.with_read_db(execute).await
            } else {
                product.with_write_db(execute).await
            };
            // Only genuine credential failures in `verify_sign_in_lookup` count
            // toward sign-in backoff; a post-verify password-change/reset race
            // in `finish_sign_in_with_eviction` still returns generic
            // `invalid_credentials` without penalizing the user.
            if let Some(username) = sign_in_username.as_deref()
                && reply_result.is_ok()
            {
                product.passwords.record_sign_in_success(username, origin);
            }
            let reply = reply_result?;
            let sign_in_evicted = evicted_sessions.load(Ordering::Acquire);
            if sign_in_evicted && let Some(state) = &product.preview {
                state.access_changed();
            }
            // A replayed join (the same join secret, `retried: true`) changes
            // no membership: no roster event and no preview revision, as for
            // any read (only a first join publishes).
            if join && reply.get("retried").and_then(Value::as_bool) == Some(true) {
                effects.member_mut = false;
            }
            if let Some(state) = &product.preview
                && (effects.revokes || effects.channel_mut || effects.member_mut)
            {
                // A role, grant, member or session change may change who
                // may join a room: those rooms' preview revisions move (C1).
                match effects.access_scope {
                    AccessScope::None => {}
                    AccessScope::Rooms(rooms) => state.access_changed_in(&rooms),
                    AccessScope::Role(role) => {
                        // Read after the commit: the role's grants as they
                        // stand once its holders changed.
                        match product
                            .with_read_db(move |db| voice_preview::role_rooms(db, role))
                            .await
                        {
                            Ok(rooms) => state.access_changed_in(&rooms),
                            Err(_) => state.access_changed(),
                        }
                    }
                    AccessScope::DeletedRole(rooms) => match rooms.lock().unwrap().take() {
                        Some(rooms) => state.access_changed_in(&rooms),
                        None => state.access_changed(),
                    },
                    AccessScope::All => state.access_changed(),
                }
                // Losing a room through a role (unassigned or deleted) is a
                // per-viewer denial like a revoked grant: the host-wide
                // `channels` event, never a room-scoped one (C1).
                if effects.role_revoked && !effects.channel_mut {
                    product.emit(ServerEvent::Channels);
                }
            }
            if let Some((mid, kind)) = effects.kick_or_ban {
                product.clear_member_typing(mid);
                product.clear_member_server_muted(mid);
                if kind == "kicked" || kind == "banned" {
                    let reason = reply.get("reason").and_then(Value::as_str).map(str::to_owned);
                    let actor_id = reply
                        .get("actor_id")
                        .or_else(|| reply.get("banned_by"))
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                    product.emit(ServerEvent::Moderation {
                        member_id: mid,
                        action: kind.into(),
                        reason,
                        actor_id,
                        channel_id: None,
                        target_channel_id: None,
                    });
                }
            }
            if let Some(cid) = effects.delete_channel_id
                && reply.get("deleted").and_then(Value::as_bool) == Some(true)
            {
                product.soundboard.stop(product, cid);
                product.forget_channel(cid);
            }
            if let Some(target_member) = effects.perm_event {
                product.emit(ServerEvent::Permissions {
                    member_id: target_member,
                });
            }
            let dm_route_cleared: Vec<i64> =
                std::mem::take(&mut *cleared_dm_routes.lock().unwrap());
            if !dm_route_cleared.is_empty() {
                product.events.emit_batch(
                    dm_route_cleared
                        .into_iter()
                        .map(|channel_id| ServerEvent::DmRoute { channel_id }),
                );
            }
            if effects.channel_mut {
                product.emit(ServerEvent::Channels);
            }
            if effects.member_mut {
                product.emit(ServerEvent::Members);
            }
            if roster_mut || sign_in_evicted {
                product.sync_presence_all().await;
            }
            Ok(reply)
        }
        Request::Admin(command) => {
            if local_admin
                && session
                    .as_deref()
                    .is_some_and(|s| bool::from(s.as_bytes().ct_eq(product.admin_key.as_bytes())))
            {
                match command {
                    Operator::Account(command) => {
                        let roster_mut =
                            matches!(command, accounts::AdminCommand::RevokeSessions { .. });
                        let reply = if accounts::admin_is_read_only(&command) {
                            product
                                .with_read_db(move |db| accounts::admin(db, command))
                                .await?
                        } else if roster_mut {
                            product
                                .change(move |db| accounts::admin(db, command))
                                .await?
                        } else {
                            product
                                .with_write_db(move |db| accounts::admin(db, command))
                                .await?
                        };
                        if let Some(state) = &product.preview
                            && roster_mut
                        {
                            state.access_changed();
                        }
                        if roster_mut {
                            product.sync_presence_all().await;
                        }
                        Ok(reply)
                    }
                    Operator::Host(HostCommand::Status) => {
                        let storage = product.with_read_db(history::operator_policy).await?;
                        let certificate_valid_now =
                            product.listeners.https_certificate.map(|c| c.valid_now());
                        Ok(
                            json!({"state":"running", "process_id":std::process::id(), "listeners":product.listeners, "https_certificate_valid_now":certificate_valid_now, "storage":storage}),
                        )
                    }
                    Operator::Host(HostCommand::Stop) => Ok(json!({"state":"stopping"})),
                    Operator::Host(HostCommand::SetStorage {
                        max_file_bytes,
                        max_total_bytes,
                        retention_secs,
                    }) => {
                        let mut publish = product.commit_publisher();
                        product
                            .with_write_db(move |db| {
                                Ok(serde_json::to_value(history::configure_with_commit(
                                    db,
                                    &history::ConfigUpdate {
                                        max_file_bytes,
                                        max_total_bytes,
                                        retention_secs: retention_secs
                                            .map(|opt| opt.filter(|&s| s > 0)),
                                        ..Default::default()
                                    },
                                    &mut publish,
                                )?)?)
                            })
                            .await
                    }
                }
            } else {
                Err(accounts::Denied::Forbidden.into())
            }
        }
        Request::Presence { channel } => {
            // Pure WAL-read-only path: does not take `changes` (which only
            // serializes post-commit revocation cleanup against media
            // admission and format updates) and never blocks on a SQLite writer.
            let prod = product.clone();
            product
                .with_read_db(move |db| {
                    let token = session.as_deref().unwrap_or("");
                    let member = access(db, token, channel)?;
                    if let Some(state) = &prod.preview {
                        state.pause("access_checked");
                    }
                    let _presence_guard = prod.lock_presence_gate();
                    let now_ms = prod.now_ms();
                    let perms = prod.perm_cache.snapshot(db)?;
                    let occupants = accounts::workspace_presence::voice_members_with(
                        db,
                        channel,
                        now_ms,
                        Some(&perms),
                    )?;
                    // The room's live members, microphones and tracks. The
                    // owner fields come from `bandwidth`, one allocator
                    // snapshot per capture (WP14).
                    let capture = |peers: &HashMap<usize, Live>,
                                   bandwidth: &mut crate::bandwidth::Bandwidth| {
                        let active = peers.values().filter(|p| {
                            p.channel == channel && p.connection.close_reason().is_none()
                        });
                        let members: BTreeSet<_> = active.clone().map(|p| p.member).collect();
                        let room_live = snapshot_live_room(active.clone(), channel);
                        let tracks: Vec<_> = active
                            .clone()
                            .filter_map(|p| {
                                let (id, kind) = p.track?;
                                let mut track = p.describe_track(active.clone())?;
                                // Streaming v1: only the publishing session.
                                let publisher = if prod.streaming.is_some() {
                                    p.session == token
                                } else {
                                    p.member == member
                                };
                                if publisher
                                    && kind == "video"
                                    && let Some(allocation) = bandwidth.allocation(channel, id)
                                {
                                    track["allocation"] = json!(allocation);
                                }
                                Some(track)
                            })
                            .collect();
                        (members, room_live, tracks)
                    };
                    let (members, room_live, tracks) = {
                        let peers = prod.live.lock().unwrap();
                        let mut bandwidth = prod.bandwidth.lock().unwrap();
                        capture(&peers, &mut bandwidth)
                    };
                    if let Some(state) = &prod.preview {
                        state.pause("presence_live_captured");
                    }
                    let room_live = room_live.finish();
                    // Unlapsed leases and live microphones in room-session
                    // order, reconciled through the same announcer used by
                    // mutations and the 1 s expiry tick.
                    let (voice_members, changed) = prod
                        .presence
                        .lock()
                        .unwrap()
                        .reconcile_room(channel, &occupants, &room_live.mics, room_live.media);
                    if changed {
                        prod.emit(ServerEvent::Presence {
                            channel_id: channel,
                        });
                    }
                    let server_muted_set = prod.server_muted_set(&voice_members);
                    let server_muted_members: Vec<i64> =
                        server_muted_set.iter().copied().collect();
                    let Some(state) = &prod.preview else {
                        drop(_presence_guard);
                        let active_soundboards = prod.soundboard.active_list_json(channel);
                        return Ok(
                            json!({"channel":channel,"members":members,"voice_members":voice_members,"server_muted_members":server_muted_members,"tracks":tracks,"soundboards":active_soundboards}),
                        );
                    };
                    // Room previews: occupancy follows the roster (C2); then
                    // the live part is taken again and the reply is stamped
                    // with the room's revision while the live-peer lock still
                    // holds, so the revision describes this very snapshot (C1).
                    let leases = prod.streaming_leases(db, Some(channel), now_ms);
                    state.reconcile(
                        &prod,
                        &BTreeMap::from([(channel, voice_members.clone())]),
                        false,
                        leases.as_ref(),
                    );
                    let reply = {
                        let peers = prod.live.lock().unwrap();
                        // The owner fields and the room's grants (which move
                        // its revision) from the same allocator snapshot.
                        let mut bandwidth = prod.bandwidth.lock().unwrap();
                        let (members, _, mut tracks) = capture(&peers, &mut bandwidth);
                        let grants = prod
                            .streaming
                            .is_some()
                            .then(|| streaming::room_grants(&peers, &mut bandwidth, channel));
                        drop(bandwidth);
                        let view =
                            voice_preview::live_view(&peers, channel, state.counts_sessions());
                        voice_preview::annotate_tracks(&mut tracks, &view);
                        let active_soundboards = prod.soundboard.active_list_json(channel);
                        let mut reply = json!({"channel":channel,"members":members,"voice_members":voice_members,"server_muted_members":server_muted_members,"tracks":tracks,"soundboards":active_soundboards});
                        let mut wide = voice_preview::room_wide(&reply);
                        if let Some(grants) = grants {
                            // A grant change moves the revision too.
                            wide["grants"] = grants;
                            reply["streaming_version"] = 1.into();
                            reply["stream_quality_version"] = 1.into();
                            // Earlier v1 hosts reject unknown metric names.
                            reply["stream_quality_playback"] = true.into();
                            reply["stream_quality_pressure"] = true.into();
                            reply["stream_quality_gaps"] = true.into();
                            reply["stream_quality_loss_peak"] = true.into();
                            reply["stream_quality_pipeline"] = true.into();
                            reply["stream_quality_game"] = true.into();
                        }
                        // Where the Windows app sends a native share.
                        let (native_host, native_port) = health_api::member_native_endpoint(&prod);
                        reply["native_port"] = native_port.into();
                        if let Some(host) = native_host {
                            reply["native_host"] = host.into();
                        }
                        reply["voice_preview"] = state.presence(
                            channel,
                            member,
                            &voice_members,
                            &view,
                            &wide,
                            &server_muted_set,
                        )?;
                        reply
                    };
                    drop(_presence_guard);
                    // Authorised against the committed state as the reply
                    // leaves, not only as it began (C1).
                    access(db, token, channel)?;
                    if let Some(hook) = &prod.presence_hooks.after_presence_snapshot {
                        hook();
                    }
                    Ok(reply)
                })
                .await
        }
        Request::History(mut command) => {
            // B-14 / W1: keep legacy DownloadChunk paced on `backfill` during a
            // live call, pace UploadChunk per-session with a fair share of
            // `NOISE_UPLOAD_KBPS` (default 32 Mbps) at full 64 KiB chunks, and
            // never block `history.sync` behind bulk transfers.
            let live = !product.live.lock().unwrap().is_empty();
            let chunk_hint = matches!(
                command,
                history::Command::StartUpload { .. } | history::Command::UploadChunk { .. }
            );
            let mut pace = if live && background::download_bulk(&command) {
                background::limit_response(&mut command);
                Some(
                    timeout(Duration::from_secs(2), async {
                        let gate = product.backfill.lock().await;
                        tokio::time::sleep_until(*gate).await;
                        gate
                    })
                    .await
                    .map_err(|_| anyhow!("server busy"))?,
                )
            } else {
                None
            };
            if live && matches!(command, history::Command::UploadChunk { .. }) {
                let token = session
                    .clone()
                    .ok_or_else(|| anyhow::Error::from(accounts::Denied::Unauthenticated))?;
                let member_id = product
                    .with_read_db(move |db| accounts::authenticate(db, &token))
                    .await?;
                let raw_bytes = match &command {
                    history::Command::UploadChunk { data_b64, .. } => {
                        (data_b64.len() / 4 * 3).clamp(1, history::MAX_CHUNK_BYTES)
                    }
                    _ => unreachable!(),
                };
                if let Some(wait_until) = product.upload_pacer.reserve(member_id, raw_bytes)? {
                    tokio::select! {
                        biased;
                        () = product.requests.wait_stopping() => {
                            return Err(anyhow!("server stopping"));
                        }
                        () = tokio::time::sleep_until(wait_until) => {}
                    }
                }
            }
            // WP6: writes go through the serialized writer and the commit gate;
            // `commit_publisher` commits and publishes the request's `expired`
            // chunks and its `chat` / `read` event in commit order.
            let hook = product.presence_hooks.history_hook.clone();
            let pending_write = if matches!(command, history::Command::Sync { .. }) {
                let (read_session, read_cmd) = (session.clone(), command);
                let (maybe_value, read_cmd) = product
                    .with_read_db(move |db| {
                        let out =
                            history::try_sync_read_only(db, read_session.as_deref(), &read_cmd)?;
                        Ok((out, read_cmd))
                    })
                    .await?;
                maybe_value.ok_or((read_cmd, session))
            } else if history::is_read_only(&command) {
                Ok(product
                    .with_read_db(move |db| history::execute(db, session.as_deref(), command))
                    .await?)
            } else {
                Err((command, session))
            };
            let mut value = match pending_write {
                Ok(value) => value,
                Err((command, session)) => {
                    let pin = product.server_pin_bytes;
                    let mut publish = product.commit_publisher();
                    let push = product.push.clone();
                    product
                        .with_write_db(move |db| {
                            let sending = matches!(command, history::Command::SendMessage { .. });
                            let value = history::execute_with_commit_and_pin(
                                db,
                                session.as_deref(),
                                command,
                                Some(&pin),
                                hook.as_deref(),
                                &mut publish,
                            )?;
                            if sending && let Some(push) = push {
                                push.message(&value);
                            }
                            Ok(value)
                        })
                        .await?
                }
            };
            if chunk_hint {
                value["max_chunk_bytes"] = history::MAX_CHUNK_BYTES.into();
            }
            if let Some(next) = pace.as_mut() {
                let bytes = json_byte_len(&value)?;
                **next = Instant::now()
                    + Duration::from_secs_f64(
                        bytes as f64 * 0.008 / f64::from(product.backfill_kbps),
                    );
            }
            Ok(value)
        }
        Request::VideoFormat {
            channel,
            source,
            format,
        } => renditions::update_source_format(product, session, channel, source, format).await,
        Request::Rendition(request) => renditions::request(product, session, request).await,
        Request::Soundboard(cmd) => {
            let token = session
                .clone()
                .ok_or_else(|| anyhow::Error::from(accounts::Denied::Unauthenticated))?;
            match cmd {
                SoundboardRequest::Play {
                    channel_id,
                    clip_id,
                } => {
                    let t = token.clone();
                    let member = product
                        .with_read_db(move |db| {
                            let m = access_with_perms(
                                db,
                                &t,
                                channel_id,
                                accounts::PERM_CONNECT_VOICE | accounts::PERM_SPEAK,
                            )?;
                            ensure!(
                                !accounts::is_server_muted(db, m)?,
                                accounts::Denied::Forbidden
                            );
                            Ok(m)
                        })
                        .await?;
                    soundboard::play(product, token, member, channel_id, clip_id).await
                }
                SoundboardRequest::Stop { channel_id } => {
                    product
                        .with_read_db(move |db| {
                            let m = accounts::authenticate(db, &token)?;
                            accounts::require_channel(db, m, channel_id, "voice")?;
                            let can_speak = accounts::permissions::has_channel_permission(
                                db,
                                m,
                                channel_id,
                                accounts::PERM_CONNECT_VOICE | accounts::PERM_SPEAK,
                            )?;
                            let can_mod = accounts::permissions::has_server_permission(
                                db,
                                m,
                                accounts::PERM_MUTE_MEMBERS,
                            )?;
                            ensure!(can_speak || can_mod, accounts::Denied::Forbidden);
                            Ok(())
                        })
                        .await?;
                    let stopped = product.soundboard.stop(product, channel_id);
                    Ok(json!({"stopped": stopped, "channel_id": channel_id}))
                }
            }
        }
        Request::Typing(cmd) => {
            let token = session
                .ok_or_else(|| anyhow::Error::from(accounts::Denied::Unauthenticated))?;
            let (channel_id, set) = match cmd {
                TypingRequest::Set { channel_id } => (channel_id, true),
                TypingRequest::List { channel_id } => (channel_id, false),
            };
            let now_ms = product.now_ms();
            if set {
                product.check_typing_rate(&token, now_ms)?;
            }
            let member = product
                .with_read_db(move |db| {
                    let m = accounts::authenticate(db, &token)?;
                    if set {
                        accounts::require_chat_permission(
                            db,
                            m,
                            channel_id,
                            accounts::PERM_SEND_MESSAGES,
                        )?;
                    } else {
                        accounts::require_chat_channel(db, m, channel_id)?;
                    }
                    Ok(m)
                })
                .await?;
            let members = if set {
                let (list, should_emit) = product.mark_typing(channel_id, member, now_ms);
                if should_emit {
                    product.emit(ServerEvent::Typing {
                        channel_id,
                        member_id: member,
                        at_ms: now_ms,
                        ttl_ms: TYPING_TTL_MS,
                    });
                }
                list
            } else {
                product.typing_members(channel_id)
            };
            Ok(json!({"channel_id": channel_id, "member_ids": members}))
        }
        Request::Events(EventsRequest::Wait {
            since,
            timeout_ms,
            preview_since,
        }) => {
            // `preview_since` is a room preview field: when room previews are
            // off (`NOISE_VOICE_PREVIEW=0`) it is refused like any unknown field.
            ensure!(
                preview_since.is_none() || product.preview.is_some(),
                "invalid request"
            );
            // With the flag on, `null` is the same as leaving it out.
            let preview_since = preview_since.flatten();
            let token = session
                .ok_or_else(|| anyhow::Error::from(accounts::Denied::Unauthenticated))?;
            let preview = product.preview.as_ref();
            // A reader behind the head gets its page at once. The page is
            // built in the read that checks the session (C3), and that read
            // also hands a just-removed session its kick or ban reason, so
            // no separate check comes first.
            match product.events.replay(since) {
                Replay::Gap => return resync_page(product, token, preview_since).await,
                Replay::Events(missed) if !missed.is_empty() => {
                    let latest = missed.last().map_or(since, |(s, _)| *s);
                    return wait_page(product, token, latest, missed, preview_since, true)
                        .await;
                }
                Replay::Events(_) => {}
            }
            let t = token.clone();
            let entry = product
                .with_event_db(move |db| match accounts::authenticate(db, &t) {
                    Ok(member) => Ok(Ok((member, crate::health::is_owner(db, member)?))),
                    Err(err)
                        if err.downcast_ref::<accounts::Denied>()
                            == Some(&accounts::Denied::Removed) =>
                    {
                        if let Some(mid) = accounts::removed_session_member(db, &t)? {
                            Ok(Err(mid))
                        } else {
                            Err(err)
                        }
                    }
                    Err(err) => Err(err),
                })
                .await?;
            let (member, owner) = match entry {
                Ok(entry) => entry,
                Err(removed_mid) => {
                    // Allow a just-kicked/banned session to pick up its pending
                    // moderation reason event once without parking; otherwise
                    // immediately return `member_removed`.
                    if let Replay::Events(missed) = product.events.replay(since)
                        && missed.iter().any(|(_, ev)| removal_reason(ev, removed_mid))
                    {
                        let latest = missed.last().map_or(since, |(s, _)| *s);
                        return wait_page(product, token, latest, missed, preview_since, true)
                            .await;
                    }
                    return Err(accounts::Denied::Removed.into());
                }
            };
            if let Some(auth) = auth {
                auth.mark_authenticated();
            }
            let wait_ms = timeout_ms.unwrap_or(10_000).clamp(100, 15_000);
            // A reader the ring has overrun (one large commit, or a burst
            // while it was away) gets `resync` at the head instead of a
            // silent skip: it refetches its state, then waits from there
            // (resync_page: checked at delivery like any other page).
            // Subscribe before looking, so no preview change is missed.
            let mut preview_rx = preview.map(|state| state.subscribe());
            let preview_pending = match (preview, preview_since) {
                (Some(state), Some(since)) => state.pending(since),
                _ => false,
            };
            // Subscribe before looking, so no host event is missed either.
            let mut rx = product.events.subscribe();
            // Everything up to `judged` is known not to concern this member
            // (events addressed to others, judged in memory): a wake for
            // those alone leaves the wait parked, and the page starts after
            // them, as `visible_events` would have filtered them out.
            let mut judged = since;
            // A wait that was woken, or that received no host event while
            // following room previews, answers with the host's events after
            // `judged` as the ring holds them now, and `judged` itself when
            // there are none, so its `seq` never moves past an event it did
            // not deliver or filter (C3; WP6 resync).
            let settle = |point: Option<&'static str>, judged: u64| -> Replay {
                if let (Some(state), Some(point)) = (preview, point) {
                    state.pause_async(point);
                }
                product.events.replay(judged)
            };
            let (current, missed) = match product.events.replay_with_head(since) {
                (_, Replay::Gap) => return resync_page(product, token, preview_since).await,
                (head, Replay::Events(missed)) => (head, missed),
            };
            let (latest, batch) = if !missed.is_empty() {
                let latest = missed.last().map_or(since, |(s, _)| *s);
                (latest, missed)
            } else {
                if (since == 0 && current > 0) || since > current {
                    // `since == 0` bootstraps a new client immediately to the
                    // current head (`>= INITIAL_EVENT_SEQ`, always non-zero so
                    // the client's next wait parks cleanly); `since > current`
                    // resets a cursor from a prior run or `u64::MAX` to the
                    // current head without spinning at 0.
                    if preview.is_none() {
                        return Ok(json!({"seq": current, "events": []}));
                    }
                    (current, Vec::new())
                } else {
                    let replay = if preview_pending {
                        // Preview events are waiting: the host's own part is
                        // asked without waiting (C3).
                        settle(Some("events_host_checked"), judged)
                    } else {
                        if let Some(hook) = &product.presence_hooks.wait_subscribed {
                            hook();
                        }
                        let deadline =
                            tokio::time::Instant::now() + Duration::from_millis(wait_ms);
                        loop {
                            // A preview change wakes the wait only when this
                            // wait follows the preview cursor.
                            let preview_woken = async {
                                match (&mut preview_rx, preview_since) {
                                    (Some(rx), Some(_)) => {
                                        if rx.changed().await.is_err() {
                                            std::future::pending::<()>().await;
                                        }
                                    }
                                    _ => std::future::pending::<()>().await,
                                }
                            };
                            tokio::select! {
                                biased;
                                () = product.requests.wait_stopping() => {
                                    // The cursor stays where it was: nothing
                                    // after it was delivered.
                                    return Ok(match preview {
                                        Some(state) => json!({"seq": since, "events": [], "preview_seq": preview_since.unwrap_or_else(|| state.top())}),
                                        None => json!({"seq": since, "events": []}),
                                    });
                                }
                                changed = timeout_at(deadline, rx.changed()) => match changed {
                                    // Woken: only events after `judged` are
                                    // new, and only one that may concern this
                                    // member (or a gap) ends the wait.
                                    Ok(Ok(())) => match product
                                        .events
                                        .probe(judged, |event| event.may_concern(member, owner))
                                    {
                                        Probe::Quiet(upto) => judged = upto,
                                        Probe::Gap | Probe::Relevant => break settle(None, judged),
                                    },
                                    // Nothing for this member arrived: the
                                    // cursor stays where it was (an event
                                    // published after the timeout is not
                                    // skipped), and with no preview part to
                                    // answer either, no second check is due:
                                    // nothing is delivered.
                                    _ if judged == since
                                        && (preview.is_none()
                                            || (product.events.latest() <= since
                                                && preview_since.is_none_or(|ps| {
                                                    preview.is_some_and(|state| !state.pending(ps))
                                                }))) =>
                                    {
                                        return Ok(match preview {
                                            Some(state) => json!({"seq": since, "events": [], "preview_seq": preview_since.unwrap_or_else(|| state.top())}),
                                            None => json!({"seq": since, "events": []}),
                                        });
                                    }
                                    // Events that do not concern this member
                                    // were skipped (or previews moved): the
                                    // page moving the cursor past them is
                                    // delivered like any other (C3).
                                    _ => break settle(None, judged),
                                },
                                // Woken by a preview change: the host's answer
                                // below still authenticates the session (C3).
                                () = preview_woken => break settle(Some("events_preview_woken"), judged),
                            }
                        }
                    };
                    match replay {
                        Replay::Gap => return resync_page(product, token, preview_since).await,
                        Replay::Events(batch) => {
                            let latest = batch.last().map_or(judged, |(s, _)| *s);
                            (latest, batch)
                        }
                    }
                }
            };
            // Access is checked at delivery, for replay and live events alike,
            // so a grant revoked while the request waited is honoured. The
            // cursor still moves past what was filtered out; a page cut for
            // size resumes after its last event.
            wait_page(product, token, latest, batch, preview_since, false).await
        }
        Request::Gifs(cmd) => {
            let token = session
                .ok_or_else(|| anyhow::Error::from(accounts::Denied::Unauthenticated))?;
            let member = product
                .with_read_db(move |db| accounts::authenticate(db, &token))
                .await?;
            match cmd {
                GifRequest::Status => Ok(product.klipy.status()),
                GifRequest::Trending { page, per_page } => {
                    product
                        .klipy
                        .trending(member, page.unwrap_or(1), per_page.unwrap_or(24))
                        .await
                }
                GifRequest::Search {
                    query,
                    page,
                    per_page,
                } => {
                    product
                        .klipy
                        .search(member, &query, page.unwrap_or(1), per_page.unwrap_or(24))
                        .await
                }
            }
        }
        Request::Health(command) => health_api::request(product, session, command, None).await,
        // When room previews are off (`NOISE_VOICE_PREVIEW=0`) the area keeps
        // the stock reply to an unknown area.
        Request::VoicePreview(command) => match &product.preview {
            Some(state) => state.request(product, session, command).await,
            None => Err(anyhow!("invalid request")),
        },
        // When streaming v1 is off (`NOISE_STREAMING_V1=0` or previews off)
        // the area keeps the stock reply to an unknown area.
        Request::Streaming(command) => match &product.streaming {
            Some(state) => state.request(product, session, command).await,
            None => Err(anyhow!("invalid request")),
        },
        Request::CrossDm(command) => {
            let pin = product.server_pin_bytes;
            if crate::cross_dm::is_read_only(&command) {
                let outcome = product
                    .with_read_db(move |db| {
                        crate::cross_dm::execute(
                            db,
                            session.as_deref(),
                            &pin,
                            approved_origin.as_deref(),
                            command,
                        )
                    })
                    .await?;
                Ok(outcome.value)
            } else {
                let token = session
                    .clone()
                    .ok_or_else(|| anyhow::Error::from(accounts::Denied::Unauthenticated))?;
                let member_id = product
                    .with_read_db(move |db| accounts::authenticate(db, &token))
                    .await?;
                product
                    .cross_dm_limits
                    .lock()
                    .unwrap()
                    .admit(member_id, std::time::Instant::now())?;
                let outcome = product
                    .with_write_db(move |db| {
                        crate::cross_dm::execute(
                            db,
                            session.as_deref(),
                            &pin,
                            approved_origin.as_deref(),
                            command,
                        )
                    })
                    .await?;
                if !outcome.changed_channels.is_empty() {
                    product.events.emit_batch(
                        outcome
                            .changed_channels
                            .into_iter()
                            .map(|channel_id| ServerEvent::DmRoute { channel_id }),
                    );
                }
                Ok(outcome.value)
            }
        }
        Request::Media(_) | Request::Rtc(_) => Err(accounts::Denied::Forbidden.into()),
    }
}

struct AccountEffects {
    revokes: bool,
    role_revoked: bool,
    channel_mut: bool,
    member_mut: bool,
    perm_event: Option<Option<i64>>,
    kick_or_ban: Option<(i64, &'static str)>,
    delete_channel_id: Option<i64>,
    /// The rooms whose preview revisions this change moves (C1, WP14): a grant
    /// moves its room, a role's holders the rooms granted it; a session, a
    /// member or a whole role going may change any room; a profile, moderator,
    /// join or channel layout change moves none (presence content they change,
    /// such as names, moves the revision through the room's shape).
    access_scope: AccessScope,
}

impl AccountEffects {
    fn of(flags: u8) -> Self {
        Self {
            revokes: (flags & 1) != 0,
            role_revoked: (flags & 2) != 0,
            channel_mut: (flags & 4) != 0,
            member_mut: (flags & 8) != 0,
            perm_event: None,
            kick_or_ban: None,
            delete_channel_id: None,
            access_scope: if (flags & 1) != 0 {
                AccessScope::All
            } else {
                AccessScope::None
            },
        }
    }

    fn perm(mut self, target: Option<i64>) -> Self {
        self.perm_event = Some(target);
        self
    }

    fn scope(mut self, scope: AccessScope) -> Self {
        self.access_scope = scope;
        self
    }

    fn kick(mut self, id: i64, kind: &'static str) -> Self {
        self.kick_or_ban = Some((id, kind));
        self
    }

    fn delete_ch(mut self, id: Option<i64>) -> Self {
        self.delete_channel_id = id;
        self
    }

    fn for_command(command: &accounts::Command) -> Self {
        use accounts::Command::*;
        const REVOKES: u8 = 1;
        const ROLE_REV: u8 = 2;
        const CHANNEL: u8 = 4;
        const MEMBER: u8 = 8;
        let ov_perm = |t: accounts::OverrideTarget, id: i64| {
            (t == accounts::OverrideTarget::Member).then_some(id)
        };
        match command {
            SignOut | ChangePassword { .. } | Recover { .. } | RedeemReset { .. } => {
                Self::of(REVOKES)
            }
            Join { .. } | SetProfile { .. } | UnbanMember { .. } | CreateRole { .. } => {
                Self::of(MEMBER)
            }
            KickMember { member_id, .. } => Self::of(REVOKES | MEMBER).kick(*member_id, "kicked"),
            BanMember { member_id, .. } => Self::of(REVOKES | MEMBER).kick(*member_id, "banned"),
            UpdateRole { .. } => Self::of(REVOKES | ROLE_REV | CHANNEL | MEMBER).perm(None),
            SetRolePermissions { .. } => Self::of(REVOKES | ROLE_REV | CHANNEL).perm(None),
            ReorderRoles { .. } => Self::of(MEMBER).perm(None),
            DeleteRole { .. } => Self::of(REVOKES | ROLE_REV | CHANNEL | MEMBER)
                .perm(None)
                .scope(AccessScope::DeletedRole(Arc::default())),
            AssignRole { role_id, member_id } => Self::of(REVOKES | MEMBER)
                .perm(Some(*member_id))
                .scope(AccessScope::Role(*role_id)),
            UnassignRole { role_id, member_id } => Self::of(REVOKES | ROLE_REV | MEMBER)
                .perm(Some(*member_id))
                .scope(AccessScope::Role(*role_id)),
            SetChannelOverrides {
                channel_id,
                target_type,
                target_id,
                ..
            } => Self::of(REVOKES | ROLE_REV | CHANNEL)
                .perm(ov_perm(*target_type, *target_id))
                .scope(AccessScope::Rooms(vec![*channel_id])),
            SetSectionOverrides {
                target_type,
                target_id,
                ..
            } => Self::of(REVOKES | ROLE_REV | CHANNEL).perm(ov_perm(*target_type, *target_id)),
            SetChannelSection { .. }
            | MoveChannel { .. }
            | ReorderChannels { .. }
            | DeleteSection { .. } => Self::of(REVOKES | CHANNEL).perm(None),
            DeleteChannel {
                channel_id,
                confirm_token,
            } => Self::of(REVOKES | CHANNEL).delete_ch(confirm_token.as_ref().map(|_| *channel_id)),
            CreateChannel { .. }
            | RenameChannel { .. }
            | CreateSection { .. }
            | RenameSection { .. }
            | ReorderSections { .. }
            | SetChannelIcon { .. }
            | SetChannelTopic { .. }
            | OpenDm { .. }
            | CreateEmoji { .. }
            | DeleteEmoji { .. }
            | CommitSoundboardUpload { .. }
            | DeleteSoundboardClip { .. }
            | SetServerProfile { .. } => Self::of(CHANNEL),
            _ => Self::of(0),
        }
    }
}

enum PreparedAccount {
    Raw(accounts::Command),
    SignIn {
        member: i64,
        expected_hash: String,
        remember_device: bool,
    },
    Upgrade(accounts::PreparedUpgrade),
    Recover {
        username: String,
        recovery_code: accounts::Secret,
        password_hash: String,
    },
    RedeemReset {
        reset_code: accounts::Secret,
        password_hash: String,
        username: Option<String>,
    },
    ChangePassword(accounts::PreparedChangePassword),
    SetProfile {
        display_name: Option<String>,
        avatar: Option<accounts::PreparedAvatar>,
        bio: Option<String>,
    },
    SetServerProfile {
        name: Option<Option<String>>,
        icon: Option<Option<accounts::PreparedServerIcon>>,
    },
}

async fn prepare_server_profile(
    product: &Product,
    session: Option<String>,
    name: Option<String>,
    content_type: String,
    data_b64: String,
) -> Result<PreparedAccount> {
    product
        .with_read_db(move |db| {
            accounts::require_server_permission(
                db,
                session.as_deref(),
                accounts::PERM_MANAGE_SERVER,
            )
        })
        .await?;
    let validated_name = name
        .as_deref()
        .map(accounts::validate_server_name_input)
        .transpose()?;
    let prepared_icon = tokio::task::spawn_blocking(move || {
        accounts::prepare_server_icon(content_type, &data_b64)
    })
    .await??;
    Ok(PreparedAccount::SetServerProfile {
        name: validated_name,
        icon: Some(Some(prepared_icon)),
    })
}
