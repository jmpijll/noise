use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MediaJoin {
    pub(super) channel: i64,
    pub(super) role: MediaRole,
    pub(super) worker: Option<WorkerJoin>,
    soundboard_operator: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WorkerJoin {
    pub(super) operator: String,
    pub(super) source: u8,
    pub(super) generation: Option<u64>,
    pub(super) input_size: Option<[u16; 2]>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum MediaRole {
    Listen {
        source: AudioWatch,
    },
    Audio {
        track: u8,
        codec: Option<AudioCodec>,
        audio_source: Option<crate::rtc::AudioSource>,
        video_generation: Option<u64>,
        voice_id: Option<String>,
    },
    Video {
        track: u8,
        codec: Option<VideoCodec>,
        format: Option<renditions::Format>,
        /// Publisher text shown with the stream (on unless
        /// `NOISE_VOICE_PREVIEW=0`; present, even as `null`, it is refused when
        /// previews are off).
        #[serde(default, deserialize_with = "present")]
        title: Option<Option<String>>,
        /// Streaming v1 (on unless `NOISE_STREAMING_V1=0` or previews are off;
        /// present, even as `null`, it is refused when streaming v1 is off):
        /// the publication's audio lane, reserved with the root even while its
        /// audio is Off. Only this session's game audio bound to this root may
        /// publish on it, until the root ends.
        #[serde(default, deserialize_with = "present")]
        audio_track: Option<Option<u8>>,
    },
    Watch {
        tracks: Vec<u8>,
        #[serde(default)]
        publications: Vec<Publication>,
        #[serde(default)]
        until_publisher_ends: bool,
    },
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum AudioCodec {
    Opus,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum VideoCodec {
    Vp8,
    Av1,
    H264,
    #[serde(alias = "h265")]
    Hevc,
    Vp9,
}

impl MediaRole {
    pub(super) fn codec(&self) -> Option<&'static str> {
        match self {
            Self::Audio {
                codec: Some(AudioCodec::Opus),
                ..
            } => Some("opus"),
            Self::Video {
                codec: Some(codec), ..
            } => Some(match codec {
                VideoCodec::Vp8 => "vp8",
                VideoCodec::Av1 => "av1",
                VideoCodec::H264 => "h264",
                VideoCodec::Hevc => "h265",
                VideoCodec::Vp9 => "vp9",
            }),
            _ => None,
        }
    }
}

impl MediaRole {
    pub(super) fn into_role(self) -> Result<Role> {
        Ok(match self {
            Self::Listen { .. } => Role::Watch(Vec::new()),
            Self::Audio { track, .. } => Role::Publish(track),
            Self::Video {
                track,
                codec: Some(VideoCodec::Vp8 | VideoCodec::Av1 | VideoCodec::H264 | VideoCodec::Hevc | VideoCodec::Vp9),
                ..
            } => Role::PublishVideo(track),
            Self::Video { track, .. } => Role::PublishFrames(track),
            Self::Watch { mut tracks, .. } => {
                ensure!(
                    tracks.len() <= crate::control::MAX_TRACKS,
                    accounts::Denied::InvalidInput("tracks")
                );
                tracks.sort_unstable();
                tracks.dedup();
                Role::WatchFrames(tracks)
            }
        })
    }
}

#[derive(Clone)]
pub(super) struct Live {
    pub(super) connection: Connection,
    /// Opaque within this process. A QUIC stable_id is an address and can
    /// be reused before diagnostics from a previous connection expire.
    pub(super) reporting_id: u64,
    pub(super) source_registration: Option<usize>,
    pub(super) watched_registrations: Vec<usize>,
    pub(super) generation: u64,
    pub(super) session: String,
    pub(super) channel: i64,
    pub(super) member: i64,
    pub(super) track: Option<(u8, &'static str)>,
    pub(super) codec: Option<&'static str>,
    pub(super) format: Option<renditions::Format>,
    pub(super) rendition_of: Option<u8>,
    pub(super) audio_source: Option<crate::rtc::AudioSource>,
    /// When it registered, on the clock voice rooms order members by
    /// (`workspace_presence::join_clock`).
    pub(super) joined_us: i64,
    /// Tracks a watch peer asked for (empty for publishers).
    pub(super) watching: Vec<u8>,
    pub(super) voice_receiver: bool,
    /// A watch peer receives media: native peers from admission, browser
    /// peers once the gateway reports their connection up.
    pub(super) receiving: bool,
    /// A host rendition worker's leg, never a viewer or a publication of its own.
    pub(super) worker: bool,
    /// Publisher title of a root video publication.
    pub(super) title: Option<String>,
    /// Whether a root video publication is declared paused by its publisher.
    pub(super) paused: bool,
    /// The audio lane a root video publication reserves (streaming v1).
    pub(super) audio_lane: Option<u8>,
}

impl Live {
    pub(super) fn is_open_share(&self) -> bool {
        matches!(self.track, Some((_, "video"))) && self.rendition_of.is_none()
            && self.connection.close_reason().is_none()
    }

    pub(super) fn describe_track<'a>(&self, peers: impl Iterator<Item = &'a Live>) -> Option<Value> {
        let (id, kind) = self.track?;
        let mut value = json!({"track":id,"generation":self.generation,"kind":kind,"codec":self.codec,"member_id":self.member,
            "format":self.format,"rendition_of":self.rendition_of});
        if kind == "video" {
            let source = self.rendition_of.unwrap_or(id);
            value["game_audio_track"] = json!(
                peers
                    .filter(|p| p.channel == self.channel
                        && p.session == self.session
                        && p.connection.close_reason().is_none()
                        && p.audio_source
                            == Some(crate::rtc::AudioSource::Game {
                                video_track: source
                            }))
                    .find_map(|p| p.track.map(|(id, _)| id))
            );
            if self.paused && self.rendition_of.is_none() && !self.worker {
                value["paused"] = json!(true);
            }
        } else if let Some(source) = self.audio_source {
            value["audio_kind"] = json!(match source {
                crate::rtc::AudioSource::Microphone => "microphone",
                crate::rtc::AudioSource::Game { .. } => "game",
                crate::rtc::AudioSource::Soundboard => "soundboard",
            });
        }
        Some(value)
    }
}

pub(super) fn resolve_audio(
    peers: &HashMap<usize, Live>,
    channel: i64,
    watch: AudioWatch,
) -> Result<(&Live, Option<&Live>)> {
    let active = |publication: Publication, kind| {
        peers
            .values()
            .find(|p| {
                p.channel == channel
                    && p.track == Some((publication.track, kind))
                    && p.generation == publication.generation
                    && p.connection.close_reason().is_none()
            })
            .ok_or(accounts::Denied::InvalidInput("source_unavailable"))
    };
    let audio = active(watch.audio(), "audio")?;
    ensure!(
        audio.codec == Some("opus"),
        accounts::Denied::InvalidInput("audio_codec")
    );
    let video = match watch {
        AudioWatch::Microphone { .. } => {
            ensure!(
                audio.audio_source == Some(crate::rtc::AudioSource::Microphone),
                accounts::Denied::InvalidInput("audio_source")
            );
            None
        }
        AudioWatch::Game { video, .. } => {
            let published = active(video, "video")?;
            ensure!(
                published.session == audio.session
                    && audio.audio_source
                        == Some(crate::rtc::AudioSource::Game {
                            video_track: published.rendition_of.unwrap_or(video.track)
                        }),
                accounts::Denied::InvalidInput("audio_source")
            );
            Some(published)
        }
        AudioWatch::Soundboard { .. } => {
            ensure!(
                audio.audio_source == Some(crate::rtc::AudioSource::Soundboard),
                accounts::Denied::InvalidInput("audio_source")
            );
            None
        }
    };
    Ok((audio, video))
}

pub(super) const VOICE_INVITE_WINDOW: Duration = Duration::from_secs(60);
pub(super) const VOICE_INVITE_INVITER_LIMIT: usize = 10;
pub(super) const VOICE_INVITE_TARGET_LIMIT: usize = 5;
pub(super) const VOICE_INVITE_PAIR_COOLDOWN: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(super) struct VoiceInviteState {
    pub(super) inviter_history: HashMap<i64, VecDeque<Instant>>,
    pub(super) target_history: HashMap<i64, VecDeque<Instant>>,
    pub(super) pair_last: HashMap<(i64, i64), Instant>,
}

impl VoiceInviteState {
    pub(super) fn prune(&mut self, now: Instant) {
        self.inviter_history.retain(|_, q| {
            while q.front().is_some_and(|t| now.duration_since(*t) >= VOICE_INVITE_WINDOW) {
                q.pop_front();
            }
            !q.is_empty()
        });
        self.target_history.retain(|_, q| {
            while q.front().is_some_and(|t| now.duration_since(*t) >= VOICE_INVITE_WINDOW) {
                q.pop_front();
            }
            !q.is_empty()
        });
        self.pair_last
            .retain(|_, t| now.duration_since(*t) < VOICE_INVITE_PAIR_COOLDOWN);
    }

    pub(super) fn admit(
        &mut self,
        inviter_id: i64,
        targets: &[i64],
        now: Instant,
    ) -> Result<()> {
        self.prune(now);
        // Check all rate limits atomically before recording anything.
        let inviter_used = self
            .inviter_history
            .get(&inviter_id)
            .map_or(0, VecDeque::len);
        if inviter_used + targets.len() > VOICE_INVITE_INVITER_LIMIT {
            let retry_after_ms = self
                .inviter_history
                .get(&inviter_id)
                .and_then(VecDeque::front)
                .map(|oldest| {
                    VOICE_INVITE_WINDOW
                        .saturating_sub(now.duration_since(*oldest))
                        .as_millis() as u64
                })
                .unwrap_or(1000)
                .max(1);
            return Err(voice_preview::RateLimited { retry_after_ms }.into());
        }
        for &target_id in targets {
            if let Some(&last) = self.pair_last.get(&(inviter_id, target_id)) {
                let retry_after_ms = VOICE_INVITE_PAIR_COOLDOWN
                    .saturating_sub(now.duration_since(last))
                    .as_millis() as u64;
                return Err(voice_preview::RateLimited {
                    retry_after_ms: retry_after_ms.max(1),
                }
                .into());
            }
            let target_used = self.target_history.get(&target_id).map_or(0, VecDeque::len);
            if target_used >= VOICE_INVITE_TARGET_LIMIT {
                let retry_after_ms = self
                    .target_history
                    .get(&target_id)
                    .and_then(VecDeque::front)
                    .map(|oldest| {
                        VOICE_INVITE_WINDOW
                            .saturating_sub(now.duration_since(*oldest))
                            .as_millis() as u64
                    })
                    .unwrap_or(1000)
                    .max(1);
                return Err(voice_preview::RateLimited { retry_after_ms }.into());
            }
        }
        let inviter_q = self.inviter_history.entry(inviter_id).or_default();
        for &target_id in targets {
            inviter_q.push_back(now);
            self.target_history.entry(target_id).or_default().push_back(now);
            self.pair_last.insert((inviter_id, target_id), now);
        }
        Ok(())
    }
}

impl Product {
    pub(super) fn room(&self, channel: i64) -> Arc<Room> {
        let mut rooms = self.rooms.lock().unwrap();
        rooms.retain(|_, weak| weak.strong_count() != 0);
        let entry = rooms.entry(channel).or_default();
        if let Some(room) = entry.upgrade() {
            return room;
        }
        let room = Arc::new(
            Room::with_max_peers(channel, self.bandwidth.clone(), self.room_max_peers)
                .counting(self.health.egress)
                .with_metrics(self.health.stream_metrics),
        );
        *entry = Arc::downgrade(&room);
        room
    }

    /// Check every open live media connection (native QUIC and browser WebRTC
    /// upstream loopback legs) against current DB access and close any whose
    /// session expired, was revoked, or lost channel permission.
    ///
    /// Must be called after committing any SQLite transaction (never while
    /// holding a SQLite write lock), following lock order `changes -> live`.
    pub(super) fn close_unauthorized_live_peers(&self, db: &Db) -> usize {
        let _guard = self.lock_changes();
        let peers: Vec<_> = self.live.lock().unwrap().values().cloned().collect();
        let mut closed = 0;
        for peer in peers {
            if peer.connection.close_reason().is_some() {
                continue;
            }
            let required = media_required_perms(peer.track, peer.audio_source);
            let (decision, logged) = check_post_commit_access(
                || self.commit_gate.is_cancelled(),
                || access_with_perms(db, &peer.session, peer.channel, required),
            );
            match decision {
                AccessClose::Keep => {}
                AccessClose::LostAccess => {
                    peer.connection.close(4u8.into(), b"channel access ended");
                    closed += 1;
                }
                AccessClose::Stopping { log } => {
                    if log && let Some(err) = logged.as_ref() {
                        log_failure("post-commit access check", err);
                    }
                    peer.connection.close(5u8.into(), b"server stopping");
                    closed += 1;
                }
            }
        }
        closed
    }

    pub(super) async fn change(
        self: &Arc<Self>,
        action: impl FnOnce(&mut Db) -> Result<Value> + Send + 'static,
    ) -> Result<Value> {
        // Commit the revocation in SQLite BEFORE acquiring `changes` so a
        // blocked writer never stalls concurrent reads or unrelated media
        // admissions. After commit (SQLite write lock released), serialize
        // under `changes` against `Product::media`, snapshot `live`, and close
        // every peer whose access ended before acknowledging the change.
        // Packet forwarding takes no DB locks.
        let prod = self.clone();
        self.with_write_db(move |db| {
            let response = action(db)?;
            if let Some(hook) = prod.presence_hooks.before_changes_lock.as_ref() {
                hook();
            }
            prod.close_unauthorized_live_peers(db);
            Ok(response)
        })
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn media(
        self: &Arc<Self>,
        conn: &Connection,
        reply: &mut quinn::SendStream,
        session: String,
        join: MediaJoin,
        admission: &mut Admission,
        local_admin: bool,
        in_flight: InFlightGuard,
    ) -> Result<()> {
        let channel = join.channel;
        let worker = join.worker.as_ref();
        // Watchers may subscribe to the entire clip range. Only the host's
        // playback service may publish there or label a track as a clip.
        match &join.role {
            MediaRole::Audio {
                track,
                audio_source: Some(crate::rtc::AudioSource::Soundboard),
                codec: Some(AudioCodec::Opus),
                ..
            } => ensure!(
                local_admin && worker.is_none() && soundboard::reserved_track(*track)
                    && join.soundboard_operator.as_ref().is_some_and(|key|
                        bool::from(key.as_bytes().ct_eq(self.admin_key.as_bytes()))),
                accounts::Denied::Forbidden
            ),
            MediaRole::Audio { track, audio_source, .. } => ensure!(
                !soundboard::reserved_track(*track)
                    && *audio_source != Some(crate::rtc::AudioSource::Soundboard),
                accounts::Denied::Forbidden
            ),
            MediaRole::Video { track, audio_track, .. } => ensure!(
                !soundboard::reserved_track(*track)
                    && !audio_track.flatten().is_some_and(soundboard::reserved_track),
                accounts::Denied::Forbidden
            ),
            MediaRole::Watch { .. } | MediaRole::Listen { .. } => {}
        }
        if let Some(worker) = worker {
            ensure!(
                local_admin
                    && bool::from(worker.operator.as_bytes().ct_eq(self.admin_key.as_bytes())),
                accounts::Denied::Forbidden
            );
        }
        let format = match &join.role {
            MediaRole::Video { format, .. } => *format,
            _ => None,
        };
        if let Some(format) = format {
            format.check()?;
        }
        // A title is a room preview field: refused as an unknown field when
        // room previews are off (`NOISE_VOICE_PREVIEW=0`), as before it existed.
        let title = match &join.role {
            MediaRole::Video {
                title: Some(title), ..
            } => {
                ensure!(self.preview.is_some(), "invalid request");
                if let Some(title) = title {
                    voice_preview::check_title(title)?;
                }
                title.clone().filter(|_| worker.is_none())
            }
            _ => None,
        };
        let preview_title = title.clone();
        // Streaming v1: the audio lane a native root reserves at its start.
        let audio_lane = match &join.role {
            MediaRole::Video {
                track,
                audio_track: Some(lane),
                ..
            } => {
                ensure!(self.streaming.is_some(), "invalid request");
                ensure!(
                    worker.is_none() && *lane != Some(*track),
                    accounts::Denied::InvalidInput("audio_track")
                );
                *lane
            }
            _ => None,
        };
        let watching = match &join.role {
            MediaRole::Watch { tracks, .. } => {
                let mut tracks = tracks.clone();
                tracks.sort_unstable();
                tracks.dedup();
                tracks
            }
            _ => Vec::new(),
        };
        let game_parent = match &join.role {
            MediaRole::Audio {
                video_generation: Some(generation),
                audio_source: Some(crate::rtc::AudioSource::Game { video_track }),
                codec: Some(AudioCodec::Opus),
                ..
            } => Some(Publication {
                track: *video_track,
                generation: *generation,
            }),
            MediaRole::Audio {
                video_generation: Some(_),
                ..
            } => return Err(accounts::Denied::InvalidInput("audio_source").into()),
            _ => None,
        };
        let audio_source = match &join.role {
            MediaRole::Audio {
                track,
                audio_source,
                ..
            } => {
                ensure!(
                    *audio_source
                        != Some(crate::rtc::AudioSource::Game {
                            video_track: *track
                        }),
                    accounts::Denied::InvalidInput("audio_source")
                );
                *audio_source
            }
            _ => None,
        };
        let voice_id = match &join.role {
            MediaRole::Audio { voice_id, .. } => voice_id.clone(),
            _ => None,
        };
        let codec = join.role.codec();
        let publications = match &join.role {
            MediaRole::Watch {
                tracks,
                publications,
                ..
            } => {
                ensure!(
                    publications.len() <= crate::control::MAX_TRACKS
                        && publications.iter().all(|p| tracks.contains(&p.track)),
                    accounts::Denied::InvalidInput("tracks")
                );
                publications.clone()
            }
            _ => Vec::new(),
        };
        let follow_source = match &join.role {
            MediaRole::Watch {
                tracks,
                until_publisher_ends: true,
                ..
            } => {
                ensure!(tracks.len() == 1, accounts::Denied::InvalidInput("tracks"));
                Some(tracks[0])
            }
            _ => None,
        };
        let audio_watch = match &join.role {
            MediaRole::Listen { source } => Some(*source),
            _ => None,
        };
        let role = join.role.into_role()?;
        let worker_info = worker.map(|w| (w.source, w.generation, w.input_size));
        let worker_is_none = worker_info.is_none();
        let is_mic = audio_source == Some(crate::rtc::AudioSource::Microphone);
        let track = match role {
            Role::Publish(n) => Some((n, "audio")),
            Role::PublishFrames(n) | Role::PublishVideo(n) => Some((n, "video")),
            _ => None,
        };
        let need_promote = admission.admitted.is_none();
        let admission_pool = admission.pool.clone();
        let prod = self.clone();
        let conn_cloned = conn.clone();
        // Media admission runs on the WAL-read-only pool (`read_jobs`, never
        // takes a SQLite write lock), following global lock order
        // `read_jobs -> changes -> presence_gate -> rooms -> live -> presence`,
        // and reads the clock AFTER acquiring `presence_gate` (clock-after-lock).
        let (member, new_admitted, membership, _registration, joined) = self
            .with_read_db(move |db| {
                let _changes = prod.lock_changes();
                let required_perms = media_required_perms(track, audio_source);
                let member = access_with_perms(db, &session, channel, required_perms)?;
                let member_server_muted = if matches!(track, Some((_, "audio")))
                    && matches!(audio_source, None | Some(crate::rtc::AudioSource::Microphone))
                {
                    Some(accounts::is_server_muted(db, member)?)
                } else {
                    None
                };
                let new_admitted = if need_promote {
                    Some(
                        admission_pool
                            .try_acquire_owned()
                            .context("server busy")?,
                    )
                } else {
                    None
                };
                let share = (matches!(track, Some((_, "video"))) && worker_is_none)
                    || matches!(audio_source, Some(crate::rtc::AudioSource::Game { .. }));
                let voice = member_server_muted.is_some();
                let presence_gate = (voice || share).then(|| prod.lock_presence_gate());
                if share {
                    accounts::workspace_presence::check_share_channel(db, member, channel, prod.now_ms())?;
                }
                if voice || share {
                    ensure!(!prod.live.lock().unwrap().values().any(|p| {
                        p.member == member && p.channel != channel
                            && (p.is_open_share() || (share && voice_preview::is_open_mic(p)))
                    }), accounts::Denied::Conflict("voice_share_channel"));
                }
                let existing_lease_ticket = if voice {
                    let now_ms = prod.now_ms();
                    accounts::workspace_presence::check_mic_owner(
                        db, member, &session, channel, voice_id.as_deref(), now_ms,
                    )?;
                    if is_mic {
                        accounts::workspace_presence::member_voice_ticket_at(
                            db, member, channel, now_ms,
                        )?
                    } else {
                        None
                    }
                } else {
                    None
                };
                let room = prod.room(channel);
                let viewer = if worker_info.is_some() {
                    crate::bandwidth::Viewer::LocalRendition
                } else {
                    crate::bandwidth::Viewer::session(&session)
                };
                // Include the subscribed sources in the authorized join response so
                // a new viewer can prepare its decoder while the first frame travels.
                let mut joined = json!({"channel":channel});
                if let Role::WatchFrames(tracks) = &role {
                    let peers = prod.live.lock().unwrap();
                    joined["tracks"] = peers
                        .values()
                        .filter(|p| {
                            p.channel == channel
                                && p.connection.close_reason().is_none()
                                && p.track.is_some_and(|(id, _)| tracks.contains(&id))
                        })
                        .filter_map(|p| p.describe_track(peers.values()))
                        .collect::<Vec<_>>()
                        .into();
                }
                if matches!(audio_source, Some(crate::rtc::AudioSource::Game { .. })) {
                    ensure!(
                        !prod
                            .live
                            .lock()
                            .unwrap()
                            .values()
                            .any(|p| p.channel == channel
                                && p.session == session
                                && p.connection.close_reason().is_none()
                                && p.audio_source == audio_source),
                        "track already in use"
                    );
                }
                let membership = {
                    let mut peers = prod.live.lock().unwrap();
                    let worker_parent = if let Some((w_source, w_gen, w_size)) = worker_info {
                        let original = peers
                            .values()
                            .find(|p| {
                                p.channel == channel
                                    && p.session == session
                                    && p.track == Some((w_source, "video"))
                                    && p.rendition_of.is_none()
                                    && p.connection.close_reason().is_none()
                                    && Some(p.generation) == w_gen
                                    && p.format.map(|f| [f.width, f.height]) == w_size
                            })
                            .ok_or(accounts::Denied::InvalidInput("source_unavailable"))?;
                        Some(original.connection.stable_id())
                    } else {
                        None
                    };
                    if let Some((id, _)) = track {
                        // A reserved audio lane is free only for the game
                        // audio bound to its own root (streaming v1).
                        let reserved_for_us = |peer: &Live| {
                            peer.session == session
                                && peer.track.is_some_and(|(root, _)| {
                                    audio_source
                                        == Some(crate::rtc::AudioSource::Game { video_track: root })
                                })
                                && game_parent.is_none_or(|g| peer.generation == g.generation)
                        };
                        ensure!(
                            !peers.values().any(|peer| peer.channel == channel
                                && (peer.track.is_some_and(|(t, _)| t == id)
                                    || (peer.audio_lane == Some(id) && !reserved_for_us(peer)))),
                            "track already in use"
                        );
                    }
                    if let Some(lane) = audio_lane {
                        ensure!(
                            !peers.values().any(|peer| peer.channel == channel
                                && (peer.track.is_some_and(|(t, _)| t == lane)
                                    || peer.audio_lane == Some(lane))),
                            "track already in use"
                        );
                    }
                    let mut source_registration = follow_source
                        .map(|track| {
                            peers
                                .iter()
                                .find_map(|(&id, p)| {
                                    (p.channel == channel
                                        && p.track == Some((track, "video"))
                                        && p.connection.close_reason().is_none())
                                    .then_some(id)
                                })
                                .ok_or(accounts::Denied::InvalidInput("source_unavailable"))
                        })
                        .transpose()?;
                    if let Some(id) = source_registration {
                        joined["tracks"] = json!([peers[&id].describe_track(peers.values())]);
                    }
                    source_registration = source_registration.or(worker_parent);
                    if let Some(video) = game_parent {
                        let original = peers
                            .values()
                            .find(|p| {
                                p.channel == channel
                                    && p.session == session
                                    && p.track == Some((video.track, "video"))
                                    && p.rendition_of.is_none()
                                    && p.generation == video.generation
                                    && p.connection.close_reason().is_none()
                            })
                            .ok_or(accounts::Denied::InvalidInput("source_unavailable"))?;
                        source_registration = Some(original.connection.stable_id());
                        joined["bound_game_video"] = json!(video);
                    } else if let Some(crate::rtc::AudioSource::Game { video_track }) = audio_source
                        && let Some(original) = peers.values().find(|p| {
                            p.channel == channel
                                && p.session == session
                                && p.track == Some((video_track, "video"))
                                && p.rendition_of.is_none()
                        })
                    {
                        ensure!(
                            original.connection.close_reason().is_none(),
                            accounts::Denied::InvalidInput("source_unavailable")
                        );
                        source_registration = Some(original.connection.stable_id());
                    }
                    let bound = audio_watch
                        .map(|watch| resolve_audio(&peers, channel, watch))
                        .transpose()?;
                    let mut watched_registrations = Vec::with_capacity(publications.len());
                    for publication in &publications {
                        let source = peers
                            .values()
                            .find(|p| {
                                p.channel == channel
                                    && p.track.is_some_and(|(id, _)| id == publication.track)
                                    && p.generation == publication.generation
                                    && p.connection.close_reason().is_none()
                            })
                            .ok_or(accounts::Denied::InvalidInput("source_unavailable"))?;
                        watched_registrations.push(source.connection.stable_id());
                    }
                    // A host-local rendition worker and the browser gateway's
                    // own leg are not egress (the gateway counts what it sends).
                    let counted_gateway = prod.health.is_gateway_leg(conn_cloned.remote_address());
                    let counted = viewer != crate::bandwidth::Viewer::LocalRendition
                        && !counted_gateway;
                    let mut membership = room.register(&conn_cloned, role, viewer, counted)?;
                    if let Some(is_muted) = member_server_muted {
                        membership.set_server_muted(prod.mute_flag(member, is_muted));
                    }
                    if source_registration.is_some() || !watched_registrations.is_empty() {
                        membership.freeze_subscriptions();
                    }
                    if let Some((audio, video)) = bound {
                        source_registration = Some(audio.connection.stable_id());
                        if let Some(video) = video {
                            watched_registrations.push(video.connection.stable_id());
                        }
                        membership.bind_audio(
                            &conn_cloned,
                            audio.track.unwrap().0,
                            &audio.connection,
                            video.map(|v| &v.connection),
                        );
                    }
                    // Opaque to clients, fresh across host restarts, and exact in JSON
                    // clients that represent numbers with IEEE-754 doubles.
                    let report_watch = track.is_none() && prod.streaming.is_some() && worker_info.is_none();
                    let reporting_id = if track.is_some() || report_watch {
                        let nonce: [u8; 8] =
                            ring::rand::generate(&ring::rand::SystemRandom::new())
                                .map_err(|_| anyhow!("generating publication identity"))?
                                .expose();
                        u64::from_le_bytes(nonce) >> 11
                    } else {
                        0
                    };
                    let generation = if track.is_some() { reporting_id } else { 0 };
                    if report_watch {
                        joined["watch_id"] = reporting_id.into();
                    }
                    if matches!(codec, Some("av1" | "h264" | "h265"))
                        && format.is_some() && worker_info.is_none()
                    {
                        joined["format_generation"] = generation.into();
                        // `video_format` also takes a new frame rate.
                        joined["format_fps"] = true.into();
                        if prod.bandwidth.lock().unwrap().gateway.strong_count() > 0 {
                            joined["viewer_feedback"] = true.into();
                            joined["adaptive_viewer_feedback"] = true.into();
                        }
                    }
                    let preview_on = prod.preview.is_some();
                    if preview_on {
                        // The browser gateway reports this watch leg's
                        // connection by this id (room preview viewers).
                        joined["peer"] = conn_cloned.stable_id().into();
                    }
                    let joined_us = if is_mic {
                        let live_mic_min = earliest_live_mic(&peers, member, channel);
                        accounts::workspace_presence::earliest_ticket(
                            existing_lease_ticket,
                            live_mic_min,
                        )
                        .unwrap_or_else(accounts::workspace_presence::join_clock)
                    } else {
                        accounts::workspace_presence::join_clock()
                    };
                    let root_id = conn_cloned.stable_id();
                    if let Some((video_track, "video")) = track
                        && worker_info.is_none()
                    {
                        for peer in peers.values_mut() {
                            if peer.channel == channel
                                && peer.session == session
                                && peer.connection.close_reason().is_none()
                                && peer.source_registration.is_none()
                                && peer.audio_source
                                    == Some(crate::rtc::AudioSource::Game { video_track })
                            {
                                peer.source_registration = Some(root_id);
                            }
                        }
                    }
                    peers.insert(
                        root_id,
                        Live {
                            connection: conn_cloned.clone(),
                            reporting_id,
                            source_registration,
                            watched_registrations,
                            generation,
                            session,
                            channel,
                            member,
                            track,
                            codec,
                            format,
                            audio_source,
                            rendition_of: worker_info.map(|(source, _, _)| source),
                            joined_us,
                            receiving: !counted_gateway,
                            watching,
                            voice_receiver: matches!(audio_watch, Some(AudioWatch::Microphone { .. } | AudioWatch::Soundboard { .. })),
                            worker: worker_info.is_some(),
                            title,
                            paused: false,
                            audio_lane,
                        },
                    );
                    membership
                };
                let registration = LiveRegistration {
                    product: prod.clone(),
                    id: conn_cloned.stable_id(),
                };
                if let Some(gate) = presence_gate.filter(|_| is_mic) {
                    prod.reconcile_room_with_db(db, channel, &gate);
                    drop(gate);
                }
                Ok((member, new_admitted, membership, registration, joined))
            })
            .await?;
        if let Some(permit) = new_admitted {
            admission.admitted = Some(permit);
            admission.pending.take();
        }
        let id = conn.stable_id();
        if let Some(state) = &self.preview {
            match track {
                Some((track, "video")) if worker_is_none => {
                    let generation = self.live.lock().unwrap().get(&id).map(|p| p.generation);
                    if let Some(generation) = generation {
                        state.publication_started(
                            (channel, member, track, generation),
                            preview_title.as_deref(),
                        );
                    }
                }
                Some(_) if is_mic => state.media_joined(channel, member, id),
                // Streaming v1: a lighter rendition is listed from now on.
                Some((_, "video")) if self.streaming.is_some() => state.streaming_changed(channel),
                Some(_) => {}
                None => state.viewers_changed(self, channel),
            }
        }
        if !is_mic {
            self.sync_presence_room(channel).await;
        }
        write_reply(reply, Ok(joined), b"").await?;
        if self.requests.is_stopping() {
            let _ = timeout(SHUTDOWN_REPLY_FLUSH, reply.stopped()).await;
        }
        // Admission handshake is complete; release the in-flight request guard
        // before entering the long-lived media session so Phase 2 of shutdown
        // does not stall waiting on active media connections (Phase 3 closes
        // them with code 5).
        drop(in_flight);
        // A member's own stream (not a host rendition) posts one go-live row
        // in chat once it is usable; history::announce_live keeps reconnects
        // quiet and points the existing row at a replacement.
        if matches!(track, Some((_, "video"))) && worker_is_none {
            let generation = self.live.lock().unwrap().get(&id).map(|p| p.generation);
            if let Some(generation) = generation {
                let product = self.clone();
                self.spawn_background(async move {
                    product.announce_live(id, generation, member, channel).await;
                });
            }
        }
        let mut membership = membership;
        if track.is_none() && self.streaming.is_some() {
            // Streaming v1: a watcher may change its subscriptions in place,
            // and the live-peer record (viewer counts, copies, the
            // projection) follows. Without it, WP7 presence keeps the
            // join-time list, as the stock host does.
            let product = self.clone();
            membership.on_subscribe(Box::new(move |tracks| {
                product.subscriptions_changed(id, channel, tracks);
            }));
        }
        relay::run_session(conn, membership).await
    }

    /// Watcher `id` in `channel` now receives `tracks`.
    pub(super) fn subscriptions_changed(&self, id: usize, channel: i64, tracks: &[u8]) {
        if let Some(peer) = self.live.lock().unwrap().get_mut(&id) {
            peer.watching = tracks.to_vec();
        }
        if let Some(state) = &self.preview {
            state.viewers_changed(self, channel);
        }
    }

    /// Announce publication `generation` on connection `id` once it has stayed
    /// up for [`LIVE_SETTLE`], describing the format it has then. A stream that
    /// ends or is replaced before that posts nothing.
    pub(super) async fn announce_live(&self, id: usize, generation: u64, member: i64, room: i64) {
        tokio::select! {
            biased;
            () = self.requests.wait_stopping() => return,
            () = tokio::time::sleep(LIVE_SETTLE) => {}
        }
        if self.requests.is_stopping() {
            return;
        }
        let start = {
            let peers = self.live.lock().unwrap();
            let Some(live) = peers.get(&id).filter(|p| {
                p.generation == generation && p.connection.close_reason().is_none()
            }) else {
                return;
            };
            let format = live.format;
            history::LiveStart {
                track: live.track.map(|(track, _)| track),
                generation: Some(generation),
                codec: live.codec.map(str::to_owned),
                width: format.map(|f| u32::from(f.width)),
                height: format.map(|f| u32::from(f.height)),
                fps: format.map(|f| u32::from(f.fps)),
            }
        };
        let preview_rows = self.preview.is_some();
        // The database slots may be briefly full; the row is worth a short retry.
        for attempt in 0..5u64 {
            if self.requests.is_stopping() {
                return;
            }
            let start = start.clone();
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as i64);
            let mut publish = self.commit_publisher();
            match self
                .with_write_db(move |db| {
                    history::announce_live_outside_with_commit(
                        db,
                        member,
                        room,
                        &start,
                        now,
                        preview_rows,
                        &mut publish,
                    )
                })
                .await
            {
                // The row's `chat` was published at its commit.
                Ok(Some(_) | None) => return,
                Err(error) if error.to_string() == "server stopping" => return,
                Err(_) => {
                    tokio::select! {
                        biased;
                        () = self.requests.wait_stopping() => return,
                        () = tokio::time::sleep(Duration::from_millis(250 * (attempt + 1))) => {}
                    }
                }
            }
        }
    }
}

/// How long a new stream must stay up before chat announces it, so a failed
/// or immediately replaced start never shows a Watch button.
pub(super) const LIVE_SETTLE: Duration = Duration::from_millis(1500);

/// How often lapsed presence leases are cleared (housekeeping only).
pub(super) const PRESENCE_SWEEP: Duration = Duration::from_secs(5);
/// How often the host looks for leases that lapsed and tells their rooms.
pub(super) const PRESENCE_EXPIRY: Duration = Duration::from_secs(1);

pub(super) fn access(db: &Db, session: &str, channel: i64) -> Result<i64> {
    let member = accounts::authenticate(db, session)?;
    accounts::require_channel(db, member, channel, "voice")?;
    Ok(member)
}

pub(super) fn access_with_perms(db: &Db, session: &str, channel: i64, perms: u64) -> Result<i64> {
    let member = accounts::authenticate(db, session)?;
    accounts::require_voice_permission(db, member, channel, perms)?;
    Ok(member)
}

pub(super) fn media_required_perms(
    track: Option<(u8, &'static str)>,
    audio_source: Option<crate::rtc::AudioSource>,
) -> u64 {
    match track {
        Some((_, "video")) => accounts::PERM_CONNECT_VOICE | accounts::PERM_STREAM,
        Some((_, "audio"))
            if matches!(audio_source, Some(crate::rtc::AudioSource::Game { .. })) =>
        {
            accounts::PERM_CONNECT_VOICE | accounts::PERM_STREAM
        }
        Some((_, "audio")) => accounts::PERM_CONNECT_VOICE | accounts::PERM_SPEAK,
        _ => accounts::PERM_CONNECT_VOICE,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum AccessClose {
    Keep,
    LostAccess,
    Stopping { log: bool },
}

/// Classifies a post-commit `access()` probe inside `Product::change`.
///
/// Only an explicit [`accounts::Denied`] counts as lost access (close code 4).
/// An interrupted read during host shutdown closes with code 5 without retry.
/// Any other storage/read error is retried once; if the retry still fails with
/// a non-denial error, the caller logs it and closes with code 5 (never 4).
pub(super) fn check_post_commit_access(
    is_stopping: impl Fn() -> bool,
    mut probe: impl FnMut() -> Result<i64>,
) -> (AccessClose, Option<anyhow::Error>) {
    let classify = |err: anyhow::Error| -> (AccessClose, Option<anyhow::Error>) {
        if err.downcast_ref::<accounts::Denied>().is_some() {
            (AccessClose::LostAccess, None)
        } else if is_stopping()
            || matches!(
                sqlite_failure(&err),
                Some((rusqlite::ErrorCode::OperationInterrupted, _))
            )
        {
            (AccessClose::Stopping { log: false }, None)
        } else {
            (AccessClose::Stopping { log: true }, Some(err))
        }
    };
    match probe() {
        Ok(_) => (AccessClose::Keep, None),
        Err(err) => {
            let (first, _) = classify(err);
            if !matches!(first, AccessClose::Stopping { log: true }) {
                return (first, None);
            }
            match probe() {
                Ok(_) => (AccessClose::Keep, None),
                Err(second) => classify(second),
            }
        }
    }
}

/// The browser gateway's reports for room previews.
pub(super) struct PreviewObserver {
    pub(super) product: Weak<Product>,
    pub(super) state: Arc<voice_preview::State>,
}

impl crate::rtc::MediaObserver for PreviewObserver {
    fn receiving(&self, peer: u64) {
        let Some(product) = self.product.upgrade() else {
            return;
        };
        let channel = {
            let mut peers = product.live.lock().unwrap();
            let Some(live) = usize::try_from(peer).ok().and_then(|id| peers.get_mut(&id)) else {
                return;
            };
            if live.receiving || live.watching.is_empty() {
                return;
            }
            live.receiving = true;
            live.channel
        };
        self.state.viewers_changed(&product, channel);
    }

    fn audio_level(&self, peer: u64, level: i8) {
        if let Ok(peer) = usize::try_from(peer) {
            if let Some(product) = self.product.upgrade() {
                let muted = {
                    let peers = product.live.lock().unwrap();
                    peers
                        .get(&peer)
                        .is_some_and(|p| product.is_member_server_muted_cached(p.member))
                };
                if muted {
                    return;
                }
            }
            self.state.audio_level(peer, level);
        }
    }

    fn track_level(&self, channel: i64, track: u8, level: i8) {
        let Some(product) = self.product.upgrade() else {
            return;
        };
        let peer = {
            let peers = product.live.lock().unwrap();
            peers
                .iter()
                .find(|(_, p)| {
                    p.channel == channel
                        && p.track == Some((track, "audio"))
                        && voice_preview::is_open_mic(p)
                        && !product.is_member_server_muted_cached(p.member)
                })
                .map(|(id, _)| *id)
        };
        if let Some(peer) = peer {
            self.state.audio_level(peer, level);
        }
    }
}

/// What a closed live peer changes in room previews.
pub(super) enum PreviewEnd {
    /// A root publication: its still goes, its stream-end row follows.
    Publication(voice_preview::PubKey),
    /// A watch peer: the room's viewers are recounted.
    Watch(i64),
    /// A microphone: the occupancy it carried ends (media disconnect).
    Microphone(i64, i64),
    /// A rendition (streaming v1 lists renditions).
    Rendition(i64),
}

pub(super) struct LiveRegistration {
    pub(super) product: Arc<Product>,
    pub(super) id: usize,
}

impl Drop for LiveRegistration {
    fn drop(&mut self) {
        if let Some(state) = self.product.preview.as_ref() {
            // Tests: a closed peer that has not left `live` yet.
            state.pause("live_release");
        }
        // Close bound viewers before another admission can reuse this track.
        let mut peers = self.product.live.lock().unwrap();
        let ended = peers.remove(&self.id);
        let ended_channel = ended.as_ref().map(|p| p.channel);
        let preview_end = ended.as_ref().and_then(|p| match p.track {
            Some((track, "video")) if p.rendition_of.is_none() && !p.worker => Some(
                PreviewEnd::Publication((p.channel, p.member, track, p.generation)),
            ),
            Some((_, "audio"))
                if matches!(p.audio_source, None | Some(crate::rtc::AudioSource::Microphone)) =>
            {
                Some(PreviewEnd::Microphone(p.channel, p.member))
            }
            None if !p.watching.is_empty() => Some(PreviewEnd::Watch(p.channel)),
            Some((_, "video")) => Some(PreviewEnd::Rendition(p.channel)),
            _ => None,
        });
        if ended.is_some_and(|p| p.track.is_some()) {
            for peer in peers.values().filter(|peer| {
                peer.source_registration == Some(self.id)
                    || peer.watched_registrations.contains(&self.id)
            }) {
                peer.connection.close(0u8.into(), b"source ended");
            }
        }
        drop(peers);
        // A clean stop ends live streams itself (`voice_preview::State::stop`).
        if let (Some(state), Some(end)) = (self.product.preview.as_ref(), preview_end)
            && !self.product.requests.is_stopping()
        {
            match end {
                PreviewEnd::Publication(key) => {
                    // Tests: the publication has left `live`, its end has
                    // not reached the previews yet.
                    state.pause("publication_ending");
                    state.publication_ended(key);
                }
                PreviewEnd::Watch(channel) => state.viewers_changed(&self.product, channel),
                PreviewEnd::Microphone(channel, member) => {
                    state.media_closed(channel, member, self.id);
                }
                PreviewEnd::Rendition(channel) => {
                    if self.product.streaming.is_some() {
                        state.streaming_changed(channel);
                    }
                }
            }
        }
        if let Some(channel_id) = ended_channel
            && !self.product.requests.is_stopping()
            && tokio::runtime::Handle::try_current().is_ok()
        {
            let product = self.product.clone();
            self.product.spawn_background(async move {
                product.sync_presence_room(channel_id).await;
            });
        }
    }
}
