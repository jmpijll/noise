//! Streaming v1 host transport (UX work package 8, "Host transport" in
//! `docs/ux-hillclimb/IMPLEMENTATION.md`): `streaming_version` in presence,
//! the `streaming` area (`report_decoders`, `set_publication`,
//! `set_paused`, `end_publication`, `preview`),
//! the allocator projection and the publisher-only allocation.
//!
//! Enabled by default unless `NOISE_STREAMING_V1=0` ([`ENV`]) and needs
//! room previews (on unless `NOISE_VOICE_PREVIEW=0`): decoder reports are
//! bound to the WP7 voice lease (occupancy id and client) and the
//! projection's assumed viewers are the occupants' lease sessions. With
//! either flag set to `0` the host builds no [`State`] and answers every
//! request as before.
//!
//! **Allocation.** There is one allocator, `Bandwidth` (`src/bandwidth.rs`).
//! A committed target goes through `Bandwidth::commit`, which the relay's
//! own `offer` then honours; the projection is `Bandwidth::project`, the
//! same allocation over one snapshot of every live target and receiver
//! binding with the proposal's copies added.
//!
//! **Decoder reports** live in the WP7 occupancy they were made on
//! (`voice_preview`), stored in one step with the exact lease check, and
//! end with it: a leave, a rejoin, a session handoff, a sign-out, a lapse.
//!
//! **Writes** (`set_publication`, `report_decoders`) check and validate on
//! a read slot, then make the change on the SQLite writer (with the host's
//! `changes` lock) right after a fresh access check. A revocation commits
//! on the writer too, and closes media under `changes` before it lets the
//! writer go: so it either committed before the check (which then refuses)
//! or commits after the change (and its cleanup then ends the publication
//! or lease). No write takes a permission decision across a revocation.
//!
//! **Stop wins.** `end_publication` closes the caller's own root (and the
//! game audio bound to it) on the writer under `changes` and the live lock,
//! the same boundary as `set_publication`, so a `set_publication` for that
//! generation that has not changed anything yet is refused. It answers once
//! the root's tracks and audio lane are free, and answers `{}` for a root
//! that is not (or no longer) the caller's.
//!
//! **Locks.** `State::grants` is a leaf: never held across `.await`, a
//! database call or another lock. The projection takes `Product::live`,
//! then `Product::bandwidth` (the host's order).
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Result, anyhow};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Live, Product, ServerEvent, access, forbidden, invalid_request as invalid, voice_preview};
use crate::{accounts, bandwidth::Viewer};

mod telemetry;

/// Streaming v1 toggle. On by default (when room previews are on); only the
/// exact value `"0"` turns streaming v1 off (unset, empty, `"1"`, or any other
/// value keeps it on).
pub const ENV: &str = "NOISE_STREAMING_V1";

/// Supported decoder report codecs and report states. The sender ranks them.
const CODECS: [&str; 5] = ["av1", "h264", "vp9", "vp8", "h265"];
const STATES: [&str; 4] = ["hardware", "software", "unsupported", "unknown"];
/// Bounds of a requested rate (decimal kbps) and a projected picture.
const MAX_KBPS: u64 = 1_000_000;
const MAX_WIDTH: u64 = 7680;
const MAX_HEIGHT: u64 = 4320;
const MAX_FPS: u64 = 120;
/// WP7's occupant and root publication bounds.
const MAX_OCCUPANTS: usize = 128;
const MAX_ROOTS: usize = 4;
/// The proposal's key in the projection: no room has this id.
const PROPOSAL: (i64, u8) = (i64::MIN, 0);
/// How long `end_publication` waits for its closed media to leave.
const END_WAIT: Duration = Duration::from_secs(2);
/// Grant changes are coalesced to one room invalidation per interval.
pub(super) const GRANT_SETTLE: Duration = Duration::from_millis(100);

/// `streaming` area operations. Every field but `channel` is checked by
/// hand after the room's access, so a refusal of the room, session or pin
/// comes first, as the host's own presence answers it.
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Command {
    ReportQuality {
        channel: i64,
        track: u8,
        generation: u64,
        sample: telemetry::Sample,
    },
    ReportDecoders {
        channel: i64,
        #[serde(default)]
        occupancy: Value,
        #[serde(default)]
        client_id: Value,
        #[serde(default)]
        reports: Value,
    },
    SetPublication {
        channel: i64,
        #[serde(default)]
        track: Value,
        #[serde(default)]
        generation: Value,
        #[serde(default)]
        title: Value,
        #[serde(default)]
        requested_kbps: Value,
    },
    SetPaused {
        channel: i64,
        #[serde(default)]
        track: Value,
        #[serde(default)]
        generation: Value,
        #[serde(default)]
        paused: Value,
    },
    EndPublication {
        channel: i64,
        #[serde(default)]
        track: Value,
        #[serde(default)]
        generation: Value,
    },
    Preview {
        channel: i64,
        #[serde(default)]
        requested_kbps: Value,
        #[serde(default)]
        codec: Value,
        #[serde(default)]
        width: Value,
        #[serde(default)]
        height: Value,
        #[serde(default)]
        fps: Value,
    },
}

/// A JSON integer in `1..=max`, or `None`.
fn bounded(value: &Value, max: u64) -> Option<u64> {
    value.as_u64().filter(|v| (1..=max).contains(v))
}

/// A publication id field: `Ok(Some)` for a value that may name one,
/// `Ok(None)` for an integer that names none (negative or too large), and
/// `invalid_request` for anything that is not an integer.
fn publication_id(value: &Value) -> Result<Option<u64>> {
    match value {
        Value::Number(n) if n.is_u64() => Ok(n.as_u64()),
        Value::Number(n) if n.is_i64() => Ok(None),
        _ => Err(invalid()),
    }
}

/// `(track, generation, requested_kbps, effective_kbps)` for one root video publication.
type RoomGrant = (u8, u64, u32, u32);

pub(super) struct State {
    samples: Mutex<telemetry::History>,
    /// Per room, the grants last announced: (track, generation, requested,
    /// effective) for each root video publication.
    grants: Mutex<HashMap<i64, Vec<RoomGrant>>>,
}

/// A root video publication in a room, for the projection.
struct Root {
    member: i64,
    track: u8,
    generation: u64,
}

impl State {
    pub(super) fn new() -> Self {
        Self {
            samples: Mutex::default(),
            grants: Mutex::default(),
        }
    }

    pub(super) async fn request(
        self: &Arc<Self>,
        product: &Arc<Product>,
        session: Option<String>,
        command: Command,
    ) -> Result<Value> {
        let session = session.ok_or(accounts::Denied::Unauthenticated)?;
        let preview = product
            .preview
            .clone()
            .ok_or_else(|| anyhow!("invalid request"))?;
        match command {
            Command::ReportQuality { channel, track, generation, sample } => {
                self.report_quality(product, session, channel, track, generation, sample).await
            }
            Command::ReportDecoders {
                channel,
                occupancy,
                client_id,
                reports,
            } => {
                let prod = product.clone();
                let token = session.clone();
                let lease = preview.clone();
                let (member, id, client, states) = product
                    .with_read_db(move |db| {
                        let member = access(db, &token, channel)?;
                        let viewer = Viewer::session(&token);
                        // The exact lease: session, member, room, occupancy
                        // and client.
                        let (Some(id), Some(client)) = (occupancy.as_u64(), client_id.as_str()) else {
                            return Err(forbidden());
                        };
                        let current = lease.lease(channel, member, prod.now_ms()).is_some_and(
                            |(lease, owner, lease_session)| {
                                lease == id
                                    && owner.as_deref() == Some(client)
                                    && lease_session == Some(viewer)
                            },
                        );
                        if !current {
                            return Err(forbidden());
                        }
                        let states = decoder_reports(&reports)?;
                        lease.pause("streaming_write");
                        Ok((member, id, client.to_owned(), states))
                    })
                    .await?;
                let prod = product.clone();
                product
                    .with_write_db(move |db| {
                        // The write boundary (see the module notes): on the
                        // writer, so no revocation commits between the
                        // access check and the store.
                        let _changes = prod.lock_changes();
                        access(db, &session, channel)?;
                        preview.pause("streaming_checked");
                        let viewer = Viewer::session(&session);
                        if !preview.report_decoders(channel, member, id, &client, viewer, states, prod.now_ms()) {
                            return Err(forbidden());
                        }
                        Ok(json!({}))
                    })
                    .await
            }
            Command::SetPublication {
                channel,
                track,
                generation,
                title,
                requested_kbps,
            } => {
                let prod = product.clone();
                let token = session.clone();
                let paused = preview.clone();
                let (track, generation, title, kbps) = product
                    .with_read_db(move |db| {
                        access(db, &token, channel)?;
                        let (track, generation) = (publication_id(&track)?, publication_id(&generation)?);
                        let (Some(track), Some(generation)) = (track, generation) else {
                            return Err(forbidden());
                        };
                        let Ok(track) = u8::try_from(track) else {
                            return Err(forbidden());
                        };
                        let owns = |peers: &HashMap<usize, Live>| {
                            peers.values().any(|p| owns_root(p, &token, channel, track, generation))
                        };
                        if !owns(&prod.live.lock().unwrap()) {
                            return Err(forbidden());
                        }
                        let title = title.as_str().ok_or_else(invalid)?;
                        voice_preview::check_title(title)?;
                        let kbps = bounded(&requested_kbps, MAX_KBPS).ok_or_else(invalid)? as u32;
                        paused.pause("streaming_write");
                        Ok((track, generation, title.to_owned(), kbps))
                    })
                    .await?;
                let prod = product.clone();
                product
                    .with_write_db(move |db| {
                        // The write boundary (see the module notes): on the
                        // writer, a fresh access check (no revocation can
                        // commit until this write is done), then ownership
                        // under the live lock (a publication that ended or
                        // was replaced meanwhile gets nothing), then the
                        // change.
                        let _changes = prod.lock_changes();
                        access(db, &session, channel)?;
                        preview.pause("streaming_checked");
                        let mut peers = prod.live.lock().unwrap();
                        let Some(peer) = peers
                            .values_mut()
                            .find(|p| owns_root(p, &session, channel, track, generation))
                        else {
                            return Err(forbidden());
                        };
                        peer.title = Some(title);
                        prod.bandwidth.lock().unwrap().commit(channel, track, kbps);
                        Ok(())
                    })
                    .await?;
                self.announce(product, channel);
                Ok(json!({}))
            }
            Command::SetPaused {
                channel,
                track,
                generation,
                paused,
            } => {
                let prod = product.clone();
                let token = session.clone();
                let pause_gate = preview.clone();
                let (track, generation, paused) = product
                    .with_read_db(move |db| {
                        let member = access(db, &token, channel)?;
                        let Some(track) = publication_id(&track)? else {
                            return Err(forbidden());
                        };
                        let Ok(track) = u8::try_from(track) else {
                            return Err(forbidden());
                        };
                        let requested_generation = if generation.is_null() {
                            None
                        } else {
                            let Some(generation) = publication_id(&generation)? else {
                                return Err(forbidden());
                            };
                            Some(generation)
                        };
                        let live_generation = {
                            let peers = prod.live.lock().unwrap();
                            peers
                                .values()
                                .find(|p| {
                                    p.member == member
                                        && owns_root_matching(
                                            p,
                                            &token,
                                            channel,
                                            track,
                                            requested_generation,
                                        )
                                })
                                .map(|p| p.generation)
                        };
                        let Some(generation) = live_generation else {
                            return Err(forbidden());
                        };
                        let paused = paused.as_bool().ok_or_else(invalid)?;
                        pause_gate.pause("streaming_write");
                        Ok((track, generation, paused))
                    })
                    .await?;
                let prod = product.clone();
                let changed = product
                    .with_write_db(move |db| {
                        // The write boundary (see the module notes): on the
                        // writer, a fresh access check (no revocation can
                        // commit until this write is done), then ownership
                        // under the live lock pinned to the exact generation
                        // (a publication that ended or was replaced meanwhile
                        // gets nothing), then the state update and preview
                        // still eviction while still holding `live`.
                        let _changes = prod.lock_changes();
                        let member = access(db, &session, channel)?;
                        preview.pause("streaming_checked");
                        let mut peers = prod.live.lock().unwrap();
                        let Some(peer) = peers.values_mut().find(|p| {
                            p.member == member && owns_root(p, &session, channel, track, generation)
                        }) else {
                            return Err(forbidden());
                        };
                        let changed = peer.paused != paused;
                        peer.paused = paused;
                        let evicted =
                            paused && preview.evict_still((channel, member, track, generation));
                        Ok(changed || evicted)
                    })
                    .await?;
                if changed {
                    self.announce(product, channel);
                }
                Ok(json!({}))
            }
            Command::EndPublication {
                channel,
                track,
                generation,
            } => {
                let prod = product.clone();
                let closed = product
                    .with_write_db(move |db| {
                        // Access first, then the fields (`set_publication`'s
                        // precedence); then the set_publication boundary.
                        let _changes = prod.lock_changes();
                        access(db, &session, channel)?;
                        let (track, generation) = (publication_id(&track)?, publication_id(&generation)?);
                        let (Some(track), Some(generation)) = (track, generation) else {
                            return Ok(Vec::new());
                        };
                        let Ok(track) = u8::try_from(track) else {
                            return Ok(Vec::new());
                        };
                        let peers = prod.live.lock().unwrap();
                        let Some((&root, _)) = peers
                            .iter()
                            .find(|(_, p)| owns_root(p, &session, channel, track, generation))
                        else {
                            return Ok(Vec::new());
                        };
                        // The root and what it holds open on its own behalf:
                        // its game audio (on the reserved lane) and its
                        // renditions.
                        let ended: Vec<usize> = peers
                            .iter()
                            .filter(|(id, p)| **id == root || p.source_registration == Some(root))
                            .map(|(&id, _)| id)
                            .collect();
                        for id in &ended {
                            peers[id].connection.close(0u8.into(), b"publication ended");
                        }
                        Ok(ended)
                    })
                    .await?;
                // Answer when the tracks and lane are free: each closed peer
                // leaves `live` (and the relay) as its media task ends.
                let deadline = tokio::time::Instant::now() + END_WAIT;
                while !closed.is_empty() && tokio::time::Instant::now() < deadline {
                    if !closed.iter().any(|id| product.live.lock().unwrap().contains_key(id)) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Ok(json!({}))
            }
            Command::Preview {
                channel,
                requested_kbps,
                codec,
                width,
                height,
                fps,
            } => {
                let prod = product.clone();
                let token = session.clone();
                let state = self.clone();
                product
                    .with_read_db(move |db| {
                        let member = access(db, &token, channel)?;
                        let requested = bounded(&requested_kbps, MAX_KBPS).ok_or_else(invalid)? as u32;
                        let codec = codec
                            .as_str()
                            .and_then(|c| CODECS.iter().find(|k| **k == c))
                            .copied()
                            .ok_or_else(invalid)?;
                        if bounded(&width, MAX_WIDTH).is_none()
                            || bounded(&height, MAX_HEIGHT).is_none()
                            || bounded(&fps, MAX_FPS).is_none()
                        {
                            return Err(invalid());
                        }
                        let occupants = prod.room_voice_members(db, channel)?;
                        let reply =
                            state.projection(&prod, &preview, channel, member, requested, codec, &occupants);
                        // Authorised against the committed state as the
                        // reply leaves, not only as it began.
                        access(db, &token, channel)?;
                        Ok(reply)
                    })
                    .await
            }
        }
    }

    /// The `preview` reply: the allocator now and with the proposal, from
    /// one snapshot of the live targets and receiver bindings.
    #[allow(clippy::too_many_arguments)]
    fn projection(
        &self,
        product: &Product,
        preview: &voice_preview::State,
        channel: i64,
        caller: i64,
        requested: u32,
        codec: &str,
        occupants: &[i64],
    ) -> Value {
        let leases = preview.leases(channel, product.now_ms());
        let remote: Vec<i64> = occupants
            .iter()
            .take(MAX_OCCUPANTS)
            .copied()
            .filter(|&m| m != caller)
            .collect();
        let session_of = |member: i64| leases.get(&member).and_then(|l| l.session);
        let peers = product.live.lock().unwrap();
        // Root video publications in the room, by publisher, then track.
        let mut roots: Vec<Root> = peers
            .values()
            .filter(|p| {
                p.channel == channel
                    && p.connection.close_reason().is_none()
                    && p.rendition_of.is_none()
                    && !p.worker
                    && matches!(p.track, Some((_, "video")))
            })
            .map(|p| Root {
                member: p.member,
                track: p.track.map(|(id, _)| id).unwrap_or_default(),
                generation: p.generation,
            })
            .collect();
        roots.sort_by_key(|r| (r.member, r.track));
        let publishers: BTreeSet<i64> = roots.iter().map(|r| r.member).collect();
        let visible = &roots[..roots.len().min(MAX_ROOTS)];
        // The proposal's audience: one copy for each other non-publishing
        // occupant's lease session, by member id.
        let mut assumed: Vec<(i64, Viewer)> = remote
            .iter()
            .filter(|m| !publishers.contains(m))
            .filter_map(|&m| Some((m, session_of(m)?)))
            .collect();
        assumed.sort_by_key(|(m, _)| *m);
        let copies: Vec<(Viewer, (i64, u8))> =
            assumed.iter().map(|(_, s)| (*s, PROPOSAL)).collect();
        // The consequence: one more copy for the lowest-id other publisher
        // with a voice lease (root ties broken by track).
        let extra = visible
            .iter()
            .find_map(|r| (remote.contains(&r.member)).then_some(r.member).zip(session_of(r.member)));
        let mut scenarios = vec![copies.clone()];
        if let Some((_, session)) = extra {
            let mut more = copies;
            more.push((session, PROPOSAL));
            scenarios.push(more);
        }
        // Viewers as presence counts them (distinct remote sessions with a
        // live receiver of the root or one of its renditions); copies are
        // the root's live receiver bindings. A receive leg that is not
        // receiving (an answered browser offer that never connected) or
        // closed is neither, and costs nothing in the allocation below.
        let view = voice_preview::live_view(&peers, channel, true);
        let idle: HashSet<usize> = peers
            .iter()
            .filter(|(_, p)| !p.receiving || p.connection.close_reason().is_some())
            .map(|(&id, _)| id)
            .collect();
        let bandwidth = product.bandwidth.lock().unwrap();
        let results = bandwidth.project((PROPOSAL, requested), &scenarios, &idle);
        let budget = bandwidth.budget();
        let streams: Vec<Value> = visible
            .iter()
            .map(|r| {
                json!({"publisher": r.member, "track": r.track,
                    "grant_kbps": results[0].rates.get(&(channel, r.track)).copied().unwrap_or(0),
                    "viewers": view.viewers.get(&(r.member, r.track, r.generation)).copied().unwrap_or(0),
                    "copies": view.copies.get(&(r.member, r.track, r.generation)).copied().unwrap_or(0)})
            })
            .collect();
        drop(bandwidth);
        drop(peers);
        let (current, projected) = (&results[0], &results[1]);
        let grant = projected.rates.get(&PROPOSAL).copied().unwrap_or(0);
        let consequence = extra.zip(results.get(2)).and_then(|((viewer, _), next)| {
            visible.iter().find_map(|r| {
                let key = (channel, r.track);
                let (before, after) = (*projected.rates.get(&key)?, *next.rates.get(&key)?);
                (after < before).then(|| {
                    json!({"viewer": viewer, "publisher": r.member, "before_kbps": before,
                        "after_kbps": after,
                        "own_kbps": next.rates.get(&PROPOSAL).copied().unwrap_or(0)})
                })
            })
        });
        // A single snapshot for Auto. Keep the existing per-codec preview
        // intact for older pickers. Each column follows the same remote
        // occupants, including missing/expired reports as unknown.
        let state_for = |m: &i64, codec: &str| {
            leases
                .get(m)
                .and_then(|l| l.decoders.as_ref())
                .and_then(|d| d.iter().find(|(c, _)| *c == codec))
                .map_or("unknown", |(_, s)| *s)
        };
        let decoders: Vec<Value> = remote
            .iter()
            .map(|&m| json!({"member_id": m, "state": state_for(&m, codec)}))
            .collect();
        let mut decoder_states = json!({});
        for name in CODECS {
            let states: Vec<_> = remote.iter().map(|m| state_for(m, name)).collect();
            decoder_states[name] = json!(states);
        }
        json!({
            "codec": codec,
            "budget_kbps": budget,
            "current_kbps": current.total,
            "current_streams": streams,
            "projected_kbps": projected.total,
            "grant_kbps": grant,
            "forwarded_kbps": u64::from(grant) * assumed.len() as u64,
            "assumed_viewers": assumed.iter().map(|(m, _)| *m).collect::<Vec<_>>(),
            "consequence": consequence,
            "decoders": decoders,
            "decoder_states": decoder_states,
            "decoder_truncated": occupants.len() > MAX_OCCUPANTS,
        })
    }

    /// A committed change in `room`: readers are told and the stock
    /// presence event follows for clients without the preview cursor.
    fn announce(&self, product: &Product, room: i64) {
        self.note_grants(product, room);
        if let Some(preview) = &product.preview {
            preview.streaming_changed(room);
        }
        product.emit(ServerEvent::Presence { channel_id: room });
    }

    /// Record `room`'s current grants; `true` when they changed since the
    /// last record.
    fn note_grants(&self, product: &Product, room: i64) -> bool {
        let now = grants_of(product, room);
        let mut grants = self.grants.lock().unwrap();
        let changed = grants.get(&room).is_none_or(|old| *old != now);
        if now.is_empty() {
            grants.remove(&room);
        } else {
            grants.insert(room, now);
        }
        changed
    }

    /// Tell readers of every room whose grants moved since last time
    /// (a viewer joined or left anywhere, a target changed, a publication
    /// ended): the publisher's own `allocation` changes with them.
    ///
    /// One pass (WP14): the live peers and the allocator are read once for
    /// every room, not once per room.
    pub(super) fn grants_moved(&self, product: &Product) {
        let mut now = all_grants(product);
        let moved: Vec<i64> = {
            let mut grants = self.grants.lock().unwrap();
            let rooms: BTreeSet<i64> = now.keys().chain(grants.keys()).copied().collect();
            let mut moved = Vec::new();
            for room in rooms {
                let current = now.remove(&room).unwrap_or_default();
                if grants.get(&room).is_none_or(|old| *old != current) {
                    moved.push(room);
                }
                if current.is_empty() {
                    grants.remove(&room);
                } else {
                    grants.insert(room, current);
                }
            }
            moved
        };
        if let Some(preview) = &product.preview {
            for room in moved {
                preview.streaming_changed(room);
            }
        }
    }

    /// The grants watcher: wakes on every allocator change, settles
    /// briefly, then announces the rooms whose grants moved. Stops at
    /// Phase 1 of shutdown; it writes nothing.
    pub(super) async fn watch_grants(self: Arc<Self>, product: Arc<Product>) {
        let mut changes = product.bandwidth.lock().unwrap().changes();
        loop {
            tokio::select! {
                biased;
                () = product.requests.wait_stopping() => break,
                changed = changes.changed() => if changed.is_err() { break },
            }
            tokio::select! {
                biased;
                () = product.requests.wait_stopping() => break,
                () = tokio::time::sleep(GRANT_SETTLE) => {}
            }
            changes.borrow_and_update();
            if product.requests.is_stopping() {
                break;
            }
            self.grants_moved(&product);
        }
    }
}

/// Whether `p` is `session`'s live root video publication `track` in
/// `channel`, optionally pinned to `generation`.
fn owns_root_matching(
    p: &Live,
    session: &str,
    channel: i64,
    track: u8,
    generation: Option<u64>,
) -> bool {
    p.channel == channel
        && p.session == session
        && p.track == Some((track, "video"))
        && p.rendition_of.is_none()
        && !p.worker
        && generation.is_none_or(|g| p.generation == g)
        && p.connection.close_reason().is_none()
}

/// Whether `p` is `session`'s live root video publication `track` at
/// `generation` in `channel`.
fn owns_root(p: &Live, session: &str, channel: i64, track: u8, generation: u64) -> bool {
    owns_root_matching(p, session, channel, track, Some(generation))
}

/// Live, non-worker root video publications `(channel, track, generation)`
/// in `peers`, optionally restricted to `room`.
fn active_root_videos(
    peers: &HashMap<usize, Live>,
    room: Option<i64>,
) -> impl Iterator<Item = (i64, u8, u64)> + '_ {
    peers.values().filter_map(move |p| {
        let (Some((id, "video")), None) = (p.track, p.rendition_of) else {
            return None;
        };
        (room.is_none_or(|r| p.channel == r) && !p.worker && p.connection.close_reason().is_none())
            .then_some((p.channel, id, p.generation))
    })
}

/// Sorted `(track, generation, requested, effective)` grants for `roots` in
/// `room`.
fn room_root_grants(
    bandwidth: &mut crate::bandwidth::Bandwidth,
    room: i64,
    mut roots: Vec<(u8, u64)>,
) -> Vec<(u8, u64, u32, u32)> {
    roots.sort_unstable();
    roots
        .into_iter()
        .filter_map(|(track, generation)| {
            let a = bandwidth.allocation(room, track)?;
            Some((track, generation, a.requested_kbps, a.effective_kbps))
        })
        .collect()
}

/// [`grants_of`] for every room with a root video publication, in one
/// pass over the live peers and one allocator snapshot.
fn all_grants(product: &Product) -> HashMap<i64, Vec<(u8, u64, u32, u32)>> {
    let peers = product.live.lock().unwrap();
    let mut roots: HashMap<i64, Vec<(u8, u64)>> = HashMap::new();
    for (channel, id, generation) in active_root_videos(&peers, None) {
        roots.entry(channel).or_default().push((id, generation));
    }
    let mut bandwidth = product.bandwidth.lock().unwrap();
    roots
        .into_iter()
        .map(|(room, list)| (room, room_root_grants(&mut bandwidth, room, list)))
        .collect()
}

/// The grants of `room`'s root video publications (track, generation,
/// requested, effective), sorted.
fn grants_of(product: &Product, room: i64) -> Vec<(u8, u64, u32, u32)> {
    let peers = product.live.lock().unwrap();
    let roots = active_root_videos(&peers, Some(room))
        .map(|(_, id, generation)| (id, generation))
        .collect();
    let mut bandwidth = product.bandwidth.lock().unwrap();
    room_root_grants(&mut bandwidth, room, roots)
}

/// The room's root grants for the preview revision: (track, requested,
/// effective) per root video track, so a grant change moves the revision.
pub(super) fn room_grants(
    peers: &HashMap<usize, Live>,
    bandwidth: &mut crate::bandwidth::Bandwidth,
    room: i64,
) -> Value {
    let grants: BTreeMap<u8, (u32, u32)> = active_root_videos(peers, Some(room))
        .filter_map(|(_, id, _)| {
            let a = bandwidth.allocation(room, id)?;
            Some((id, (a.requested_kbps, a.effective_kbps)))
        })
        .collect();
    json!(grants.into_iter().collect::<Vec<_>>())
}

/// A `report_decoders` list: at most five unique known codecs, each with a
/// known state.
fn decoder_reports(reports: &Value) -> Result<Vec<(&'static str, &'static str)>> {
    let list = reports.as_array().ok_or_else(invalid)?;
    if list.len() > CODECS.len() {
        return Err(invalid());
    }
    let mut out: Vec<(&'static str, &'static str)> = Vec::with_capacity(list.len());
    for entry in list {
        let object = entry.as_object().ok_or_else(invalid)?;
        if object.len() != 2 {
            return Err(invalid());
        }
        let find = |field: &str, known: &[&'static str]| {
            object
                .get(field)
                .and_then(Value::as_str)
                .and_then(|v| known.iter().find(|k| **k == v).copied())
        };
        let (Some(codec), Some(state)) = (find("codec", &CODECS), find("state", &STATES)) else {
            return Err(invalid());
        };
        if out.iter().any(|(c, _)| *c == codec) {
            return Err(invalid());
        }
        out.push((codec, state));
    }
    Ok(out)
}
