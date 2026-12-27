//! Room previews (UX work package 7, Host contract v3 in
//! `docs/ux-hillclimb/IMPLEMENTATION.md`): occupancy ids, mute and speaking
//! before joining, consented stream stills, viewer counts, the preview
//! cursor on `events wait` and the durable room activity rows.
//!
//! Enabled by default unless `NOISE_VOICE_PREVIEW=0` ([`ENV`]); when turned
//! off the host builds no [`State`] and answers every request as before.
//!
//! **Locks.** `State::inner` sits after `Product::live`, `presence` and
//! `soundboard.active` in the host's global lock order and before
//! `events.ring`: it is taken last, never held across `.await` or a
//! database call, and readers are woken after it is released. A reply that
//! shows live-media content (presence, stills) and the revisions that
//! change with it (viewers) take `live` and then `inner`, so a revision is
//! always stamped in the same snapshot as the media it describes.
//! `State::levels` is a leaf of its own (taken by the browser gateway once
//! per audio packet and by the speaking tick, never with another lock held).
//!
//! **Revisions.** Every room's `preview_rev`, every occupancy id and every
//! preview cursor value come from one allocator. A value is issued only
//! below the high-water mark already committed in `voice_preview_counter`
//! and never above 2^53 − 1, so all three stay unique and monotonic across
//! restarts and wall-clock jumps. The mark is raised in the background at
//! half use. If the allocator runs dry first, changes that cannot be refused
//! (a member leaving, a stream ending) mark their room and every preview
//! reply is refused with `server_busy` until a refill gives those rooms a
//! revision; requests that would need a value are refused the same way.
//!
//! **Time.** Captured-at stamps and activity rows use the host's UTC clock;
//! still expiry, the upload interval and stream durations use a monotonic
//! clock, so a wall-clock adjustment changes none of them.
//!
//! **Rows.** Activity rows queue in order. Requests that acknowledge a
//! transition (heartbeat, leave) write the queue on their own writer job
//! before they reply; a background writer writes the rest, retrying until it
//! succeeds; a clean stop writes what is left, ends live streams at the stop
//! and closes every open span before SQLite commits are locked out.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    hash::{Hash, Hasher},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow};
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::{Connection as Db, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    DB_BUSY_WAIT, Live, Product, ServerEvent, access, forbidden, invalid_request as invalid,
    log_failure,
};
use crate::{
    accounts::{self, workspace_presence::LEASE_MS},
    history,
};

/// Room previews toggle. On by default; only the exact value `"0"` turns room
/// previews off (unset, empty, `"1"`, or any other value keeps them on).
pub const ENV: &str = "NOISE_VOICE_PREVIEW";

/// Still limits (contract v3, C4).
const STILL_WIDTH: u16 = 320;
const STILL_HEIGHT: u16 = 180;
const STILL_BYTES: usize = 49_152;
const STILL_ENCODED: usize = 65_536;
/// A stored frame's bytes are evicted this long after the host stamped it.
pub(super) const STILL_LIFE_MS: i64 = 40_000;
/// One accepted upload per publication per this interval.
pub(super) const STILL_UPLOAD_MS: i64 = 10_000;
/// Occupants and eligible root publications a presence reply lists.
const MAX_OCCUPANTS: usize = 128;
const MAX_STILLS: usize = 4;
/// A publication title, in characters.
pub(super) const TITLE_CHARS: usize = 128;
/// Preview invalidations kept for replay.
const LOG_KEEP: usize = 1024;
/// RFC 6464 level at or above which a packet is loud (dBov).
const SPEAK_LEVEL: i8 = -50;
/// Loud packets among the last five that start speech (about 100 ms).
const SPEAK_LOUD: u32 = 2;
const SPEAK_HANGOVER: Duration = Duration::from_millis(400);
/// A microphone that sent a level this recently has a known speaking state.
const LEVEL_KNOWN: Duration = Duration::from_secs(2);
const LEVEL_FORGET: Duration = Duration::from_secs(5);
/// At most two speech invalidations per room per second.
const SPEAK_COALESCE: Duration = Duration::from_millis(500);
pub(super) const SPEAK_TICK: Duration = Duration::from_millis(100);
pub(super) const STILL_SWEEP: Duration = Duration::from_secs(1);
/// Allocator block persisted ahead of use.
const REV_BLOCK: u64 = 1 << 20;
/// The largest value the allocator issues: JavaScript's `Number.MAX_SAFE_INTEGER`.
pub(super) const MAX_SAFE: u64 = (1 << 53) - 1;
/// Activity rows waiting for the database. Past this (the database has
/// refused writes for a long time) new rows are dropped and logged.
const ROW_QUEUE: usize = 1 << 16;
const ROW_RETRY_MAX: Duration = Duration::from_secs(5);
/// How long a clean stop may wait for the writer to write the last rows.
pub(super) const STOP_WAIT: Duration = Duration::from_secs(2);

/// A clock in milliseconds.
pub(crate) type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;
/// Host test hook: called at a named point of a preview operation, it may
/// block to hold the operation there; `false` fails the step where the point
/// allows it (`refill`: the allocator's reservation write).
pub(crate) type Pause = Arc<dyn Fn(&'static str) -> bool + Send + Sync>;

/// `voice_preview` area operations.
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Command {
    Stills {
        channel: i64,
        /// Local previews already have the capture. Older callers may
        /// still request the complete set of consented room thumbnails.
        #[serde(default)]
        exclude_self: bool,
    },
    PutStill {
        channel: i64,
        /// Any integer: a track or generation that is not the caller's own
        /// live root publication is `forbidden`, whatever its value.
        track: serde_json::Number,
        generation: serde_json::Number,
        #[serde(default)]
        source: u64,
        jpeg: String,
        /// A client's own capture time is accepted and ignored: the host
        /// stamps `captured_at` itself.
        #[serde(default, rename = "captured_at")]
        _client_time: Option<serde::de::IgnoredAny>,
    },
    StillSource {
        channel: i64,
        track: serde_json::Number,
        generation: serde_json::Number,
        source: u64,
    },
    SetPreviews {
        channel: i64,
        enabled: bool,
    },
    SetMuted {
        channel: i64,
        muted: bool,
        occupancy: u64,
        client_id: String,
    },
}

/// HTTP 429 `rate_limited` for a still upload, with the time left.
#[derive(Debug)]
pub(crate) struct RateLimited {
    pub(crate) retry_after_ms: u64,
}

impl std::fmt::Display for RateLimited {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("rate_limited")
    }
}

impl std::error::Error for RateLimited {}

fn still_rate_limit(now: i64, last: i64) -> anyhow::Error {
    RateLimited {
        retry_after_ms: (STILL_UPLOAD_MS - (now - last)).max(1) as u64,
    }.into()
}

/// The rooms whose chat gained rows, each with its change cursor as just
/// committed (WP6 `chat` events carry it). Runs on the writer, right after
/// the rows' commits.
fn with_change_seqs(db: &mut Db, rooms: Vec<i64>) -> Result<Vec<(i64, i64)>> {
    rooms
        .into_iter()
        .map(|room| Ok((room, history::channel_change_seq(db, room)?)))
        .collect()
}

/// The allocator has no reserved value for the change (`server_busy`).
fn busy() -> anyhow::Error {
    anyhow!("server busy")
}

/// A JSON integer as `u64`; `None` for a negative one, an error for any
/// other number.
fn integer(n: &serde_json::Number) -> Result<Option<u64>> {
    if n.is_f64() {
        return Err(invalid());
    }
    Ok(n.as_u64())
}

// ---------- Complete JPEG (C4) ----------

/// The frame size of one complete baseline (SOF0) or progressive (SOF2)
/// JPEG, or `None`: SOI first; exactly one frame header, before the first
/// scan; at least one SOS, each followed by at least one byte of
/// entropy-coded data before the next marker (a stuffed FF00 is data; fill
/// bytes and RSTn markers are not); EOI as the last marker with nothing
/// after it. A structural walk, not a decoder; the same rule as `jpegSize`
/// in `src/browser/voice-preview.mjs`.
pub(crate) fn jpeg_size(b: &[u8]) -> Option<(u16, u16)> {
    let n = b.len();
    if n < 4 || b[0] != 0xff || b[1] != 0xd8 {
        return None;
    }
    let mut i = 2;
    let mut size: Option<(u16, u16)> = None;
    let mut scans = 0u32;
    while i < n {
        if b[i] != 0xff {
            return None;
        }
        while i + 1 < n && b[i + 1] == 0xff {
            i += 1;
        }
        if i + 1 >= n {
            return None;
        }
        let marker = b[i + 1];
        if marker == 0xd9 {
            return (i + 2 == n && scans > 0).then_some(size).flatten();
        }
        if marker == 0x01 {
            i += 2;
            continue;
        }
        if marker == 0xd8 || marker == 0x00 || (0xd0..=0xd7).contains(&marker) {
            return None;
        }
        if i + 4 > n {
            return None;
        }
        let length = usize::from(u16::from_be_bytes([b[i + 2], b[i + 3]]));
        if length < 2 || i + 2 + length > n {
            return None;
        }
        if (0xc0..=0xcf).contains(&marker) && ![0xc4, 0xc8, 0xcc].contains(&marker) {
            if size.is_some() || (marker != 0xc0 && marker != 0xc2) || length < 8 {
                return None;
            }
            let height = u16::from_be_bytes([b[i + 5], b[i + 6]]);
            let width = u16::from_be_bytes([b[i + 7], b[i + 8]]);
            if width == 0 || height == 0 {
                return None;
            }
            size = Some((width, height));
        }
        i += 2 + length;
        if marker != 0xda {
            continue;
        }
        size?;
        scans += 1;
        let mut data = 0usize;
        while i < n {
            if b[i] != 0xff {
                data += 1;
                i += 1;
                continue;
            }
            if i + 1 >= n {
                break;
            }
            match b[i + 1] {
                0x00 => {
                    data += 1;
                    i += 2;
                }
                0xd0..=0xd7 => i += 2,
                0xff => i += 1,
                _ => break,
            }
        }
        if data == 0 {
            return None;
        }
    }
    None
}

/// The decoded bytes of a still within the contract's limits, or `None`.
pub(crate) fn valid_still(jpeg: &str) -> Option<Vec<u8>> {
    if jpeg.is_empty()
        || jpeg.len() > STILL_ENCODED
        || !jpeg.len().is_multiple_of(4)
        || !jpeg
            .trim_end_matches('=')
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'+' || c == b'/')
        || jpeg.len() - jpeg.trim_end_matches('=').len() > 2
    {
        return None;
    }
    let bytes = STANDARD.decode(jpeg).ok()?;
    if bytes.len() > STILL_BYTES {
        return None;
    }
    let (width, height) = jpeg_size(&bytes)?;
    (width <= STILL_WIDTH && height <= STILL_HEIGHT).then_some(bytes)
}

// ---------- State ----------

/// A root video publication: (room, publisher, track, generation).
pub(super) type PubKey = (i64, i64, u8, u64);

struct Still {
    jpeg: String,
    bytes: usize,
    /// Host UTC time (the wire's `captured_at`).
    captured_at: i64,
    /// Monotonic time (expiry).
    captured_mono: i64,
}

struct Occupancy {
    id: u64,
    /// The client that joined; `None` for a member seen in the room without
    /// an observed join (a microphone without a heartbeat), which no client
    /// can write for until one adopts it.
    client: Option<String>,
    /// Unknown until the owning client reports it.
    muted: Option<bool>,
    /// The session of the owning client's last lease renewal (streaming
    /// decoder reports and the allocator's assumed viewers).
    session: Option<crate::bandwidth::Viewer>,
    /// The workspace lease (`workspace_presence` token hash) of that
    /// renewal (streaming v1): the occupancy ends when the lease row does,
    /// e.g. when that session signs out.
    lease_hash: Option<Vec<u8>>,
    /// Streaming v1: this lease's decoder report, (codec, state) pairs.
    /// It lives and ends with the occupancy.
    decoders: Option<Vec<(&'static str, &'static str)>>,
    /// The owning client's last lease renewal (presence clock): the
    /// occupancy ends when that lease lapses.
    lease_seen: Option<i64>,
    /// Microphone peers carrying it: it ends when one of them closes.
    mics: BTreeSet<usize>,
    /// When it began: only audio levels from a microphone window opened
    /// after this count for its speaking state.
    since: Instant,
}

#[derive(Default)]
struct RoomPreview {
    rev: u64,
    /// Hash of the room-wide presence content last answered.
    shape: Option<u64>,
    /// Published speaking state per occupancy id (occupants with a known
    /// audio level).
    speaking: BTreeMap<u64, bool>,
    last_speech_emit: Option<Instant>,
    /// Published viewer counts per root publication.
    viewers: BTreeMap<(i64, u8, u64), usize>,
    /// Published copies per root publication (streaming v1).
    copies: BTreeMap<(i64, u8, u64), usize>,
}

/// The source floor lasts exactly as long as this root video publication.
struct Publication {
    started_at_ms: i64,
    started_mono: i64,
    source: u64,
    /// At most one extra immediate upload per normal upload interval.
    last_source_reset: Option<i64>,
}

struct Allocator {
    next: u64,
    /// Every value below this is reserved in the database; at most
    /// [`MAX_SAFE`].
    limit: u64,
    block: u64,
    refilling: bool,
    /// Reserved values held for joins in progress ([`JoinHold`]): no other
    /// change may take them. `next + held <= limit`.
    held: u64,
    /// Closed by a clean stop ([`Allocator::close`]): the limit never rises
    /// again, so nothing is issued at or above the mark the stop persists.
    closed: bool,
}

impl Allocator {
    /// The next reserved value not held for a join, or `None` when the
    /// reservation is used up.
    fn issue(&mut self) -> Option<u64> {
        if self.next.saturating_add(self.held) >= self.limit {
            return None;
        }
        let value = self.next;
        self.next += 1;
        Some(value)
    }

    /// Hold one reserved value for a join; `false` when none is left.
    fn hold(&mut self) -> bool {
        if self.next.saturating_add(self.held) >= self.limit {
            return false;
        }
        self.held += 1;
        true
    }

    /// The next reserved value, taken from a hold.
    fn issue_held(&mut self) -> u64 {
        debug_assert!(self.held > 0 && self.next < self.limit);
        self.held -= 1;
        let value = self.next;
        self.next += 1;
        value
    }

    fn release(&mut self) {
        self.held = self.held.saturating_sub(1);
    }

    fn has(&self, values: u64) -> bool {
        self.limit.saturating_sub(self.next).saturating_sub(self.held) >= values
    }

    /// Close for a clean stop: nothing is issued from here on but values
    /// already held, and the limit (returned: the first value never issued,
    /// the next start's floor) never rises again.
    fn close(&mut self) -> u64 {
        self.limit = self.limit.min(self.next.saturating_add(self.held));
        self.block = 0;
        self.closed = true;
        self.limit
    }

    /// A refill's reservation up to `target` committed. A closed allocator
    /// keeps its limit: the stop may have lowered the persisted mark below
    /// `target` already (WP14 round 2).
    fn refilled(&mut self, target: u64) {
        if !self.closed {
            self.limit = self.limit.max(target);
        }
        self.refilling = false;
    }

    /// Whether a refill should start now (it then counts as started).
    fn refill_due(&mut self) -> bool {
        let due = !self.refilling
            && !self.closed
            && self.limit < MAX_SAFE
            && self
                .next
                .saturating_add(self.held)
                .saturating_add(self.block / 2)
                >= self.limit;
        if due {
            self.refilling = true;
        }
        due
    }
}

/// A durable room activity row to write (C6).
#[derive(Clone)]
pub(super) struct Row {
    room: i64,
    member: i64,
    occupancy: String,
    kind: &'static str,
    event: Value,
    started_at_ms: i64,
    at_ms: i64,
}

impl Row {
    fn live(key: PubKey, title: Option<&str>, now: i64) -> Self {
        let (room, member, track, generation) = key;
        let mut event =
            json!({"member_id": member, "room_id": room, "track": track, "generation": generation});
        if let Some(title) = title {
            event["title"] = title.into();
        }
        Self {
            room,
            member,
            occupancy: format!("{track}:{generation}"),
            kind: "live",
            event,
            started_at_ms: now,
            at_ms: now,
        }
    }

    /// The stream end, its duration measured on the monotonic clock.
    fn stream_end(key: PubKey, publication: &Publication, mono_now: i64) -> Self {
        let (room, member, track, generation) = key;
        let duration = (mono_now - publication.started_mono).max(0);
        let started = publication.started_at_ms;
        let ended = started + duration;
        Self {
            room,
            member,
            occupancy: format!("{track}:{generation}"),
            kind: "stream_end",
            event: json!({"member_id": member, "track": track, "generation": generation,
                "started_at_ms": started, "ended_at_ms": ended, "duration_ms": duration}),
            started_at_ms: started,
            at_ms: ended,
        }
    }

    fn job(&self) -> history::VoiceRow {
        history::VoiceRow {
            room_id: self.room,
            member_id: self.member,
            occupancy: self.occupancy.clone(),
            kind: self.kind,
            event: self.event.clone(),
            started_at_ms: self.started_at_ms,
            now_ms: self.at_ms,
        }
    }
}

struct Inner {
    alloc: Allocator,
    rooms: HashMap<i64, RoomPreview>,
    occupancies: HashMap<(i64, i64), Occupancy>,
    /// (member, room) pairs with previews enabled. Never more permissive
    /// than the database: a withdrawal lands here before it commits, a grant
    /// after it commits, both on the single writer.
    consent: HashSet<(i64, i64)>,
    stills: HashMap<PubKey, Still>,
    /// The last accepted upload per publication (monotonic time).
    uploads: HashMap<PubKey, i64>,
    publications: HashMap<PubKey, Publication>,
    log: VecDeque<(u64, i64)>,
    /// Cursors below this are older than the retained log.
    log_floor: u64,
    /// The newest preview cursor value issued.
    top: u64,
    /// Rooms whose change still awaits a value (the allocator ran dry).
    dirty: BTreeSet<i64>,
    /// Activity rows not yet written, in the order they happened.
    rows: VecDeque<Row>,
    rows_dropped: u64,
    /// Occupancies holding a decoder report (streaming v1).
    decoder_reports: usize,
}

impl Inner {
    /// The room's preview state (a new room starts at a fresh revision).
    fn room(&mut self, room: i64) -> &mut RoomPreview {
        if !self.rooms.contains_key(&room) {
            let rev = self.alloc.issue().unwrap_or_else(|| {
                self.dirty.insert(room);
                0
            });
            self.rooms.insert(
                room,
                RoomPreview {
                    rev,
                    ..RoomPreview::default()
                },
            );
        }
        self.rooms.get_mut(&room).expect("room inserted")
    }

    fn bump(&mut self, room: i64) {
        self.room(room);
        match self.alloc.issue() {
            Some(rev) => self.room(room).rev = rev,
            None => {
                self.dirty.insert(room);
            }
        }
    }

    /// Bump the room's revision and tell its readers.
    fn invalidate(&mut self, room: i64) {
        self.bump(room);
        let Some(seq) = self.alloc.issue() else {
            self.dirty.insert(room);
            return;
        };
        self.log.push_back((seq, room));
        self.top = seq;
        while self.log.len() > LOG_KEEP {
            if let Some((dropped, _)) = self.log.pop_front() {
                self.log_floor = dropped + 1;
            }
        }
    }

    /// Whether some change still awaits a revision: no preview reply may
    /// be answered until a refill gives it one.
    fn dry(&self) -> bool {
        !self.dirty.is_empty()
    }

    fn evict_still(&mut self, key: &PubKey, accounting: &AtomicUsize) -> bool {
        match self.stills.remove(key) {
            Some(still) => {
                accounting.fetch_sub(still.bytes, Ordering::Relaxed);
                true
            }
            None => false,
        }
    }

    /// Called only on the writer with the live peers locked, after checking
    /// ownership and consent again. A held JPEG can arrive after still_source.
    fn apply_still(
        &mut self,
        key: PubKey,
        source: u64,
        picture: Option<Still>,
        mono: i64,
        accounting: &AtomicUsize,
    ) -> Result<()> {
        if source > MAX_SAFE {
            return Err(invalid());
        }
        let publication = self.publications.get_mut(&key).ok_or_else(forbidden)?;
        if picture.is_none() && source <= publication.source {
            return Ok(());
        }
        if source < publication.source {
            return Err(forbidden());
        }
        if source > publication.source {
            // Always retire the old pixels, even if a rapid second handover
            // has to wait to publish a replacement. Retrying an equal or older
            // announcement can never clear an upload slot.
            publication.source = source;
            let limited = publication.last_source_reset.filter(|last| mono - last < STILL_UPLOAD_MS);
            if limited.is_none() {
                publication.last_source_reset = Some(mono);
            }
            if self.evict_still(&key, accounting) {
                self.invalidate(key.0);
            }
            if let Some(last) = limited {
                // A delayed replacement may have used its slot after the
                // announcement. Keep that later deadline on a rapid switch.
                let since = *self.uploads.entry(key).or_insert(last);
                return Err(still_rate_limit(mono, since));
            }
            self.uploads.remove(&key);
        }
        let Some(picture) = picture else { return Ok(()) };
        if let Some(&last) = self.uploads.get(&key)
            && mono - last < STILL_UPLOAD_MS
        {
            return Err(still_rate_limit(mono, last));
        }
        if !self.alloc.has(2) {
            return Err(busy());
        }
        self.evict_still(&key, accounting);
        accounting.fetch_add(picture.bytes, Ordering::Relaxed);
        self.stills.insert(key, picture);
        self.uploads.insert(key, mono);
        self.invalidate(key.0);
        Ok(())
    }

    fn queue(&mut self, row: Row) {
        if self.rows.len() >= ROW_QUEUE {
            self.rows_dropped += 1;
            if self.rows_dropped.is_power_of_two() {
                eprintln!(
                    "voice preview: {} activity rows dropped; the database refuses writes",
                    self.rows_dropped
                );
            }
            return;
        }
        self.rows.push_back(row);
    }

    /// Open an occupancy for `member` in `room`, carried by `mics`, with a
    /// value from the join's hold when `held`. Returns whether it opened
    /// (with a hold, always).
    #[allow(clippy::too_many_arguments)]
    fn open_occupancy(
        &mut self,
        room: i64,
        member: i64,
        client: Option<String>,
        mics: BTreeSet<usize>,
        lease_seen: Option<i64>,
        held: bool,
    ) -> bool {
        let id = if held {
            self.alloc.issue_held()
        } else {
            let Some(id) = self.alloc.issue() else {
                self.room(room);
                self.dirty.insert(room);
                return false;
            };
            id
        };
        self.occupancies.insert(
            (room, member),
            Occupancy {
                id,
                client,
                muted: None,
                session: None,
                lease_hash: None,
                decoders: None,
                lease_seen,
                mics,
                since: Instant::now(),
            },
        );
        self.invalidate(room);
        true
    }

    /// A root publication ended: its still and upload slot go, readers are
    /// told, and its stream-end row follows its went-live row (once).
    fn end_publication(&mut self, key: PubKey, mono: i64, still_bytes: &AtomicUsize) {
        let (room, member, track, generation) = key;
        self.evict_still(&key, still_bytes);
        self.uploads.remove(&key);
        if let Some(r) = self.rooms.get_mut(&room) {
            r.viewers.remove(&(member, track, generation));
        }
        self.invalidate(room);
        if let Some(publication) = self.publications.remove(&key) {
            self.queue(Row::stream_end(key, &publication, mono));
        }
    }

    /// End `room`'s publications that `view` (the live peers, under their
    /// lock) no longer has: a publisher whose peer is gone but whose
    /// disconnect has not reached [`State::publication_ended`] yet. A reply
    /// stamped from `view` then never shows the old content at the old
    /// revision (WP14).
    fn end_missing(&mut self, room: i64, view: &LiveView, mono: i64, still_bytes: &AtomicUsize) {
        let gone: Vec<PubKey> = self
            .publications
            .keys()
            .filter(|key| {
                key.0 == room
                    && !view
                        .roots
                        .iter()
                        .any(|(member, track, generation, _, _)| (key.1, key.2, key.3) == (*member, *track, *generation))
            })
            .copied()
            .collect();
        for key in gone {
            self.end_publication(key, mono, still_bytes);
        }
    }

    /// Retire `member`'s occupancy in `room`: its id is never valid again.
    fn end_occupancy(&mut self, room: i64, member: i64) {
        if let Some(occ) = self.occupancies.remove(&(room, member)) {
            if occ.decoders.is_some() {
                self.decoder_reports -= 1;
            }
            if let Some(state) = self.rooms.get_mut(&room) {
                state.speaking.remove(&occ.id);
            }
            self.invalidate(room);
        }
    }
}

/// One reserved value held for a heartbeat's join from before its lease
/// commits until its occupancy opens ([`State::hold_join`]); released
/// unused when dropped.
pub(super) struct JoinHold {
    state: Option<Arc<State>>,
}

impl JoinHold {
    fn none() -> Self {
        Self { state: None }
    }

    fn is_held(&self) -> bool {
        self.state.is_some()
    }
}

impl Drop for JoinHold {
    fn drop(&mut self) {
        if let Some(state) = self.state.take() {
            state.lock().alloc.release();
        }
    }
}

/// How close to its lapse a lease renewal still keeps the occupancy without
/// a held value: a reconcile right after the renewal commits reads the
/// presence clock again, a little later.
const LEASE_SLACK_MS: i64 = 1_000;

/// The audio level window of one microphone peer.
struct Level {
    /// The last five packets, newest in bit 0: loud or not.
    recent: u8,
    last_loud: Option<Instant>,
    last_packet: Instant,
    /// When the window opened (its first packet).
    started: Instant,
}

/// What the presence reply needs from the live peers of one room.
#[derive(Default)]
pub(super) struct LiveView {
    /// Root video publications in publication order:
    /// (member, track, generation, title, paused).
    roots: Vec<(i64, u8, u64, Option<String>, bool)>,
    pub(super) viewers: BTreeMap<(i64, u8, u64), usize>,
    /// Live receiver bindings of each root's own track (streaming v1's
    /// copies): open, receiving, not a worker.
    pub(super) copies: BTreeMap<(i64, u8, u64), usize>,
}

/// The unlapsed workspace voice leases (streaming v1), from one read.
#[derive(Default)]
pub(super) struct Leases {
    /// Room, then session token hash, then client ids: looked up by
    /// reference, with no key cloned (WP14).
    exact: HashMap<i64, HashMap<Vec<u8>, HashSet<String>>>,
    /// (room, member) holding at least one of them.
    pub(super) members: HashSet<(i64, i64)>,
}

impl Leases {
    pub(super) fn insert(&mut self, room: i64, hash: Vec<u8>, client: String, member: i64) {
        self.members.insert((room, member));
        self.exact
            .entry(room)
            .or_default()
            .entry(hash)
            .or_default()
            .insert(client);
    }

    /// Whether the lease of `client` under the session `hash` in `room` is
    /// among them.
    pub(super) fn holds(&self, room: i64, hash: &[u8], client: &str) -> bool {
        self.exact
            .get(&room)
            .and_then(|sessions| sessions.get(hash))
            .is_some_and(|clients| clients.contains(client))
    }
}

/// A current occupancy as streaming v1 reads it.
pub(super) struct Lease {
    pub(super) session: Option<crate::bandwidth::Viewer>,
    pub(super) decoders: Option<Vec<(&'static str, &'static str)>>,
}

/// Host start configuration.
pub(super) struct Config {
    pub(super) enabled: bool,
    /// UTC milliseconds.
    pub(super) clock: Clock,
    /// Monotonic milliseconds; `None` for the process's own.
    pub(super) elapsed: Option<Clock>,
    pub(super) still_bytes: Arc<AtomicUsize>,
    pub(super) pause: Option<Pause>,
    /// Allocator block; `None` for the production size.
    pub(super) block: Option<u64>,
    /// Streaming v1 (on unless `NOISE_STREAMING_V1=0`): a root's viewers are
    /// the distinct remote sessions receiving it, not members (WP8).
    pub(super) count_sessions: bool,
    /// Streaming v1: the number of retained decoder reports (tests).
    pub(super) decoder_reports: Arc<AtomicUsize>,
}

pub(super) struct State {
    inner: Mutex<Inner>,
    levels: Mutex<HashMap<usize, Level>>,
    clock: Clock,
    elapsed: Clock,
    still_bytes: Arc<AtomicUsize>,
    wake: tokio::sync::watch::Sender<u64>,
    /// Wakes [`State::refill_loop`] when the allocator passes half its block.
    refill_due: tokio::sync::Notify,
    /// Wakes [`State::write_rows`] when a row is queued.
    rows_due: tokio::sync::Notify,
    pause: Option<Pause>,
    count_sessions: bool,
    decoder_reports: Arc<AtomicUsize>,
}

/// The wall clock in UTC milliseconds.
pub(super) fn utc_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// Schema of the preview tables (additive; created whether or not the flag
/// is on, written only when it is).
pub(super) fn schema(db: &Db) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS voice_preview_counter (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            reserved INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS voice_preview_consent (
            member_id INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
            channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
            PRIMARY KEY (member_id, channel_id)
         ) WITHOUT ROWID;",
    )?;
    history::voice_activity_schema(db)?;
    Ok(())
}

/// At host start, before any request: reserve the first allocator block and
/// load consent. With the flag on, activity an unexpected termination left
/// open (a member still in a room, a stream still live) is closed with its
/// end row now; a clean stop leaves nothing open. With the flag off nothing
/// is touched, so a later start with the flag on still closes it.
pub(super) fn start(db: &mut Db, config: Config) -> Result<(Option<State>, Vec<i64>)> {
    if !config.enabled {
        return Ok((None, Vec::new()));
    }
    let now_ms = (config.clock)();
    let closed = history::close_open_voice_activity(db, now_ms)?;
    let block = config.block.unwrap_or(REV_BLOCK).max(2);
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let reserved: u64 = tx
        .query_row("SELECT reserved FROM voice_preview_counter WHERE id = 1", [], |r| {
            r.get::<_, i64>(0)
        })
        .optional()?
        .map_or(1, |v| v.max(1) as u64)
        .min(MAX_SAFE);
    let limit = reserved.saturating_add(block).min(MAX_SAFE);
    tx.execute(
        "INSERT INTO voice_preview_counter (id, reserved) VALUES (1, ?1)
         ON CONFLICT(id) DO UPDATE SET reserved = max(reserved, excluded.reserved)",
        [limit as i64],
    )?;
    let consent = {
        let mut stmt = tx.prepare("SELECT member_id, channel_id FROM voice_preview_consent")?;
        stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?
            .collect::<rusqlite::Result<HashSet<_>>>()?
    };
    tx.commit()?;
    // Values below `reserved` may have been issued by an earlier run; the
    // floor itself never was, and serves as the first cursor.
    let floor = reserved;
    let (wake, _) = tokio::sync::watch::channel(floor);
    let elapsed = config.elapsed.unwrap_or_else(|| {
        let base = Instant::now();
        Arc::new(move || base.elapsed().as_millis() as i64)
    });
    Ok((
        Some(State {
            inner: Mutex::new(Inner {
                alloc: Allocator {
                    next: reserved + 1,
                    limit,
                    block,
                    refilling: false,
                    held: 0,
                    closed: false,
                },
                rooms: HashMap::new(),
                occupancies: HashMap::new(),
                consent,
                stills: HashMap::new(),
                uploads: HashMap::new(),
                publications: HashMap::new(),
                log: VecDeque::new(),
                log_floor: floor,
                top: floor,
                dirty: BTreeSet::new(),
                rows: VecDeque::new(),
                rows_dropped: 0,
                decoder_reports: 0,
            }),
            levels: Mutex::default(),
            clock: config.clock,
            elapsed,
            still_bytes: config.still_bytes,
            wake,
            refill_due: tokio::sync::Notify::new(),
            rows_due: tokio::sync::Notify::new(),
            pause: config.pause,
            count_sessions: config.count_sessions,
            decoder_reports: config.decoder_reports,
        }),
        closed,
    ))
}

/// The voice rooms whose access a change of `role`'s holders or deletion can
/// affect: all voice rooms if `role` grants `view_channels`, `connect_voice`,
/// or `administrator`; otherwise the voice rooms referenced in
/// `channel_overrides` or `section_overrides` for `role`.
pub(super) fn role_rooms(db: &Db, role: i64) -> Result<Vec<i64>> {
    let perms: Option<i64> = db
        .prepare_cached("SELECT permissions FROM roles WHERE id = ?1")?
        .query_row([role], |r| r.get(0))
        .optional()?;
    let wide_mask = (accounts::PERM_VIEW_CHANNELS
        | accounts::PERM_CONNECT_VOICE
        | accounts::PERM_ADMINISTRATOR) as i64;
    if perms.is_some_and(|p| (p & wide_mask) != 0) {
        let mut stmt = db.prepare_cached(
            "SELECT id FROM channels WHERE kind = 'voice' AND id NOT IN (SELECT channel_id FROM dm_channels)",
        )?;
        let rooms = stmt
            .query_map([], |r| r.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        return Ok(rooms);
    }
    let mut stmt = db.prepare_cached(
        "SELECT DISTINCT id FROM (
            SELECT channel_id AS id FROM channel_overrides WHERE target_type = 'role' AND target_id = ?1
            UNION
            SELECT cs.channel_id AS id FROM channel_sections cs
            JOIN section_overrides so ON so.section_id = cs.section_id
            WHERE so.target_type = 'role' AND so.target_id = ?1
         ) WHERE id IN (SELECT id FROM channels WHERE kind = 'voice')",
    )?;
    let rooms = stmt
        .query_map([role], |r| r.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rooms)
}

/// Open microphone peers per (room, member).
fn mic_peers(peers: &HashMap<usize, Live>) -> HashMap<(i64, i64), BTreeSet<usize>> {
    let mut mics: HashMap<(i64, i64), BTreeSet<usize>> = HashMap::new();
    for (&id, peer) in peers {
        if is_open_mic(peer) {
            mics.entry((peer.channel, peer.member)).or_default().insert(id);
        }
    }
    mics
}

pub(super) fn is_open_mic(peer: &Live) -> bool {
    matches!(peer.track, Some((_, "audio")))
        && matches!(
            peer.audio_source,
            None | Some(crate::rtc::AudioSource::Microphone)
        )
        && peer.connection.close_reason().is_none()
}

/// Whether `key` is a live, unpaused root publication (any member's open
/// video leg at that generation that is not a rendition).
fn owns(peers: &HashMap<usize, Live>, key: PubKey) -> bool {
    let (room, member, track, generation) = key;
    peers.values().any(|p| {
        p.channel == room
            && p.member == member
            && p.track == Some((track, "video"))
            && p.rendition_of.is_none()
            && !p.worker
            && p.generation == generation
            && p.connection.close_reason().is_none()
            && !p.paused
    })
}

impl State {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap()
    }

    fn now(&self) -> i64 {
        (self.clock)()
    }

    fn elapsed(&self) -> i64 {
        (self.elapsed)()
    }

    /// A test hook point (blocking code).
    pub(super) fn pause(&self, point: &'static str) -> bool {
        self.pause.as_ref().is_none_or(|pause| pause(point))
    }

    /// A test hook point (async code: the hook may block its thread).
    pub(super) fn pause_async(&self, point: &'static str) -> bool {
        match &self.pause {
            None => true,
            Some(pause) => tokio::task::block_in_place(|| pause(point)),
        }
    }

    pub(super) fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.wake.subscribe()
    }

    /// Change `inner`, then wake what the change concerns: event waits when
    /// the log moved, the refill loop when the allocator is due and the row
    /// writer when a row was queued.
    fn change<R>(&self, f: impl FnOnce(&mut Inner) -> R) -> R {
        let (result, told, refill, rows) = {
            let mut inner = self.lock();
            let top = inner.top;
            let queued = inner.rows.len();
            let result = f(&mut inner);
            self.decoder_reports.store(inner.decoder_reports, Ordering::Relaxed);
            let refill = inner.alloc.refill_due();
            let told = (inner.top != top).then_some(inner.top);
            (result, told, refill, inner.rows.len() > queued)
        };
        if let Some(top) = told {
            self.wake.send_replace(top);
        }
        if refill {
            self.refill_due.notify_one();
        }
        if rows {
            self.rows_due.notify_one();
        }
        result
    }

    /// Raise the reserved high-water mark whenever half the block is used.
    /// A host-owned background writer (WP4): it queues for the writer
    /// without taking an interactive slot, and once Phase 1 begins its
    /// write is cancelled, a commit it attempts rolls back. Rooms that
    /// waited for a value get it once the mark commits.
    pub(super) async fn refill_loop(self: Arc<Self>, product: Arc<Product>) {
        loop {
            tokio::select! {
                biased;
                () = product.requests.wait_stopping() => return,
                () = self.refill_due.notified() => {}
            }
            loop {
                let (limit, target) = {
                    let inner = self.lock();
                    let alloc = &inner.alloc;
                    (alloc.limit, alloc.limit.max(alloc.next).saturating_add(alloc.block).min(MAX_SAFE))
                };
                if target <= limit {
                    // At the safe-integer ceiling: nothing more to reserve.
                    self.lock().alloc.refilling = false;
                    break;
                }
                let wrote = if self.pause_async("refill") {
                    let state = self.clone();
                    product
                        .with_write_db_patient(DB_BUSY_WAIT, move |db| {
                            state.pause("refill_write");
                            db.execute(
                                "UPDATE voice_preview_counter SET reserved = max(reserved, ?1) WHERE id = 1",
                                [target as i64],
                            )?;
                            Ok(())
                        })
                        .await
                } else {
                    Err(anyhow!("refill refused by the test hook"))
                };
                match wrote {
                    Ok(()) => {
                        self.refill_applied(target);
                        break;
                    }
                    Err(error) if error.to_string() == "server stopping" => return,
                    Err(_) => {
                        tokio::select! {
                            biased;
                            () = product.requests.wait_stopping() => return,
                            () = tokio::time::sleep(Duration::from_millis(250)) => {}
                        }
                    }
                }
            }
        }
    }

    /// A refill's committed reservation up to `target` takes effect, and
    /// the rooms that waited for a value get one. After a clean stop closed
    /// the allocator ([`State::close_allocator`]) this gives no value: the
    /// rooms stay dirty (WP14 round 2).
    fn refill_applied(&self, target: u64) {
        self.change(|inner| {
            inner.alloc.refilled(target);
            for room in std::mem::take(&mut inner.dirty) {
                inner.invalidate(room);
            }
        });
    }

    /// The clean stop's allocator compaction ([`Allocator::close`]): the
    /// mark to persist.
    fn close_allocator(&self) -> u64 {
        self.lock().alloc.close()
    }

    // ----- Occupancy (C2) -----

    /// Before a heartbeat's lease commits (on the writer, under the
    /// presence gate, presence clock `now_ms`): hold a reserved value for
    /// the occupancy its join may open. A join that needs one (the member
    /// has none in `room` this client owns or may adopt, its lease lapsed
    /// or nearly, or a microphone that may close carries it) and finds
    /// none left is refused `server_busy` (retryable): its lease does not
    /// commit, so no reconcile lists the member, and no occupancy opens
    /// that no client owns. Otherwise a value is held when one is left.
    ///
    /// `mic_live`: the member has an open microphone peer in `room` (read
    /// under the presence gate). Such a microphone carries the occupancy
    /// once its admission reports it, and its close ends the occupancy, so
    /// a join without a held value could commit its lease and still end
    /// with no occupancy (WP14): it needs a value like any other.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn hold_join(
        self: &Arc<Self>,
        member: i64,
        session: &str,
        client: &str,
        room: Option<i64>,
        now_ms: i64,
        mic_live: bool,
    ) -> Result<JoinHold> {
        let Some(room) = room else {
            return Ok(JoinHold::none());
        };
        let viewer = crate::bandwidth::Viewer::session(session);
        let mut inner = self.lock();
        let keeps = !mic_live
            && inner.occupancies.get(&(room, member)).is_some_and(|occ| {
            occ.client.as_deref().is_none_or(|owner| owner == client)
                && self.same_session(occ, viewer)
                && occ.mics.is_empty()
                && occ
                    .lease_seen
                    .is_none_or(|seen| now_ms.saturating_sub(seen) < LEASE_MS - LEASE_SLACK_MS)
        });
        if inner.alloc.hold() {
            return Ok(JoinHold {
                state: Some(self.clone()),
            });
        }
        if keeps { Ok(JoinHold::none()) } else { Err(busy()) }
    }

    /// A heartbeat that succeeded (not superseded) at `now_ms` on the
    /// presence clock: this client is in `room` (or in none). Its
    /// occupancies elsewhere end. In `room`, an occupancy whose lease lapsed
    /// before this renewal ended at the lapse, and joining from a client
    /// that does not own the member's occupancy there is a new join, whose
    /// occupancy takes the value `hold` keeps for it. Returns whether the
    /// client now owns an occupancy in `room` (with no room, `true`); a
    /// heartbeat without one is not acknowledged.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn heartbeat(
        &self,
        product: &Product,
        member: i64,
        session: &str,
        client: &str,
        room: Option<i64>,
        now_ms: i64,
        mut hold: JoinHold,
    ) -> bool {
        let mics = room
            .map(|room| {
                let peers = product.live.lock().unwrap();
                mic_peers(&peers).remove(&(room, member)).unwrap_or_default()
            })
            .unwrap_or_default();
        let held = hold.is_held();
        let viewer = crate::bandwidth::Viewer::session(session);
        let lease_hash = self
            .count_sessions
            .then(|| crate::accounts::session_token_hash(session));
        let (joined, used) = self.change(|inner| {
            let elsewhere: Vec<i64> = inner
                .occupancies
                .iter()
                .filter(|((r, m), occ)| {
                    *m == member
                        && Some(*r) != room
                        && occ.client.as_deref() == Some(client)
                        && self.same_session(occ, viewer)
                })
                .map(|((r, _), _)| *r)
                .collect();
            for r in elsewhere {
                inner.end_occupancy(r, member);
            }
            let Some(room) = room else {
                return (true, false);
            };
            let lapsed = inner.occupancies.get(&(room, member)).is_some_and(|occ| {
                occ.lease_seen
                    .is_some_and(|seen| now_ms.saturating_sub(seen) >= LEASE_MS)
            });
            if lapsed {
                inner.end_occupancy(room, member);
            }
            // An occupancy opened before this client's first heartbeat
            // landed (its microphone came first) is this join: adopted.
            if let Some(occ) = inner.occupancies.get_mut(&(room, member))
                && occ.client.is_none()
            {
                occ.client = Some(client.to_owned());
            }
            // Streaming v1: a lease is a session's as well as a client's;
            // the same client under another session is a new join.
            let owned = inner.occupancies.get(&(room, member)).is_some_and(|occ| {
                occ.client.as_deref() == Some(client) && self.same_session(occ, viewer)
            });
            let mut used = false;
            if !owned {
                inner.end_occupancy(room, member);
                let opened = inner.open_occupancy(
                    room,
                    member,
                    Some(client.to_owned()),
                    mics,
                    None,
                    held,
                );
                used = opened && held;
            }
            match inner.occupancies.get_mut(&(room, member)) {
                Some(occ) => {
                    occ.lease_seen = Some(now_ms);
                    occ.session = Some(viewer);
                    occ.lease_hash = lease_hash;
                    (true, used)
                }
                None => (false, used),
            }
        });
        if used {
            // Its value was issued: nothing to release.
            hold.state = None;
        }
        joined
    }

    /// The client left the workspace: every occupancy it owns ends.
    ///
    /// With streaming v1 the leave is `session`'s: an occupancy the same
    /// client id holds under another session (a handoff) is not its own.
    pub(super) fn client_left(&self, member: i64, session: &str, client: &str) {
        let viewer = crate::bandwidth::Viewer::session(session);
        self.change(|inner| {
            let ending: Vec<i64> = inner
                .occupancies
                .iter()
                .filter(|((_, m), occ)| {
                    *m == member
                        && occ.client.as_deref() == Some(client)
                        && self.same_session(occ, viewer)
                })
                .map(|((r, _), _)| *r)
                .collect();
            for room in ending {
                inner.end_occupancy(room, member);
            }
        });
    }

    /// Bring occupancies in line with the rooms as peers see them (leases
    /// and live microphones). An occupancy ends when its member is no longer
    /// listed (a leave, a disconnect, a lease expiry), when its owning
    /// client's lease lapsed, or when a microphone carrying it closed; a
    /// listed member without one gets an id with no owning client. `rooms`
    /// holds every room that has anyone in it; with `all`, rooms missing
    /// from it are empty.
    ///
    /// `leases` (streaming v1): the unlapsed workspace leases as (room,
    /// token hash, client); an occupancy whose own lease is not among them
    /// (its session signed out or was revoked) ends even while its member
    /// stays listed through another lease, and the member gets a new one.
    pub(super) fn reconcile(
        &self,
        product: &Product,
        rooms: &BTreeMap<i64, Vec<i64>>,
        all: bool,
        leases: Option<&Leases>,
    ) {
        let now_ms = product.now_ms();
        let mut mics = {
            let peers = product.live.lock().unwrap();
            mic_peers(&peers)
        };
        self.change(|inner| {
            let ending: Vec<(i64, i64)> = inner
                .occupancies
                .iter()
                .filter(|((room, member), occ)| {
                    let listed = match rooms.get(room) {
                        Some(listed) => listed.contains(member),
                        None if all => false,
                        None => return false,
                    };
                    let open = mics.get(&(*room, *member));
                    let lease_gone = leases.is_some_and(|leases| {
                        occ.client.as_ref().zip(occ.lease_hash.as_ref()).is_some_and(
                            |(client, hash)| !leases.holds(*room, hash, client),
                        )
                    });
                    !listed
                        || lease_gone
                        || occ
                            .lease_seen
                            .is_some_and(|seen| now_ms.saturating_sub(seen) >= LEASE_MS)
                        || occ.mics.iter().any(|id| !open.is_some_and(|o| o.contains(id)))
                })
                .map(|(key, _)| *key)
                .collect();
            for &(room, member) in &ending {
                inner.end_occupancy(room, member);
            }
            for (&room, listed) in rooms {
                for &member in listed {
                    let carried = mics.remove(&(room, member)).unwrap_or_default();
                    // Streaming v1: the roster and the leases are separate
                    // reads. A member whose occupancy just ended is opened a
                    // new one only if the (later) lease read still holds a
                    // lease of theirs here, or a microphone carries them: a
                    // sign-out between the reads opens nothing.
                    if let Some(leases) = leases
                        && carried.is_empty()
                        && ending.contains(&(room, member))
                        && !leases.members.contains(&(room, member))
                    {
                        continue;
                    }
                    match inner.occupancies.get_mut(&(room, member)) {
                        Some(occ) => occ.mics.extend(carried),
                        None => {
                            inner.open_occupancy(room, member, None, carried, None, false);
                        }
                    }
                }
            }
        });
    }

    /// A microphone peer joined: it carries the member's occupancy there.
    pub(super) fn media_joined(&self, room: i64, member: i64, peer: usize) {
        self.change(|inner| {
            if let Some(occ) = inner.occupancies.get_mut(&(room, member)) {
                occ.mics.insert(peer);
            }
        });
    }

    /// A microphone peer closed: the occupancy it carried ends now (a media
    /// disconnect), even if a lease keeps the member in the room; the next
    /// reconcile gives a still-listed member a new one.
    pub(super) fn media_closed(&self, room: i64, member: i64, peer: usize) {
        self.change(|inner| {
            if inner
                .occupancies
                .get(&(room, member))
                .is_some_and(|occ| occ.mics.contains(&peer))
            {
                inner.end_occupancy(room, member);
            }
        });
    }

    // ----- Access and live changes (C1) -----

    /// Access to rooms may have changed for anyone (a session, a member or
    /// a role gone with all its grants): every known room's revision moves.
    pub(super) fn access_changed(&self) {
        self.change(|inner| {
            let rooms: Vec<i64> = inner.rooms.keys().copied().collect();
            for room in rooms {
                inner.bump(room);
            }
        });
    }

    /// Access changed to `rooms` only (a grant of one room, or a role's
    /// holders, which changes access to the rooms granted that role): only
    /// their revisions move (WP14). A room not shown yet starts fresh.
    pub(super) fn access_changed_in(&self, rooms: &[i64]) {
        self.change(|inner| {
            for &room in rooms {
                if inner.rooms.contains_key(&room) {
                    inner.bump(room);
                }
            }
        });
    }

    /// A root video publication started (it is in presence from now on):
    /// readers are told and the room's own went-live row is queued (C6),
    /// however short the stream turns out to be.
    pub(super) fn publication_started(&self, key: PubKey, title: Option<&str>) {
        let now = self.now();
        let mono = self.elapsed();
        self.change(|inner| {
            inner.publications.insert(
                key,
                Publication {
                    started_at_ms: now,
                    started_mono: mono,
                    source: 0,
                    last_source_reset: None,
                },
            );
            inner.invalidate(key.0);
            inner.queue(Row::live(key, title, now));
        });
    }

    /// A root video publication ended: its still and upload slot go for
    /// everyone, and its stream-end row follows its went-live row.
    pub(super) fn publication_ended(&self, key: PubKey) {
        let mono = self.elapsed();
        self.change(|inner| inner.end_publication(key, mono, &self.still_bytes));
    }

    /// Recount a room's viewers from its live peers; tell readers on change.
    /// The count and its revision move together under the live-peer lock.
    pub(super) fn viewers_changed(&self, product: &Product, room: i64) {
        let peers = product.live.lock().unwrap();
        let view = live_view(&peers, room, self.count_sessions);
        // Streaming v1 also shows copies (the projection): a binding change
        // that keeps the viewer count still moves the revision.
        let copies = if self.count_sessions { view.copies } else { BTreeMap::new() };
        self.change(|inner| {
            let state = inner.room(room);
            if state.viewers != view.viewers || state.copies != copies {
                state.viewers = view.viewers;
                state.copies = copies;
                inner.invalidate(room);
            }
        });
        drop(peers);
    }

    // ----- Streaming v1 (WP8) -----

    /// Whether viewers count distinct remote sessions (streaming v1).
    pub(super) fn counts_sessions(&self) -> bool {
        self.count_sessions
    }

    /// The current lease of `member` in `room`: its occupancy id, owning
    /// client and the session of its last renewal. A lease that lapsed
    /// before the expiry tick saw it ends here (as `set_muted` does).
    pub(super) fn lease(
        &self,
        room: i64,
        member: i64,
        now_ms: i64,
    ) -> Option<(u64, Option<String>, Option<crate::bandwidth::Viewer>)> {
        self.change(|inner| {
            let occ = inner.occupancies.get(&(room, member))?;
            if occ
                .lease_seen
                .is_some_and(|seen| now_ms.saturating_sub(seen) >= LEASE_MS)
            {
                inner.end_occupancy(room, member);
                return None;
            }
            Some((occ.id, occ.client.clone(), occ.session))
        })
    }

    /// Every current occupancy of `room` without a lapsed lease: member →
    /// its lease session and decoder report.
    pub(super) fn leases(&self, room: i64, now_ms: i64) -> HashMap<i64, Lease> {
        let inner = self.lock();
        inner
            .occupancies
            .iter()
            .filter(|((r, _), occ)| {
                *r == room
                    && occ
                        .lease_seen
                        .is_none_or(|seen| now_ms.saturating_sub(seen) < LEASE_MS)
            })
            .map(|((_, member), occ)| {
                (
                    *member,
                    Lease {
                        session: occ.session,
                        decoders: occ.decoders.clone(),
                    },
                )
            })
            .collect()
    }

    /// Store `states` as the decoder report of `member`'s exact lease in
    /// `room` (occupancy `id`, owning `client`, `session`), replacing its
    /// last one, in one step with the lease check: `false`, and nothing
    /// stored, when the lease ended, lapsed or moved meanwhile.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn report_decoders(
        &self,
        room: i64,
        member: i64,
        id: u64,
        client: &str,
        session: crate::bandwidth::Viewer,
        states: Vec<(&'static str, &'static str)>,
        now_ms: i64,
    ) -> bool {
        self.change(|inner| {
            let Some(occ) = inner.occupancies.get_mut(&(room, member)) else {
                return false;
            };
            let current = occ.id == id
                && occ.client.as_deref() == Some(client)
                && occ.session == Some(session)
                && occ
                    .lease_seen
                    .is_none_or(|seen| now_ms.saturating_sub(seen) < LEASE_MS);
            if !current {
                return false;
            }
            if occ.decoders.replace(states).is_none() {
                inner.decoder_reports += 1;
            }
            true
        })
    }

    /// Whether `occ`'s lease may be renewed by `viewer`'s session: always
    /// without streaming v1; with it, only by the session that holds it.
    fn same_session(&self, occ: &Occupancy, viewer: crate::bandwidth::Viewer) -> bool {
        !self.count_sessions || occ.session.is_none_or(|s| s == viewer)
    }

    /// Something streaming v1 shows in `room` changed (a committed title,
    /// pause state or target, a grant, a rendition): its revision moves and
    /// readers are told.
    pub(super) fn streaming_changed(&self, room: i64) {
        self.change(|inner| inner.invalidate(room));
    }

    /// Evict any stored preview still for `key` (for example when a root
    /// video publication pauses). Returns whether a still was removed.
    pub(super) fn evict_still(&self, key: PubKey) -> bool {
        self.change(|inner| inner.evict_still(&key, &self.still_bytes))
    }

    // ----- Speaking (C2) -----

    /// One RFC 6464 audio level (dBov, 0 loudest) of microphone peer `peer`.
    pub(crate) fn audio_level(&self, peer: usize, level: i8) {
        let now = Instant::now();
        let loud = level >= SPEAK_LEVEL;
        let mut levels = self.levels.lock().unwrap();
        let window = levels.entry(peer).or_insert(Level {
            recent: 0,
            last_loud: None,
            last_packet: now,
            started: now,
        });
        window.recent = ((window.recent << 1) | u8::from(loud)) & 0x1f;
        window.last_packet = now;
        if u32::from(window.recent).count_ones() >= SPEAK_LOUD {
            window.last_loud = Some(now);
        }
    }

    /// The speaking tick: derive each occupant's speech from the levels of
    /// its own microphones, opened after the occupancy began, and publish
    /// changes, at most twice a second per room.
    pub(super) fn speaking_tick(&self, product: &Product) {
        let now = Instant::now();
        let windows: Vec<(usize, bool, bool, Instant)> = {
            let mut levels = self.levels.lock().unwrap();
            levels.retain(|_, w| now.duration_since(w.last_packet) < LEVEL_FORGET);
            levels
                .iter()
                .map(|(peer, w)| {
                    let known = now.duration_since(w.last_packet) < LEVEL_KNOWN;
                    let speaking = w
                        .last_loud
                        .is_some_and(|at| now.duration_since(at) <= SPEAK_HANGOVER);
                    (*peer, known, speaking, w.started)
                })
                .collect()
        };
        let owners: HashMap<usize, (i64, i64)> = if windows.is_empty() {
            HashMap::new()
        } else {
            let peers = product.live.lock().unwrap();
            windows
                .iter()
                .filter_map(|(id, ..)| {
                    let peer = peers.get(id).filter(|p| is_open_mic(p))?;
                    Some((*id, (peer.channel, peer.member)))
                })
                .collect()
        };
        let stale = self.change(|inner| {
            let mut computed: BTreeMap<i64, BTreeMap<u64, bool>> = BTreeMap::new();
            let mut stale = Vec::new();
            for (peer, known, speaking, started) in windows {
                let Some(&(room, member)) = owners.get(&peer) else {
                    stale.push(peer);
                    continue;
                };
                let Some(occ) = inner.occupancies.get(&(room, member)) else {
                    continue;
                };
                if started < occ.since {
                    // Levels from before this occupancy: they start over.
                    stale.push(peer);
                    continue;
                }
                if known {
                    *computed.entry(room).or_default().entry(occ.id).or_insert(false) |= speaking;
                }
            }
            let rooms: BTreeSet<i64> = computed
                .keys()
                .copied()
                .chain(
                    inner
                        .rooms
                        .iter()
                        .filter(|(_, r)| !r.speaking.is_empty())
                        .map(|(k, _)| *k),
                )
                .collect();
            for room in rooms {
                let want = computed.remove(&room).unwrap_or_default();
                let state = inner.room(room);
                if state.speaking == want
                    || state
                        .last_speech_emit
                        .is_some_and(|at| now.duration_since(at) < SPEAK_COALESCE)
                {
                    continue;
                }
                state.speaking = want;
                state.last_speech_emit = Some(now);
                inner.invalidate(room);
            }
            stale
        });
        if !stale.is_empty() {
            let mut levels = self.levels.lock().unwrap();
            for peer in stale {
                levels.remove(&peer);
            }
        }
    }

    // ----- Stills (C4) -----

    /// Evict stills past their life (readers are told) and forget upload
    /// slots past their interval.
    pub(super) fn sweep(&self) {
        let now = self.elapsed();
        self.change(|inner| {
            let expired: Vec<PubKey> = inner
                .stills
                .iter()
                .filter(|(_, s)| now - s.captured_mono >= STILL_LIFE_MS)
                .map(|(k, _)| *k)
                .collect();
            for key in expired {
                inner.evict_still(&key, &self.still_bytes);
                inner.invalidate(key.0);
            }
            inner.uploads.retain(|_, at| now - *at < STILL_UPLOAD_MS);
        });
    }

    // ----- Presence (C1) -----

    /// The `voice_preview` part of a presence reply for `caller`. Called
    /// under `presence_gate` with the live-peer lock held since `view` was
    /// taken, so the revision is stamped in the same snapshot as the media.
    /// `room_wide` is the reply's room-wide content (no per-caller fields);
    /// when it differs from the room's last answer the revision moves first,
    /// so equal revisions always describe equal content.
    pub(super) fn presence(
        &self,
        room: i64,
        caller: i64,
        voice_members: &[i64],
        view: &LiveView,
        room_wide: &Value,
        server_muted: &BTreeSet<i64>,
    ) -> Result<Value> {
        let now = self.elapsed();
        self.change(|inner| {
            inner.end_missing(room, view, now, &self.still_bytes);
            if inner.dry() {
                return Err(busy());
            }
            let speaking = inner.rooms.get(&room).map(|r| &r.speaking);
            let members: Vec<Value> = voice_members
                .iter()
                .take(MAX_OCCUPANTS)
                .map(|&member| {
                    let occ = inner.occupancies.get(&(room, member));
                    let mut entry = json!({"member_id": member, "occupancy": occ.map(|o| o.id)});
                    let is_server_muted = server_muted.contains(&member);
                    let muted = occ.and_then(|o| o.muted);
                    if let Some(muted) = muted {
                        entry["muted"] = muted.into();
                    }
                    if is_server_muted {
                        entry["server_muted"] = true.into();
                    }
                    if let Some(speaking) = occ.and_then(|o| speaking?.get(&o.id)) {
                        entry["speaking"] =
                            (*speaking && muted != Some(true) && !is_server_muted).into();
                    }
                    entry
                })
                .collect();
            let stills: Vec<Value> = eligible(inner, room, view)
                .filter(|key| {
                    inner
                        .stills
                        .get(key)
                        .is_some_and(|s| now - s.captured_mono < STILL_LIFE_MS)
                })
                .map(|(_, _, track, generation)| json!({"track": track, "generation": generation}))
                .collect();
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            room_wide.to_string().hash(&mut hasher);
            serde_json::to_string(&members).unwrap_or_default().hash(&mut hasher);
            serde_json::to_string(&stills).unwrap_or_default().hash(&mut hasher);
            let shape = hasher.finish();
            let answered = inner.room(room).shape;
            if answered != Some(shape) {
                if answered.is_some() {
                    inner.bump(room);
                }
                inner.room(room).shape = Some(shape);
            }
            if inner.dry() {
                return Err(busy());
            }
            Ok(json!({
                "version": 1,
                "source_revisions": true,
                "preview_rev": inner.room(room).rev,
                "allow_stills": inner.consent.contains(&(caller, room)),
                "members": members,
                "stills": stills,
            }))
        })
    }

    /// A stills reply, under `presence_gate` with the live-peer lock held
    /// since `view` was taken.
    fn stills_reply(&self, room: i64, view: &LiveView, exclude: Option<i64>) -> Result<Value> {
        let now = self.elapsed();
        self.change(|inner| {
            inner.end_missing(room, view, now, &self.still_bytes);
            if inner.dry() {
                return Err(busy());
            }
            let stills: Vec<Value> = eligible(inner, room, view)
                .filter(|key| Some(key.1) != exclude)
                .filter_map(|key| {
                    let still = inner.stills.get(&key)?;
                    (now - still.captured_mono < STILL_LIFE_MS).then(|| {
                        json!({"track": key.2, "generation": key.3,
                            "captured_at": still.captured_at, "jpeg": still.jpeg})
                    })
                })
                .collect();
            let rev = inner.room(room).rev;
            if inner.dry() {
                return Err(busy());
            }
            Ok(json!({"preview_rev": rev, "stills": stills}))
        })
    }

    /// `voice_preview` area requests. `product.preview` is this state.
    pub(super) async fn request(
        self: &Arc<Self>,
        product: &Arc<Product>,
        session: Option<String>,
        command: Command,
    ) -> Result<Value> {
        let session = session.ok_or(accounts::Denied::Unauthenticated)?;
        self.sweep();
        match command {
            Command::Stills { channel, exclude_self } => {
                let state = self.clone();
                let prod = product.clone();
                product
                    .with_read_db(move |db| {
                        let caller = access(db, &session, channel)?;
                        state.pause("access_checked");
                        let gate = prod.lock_presence_gate();
                        let reply = {
                            let peers = prod.live.lock().unwrap();
                            let view = live_view(&peers, channel, state.count_sessions);
                            state.stills_reply(channel, &view, exclude_self.then_some(caller))
                        }?;
                        drop(gate);
                        // Authorised against the committed state as the
                        // reply leaves, not only as it began (C1).
                        access(db, &session, channel)?;
                        Ok(reply)
                    })
                    .await
            }
            Command::PutStill { channel, ref track, ref generation, source, .. }
            | Command::StillSource { channel, ref track, ref generation, source } => {
                let (track, generation) = (integer(track)?, integer(generation)?);
                let token = session.clone();
                let member = product
                    .with_read_db(move |db| access(db, &token, channel))
                    .await?;
                let (Some(track), Some(generation)) = (track, generation) else {
                    return Err(forbidden());
                };
                let Ok(track) = u8::try_from(track) else {
                    return Err(forbidden());
                };
                let key = (channel, member, track, generation);
                let own = owns(&product.live.lock().unwrap(), key);
                if !own || !self.lock().consent.contains(&(member, channel)) {
                    return Err(forbidden());
                }
                let picture = if let Command::PutStill { jpeg, .. } = command {
                    let bytes = valid_still(&jpeg).ok_or_else(invalid)?.len();
                    self.pause_async("put_checked");
                    Some((jpeg, bytes))
                } else {
                    None
                };
                let state = self.clone();
                let prod = product.clone();
                // The session, the room access, the publication and the
                // consent are all checked again where the frame is stored
                // (WP14). The check and the store run on the writer slot,
                // which every revocation commits on (`Product::change`), and
                // hold `changes` in the same order: no revocation commits
                // between them. One that committed before is refused here;
                // one that commits after finds the frame stored by a session
                // that still had access then (round 2: on a read connection,
                // a sign-out could commit between the check and the store,
                // and its cleanup closes only peers of that session, so a
                // publication on another session kept the frame). A
                // publication that ended meanwhile gets nothing stored.
                product
                    .with_write_db(move |db| {
                        let _changes = prod.lock_changes();
                        if access(db, &session, channel)? != member {
                            return Err(forbidden());
                        }
                        state.pause("still_validated");
                        let peers = prod.live.lock().unwrap();
                        let own = owns(&peers, key);
                        let stored = state.change(|inner| {
                            if !own || !inner.consent.contains(&(member, channel)) {
                                return Err(forbidden());
                            }
                            let mono = state.elapsed();
                            let picture = picture.map(|(jpeg, bytes)| Still {
                                jpeg, bytes, captured_at: state.now(), captured_mono: mono,
                            });
                            inner.apply_still(key, source, picture, mono, &state.still_bytes)?;
                            Ok(json!({}))
                        });
                        drop(peers);
                        stored
                    })
                    .await
            }
            Command::SetPreviews { channel, enabled } => {
                let state = self.clone();
                product
                    .with_write_db(move |db| state.set_previews(db, &session, channel, enabled))
                    .await
            }
            Command::SetMuted {
                channel,
                muted,
                occupancy,
                client_id,
            } => {
                let token = session.clone();
                let member = product
                    .with_read_db(move |db| access(db, &token, channel))
                    .await?;
                let now_ms = product.now_ms();
                self.change(|inner| {
                    let Some(occ) = inner.occupancies.get(&(channel, member)) else {
                        return Err(forbidden());
                    };
                    if occ.id != occupancy || occ.client.as_deref() != Some(client_id.as_str()) {
                        return Err(forbidden());
                    }
                    if occ
                        .lease_seen
                        .is_some_and(|seen| now_ms.saturating_sub(seen) >= LEASE_MS)
                    {
                        // The lease lapsed before the expiry tick saw it.
                        inner.end_occupancy(channel, member);
                        return Err(forbidden());
                    }
                    if occ.muted == Some(muted) {
                        return Ok(json!({}));
                    }
                    if !inner.alloc.has(2) {
                        return Err(busy());
                    }
                    if let Some(occ) = inner.occupancies.get_mut(&(channel, member)) {
                        occ.muted = Some(muted);
                    }
                    inner.invalidate(channel);
                    Ok(json!({}))
                })
            }
        }
    }

    /// `set_previews` on the writer. Memory never grants more than the
    /// database: a withdrawal is published (frames evicted for everyone)
    /// before it commits, and restored if the commit fails; a grant is
    /// published after it commits. Both happen on the single writer, so
    /// opposite changes land in memory in commit order.
    fn set_previews(&self, db: &mut Db, session: &str, channel: i64, enabled: bool) -> Result<Value> {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let member = access(&tx, session, channel)?;
        if enabled {
            {
                let inner = self.lock();
                if !inner.consent.contains(&(member, channel)) && !inner.alloc.has(2) {
                    return Err(busy());
                }
            }
            tx.execute(
                "INSERT OR IGNORE INTO voice_preview_consent (member_id, channel_id) VALUES (?1, ?2)",
                params![member, channel],
            )?;
            tx.commit()?;
            self.pause("consent_committed");
            self.change(|inner| {
                if inner.consent.insert((member, channel)) {
                    inner.invalidate(channel);
                }
            });
        } else {
            // Withdrawn first: from here on no reply carries the frames (C1).
            let withdrawn = self.change(|inner| {
                let had = inner.consent.remove(&(member, channel));
                let own: Vec<PubKey> = inner
                    .stills
                    .keys()
                    .filter(|k| k.0 == channel && k.1 == member)
                    .copied()
                    .collect();
                let mut evicted = false;
                for key in own {
                    evicted |= inner.evict_still(&key, &self.still_bytes);
                }
                if had || evicted {
                    inner.invalidate(channel);
                }
                had
            });
            let committed = tx
                .execute(
                    "DELETE FROM voice_preview_consent WHERE member_id = ?1 AND channel_id = ?2",
                    params![member, channel],
                )
                .and_then(|_| tx.commit());
            if let Err(error) = committed {
                if withdrawn {
                    // Still consented in the database: so in memory too (the
                    // evicted frames stay gone).
                    self.change(|inner| {
                        inner.consent.insert((member, channel));
                        inner.invalidate(channel);
                    });
                }
                return Err(error.into());
            }
            self.pause("consent_committed");
        }
        Ok(json!({}))
    }

    // ----- Cursor (C3) -----

    /// The newest cursor value.
    pub(super) fn top(&self) -> u64 {
        self.lock().top
    }

    /// Whether a wait from `since` already has preview events (or must be
    /// told to refresh).
    pub(super) fn pending(&self, since: u64) -> bool {
        let inner = self.lock();
        since < inner.log_floor || since != inner.top
    }

    /// The rooms invalidated after `since`, in the order of their first
    /// invalidation (with that invalidation's seq, so a page cut for size
    /// can hand out the cursor just before the first room it left out), the
    /// cursor to hand out, and whether `since` is older than the retained
    /// log (or not one this host issued).
    pub(super) fn after_cursor(&self, since: u64) -> (Vec<(u64, i64)>, u64, bool) {
        let inner = self.lock();
        let trimmed = since < inner.log_floor || since > inner.top;
        let mut seen = HashSet::new();
        let rooms = inner
            .log
            .iter()
            .filter(|(seq, _)| trimmed || *seq > since)
            .filter_map(|(seq, room)| seen.insert(*room).then_some((*seq, *room)))
            .collect();
        (rooms, inner.top, trimmed)
    }

    // ----- Activity rows (C6) -----

    /// Write every queued row, in order, on the writer, one transaction
    /// each; with a `deadline`, stop taking rows once it passed. A row
    /// leaves the queue only once its transaction committed (or it was a
    /// replay), so a failure keeps it for the next attempt. Adds the rooms
    /// whose chat gained a row to `rooms`, those of rows committed before a
    /// failure too: their chat events are still owed (WP14).
    pub(super) fn flush_rows(
        &self,
        db: &mut Db,
        deadline: Option<Instant>,
        rooms: &mut Vec<i64>,
    ) -> Result<()> {
        loop {
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                break;
            }
            let Some(row) = self.lock().rows.front().cloned() else {
                break;
            };
            let written = history::write_voice_row(db, &row.job())?;
            self.lock().rows.pop_front();
            if written && !rooms.contains(&row.room) {
                rooms.push(row.room);
            }
            if !self.pause("row_committed") {
                return Err(anyhow!("row flush refused by the test hook"));
            }
        }
        Ok(())
    }

    /// Flush the queued rows on the writer job holding `db` and publish
    /// their chat events before it returns, so the events go out while the
    /// writer is still held and keep commit order (WP6, WP14). Rows
    /// committed before a failure are published too; the failure is
    /// returned after.
    pub(super) fn flush_and_publish(
        &self,
        product: &Product,
        db: &mut Db,
        deadline: Option<Instant>,
    ) -> Result<()> {
        let mut rooms = Vec::new();
        let flushed = self.flush_rows(db, deadline, &mut rooms);
        product.emit_committed(
            with_change_seqs(db, rooms)?
                .into_iter()
                .map(|(channel_id, change_seq)| ServerEvent::Chat {
                    channel_id,
                    change_seq,
                }),
        );
        flushed
    }

    /// The background writer of rows queued outside a writer job (media
    /// admission and end, gateway reports, roster reconciles). It retries
    /// until the rows are written. A host-owned background writer (WP4):
    /// once Phase 1 begins its write is cancelled and a commit it attempts
    /// rolls back (the row stays queued), and the clean stop
    /// ([`State::stop`]) writes what is left.
    pub(super) async fn write_rows(self: Arc<Self>, product: Arc<Product>) {
        let mut retry = Duration::from_millis(250);
        let mut due = false;
        loop {
            if !due {
                tokio::select! {
                    biased;
                    () = product.requests.wait_stopping() => return,
                    () = self.rows_due.notified() => {}
                }
            }
            if product.requests.is_stopping() {
                return;
            }
            self.pause_async("rows_dequeue");
            let state = self.clone();
            let prod = product.clone();
            let written = product
                .with_write_db_patient(DB_BUSY_WAIT, move |db| {
                    state.pause("rows_write");
                    state.flush_and_publish(&prod, db, None)
                })
                .await;
            // Tests: the writer is released here; the rows' chat events are
            // already out.
            self.pause_async("rows_written");
            match written {
                Ok(()) => {
                    due = false;
                    retry = Duration::from_millis(250);
                }
                Err(error) if error.to_string() == "server stopping" => return,
                Err(error) => {
                    if retry >= ROW_RETRY_MAX {
                        log_failure("voice activity row", &error);
                    }
                    due = true;
                    tokio::select! {
                        biased;
                        () = product.requests.wait_stopping() => return,
                        () = tokio::time::sleep(retry) => {}
                    }
                    retry = (retry * 2).min(ROW_RETRY_MAX);
                }
            }
        }
    }

    /// A clean stop, after Phase 2 and before Phase 3a locks out commits:
    /// streams still live end now (their duration on the monotonic clock),
    /// every queued row is written, and every span still open is closed at
    /// this moment, so the next start has nothing to recover.
    ///
    /// Bounded by [`STOP_WAIT`] in all (WP4): the writer checkout, SQLite's
    /// busy wait and the work itself. The work takes rows only before the
    /// deadline, and the host stops waiting for it at the deadline and goes
    /// on to Phase 3a, whose commit gate rolls back any transaction of it
    /// still running (its interrupts stop the statements). A row not
    /// written by then is lost; a span still open the next start closes,
    /// as it does after an unexpected termination.
    pub(super) async fn stop(self: &Arc<Self>, product: &Arc<Product>) {
        let now = self.now();
        let mono = self.elapsed();
        self.change(|inner| {
            let live: Vec<(PubKey, Publication)> = inner.publications.drain().collect();
            for (key, publication) in live {
                inner.queue(Row::stream_end(key, &publication, mono));
            }
        });
        let state = self.clone();
        let prod = product.clone();
        let deadline = tokio::time::Instant::now() + STOP_WAIT;
        let work_deadline = deadline.into_std();
        let flushed = tokio::time::timeout_at(
            deadline,
            product.with_shutdown_write_db(STOP_WAIT, move |db| {
                state.pause("stop_flush");
                // The allocator closes: no value is issued from here on, and
                // the reserved mark comes down to the first one never issued
                // (the next start's floor), so an idle run does not use up a
                // whole block of the safe-integer range (WP14). A mark that
                // fails to come down stays higher, which is safe.
                // A refill that committed before this cannot raise the limit
                // again afterwards (`Allocator::closed`).
                let unissued = state.close_allocator();
                let mut rooms = Vec::new();
                let mut flushed = state.flush_rows(db, Some(work_deadline), &mut rooms);
                if flushed.is_ok() && Instant::now() < work_deadline && state.lock().rows.is_empty() {
                    match history::close_open_voice_activity(db, now) {
                        Ok(closed) => rooms.extend(closed),
                        Err(error) => flushed = Err(error),
                    }
                }
                if Instant::now() < work_deadline {
                    let lowered = db.execute(
                        "UPDATE voice_preview_counter SET reserved = min(reserved, ?1) WHERE id = 1",
                        [unissued as i64],
                    );
                    if let Err(error) = lowered
                        && flushed.is_ok()
                    {
                        flushed = Err(error.into());
                    }
                }
                // Published on the writer, in commit order (WP14).
                prod.emit_committed(with_change_seqs(db, rooms)?.into_iter().map(
                    |(channel_id, change_seq)| ServerEvent::Chat {
                        channel_id,
                        change_seq,
                    },
                ));
                flushed
            }),
        )
        .await;
        match flushed {
            Ok(Ok(())) => {}
            Ok(Err(error)) => log_failure("voice activity at stop", &error),
            Err(_) => eprintln!(
                "voice preview: the activity rows were not all written by the stop's deadline;                  the next start closes what is left"
            ),
        }
    }
}

/// The first [`MAX_STILLS`] unpaused root publications of `room` whose
/// publisher has consented, in publication order.
fn eligible<'a>(inner: &'a Inner, room: i64, view: &'a LiveView) -> impl Iterator<Item = PubKey> + 'a {
    view.roots
        .iter()
        .filter(move |(member, .., paused)| !paused && inner.consent.contains(&(*member, room)))
        .take(MAX_STILLS)
        .map(move |(member, track, generation, _, _)| (room, *member, *track, *generation))
}

/// Root publications and viewer counts (C5) of `room` from the live peers.
/// A viewer is a live receive peer (a watch connection that is receiving,
/// not a host rendition worker); a peer watching a rendition counts for its
/// source; a member counts once per publication however many peers they have.
/// With `sessions` (streaming v1) a viewer is instead a distinct remote
/// authenticated session: each session counts once, and the publishing
/// session's own receivers (a local preview) never count.
pub(super) fn live_view(peers: &HashMap<usize, Live>, room: i64, sessions: bool) -> LiveView {
    let open = |p: &&Live| p.channel == room && p.connection.close_reason().is_none();
    let mut roots: Vec<(&Live, u8)> = peers
        .values()
        .filter(open)
        .filter_map(|p| match p.track {
            Some((id, "video")) if p.rendition_of.is_none() && !p.worker => Some((p, id)),
            _ => None,
        })
        .collect();
    roots.sort_by_key(|(p, id)| (p.joined_us, *id));
    // Each video track in the room (root or rendition) and the root it serves.
    let serves: HashMap<u8, ((i64, u8, u64), &str)> = peers
        .values()
        .filter(open)
        .filter_map(|p| match p.track {
            Some((id, "video")) => {
                let root_track = p.rendition_of.unwrap_or(id);
                // A track id is unique in a room; a rendition worker's own
                // session need not be the publisher's.
                let root = roots
                    .iter()
                    .find(|(_, t)| *t == root_track)
                    .map(|(r, t)| ((r.member, *t, r.generation), r.session.as_str()))?;
                Some((id, root))
            }
            _ => None,
        })
        .collect();
    type RootKey = (i64, u8, u64);
    type WatcherSet<'a> = BTreeSet<(i64, &'a str)>;
    let mut watchers: BTreeMap<RootKey, WatcherSet<'_>> = roots
        .iter()
        .map(|(p, id)| ((p.member, *id, p.generation), BTreeSet::new()))
        .collect();
    let mut copies: BTreeMap<RootKey, usize> = BTreeMap::new();
    for viewer in peers.values().filter(open).filter(|p| p.receiving && !p.worker) {
        for (root, id) in &roots {
            if viewer.watching.contains(id) {
                *copies.entry((root.member, *id, root.generation)).or_default() += 1;
            }
        }
        for track in &viewer.watching {
            if let Some((root, publisher)) = serves.get(track)
                && let Some(set) = watchers.get_mut(root)
            {
                if !sessions {
                    set.insert((viewer.member, ""));
                } else if viewer.session != *publisher {
                    set.insert((viewer.member, viewer.session.as_str()));
                }
            }
        }
    }
    LiveView {
        roots: roots
            .iter()
            .map(|(p, id)| (p.member, *id, p.generation, p.title.clone(), p.paused))
            .collect(),
        viewers: watchers.into_iter().map(|(k, v)| (k, v.len())).collect(),
        copies,
    }
}

/// Add `viewers` and `title` to the root video tracks of a presence reply.
pub(super) fn annotate_tracks(tracks: &mut [Value], view: &LiveView) {
    for track in tracks.iter_mut() {
        if track["kind"] != "video" || !track["rendition_of"].is_null() {
            continue;
        }
        let (Some(member), Some(id), Some(generation)) = (
            track["member_id"].as_i64(),
            track["track"].as_u64(),
            track["generation"].as_u64(),
        ) else {
            continue;
        };
        let Ok(id) = u8::try_from(id) else { continue };
        let Some((_, _, _, title, _)) = view
            .roots
            .iter()
            .find(|(m, t, g, _, _)| *m == member && *t == id && *g == generation)
        else {
            continue;
        };
        if let Some(title) = title {
            track["title"] = title.clone().into();
        }
        track["viewers"] = view
            .viewers
            .get(&(member, id, generation))
            .copied()
            .unwrap_or(0)
            .into();
    }
}

/// Room-wide presence content for the revision hash: tracks in a stable
/// order without the caller's own bandwidth allocation.
pub(super) fn room_wide(reply: &Value) -> Value {
    let mut tracks: Vec<Value> = reply["tracks"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|mut t| {
            if let Some(o) = t.as_object_mut() {
                o.remove("allocation");
            }
            t
        })
        .collect();
    tracks.sort_by_key(|t| t.to_string());
    json!({"members": reply["members"], "voice_members": reply["voice_members"],
        "tracks": tracks, "soundboards": reply["soundboards"]})
}

/// Validate a publication title from a publish request.
pub(super) fn check_title(title: &str) -> Result<()> {
    if title.is_empty() || title.chars().count() > TITLE_CHARS || title.chars().any(char::is_control) {
        return Err(invalid());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(marker: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![0xff, marker];
        out.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
        out.extend_from_slice(body);
        out
    }

    fn sof(marker: u8, w: u16, h: u16) -> Vec<u8> {
        let mut body = vec![8];
        body.extend_from_slice(&h.to_be_bytes());
        body.extend_from_slice(&w.to_be_bytes());
        body.extend_from_slice(&[1, 1, 0x11, 0]);
        segment(marker, &body)
    }

    fn jpeg(parts: &[Vec<u8>]) -> Vec<u8> {
        let mut out = vec![0xff, 0xd8];
        for part in parts {
            out.extend_from_slice(part);
        }
        out
    }

    #[test]
    fn jpeg_walk_case_by_case() {
        let sos = segment(0xda, &[1, 1, 0, 0, 0x3f, 0]);
        let data = vec![0x12, 0x34, 0xff, 0x00, 0x56, 0xff, 0xd0, 0x78];
        let eoi = vec![0xff, 0xd9];
        let good = jpeg(&[sof(0xc0, 320, 180), sos.clone(), data.clone(), eoi.clone()]);
        assert_eq!(jpeg_size(&good), Some((320, 180)));
        let progressive = jpeg(&[
            sof(0xc2, 160, 90),
            sos.clone(),
            data.clone(),
            sos.clone(),
            data.clone(),
            eoi.clone(),
        ]);
        assert_eq!(jpeg_size(&progressive), Some((160, 90)));
        // A stuffed FF00 alone is one byte of entropy-coded data.
        let stuffed = jpeg(&[sof(0xc0, 320, 180), sos.clone(), vec![0xff, 0x00], eoi.clone()]);
        assert_eq!(jpeg_size(&stuffed), Some((320, 180)));
        // No scan, a scan before the frame header, two frame headers, a scan
        // with no entropy-coded data, a scan of only a fill byte, a scan of
        // only a restart marker, no EOI, bytes after EOI, a restart marker
        // outside a scan, an extended-sequential frame (SOF1).
        for bad in [
            jpeg(&[sof(0xc0, 320, 180), eoi.clone()]),
            jpeg(&[sos.clone(), data.clone(), sof(0xc0, 320, 180), eoi.clone()]),
            jpeg(&[sof(0xc0, 320, 180), sof(0xc0, 320, 180), sos.clone(), data.clone(), eoi.clone()]),
            jpeg(&[sof(0xc0, 320, 180), sos.clone(), eoi.clone()]),
            jpeg(&[sof(0xc0, 320, 180), sos.clone(), vec![0xff], eoi.clone()]),
            jpeg(&[sof(0xc0, 320, 180), sos.clone(), vec![0xff, 0xd0], eoi.clone()]),
            jpeg(&[sof(0xc0, 320, 180), sos.clone(), data.clone()]),
            [good.clone(), vec![0]].concat(),
            jpeg(&[sof(0xc0, 320, 180), vec![0xff, 0xd0], sos.clone(), data.clone(), eoi.clone()]),
            jpeg(&[sof(0xc1, 320, 180), sos.clone(), data.clone(), eoi.clone()]),
        ] {
            assert_eq!(jpeg_size(&bad), None, "{bad:02x?}");
        }
        let big = jpeg(&[sof(0xc0, 321, 180), sos.clone(), data.clone(), eoi.clone()]);
        assert!(valid_still(&STANDARD.encode(&big)).is_none());
        assert!(valid_still(&STANDARD.encode(&good)).is_some());
        assert!(valid_still("not base64!").is_none());
    }

    #[test]
    fn allocator_issues_only_reserved_safe_values() {
        let mut alloc = Allocator {
            next: MAX_SAFE - 2,
            limit: MAX_SAFE,
            block: 8,
            refilling: false,
            held: 0,
            closed: false,
        };
        assert_eq!(alloc.issue(), Some(MAX_SAFE - 2));
        assert_eq!(alloc.issue(), Some(MAX_SAFE - 1));
        assert_eq!(alloc.issue(), None, "never past the reservation");
        assert!(!alloc.refill_due(), "nothing to reserve above 2^53 - 1");
    }

    #[test]
    fn allocator_keeps_held_values_for_their_joins() {
        let mut alloc = Allocator {
            next: 10,
            limit: 12,
            block: 8,
            refilling: true,
            held: 0,
            closed: false,
        };
        assert!(alloc.hold());
        assert_eq!(alloc.issue(), Some(10));
        assert_eq!(alloc.issue(), None, "the last value is held");
        assert!(!alloc.has(1));
        assert!(!alloc.hold(), "nothing left to hold");
        assert_eq!(alloc.issue_held(), 11);
        assert!(!alloc.hold() && alloc.issue().is_none());
        let mut alloc = Allocator {
            next: 10,
            limit: 12,
            block: 8,
            refilling: true,
            held: 0,
            closed: false,
        };
        assert!(alloc.hold());
        alloc.release();
        assert_eq!((alloc.issue(), alloc.issue()), (Some(10), Some(11)), "a released hold");
    }

    /// A state with nothing in it and the allocator at `next` of `limit`.
    fn bare_state(next: u64, limit: u64) -> Arc<State> {
        let (wake, _) = tokio::sync::watch::channel(0);
        Arc::new(State {
            inner: Mutex::new(Inner {
                alloc: Allocator {
                    next,
                    limit,
                    block: 8,
                    refilling: true,
                    held: 0,
                    closed: false,
                },
                rooms: HashMap::new(),
                occupancies: HashMap::new(),
                consent: HashSet::new(),
                stills: HashMap::new(),
                uploads: HashMap::new(),
                publications: HashMap::new(),
                log: VecDeque::new(),
                log_floor: 0,
                top: 0,
                dirty: BTreeSet::new(),
                rows: VecDeque::new(),
                rows_dropped: 0,
                decoder_reports: 0,
            }),
            levels: Mutex::default(),
            clock: Arc::new(|| 0),
            elapsed: Arc::new(|| 0),
            still_bytes: Arc::default(),
            wake,
            refill_due: tokio::sync::Notify::new(),
            rows_due: tokio::sync::Notify::new(),
            pause: None,
            count_sessions: false,
            decoder_reports: Arc::default(),
        })
    }

    #[test]
    fn old_still_uploads_cannot_refill_a_switched_publication() {
        let state = bare_state(10, 100);
        let key = (3, 7, 11, 1);
        let mut view = LiveView::default();
        view.roots.push((7, 11, 1, None, false));
        state.publication_started(key, None);
        state.lock().consent.insert((7, 3));
        let presence = state.presence(3, 7, &[], &view, &json!({}), &BTreeSet::new()).unwrap();
        assert_eq!(presence["version"], 1);
        assert_eq!(presence["source_revisions"], true);
        let picture = |jpeg: &str| Still {
            jpeg: jpeg.to_owned(), bytes: 3, captured_at: 0, captured_mono: 0,
        };
        let apply = |source, image, now| state.change(|inner| {
            inner.apply_still(key, source, image, now, &state.still_bytes)
        });
        let old = serde_json::from_value::<Command>(json!({
            "op":"put_still","channel":3,"track":11,"generation":1,"jpeg":"YWJj"
        })).unwrap();
        let Command::PutStill { source, .. } = old else { unreachable!() };
        assert_eq!(source, 0);
        apply(source, Some(picture("old")), 1).unwrap();
        let before = state.stills_reply(3, &view, None).unwrap();
        assert_eq!(before["stills"][0]["jpeg"], "old");
        // Request A has passed validation but has yet to reach the writer.
        let in_flight = || apply(source, Some(picture("late")), 3);
        apply(1, None, 2).unwrap();
        let blank = state.stills_reply(3, &view, None).unwrap();
        assert_ne!(blank["preview_rev"], before["preview_rev"]);
        assert_eq!(blank["stills"], json!([]));
        assert_eq!(state.still_bytes.load(Ordering::Relaxed), 0);
        assert!(in_flight().is_err());
        apply(1, Some(picture("new")), 4).unwrap(); // no ten-second wait
        let current = state.stills_reply(3, &view, None).unwrap();
        assert_eq!(current["stills"][0]["jpeg"], "new");
        for repeat in [0, 1] {
            apply(repeat, None, 5).unwrap();
            assert_eq!(state.stills_reply(3, &view, None).unwrap(), current);
            assert!(apply(1, Some(picture("again")), 5).unwrap_err().is::<RateLimited>());
        }
        // Late bytes are rejected even when the ordinary upload slot is free.
        assert!(apply(0, Some(picture("late")), 20_000).is_err());
        assert_eq!(state.still_bytes.load(Ordering::Relaxed), 3);
        state.publication_ended(key);
        assert!(apply(1, Some(picture("ended")), 20_001).is_err());
        assert_eq!(state.still_bytes.load(Ordering::Relaxed), 0);
        state.publication_started(key, None);
        apply(0, Some(picture("fresh")), 20_002).unwrap();
    }

    #[test]
    fn implicit_and_explicit_source_changes_share_a_limit_and_fail_closed() {
        for implicit in [true, false] {
            let state = bare_state(10, 100);
            let key = (3, 7, 11, 1);
            state.publication_started(key, None);
            let mut inner = state.lock();
            let picture = || Still { jpeg: "image".into(), bytes: 3, captured_at: 0, captured_mono: 0 };
            let mut apply = |source, image, now| {
                inner.apply_still(key, source, image, now, &state.still_bytes)
            };
            apply(0, Some(picture()), 0).unwrap();
            apply(1, None, 1).unwrap();
            apply(1, Some(picture()), 2).unwrap();
            assert!(apply(2, implicit.then(picture), 3).unwrap_err().is::<RateLimited>());
            assert_eq!(state.still_bytes.load(Ordering::Relaxed), 0);
            assert!(apply(1, Some(picture()), 4).is_err());
            apply(2, None, 5).unwrap();
            assert!(apply(2, Some(picture()), 1 + STILL_UPLOAD_MS).unwrap_err().is::<RateLimited>());
            apply(2, Some(picture()), 2 + STILL_UPLOAD_MS).unwrap();
            assert!(apply(MAX_SAFE + 1, None, 20_000).is_err());
            apply(MAX_SAFE, None, 20_000).unwrap();
            assert!(apply(MAX_SAFE - 1, Some(picture()), 30_000).is_err());
        }
        let mut cmd = json!({"op":"still_source","channel":3,"track":11,"generation":1,"source":1});
        assert!(matches!(serde_json::from_value::<Command>(cmd.clone()), Ok(Command::StillSource { source: 1, .. })));
        for source in [json!(-1), json!(0.5), json!(null), json!("1")] {
            cmd["source"] = source;
            assert!(serde_json::from_value::<Command>(cmd.clone()).is_err());
        }
        cmd.as_object_mut().unwrap().remove("source");
        assert!(serde_json::from_value::<Command>(cmd).is_err());
    }

    #[test]
    fn room_stills_can_exclude_the_callers_own_capture() {
        let state = bare_state(10, 100);
        let mut view = LiveView::default();
        for (member, track) in [(7, 11), (8, 12), (7, 13)] {
            view.roots.push((member, track, 1, None, false));
            let mut inner = state.lock();
            inner.consent.insert((member, 3));
            inner.stills.insert(
                (3, member, track, 1),
                Still { jpeg: format!("image{track}"), bytes: 0, captured_at: 0, captured_mono: 0 },
            );
        }
        let all = state.stills_reply(3, &view, None).unwrap();
        let remote = state.stills_reply(3, &view, Some(7)).unwrap();
        assert_eq!(all["stills"].as_array().unwrap().len(), 3);
        assert_eq!(remote["stills"], json!([all["stills"][1]]));
        assert_eq!(remote["preview_rev"], all["preview_rev"]);
    }

    /// WP14 item 13. With the allocator dry, a renewal keeps its occupancy
    /// without a held value only when nothing can end that occupancy before
    /// the heartbeat reaches it. An open microphone of the member in the
    /// room can (its admission reports it after the gate, then its close
    /// ends the occupancy), so that join is refused before its lease
    /// commits instead of committing and then answering `server_busy`.
    #[test]
    fn a_join_a_live_microphone_may_end_needs_a_value() {
        let state = bare_state(10, 10);
        state.lock().occupancies.insert(
            (7, 3),
            Occupancy {
                id: 9,
                client: Some("web".into()),
                muted: None,
                session: None,
                lease_hash: None,
                decoders: None,
                lease_seen: Some(0),
                mics: BTreeSet::new(),
                since: Instant::now(),
            },
        );
        let kept = state.hold_join(3, "s", "web", Some(7), 0, false).expect("kept");
        assert!(!kept.is_held(), "a renewal with nothing to end it needs no value");
        let refused = state
            .hold_join(3, "s", "web", Some(7), 0, true)
            .err()
            .expect("a live microphone may end the occupancy: refused before commit");
        assert_eq!(refused.to_string(), "server busy");
        // With a value left the join holds it either way.
        let state = bare_state(10, 12);
        assert!(state.hold_join(3, "s", "web", Some(7), 0, true).expect("held").is_held());
    }

    /// WP14 round 2, blocker 12. A refill commits its reservation, and
    /// before its continuation applies the new limit, the clean stop closes
    /// the allocator and persists the first unissued value as the next
    /// start's floor. The continuation then runs: the limit stays closed, a
    /// room waiting for a value gets none, and nothing issues at or above
    /// the floor.
    #[test]
    fn a_refill_finishing_after_the_stop_cannot_reopen_the_allocator() {
        let state = bare_state(10, 12);
        state.lock().dirty.insert(5);
        let committed_target = 20;
        let floor = state.close_allocator();
        assert_eq!(floor, 10, "the first value never issued");
        state.refill_applied(committed_target);
        let mut inner = state.lock();
        assert_eq!(inner.alloc.limit, floor, "the refill reopened the allocator");
        assert!(
            inner.log.iter().all(|&(seq, _)| seq < floor),
            "issued {:?} at or above the persisted floor {floor}",
            inner.log
        );
        assert!(inner.dirty.contains(&5), "the waiting room still waits");
        assert_eq!(inner.alloc.issue(), None);
        assert!(!inner.alloc.refill_due(), "no refill after the stop");
    }
}
