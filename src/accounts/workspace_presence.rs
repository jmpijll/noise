//! Voice-room presence leases, join-order tickets and room-announcement state.
//!
//! Clock-after-lock rule:
//! - Every mutation that evaluates lease expiry or ticket inheritance
//!   (`heartbeat_at`, `sweep_with_clock`, and microphone admission in
//!   `product.rs`) MUST sample the monotonic presence clock (`clock_ms` /
//!   `join_clock`) AFTER acquiring its write lock (`BEGIN IMMEDIATE`) and/or
//!   the host's `presence_gate`, never before waiting on a lock.
//! - Reconcile and roster reads (`all_voice_members_at`, `voice_members_at`)
//!   hold `presence_gate` and read the monotonic clock BEFORE opening their
//!   SQLite WAL read snapshot; because writers commit before releasing
//!   `presence_gate`, ticks always observe committed renewals (`T_snap >=
//!   now_ms >= T_commit`) and never announce an expiry for an already-committed
//!   renewal.
//!
//! Global host lock order (enforced in `src/product.rs`):
//! `renditions.jobs` -> DB pool permits (`read_jobs` | `event_jobs` | `write_queue` -> `writer_slot`)
//! -> SQLite writer (`BEGIN IMMEDIATE`, released before `changes`) -> `changes`
//! -> `presence_gate` -> `rooms` -> `live` -> `bandwidth` -> `presence` -> `events.ring`.

use super::{Denied, SESSION, hash, permissions, require_voice_connect};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::sync::{
    OnceLock,
    atomic::{AtomicI64, Ordering},
};
use std::time::Instant;

// Background browser timers can be throttled to one tick per minute.
pub(crate) const LEASE_MS: i64 = 90_000;

/// Process-monotonic clock base, strictly above [`LEASE_MS`] so a zero
/// timestamp (e.g. a cleared row) is always expired.
const CLOCK_BASE_MS: i64 = 1_000_000;

static CLOCK_ORIGIN: OnceLock<Instant> = OnceLock::new();
static LAST_JOIN_TICK: AtomicI64 = AtomicI64::new(0);

fn origin() -> Instant {
    *CLOCK_ORIGIN.get_or_init(Instant::now)
}

/// Process-monotonic milliseconds since host start (offset by
/// [`CLOCK_BASE_MS`]). Leases are cleared on host restart, so stamping
/// `seen_at` and `updated_at` from this clock makes lease expiry immune to
/// wall-clock jumps.
pub fn clock_ms() -> i64 {
    let elapsed = i64::try_from(origin().elapsed().as_millis()).unwrap_or(i64::MAX / 2);
    CLOCK_BASE_MS.saturating_add(elapsed)
}

/// Leases seen at or before `cutoff_at(now_ms)` have lapsed: a lease counts
/// while `seen_at > cutoff_at(now_ms)`, whether or not the sweep has cleared
/// it yet.
pub(crate) fn cutoff_at(now_ms: i64) -> i64 {
    now_ms - LEASE_MS
}

/// Leases seen at or before this monotonic millisecond have lapsed.
#[cfg(test)]
pub(crate) fn cutoff() -> i64 {
    cutoff_at(clock_ms())
}

/// Strictly monotonic clock voice rooms stamp new join tickets and live
/// microphones from: microseconds since host start (offset by
/// `CLOCK_BASE_MS * 1000`), bumped by 1 if two calls land in the same
/// microsecond. Immune to wall-clock jumps.
pub(crate) fn join_clock() -> i64 {
    let now_us = i64::try_from(origin().elapsed().as_micros())
        .unwrap_or(i64::MAX / 2)
        .saturating_add(CLOCK_BASE_MS * 1_000);
    let mut prev = LAST_JOIN_TICK.load(Ordering::Relaxed);
    loop {
        let next = now_us.max(prev.saturating_add(1));
        match LAST_JOIN_TICK.compare_exchange_weak(
            prev,
            next,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => return next,
            Err(actual) => prev = actual,
        }
    }
}

fn validate_client(id: &str) -> Result<()> {
    ensure!(
        (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        Denied::InvalidInput("client_id")
    );
    Ok(())
}

pub(super) fn heartbeat(
    tx: &Transaction<'_>,
    member: i64,
    session: &str,
    client: &str,
    channel: Option<i64>,
    takeover: Option<bool>,
    voice: Option<&super::VoiceUpdate>,
) -> Result<Value> {
    heartbeat_at(
        tx,
        member,
        session,
        client,
        channel,
        takeover,
        voice,
        clock_ms(),
        join_clock(),
        None,
    )
}

/// Earliest unexpired voice join ticket for `member` in `channel` at `now_ms`.
pub(crate) fn member_voice_ticket_at(
    db: &Connection,
    member: i64,
    channel: i64,
    now_ms: i64,
) -> Result<Option<i64>> {
    let cutoff = cutoff_at(now_ms);
    Ok(db
        .prepare_cached(
            "SELECT min(p.voice_join_seq)
             FROM workspace_presence p
             JOIN sessions s USING(token_hash)
             WHERE s.member_id = ?1 AND p.voice_channel = ?2 AND p.seen_at > ?3",
        )?
        .query_row(params![member, channel, cutoff], |r| r.get(0))?)
}

/// Records a workspace/voice heartbeat inside an already-acquired `BEGIN
/// IMMEDIATE` transaction.
///
/// Precondition (clock-after-lock): `now_ms`, `join_us` and `live_mic_start`
/// MUST be sampled AFTER `tx` holds SQLite's write lock (and after the host's
/// `presence_gate` is held), so a heartbeat that waited on another writer past
/// its lease expiry never reuses the expired ticket.
#[allow(clippy::too_many_arguments)]
pub(crate) fn heartbeat_at(
    tx: &Transaction<'_>,
    member: i64,
    session: &str,
    client: &str,
    channel: Option<i64>,
    takeover: Option<bool>,
    voice: Option<&super::VoiceUpdate>,
    now_ms: i64,
    join_us: i64,
    live_mic_start: Option<i64>,
) -> Result<Value> {
    validate_client(client)?;
    if let Some(channel) = channel {
        require_voice_connect(tx, member, channel)?;
    }
    let token = hash(SESSION, session);
    let cutoff = cutoff_at(now_ms);
    // Both expiry deletes seek their `seen_at` / `updated_at` index.
    tx.prepare_cached("DELETE FROM workspace_presence WHERE seen_at <= ?1")?
        .execute([cutoff])?;
    tx.prepare_cached("DELETE FROM active_member_clients WHERE updated_at <= ?1")?
        .execute([cutoff])?;

    // Preserve the member's room-session start across steady renewals,
    // second clients, same-room device takeovers, and mic-to-lease handoffs
    // (including lease expiry and renewal while a microphone stayed live):
    // inherit the earliest unexpired DB ticket or live microphone start in
    // `channel`, and mint a fresh ticket only when neither source is present.
    let existing_ticket: Option<i64> = match channel {
        Some(ch) => member_voice_ticket_at(tx, member, ch, now_ms)?,
        None => None,
    };
    let inherited_ticket = match channel {
        Some(_) => earliest_ticket(existing_ticket, live_mic_start),
        None => None,
    };

    // Only the voice slot is exclusive. A login, resume or another tab's
    // idle heartbeat never evicts media or deletes another client's presence.
    let owner = voice_owner(tx, member, now_ms)?;
    let mine = owner.as_ref().is_some_and(|o| o.token == token && o.client == client);
    let other = owner.as_ref().filter(|_| !mine);
    let mut evicted_other = false;
    let mut voice_id = None;
    let mut changed = false;
    let mut superseded = false;
    if let Some(update) = voice {
        ensure!(
            channel.is_some() && matches!(update.mode.as_str(), "mic" | "muted" | "listen")
                && !(update.renew.is_some() && update.transfer_from.is_some()),
            Denied::InvalidInput("voice")
        );
        // Compare and swap under the same writer lock as the roster change.
        superseded = if let Some(id) = &update.renew {
            !mine || !owner.as_ref().is_some_and(|o| o.id == *id && Some(o.channel) == channel)
        } else if let Some(from) = &update.transfer_from {
            !other.is_some_and(|o| {
                // A stale prompt must not take over a different call or
                // enable a microphone after the source muted or switched to listen.
                o.id == *from && Some(o.channel) == channel && match o.mode.as_deref() {
                    Some("mic") => true,
                    Some("muted") => update.mode != "mic",
                    Some("listen") | None => update.mode == "listen",
                    _ => false,
                }
            })
        } else {
            other.is_some()
        };
    } else if channel.is_some() && other.is_some() {
        // Old background heartbeats never take a call back. Preserve the
        // pre-takeover protocol between legacy peers only.
        superseded = takeover == Some(false) || other.is_some_and(|o| o.mode.is_some());
    }

    if !superseded && channel.is_some() && (voice.is_some() || takeover.is_some()) {
        evicted_other = other.is_some();
        if evicted_other {
            tx.execute(
                "UPDATE workspace_presence SET voice_channel=NULL, voice_join_seq=NULL
                 WHERE voice_channel IS NOT NULL AND token_hash IN (
                    SELECT token_hash FROM sessions WHERE member_id=?1
                 ) AND NOT (token_hash=?2 AND client_id=?3)",
                params![member, token, client],
            )?;
        }
        let mode = voice.map(|v| if v.connecting { "connecting" } else { v.mode.as_str() });
        let renew = mine && owner.as_ref().is_some_and(|o| Some(o.channel) == channel)
            && voice.is_none_or(|v| v.renew.is_some());
        changed = !renew || owner.as_ref().is_some_and(|o| o.mode.as_deref() != mode);
        voice_id = Some(tx.query_row::<String, _, _>(
            "INSERT INTO active_member_clients(member_id,token_hash,client_id,updated_at,voice_id,voice_mode)
             VALUES (?1,?2,?3,?4,lower(hex(randomblob(16))),?5)
             ON CONFLICT(member_id) DO UPDATE SET
               token_hash=excluded.token_hash,client_id=excluded.client_id,updated_at=excluded.updated_at,
               voice_id=CASE WHEN ?6 THEN voice_id ELSE excluded.voice_id END,voice_mode=excluded.voice_mode
             RETURNING voice_id",
            params![member, token, client, now_ms, mode, renew],
            |r| r.get(0),
        )?);
    } else if mine && channel.is_none() {
        tx.execute("DELETE FROM active_member_clients WHERE member_id=?1", [member])?;
        changed = true;
    }
    let elsewhere = other.filter(|o| !evicted_other && o.mode.as_deref() != Some("connecting")).map(|o| json!({
        "channel_id": o.channel, "id": o.id, "mode": o.mode.as_deref().unwrap_or("listen"),
    }));
    // When a moderator moved this same client's voice lease to another room
    // before the move event arrived, tell the renewing client the new room so
    // it follows immediately without sending an intermediate empty heartbeat.
    let moved_to = (superseded && mine)
        .then(|| {
            let renew_id = voice.and_then(|v| v.renew.as_deref())?;
            let o = owner.as_ref()?;
            (o.id == renew_id && Some(o.channel) != channel).then_some(o.channel)
        })
        .flatten();

    if !superseded {
        // A member keeps one room-session start while any unexpired lease or
        // live microphone holds them in the same voice channel, and takes a
        // new, later ticket only when entering fresh (or renewing after all
        // sources in the room were gone).
        let ticket: Option<i64> = match channel {
            Some(_) => Some(match inherited_ticket {
                Some(existing) => existing,
                None => tx.query_row(
                    "SELECT max(coalesce((
                        SELECT max(voice_join_seq) FROM workspace_presence
                        WHERE voice_join_seq IS NOT NULL
                    ), 0) + 1, ?1)",
                    [join_us],
                    |r| r.get(0),
                )?,
            }),
            None => None,
        };
        tx.prepare_cached(
            "INSERT INTO workspace_presence(token_hash, client_id, seen_at, voice_channel, voice_join_seq)
             VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT(token_hash, client_id) DO UPDATE SET
             seen_at=excluded.seen_at, voice_channel=excluded.voice_channel,
             voice_join_seq=excluded.voice_join_seq
             WHERE voice_channel IS NOT excluded.voice_channel
                OR seen_at!=excluded.seen_at
                OR voice_join_seq IS NOT excluded.voice_join_seq",
        )?
        .execute(params![token, client, now_ms, channel, ticket])?;
        if let Some(ch) = channel {
            tx.prepare_cached(
                "DELETE FROM voice_invites WHERE target_id = ?1 AND channel_id = ?2",
            )?
            .execute(params![member, ch])?;
        }
        // Keep frequent reloads or fabricated client IDs from growing one session indefinitely.
        tx.prepare_cached(
            "DELETE FROM workspace_presence WHERE token_hash=?1 AND client_id IN (
                SELECT client_id FROM workspace_presence WHERE token_hash=?1 AND client_id!=?2
                ORDER BY voice_channel IS NOT NULL DESC,seen_at DESC,client_id LIMIT -1 OFFSET 15)",
        )?
        .execute(params![token, client])?;
    }
    // From the live presence rows (not every session), and each member's
    // display role computed once (`grouped` would otherwise be inlined and
    // its role subquery run for the join and the sort as well).
    let mut query = tx.prepare_cached(
        "WITH active AS (
            SELECT DISTINCT s.member_id FROM workspace_presence p
            CROSS JOIN sessions s ON s.token_hash = p.token_hash
         ), grouped AS MATERIALIZED (
            SELECT m.id, m.display_name, m.rank, v.digest, v.image_data IS NOT NULL AS has_image,
                CASE WHEN m.rank='member' THEN (
                    SELECT min(mr.role_id) FROM member_roles mr WHERE mr.member_id=m.id
                ) END AS role_id
            FROM active a JOIN members m ON m.id=a.member_id
            LEFT JOIN member_avatars v ON v.member_id=m.id WHERE m.removed_at IS NULL
         )
         SELECT g.id,g.display_name,g.rank,g.digest,g.has_image,g.role_id,
             CASE WHEN g.rank='owner' THEN 'Owners' WHEN g.rank='moderator' THEN 'Moderators'
                  WHEN r.name COLLATE NOCASE IN ('Owners','Moderators','Members') THEN r.name || ' (custom)'
                  ELSE coalesce(r.name,'Members') END AS role_name
         FROM grouped g LEFT JOIN roles r ON r.id=g.role_id
         ORDER BY CASE WHEN g.rank='owner' THEN 0 WHEN g.rank='moderator' THEN 1
                       WHEN g.role_id IS NOT NULL THEN 2 ELSE 3 END,
                  role_name COLLATE NOCASE,g.role_id,g.display_name COLLATE NOCASE,g.id",
    )?;
    let members = query
        .query_map([], |r| {
            Ok(json!({
                "member_id": r.get::<_,i64>(0)?, "display_name": r.get::<_,String>(1)?,
                "rank": r.get::<_,String>(2)?, "avatar_hash": r.get::<_,Option<String>>(3)?,
                "avatar_image": r.get::<_,bool>(4)?,
                "role_id": r.get::<_,Option<i64>>(5)?, "role_name": r.get::<_,String>(6)?,
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({
        "members": members,
        "superseded": superseded,
        "evicted_other": evicted_other,
        "voice_id": voice_id,
        "voice_elsewhere": elsewhere,
        "voice_moved_to": moved_to,
        "voice_changed": changed,
    }))
}

pub(super) fn leave(tx: &Transaction<'_>, session: &str, client: &str) -> Result<Value> {
    validate_client(client)?;
    let token = hash(SESSION, session);
    tx.execute(
        "DELETE FROM workspace_presence WHERE token_hash=?1 AND client_id=?2",
        params![token, client],
    )?;
    tx.execute(
        "DELETE FROM active_member_clients WHERE token_hash=?1 AND client_id=?2",
        params![token, client],
    )?;
    Ok(json!({"left": true}))
}

struct VoiceOwner {
    token: Vec<u8>,
    client: String,
    channel: i64,
    id: String,
    mode: Option<String>,
}

// Join the actual lease: a moderator disconnect, deleted channel or expired
// session invalidates ownership even before the next heartbeat or sweep.
fn voice_owner(db: &Connection, member: i64, now_ms: i64) -> Result<Option<VoiceOwner>> {
    Ok(db.prepare_cached(
        "SELECT a.token_hash,a.client_id,p.voice_channel,a.voice_id,a.voice_mode
         FROM active_member_clients a JOIN workspace_presence p USING(token_hash,client_id)
         WHERE a.member_id=?1 AND a.updated_at>?2 AND p.seen_at>?2
           AND p.voice_channel IS NOT NULL AND a.voice_id IS NOT NULL",
    )?.query_row(params![member, cutoff_at(now_ms)], |r| {
        Ok(VoiceOwner {
            token: r.get(0)?, client: r.get(1)?, channel: r.get(2)?, id: r.get(3)?, mode: r.get(4)?,
        })
    }).optional()?)
}

/// A stream may stand alone. If its publisher has a voice lease (including
/// listen-only or an older client without a voice id), it must be here.
/// The caller holds the presence gate through media registration.
pub(crate) fn check_share_channel(
    db: &Connection, member: i64, channel: i64, now_ms: i64,
) -> Result<()> {
    let mut stmt = db.prepare_cached(
        "SELECT DISTINCT p.voice_channel FROM sessions s JOIN workspace_presence p USING(token_hash)
         WHERE s.member_id=?1 AND p.voice_channel<>?2 AND p.seen_at>?3",
    )?;
    let mut rows = stmt.query(params![member, channel, cutoff_at(now_ms)])?;
    // A revoked lease disappears from the roster immediately, before the next sweep.
    while let Some(row) = rows.next()? {
        ensure!(
            !permissions::can_connect_voice(db, member, row.get(0)?)?,
            Denied::Conflict("voice_share_channel")
        );
    }
    Ok(())
}

pub(crate) fn check_mic_owner(
    db: &Connection, member: i64, session: &str, channel: i64, id: Option<&str>, now_ms: i64,
) -> Result<()> {
    let owner = voice_owner(db, member, now_ms)?;
    let allowed = match owner {
        Some(o) if id.is_some() || o.mode.is_some() => {
            id == Some(o.id.as_str()) && o.channel == channel && o.token == hash(SESSION, session)
        }
        _ => id.is_none(),
    };
    ensure!(allowed, Denied::Forbidden);
    Ok(())
}

/// Every voice room's listed roster: room -> (member, join ticket) for the
/// members with an unlapsed lease in it ([`cutoff`]), by member id. A
/// member's ticket is the earliest of their clients' in that room (`None`
/// for rows from before join tickets existed). A lease counts until it
/// lapses, not until the sweep clears it, so a member whose client went
/// quiet leaves the roster at expiry even while the database is too busy to
/// delete the row.
pub(crate) type Rosters = BTreeMap<i64, Vec<(i64, Option<i64>)>>;

/// Separate prepared statements for single-room vs all-room reads so SQLite
/// compiles the single-room lookup as a direct covering-index seek on
/// `workspace_presence_channel_seen (voice_channel=? AND seen_at>?)` instead
/// of walking all occupied rooms.
const SINGLE_ROOM_SQL: &str =
    "SELECT s.member_id, p.voice_join_seq FROM workspace_presence p
     JOIN sessions s USING(token_hash) JOIN members m ON m.id=s.member_id
     JOIN channels c ON c.id=p.voice_channel
     WHERE c.id=?1 AND p.voice_channel=?1 AND p.seen_at>?2
       AND m.removed_at IS NULL";

const ALL_ROOMS_SQL: &str =
    "SELECT p.voice_channel, s.member_id, p.voice_join_seq FROM workspace_presence p
     JOIN sessions s USING(token_hash) JOIN members m ON m.id=s.member_id
     JOIN channels c ON c.id=p.voice_channel
     WHERE p.voice_channel IS NOT NULL AND p.seen_at>?1
       AND m.removed_at IS NULL";

pub(crate) fn earliest_ticket(current: Option<i64>, ticket: Option<i64>) -> Option<i64> {
    match (current, ticket) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

fn initial_starts(
    listed: &[(i64, Option<i64>)],
    live_mics: &BTreeMap<i64, i64>,
) -> BTreeMap<i64, Option<i64>> {
    let mut starts: BTreeMap<i64, Option<i64>> = listed.iter().copied().collect();
    for (&member, &joined) in live_mics {
        let place = starts.entry(member).or_insert(Some(joined));
        *place = Some(place.map_or(joined, |p| p.min(joined)));
    }
    starts
}

/// Orders a room's members by their room-session start time, then member id;
/// rows with no start time (from before join tickets existed) come last.
fn order_starts(starts: impl IntoIterator<Item = (i64, Option<i64>)>) -> Vec<i64> {
    let mut seen: Vec<(i64, Option<i64>)> = starts.into_iter().collect();
    seen.sort_by_key(|&(member, place)| (place.is_none(), place, member));
    seen.into_iter().map(|(member, _)| member).collect()
}

/// Projection of a voice room as peers see it: listed members and live
/// microphones ordered by `min(lease ticket, mic joined_us)` per currently
/// present member, then member id (legacy unticketed rows with no microphone
/// come last).
///
/// Continuity is carried directly in the stored data at mutation time:
/// `heartbeat_at` inherits the earliest unexpired lease ticket or live mic
/// start in the channel, and microphone registration inherits the earliest
/// unexpired lease ticket or live mic start in the channel. Consequently this
/// projection is independent of when reconciliation samples.
pub(crate) fn as_peers_see(
    listed: &[(i64, Option<i64>)],
    live_mics: &BTreeMap<i64, i64>,
) -> Vec<i64> {
    if listed.is_empty() && live_mics.is_empty() {
        return Vec::new();
    }
    order_starts(initial_starts(listed, live_mics))
}

/// Single authority for voice-room presence announcements.
///
/// Roster order is determined directly from the stored DB lease tickets and
/// live microphone `joined_us` via [`as_peers_see`], so order continuity does
/// not depend on reconciliation sampling cadence. This announcer tracks only
/// the last announced projection per room and emits if and only if it changed,
/// making lost and duplicate roster events impossible by construction.
#[derive(Default, Debug)]
pub(crate) struct RoomAnnouncer {
    announced: BTreeMap<i64, Vec<i64>>,
}

impl RoomAnnouncer {
    /// Reconciles one room against its active DB leases and live microphones.
    /// Returns `(projection, changed)`.
    pub(crate) fn reconcile_room(
        &mut self,
        room: i64,
        listed: &[(i64, Option<i64>)],
        live_mics: &BTreeMap<i64, i64>,
    ) -> (Vec<i64>, bool) {
        let projection = as_peers_see(listed, live_mics);
        let prev = self.announced.get(&room).map(Vec::as_slice).unwrap_or(&[]);
        let changed = projection.as_slice() != prev;
        if changed {
            if projection.is_empty() {
                self.announced.remove(&room);
            } else {
                self.announced.insert(room, projection.clone());
            }
        }
        (projection, changed)
    }

    /// Reconciles every active or previously tracked room, in ascending
    /// room-id order. Returns `(room_id, new_projection)` for each room whose
    /// projection changed.
    #[cfg(test)]
    pub(crate) fn reconcile_all(
        &mut self,
        listed: &Rosters,
        live_mics: &BTreeMap<i64, BTreeMap<i64, i64>>,
    ) -> Vec<(i64, Vec<i64>)> {
        let rooms: BTreeSet<i64> = listed
            .keys()
            .copied()
            .chain(live_mics.keys().copied())
            .chain(self.tracked_rooms())
            .collect();
        let empty_mics = BTreeMap::new();
        let mut events = Vec::new();
        for room in rooms {
            let room_listed = listed.get(&room).map(Vec::as_slice).unwrap_or(&[]);
            let room_mics = live_mics.get(&room).unwrap_or(&empty_mics);
            let (projection, changed) = self.reconcile_room(room, room_listed, room_mics);
            if changed {
                events.push((room, projection));
            }
        }
        events
    }

    /// Rooms currently holding a non-empty last-announced projection.
    pub(crate) fn tracked_rooms(&self) -> impl Iterator<Item = i64> + '_ {
        self.announced.keys().copied()
    }

    /// The last reconciled projection of `room` without mutating state.
    #[cfg(test)]
    pub(crate) fn projection(&self, room: i64) -> Vec<i64> {
        self.announced.get(&room).cloned().unwrap_or_default()
    }
}

/// Clears lapsed leases (clients that stopped heartbeating). Housekeeping
/// only: they leave the rosters at expiry (announced by [`RoomAnnouncer`]),
/// so this decides on no events itself. A busy database can put it off.
#[cfg(test)]
pub(crate) fn sweep(db: &mut Connection) -> Result<()> {
    sweep_with_clock(db, clock_ms)
}

#[cfg(test)]
pub(crate) fn sweep_at(db: &mut Connection, now_ms: i64) -> Result<()> {
    sweep_with_clock(db, || now_ms)
}

/// Clears lapsed leases atomically in one `BEGIN IMMEDIATE` transaction.
///
/// Checks for lapsed rows with a read-only query first (taking no write lock
/// when nothing has expired), then acquires `BEGIN IMMEDIATE` and re-reads
/// `clock_ms()` AFTER the write lock is held before deleting, obeying the
/// clock-after-lock rule.
pub(crate) fn sweep_with_clock(
    db: &mut Connection,
    mut clock_ms: impl FnMut() -> i64,
) -> Result<()> {
    let check_cutoff = cutoff_at(clock_ms());
    let lapsed: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM workspace_presence WHERE seen_at <= ?1)
             OR EXISTS(SELECT 1 FROM active_member_clients WHERE updated_at <= ?1)",
        [check_cutoff],
        |r| r.get(0),
    )?;
    if lapsed {
        let tx = Transaction::new(db, TransactionBehavior::Immediate)?;
        let cutoff = cutoff_at(clock_ms());
        tx.execute("DELETE FROM workspace_presence WHERE seen_at <= ?1", [cutoff])?;
        tx.execute(
            "DELETE FROM active_member_clients WHERE updated_at <= ?1",
            [cutoff],
        )?;
        tx.commit()?;
    }
    Ok(())
}

/// All voice channels' listed members with their join tickets ([`Rosters`]:
/// unlapsed leases only, by member id) at `now_ms`. Read-only.
#[cfg(test)]
pub(crate) fn all_voice_members_at(db: &Connection, now_ms: i64) -> Result<Rosters> {
    all_voice_members_with(db, now_ms, None)
}

/// All voice channels' listed members with their join tickets ([`Rosters`])
/// at `now_ms`, checking `connect_voice` against `perms` (a snapshot of the
/// state `db` reads, such as the host's permission cache's)
/// or, when `None`, against one snapshot of just the listed members and rooms.
pub(crate) fn all_voice_members_with(
    db: &Connection,
    now_ms: i64,
    perms: Option<&permissions::PermissionSnapshot>,
) -> Result<Rosters> {
    let cutoff = cutoff_at(now_ms);
    let mut query = db.prepare_cached(ALL_ROOMS_SQL)?;
    let mut members: BTreeMap<(i64, i64), Option<i64>> = BTreeMap::new();
    let mut rows = query.query([cutoff])?;
    while let Some(row) = rows.next()? {
        let room: i64 = row.get(0)?;
        let member: i64 = row.get(1)?;
        let ticket: Option<i64> = row.get(2)?;
        members
            .entry((room, member))
            .and_modify(|cur| *cur = earliest_ticket(*cur, ticket))
            .or_insert(ticket);
    }
    let mut out = Rosters::new();
    if members.is_empty() {
        return Ok(out);
    }
    let loaded;
    let perms = match perms {
        Some(perms) => perms,
        None => {
            let ids: BTreeSet<i64> = members.keys().map(|&(_, member)| member).collect();
            let rooms: BTreeSet<i64> = members.keys().map(|&(room, _)| room).collect();
            let ids: Vec<i64> = ids.into_iter().collect();
            let rooms: Vec<i64> = rooms.into_iter().collect();
            loaded = permissions::PermissionSnapshot::load(db, &ids, Some(&rooms))?;
            &loaded
        }
    };
    for ((room, member), ticket) in members {
        if perms.can_connect_voice(member, room) {
            out.entry(room).or_default().push((member, ticket));
        }
    }
    Ok(out)
}

/// All voice channels' listed members at the current monotonic clock. Read-only.
#[cfg(test)]
pub(crate) fn all_voice_members(db: &Connection) -> Result<Rosters> {
    all_voice_members_at(db, clock_ms())
}

/// Active voice lease row: `(channel_id, token_hash, client_id, member_id)`.
pub(crate) type VoiceLeaseRow = (i64, Vec<u8>, String, i64);

/// The unlapsed voice leases at `now_ms` as (room, session token hash,
/// client id, member), in `channel` only or in every room. Read-only.
pub(crate) fn voice_leases_at(
    db: &Connection,
    channel: Option<i64>,
    now_ms: i64,
) -> Result<Vec<VoiceLeaseRow>> {
    let row = |r: &rusqlite::Row<'_>| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?));
    let cutoff = cutoff_at(now_ms);
    // One room seeks its own leases on the channel index (WP14); `?1 IS
    // NULL OR ...` in one statement would scan every room's.
    let rows = match channel {
        Some(channel) => db
            .prepare_cached(ROOM_LEASES_SQL)?
            .query_map(params![channel, cutoff], row)?
            .collect::<rusqlite::Result<_>>()?,
        None => db
            .prepare_cached(ALL_LEASES_SQL)?
            .query_map(params![cutoff], row)?
            .collect::<rusqlite::Result<_>>()?,
    };
    Ok(rows)
}

/// [`voice_leases_at`] for one room.
const ROOM_LEASES_SQL: &str = "SELECT p.voice_channel, p.token_hash, p.client_id, s.member_id
     FROM workspace_presence p JOIN sessions s USING(token_hash)
     WHERE p.voice_channel=?1 AND p.seen_at>?2";

/// [`voice_leases_at`] for every room.
const ALL_LEASES_SQL: &str = "SELECT p.voice_channel, p.token_hash, p.client_id, s.member_id
     FROM workspace_presence p JOIN sessions s USING(token_hash)
     WHERE p.voice_channel IS NOT NULL AND p.seen_at>?1";

/// One voice channel's listed members with their join tickets ([`Rosters`]:
/// unlapsed leases only, by member id) at `now_ms`. Call only after checking
/// the reader's access to this voice channel.
pub(crate) fn voice_members_at(
    db: &Connection,
    channel: i64,
    now_ms: i64,
) -> Result<Vec<(i64, Option<i64>)>> {
    voice_members_with(db, channel, now_ms, None)
}

/// [`voice_members_at`], checking `connect_voice` against `perms` (a snapshot
/// of the state `db` reads) or, when `None`, against one snapshot of just the
/// listed members on this room.
pub(crate) fn voice_members_with(
    db: &Connection,
    channel: i64,
    now_ms: i64,
    perms: Option<&permissions::PermissionSnapshot>,
) -> Result<Vec<(i64, Option<i64>)>> {
    let cutoff = cutoff_at(now_ms);
    let mut query = db.prepare_cached(SINGLE_ROOM_SQL)?;
    let mut members: BTreeMap<i64, Option<i64>> = BTreeMap::new();
    let mut rows = query.query(params![channel, cutoff])?;
    while let Some(row) = rows.next()? {
        let member: i64 = row.get(0)?;
        let ticket: Option<i64> = row.get(1)?;
        members
            .entry(member)
            .and_modify(|cur| *cur = earliest_ticket(*cur, ticket))
            .or_insert(ticket);
    }
    let mut out = Vec::with_capacity(members.len());
    if members.is_empty() {
        return Ok(out);
    }
    let loaded;
    let perms = match perms {
        Some(perms) => perms,
        None => {
            let ids: Vec<i64> = members.keys().copied().collect();
            loaded = permissions::PermissionSnapshot::load(db, &ids, Some(&[channel]))?;
            &loaded
        }
    };
    for (member, ticket) in members {
        if perms.can_connect_voice(member, channel) {
            out.push((member, ticket));
        }
    }
    Ok(out)
}

/// One voice channel's listed members at the current monotonic clock.
#[cfg(test)]
pub(crate) fn voice_members(db: &Connection, channel: i64) -> Result<Vec<(i64, Option<i64>)>> {
    voice_members_at(db, channel, clock_ms())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts;

    /// The room as peers see it with no live microphones.
    fn order(db: &Connection, channel: i64) -> Result<Vec<i64>> {
        Ok(as_peers_see(&voice_members(db, channel)?, &BTreeMap::new()))
    }

    #[test]
    fn monotonic_clocks_never_go_back_and_expire_zero_leases() {
        let t1 = clock_ms();
        let t2 = clock_ms();
        assert!(t1 >= CLOCK_BASE_MS);
        assert!(t2 >= t1);
        assert!(cutoff_at(t1) > 0, "zero seen_at is always expired");
        let j1 = join_clock();
        let j2 = join_clock();
        let j3 = join_clock();
        assert!(j1 < j2 && j2 < j3, "join_clock strictly increases");
    }

    #[test]
    fn silent_room_membership_requires_current_channel_access_and_a_live_client() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        accounts::schema(&db)?;
        db.execute_batch(
            "INSERT INTO members(id,display_name,rank,joined_at) VALUES (10,'A','member',0),(11,'B','owner',0);
            INSERT INTO channels(id,name,kind,private) VALUES (20,'Practice','voice',1);
            INSERT INTO roles(id,name) VALUES (30,'Players');
            INSERT INTO channel_overrides(channel_id,target_type,target_id,allow_bits,deny_bits)
                VALUES (20,'role',(SELECT id FROM roles WHERE is_everyone=1),0,1),
                       (20,'role',30,1,0);",
        )?;
        let token = "s".repeat(48);
        db.execute(
            "INSERT INTO sessions VALUES (?1,10,0)",
            [hash(SESSION, &token)],
        )?;
        let host = "h".repeat(48);
        db.execute(
            "INSERT INTO sessions VALUES (?1,11,0)",
            [hash(SESSION, &host)],
        )?;
        let pulse = |db: &mut Connection, ch| {
            accounts::execute(
                db,
                Some(&token),
                accounts::Command::OnlineMembers {
                    client_id: "browser".into(),
                    voice_channel: ch,
                    takeover: None,
                    voice: None,
                },
            )
        };
        assert!(pulse(&mut db, Some(20)).is_err());
        db.execute("INSERT INTO member_roles VALUES (30,10)", [])?;
        pulse(&mut db, Some(20))?;
        assert_eq!(order(&db, 20)?, vec![10]);
        pulse(&mut db, None)?;
        assert!(order(&db, 20)?.is_empty());
        pulse(&mut db, Some(20))?;
        accounts::execute(
            &mut db,
            Some(&host),
            accounts::Command::UnassignRole {
                role_id: 30,
                member_id: 10,
            },
        )?;
        assert!(order(&db, 20)?.is_empty());
        db.execute("INSERT INTO member_roles VALUES (30,10)", [])?;
        // A later grant never silently rejoins a previously revoked room.
        assert!(order(&db, 20)?.is_empty());
        pulse(&mut db, Some(20))?;
        // A lapsed lease leaves the roster at expiry, before the sweep clears
        // it; the announcer reports expiry once and the sweep reports nothing.
        let mut announcer = RoomAnnouncer::default();
        let no_mics = BTreeMap::new();
        assert_eq!(
            announcer.reconcile_all(&all_voice_members(&db)?, &no_mics),
            vec![(20, vec![10])]
        );
        let ticket = voice_members(&db, 20)?[0].1;
        assert!(ticket.is_some());
        db.execute(
            "UPDATE workspace_presence SET seen_at=?1",
            [cutoff() + 30_000],
        )?;
        assert_eq!(order(&db, 20)?, vec![10]);
        assert!(announcer.reconcile_all(&all_voice_members(&db)?, &no_mics).is_empty());
        let seen = cutoff() - 1;
        db.execute("UPDATE workspace_presence SET seen_at=?1", [seen])?;
        assert!(order(&db, 20)?.is_empty());
        assert_eq!(
            announcer.reconcile_all(&all_voice_members(&db)?, &no_mics),
            vec![(20, vec![])]
        );
        assert!(announcer.reconcile_all(&all_voice_members(&db)?, &no_mics).is_empty());
        sweep(&mut db)?;
        assert_eq!(
            db.query_row("SELECT count(*) FROM workspace_presence", [], |r| r
                .get::<_, i64>(0))?,
            0
        );
        assert!(announcer.reconcile_all(&all_voice_members(&db)?, &no_mics).is_empty());
        assert!(order(&db, 20)?.is_empty());
        Ok(())
    }

    fn setup_presence_db(
        members: &[(i64, &str, &str)],
        rooms: &[(i64, &str)],
    ) -> Result<(Connection, Vec<String>)> {
        let db = Connection::open_in_memory()?;
        accounts::schema(&db)?;
        for &(id, name) in rooms {
            db.execute(
                "INSERT INTO channels(id,name,kind,private) VALUES (?1,?2,'voice',0)",
                params![id, name],
            )?;
        }
        let mut tokens = Vec::with_capacity(members.len());
        for &(id, name, ch) in members {
            db.execute(
                "INSERT INTO members(id,display_name,rank,joined_at) VALUES (?1,?2,'member',0)",
                params![id, name],
            )?;
            let token = ch.repeat(48);
            db.execute(
                "INSERT INTO sessions VALUES (?1,?2,0)",
                params![hash(SESSION, &token), id],
            )?;
            tokens.push(token);
        }
        Ok((db, tokens))
    }

    #[test]
    fn sharing_follows_the_voice_channel_even_without_a_mic() -> Result<()> {
        let (mut db, tokens) = setup_presence_db(&[(10, "Alpha", "a")], &[(20, "Lounge"), (21, "Studio")])?;
        let now = CLOCK_BASE_MS + 1;
        check_share_channel(&db, 10, 21, now)?;
        for voice in [Value::Null, json!({"mode":"listen"})] {
            let update: Option<accounts::VoiceUpdate> = serde_json::from_value(voice)?;
            let tx = db.transaction()?;
            heartbeat_at(&tx, 10, &tokens[0], "a", Some(20), None, update.as_ref(), now, now * 1000, None)?;
            check_share_channel(&tx, 10, 20, now)?;
            assert_eq!(check_share_channel(&tx, 10, 21, now).unwrap_err().to_string(), "conflict:voice_share_channel");
            check_share_channel(&tx, 10, 21, now + LEASE_MS)?;
            tx.execute(
                "INSERT INTO channel_overrides(channel_id,target_type,target_id,allow_bits,deny_bits)
                 VALUES (20,'member',10,0,?1)",
                [permissions::PERM_CONNECT_VOICE],
            )?;
            check_share_channel(&tx, 10, 21, now)?;
            tx.rollback()?;
        }
        Ok(())
    }

    #[test]
    fn only_a_current_call_can_be_moved_or_publish_audio() -> Result<()> {
        let (mut db, tokens) = setup_presence_db(&[(10, "Alpha", "a")], &[(20, "Lounge")])?;
        let token = &tokens[0];
        let now = CLOCK_BASE_MS + 1;
        let beat = |db: &mut Connection, client: &str, ch, voice: Value, t| -> Result<Value> {
            let tx = db.transaction()?;
            let update: Option<accounts::VoiceUpdate> = serde_json::from_value(voice)?;
            let result = heartbeat_at(
                &tx, 10, token, client, ch, Some(false), update.as_ref(), t, t * 1000, None,
            )?;
            tx.commit()?;
            Ok(result)
        };
        let started = beat(&mut db, "a", Some(20), json!({"mode":"mic","connecting":true}), now)?;
        let first = started["voice_id"].as_str().unwrap();
        assert!(beat(&mut db, "b", None, Value::Null, now)?["voice_elsewhere"].is_null());
        check_mic_owner(&db, 10, token, 20, Some(first), now)?;
        beat(&mut db, "a", Some(20), json!({"mode":"muted","renew":first}), now)?;
        let shown = beat(&mut db, "b", None, Value::Null, now)?;
        assert_eq!(shown["voice_elsewhere"]["mode"], "muted");
        let loud = json!({"mode":"mic","transfer_from":first});
        assert_eq!(beat(&mut db, "b", Some(20), loud, now)?["superseded"], true);
        let switch = json!({"mode":"muted","transfer_from":first});
        let moved = beat(&mut db, "b", Some(20), switch.clone(), now)?;
        let second = moved["voice_id"].as_str().unwrap();
        assert!(check_mic_owner(&db, 10, token, 20, Some(first), now).is_err());
        assert!(check_mic_owner(&db, 10, token, 20, None, now).is_err());
        assert_eq!(beat(&mut db, "c", Some(20), switch, now)?["superseded"], true);
        check_mic_owner(&db, 10, token, 20, Some(second), now)?;
        let later = now + LEASE_MS;
        let expired = beat(&mut db, "a", None, Value::Null, later)?;
        assert!(expired["voice_elsewhere"].is_null());
        let stale = json!({"mode":"muted","renew":second});
        assert_eq!(beat(&mut db, "b", Some(20), stale, later)?["superseded"], true);
        assert!(check_mic_owner(&db, 10, token, 20, Some(second), later).is_err());
        Ok(())
    }

    #[test]
    fn voice_roster_follows_join_order_not_member_id() -> Result<()> {
        let (mut db, tokens) = setup_presence_db(
            &[(10, "A", "a"), (11, "B", "b"), (12, "C", "c")],
            &[(20, "Lounge"), (21, "Side")],
        )?;
        let pulse = |db: &mut Connection, who: usize, client: &str, ch: Option<i64>| {
            accounts::execute(
                db,
                Some(&tokens[who]),
                accounts::Command::OnlineMembers {
                    client_id: client.into(),
                    voice_channel: ch,
                    takeover: None,
                    voice: None,
                },
            )
        };
        // The highest member id joins first and is listed first.
        pulse(&mut db, 2, "web", Some(20))?;
        pulse(&mut db, 0, "web", Some(20))?;
        pulse(&mut db, 1, "web", Some(20))?;
        assert_eq!(order(&db, 20)?, vec![12, 10, 11]);
        // Heartbeats keep the place; a second client does not move it.
        pulse(&mut db, 2, "web", Some(20))?;
        pulse(&mut db, 0, "desktop", Some(20))?;
        pulse(&mut db, 2, "web", Some(20))?;
        assert_eq!(order(&db, 20)?, vec![12, 10, 11]);
        // Leaving for another channel and coming back goes to the end.
        pulse(&mut db, 2, "web", Some(21))?;
        assert_eq!(order(&db, 20)?, vec![10, 11]);
        assert_eq!(order(&db, 21)?, vec![12]);
        pulse(&mut db, 2, "web", Some(20))?;
        assert_eq!(order(&db, 20)?, vec![10, 11, 12]);
        // Rows from before the join ticket existed follow, by member id.
        db.execute("UPDATE workspace_presence SET voice_join_seq=NULL", [])?;
        pulse(&mut db, 1, "web", Some(21))?;
        pulse(&mut db, 1, "web", Some(20))?;
        assert_eq!(order(&db, 20)?, vec![11, 10, 12]);
        Ok(())
    }

    #[test]
    fn microphones_and_heartbeats_agree_on_join_order() -> Result<()> {
        // Two microphones register before either member's first heartbeat;
        // the second member heartbeats first. Peers saw [1, 2] and still do.
        let (first, second) = (join_clock(), join_clock());
        let mics = BTreeMap::from([(1, first), (2, second)]);
        assert_eq!(as_peers_see(&[], &mics), vec![1, 2]);
        let later = second + 1_000;
        assert_eq!(as_peers_see(&[(2, Some(later))], &mics), vec![1, 2]);
        assert_eq!(
            as_peers_see(&[(1, Some(later + 1)), (2, Some(later))], &mics),
            vec![1, 2]
        );
        // A member listed before their microphone keeps the earlier place.
        assert_eq!(as_peers_see(&[(2, Some(first - 1))], &mics), vec![2, 1]);
        // Rows from before join tickets came last, unless a microphone places them.
        assert_eq!(
            as_peers_see(&[(3, None), (4, Some(later))], &BTreeMap::new()),
            vec![4, 3]
        );
        assert_eq!(
            as_peers_see(&[(3, None), (4, Some(later))], &BTreeMap::from([(3, first)])),
            vec![3, 4]
        );
        Ok(())
    }

    /// Sol's repro 1: a silent member's lease expires on the boundary, then
    /// an unrelated heartbeat lands right after the boundary and before the
    /// expiry tick, deleting the expired row. The announcer still compares
    /// against its last-announced projection and emits the room departure
    /// exactly once (and the subsequent tick emits nothing).
    #[test]
    fn expired_lease_cleared_by_unrelated_heartbeat_still_announces_room() -> Result<()> {
        let (mut db, tokens) =
            setup_presence_db(&[(10, "Silent", "a"), (11, "Bystander", "b")], &[(20, "Lounge")])?;
        let [silent, bystander]: [String; 2] = tokens.try_into().unwrap();
        let mut announcer = RoomAnnouncer::default();
        let no_mics = BTreeMap::new();
        let t0 = 1_000_000i64;
        {
            let tx = db.transaction()?;
            heartbeat_at(&tx, 10, &silent, "web", Some(20), Some(false), None, t0, 100, None)?;
            tx.commit()?;
        }
        assert_eq!(
            announcer.reconcile_all(&all_voice_members_at(&db, t0)?, &no_mics),
            vec![(20, vec![10])]
        );
        // Clock crosses A's lease expiry; before any tick runs, an unrelated
        // heartbeat (voice_channel = None) deletes A's expired row.
        let t_expired = t0 + LEASE_MS;
        {
            let tx = db.transaction()?;
            heartbeat_at(&tx, 11, &bystander, "web", None, Some(false), None, t_expired, 200, None)?;
            tx.commit()?;
        }
        // A's row is already gone from SQLite.
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM workspace_presence WHERE voice_channel = 20",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            0
        );
        // Reconciling after the unrelated heartbeat (or on the next tick if
        // the heartbeat didn't reconcile) announces the departure once.
        let events = announcer.reconcile_all(&all_voice_members_at(&db, t_expired)?, &no_mics);
        assert_eq!(events, vec![(20, vec![])]);
        // Subsequent tick emits nothing.
        assert!(
            announcer
                .reconcile_all(&all_voice_members_at(&db, t_expired + 1_000)?, &no_mics)
                .is_empty()
        );
        Ok(())
    }

    /// Sol's round-10 repro: Alpha, then Bravo, join the same room without
    /// mics. Only Alpha's lease expires, and Alpha's next heartbeat arrives
    /// before the 1 s scan. Alpha must move behind Bravo ([Bravo, Alpha]) and
    /// the room must be announced once. Also verifies that a second client
    /// inherits the member's room-session ticket so dropping the first client
    /// keeps Alpha in place.
    #[test]
    fn expired_lease_renewed_between_scans_moves_member_to_end() -> Result<()> {
        let (mut db, tokens) =
            setup_presence_db(&[(10, "Alpha", "a"), (11, "Bravo", "b")], &[(20, "Lounge")])?;
        let [alpha, bravo]: [String; 2] = tokens.try_into().unwrap();
        let mut announcer = RoomAnnouncer::default();
        let no_mics = BTreeMap::new();
        let t0 = CLOCK_BASE_MS;
        let t1 = t0 + 10_000;
        {
            let tx = db.transaction()?;
            heartbeat_at(&tx, 10, &alpha, "web", Some(20), Some(false), None, t0, 100, None)?;
            tx.commit()?;
        }
        assert_eq!(
            announcer.reconcile_all(&all_voice_members_at(&db, t0)?, &no_mics),
            vec![(20, vec![10])]
        );
        {
            let tx = db.transaction()?;
            heartbeat_at(&tx, 11, &bravo, "web", Some(20), Some(false), None, t1, 200, None)?;
            tx.commit()?;
        }
        assert_eq!(
            announcer.reconcile_all(&all_voice_members_at(&db, t1)?, &no_mics),
            vec![(20, vec![10, 11])]
        );

        // Advance clock so ONLY Alpha's lease has expired (t0 <= t2 - LEASE_MS)
        // while Bravo's lease (t1) is still unexpired. Send Alpha's renewal
        // heartbeat before any presence scan runs.
        let t2 = t0 + LEASE_MS;
        {
            let tx = db.transaction()?;
            heartbeat_at(&tx, 10, &alpha, "web", Some(20), Some(false), None, t2, 300, None)?;
            tx.commit()?;
        }
        let events = announcer.reconcile_all(&all_voice_members_at(&db, t2)?, &no_mics);
        assert_eq!(
            events,
            vec![(20, vec![11, 10])],
            "Alpha's expired-and-renewed lease must move behind Bravo and announce once"
        );
        assert_eq!(announcer.projection(20), vec![11, 10]);
        assert!(
            announcer
                .reconcile_all(&all_voice_members_at(&db, t2 + 1_000)?, &no_mics)
                .is_empty(),
            "subsequent scan must not emit a duplicate event"
        );

        // Multi-client continuity: Bravo adds a second client (legacy
        // takeover=None), then Bravo's first client leaves. Because the second
        // client inherited Bravo's unexpired room-session ticket, Bravo stays
        // ahead of Alpha and no event is emitted.
        {
            let tx = db.transaction()?;
            heartbeat_at(&tx, 11, &bravo, "desktop", Some(20), None, None, t2 + 2_000, 400, None)?;
            tx.commit()?;
        }
        assert!(
            announcer
                .reconcile_all(&all_voice_members_at(&db, t2 + 2_000)?, &no_mics)
                .is_empty()
        );
        {
            let tx = db.transaction()?;
            leave(&tx, &bravo, "web")?;
            tx.commit()?;
        }
        assert!(
            announcer
                .reconcile_all(&all_voice_members_at(&db, t2 + 3_000)?, &no_mics)
                .is_empty(),
            "dropping one of two active clients must not reorder or announce"
        );
        assert_eq!(announcer.projection(20), vec![11, 10]);
        Ok(())
    }

    /// Sol's round-10 blocking repro (unit): Alpha is ahead of Bravo with a
    /// live mic and a lease. Expire Alpha's lease, renew it while the mic stays
    /// connected, then drop the mic BEFORE reconciliation samples the room.
    /// Because `heartbeat_at` inherits the live mic's `joined_us`, Alpha keeps
    /// their place ([Alpha, Bravo]) with no spurious reorder.
    ///
    /// Also verifies the reverse direction (lease-to-mic handoff): Alpha joins
    /// ahead of Bravo via lease, registers a mic (inheriting the unexpired
    /// lease ticket), and loses their lease before reconciliation samples it.
    #[test]
    fn mic_to_lease_and_lease_to_mic_handoffs_between_scans_preserve_order() -> Result<()> {
        let (mut db, tokens) =
            setup_presence_db(&[(10, "Alpha", "a"), (11, "Bravo", "b")], &[(20, "Lounge")])?;
        let [alpha, bravo]: [String; 2] = tokens.try_into().unwrap();
        let mut announcer = RoomAnnouncer::default();
        let mut mics: BTreeMap<i64, BTreeMap<i64, i64>> = BTreeMap::new();
        let t0 = CLOCK_BASE_MS;

        // --- Part 1: mic-to-lease handoff (Sol's exact repro) ---
        // Alpha has a live mic (100) and a lease; Bravo joins via lease (200).
        mics.entry(20).or_default().insert(10, 100);
        {
            let tx = db.transaction()?;
            let a_mic = mics.get(&20).and_then(|m| m.get(&10).copied());
            heartbeat_at(&tx, 10, &alpha, "web", Some(20), Some(false), None, t0, 150, a_mic)?;
            heartbeat_at(&tx, 11, &bravo, "web", Some(20), Some(false), None, t0, 200, None)?;
            tx.commit()?;
        }
        assert_eq!(
            announcer.reconcile_all(&all_voice_members_at(&db, t0)?, &mics),
            vec![(20, vec![10, 11])]
        );

        // Keep Bravo's lease fresh at t0 + LEASE_MS / 2 while Alpha's lease
        // ages toward expiry. No reconciliation runs during the handoff.
        let t_mid = t0 + LEASE_MS / 2;
        {
            let tx = db.transaction()?;
            heartbeat_at(&tx, 11, &bravo, "web", Some(20), Some(false), None, t_mid, 250, None)?;
            tx.commit()?;
        }
        // Cross Alpha's lease expiry while Alpha's mic is still live; renew
        // Alpha's lease, then drop Alpha's mic BEFORE reconciling.
        let t_exp = t0 + LEASE_MS + 1;
        {
            let tx = db.transaction()?;
            let a_mic = mics.get(&20).and_then(|m| m.get(&10).copied());
            heartbeat_at(&tx, 10, &alpha, "web", Some(20), Some(false), None, t_exp, 300, a_mic)?;
            tx.commit()?;
        }
        assert_eq!(
            member_voice_ticket_at(&db, 10, 20, t_exp)?,
            Some(100),
            "renewed lease must inherit live mic start"
        );
        mics.remove(&20);

        let events = announcer.reconcile_all(&all_voice_members_at(&db, t_exp)?, &mics);
        assert!(
            events.is_empty(),
            "mic-to-lease handoff must not reorder or emit a roster change: {events:?}"
        );
        assert_eq!(announcer.projection(20), vec![10, 11]);

        // --- Part 2: lease-to-mic handoff (reverse direction) ---
        // Alpha currently holds only a lease (ticket 100); Bravo holds a lease
        // (ticket 200). Alpha registers a mic (inheriting the unexpired lease
        // ticket) and drops their lease before reconciliation samples it.
        let mic_joined = earliest_ticket(member_voice_ticket_at(&db, 10, 20, t_exp)?, None)
            .unwrap_or(400);
        assert_eq!(mic_joined, 100, "new mic must inherit unexpired lease ticket");
        mics.entry(20).or_default().insert(10, mic_joined);
        {
            let tx = db.transaction()?;
            leave(&tx, &alpha, "web")?;
            tx.commit()?;
        }
        let events = announcer.reconcile_all(&all_voice_members_at(&db, t_exp)?, &mics);
        assert!(
            events.is_empty(),
            "lease-to-mic handoff must not reorder or emit a roster change: {events:?}"
        );
        assert_eq!(announcer.projection(20), vec![10, 11]);
        Ok(())
    }

    /// Sol's repro 2: register A's mic, register B's mic, B heartbeats before
    /// A ([A, B]). Drop A's mic while both leases stay active: the roster
    /// stays [A, B], and stays [A, B] after A's mic returns. Only a full
    /// leave and rejoin moves A behind B.
    #[test]
    fn mic_drop_and_return_keep_room_session_order() -> Result<()> {
        let (mut db, tokens) =
            setup_presence_db(&[(10, "A", "a"), (11, "B", "b")], &[(20, "Lounge")])?;
        let [a, b]: [String; 2] = tokens.try_into().unwrap();
        let mut announcer = RoomAnnouncer::default();
        let mut mics = BTreeMap::new();
        let now_ms = CLOCK_BASE_MS;

        // Register A's mic, then B's mic.
        mics.insert(10, 100);
        assert_eq!(
            announcer.reconcile_room(20, &voice_members_at(&db, 20, now_ms)?, &mics),
            (vec![10], true)
        );
        mics.insert(11, 200);
        assert_eq!(
            announcer.reconcile_room(20, &voice_members_at(&db, 20, now_ms)?, &mics),
            (vec![10, 11], true)
        );

        // B's heartbeat arrives before A's: each inherits their live mic start.
        {
            let tx = db.transaction()?;
            heartbeat_at(&tx, 11, &b, "web", Some(20), Some(false), None, now_ms, 300, mics.get(&11).copied())?;
            tx.commit()?;
        }
        assert_eq!(
            announcer.reconcile_room(20, &voice_members_at(&db, 20, now_ms)?, &mics),
            (vec![10, 11], false)
        );
        {
            let tx = db.transaction()?;
            heartbeat_at(&tx, 10, &a, "web", Some(20), Some(false), None, now_ms, 400, mics.get(&10).copied())?;
            tx.commit()?;
        }
        assert_eq!(
            announcer.reconcile_room(20, &voice_members_at(&db, 20, now_ms)?, &mics),
            (vec![10, 11], false)
        );

        // Drop A's mic while both leases stay active: roster stays [10, 11].
        mics.remove(&10);
        assert_eq!(
            announcer.reconcile_room(20, &voice_members_at(&db, 20, now_ms)?, &mics),
            (vec![10, 11], false)
        );

        // A's mic returns while A's lease is active: inherits A's lease ticket.
        let a_return_mic = earliest_ticket(
            member_voice_ticket_at(&db, 10, 20, now_ms)?,
            mics.get(&10).copied(),
        )
        .unwrap_or(500);
        mics.insert(10, a_return_mic);
        assert_eq!(
            announcer.reconcile_room(20, &voice_members_at(&db, 20, now_ms)?, &mics),
            (vec![10, 11], false)
        );

        // Full leave (mic off and lease gone), then rejoin moves A to the end.
        mics.remove(&10);
        {
            let tx = db.transaction()?;
            leave(&tx, &a, "web")?;
            tx.commit()?;
        }
        assert_eq!(
            announcer.reconcile_room(20, &voice_members_at(&db, 20, now_ms)?, &mics),
            (vec![11], true)
        );
        {
            let tx = db.transaction()?;
            heartbeat_at(&tx, 10, &a, "web", Some(20), Some(false), None, now_ms, 600, None)?;
            tx.commit()?;
        }
        assert_eq!(
            announcer.reconcile_room(20, &voice_members_at(&db, 20, now_ms)?, &mics),
            (vec![11, 10], true)
        );
        Ok(())
    }

    /// Blocker 1 model test (clock-after-lock + reverse invariant):
    /// 1. Alpha joins ahead of Bravo on a real WAL database. A second SQLite
    ///    connection holds `BEGIN IMMEDIATE` while Alpha's renewal starts
    ///    BEFORE Alpha's lease expires. The clock advances PAST Alpha's expiry
    ///    before the blocker releases. Because `heartbeat_with_gate` samples
    ///    the clock AFTER `BEGIN IMMEDIATE` succeeds, Alpha's renewal sees the
    ///    lease expired, mints a fresh ticket, and rejoins at the end ([11, 10]).
    /// 2. Reverse invariant: Bravo renews before expiry and commits; a later
    ///    reconcile tick reading committed data past the old expiry sees the
    ///    committed renewal and announces nothing.
    #[test]
    fn delayed_heartbeat_write_past_expiry_uses_post_lock_clock_and_rejoins_at_end() -> Result<()> {
        use std::sync::{Arc, Mutex};
        use std::time::Duration;

        let dir = tempfile::tempdir()?;
        let db_path = dir.path().join("presence.sqlite3");
        let mut db = Connection::open(&db_path)?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.busy_timeout(Duration::from_secs(3))?;
        accounts::schema(&db)?;
        db.execute_batch(
            "INSERT INTO members(id,display_name,rank,joined_at) VALUES
                (10,'Alpha','member',0),(11,'Bravo','member',0);
             INSERT INTO channels(id,name,kind,private) VALUES (20,'Lounge','voice',0);",
        )?;
        let alpha = "a".repeat(48);
        let bravo = "b".repeat(48);
        db.execute(
            "INSERT INTO sessions VALUES (?1,10,0),(?2,11,0)",
            params![hash(SESSION, &alpha), hash(SESSION, &bravo)],
        )?;

        let clock = Arc::new(AtomicI64::new(CLOCK_BASE_MS));
        let gate = Arc::new(Mutex::new(()));
        let mut announcer = RoomAnnouncer::default();
        let no_mics = BTreeMap::new();

        // Alpha joins at t0, Bravo joins at t0 + 10_000.
        let (_, _, g) = accounts::heartbeat_with_gate(
            &mut db,
            Some(&alpha),
            "web",
            Some(20),
            Some(false),
            None,
            |_| Ok((gate.lock().unwrap(), clock.load(Ordering::Acquire), 100, None)),
        )?;
        drop(g);
        clock.store(CLOCK_BASE_MS + 10_000, Ordering::Release);
        let (_, _, g) = accounts::heartbeat_with_gate(
            &mut db,
            Some(&bravo),
            "web",
            Some(20),
            Some(false),
            None,
            |_| Ok((gate.lock().unwrap(), clock.load(Ordering::Acquire), 200, None)),
        )?;
        drop(g);
        assert_eq!(
            announcer.reconcile_all(
                &all_voice_members_at(&db, clock.load(Ordering::Acquire))?,
                &no_mics
            ),
            vec![(20, vec![10, 11])]
        );

        // Move clock to 500 ms BEFORE Alpha's expiry, then hold BEGIN IMMEDIATE
        // on a second connection.
        clock.store(CLOCK_BASE_MS + LEASE_MS - 500, Ordering::Release);
        let mut blocker = Connection::open(&db_path)?;
        blocker.busy_timeout(Duration::from_secs(3))?;
        let writer = blocker.transaction_with_behavior(TransactionBehavior::Immediate)?;

        // Launch Alpha's renewal on a background thread while the writer is held.
        let alpha_tok = alpha.clone();
        let path_for_worker = db_path.clone();
        let clock_for_worker = clock.clone();
        let gate_for_worker = gate.clone();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || -> Result<()> {
            let mut conn = Connection::open(&path_for_worker)?;
            conn.busy_timeout(Duration::from_secs(3))?;
            started_tx.send(()).unwrap();
            let (_, _, g) = accounts::heartbeat_with_gate(
                &mut conn,
                Some(&alpha_tok),
                "web",
                Some(20),
                Some(false),
                None,
                |_| {
                    let g = gate_for_worker.lock().unwrap();
                    let now_ms = clock_for_worker.load(Ordering::Acquire);
                    Ok((g, now_ms, 300, None))
                },
            )?;
            drop(g);
            Ok(())
        });
        started_rx.recv()?;
        // Give the worker time to block inside BEGIN IMMEDIATE; verify gate is
        // NOT held while it waits on SQLite.
        std::thread::sleep(Duration::from_millis(80));
        assert!(
            gate.try_lock().is_ok(),
            "presence_gate must not be held while waiting for SQLite writer"
        );

        // Advance clock past Alpha's expiry (Bravo is still unexpired), then
        // release the SQLite writer.
        clock.store(CLOCK_BASE_MS + LEASE_MS + 500, Ordering::Release);
        writer.rollback()?;
        worker.join().expect("renewal thread")?;

        let post_now = clock.load(Ordering::Acquire);
        let events = announcer.reconcile_all(&all_voice_members_at(&db, post_now)?, &no_mics);
        assert_eq!(
            events,
            vec![(20, vec![11, 10])],
            "renewal delayed past expiry must start a new session at the end"
        );
        assert_eq!(member_voice_ticket_at(&db, 10, 20, post_now)?, Some(300));

        // Reverse invariant: Bravo renews BEFORE Bravo's expiry (at t0 + 10_000 + LEASE_MS - 500)
        // and commits; a reconcile tick running AFTER Bravo's old expiry must see
        // the committed renewal and emit nothing.
        let bravo_old_expiry = CLOCK_BASE_MS + 10_000 + LEASE_MS;
        clock.store(bravo_old_expiry - 500, Ordering::Release);
        let (_, _, g) = accounts::heartbeat_with_gate(
            &mut db,
            Some(&bravo),
            "web",
            Some(20),
            Some(false),
            None,
            |_| Ok((gate.lock().unwrap(), clock.load(Ordering::Acquire), 400, None)),
        )?;
        drop(g);
        let tick_after_old_expiry = bravo_old_expiry + 1_000;
        let events =
            announcer.reconcile_all(&all_voice_members_at(&db, tick_after_old_expiry)?, &no_mics);
        assert!(
            events.is_empty(),
            "reconcile tick must not announce expiry for an already-committed renewal: {events:?}"
        );
        assert_eq!(announcer.projection(20), vec![11, 10]);
        Ok(())
    }

    /// Deterministic PRNG property test: interleaves random joins, heartbeats,
    /// multi-client leases, takeovers, mic on/off, leaves, clock-driven
    /// expiries (including unrelated heartbeats and sweeps), silent
    /// expire-then-renew, and mic<->lease handoffs in both directions, with
    /// **sparse reconciliation** (reconciling only at random points rather than
    /// after every step).
    ///
    /// Independent oracle: assigns a strictly increasing sequence whenever a
    /// member transitions from absent (neither unexpired DB lease nor live mic)
    /// to present in a room, and resets it if and only if at some instant the
    /// member had NO present source in that room. Asserts at every reconcile
    /// point:
    /// (a) reconciled order matches the oracle, replayed events equal the
    ///     projection, and the member set equals active DB leases ∪ live mics;
    /// (b) no duplicate (no-change) events;
    /// (c) members who stayed continuously present since the previous reconcile
    ///     point keep their exact relative order.
    #[test]
    fn property_random_interleavings_preserve_events_and_order() -> Result<()> {
        struct Rng(u64);
        impl Rng {
            fn next(&mut self) -> u64 {
                self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
                let mut z = self.0;
                z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
                z ^ (z >> 31)
            }
            fn range(&mut self, upper: usize) -> usize {
                (self.next() as usize) % upper
            }
        }

        let rooms = [20i64, 21];
        let members = [10i64, 11, 12, 13];
        let clients = ["web", "desktop"];

        for seed in 0..48u64 {
            let mut rng = Rng(seed.wrapping_add(1));
            let (mut db, tokens) = setup_presence_db(
                &[
                    (10, "A", "a"),
                    (11, "B", "b"),
                    (12, "C", "c"),
                    (13, "D", "d"),
                ],
                &[(20, "Lounge"), (21, "Side")],
            )?;

            let mut announcer = RoomAnnouncer::default();
            let mut live_mics: BTreeMap<i64, BTreeMap<i64, i64>> = BTreeMap::new();
            let mut replayed: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
            let mut oracle: BTreeMap<i64, BTreeMap<i64, u64>> = BTreeMap::new();
            let mut oracle_seq = 0u64;
            let mut dropped_since_reconcile: BTreeMap<i64, BTreeSet<i64>> = BTreeMap::new();
            let mut now_ms = CLOCK_BASE_MS;
            let mut join_us = CLOCK_BASE_MS * 1_000;
            let mut next_join = || {
                join_us += 1;
                join_us
            };

            let mut sync_oracle = |db: &Connection,
                                   now_ms: i64,
                                   live_mics: &BTreeMap<i64, BTreeMap<i64, i64>>,
                                   oracle: &mut BTreeMap<i64, BTreeMap<i64, u64>>,
                                   dropped: &mut BTreeMap<i64, BTreeSet<i64>>|
             -> Result<()> {
                let listed = all_voice_members_at(db, now_ms)?;
                for room in rooms {
                    let mut present: BTreeSet<i64> = listed
                        .get(&room)
                        .into_iter()
                        .flatten()
                        .map(|&(m, _)| m)
                        .collect();
                    if let Some(mics) = live_mics.get(&room) {
                        present.extend(mics.keys().copied());
                    }
                    if present.is_empty() {
                        if let Some(prev) = oracle.remove(&room) {
                            dropped.entry(room).or_default().extend(prev.keys().copied());
                        }
                    } else {
                        let starts = oracle.entry(room).or_default();
                        starts.retain(|m, _| {
                            if present.contains(m) {
                                true
                            } else {
                                dropped.entry(room).or_default().insert(*m);
                                false
                            }
                        });
                        for m in present {
                            starts.entry(m).or_insert_with(|| {
                                oracle_seq += 1;
                                oracle_seq
                            });
                        }
                    }
                }
                Ok(())
            };

            let refresh_others = |db: &mut Connection,
                                  victim: i64,
                                  now_ms: i64,
                                  live_mics: &BTreeMap<i64, BTreeMap<i64, i64>>,
                                  next_join: &mut dyn FnMut() -> i64|
             -> Result<()> {
                let active_others: Vec<(usize, String, Option<i64>)> = {
                    let mut q = db.prepare(
                        "SELECT s.member_id, p.client_id, p.voice_channel
                         FROM workspace_presence p JOIN sessions s USING(token_hash)
                         WHERE s.member_id != ?1 AND p.seen_at > ?2",
                    )?;
                    q.query_map(params![victim, cutoff_at(now_ms)], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Option<i64>>(2)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?
                    .into_iter()
                    .filter_map(|(mid, cid, ch)| {
                        members
                            .iter()
                            .position(|&id| id == mid)
                            .map(|idx| (idx, cid, ch))
                    })
                    .collect()
                };
                for (o_idx, cid, ch) in active_others {
                    let mid = members[o_idx];
                    let mic_start =
                        ch.and_then(|r| live_mics.get(&r).and_then(|m| m.get(&mid).copied()));
                    let tx = db.transaction()?;
                    heartbeat_at(
                        &tx,
                        mid,
                        &tokens[o_idx],
                        &cid,
                        ch,
                        None,
                        None,
                        now_ms,
                        next_join(),
                        mic_start,
                    )?;
                    tx.commit()?;
                }
                Ok(())
            };

            macro_rules! sync {
                () => {
                    sync_oracle(&db, now_ms, &live_mics, &mut oracle, &mut dropped_since_reconcile)?
                };
            }

            let total_steps = 300usize;
            for step in 0..total_steps {
                let op = rng.range(14);
                match op {
                    // Heartbeat (join, stay, move, or leave room), inheriting
                    // live mic start and evicting other devices' mics on takeover.
                    0..=2 => {
                        let m = rng.range(members.len());
                        let mid = members[m];
                        let c = clients[rng.range(clients.len())];
                        let ch = match rng.range(3) {
                            0 => None,
                            1 => Some(rooms[0]),
                            _ => Some(rooms[1]),
                        };
                        let takeover = match rng.range(3) {
                            0 => None,
                            1 => Some(false),
                            _ => Some(true),
                        };
                        let mic_start =
                            ch.and_then(|r| live_mics.get(&r).and_then(|ms| ms.get(&mid).copied()));
                        let reply = {
                            let tx = db.transaction()?;
                            let r = heartbeat_at(
                                &tx,
                                mid,
                                &tokens[m],
                                c,
                                ch,
                                takeover,
                                None,
                                now_ms,
                                next_join(),
                                mic_start,
                            )?;
                            tx.commit()?;
                            r
                        };
                        if reply["evicted_other"] == true {
                            for room in rooms {
                                if let Some(ms) = live_mics.get_mut(&room) {
                                    ms.remove(&mid);
                                    if ms.is_empty() {
                                        live_mics.remove(&room);
                                    }
                                }
                            }
                        }
                        sync!();
                    }
                    // Leave workspace
                    3 => {
                        let m = rng.range(members.len());
                        let c = clients[rng.range(clients.len())];
                        let tx = db.transaction()?;
                        leave(&tx, &tokens[m], c)?;
                        tx.commit()?;
                        sync!();
                    }
                    // Mic on (inherits earliest unexpired DB lease ticket or
                    // existing live mic start, mirroring Product::media).
                    4 => {
                        let m = members[rng.range(members.len())];
                        let r = rooms[rng.range(rooms.len())];
                        let existing_lease = member_voice_ticket_at(&db, m, r, now_ms)?;
                        let existing_mic = live_mics.get(&r).and_then(|ms| ms.get(&m).copied());
                        let joined = earliest_ticket(existing_lease, existing_mic)
                            .unwrap_or_else(&mut next_join);
                        live_mics.entry(r).or_default().insert(m, joined);
                        sync!();
                    }
                    // Mic off
                    5 => {
                        let m = members[rng.range(members.len())];
                        let r = rooms[rng.range(rooms.len())];
                        if let Some(mics) = live_mics.get_mut(&r) {
                            mics.remove(&m);
                            if mics.is_empty() {
                                live_mics.remove(&r);
                            }
                        }
                        sync!();
                    }
                    // Advance clock (often across expiry), then unrelated
                    // heartbeat before any tick (Sol repro 1 pattern).
                    6 => {
                        let delta = match rng.range(3) {
                            0 => 1_000 + (rng.next() % 5_000) as i64,
                            1 => 30_000 + (rng.next() % 30_000) as i64,
                            _ => LEASE_MS + (rng.next() % 5_000) as i64,
                        };
                        now_ms += delta;
                        sync!();
                        let m = rng.range(members.len());
                        let c = clients[rng.range(clients.len())];
                        let tx = db.transaction()?;
                        heartbeat_at(
                            &tx,
                            members[m],
                            &tokens[m],
                            c,
                            None,
                            Some(false),
                            None,
                            now_ms,
                            next_join(),
                            None,
                        )?;
                        tx.commit()?;
                        sync!();
                    }
                    // Advance clock and sweep expired rows.
                    7 => {
                        let delta = match rng.range(2) {
                            0 => 20_000 + (rng.next() % 40_000) as i64,
                            _ => LEASE_MS + (rng.next() % 5_000) as i64,
                        };
                        now_ms += delta;
                        sync!();
                        sweep_at(&mut db, now_ms)?;
                        sync!();
                    }
                    // Advance clock.
                    8 => {
                        let delta = match rng.range(3) {
                            0 => 1_000,
                            1 => 45_000,
                            _ => LEASE_MS + 1,
                        };
                        now_ms += delta;
                        sync!();
                    }
                    // Silent expire-then-renew (no mic): victim's lease expires
                    // while others stay fresh, then victim renews.
                    9 => {
                        let before = all_voice_members_at(&db, now_ms)?;
                        let mut candidates: Vec<(i64, usize)> = Vec::new();
                        for (&room, roster) in &before {
                            for &(member_id, _) in roster {
                                let has_mic = live_mics
                                    .get(&room)
                                    .is_some_and(|m| m.contains_key(&member_id));
                                if !has_mic
                                    && let Some(idx) = members.iter().position(|&id| id == member_id)
                                {
                                    candidates.push((room, idx));
                                }
                            }
                        }
                        if !candidates.is_empty() {
                            let (room, m_idx) = candidates[rng.range(candidates.len())];
                            let victim = members[m_idx];
                            now_ms += LEASE_MS / 2;
                            sync!();
                            refresh_others(&mut db, victim, now_ms, &live_mics, &mut next_join)?;
                            sync!();
                            now_ms += LEASE_MS / 2 + 1;
                            sync!();
                            let c = clients[rng.range(clients.len())];
                            let tx = db.transaction()?;
                            heartbeat_at(
                                &tx,
                                victim,
                                &tokens[m_idx],
                                c,
                                Some(room),
                                Some(false),
                                None,
                                now_ms,
                                next_join(),
                                None,
                            )?;
                            tx.commit()?;
                            sync!();
                        }
                    }
                    // Mic-to-lease handoff (Sol round-10 blocking pattern):
                    // pick a member with a live mic in a room; optionally
                    // expire their lease while keeping others fresh; renew
                    // their lease while the mic is live; then drop the mic.
                    10 => {
                        let mut candidates: Vec<(i64, usize)> = Vec::new();
                        for (&room, mics) in &live_mics {
                            for &member_id in mics.keys() {
                                if let Some(idx) = members.iter().position(|&id| id == member_id) {
                                    candidates.push((room, idx));
                                }
                            }
                        }
                        if !candidates.is_empty() {
                            let (room, m_idx) = candidates[rng.range(candidates.len())];
                            let member_id = members[m_idx];
                            if rng.range(2) == 0 {
                                // Expire member's lease while keeping others fresh.
                                now_ms += LEASE_MS / 2;
                                sync!();
                                refresh_others(
                                    &mut db,
                                    member_id,
                                    now_ms,
                                    &live_mics,
                                    &mut next_join,
                                )?;
                                sync!();
                                now_ms += LEASE_MS / 2 + 1;
                                sync!();
                            }
                            let c = clients[rng.range(clients.len())];
                            let mic_start =
                                live_mics.get(&room).and_then(|ms| ms.get(&member_id).copied());
                            let tx = db.transaction()?;
                            heartbeat_at(
                                &tx,
                                member_id,
                                &tokens[m_idx],
                                c,
                                Some(room),
                                None,
                                None,
                                now_ms,
                                next_join(),
                                mic_start,
                            )?;
                            tx.commit()?;
                            sync!();
                            // Drop the mic immediately after the lease committed.
                            if let Some(ms) = live_mics.get_mut(&room) {
                                ms.remove(&member_id);
                                if ms.is_empty() {
                                    live_mics.remove(&room);
                                }
                            }
                            sync!();
                        }
                    }
                    // Lease-to-mic handoff (reverse direction): pick a member
                    // with an unexpired lease in a room; register their mic
                    // (inheriting the lease ticket); then drop or expire their
                    // lease before any reconciliation runs.
                    11 => {
                        let before = all_voice_members_at(&db, now_ms)?;
                        let mut candidates: Vec<(i64, usize)> = Vec::new();
                        for (&room, roster) in &before {
                            for &(member_id, _) in roster {
                                if let Some(idx) = members.iter().position(|&id| id == member_id) {
                                    candidates.push((room, idx));
                                }
                            }
                        }
                        if !candidates.is_empty() {
                            let (room, m_idx) = candidates[rng.range(candidates.len())];
                            let member_id = members[m_idx];
                            let existing_lease =
                                member_voice_ticket_at(&db, member_id, room, now_ms)?;
                            let existing_mic =
                                live_mics.get(&room).and_then(|ms| ms.get(&member_id).copied());
                            let joined = earliest_ticket(existing_lease, existing_mic)
                                .unwrap_or_else(&mut next_join);
                            live_mics.entry(room).or_default().insert(member_id, joined);
                            sync!();
                            if rng.range(2) == 0 {
                                // Drop all of member's clients from DB.
                                for c in clients {
                                    let tx = db.transaction()?;
                                    leave(&tx, &tokens[m_idx], c)?;
                                    tx.commit()?;
                                }
                            } else {
                                // Expire member's lease while keeping others fresh.
                                now_ms += LEASE_MS / 2;
                                sync!();
                                refresh_others(
                                    &mut db,
                                    member_id,
                                    now_ms,
                                    &live_mics,
                                    &mut next_join,
                                )?;
                                sync!();
                                now_ms += LEASE_MS / 2 + 1;
                            }
                            sync!();
                        }
                    }
                    // Delayed-write renewal (clock-after-lock timing case):
                    // pick an active silent member whose renewal request is
                    // dispatched BEFORE their lease expires, advance the clock
                    // across expiry while waiting for the SQLite write lock
                    // (keeping other members fresh), and commit using the
                    // post-lock clock. Because the member had no present source
                    // once expiry passed, the renewal must start a new session
                    // at the end of the roster (never reusing the pre-lock
                    // clock or expired ticket).
                    12 => {
                        let before = all_voice_members_at(&db, now_ms)?;
                        let mut candidates: Vec<(i64, usize)> = Vec::new();
                        for (&room, roster) in &before {
                            for &(member_id, _) in roster {
                                let has_mic = live_mics
                                    .get(&room)
                                    .is_some_and(|m| m.contains_key(&member_id));
                                if !has_mic
                                    && let Some(idx) = members.iter().position(|&id| id == member_id)
                                {
                                    candidates.push((room, idx));
                                }
                            }
                        }
                        if !candidates.is_empty() {
                            let (room, m_idx) = candidates[rng.range(candidates.len())];
                            let victim = members[m_idx];
                            // Advance close to victim's expiry and refresh others
                            // so only victim's lease is about to lapse when the
                            // renewal request is queued.
                            now_ms += LEASE_MS / 2;
                            sync!();
                            refresh_others(&mut db, victim, now_ms, &live_mics, &mut next_join)?;
                            sync!();
                            let _request_arrived_at = now_ms;
                            // Write lock delay pushes commit past victim's expiry.
                            now_ms += LEASE_MS / 2 + 500;
                            sync!();
                            let c = clients[rng.range(clients.len())];
                            let tx = db.transaction()?;
                            // Must use post-lock `now_ms`, never `_request_arrived_at`.
                            heartbeat_at(
                                &tx,
                                victim,
                                &tokens[m_idx],
                                c,
                                Some(room),
                                Some(false),
                                None,
                                now_ms,
                                next_join(),
                                None,
                            )?;
                            tx.commit()?;
                            sync!();
                        }
                    }
                    // No-op step at same timestamp.
                    _ => {}
                }

                // Sparse reconciliation: sample only on ~1/4 of steps (and
                // always on the final step) so arbitrary combinations of
                // overlaps, expiries and handoffs happen between scans.
                let should_reconcile = step + 1 == total_steps || rng.range(4) == 0;
                if !should_reconcile {
                    continue;
                }

                let listed = all_voice_members_at(&db, now_ms)?;
                let emitted = announcer.reconcile_all(&listed, &live_mics);

                for (room, new_proj) in emitted {
                    let prev_proj = replayed.get(&room).cloned().unwrap_or_default();
                    // (b) No duplicate (no-change) events.
                    assert_ne!(
                        new_proj, prev_proj,
                        "seed={seed} step={step} room={room}: duplicate event {new_proj:?}"
                    );
                    // (c) Members who stayed continuously present since the
                    // previous reconcile point keep their exact relative order.
                    let dropped = dropped_since_reconcile.get(&room);
                    let kept_before: Vec<i64> = prev_proj
                        .iter()
                        .copied()
                        .filter(|m| {
                            new_proj.contains(m) && !dropped.is_some_and(|set| set.contains(m))
                        })
                        .collect();
                    let kept_after: Vec<i64> = new_proj
                        .iter()
                        .copied()
                        .filter(|m| {
                            prev_proj.contains(m) && !dropped.is_some_and(|set| set.contains(m))
                        })
                        .collect();
                    assert_eq!(
                        kept_before, kept_after,
                        "seed={seed} step={step} room={room}: relative order changed {prev_proj:?} -> {new_proj:?}"
                    );
                    if new_proj.is_empty() {
                        replayed.remove(&room);
                    } else {
                        replayed.insert(room, new_proj);
                    }
                }
                dropped_since_reconcile.clear();

                // (a) Reconciled order matches the independent continuous-session
                // oracle, replay matches projection, and member set equals
                // active DB leases ∪ live mics.
                for room in rooms {
                    let actual = announcer.projection(room);
                    let mut oracle_entries: Vec<(i64, u64)> = oracle
                        .get(&room)
                        .map(|starts| starts.iter().map(|(&m, &s)| (m, s)).collect())
                        .unwrap_or_default();
                    oracle_entries.sort_by_key(|&(m, seq)| (seq, m));
                    let expected_order: Vec<i64> =
                        oracle_entries.into_iter().map(|(m, _)| m).collect();
                    assert_eq!(
                        actual, expected_order,
                        "seed={seed} step={step} room={room}: projection diverged from continuous-session oracle"
                    );
                    let replay = replayed.get(&room).cloned().unwrap_or_default();
                    assert_eq!(
                        replay, actual,
                        "seed={seed} step={step} room={room}: replay diverged from projection"
                    );
                    let mut expected_set: BTreeSet<i64> = listed
                        .get(&room)
                        .into_iter()
                        .flatten()
                        .map(|&(m, _)| m)
                        .collect();
                    if let Some(mics) = live_mics.get(&room) {
                        expected_set.extend(mics.keys().copied());
                    }
                    let actual_set: BTreeSet<i64> = actual.iter().copied().collect();
                    assert_eq!(
                        actual_set, expected_set,
                        "seed={seed} step={step} room={room}: member set mismatch"
                    );
                    assert_eq!(
                        actual.len(),
                        actual_set.len(),
                        "seed={seed} step={step} room={room}: duplicate members in projection"
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn older_workspace_presence_without_join_ticket_is_refused() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE workspace_presence(
                token_hash BLOB NOT NULL, client_id TEXT NOT NULL, seen_at INTEGER NOT NULL,
                voice_channel INTEGER, PRIMARY KEY(token_hash, client_id)
            ) WITHOUT ROWID;
            INSERT INTO workspace_presence VALUES (x'00','web',1,NULL);",
        )?;
        let err = accounts::schema(&db).expect_err("pre-rc.5 workspace_presence must be refused");
        assert!(err.to_string().contains("pre-rc.5"), "{err:#}");
        // Transaction rolled back: no new tables created and existing row untouched.
        let tables: i64 = db.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(tables, 1);
        let rows: i64 = db.query_row("SELECT count(*) FROM workspace_presence", [], |r| r.get(0))?;
        assert_eq!(rows, 1);
        Ok(())
    }

    #[test]
    fn single_room_lookup_uses_index_seek() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        accounts::schema(&db)?;
        {
            let tx = db.transaction()?;
            {
                let mut ins_ch = tx.prepare(
                    "INSERT INTO channels(id,name,kind,private) VALUES (?1,?2,'voice',0)",
                )?;
                let mut ins_m = tx.prepare(
                    "INSERT INTO members(id,display_name,rank,joined_at) VALUES (?1,?2,'member',0)",
                )?;
                let mut ins_s = tx.prepare("INSERT INTO sessions VALUES (?1,?2,0)")?;
                let mut ins_p = tx.prepare(
                    "INSERT INTO workspace_presence(token_hash,client_id,seen_at,voice_channel,voice_join_seq)
                     VALUES (?1,'web',?2,?3,?4)",
                )?;
                for i in 100i64..600 {
                    ins_ch.execute(params![i, format!("room-{i}")])?;
                    ins_m.execute(params![i, format!("m-{i}")])?;
                    let tok = hash(SESSION, &format!("tok-{i:044}"));
                    ins_s.execute(params![tok, i])?;
                    ins_p.execute(params![tok, CLOCK_BASE_MS, i, i])?;
                }
            }
            tx.commit()?;
        }
        db.execute_batch("ANALYZE")?;

        let plan: Vec<String> = {
            let mut q = db.prepare(&format!("EXPLAIN QUERY PLAN {SINGLE_ROOM_SQL}"))?;
            q.query_map(params![250i64, cutoff_at(CLOCK_BASE_MS)], |r| r.get(3))?
                .collect::<rusqlite::Result<_>>()?
        };
        assert!(
            plan.iter().all(|line| !line.starts_with("SCAN ")),
            "single-room lookup must not scan any table/index: {plan:#?}"
        );
        assert!(
            plan.iter().any(|line| line.contains("SEARCH p USING COVERING INDEX workspace_presence_channel_seen (voice_channel=? AND seen_at>?)")),
            "expected covering index seek on workspace_presence_channel_seen: {plan:#?}"
        );
        // WP14 item 20: one room's streaming leases seek that room only.
        let lease_plan: Vec<String> = {
            let mut q = db.prepare(&format!("EXPLAIN QUERY PLAN {ROOM_LEASES_SQL}"))?;
            q.query_map(params![250i64, cutoff_at(CLOCK_BASE_MS)], |r| r.get(3))?
                .collect::<rusqlite::Result<_>>()?
        };
        assert!(
            lease_plan
                .iter()
                .any(|line| line.contains("SEARCH p USING") && line.contains("(voice_channel=? AND seen_at>?)")),
            "one room's leases must seek the channel index: {lease_plan:#?}"
        );
        assert!(
            lease_plan.iter().all(|line| !line.starts_with("SCAN p")),
            "one room's leases must not scan every lease: {lease_plan:#?}"
        );
        let rooms = voice_leases_at(&db, Some(250), CLOCK_BASE_MS)?;
        assert_eq!(rooms.iter().map(|r| r.0).collect::<Vec<_>>(), vec![250]);
        assert_eq!(voice_leases_at(&db, None, CLOCK_BASE_MS)?.len(), 500);

        let max_plan: Vec<String> = {
            let mut q = db.prepare(
                "EXPLAIN QUERY PLAN SELECT max(voice_join_seq) FROM workspace_presence WHERE voice_join_seq IS NOT NULL",
            )?;
            q.query_map([], |r| r.get(3))?
                .collect::<rusqlite::Result<_>>()?
        };
        assert!(
            max_plan
                .iter()
                .any(|line| line.contains("SEARCH workspace_presence USING COVERING INDEX workspace_presence_join_seq")),
            "expected O(log N) max ticket seek via workspace_presence_join_seq: {max_plan:#?}"
        );
        Ok(())
    }

    #[test]
    #[ignore = "10,000-room presence reconciliation benchmark; run with -- --ignored --nocapture"]
    fn benchmark_10k_occupied_rooms_single_tick() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        accounts::schema(&db)?;
        let n = 10_000i64;
        let now_ms = CLOCK_BASE_MS;
        {
            let tx = db.transaction()?;
            {
                let mut ins_ch = tx.prepare(
                    "INSERT INTO channels(id,name,kind,private) VALUES (?1,?2,'voice',0)",
                )?;
                let mut ins_m = tx.prepare(
                    "INSERT INTO members(id,display_name,rank,joined_at) VALUES (?1,?2,'member',0)",
                )?;
                let mut ins_s = tx.prepare("INSERT INTO sessions VALUES (?1,?2,0)")?;
                let mut ins_p = tx.prepare(
                    "INSERT INTO workspace_presence(token_hash,client_id,seen_at,voice_channel,voice_join_seq)
                     VALUES (?1,'web',?2,?3,?4)",
                )?;
                for i in 100..(100 + n) {
                    ins_ch.execute(params![i, format!("room-{i}")])?;
                    ins_m.execute(params![i, format!("m-{i}")])?;
                    let tok = hash(SESSION, &format!("tok-{i:044}"));
                    ins_s.execute(params![tok, i])?;
                    ins_p.execute(params![tok, now_ms, i, i])?;
                }
            }
            tx.commit()?;
        }

        let t_single = Instant::now();
        let single = voice_members_at(&db, 5_100, now_ms)?;
        let single_elapsed = t_single.elapsed();
        assert_eq!(single, vec![(5_100, Some(5_100))]);

        let t_db = Instant::now();
        let listed = all_voice_members_at(&db, now_ms)?;
        let db_elapsed = t_db.elapsed();
        assert_eq!(listed.len(), n as usize);

        let mut announcer = RoomAnnouncer::default();
        let mut live_mics: BTreeMap<i64, BTreeMap<i64, i64>> = BTreeMap::new();
        for i in 100..(100 + n) {
            live_mics.entry(i).or_default().insert(i, i);
        }
        // Warm initial populate, then time one steady-state tick.
        let initial = announcer.reconcile_all(&listed, &live_mics);
        assert_eq!(initial.len(), n as usize);

        let t_tick = Instant::now();
        let listed_tick = all_voice_members_at(&db, now_ms)?;
        let changed = announcer.reconcile_all(&listed_tick, &live_mics);
        let tick_elapsed = t_tick.elapsed();
        assert!(changed.is_empty());

        eprintln!(
            "10,000 occupied rooms: single_room_seek={single_elapsed:?}, all_rooms_db={db_elapsed:?}, steady_tick(db+reconcile)={tick_elapsed:?}"
        );
        Ok(())
    }

    #[test]
    fn renewal_after_moderator_move_reports_voice_moved_to_without_clearing_lease() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        accounts::schema(&db)?;
        db.execute_batch(
            "INSERT INTO members(id,display_name,rank,joined_at) VALUES (10,'Owner','owner',0),(11,'Viewer','member',0);
             INSERT INTO channels(id,name,kind,private) VALUES (20,'Studio','voice',0);",
        )?;
        let owner = "o".repeat(48);
        let viewer = "v".repeat(48);
        db.execute("INSERT INTO sessions VALUES (?1,10,0)", [hash(SESSION, &owner)])?;
        db.execute("INSERT INTO sessions VALUES (?1,11,0)", [hash(SESSION, &viewer)])?;

        // Viewer claims GENERAL_VOICE (2) with a voice_id.
        let claim = accounts::execute(
            &mut db,
            Some(&viewer),
            accounts::Command::OnlineMembers {
                client_id: "tab-1".into(),
                voice_channel: Some(accounts::GENERAL_VOICE),
                takeover: Some(false),
                voice: Some(accounts::VoiceUpdate {
                    mode: "mic".into(),
                    connecting: false,
                    transfer_from: None,
                    renew: None,
                }),
            },
        )?;
        let vid = claim["voice_id"].as_str().expect("voice_id").to_string();

        // Owner moves Viewer from GENERAL_VOICE (2) to Studio (20).
        let moved = accounts::execute(
            &mut db,
            Some(&owner),
            accounts::Command::MoveVoiceMember {
                member_id: 11,
                channel_id: 20,
            },
        )?;
        assert_eq!(moved["moved"], true);

        // Stale renewal for GENERAL_VOICE (2) returns superseded + voice_moved_to: 20
        // and leaves the moved lease in room 20 intact.
        let stale_renew = accounts::execute(
            &mut db,
            Some(&viewer),
            accounts::Command::OnlineMembers {
                client_id: "tab-1".into(),
                voice_channel: Some(accounts::GENERAL_VOICE),
                takeover: Some(false),
                voice: Some(accounts::VoiceUpdate {
                    mode: "mic".into(),
                    connecting: false,
                    transfer_from: None,
                    renew: Some(vid.clone()),
                }),
            },
        )?;
        assert_eq!(stale_renew["superseded"], true);
        assert_eq!(stale_renew["voice_moved_to"], 20);
        assert_eq!(order(&db, 20)?, vec![11]);

        // After another client takes over, the old client's renewal reports
        // voice_moved_to: null (it is voice_elsewhere instead).
        let takeover = accounts::execute(
            &mut db,
            Some(&viewer),
            accounts::Command::OnlineMembers {
                client_id: "tab-2".into(),
                voice_channel: Some(20),
                takeover: Some(false),
                voice: Some(accounts::VoiceUpdate {
                    mode: "mic".into(),
                    connecting: false,
                    transfer_from: Some(vid.clone()),
                    renew: None,
                }),
            },
        )?;
        assert_eq!(takeover["superseded"], false);

        let evicted_renew = accounts::execute(
            &mut db,
            Some(&viewer),
            accounts::Command::OnlineMembers {
                client_id: "tab-1".into(),
                voice_channel: Some(accounts::GENERAL_VOICE),
                takeover: Some(false),
                voice: Some(accounts::VoiceUpdate {
                    mode: "mic".into(),
                    connecting: false,
                    transfer_from: None,
                    renew: Some(vid),
                }),
            },
        )?;
        assert_eq!(evicted_renew["superseded"], true);
        assert!(evicted_renew["voice_moved_to"].is_null());
        assert_eq!(evicted_renew["voice_elsewhere"]["channel_id"], 20);
        Ok(())
    }
}
