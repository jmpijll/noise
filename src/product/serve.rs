use super::*;

pub async fn serve(endpoint: Endpoint, directory: &Path, budget: Option<u32>) -> Result<()> {
    serve_with_transport(
        endpoint,
        crate::transport::NativeTransport::Udp,
        directory,
        budget,
    )
    .await
}

#[doc(hidden)]
pub async fn serve_with_hooks(
    endpoint: Endpoint,
    directory: &Path,
    budget: Option<u32>,
    presence_hooks: PresenceHooks,
) -> Result<()> {
    serve_until_with_hooks(
        endpoint,
        crate::transport::NativeTransport::Udp,
        directory,
        budget,
        std::future::pending(),
        presence_hooks,
    )
    .await
}

/// `mode` must match the carrier used to construct the public endpoint.
pub async fn serve_with_transport(
    endpoint: Endpoint,
    mode: crate::transport::NativeTransport,
    directory: &Path,
    budget: Option<u32>,
) -> Result<()> {
    serve_until(endpoint, mode, directory, budget, std::future::pending()).await
}

/// Keep the state lock through network shutdown for either an operator stop
/// or a process signal. In-flight database transactions hold their own reference.
pub async fn serve_until(
    endpoint: Endpoint,
    mode: crate::transport::NativeTransport,
    directory: &Path,
    budget: Option<u32>,
    shutdown: impl std::future::Future<Output = Result<()>>,
) -> Result<()> {
    serve_until_with_hooks(
        endpoint,
        mode,
        directory,
        budget,
        shutdown,
        PresenceHooks::from_env(),
    )
    .await
}

pub(super) async fn serve_until_with_hooks(
    endpoint: Endpoint,
    mode: crate::transport::NativeTransport,
    directory: &Path,
    budget: Option<u32>,
    shutdown: impl std::future::Future<Output = Result<()>>,
    presence_hooks: PresenceHooks,
) -> Result<()> {
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join("host.lock"))?;
    lock.try_lock()
        .context("another Noise host is using this state directory")?;
    if let Some(hook) = &presence_hooks.startup {
        hook("locked", directory);
    }
    // The last host's port is dead: an operator command must wait for this
    // host's port (`local_admin` polls while `host.lock` is held) instead of
    // reaching the old one during the startup below (up to
    // `STARTUP_DB_BUSY_WAIT`). One that read it before this removal retries
    // its connect against the port read again (`local_admin`).
    remove_stale_admin_port(directory)?;
    // A restore holds this lock while it runs; one that was interrupted
    // left its journal, and the state may be half swapped until it is
    // finished.
    check_no_pending_restore(directory)?;
    clean_stale_probe_files(directory)?;
    let dir_owned = directory.to_path_buf();
    let preview_enabled = presence_hooks
        .voice_preview
        .unwrap_or_else(|| env_enabled_default_on(voice_preview::ENV));
    let preview_clock = presence_hooks
        .preview_clock
        .clone()
        .unwrap_or_else(|| Arc::new(voice_preview::utc_ms));
    // Streaming v1 binds decoder reports and the projection's audience to
    // the room previews' voice leases: it needs them.
    let streaming_wanted = presence_hooks
        .streaming
        .unwrap_or_else(|| env_enabled_default_on(streaming::ENV));
    let streaming_enabled = streaming_wanted && preview_enabled;
    if streaming_wanted && !preview_enabled {
        eprintln!(
            "{} needs room previews ({} is off); streaming v1 stays off",
            streaming::ENV,
            voice_preview::ENV
        );
    }
    let preview_config = voice_preview::Config {
        enabled: preview_enabled,
        count_sessions: streaming_enabled,
        decoder_reports: presence_hooks.decoder_reports.clone(),
        clock: preview_clock,
        elapsed: presence_hooks.preview_elapsed.clone(),
        still_bytes: presence_hooks.still_bytes.clone(),
        pause: presence_hooks.preview_pause.clone(),
        block: presence_hooks.preview_block,
    };
    let (db, preview, closed_rooms) = tokio::task::spawn_blocking(move || {
        let mut db = host_store_with_busy(&dir_owned, STARTUP_DB_BUSY_WAIT)?;
        // Room previews: reserve the allocator block and close what an
        // unexpected termination left open, before any request.
        let (preview, closed) = voice_preview::start(&mut db, preview_config)?;
        let closed = closed
            .into_iter()
            .map(|room| Ok((room, history::channel_change_seq(&db, room)?)))
            .collect::<Result<Vec<(i64, i64)>>>()?;
        db.busy_timeout(DB_BUSY_WAIT)?;
        Ok::<_, anyhow::Error>((db, preview.map(Arc::new), closed))
    })
    .await??;
    let observer = preview
        .as_ref()
        .map(|_| presence_hooks.media_observer.clone());
    let backfill_kbps = std::env::var("NOISE_BACKGROUND_KBPS")
        .ok()
        .map(|s| s.parse::<u32>())
        .transpose()?
        .unwrap_or(1000);
    ensure!(backfill_kbps > 0, "NOISE_BACKGROUND_KBPS must be positive");
    let attachment_kbps = match presence_hooks.attachment_kbps {
        Some(kbps) => kbps,
        None => std::env::var("NOISE_ATTACHMENT_KBPS")
            .ok()
            .map(|s| s.parse::<u32>())
            .transpose()?
            .unwrap_or(32_000),
    };
    ensure!(attachment_kbps > 0, "NOISE_ATTACHMENT_KBPS must be positive");
    let upload_kbps = std::env::var("NOISE_UPLOAD_KBPS")
        .ok()
        .map(|s| s.parse::<u32>())
        .transpose()?
        .unwrap_or(32_000);
    ensure!(upload_kbps > 0, "NOISE_UPLOAD_KBPS must be positive");
    let read_slots = read_db_slots();
    let event_slots = read_db_slots();
    let loopback = crate::transport::NativeTransport::Udp;
    let local = loopback.server(
        "127.0.0.1:0".parse()?,
        crate::identity::server_config_for(directory, loopback)?,
    )?;
    let renditions = renditions::Service::from_env(
        local.local_addr()?,
        directory,
        presence_hooks.rendition_ffmpeg.clone(),
    )?;
    let web = match &presence_hooks.web {
        Some(config) => Some(config.clone()),
        None => crate::web::WebConfig::from_env()?,
    };
    let klipy = match &presence_hooks.klipy {
        Some((api_key, base_url)) => {
            crate::klipy::KlipyClient::new(Some(api_key.clone()), base_url.clone())
        }
        None => crate::klipy::KlipyClient::from_env(),
    };
    // The browser gateway connects from inside this process. Keep its media
    // on local UDP and use the same member-only handler as the public socket.
    // It always gets its own endpoint, so its relay legs are admitted from
    // their own pool and browsers cannot use up the native clients' slots.
    let browser_endpoint = if web.is_some()
        && (presence_hooks.rtc_addr.is_some() || std::env::var_os("NOISE_RTC_ADDR").is_some())
    {
        Some(loopback.server(
            "127.0.0.1:0".parse()?,
            crate::identity::server_config_for(directory, loopback)?,
        )?)
    } else {
        None
    };
    let browser_addr = browser_endpoint
        .as_ref()
        .unwrap_or(&endpoint)
        .local_addr()?;
    let probes = Arc::new(crate::health::ProbeTokens::default());
    // One video payload meter for the life of the process, shared by the
    // relay and the browser gateway without a reference count per frame.
    let egress: &'static crate::health::EgressMeter = Box::leak(Box::default());
    let stream_metrics: &'static crate::health::StreamMetrics = Box::leak(Box::default());
    let (gateway, rtc_lookup) = browser_media::bind(
        web.as_ref(),
        browser_addr,
        directory,
        budget,
        probes.clone(),
        egress,
        stream_metrics,
        observer.clone(),
        presence_hooks.rtc_addr,
        streaming_enabled,
    )
    .await?;
    let origins = web
        .as_ref()
        .map(|c| c.allowed_origins.clone())
        .unwrap_or_default();
    let web = match web {
        Some(config) => Some(config.bind().await?),
        None => None,
    };
    let listeners = HostListeners {
        native: endpoint.local_addr()?,
        native_transport: mode,
        http: web.as_ref().and_then(crate::web::WebServer::http_addr),
        https: web.as_ref().and_then(crate::web::WebServer::https_addr),
        https_certificate: web
            .as_ref()
            .and_then(crate::web::WebServer::certificate_window),
        webrtc_udp: gateway.as_ref().map(|gateway| gateway.local_addr()),
    };
    if let Some(address) = listeners.https {
        println!(
            "Direct HTTPS listener ready at {address} with a currently valid certificate chain"
        );
    }
    let write_interrupt = Some(db.get_interrupt_handle());
    let initial_server_muted: HashMap<i64, Arc<AtomicBool>> =
        accounts::all_server_muted_members(&db)?
            .into_iter()
            .map(|m| (m, Arc::new(AtomicBool::new(true))))
            .collect();
    let commit_gate = Arc::new(CommitGate::new());
    let event_capacity = presence_hooks.event_capacity;
    let rtc_max_sessions = gateway.as_ref().map(|g| g.max_sessions());
    let mut bandwidth = Bandwidth::new(budget);
    bandwidth.gateway = gateway.as_ref().map(Arc::downgrade).unwrap_or_default();
    let server_pin_bytes = crate::identity::fingerprint(&directory.join("client"))?;
    // Rotation runs under host.lock after the listeners have bound and before
    // either transport can redeem an old invite. No link enters Product state.
    let (db, owner_invite) = if let Some(origin) = crate::web::public_https_origin(&origins) {
        let dir = directory.to_owned();
        let (db, claim) = tokio::task::spawn_blocking(move || {
            let mut db = db;
            let claim = accounts::bootstrap_if_empty(&mut db, |tx| setup::may_issue(&dir, tx, false))?;
            Ok::<_, anyhow::Error>((db, claim))
        }).await??;
        (db, claim.map(|claim| (origin.to_owned(), claim)))
    } else {
        (db, None)
    };
    let http_tasks = Arc::new(crate::web::HttpTasks::default());
    let (push, push_queue) = push::start(directory, &origins, &presence_hooks);
    let product = Arc::new(Product {
        push,
        ignored_forwarding: http_tasks.ignored_forwarding.clone(),
        listeners,
        requests: Arc::new(RequestGate::new(commit_gate.clone())),
        commit_gate,
        background: Mutex::new(Some(JoinSet::new())),
        server_pin: crate::invite::format_pin(&server_pin_bytes),
        server_pin_bytes,
        host_lock: Mutex::new(Some(lock)),
        directory: directory.to_path_buf(),
        local_addr: local.local_addr()?,
        path: directory.join("noise.sqlite3"),
        read_stats: Default::default(),
        write_stats: Default::default(),
        read_queue: Arc::new(Semaphore::new(READ_QUEUE_SLOTS)),
        read_jobs: Arc::new(Semaphore::new(read_slots)),
        read_connections: Arc::default(),
        read_interrupts: Arc::default(),
        write_queue: Arc::new(Semaphore::new(WRITE_QUEUE_SLOTS)),
        writer_slot: Arc::new(Semaphore::new(1)),
        write_connection: Arc::new(Mutex::new(Some(db))),
        write_interrupt: Arc::new(Mutex::new(write_interrupt)),
        write_commits: Arc::new(AtomicU64::new(0)),
        wal_checkpoint_notify: Arc::new(tokio::sync::Notify::new()),
        event_jobs: Arc::new(Semaphore::new(event_slots)),
        event_connections: Arc::default(),
        event_interrupts: Arc::default(),
        channel_read_cache: Arc::default(),
        perm_cache: Arc::default(),
        passwords: password_work::PasswordWork::new(),
        preview_limits: password_work::IpRateLimit::preview(),
        join_limits: password_work::IpRateLimit::join(),
        changes: Mutex::new(()),
        live: Mutex::default(),
        presence: Mutex::default(),
        presence_gate: Mutex::new(()),
        presence_hooks,
        rooms: Mutex::default(),
        room_max_peers: browser_media::room_max_peers(rtc_max_sessions),
        bandwidth: Arc::new(Mutex::new(bandwidth)),
        backfill: tokio::sync::Mutex::new(Instant::now()),
        backfill_kbps,
        upload_pacer: UploadPacer::new(upload_kbps),
        attachment_pace: tokio::sync::Mutex::new(Instant::now()),
        attachment_kbps,
        admin_key: admin_key(directory)?,
        renditions,
        events: Arc::new(EventBus::new(event_capacity)),
        commit_publish: Arc::new(Mutex::new(())),
        health: health_api::HealthState::new(
            budget,
            origins,
            gateway.as_ref(),
            probes,
            egress,
            stream_metrics,
        ),
        typing: Arc::default(),
        typing_limits: Mutex::default(),
        soundboard: soundboard::SoundboardState::default(),
        klipy,
        server_muted: Mutex::new(initial_server_muted),
        voice_invites: Mutex::default(),
        cross_dm_limits: Mutex::default(),
        preview,
        streaming: streaming_enabled.then(|| Arc::new(streaming::State::new())),
    });
    if let (Some(observer), Some(state)) = (&observer, &product.preview) {
        observer.set(Arc::new(PreviewObserver {
            product: Arc::downgrade(&product),
            state: state.clone(),
        }));
    }
    for (channel_id, change_seq) in closed_rooms {
        product.emit(ServerEvent::Chat {
            channel_id,
            change_seq,
        });
    }
    // Restore saved egress history before accepting requests, so an immediate
    // `health.overview` after startup already sees persisted buckets.
    health_api::load_initial(&product).await;
    // Written before any task holds the host: a failed write returns here
    // with nothing running, so `product` (and `host.lock`) drop with it.
    if let Some(hook) = &product.presence_hooks.startup {
        hook("admin_port", directory);
    }
    write_admin_port(directory, local.local_addr()?.port())?;
    if let Some((origin, claim)) = owner_invite {
        let writer = product.write_connection.clone();
        let printed = tokio::task::spawn_blocking(move || {
            let mut slot = writer.lock().unwrap();
            let db = slot.as_mut().context("missing host store")?;
            let token = claim["invite"].as_str().context("missing owner invite")?;
            let link = crate::invite::owner_link(&origin, &server_pin_bytes, token);
            accounts::publish_if_current(db, &claim, || {
                if claim["invite_id"] == 1 {
                    println!("This is a new server. If you expected an existing one, stop and check the data folder.");
                }
                crate::invite::print_owner_link(&link);
            })
        }).await??;
        if !printed {
            eprintln!("A newer owner link was made. Use the latest bootstrap output.");
        }
    }
    if let (Some(lookup), Some(gateway)) = (rtc_lookup, gateway.as_ref()) {
        let gateway = gateway.clone();
        let requests = product.requests.clone();
        product.spawn_background(async move {
            tokio::select! {
                biased;
                () = requests.wait_stopping() => {}
                () = lookup.refresh(&gateway) => {}
            }
        });
    }
    let mut web_task = match web {
        Some(server) => {
            let web_product = product.clone();
            let attachment_product = product.clone();
            let stop_product = product.clone();
            let server_pin = web_product.server_pin.parse()?;
            let tasks = http_tasks.clone();
            let attachments: crate::web::AttachmentHandler = Arc::new(move |req| {
                let product = attachment_product.clone();
                Box::pin(async move { stream_attachment(product, req).await })
            });
            Some(tokio::spawn(async move {
                server
                    .run_with_peer(
                        Some(server_pin),
                        tasks,
                        move |origin, approved_origin, data, auth| {
                            let product = web_product.clone();
                            let gateway = gateway.clone();
                            async move {
                                let Some(in_flight) = product.requests.try_admit() else {
                                    return crate::web::Reply::bytes(response_bytes(
                                        Err(anyhow!("server stopping")),
                                        &data,
                                    ));
                                };
                                let authenticated = Arc::new(AtomicBool::new(false));
                                let result = CURRENT_REQUEST_AUTHENTICATED
                                    .scope(authenticated.clone(), async {
                                        if data.len() > MAX_REQUEST && !allows_large_request(&data)
                                        {
                                            Err(anyhow!("request exceeds limit"))
                                        } else {
                                            match serde_json::from_slice(&data) {
                                                Ok(Envelope {
                                                    session,
                                                    request: Request::Rtc(offer),
                                                }) => {
                                                    browser_media::answer(
                                                        &product,
                                                        gateway.as_deref(),
                                                        session,
                                                        offer,
                                                    )
                                                    .await
                                                }
                                                Ok(envelope) => {
                                                    CURRENT_REQUEST_COMMITS
                                                        .scope(
                                                            in_flight.commit_token(),
                                                            dispatch(
                                                                &product,
                                                                envelope,
                                                                false,
                                                                origin,
                                                                Some(&auth),
                                                                approved_origin,
                                                            ),
                                                        )
                                                        .await
                                                }
                                                Err(_) => Err(anyhow!("invalid request")),
                                            }
                                        }
                                    })
                                    .await;
                                if authenticated.load(Ordering::Acquire) {
                                    auth.mark_authenticated();
                                }
                                let retry_after_ms =
                                    result.as_ref().err().and_then(rate_limited_retry_after_ms);
                                let bytes = response_bytes(result, &data);
                                // Keep `in_flight` alive inside the HTTP
                                // response until Hyper writes and flushes the
                                // reply bytes, so Phase 3a's 500 ms flush wait
                                // covers HTTP replies just like QUIC replies.
                                crate::web::Reply::with_guard(bytes, in_flight)
                                    .rate_limited(retry_after_ms)
                            }
                        },
                        Some(attachments),
                        async move {
                            stop_product.requests.wait_stopping().await;
                        },
                    )
                    .await
            }))
        }
        None => None,
    };
    // All periodic background loops live in `product.background` (`JoinSet`)
    // rather than inside `tokio::select!`, so shutdown explicitly stops,
    // cancels, and joins every background task and its `spawn_blocking` DB
    // closures before `serve_until_with_hooks` returns or releases `host.lock`.
    //
    if let Some(queue) = push_queue {
        product.spawn_background(push::run(product.clone(), queue));
    }
    // 1. Presence expiry announcer (read-only WAL reconciliation every 1 s).
    {
        let exp_product = product.clone();
        product.spawn_background(async move {
            let mut timer = tokio::time::interval(PRESENCE_EXPIRY);
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    biased;
                    () = exp_product.requests.wait_stopping() => break,
                    _ = timer.tick() => {}
                }
                if exp_product.requests.is_stopping() {
                    break;
                }
                exp_product.sync_presence_all().await;
            }
        });
    }
    // 2. Presence lease sweep (housekeeping only: rosters stop listing lapsed
    //    leases at expiry). Runs impatient (`SWEEP_BUSY_WAIT`, non-queuing)
    //    normally, and enters patient FIFO mode after `SWEEP_SKIPS` busy skips,
    //    resetting `skipped` after every patient attempt so patient mode runs
    //    at most once per `SWEEP_SKIPS + 1` ticks and cannot starve interactive
    //    writers indefinitely.
    {
        let sweep_product = product.clone();
        product.spawn_background(async move {
            let interval = sweep_product
                .presence_hooks
                .sweep_interval
                .unwrap_or(PRESENCE_SWEEP);
            let mut timer = tokio::time::interval(interval);
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut skipped = 0u32;
            loop {
                tokio::select! {
                    biased;
                    () = sweep_product.requests.wait_stopping() => break,
                    _ = timer.tick() => {}
                }
                if sweep_product.requests.is_stopping() {
                    break;
                }
                let patient = skipped >= SWEEP_SKIPS;
                let hooks = sweep_product.presence_hooks.clone();
                let sweep = move |db: &mut Db| {
                    accounts::workspace_presence::sweep_with_clock(db, || hooks.now_ms())
                };
                let swept = if patient {
                    sweep_product
                        .presence_hooks
                        .patient_sweep_attempts
                        .fetch_add(1, Ordering::Relaxed);
                    // Reset before awaiting so even a timed-out patient sweep
                    // yields at least `SWEEP_SKIPS` impatient ticks before
                    // queuing patiently again.
                    skipped = 0;
                    sweep_product
                        .with_write_db_patient(DB_BUSY_WAIT, sweep)
                        .await
                } else {
                    sweep_product
                        .presence_hooks
                        .impatient_sweep_attempts
                        .fetch_add(1, Ordering::Relaxed);
                    sweep_product
                        .with_write_db_try(SWEEP_BUSY_WAIT, sweep)
                        .await
                };
                match swept {
                    Ok(()) => skipped = 0,
                    Err(error) if error.to_string() == "server stopping" => break,
                    // Busy (writer held the slot or lock): a later sweep does it.
                    // Anything else is a real error.
                    Err(error)
                        if error.to_string() == "server busy"
                            || matches!(
                                sqlite_failure(&error),
                                Some((
                                    rusqlite::ErrorCode::DatabaseBusy
                                        | rusqlite::ErrorCode::DatabaseLocked,
                                    _
                                ))
                            ) =>
                    {
                        if !patient {
                            skipped += 1;
                        }
                    }
                    Err(error) => log_failure("presence sweep", &error),
                }
            }
        });
    }
    // Room previews (on unless `NOISE_VOICE_PREVIEW=0`): the activity row
    // writer, the allocator refill, the speaking tick and the still expiry
    // sweep. All stop at Phase 1; the writer and the refill write through
    // `with_write_db_patient`, so a write of theirs still queued or in
    // SQLite at Phase 1 is cancelled and rolls back (the clean stop writes
    // the rows left).
    // Streaming v1: the grants watcher tells a room's readers when its
    // grants move. It writes nothing and stops at Phase 1.
    if let Some(state) = product.streaming.clone() {
        product.spawn_background(state.watch_grants(product.clone()));
    }
    if let Some(state) = product.preview.clone() {
        product.spawn_background(state.clone().write_rows(product.clone()));
        product.spawn_background(state.clone().refill_loop(product.clone()));
        for (period, sweep) in [
            (voice_preview::SPEAK_TICK, false),
            (voice_preview::STILL_SWEEP, true),
        ] {
            let state = state.clone();
            let tick_product = product.clone();
            product.spawn_background(async move {
                let mut timer = tokio::time::interval(period);
                timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    tokio::select! {
                        biased;
                        () = tick_product.requests.wait_stopping() => break,
                        _ = timer.tick() => {}
                    }
                    if tick_product.requests.is_stopping() {
                        break;
                    }
                    if sweep {
                        state.sweep();
                        stream_metrics.expire_samples(std::time::Instant::now());
                        if let Some(streaming) = &tick_product.streaming {
                            streaming.expire_quality(tick_product.now_ms());
                        }
                    } else {
                        state.speaking_tick(&tick_product);
                    }
                }
            });
        }
    }
    // 3. Periodic storage maintenance (opportunistic first, then patient FIFO
    //    after `MAINT_SKIPS` consecutive busy deferrals so heavy write load
    //    cannot starve WAL checkpointing or storage cleanup forever — B-08).
    {
        let maint_product = product.clone();
        product.spawn_background(async move {
            let mut timer = tokio::time::interval(Duration::from_secs(30));
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut was_low = false;
            let mut busy_skips = 0u32;
            #[derive(Clone, Copy, PartialEq, Eq)]
            enum MaintTrigger {
                Timer,
                Manual,
                WalTruncate,
            }
            loop {
                let trigger = tokio::select! {
                    biased;
                    () = maint_product.requests.wait_stopping() => break,
                    () = maint_product.presence_hooks.maintenance_tick.notified() => MaintTrigger::Manual,
                    () = maint_product.wal_checkpoint_notify.notified() => MaintTrigger::WalTruncate,
                    _ = timer.tick() => MaintTrigger::Timer,
                };
                if maint_product.requests.is_stopping() {
                    break;
                }
                if trigger == MaintTrigger::WalTruncate {
                    let _ = maint_product
                        .with_write_db_patient(WAL_TRUNCATE_BUSY_WAIT, |db| {
                            let _ = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                                Ok((
                                    r.get::<_, i64>(0)?,
                                    r.get::<_, i64>(1)?,
                                    r.get::<_, i64>(2)?,
                                ))
                            });
                            Ok(())
                        })
                        .await;
                    continue;
                }
                let manual = trigger == MaintTrigger::Manual;
                if !manual
                    && maint_product
                        .presence_hooks
                        .pause_maintenance
                        .load(Ordering::Acquire)
                {
                    continue;
                }
                // The sweep commits through `commit_publisher`, which
                // publishes its `expired` chunks in commit order (WP6).
                let mut publish = maint_product.commit_publisher();
                let hook = maint_product.presence_hooks.history_hook.clone();
                let patient = manual || busy_skips >= MAINT_SKIPS;
                let maint_prod = maint_product.clone();
                let work = move |db: &mut Db| {
                    let report = history::maintain_hooked(db, hook.as_deref(), &mut publish)?;
                    let pruned = accounts::prune_expired_sessions(db)?;
                    let closed = maint_prod.close_unauthorized_live_peers(db);
                    Ok((report, pruned, closed))
                };
                let result = if patient {
                    maint_product.with_write_db_patient(DB_BUSY_WAIT, work).await
                } else {
                    maint_product.with_write_db_try(DB_BUSY_WAIT, work).await
                };
                match result {
                    Ok((report, pruned, closed)) => {
                        busy_skips = 0;
                        if pruned > 0 || closed > 0 {
                            if let Some(state) = &maint_product.preview {
                                state.access_changed();
                            }
                            maint_product.sync_presence_all().await;
                        }
                        if report.storage_warning && !was_low {
                            eprintln!("Host storage is approaching its payload quota");
                        }
                        was_low = report.storage_warning;
                    }
                    Err(error) if error.to_string() == "server stopping" => {
                        maint_product
                            .presence_hooks
                            .maintenance_runs
                            .fetch_add(1, Ordering::AcqRel);
                        break;
                    }
                    Err(_) => {
                        busy_skips = busy_skips.saturating_add(1);
                        eprintln!("Host storage maintenance deferred");
                    }
                }
                maint_product
                    .presence_hooks
                    .maintenance_runs
                    .fetch_add(1, Ordering::AcqRel);
            }
        });
    }
    // 4. Periodic health sampler (egress counter and container cgroup every 10 s).
    {
        let sampler_product = product.clone();
        product.spawn_background(health_api::sampler(sampler_product));
    }
    // 5. Search index backfill: history stored before the search index existed
    //    is indexed in short batches (src/search.rs), each in its own write
    //    transaction, until done; a busy host only delays it, and it stops
    //    when shutdown begins.
    {
        let search_product = product.clone();
        product.spawn_background(async move {
            loop {
                let pause = match search_product
                    .with_write_db_try(DB_BUSY_WAIT, |db| {
                        crate::search::backfill(db, crate::search::BACKFILL_BATCH)
                    })
                    .await
                {
                    Ok(true) => Duration::from_millis(20),
                    Ok(false) => break,
                    Err(error) if error.to_string() == "server stopping" => break,
                    Err(_) => Duration::from_secs(1),
                };
                tokio::select! {
                    biased;
                    () = search_product.requests.wait_stopping() => break,
                    () = tokio::time::sleep(pause) => {}
                }
            }
        });
    }
    // Peer tasks and acceptors live outside the main `select!` so shutdown
    // drains admitted requests in Phase 2 instead of dropping peer tasks on
    // the spot.
    let peers = Arc::new(tokio::sync::Mutex::new(JoinSet::new()));
    let mut acceptors = JoinSet::new();
    acceptors.spawn(accept(
        endpoint.clone(),
        product.clone(),
        false,
        mode,
        peers.clone(),
        16,
        128,
    ));
    acceptors.spawn(accept(
        local.clone(),
        product.clone(),
        true,
        loopback,
        peers.clone(),
        16,
        128,
    ));
    if let Some(ep) = &browser_endpoint {
        let (pending, active) = browser_media::browser_accept_limits(
            rtc_max_sessions.unwrap_or(crate::rtc::DEFAULT_MAX_SESSIONS),
        );
        acceptors.spawn(accept(
            ep.clone(),
            product.clone(),
            false,
            loopback,
            peers.clone(),
            pending,
            active,
        ));
    }
    let exit_result: Result<()> = tokio::select! {
        result = async {
            match web_task.as_mut() {
                Some(task) => task.await,
                None => std::future::pending().await,
            }
        } => {
            web_task = None;
            match result {
                Ok(res) => res,
                Err(err) => Err(err.into()),
            }
        }
        () = product.requests.wait_stopping() => Ok(()),
        result = shutdown => result,
    };

    // Phased graceful shutdown:
    // Phase 1: stop accepting new connections and new requests (`server_stopping`
    //          on existing connections), wake idle background/event waits, and
    //          close the background task registry so no new background task can
    //          be spawned once shutdown begins.
    product.begin_shutdown();
    let mut background = product.take_background();

    // Phase 2: let requests already admitted run to completion and flush their
    //          replies within `SHUTDOWN_GRACE` (2 s). Peer tasks stay alive so
    //          admitted replies are delivered before connections close. Keep
    //          `web_task` borrowed (`as_mut`) so a grace timeout never detaches
    //          it.
    let grace_deadline = Instant::now() + SHUTDOWN_GRACE;
    let _drained = timeout_at(grace_deadline, async {
        product.requests.wait_drained().await;
        if let Some(task) = web_task.as_mut() {
            let _ = task.await;
            web_task = None;
        }
    })
    .await;
    // Keep the egress samples since the last save (owner health page) when
    // Phase 2 drained cleanly, before Phase 3a locks out all SQLite commits.
    if _drained.is_ok() {
        health_api::flush(&product).await;
    }
    // Room previews: the activity rows still queued, live streams ended at
    // this moment and every span still open closed, before Phase 3a. Bounded
    // by `voice_preview::STOP_WAIT` in all, execution included: at its
    // deadline shutdown goes on to Phase 3a, whose commit gate rolls back
    // whatever of the flush is still running.
    if let Some(state) = product.preview.clone() {
        state.stop(&product).await;
    }

    // Phase 3a (Commit-vs-Close barrier):
    // Atomically lock out ALL future SQLite commits (`commit_gate.cancel()`)
    // BEFORE closing any connection with code 5. If a transaction already
    // passed `sqlite3_commit_hook` before `cancel()` flipped `cancelled = true`,
    // wait up to `SHUTDOWN_REPLY_FLUSH` for its reply to flush before
    // interrupting SQLite or closing endpoints. Every other uncommitted write
    // (including a writer paused in Rust between SQLite statements or a
    // background sweep) now provably cannot commit because `sqlite3_commit_hook`
    // will return non-zero and force SQLite to roll it back.
    let has_unflushed = product.commit_gate.cancel();
    if has_unflushed {
        let _ = timeout(SHUTDOWN_REPLY_FLUSH, product.commit_gate.wait_flushed()).await;
    }
    product.interrupt_all_dbs();

    // Phase 3b: close endpoints with close code 5 (`server stopping`), stop
    //           soundboard and renditions, abort & await remaining web server,
    //           HTTP connection/handler tasks, acceptor, peer, and background
    //           tasks, and wait for QUIC idle within `SHUTDOWN_IDLE_WAIT`.
    endpoint.close(5u8.into(), b"server stopping");
    local.close(5u8.into(), b"server stopping");
    if let Some(ep) = &browser_endpoint {
        ep.close(5u8.into(), b"server stopping");
    }
    product.soundboard.stop_all().await;
    if let Some(renditions) = &product.renditions {
        renditions.shutdown().await;
    }
    if let Some(task) = web_task.take() {
        task.abort();
        let _ = task.await;
    }
    http_tasks.shutdown().await;
    acceptors.shutdown().await;
    peers.lock().await.shutdown().await;
    if let Some(mut bg) = background.take() {
        let _ = timeout(Duration::from_millis(200), async {
            while bg.join_next().await.is_some() {}
        })
        .await;
        bg.shutdown().await;
    }
    let _ = timeout(SHUTDOWN_IDLE_WAIT, async {
        tokio::join!(
            endpoint.wait_idle(),
            local.wait_idle(),
            async {
                if let Some(ep) = &browser_endpoint {
                    ep.wait_idle().await;
                }
            }
        );
    })
    .await;

    // Phase 3c (Drain `spawn_blocking` DB closures and explicitly release
    // `host.lock` before returning):
    // Aborting an async task does not stop a `spawn_blocking` DB closure that
    // is already running on Tokio's blocking pool. Acquire every DB pool permit
    // (`writer_slot`, `read_jobs`, `event_jobs`) — poking `sqlite3_interrupt`
    // on write, read, and event connections while draining up to
    // `drain_deadline` — then close all semaphores and clear cached DB
    // connections. Finally, take and drop `host.lock` explicitly (independent
    // of `Arc<Product>` refcounts) as the last step before returning. This is
    // safe even if a straggling blocking closure outlives `drain_deadline`
    // because Phase 3a already cancelled `commit_gate`: `sqlite3_commit_hook`
    // rejects every uncommitted write and forces SQLite to roll it back, so a
    // straggler can never commit after `host.lock` is released and cannot
    // block an immediate restart on the same state directory.
    async fn drain_semaphore<'a>(
        product: &Product,
        sem: &'a Semaphore,
        permits: u32,
        deadline: Instant,
    ) -> Option<tokio::sync::SemaphorePermit<'a>> {
        loop {
            product.interrupt_all_dbs();
            match timeout(Duration::from_millis(10), sem.acquire_many(permits)).await {
                Ok(Ok(permit)) => break Some(permit),
                Ok(Err(_)) => break None,
                Err(_) if Instant::now() >= deadline => break None,
                Err(_) => {}
            }
        }
    }
    let drain_deadline = Instant::now() + DB_BUSY_WAIT + Duration::from_secs(2);
    let _writer_drained = drain_semaphore(&product, &product.writer_slot, 1, drain_deadline).await;
    let _reads_drained =
        drain_semaphore(&product, &product.read_jobs, read_slots as u32, drain_deadline).await;
    let _events_drained =
        drain_semaphore(&product, &product.event_jobs, event_slots as u32, drain_deadline).await;
    let all_drained =
        _writer_drained.is_some() && _reads_drained.is_some() && _events_drained.is_some();
    drop(_writer_drained);
    drop(_reads_drained);
    drop(_events_drained);
    product.writer_slot.close();
    product.read_queue.close();
    product.read_jobs.close();
    product.event_jobs.close();
    // Clear read-only pools BEFORE dropping the sole read-write connection so
    // SQLite sees the RW connection close last and cleanly checkpoints and
    // removes WAL sidecar files (`-wal`/`-shm`) on orderly shutdown.
    product
        .read_connections
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clear();
    product
        .event_connections
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clear();
    let write_db = product
        .write_connection
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    if let Some(db) = write_db {
        if all_drained {
            // Phase 3a/3c may have poked `sqlite3_interrupt()` while `db` was
            // idle; a trivial read resets SQLite's interrupt flag so `drop(db)`
            // runs its normal close-time WAL checkpoint and removes `-wal`/`-shm`.
            let _ = tokio::task::spawn_blocking(move || {
                let _ = db.query_row("SELECT 1", [], |_| Ok(()));
                drop(db);
            })
            .await;
        } else {
            drop(db);
        }
    }
    product
        .write_interrupt
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    product
        .read_interrupts
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clear();
    product
        .event_interrupts
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clear();
    drop((endpoint, local, browser_endpoint));
    product.release_host_lock();
    drop(product);
    exit_result
}


#[allow(clippy::too_many_arguments)]
pub(super) async fn accept(
    endpoint: Endpoint,
    product: Arc<Product>,
    local_admin: bool,
    carrier: crate::transport::NativeTransport,
    peers: Arc<tokio::sync::Mutex<JoinSet<()>>>,
    pending_limit: usize,
    active_limit: usize,
) {
    let slots = Arc::new(Semaphore::new(pending_limit));
    let active = Arc::new(Semaphore::new(active_limit));
    while let Some(incoming) = endpoint.accept().await {
        if product.requests.is_stopping() {
            incoming.refuse();
            continue;
        }
        // The TCP carrier reads only from an established, return-routable
        // socket. QUIC Retry verifies return routability on UDP.
        if carrier == crate::transport::NativeTransport::Udp
            && !incoming.remote_address_validated()
            && incoming.may_retry()
        {
            let _ = incoming.retry();
            continue;
        }
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            incoming.refuse();
            continue;
        };
        let product = product.clone();
        let admission = Admission {
            pending: Some(slot),
            pool: active.clone(),
            admitted: None,
            deadline: Instant::now() + Duration::from_secs(5),
        };
        let mut tasks = peers.lock().await;
        while tasks.try_join_next().is_some() {}
        tasks.spawn(async move {
            if let Ok(Ok(conn)) = timeout_at(admission.deadline, incoming).await {
                let _ = peer(product, conn, local_admin, admission).await;
            }
        });
    }
    // If an endpoint was closed externally (e.g. `Host::stop`), enter shutdown
    // so `serve_until_with_hooks` exits cleanly.
    product.begin_shutdown();
}
