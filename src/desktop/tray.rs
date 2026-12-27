//! Pure presentation model for the Windows system tray menu, tooltip and
//! first-close notice (Items 11, 26, N06, N15, N16, A20, W106, W164–W166, W172).
//!
//! Separated from `tray-icon` / Win32 so every state combination and untrusted
//! text sanitization rule is unit tested directly.

use super::{
    config::DesktopPrefs,
    icon::{TrayStatus, Voice},
    servers::VoiceState,
    text::sanitize_line,
};

/// Active screen share summary shown in the tray and first-close notice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrayShare<'a> {
    pub title: &'a str,
    pub paused: bool,
    pub can_resume: bool,
}

/// Labels and enabled states for the dynamic tray items.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayModel {
    pub status_text: String,
    pub mute_text: String,
    pub mute_enabled: bool,
    pub deafen_text: String,
    pub deafen_enabled: bool,
    pub leave_enabled: bool,
    pub resume_text: Option<String>,
    pub share_text: String,
    pub share_enabled: bool,
}

/// Short spoken-word description of the current microphone / listening state.
pub fn mic_state_words(voice: &VoiceState) -> &'static str {
    if !voice.connected {
        return "Not in a call";
    }
    if voice.deafened && voice.server_muted {
        "Deafened · Muted by a moderator"
    } else if voice.deafened {
        "Deafened"
    } else if voice.server_muted {
        "Muted by a moderator"
    } else if voice.listening {
        "Listening only"
    } else if voice.mic_on {
        "Mic on"
    } else if voice.muted {
        "Mic muted"
    } else {
        "Mic off"
    }
}

/// Build the tray menu labels and enabled states from preferences, voice state
/// and share state. Untrusted room names and share titles are sanitized.
pub fn tray_model(
    prefs: &DesktopPrefs,
    voice: &VoiceState,
    share: Option<TrayShare<'_>>,
) -> TrayModel {
    let key = |label: &str| {
        if prefs.global_hotkeys && !label.is_empty() {
            format!(" ({label})")
        } else {
            String::new()
        }
    };
    let room = sanitize_line(&voice.room, 48);
    let status_text = if voice.connected {
        let mut parts = Vec::new();
        if !room.is_empty() {
            parts.push(room);
        }
        parts.push(mic_state_words(voice).to_owned());
        if share.is_some_and(|s| s.paused) {
            parts.push("Sharing paused".to_owned());
        }
        parts.join(" · ")
    } else if share.is_some_and(|s| s.paused) {
        "Sharing paused".to_owned()
    } else {
        "Not in a call".to_owned()
    };

    let (mute_text, mute_enabled) = if !voice.connected {
        (
            format!("Mute or unmute mic{}", key(&prefs.mute_label)),
            true,
        )
    } else if voice.server_muted {
        // Item 11 / A05 / V26: moderator mute disables the tray action and says why.
        ("Muted by a moderator".to_owned(), false)
    } else if voice.deafened {
        (
            format!("Muted while deafened{}", key(&prefs.mute_label)),
            false,
        )
    } else if voice.listening {
        // N06 / V20–V21: Listen only offers "Turn on mic", never "Unmute".
        (
            format!("Turn on mic{}", key(&prefs.mute_label)),
            true,
        )
    } else if voice.muted {
        (format!("Unmute mic{}", key(&prefs.mute_label)), true)
    } else {
        (format!("Mute mic{}", key(&prefs.mute_label)), true)
    };

    let deafen_label = if !voice.connected {
        "Deafen or undeafen"
    } else if voice.deafened {
        "Undeafen"
    } else {
        "Deafen"
    };
    let deafen_text = format!("{deafen_label}{}", key(&prefs.deafen_label));

    let clean_share = share.map(|s| sanitize_line(s.title, 48));
    let resume_text = match (share, clean_share.as_deref()) {
        (Some(s), Some(title)) if s.paused && s.can_resume && !title.is_empty() => {
            Some(format!("Resume {title}"))
        }
        (Some(s), _) if s.paused && s.can_resume => Some("Resume sharing".to_owned()),
        _ => None,
    };

    let (share_text, share_enabled) = match (share, clean_share.as_deref()) {
        (Some(_), Some(title)) if !title.is_empty() => (format!("Stop sharing · {title}"), true),
        (Some(_), _) => ("Stop sharing".to_owned(), true),
        (None, _) => ("Not sharing".to_owned(), false),
    };

    TrayModel {
        status_text,
        mute_text,
        mute_enabled,
        deafen_text,
        deafen_enabled: true,
        leave_enabled: voice.connected,
        resume_text,
        share_text,
        share_enabled,
    }
}

/// Tray hover tooltip text (kept short and sanitized for Windows' 128-char limit).
pub fn tray_tooltip(
    status: TrayStatus,
    voice: &VoiceState,
    share: Option<TrayShare<'_>>,
) -> String {
    let mut tip = if voice.connected {
        let room = sanitize_line(&voice.room, 32);
        let where_text = if room.is_empty() { "In voice" } else { &room };
        format!("Noise — {where_text} ({})", mic_state_words(voice))
    } else {
        match status.voice {
            Voice::Idle => "Noise".to_owned(),
            Voice::Live => "Noise — In voice (Mic on)".to_owned(),
            Voice::Muted => "Noise — In voice (Mic off)".to_owned(),
            Voice::Deafened => "Noise — In voice (Deafened)".to_owned(),
        }
    };
    if status.unread {
        tip.push_str(" · Unread");
    }
    if let Some(s) = share {
        if s.paused {
            tip.push_str(" · Sharing paused");
        } else {
            tip.push_str(" · Sharing");
            let title = sanitize_line(s.title, 32);
            if !title.is_empty() {
                tip.push(' ');
                tip.push_str(&title);
            }
        }
    }
    tip
}

/// First-close tray notification body (W106, A20, N06, N15).
pub fn close_notice(voice: &VoiceState, share: Option<TrayShare<'_>>) -> String {
    let call = if !voice.connected {
        "You’re not in a call.".to_owned()
    } else {
        let room = sanitize_line(&voice.room, 48);
        let place = if room.is_empty() {
            "You’re still in a call.".to_owned()
        } else {
            format!("You’re still in {room}.")
        };
        let mic = if voice.deafened && voice.server_muted {
            "You’re deafened and muted by a moderator."
        } else if voice.deafened {
            "You’re deafened and your mic is off."
        } else if voice.server_muted {
            "You’re muted by a moderator."
        } else if voice.listening {
            "You’re listening only."
        } else if voice.mic_on {
            "Your mic is on."
        } else if voice.muted {
            "Your mic is muted."
        } else {
            "Your mic isn’t sending."
        };
        format!("{place} {mic}")
    };
    let sharing = match share {
        Some(s) if s.paused => " Your screen share is paused.",
        Some(_) => " You’re still sharing.",
        None => "",
    };
    format!("{call}{sharing} Open Noise from the system tray or choose Quit Noise to quit.")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connected(room: &str) -> VoiceState {
        VoiceState {
            connected: true,
            room: room.to_owned(),
            ..Default::default()
        }
    }

    #[test]
    fn tray_model_handles_moderator_mute_listen_only_deafen_and_older_pages() {
        let prefs = DesktopPrefs {
            mute_label: "F8".into(),
            ..Default::default()
        };

        // Idle: leave disabled, toggles enabled.
        let idle = tray_model(&prefs, &VoiceState::default(), None);
        assert_eq!(idle.status_text, "Not in a call");
        assert_eq!(idle.mute_text, "Mute or unmute mic (F8)");
        assert!(idle.mute_enabled);
        assert!(!idle.leave_enabled);
        assert_eq!(idle.share_text, "Not sharing");
        assert!(!idle.share_enabled);
        assert_eq!(idle.resume_text, None);

        // Moderator muted: disabled with explicit reason (Item 11 / A05).
        let mod_muted = VoiceState {
            server_muted: true,
            muted: true,
            ..connected("Raid\u{202E}Chat")
        };
        let m = tray_model(&prefs, &mod_muted, None);
        assert_eq!(m.status_text, "RaidChat · Muted by a moderator");
        assert_eq!(m.mute_text, "Muted by a moderator");
        assert!(!m.mute_enabled);
        assert!(m.leave_enabled);

        // Listen only: offers "Turn on mic" (N06 / V20–V21).
        let listening = VoiceState {
            listening: true,
            muted: true,
            ..connected("Lounge")
        };
        let m = tray_model(&prefs, &listening, None);
        assert_eq!(m.status_text, "Lounge · Listening only");
        assert_eq!(m.mute_text, "Turn on mic (F8)");
        assert!(m.mute_enabled);
        assert!(
            close_notice(&listening, None)
                .contains("You’re still in Lounge. You’re listening only.")
        );

        // Deafened: mute disabled, undeafen enabled.
        let deafened = VoiceState {
            deafened: true,
            muted: true,
            ..connected("")
        };
        let m = tray_model(&prefs, &deafened, None);
        assert_eq!(m.status_text, "Deafened");
        assert_eq!(m.mute_text, "Muted while deafened (F8)");
        assert!(!m.mute_enabled);
        assert_eq!(m.deafen_text, "Undeafen (Ctrl Shift D)");

        // Older page (no room, no listening, no serverMuted): muted & live.
        let live = VoiceState {
            mic_on: true,
            ..connected("")
        };
        let m = tray_model(&prefs, &live, None);
        assert_eq!(m.status_text, "Mic on");
        assert_eq!(m.mute_text, "Mute mic (F8)");
        assert!(m.mute_enabled);
    }

    #[test]
    fn tray_model_shows_resume_when_paused_and_sanitizes_share_title() {
        let prefs = DesktopPrefs::default();
        let voice = VoiceState {
            mic_on: true,
            ..connected("General")
        };
        let paused_locked = TrayShare {
            title: "Game\n\u{202E}Window",
            paused: true,
            can_resume: false,
        };
        let m = tray_model(&prefs, &voice, Some(paused_locked));
        assert_eq!(m.status_text, "General · Mic on · Sharing paused");
        assert_eq!(m.resume_text, None);
        assert_eq!(m.share_text, "Stop sharing · Game Window");
        assert!(close_notice(&voice, Some(paused_locked)).contains("Your screen share is paused."));

        let paused_ready = TrayShare {
            can_resume: true,
            ..paused_locked
        };
        let m = tray_model(&prefs, &voice, Some(paused_ready));
        assert_eq!(m.resume_text.as_deref(), Some("Resume Game Window"));
        let tip = tray_tooltip(
            TrayStatus {
                voice: Voice::Live,
                sharing: true,
                unread: true,
            },
            &voice,
            Some(paused_ready),
        );
        assert_eq!(tip, "Noise — General (Mic on) · Unread · Sharing paused");
    }
}
