use super::*;

#[derive(Clone, Debug, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ServerEvent {
    Chat {
        channel_id: i64,
        change_seq: i64,
    },
    Expired {
        channel_id: i64,
        change_seq: i64,
        seqs: Vec<i64>,
        pins_removed: Vec<i64>,
        thread_roots_changed: Vec<history::ThreadRootChange>,
    },
    Presence { channel_id: i64 },
    Channels,
    Members,
    Soundboard { channel_id: i64, clip_id: Option<i64> },
    Typing {
        channel_id: i64,
        member_id: i64,
        at_ms: i64,
        ttl_ms: u64,
    },
    Superseded { member_id: i64 },
    /// A member's read marker or notification setting changed; delivered
    /// only to that member's sessions, with the new state attached.
    Read {
        member_id: i64,
        channel_id: i64,
        change_seq: i64,
    },
    /// The owner asked this member's Windows app for a reachability test;
    /// delivered only to that member's sessions.
    Reachability { member_id: i64 },
    /// Something on the owner's health page changed; delivered only to the
    /// owner's sessions, with no data (the page asks for it).
    Health,
    /// Effective permissions changed; delivered to `member_id` if `Some`, or
    /// all active sessions if `None`, prompting clients to refresh `my_permissions`.
    Permissions {
        #[serde(skip_serializing_if = "Option::is_none")]
        member_id: Option<i64>,
    },
    /// Moderation action affecting `member_id` (`kicked`, `banned`,
    /// `voice_disconnected`, `voice_moved`, `server_muted`, `server_unmuted`).
    /// Delivered only to `member_id`'s sessions.
    Moderation {
        member_id: i64,
        action: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        actor_id: i64,
        #[serde(skip_serializing_if = "Option::is_none")]
        channel_id: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        target_channel_id: Option<i64>,
    },
    /// Ephemeral voice-channel invite; delivered only to `target_id` while they
    /// can view `channel_id`.
    VoiceInvite {
        invite_id: u64,
        channel_id: i64,
        dm_channel_id: i64,
        channel_name: String,
        inviter_id: i64,
        inviter_name: String,
        target_id: i64,
        expires_at_ms: i64,
    },
    /// Delivered only to `inviter_id` when `target_id` declines a voice invite.
    VoiceInviteDeclined {
        invite_id: u64,
        channel_id: i64,
        target_id: i64,
        inviter_id: i64,
    },
    /// Cross-server DM route or proposal state changed; delivered only to the
    /// two active participants of DM `channel_id`.
    DmRoute { channel_id: i64 },
}

pub(super) const EVENT_RING_CAPACITY: usize = 1024;

/// Initial cursor of a fresh bus (before any event has been emitted). Starts
/// at 1 rather than 0 so `since: 0` (first-request bootstrap) always hands out
/// a non-zero cursor and subsequent `events.wait` calls park cleanly instead
/// of hot-looping after startup or restart.
pub(super) const INITIAL_EVENT_SEQ: u64 = 1;

/// The host's event stream: a bounded ring of the latest events and a
/// `watch` of the newest seq. Events are published once into the ring
/// (shared, never cloned per reader); a waiter is told only that the head
/// moved and reads what it needs from the ring, so waking a waiter costs no
/// copy and judging a batch it does not care about touches no database.
pub(super) struct EventBus {
    pub(super) seq: AtomicU64,
    pub(super) capacity: usize,
    /// Contiguous seqs, oldest first: `emit_batch` assigns them under this
    /// lock, so the ring's front and its length place every seq in O(1).
    pub(super) ring: Mutex<VecDeque<(u64, Arc<ServerEvent>)>>,
    /// The newest seq, sent after the ring holds it. A receiver subscribed
    /// before looking at the ring sees every later publish as a change.
    pub(super) tx: tokio::sync::watch::Sender<u64>,
}

/// One published event as a reader holds it.
pub(super) type BusEvent = (u64, Arc<ServerEvent>);

/// Events after a cursor, or a gap: the ring no longer holds the event
/// right after it (one commit, or a burst, published more than it keeps).
pub(super) enum Replay {
    Events(Vec<BusEvent>),
    Gap,
}

/// What a parked waiter learns from a look at the ring without copying it.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Probe {
    /// The ring no longer holds the event right after the waiter's cursor.
    Gap,
    /// An event after the part already judged may concern the waiter.
    Relevant,
    /// Nothing new concerns the waiter; everything up to this seq is judged.
    Quiet(u64),
}

impl EventBus {
    pub(super) fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        let (tx, _) = tokio::sync::watch::channel(INITIAL_EVENT_SEQ);
        Self {
            seq: AtomicU64::new(INITIAL_EVENT_SEQ),
            capacity,
            ring: Mutex::new(VecDeque::with_capacity(capacity)),
            tx,
        }
    }

    pub(super) fn emit(&self, event: ServerEvent) -> u64 {
        self.emit_batch(std::iter::once(event))
    }

    pub(super) fn emit_batch(&self, events: impl IntoIterator<Item = ServerEvent>) -> u64 {
        let mut ring = self.ring.lock().unwrap();
        let mut last = self.seq.load(Ordering::Relaxed);
        let first = last;
        for event in events {
            let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
            if ring.len() >= self.capacity {
                ring.pop_front();
            }
            ring.push_back((seq, Arc::new(event)));
            last = seq;
        }
        if last != first {
            // Still under the ring lock: a reader that saw the old head in
            // the ring is told about the new one.
            self.tx.send_replace(last);
        }
        last
    }

    pub(super) fn latest(&self) -> u64 {
        self.seq.load(Ordering::Relaxed)
    }

    /// A receiver that sees every publish after this call as a change.
    /// Subscribe before looking at the ring, so no publish in between is
    /// missed.
    pub(super) fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.tx.subscribe()
    }

    /// Where in the ring the events after `after` start, or `None` when the
    /// one right after it was already evicted. Seqs are contiguous, so this
    /// is arithmetic on the oldest seq, not a scan.
    pub(super) fn locate(ring: &VecDeque<BusEvent>, latest: u64, after: u64) -> Option<usize> {
        let oldest = ring.front().map_or(latest.saturating_add(1), |(seq, _)| *seq);
        if after > 0 && after < latest && oldest > after + 1 {
            return None;
        }
        let skip = usize::try_from(after.saturating_add(1).saturating_sub(oldest)).unwrap_or(usize::MAX);
        Some(skip.min(ring.len()))
    }

    /// What a reader at `after` (a cursor this bus gave out) has missed,
    /// paired with the bus head `seq` observed under the same ring lock. A gap
    /// when the next event it needs was already evicted: the reader must
    /// resync rather than skip ahead.
    pub(super) fn replay_with_head(&self, after: u64) -> (u64, Replay) {
        let ring = self.ring.lock().unwrap();
        let latest = self.seq.load(Ordering::Relaxed);
        let replay = match Self::locate(&ring, latest, after) {
            None => Replay::Gap,
            Some(skip) => Replay::Events(ring.range(skip..).cloned().collect()),
        };
        (latest, replay)
    }

    /// What a reader at `after` (a cursor this bus gave out) has missed.
    pub(super) fn replay(&self, after: u64) -> Replay {
        self.replay_with_head(after).1
    }

    /// For a waiter that judged every event up to `after`: a gap, whether
    /// any later event `concerns` it, or the seq it has now judged up to.
    /// Copies nothing.
    pub(super) fn probe(&self, after: u64, concerns: impl Fn(&ServerEvent) -> bool) -> Probe {
        let ring = self.ring.lock().unwrap();
        let latest = self.seq.load(Ordering::Relaxed);
        match Self::locate(&ring, latest, after) {
            None => Probe::Gap,
            Some(skip) if ring.range(skip..).any(|(_, event)| concerns(event)) => {
                Probe::Relevant
            }
            Some(_) => Probe::Quiet(latest.max(after)),
        }
    }
}

impl ServerEvent {
    /// Whether this event may be delivered to `member` (`owner`: whether
    /// they own the server), judged in memory: events addressed to another
    /// member never are. Channel events may be, subject to the read access
    /// checked at delivery.
    pub(super) fn may_concern(&self, member: i64, owner: bool) -> bool {
        match self {
            ServerEvent::Chat { .. }
            | ServerEvent::Expired { .. }
            | ServerEvent::Presence { .. }
            | ServerEvent::Soundboard { .. }
            | ServerEvent::Typing { .. }
            | ServerEvent::DmRoute { .. }
            | ServerEvent::Channels
            | ServerEvent::Members => true,
            ServerEvent::Read { member_id, .. }
            | ServerEvent::Superseded { member_id }
            | ServerEvent::Reachability { member_id }
            | ServerEvent::Moderation { member_id, .. } => *member_id == member,
            ServerEvent::Permissions { member_id } => member_id.is_none_or(|id| id == member),
            ServerEvent::VoiceInvite { target_id, .. } => *target_id == member,
            ServerEvent::VoiceInviteDeclined { inviter_id, .. } => *inviter_id == member,
            ServerEvent::Health => owner,
        }
    }
}

/// How long a woken event wait may queue for an event slot.
pub(super) const EVENT_DB_QUEUE: Duration = Duration::from_secs(5);

/// Room left for the response envelope around a page of events.
pub(super) const EVENT_PAGE_BYTES: usize = MAX_REQUEST - 4 * 1024;

/// The events `session` may see: channel-scoped events only for channels its
/// member can read now (DMs and private channels included), `superseded` and
/// `read` only for that member, server-wide events for everyone. `chat` and
/// `read` events carry the member's read state of the channel (`read`), as of
/// delivery. One read per batch: the session, then the member's access to
/// every channel in the batch with the grants loaded once, then the read
/// states.
///
/// The events of `batch` (in stream order, with their cursor seqs) are cut to
/// fit one response. Returns the events and, when the page was cut, the
/// cursor of the last event it holds: the client resumes there and gets the
/// rest in order.
///
/// Room preview invalidations (`preview`: the rooms in cursor order with
/// the seq of their first invalidation, and whether the cursor was trimmed)
/// follow the host's events, filtered by the same read access in the same
/// read (C3). They ride their own cursor and share the page's byte budget
/// with the host's events ([`assemble_event_page`]): the third value is the
/// preview cursor to resume from when the page left some of them out.
pub(super) async fn visible_events(
    product: &Product,
    session: String,
    batch: Vec<BusEvent>,
    preview: (Vec<(u64, i64)>, bool),
) -> Result<EventPage> {
    let (preview_rooms, preview_trimmed) = preview;
    let read_cache = product.channel_read_cache.clone();
    let perm_cache = product.perm_cache.clone();
    product
        .with_event_db(move |db| {
            let tx = db.unchecked_transaction()?;
            let member = match accounts::authenticate(&tx, &session) {
                Ok(m) => m,
                Err(err)
                    if err.downcast_ref::<accounts::Denied>()
                        == Some(&accounts::Denied::Removed) =>
                {
                    // Deliver the final kick/ban moderation reason event to a
                    // just-removed session once, leaking no other events.
                    if let Some(removed_mid) = accounts::removed_session_member(&tx, &session)? {
                        let mod_events: Vec<(u64, Value)> = batch
                            .into_iter()
                            .filter(|(_, ev)| removal_reason(ev, removed_mid))
                            .map(|(seq, ev)| Ok((seq, serde_json::to_value(&*ev)?)))
                            .collect::<Result<Vec<_>>>()?;
                        if !mod_events.is_empty() {
                            let (events, host_cut, _) = assemble_event_page(
                                mod_events.into_iter().map(Ok),
                                &[],
                                false,
                                EVENT_PAGE_BYTES,
                            )?;
                            tx.finish()?;
                            return Ok(EventPage {
                                events,
                                host_cut,
                                preview_cut: None,
                                removed: true,
                            });
                        }
                    }
                    return Err(err);
                }
                Err(err) => return Err(err),
            };
            // Events addressed to another member go first, in memory, so
            // only the channels of what is left need read access.
            let owner = batch.iter().any(|(_, e)| matches!(*e.as_ref(), ServerEvent::Health))
                && crate::health::is_owner(&tx, member)?;
            let addressed: Vec<BusEvent> = batch
                .into_iter()
                .filter(|(_, event)| event.may_concern(member, owner))
                .collect();
            let mut channels: Vec<i64> = addressed
                .iter()
                .filter_map(|(_, event)| event_channel(event))
                .chain(preview_rooms.iter().map(|(_, room)| *room))
                .collect();
            channels.sort_unstable();
            channels.dedup();
            // The cache reads the permission generation inside `tx`, so
            // these permissions are the ones `tx` reads.
            let readable = if channels.is_empty() {
                std::collections::HashSet::new()
            } else {
                perm_cache.snapshot(&tx)?.filter_viewable(member, &channels)
            };
            let visible: Vec<BusEvent> = addressed
                .into_iter()
                .filter(|(_, event)| event_channel(event).is_none_or(|c| readable.contains(&c)))
                .collect();
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as i64);
            let mut states: HashMap<i64, Value> = HashMap::new();
            // Each event as delivered, read state included, built only as
            // far as the page takes them. Channel-wide read state inputs are
            // cached by `(latest_seq, change_seq)` across the fan-out wake.
            let host = visible.into_iter().map(|(seq, event)| {
                let mut value = serde_json::to_value(&*event)?;
                if let ServerEvent::Chat { channel_id, .. }
                | ServerEvent::Read { channel_id, .. } = *event
                {
                    let state = match states.get(&channel_id) {
                        Some(state) => state.clone(),
                        None => {
                            let cursors = history::read_cursors(&tx, channel_id)?;
                            let cached = read_cache
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .get(&channel_id)
                                .filter(|snap| (snap.latest_seq, snap.change_seq) == cursors)
                                .cloned();
                            let mut snapshot = match cached {
                                Some(snap) => {
                                    #[cfg(debug_assertions)]
                                    {
                                        let fresh =
                                            history::ChannelReadSnapshot::load(&tx, channel_id)?;
                                        debug_assert!(
                                            snap.matches_fresh(&fresh),
                                            "cached ChannelReadSnapshot drifted at identical cursors {:?} for channel {channel_id}: cached={snap:?}, fresh={fresh:?}",
                                            cursors
                                        );
                                    }
                                    snap
                                }
                                None => {
                                    let snap =
                                        history::ChannelReadSnapshot::load(&tx, channel_id)?;
                                    read_cache
                                        .lock()
                                        .unwrap_or_else(|p| p.into_inner())
                                        .insert(channel_id, snap.clone());
                                    snap
                                }
                            };
                            let had_prev = snapshot.prev_other_seq.is_some();
                            let state = history::read_state_with_snapshot(
                                &tx,
                                member,
                                channel_id,
                                now_ms,
                                &mut snapshot,
                            )?;
                            if !had_prev && snapshot.prev_other_seq.is_some() {
                                let mut cache =
                                    read_cache.lock().unwrap_or_else(|p| p.into_inner());
                                if let Some(entry) = cache.get_mut(&channel_id)
                                    && (entry.latest_seq, entry.change_seq)
                                        == (snapshot.latest_seq, snapshot.change_seq)
                                {
                                    // Keep the previous sequence and its invite classification together.
                                    *entry = snapshot;
                                }
                            }
                            states.insert(channel_id, state.clone());
                            state
                        }
                    };
                    value["read"] = state;
                }
                Ok((seq, value))
            });
            let rooms: Vec<(u64, i64)> = preview_rooms
                .into_iter()
                .filter(|(_, room)| readable.contains(room))
                .collect();
            let (events, host_cut, preview_cut) =
                assemble_event_page(host, &rooms, preview_trimmed, EVENT_PAGE_BYTES)?;
            tx.finish()?;
            Ok(EventPage {
                events,
                host_cut,
                preview_cut,
                removed: false,
            })
        })
        .await
}

/// An `events.wait` reply: the events of `batch` (the host's, up to
/// `latest`) the session may see, checked at delivery (C3), and with room
/// previews on, the readable rooms invalidated after `preview_since`.
/// `entry`: the wait did not check the session first (its reader was
/// behind), so a just-removed session's page, which holds only its kick or
/// ban reason, leaves the preview cursor where it was.
pub(super) async fn wait_page(
    product: &Product,
    token: String,
    latest: u64,
    batch: Vec<BusEvent>,
    preview_since: Option<u64>,
    entry: bool,
) -> Result<Value> {
    let Some(state) = product.preview.as_ref() else {
        let page = visible_events(product, token, batch, (Vec::new(), false)).await?;
        return Ok(json!({"seq": page.host_cut.unwrap_or(latest), "events": page.events}));
    };
    let (rooms, top, trimmed) = match preview_since {
        Some(since) => {
            let (rooms, top, trimmed) = state.after_cursor(since);
            (if trimmed { Vec::new() } else { rooms }, top, trimmed)
        }
        None => (Vec::new(), state.top(), false),
    };
    // Host and preview events share the page's budget; a preview part cut
    // for size resumes from its own cursor.
    let page = visible_events(product, token, batch, (rooms, trimmed)).await?;
    let preview_seq = if entry && page.removed {
        preview_since.unwrap_or_else(|| state.top())
    } else {
        page.preview_cut.unwrap_or(top)
    };
    Ok(json!({"seq": page.host_cut.unwrap_or(latest), "events": page.events, "preview_seq": preview_seq}))
}

/// One `events.wait` page as [`visible_events`] builds it.
pub(super) struct EventPage {
    pub(super) events: Vec<Value>,
    /// The host cursor to resume from when host events were left out.
    pub(super) host_cut: Option<u64>,
    /// The preview cursor to resume from when preview rooms were left out.
    pub(super) preview_cut: Option<u64>,
    /// The session was just removed: the page holds only its kick or ban
    /// reason, and the preview cursor stays where it was.
    pub(super) removed: bool,
}

/// The channel whose read access decides whether `event` is delivered.
pub(super) fn event_channel(event: &ServerEvent) -> Option<i64> {
    match event {
        ServerEvent::Chat { channel_id, .. }
        | ServerEvent::Expired { channel_id, .. }
        | ServerEvent::Presence { channel_id }
        | ServerEvent::Soundboard { channel_id, .. }
        | ServerEvent::Typing { channel_id, .. }
        | ServerEvent::Read { channel_id, .. }
        | ServerEvent::VoiceInvite { channel_id, .. }
        | ServerEvent::DmRoute { channel_id } => Some(*channel_id),
        _ => None,
    }
}

/// Whether `event` is the kick or ban reason a just-removed session of
/// `member` still receives once.
pub(super) fn removal_reason(event: &ServerEvent, member: i64) -> bool {
    matches!(
        event,
        ServerEvent::Moderation { member_id, action, .. }
            if *member_id == member && (action == "kicked" || action == "banned")
    )
}

pub(super) use crate::history::json_byte_len;

/// One `events.wait` page within `budget` bytes of events: the host's
/// events first, in stream order, then the readable room preview
/// invalidations (`preview_rooms`: cursor order, each with the seq of its
/// first invalidation), then `channels` when the preview cursor was trimmed
/// (its bytes are kept aside first). Both streams share the one budget, so
/// the reply always fits the wire. The page's first event is always taken
/// (a page moves forward). Returns the events, the host cursor to resume
/// from when host events were left out (the last one taken), and the
/// preview cursor to resume from when preview rooms were left out: just
/// before the first room left out, so every invalidation after it comes
/// on a later page (a room taken here whose later invalidation sits past
/// that cursor comes again, which a reader takes as one more refresh).
pub(super) fn assemble_event_page(
    host: impl IntoIterator<Item = Result<(u64, Value)>>,
    preview_rooms: &[(u64, i64)],
    preview_trimmed: bool,
    budget: usize,
) -> Result<(Vec<Value>, Option<u64>, Option<u64>)> {
    let channels = if preview_trimmed {
        Some(serde_json::to_value(ServerEvent::Channels)?)
    } else {
        None
    };
    let reserved = match &channels {
        Some(value) => json_byte_len(value)? + 1,
        None => 0,
    };
    let budget = budget.saturating_sub(reserved);
    let mut events = Vec::new();
    let (mut used, mut last_seq, mut host_cut) = (0usize, None, None);
    for item in host {
        let (seq, value) = item?;
        let len = json_byte_len(&value)? + 1;
        if !events.is_empty() && used + len > budget {
            host_cut = last_seq;
            break;
        }
        used += len;
        last_seq = Some(seq);
        events.push(value);
    }
    let mut preview_cut = None;
    for &(seq, room) in preview_rooms {
        let value = json!({"kind": "presence", "channel_id": room, "preview": true});
        let len = json_byte_len(&value)? + 1;
        if !events.is_empty() && used + len > budget {
            preview_cut = Some(seq.saturating_sub(1));
            break;
        }
        used += len;
        events.push(value);
    }
    events.extend(channels);
    Ok((events, host_cut, preview_cut))
}

/// The ring-gap reply (`resync`: the ring no longer holds what the reader
/// missed). It is delivered like every other wait page: the session is
/// checked at delivery (WP7 C3), so a principal that became invalid while
/// the wait was parked gets the ordinary denial. The preview cursor stays
/// where it was (nothing of it was delivered).
pub(super) async fn resync_page(
    product: &Product,
    session: String,
    preview_since: Option<u64>,
) -> Result<Value> {
    visible_events(product, session, Vec::new(), (Vec::new(), false)).await?;
    let mut value = json!({"seq": product.events.latest(), "events": [{"kind": "resync"}]});
    if let Some(state) = product.preview.as_ref() {
        value["preview_seq"] = preview_since.unwrap_or_else(|| state.top()).into();
    }
    Ok(value)
}
