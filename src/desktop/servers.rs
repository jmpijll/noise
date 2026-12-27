//! The servers open at once in the Windows app (rc.8 P8-M).
//!
//! Every server the person opens gets its own WebView (`mod.rs`), so it stays
//! signed in and online (presence, messages, notifications, unread counts)
//! while another server or the launcher is shown. A server's page is a
//! different origin with its own session, so one WebView cannot hold two;
//! WebView2 shares one browser process between them and gives each origin
//! its own renderer. This file holds the rules, without any WebView:
//! - Opening the launcher (Add server) or another server closes nothing.
//! - At most [`MAX_OPEN`] servers are open; opening one more closes the one
//!   shown least recently, never one in voice or sharing.
//! - Voice is on one server at most: a page
//!   that reports a connected call takes voice, and the server that had it
//!   is asked to leave ([`Step::LeaveVoice`]). Only a page the person can
//!   see (`mod.rs` decides: shown, hidden a moment ago, or rejoining the
//!   call it just lost) takes voice; any other page reporting a call is
//!   asked to leave it instead, so a background server cannot take the
//!   microphone, keys or tray from the call in progress.
//! - The voice server, or else the shown page, is the [`Servers::target`]:
//!   the global voice keys and new shares act on it. Committed shares stay
//!   with their owner until stopped, even while the launcher is shown.
//! - An invite link's fragment (`#<host pin>.<token>`) is only loaded in its
//!   own server's page: what is kept, and told to the other pages and the
//!   launcher, is the server's URL without it.

use serde_json::{Value, json};

use super::config::url_origin;

/// The most servers open at once (each is a WebView2 renderer).
pub const MAX_OPEN: usize = 5;

/// The launcher's page (server pages count from 1).
pub const LAUNCHER: u64 = 0;

/// Detailed call state reported by a server page (`reportVoiceState`).
/// Older pages omit `listening`, `server_muted` and `room`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VoiceState {
    pub connected: bool,
    pub muted: bool,
    pub deafened: bool,
    pub mic_on: bool,
    pub listening: bool,
    pub server_muted: bool,
    pub room: String,
    pub(super) devices: Option<super::tray_devices::Devices>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Server {
    pub id: u64,
    /// The URL it was opened at, without an invite's fragment.
    pub url: String,
    pub origin: String,
    pub dms: u32,
    pub mentions: u32,
    unread: bool,
    browser_share: bool,
    /// True when the page's browser share is sharing a whole display (C08).
    browser_share_display: bool,
    /// Unclassified browser pick or a live display track, including a replacement.
    browser_capture_held: bool,
    /// True when the page handles `noise-desktop-lifecycle` pause/resume for
    /// its browser share (W193); older pages are stopped on lock/sleep instead.
    browser_share_can_pause: bool,
    /// True when a `canPause` page has confirmed its browser share is paused (N1b B2).
    browser_share_paused: bool,
    /// A pending join or reconnect blocks Setup without owning the tray or keys.
    voice_busy: bool,
    /// The page's call while connected.
    pub call: Option<VoiceState>,
    // A document can leave and join again before a pending Leave check.
    call_epoch: u64,
    call_id: Option<Value>,
    /// Asked to leave its call (voice moved on): until it has, its reports
    /// do not take voice back.
    leaving: bool,
}

/// What `mod.rs` does to the WebViews, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Make a page for `url`; it is shown (a `Show` follows).
    Create { id: u64, url: String },
    /// Load `url` in open page `id`: an invite link for a server already
    /// open (only its fragment changes, so the page stays).
    Navigate { id: u64, url: String },
    /// Show page `id` (or the launcher), hiding the others.
    Show(u64),
    /// Close page `id`: its WebView goes, with its call.
    Close(u64),
    /// Ask page `id` to leave its call: voice moved to another server.
    LeaveVoice(u64),
    /// Tell page `id` that voice moved to it from the server at `from`.
    VoiceMoved { id: u64, from: String },
}

#[derive(Debug, Default)]
pub struct Servers {
    /// Open servers, the one shown least recently first.
    open: Vec<Server>,
    /// The shown page: `LAUNCHER` or an open server.
    shown: u64,
    voice: Option<u64>,
    /// The page whose call ended by its own report while it had voice (a
    /// dropped connection): it may take voice back from the background.
    rejoin: Option<u64>,
    sharing: Option<u64>,
    next_id: u64,
}

impl Servers {
    /// Show the server at `url` (normalised), opening it if needed.
    pub fn open(&mut self, url: &str) -> Vec<Step> {
        let Some(origin) = url_origin(url) else { return Vec::new() };
        if let Some(id) = self.by_origin(&origin) {
            let mut steps = self.show(id);
            if url.contains('#') {
                steps.push(Step::Navigate { id, url: url.to_owned() });
            }
            return steps;
        }
        let mut steps = Vec::new();
        if self.open.len() >= MAX_OPEN
            && let Some(at) = self.open.iter().position(|s| Some(s.id) != self.voice && Some(s.id) != self.sharing)
        {
            steps.push(Step::Close(self.open.remove(at).id));
        }
        self.next_id += 1;
        let id = self.next_id;
        self.open.push(Server {
            id, url: without_fragment(url).to_owned(), origin, dms: 0, mentions: 0, unread: false,
            voice_busy: false, call: None, call_epoch: 0, call_id: None,
            browser_share: false, browser_share_display: false, browser_capture_held: false,
            browser_share_can_pause: false, browser_share_paused: false, leaving: false,
        });
        self.shown = id;
        steps.push(Step::Create { id, url: url.to_owned() });
        steps.push(Step::Show(id));
        steps
    }

    /// Show open page `id` (or the launcher).
    pub fn show(&mut self, id: u64) -> Vec<Step> {
        if id != LAUNCHER {
            let Some(at) = self.open.iter().position(|s| s.id == id) else { return Vec::new() };
            let server = self.open.remove(at);
            self.open.push(server);
        }
        self.shown = id;
        vec![Step::Show(id)]
    }

    /// Close the open server at `origin`; the most recent other one (or the
    /// launcher) is shown if it was.
    pub fn close(&mut self, origin: &str) -> Vec<Step> {
        let Some(at) = self.open.iter().position(|s| s.origin == origin) else { return Vec::new() };
        let id = self.open.remove(at).id;
        if self.voice == Some(id) {
            self.voice = None;
        }
        if self.rejoin == Some(id) {
            self.rejoin = None;
        }
        if self.sharing == Some(id) {
            self.sharing = None;
        }
        let mut steps = vec![Step::Close(id)];
        if self.shown == id {
            let next = self.open.last().map_or(LAUNCHER, |s| s.id);
            steps.extend(self.show(next));
        }
        steps
    }

    /// Page `id`'s document went (a navigation or reload): its call with it.
    pub fn navigated(&mut self, id: u64) {
        self.report_call(id, None);
        self.report_unread(id, 0, 0, false);
        self.report_browser_share(id, false);
        self.browser_capture_privacy(id, false);
    }

    /// Page `id` reports its call. `may_take`: the page may take voice from
    /// the server that has it (see the module notes); otherwise a call it
    /// reports is not followed and it is asked to leave it.
    pub fn report_voice_state(
        &mut self,
        id: u64,
        state: Option<VoiceState>,
        call_id: Option<&Value>,
        busy: bool,
        may_take: bool,
    ) -> Vec<Step> {
        let state = state.map(|mut s| {
            s.connected = true;
            s.mic_on = s.mic_on && !s.muted && !s.deafened && !s.listening && !s.server_muted;
            s
        });
        let Some(server) = self.open.iter_mut().find(|s| s.id == id) else {
            return Vec::new();
        };
        server.voice_busy = busy;
        let connected = state.is_some();
        // Older pages omit callId. Their first disconnected report retires
        // this call even if they immediately rejoin the very same room.
        let call_id = call_id.filter(|v| {
            v.is_u64() || v.as_str().is_some_and(|s| !s.is_empty() && s.len() <= 128)
        });
        if !connected {
            server.call_id = None;
        } else {
            if server.call.is_none() || call_id.is_some_and(|v| server.call_id.as_ref().is_some_and(|old| v != old)) {
                server.call_epoch = server.call_epoch.wrapping_add(1);
            }
            if let Some(id) = call_id {
                server.call_id = Some(id.clone());
            }
        }
        server.call = state;
        if !connected {
            server.leaving = false;
        } else if server.leaving {
            return Vec::new();
        }
        let mut steps = Vec::new();
        if connected && self.voice != Some(id) {
            if !may_take {
                // Not followed: the voice keys, tray and sharing stay with
                // the call in progress, and this page leaves its call (or
                // is reloaded if it keeps it, `mod.rs`).
                server.leaving = true;
                return vec![Step::LeaveVoice(id)];
            }
            if let Some(prev) = self.voice.and_then(|v| self.open.iter_mut().find(|s| s.id == v)) {
                prev.leaving = true;
                steps.push(Step::LeaveVoice(prev.id));
                steps.push(Step::VoiceMoved { id, from: prev.origin.clone() });
            }
            self.voice = Some(id);
            self.rejoin = None;
        } else if !connected && self.voice == Some(id) {
            self.voice = None;
            self.rejoin = Some(id);
        }
        steps
    }

    /// Page `id` reports its call (legacy tuple shape kept for tests).
    #[cfg(test)]
    pub fn report_voice(
        &mut self,
        id: u64,
        call: Option<(bool, bool)>,
        mic_on: bool,
        may_take: bool,
    ) -> Vec<Step> {
        let state = call.map(|(muted, deafened)| VoiceState {
            connected: true,
            muted,
            deafened,
            mic_on,
            listening: false,
            server_muted: false,
            room: String::new(),
            devices: None,
        });
        self.report_voice_state(id, state, None, false, may_take)
    }

    pub fn mic_on(&self) -> bool {
        self.voice
            .and_then(|id| self.get(id))
            .and_then(|s| s.call.as_ref())
            .is_some_and(|c| c.mic_on)
    }

    pub fn has_unread(&self) -> bool {
        self.open.iter().any(|s| s.unread || s.dms > 0 || s.mentions > 0)
    }

    /// As in the web app, ordinary channel activity gets a dot only.
    pub fn badge_count(&self) -> u64 {
        self.open.iter().map(|s| u64::from(s.dms) + u64::from(s.mentions)).sum()
    }

    pub fn report_browser_share(&mut self, id: u64, active: bool) {
        self.report_browser_share_state(id, active, false, false, false);
    }

    pub fn report_browser_share_state(
        &mut self,
        id: u64,
        active: bool,
        screen: bool,
        can_pause: bool,
        paused: bool,
    ) {
        if let Some(server) = self.open.iter_mut().find(|s| s.id == id) {
            server.browser_share = active;
            server.browser_share_display = active && screen;
            server.browser_share_can_pause = active && can_pause;
            server.browser_share_paused = active && can_pause && paused;
        }
    }

    /// Leaving, paused or in the middle of choosing a display still counts.
    pub fn blocks_update(&self) -> bool {
        self.sharing.is_some() || self.open.iter().any(|s| {
            s.voice_busy || s.call.is_some() || s.browser_share || s.browser_capture_held
        })
    }

    pub fn browser_share(&self) -> Option<u64> {
        self.open.iter().rev().find(|s| s.browser_share).map(|s| s.id)
    }

    pub fn browser_capture_privacy(&mut self, id: u64, held: bool) {
        if let Some(server) = self.open.iter_mut().find(|s| s.id == id) {
            server.browser_capture_held = held;
        }
    }

    /// Keep a reported display covered until the page confirms its replacement.
    pub fn is_browser_sharing_display(&self) -> bool {
        self.open.iter().any(|s| s.browser_capture_held || s.browser_share_display)
    }

    pub fn browser_share_sending(&self, id: u64) -> bool {
        self.get(id).is_some_and(|s| s.browser_share && !s.browser_share_paused)
    }

    /// Open server pages currently transmitting an unpaused browser share:
    /// returns `(page_id, can_pause)` for N1b B2 lock/sleep enforcement.
    pub fn active_browser_share_pages(&self) -> Vec<(u64, bool)> {
        self.open
            .iter()
            .filter(|s| s.browser_share && !(s.browser_share_can_pause && s.browser_share_paused))
            .map(|s| (s.id, s.browser_share_can_pause))
            .collect()
    }

    /// Page `id` reports its call: `Some((muted, deafened))` while connected.
    /// A page the person is looking at; see [`Servers::report_voice_state`].
    pub fn report_call(&mut self, id: u64, call: Option<(bool, bool)>) -> Vec<Step> {
        let state = call.map(|(muted, deafened)| VoiceState {
            connected: true,
            muted,
            deafened,
            mic_on: !muted && !deafened,
            listening: false,
            server_muted: false,
            room: String::new(),
            devices: None,
        });
        self.report_voice_state(id, state, None, false, true)
    }

    /// The page that may take voice back from the background: the call it
    /// had ended by its own report and no other server has taken voice.
    pub fn rejoin(&self) -> Option<u64> {
        self.rejoin.filter(|_| self.voice.is_none())
    }

    /// Page `id`'s unread counts; whether they changed.
    pub fn report_unread(&mut self, id: u64, dms: u32, mentions: u32, unread: bool) -> bool {
        match self.open.iter_mut().find(|s| s.id == id) {
            Some(s) if (s.dms, s.mentions, s.unread) != (dms, mentions, unread) => {
                (s.dms, s.mentions, s.unread) = (dms, mentions, unread);
                true
            }
            _ => false,
        }
    }

    pub fn get(&self, id: u64) -> Option<&Server> {
        self.open.iter().find(|s| s.id == id)
    }

    pub fn by_origin(&self, origin: &str) -> Option<u64> {
        self.open.iter().find(|s| s.origin == origin).map(|s| s.id)
    }

    pub fn shown(&self) -> u64 {
        self.shown
    }

    pub fn voice(&self) -> Option<u64> {
        self.voice
    }

    pub fn call_epoch(&self, id: u64) -> Option<u64> {
        self.get(id).filter(|s| s.call.is_some()).map(|s| s.call_epoch)
    }

    /// Whether page `id` still reports a call.
    #[cfg(test)]
    pub fn in_call(&self, id: u64) -> bool {
        self.get(id).is_some_and(|s| s.call.is_some())
    }

    /// Pin only a committed native share. A picker or pending request
    /// on the old page is still retired when the user switches servers.
    pub fn set_sharing(&mut self, owner: Option<u64>) -> bool {
        let owner = owner.filter(|&id| self.get(id).is_some());
        let changed = self.sharing != owner;
        self.sharing = owner;
        changed
    }

    pub fn share_target(&self) -> u64 {
        self.sharing.unwrap_or_else(|| self.target())
    }

    /// The page the global voice keys and tray audio controls act on.
    pub fn target(&self) -> u64 {
        self.voice.unwrap_or(self.shown)
    }

    /// Full voice state of the server currently in voice (or disconnected).
    pub fn voice_detail(&self) -> VoiceState {
        self.voice
            .and_then(|v| self.get(v))
            .and_then(|s| s.call.clone())
            .unwrap_or_default()
    }

    /// The voice server's (connected, muted, deafened), for callers/tests.
    pub fn voice_state(&self) -> (bool, bool, bool) {
        let v = self.voice_detail();
        (v.connected, v.muted, v.deafened)
    }

    /// The open servers for the pages (`getState().openServers` and the
    /// `noise-desktop-servers` event), the one shown least recently first:
    /// URLs without fragments, counts and flags only.
    pub fn status(&self) -> Value {
        Value::Array(
            self.open
                .iter()
                .map(|s| {
                    json!({
                        "url": s.url,
                        "shown": s.id == self.shown,
                        "voice": Some(s.id) == self.voice,
                        "sharing": s.browser_share || Some(s.id) == self.sharing,
                        "dms": s.dms,
                        "mentions": s.mentions,
                    })
                })
                .collect(),
        )
    }
}

/// `url` without its fragment (an invite's host pin and admission token).
pub fn without_fragment(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_paused_share_or_hidden_call_still_blocks_an_update() {
        let mut s = Servers::default();
        s.open(A);
        s.report_voice(1, Some((true, false)), false, true);
        s.show(LAUNCHER);
        assert!(s.blocks_update());
        s.report_browser_share_state(1, true, true, true, true);
        s.report_voice(1, None, false, false);
        assert!(s.blocks_update());
        s.report_browser_share_state(1, false, false, false, false);
        s.browser_capture_privacy(1, true);
        assert!(s.blocks_update());
        s.browser_capture_privacy(1, false);
        assert!(!s.blocks_update());
    }

    const A: &str = "https://a.example/client/";
    const B: &str = "https://b.example/client/";

    #[test]
    fn share_without_voice_survives_switch_launcher_and_eviction_until_stopped() {
        let mut s = Servers::default();
        s.open(A);
        assert!(s.set_sharing(Some(1)));
        s.open(B);
        assert_eq!(s.target(), 2);
        assert_eq!(s.share_target(), 1);
        assert_eq!(s.status()[0]["sharing"], true);
        s.show(LAUNCHER);
        assert_eq!(s.share_target(), 1);
        for n in 0..MAX_OPEN {
            s.open(&format!("https://s{n}.example/client/"));
        }
        assert!(s.get(1).is_some());
        assert_eq!(s.share_target(), 1);
        assert!(s.set_sharing(None));
        assert_eq!(s.share_target(), s.shown());
        s.set_sharing(Some(1));
        s.close("https://a.example");
        assert_eq!(s.share_target(), s.shown());
        assert!(!s.set_sharing(Some(1)), "late event cannot resurrect a closed page");
    }

    #[test]
    fn browser_pick_hides_private_notifications_without_inventing_a_live_share() {
        let mut s = Servers::default();
        s.open(A);
        s.open(B);
        s.browser_capture_privacy(1, true);
        assert!(s.is_browser_sharing_display());
        assert_eq!(s.browser_share(), None);
        s.report_browser_share_state(1, true, false, true, false);
        assert!(s.is_browser_sharing_display(), "old window report during switch");
        s.report_browser_share_state(1, true, true, true, false);
        s.browser_capture_privacy(1, false);
        assert!(s.is_browser_sharing_display(), "display to window still pending");
        s.report_browser_share_state(1, true, false, true, false);
        assert!(!s.is_browser_sharing_display());
        s.browser_capture_privacy(2, true);
        s.navigated(2);
        assert!(!s.is_browser_sharing_display());
    }

    #[test]
    fn pending_voice_blocks_setup_without_taking_a_call() {
        let mut s = Servers::default();
        s.open(A);
        s.open(B);
        s.show(LAUNCHER);
        assert!(s.report_voice_state(1, None, None, true, false).is_empty());
        assert!(s.blocks_update());
        assert_eq!(s.voice(), None);
        assert_eq!(s.call_epoch(1), None);
        assert!(!s.in_call(1) && !s.mic_on() && !s.voice_detail().connected);
        s.report_voice_state(1, None, None, false, false);
        assert!(!s.blocks_update(), "cancelled join");

        s.report_call(1, Some((false, false)));
        s.report_voice_state(2, None, None, true, true);
        assert_eq!(s.voice(), Some(1), "pending B cannot take A's tray");
        s.report_voice_state(1, None, None, true, false);
        assert_eq!(s.voice(), None, "reconnecting");
        s.navigated(2);
        assert!(s.blocks_update(), "A remains busy behind the launcher");
        s.navigated(1);
        assert!(!s.blocks_update());
        s.report_voice_state(2, None, None, true, true);
        s.close("https://b.example");
        assert!(!s.blocks_update(), "closed pages cannot hold the gate");
    }

    #[test]
    fn leave_check_is_scoped_to_one_call_even_in_the_same_document() {
        let mut s = Servers::default();
        s.open(A);
        s.report_call(1, Some((false, false)));
        let first = s.call_epoch(1).unwrap();
        s.report_call(1, Some((true, false)));
        assert_eq!(s.call_epoch(1), Some(first), "mute does not cancel Leave");
        s.report_call(1, None);
        assert_eq!(s.call_epoch(1), None);
        s.report_call(1, Some((false, false)));
        assert_ne!(s.call_epoch(1), Some(first));
        let state = Some(VoiceState::default());
        s.report_voice_state(1, state.clone(), Some(&json!("a")), false, true);
        let second = s.call_epoch(1).unwrap();
        s.report_voice_state(1, state, Some(&json!("b")), false, true);
        assert_ne!(s.call_epoch(1), Some(second));
    }

    #[test]
    fn taskbar_counts_mentions_and_dms_even_on_hidden_servers_and_clears_with_them() {
        let mut s = Servers::default();
        s.open(A);
        s.open(B);
        s.report_unread(1, 0, 0, true);
        assert!(s.has_unread());
        assert_eq!(s.badge_count(), 0);
        s.report_unread(1, 2, 1, false);
        s.report_unread(2, 0, 3, true);
        assert_eq!(s.badge_count(), 6);
        s.navigated(2);
        assert_eq!(s.badge_count(), 3);
        s.report_unread(1, u32::MAX, u32::MAX, false);
        assert_eq!(s.badge_count(), 2 * u64::from(u32::MAX));
        s.close("https://a.example");
        assert_eq!(s.badge_count(), 0);
        assert!(!s.has_unread());
    }

    #[test]
    fn adding_a_server_keeps_the_current_one_open_and_online() {
        let mut s = Servers::default();
        assert_eq!(s.open(A), vec![Step::Create { id: 1, url: A.into() }, Step::Show(1)]);
        assert!(s.report_unread(1, 0, 2, true));
        assert!(!s.report_unread(1, 0, 2, true), "unchanged");
        // Add server: the launcher is shown, A stays open.
        assert_eq!(s.show(LAUNCHER), vec![Step::Show(LAUNCHER)]);
        assert_eq!(s.target(), LAUNCHER);
        assert_eq!(s.open(B), vec![Step::Create { id: 2, url: B.into() }, Step::Show(2)]);
        assert_eq!(s.status()[0]["url"], A);
        assert_eq!(s.status()[0]["mentions"], 2);
        assert_eq!(s.status()[1]["shown"], true);
        // Back to A: shown again, not made again.
        assert_eq!(s.open(A), vec![Step::Show(1)]);
        // An invite link for an open server goes to its page.
        let invite = "https://b.example/client/#pin.inv";
        assert_eq!(s.open(invite), vec![Step::Show(2), Step::Navigate { id: 2, url: invite.into() }]);
    }

    /// Review M1: an invite's fragment (the host pin and a live admission
    /// token) goes only to its own server's page, never to the other pages
    /// or the launcher, and Back (the launcher's last open server) returns
    /// to the server, not to the invite.
    #[test]
    fn an_invite_fragment_reaches_only_its_own_page() {
        let mut s = Servers::default();
        s.open(A);
        let invite = "https://b.example/client/#0123abcd.secret-token~room";
        assert_eq!(s.open(invite), vec![Step::Create { id: 2, url: invite.into() }, Step::Show(2)]);
        let again = "https://b.example/client/#0123abcd.other-token";
        assert_eq!(s.open(again), vec![Step::Show(2), Step::Navigate { id: 2, url: again.into() }]);
        s.show(LAUNCHER);
        let status = s.status();
        assert!(!status.to_string().contains('#'), "{status}");
        assert_eq!(s.get(2).unwrap().url, B);
        assert_eq!(status[1]["url"], B);
        // Back: B is shown again, and its page is not sent to the invite.
        assert_eq!(s.open(status[1]["url"].as_str().unwrap()), vec![Step::Show(2)]);
        assert_eq!(without_fragment(invite), B);
        assert_eq!(without_fragment(A), A);
    }

    #[test]
    fn voice_moves_from_a_to_b_and_stays_on_a_while_b_is_shown() {
        let mut s = Servers::default();
        s.open(A);
        assert!(s.report_call(1, Some((false, false))).is_empty());
        assert_eq!(s.voice_state(), (true, false, false));
        // B shown for chat: voice, keys, tray and sharing stay on A.
        s.open(B);
        assert_eq!((s.shown(), s.voice(), s.target()), (2, Some(1), 1));
        // A non-voice page that is not in a call changes nothing.
        assert!(s.report_call(2, None).is_empty());
        assert_eq!(s.voice(), Some(1));
        // Joining voice on B leaves voice on A, with a notice on B.
        assert_eq!(
            s.report_call(2, Some((true, false))),
            vec![Step::LeaveVoice(1), Step::VoiceMoved { id: 2, from: "https://a.example".into() }]
        );
        assert_eq!((s.voice(), s.target(), s.voice_state()), (Some(2), 2, (true, true, false)));
        assert!(s.in_call(1), "until A reports it left");
        // A reporting its call again before it has left (a reconnect) does
        // not take voice back from B.
        assert!(s.report_call(1, Some((false, false))).is_empty());
        assert_eq!(s.voice(), Some(2));
        // A leaving afterwards does not take voice from B.
        assert!(s.report_call(1, None).is_empty());
        assert_eq!(s.voice(), Some(2));
        // Once it left, joining again on A moves voice back.
        assert_eq!(s.report_call(1, Some((false, false)))[0], Step::LeaveVoice(2));
        assert_eq!(s.voice(), Some(1));
        s.report_call(1, None);
        // B, asked to leave, reloads: its call ends with the page, and the
        // target is the shown page.
        s.show(1);
        s.navigated(2);
        assert_eq!((s.voice(), s.target(), s.voice_state()), (None, 1, (false, false, false)));
        assert!(!s.in_call(2));
    }

    /// Whole-repository review, isolation: a hidden page reporting a call
    /// never takes voice from the server in a call, nor starts one; the call
    /// it holds is asked to end. A dropped call may come back from the
    /// background, and a shown page still moves voice as before.
    #[test]
    fn a_hidden_page_cannot_take_voice_but_the_owner_may_rejoin() {
        let mut s = Servers::default();
        s.open(A);
        s.open(B);
        assert!(
            s.report_voice(2, Some((false, false)), true, true)
                .is_empty()
        );
        s.show(1);
        // B keeps its call in the background: its reports change nothing.
        assert!(
            s.report_voice(2, Some((true, false)), false, false)
                .is_empty()
        );
        assert_eq!((s.voice(), s.voice_state()), (Some(2), (true, true, false)));
        // Hidden A reports a call: refused and asked to leave, voice stays.
        assert_eq!(
            s.report_voice(1, Some((false, false)), true, false),
            vec![Step::LeaveVoice(1)]
        );
        assert_eq!((s.voice(), s.target()), (Some(2), 2));
        assert!(
            !s.mic_on(),
            "the voice owner is muted; A's microphone is not followed"
        );
        // Its further reports while leaving are ignored, not repeated.
        assert!(
            s.report_voice(1, Some((false, false)), true, false)
                .is_empty()
        );
        assert!(s.report_voice(1, None, false, false).is_empty());
        // B's connection drops in the background and comes back.
        assert!(s.report_voice(2, None, false, false).is_empty());
        assert_eq!((s.voice(), s.rejoin()), (None, Some(2)));
        // A hidden page that did not have the call still cannot start one.
        s.show(LAUNCHER);
        assert_eq!(
            s.report_voice(1, Some((false, false)), true, false),
            vec![Step::LeaveVoice(1)]
        );
        s.report_voice(1, None, false, false);
        assert_eq!(s.voice(), None);
        // mod.rs lets the rejoining page take voice from the background.
        assert!(
            s.report_voice(2, Some((false, false)), true, true)
                .is_empty()
        );
        assert_eq!((s.voice(), s.rejoin()), (Some(2), None));
        // The shown page joining moves voice as before.
        s.show(1);
        assert_eq!(
            s.report_voice(1, Some((false, false)), true, true),
            vec![
                Step::LeaveVoice(2),
                Step::VoiceMoved {
                    id: 1,
                    from: "https://b.example".into()
                }
            ]
        );
        assert_eq!(s.rejoin(), None, "a page asked to leave cannot rejoin");
        // Closing the page that may rejoin forgets it.
        s.report_voice(1, None, false, true);
        assert_eq!(s.rejoin(), Some(1));
        s.close("https://a.example");
        assert_eq!(s.rejoin(), None);
    }

    #[test]
    fn the_cap_closes_the_least_recently_shown_server_but_never_voice() {
        let mut s = Servers::default();
        let url = |n: usize| format!("https://s{n}.example/client/");
        for n in 1..=MAX_OPEN {
            s.open(&url(n));
        }
        s.report_call(1, Some((false, false)));
        s.show(2);
        // s1 is in voice and s3 is now the least recently shown.
        let steps = s.open(&url(9));
        assert_eq!(steps[0], Step::Close(3));
        assert!(matches!(steps[1], Step::Create { id: 6, .. }));
        assert_eq!(s.status().as_array().unwrap().len(), MAX_OPEN);
        assert_eq!(s.voice(), Some(1));
    }

    #[test]
    fn closing_a_server_shows_the_last_one_or_the_launcher() {
        let mut s = Servers::default();
        s.open(A);
        s.open(B);
        s.report_call(2, Some((false, false)));
        assert_eq!(s.close("https://b.example"), vec![Step::Close(2), Step::Show(1)]);
        assert_eq!(s.voice(), None);
        assert_eq!(s.close("https://nope.example"), Vec::new());
        // Closing a hidden one leaves the shown page alone.
        s.open(B);
        s.show(LAUNCHER);
        assert_eq!(s.close("https://a.example"), vec![Step::Close(1)]);
        assert_eq!(s.close("https://b.example"), vec![Step::Close(3)]);
        assert_eq!(s.shown(), LAUNCHER);
        assert_eq!(s.show(42), Vec::new(), "not open");
    }
}
