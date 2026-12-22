//! Resolve a voice-channel presence snapshot into a receiving-only watch set.
mod bitstream;
mod video;
#[cfg(all(test, windows, feature = "windows-capture", feature = "native-nvidia"))]
pub(crate) use video::bitstream_format;
pub use video::{Av1Receiver, NativeVideoReceiver, checked_av1_unit};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::{control, rtc::Kind};

/// The media fields in an authenticated `presence` result. Fetch a new
/// snapshot when publishers change or a track ID is reassigned.
#[derive(Debug, Deserialize)]
pub struct PlaybackCatalog {
    pub channel: i64,
    pub tracks: Vec<PlaybackTrack>,
}

#[derive(Debug, Deserialize)]
pub struct PlaybackTrack {
    pub track: u8,
    pub kind: Kind,
    pub member_id: i64,
    pub audio_kind: Option<String>,
    pub game_audio_track: Option<u8>,
    #[serde(default)]
    pub generation: Option<u64>,
}

/// A publication within one running host. Numeric track IDs can be reused.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Publication {
    pub track: u8,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub enum AudioWatch {
    #[serde(rename = "microphone")]
    Microphone { audio: Publication },
    #[serde(rename = "game")]
    Game {
        audio: Publication,
        video: Publication,
    },
    #[serde(rename = "soundboard")]
    Soundboard { audio: Publication },
}

impl AudioWatch {
    pub fn audio(self) -> Publication {
        match self {
            Self::Microphone { audio }
            | Self::Game { audio, .. }
            | Self::Soundboard { audio } => audio,
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct AudioSelection {
    pub watches: Vec<AudioWatch>,
    video: Option<Publication>,
}

impl PlaybackTrack {
    fn publication(&self) -> Result<Publication> {
        Ok(Publication {
            track: self.track,
            generation: self
                .generation
                .context("host lacks publication-aware audio selection")?,
        })
    }
}

impl PlaybackCatalog {
    pub fn video_publication(&self, track: u8) -> Result<Publication> {
        self.track(track, Kind::Video)?.publication()
    }

    pub async fn fetch(login: &super::Login, channel: i64) -> Result<Self> {
        let (_endpoint, conn) = super::connect_with(
            &login.address,
            crate::invite::parse_pin(&login.pin)?,
            login.transport.with_env_override()?,
        )
        .await?;
        let result = super::publish::member_request(
            &conn,
            &login.session,
            "presence",
            serde_json::json!({"channel":channel}),
        )
        .await?;
        let catalog: Self = serde_json::from_value(result)?;
        ensure!(
            catalog.channel == channel,
            "presence belongs to a different channel"
        );
        Ok(catalog)
    }

    /// Select only playable audio. A share without associated game audio is silent.
    pub fn audio_watches(
        &self,
        microphones: &[u8],
        focused: Option<u8>,
    ) -> Result<Vec<AudioWatch>> {
        // A one-shot catalog lookup needs no generation for a silent legacy
        // share. A persistent listener pins even a silent video in resolve_audio.
        let focused = match focused {
            Some(id) if self.track(id, Kind::Video)?.game_audio_track.is_some() => Some(id),
            _ => None,
        };
        Ok(self
            .resolve_audio(microphones, focused, &AudioSelection::default())?
            .watches)
    }

    pub(crate) fn resolve_audio(
        &self,
        microphones: &[u8],
        focused: Option<u8>,
        previous: &AudioSelection,
    ) -> Result<AudioSelection> {
        let mut watched = Vec::new();
        for &track in microphones {
            if watched
                .iter()
                .any(|w: &AudioWatch| w.audio().track == track)
            {
                continue;
            }
            let pinned = previous.watches.iter().find(|w| {
                matches!(
                    w,
                    AudioWatch::Microphone { audio } | AudioWatch::Soundboard { audio }
                        if audio.track == track
                )
            });
            watched.push(match pinned {
                Some(&original) => original,
                None => {
                    let info = self.microphone_or_soundboard(track)?;
                    let audio = info.publication()?;
                    if info.audio_kind.as_deref() == Some("soundboard") {
                        AudioWatch::Soundboard { audio }
                    } else {
                        AudioWatch::Microphone { audio }
                    }
                }
            });
        }
        // A silent share is still a selection. Pin its video before attaching
        // any sound, so a later catalog refresh cannot follow a reused track.
        let video = match focused {
            Some(id) if previous.video.is_some_and(|p| p.track == id) => previous.video,
            Some(id) => Some(self.video_publication(id)?),
            None => None,
        };
        if let Some(video) = video {
            if let Some(&watch) = previous
                .watches
                .iter()
                .find(|w| matches!(w, AudioWatch::Game{video: parent, ..} if *parent == video))
            {
                watched.push(watch);
            } else if let Some(current) = self.tracks.iter().find(|p| {
                p.kind == Kind::Video
                    && p.track == video.track
                    && p.generation == Some(video.generation)
            }) && let Some(audio) = self.game_audio(current)?
            {
                watched.push(AudioWatch::Game {
                    audio: audio.publication()?,
                    video,
                });
            }
        }
        ensure!(
            watched.len() <= control::MAX_TRACKS,
            "too many audio tracks"
        );
        Ok(AudioSelection {
            watches: watched,
            video,
        })
    }
    fn track(&self, id: u8, kind: Kind) -> Result<&PlaybackTrack> {
        self.tracks
            .iter()
            .find(|t| t.track == id && t.kind == kind)
            .with_context(|| format!("no live {kind:?} track {id} in channel {}", self.channel))
    }

    fn microphone(&self, id: u8) -> Result<&PlaybackTrack> {
        let mic = self.track(id, Kind::Audio)?;
        ensure!(
            mic.audio_kind.as_deref() == Some("microphone"),
            "track {id} is not a declared microphone"
        );
        Ok(mic)
    }

    fn microphone_or_soundboard(&self, id: u8) -> Result<&PlaybackTrack> {
        let track = self.track(id, Kind::Audio)?;
        ensure!(
            matches!(track.audio_kind.as_deref(), Some("microphone" | "soundboard")),
            "track {id} is not a declared microphone or soundboard"
        );
        Ok(track)
    }

    fn game_audio(&self, video: &PlaybackTrack) -> Result<Option<&PlaybackTrack>> {
        let Some(id) = video.game_audio_track else {
            return Ok(None);
        };
        let audio = self.track(id, Kind::Audio)?;
        ensure!(
            audio.member_id == video.member_id && audio.audio_kind.as_deref() == Some("game"),
            "invalid game audio for video {}",
            video.track
        );
        Ok(Some(audio))
    }

    /// Keep the selected videos and microphones, plus game audio from at most
    /// one selected video. A silent share is valid. Audio of unknown origin
    /// from an older publisher is never implicitly treated as a microphone.
    pub fn watch_tracks(
        &self,
        videos: &[u8],
        microphones: &[u8],
        audible_game: Option<u8>,
    ) -> Result<Vec<u8>> {
        let mut selected = Vec::new();
        for id in videos {
            self.track(*id, Kind::Video)?;
            selected.push(*id);
        }
        for id in microphones {
            selected.push(self.microphone(*id)?.track);
        }
        if let Some(id) = audible_game {
            ensure!(videos.contains(&id), "audible game {id} is not selected");
            let video = self.track(id, Kind::Video)?;
            if let Some(audio) = self.game_audio(video)? {
                selected.push(audio.track);
            }
        }
        selected.sort_unstable();
        selected.dedup();
        ensure!(
            selected.len() <= control::MAX_TRACKS,
            "too many subscriptions"
        );
        Ok(selected)
    }

    /// Change subscriptions on the existing viewer connection for this channel.
    /// This sends only a subscribe control; publishing requires its own join.
    pub async fn subscribe(
        &self,
        viewer: &quinn::Connection,
        videos: &[u8],
        microphones: &[u8],
        audible_game: Option<u8>,
    ) -> Result<()> {
        control::subscribe(
            viewer,
            &self.watch_tracks(videos, microphones, audible_game)?,
        )
        .await
    }
}
