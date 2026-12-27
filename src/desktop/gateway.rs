//! A server page whose main document did not load (RC9 audit 5).
//!
//! The liveness check (`watchdog.rs`) only asks whether the page's script
//! answers, and a proxy's error page answers as well as Noise does. This
//! file judges each top-level load of a server's page instead, from
//! WebView2's NavigationCompleted (the HTTP status of the main document, or
//! the network error) and a check that the Noise app is in the document:
//! - A gateway answer (502, 503, 504, 408, 429 and Cloudflare's 520-530), no
//!   answer at all (DNS, refused, reset, timed out) is retried automatically
//!   at most [`MAX_AUTOMATIC`] times with [`BACKOFF`]. Other HTTP errors,
//!   successful non-Noise documents (such as a proxy login) and a
//!   refused certificate are the server's own answer: they are shown, and
//!   retried only when the person asks.
//! - A failure counts only when the page, probed afterwards, is not running
//!   Noise ([`APP_PROBE`]): a download or a navigation the page refused
//!   also ends without success, and leaves the call alone.
//! - Each page has its own [`PageLoad`]: one server failing never reloads
//!   another, and never counts towards the watchdog's restart budget.
//! - Any navigation of the page cancels the automatic retry it waited for
//!   (its number no longer matches); a load that starts Noise ends the
//!   failure and starts the count over.
//! - The person's Retry ([`PageLoad::manual_retry`]) is separate from the
//!   automatic ones: it reloads at once and gives a fresh budget.

use std::time::{Duration, Instant};

/// WebView2's `COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED`: a
/// navigation that was replaced or refused (the navigation handler), not a
/// failure.
const WEB_ERROR_OPERATION_CANCELED: i32 = 14;
/// Certificate errors (1-5), a failed redirect (15) and required
/// credentials (17, 18): the server's or the network's answer, not an outage.
const WEB_ERRORS_REFUSED: [i32; 8] = [1, 2, 3, 4, 5, 15, 17, 18];

/// Waits before automatic retries one, two, ...; the last repeats.
pub const BACKOFF: [Duration; 6] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(20),
    Duration::from_secs(40),
    Duration::from_secs(60),
];
/// Automatic retries in a row before only the person's Retry is left
/// (about five minutes in all).
pub const MAX_AUTOMATIC: u32 = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The proxy or gateway in front of the server answered for it.
    Gateway(u16),
    /// The server's own HTTP error for the page.
    Http(u16),
    /// No answer (a WebView2 web error status).
    Network(i32),
    /// A refused certificate, a failed redirect or required credentials.
    Refused(i32),
    /// The server answered, but the page is not Noise (a placeholder or a
    /// proxy's default page).
    NotNoise,
}

impl Failure {
    /// Whether it is retried automatically.
    pub fn transient(&self) -> bool {
        // A successful HTTP document may be a same-origin sign-in page.
        // Only transport and explicitly transient HTTP errors merit a reload.
        matches!(self, Self::Gateway(_) | Self::Network(_))
    }

    /// For the launcher: what went wrong, in a sentence.
    pub fn message(&self) -> String {
        match self {
            Self::Gateway(status) => format!(
                "Can’t reach the server through its proxy (HTTP {status})."
            ),
            Self::Http(status) => format!("The server answered HTTP {status}."),
            Self::Network(code) => {
                format!("Can’t reach the server (network error {code}).")
            }
            Self::Refused(code) => format!(
                "Couldn’t connect to the server. Check its certificate or your sign-in (error {code})."
            ),
            Self::NotNoise => "The server answered, but Noise did not start there.".to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Not a result: the navigation was replaced or refused.
    Ignore,
    /// The document arrived: check that it is Noise.
    Loaded,
    Failed(Failure),
}

/// Judge a finished main-document navigation: `status` is its HTTP status
/// (0 without an HTTP answer), `success` WebView2's IsSuccess and
/// `web_error` its WebErrorStatus.
pub fn classify(status: u16, success: bool, web_error: i32) -> Verdict {
    if web_error == WEB_ERROR_OPERATION_CANCELED && !success {
        return Verdict::Ignore;
    }
    match status {
        0 | 200..=399 if success => Verdict::Loaded,
        0 | 200..=399 if WEB_ERRORS_REFUSED.contains(&web_error) => {
            Verdict::Failed(Failure::Refused(web_error))
        }
        0 | 200..=399 => Verdict::Failed(Failure::Network(web_error)),
        408 | 429 | 502 | 503 | 504 | 520..=530 => Verdict::Failed(Failure::Gateway(status)),
        _ => Verdict::Failed(Failure::Http(status)),
    }
}

/// What `mod.rs` does next for the page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    Nothing,
    /// Check that document `generation` runs Noise (`PageLoad::probed`).
    Probe(u64),
    /// The load failed. `retry`: reload after the wait unless the page
    /// navigated meanwhile (`PageLoad::due` with this number); `None`: only
    /// when the person asks.
    Failed {
        retry: Option<(Duration, u64)>,
    },
    /// Noise started again after a failure.
    Recovered,
}

/// One server page's loads.
#[derive(Default)]
pub struct PageLoad {
    // In-memory only. Never include a pending invitation in logs or settings.
    invite: Option<String>,
    /// Counts the page's navigations; a probe or retry for an older one is
    /// stale.
    generation: u64,
    /// Automatic retries since Noise last started (or the person's Retry).
    attempts: u32,
    failure: Option<Failure>,
    /// The automatic retry waited for: its number and when it is due.
    scheduled: Option<(u64, Instant)>,
    /// A failure reported for the current navigation, held until the probe
    /// shows that it replaced Noise (a download or a refused navigation
    /// also ends without success, and leaves Noise running).
    pending: Option<Failure>,
    probing: bool,
    /// A retry (automatic or the person's) is loading.
    /// One attempt for this navigation only, after the probe confirms
    /// that no Noise page survived. HTTP errors stay on their usual path.
    offline: bool,
    retrying: bool,
}

impl PageLoad {
    pub fn opening(url: &str) -> Self {
        Self {
            invite: url.contains('#').then(|| url.to_owned()),
            ..Self::default()
        }
    }

    /// An explicit replacement invalidates even a probe already in flight.
    pub fn replace_request(&mut self, url: &str) {
        self.navigation_started();
        self.attempts = 0;
        self.invite = url.contains('#').then(|| url.to_owned());
    }

    pub fn retry_url<'a>(&'a self, clean: &'a str) -> &'a str {
        self.invite.as_deref()
            .filter(|url| url.split_once('#').is_some_and(|(base, _)| base == clean))
            .unwrap_or(clean)
    }

    /// A top-level navigation of the page started (any: the page's own, a
    /// retry, a reload by the watchdog): a retry still waiting is cancelled.
    pub fn navigation_started(&mut self) {
        self.offline = false;
        self.generation += 1;
        self.probing = false;
        self.scheduled = None;
        self.pending = None;
    }

    pub fn finished(&mut self, status: Option<u16>, success: bool, web_error: i32) -> Plan {
        // COREWEBVIEW2_WEB_ERROR_STATUS: no response and an explicit
        // unreachable server, timeout, lost connection or failed DNS lookup.
        self.offline = status == Some(0) && !success && matches!(web_error, 6 | 7 | 9..=13);
        self.completed(classify(status.unwrap_or(0), success, web_error))
    }

    pub fn take_offline(&mut self) -> bool {
        std::mem::take(&mut self.offline) && self.invite.is_none()
    }

    /// The main document finished loading, with `verdict` (`classify`).
    /// Either way the page is probed (`APP_PROBE`): a failure counts only
    /// if Noise is not running in the page.
    pub fn completed(&mut self, verdict: Verdict) -> Plan {
        self.probing = verdict != Verdict::Ignore;
        match verdict {
            Verdict::Ignore => Plan::Nothing,
            Verdict::Loaded => {
                self.pending = None;
                Plan::Probe(self.generation)
            }
            Verdict::Failed(failure) => {
                self.pending = Some(failure);
                Plan::Probe(self.generation)
            }
        }
    }

    /// The probe of document `generation`: `Some(true)` when Noise is in
    /// it, `Some(false)` when it is not, `None` when it could not tell (not
    /// a web page, such as WebView2's own error page, or no answer within
    /// [`PROBE_TIMEOUT`]). An unknown page after a reported failure is that
    /// failure; after a load, nothing to judge.
    pub fn probed(&mut self, generation: u64, started: Option<bool>, now: Instant) -> Plan {
        if generation != self.generation || !std::mem::take(&mut self.probing) {
            return Plan::Nothing;
        }
        let pending = self.pending.take();
        match started {
            None => pending.map_or(Plan::Nothing, |failure| self.failed(failure, now)),
            Some(false) => self.failed(pending.unwrap_or(Failure::NotNoise), now),
            Some(true) => {
                self.invite = None;
                self.retrying = false;
                self.attempts = 0;
                self.scheduled = None;
                if self.failure.take().is_some() {
                    Plan::Recovered
                } else {
                    Plan::Nothing
                }
            }
        }
    }

    fn failed(&mut self, failure: Failure, now: Instant) -> Plan {
        self.retrying = false;
        let transient = failure.transient();
        self.failure = Some(failure);
        if !transient || self.attempts >= MAX_AUTOMATIC {
            self.scheduled = None;
            return Plan::Failed { retry: None };
        }
        let wait = BACKOFF[(self.attempts as usize).min(BACKOFF.len() - 1)];
        self.scheduled = Some((self.generation, now + wait));
        Plan::Failed {
            retry: Some((wait, self.generation)),
        }
    }

    /// Whether automatic retry `generation` is still wanted; once. It then
    /// counts towards [`MAX_AUTOMATIC`].
    pub fn due(&mut self, generation: u64) -> bool {
        if self.scheduled.is_some_and(|(g, _)| g == generation) {
            self.scheduled = None;
            self.attempts += 1;
            self.retrying = true;
            true
        } else {
            false
        }
    }

    /// The person chose Retry: reload now, with a fresh budget of automatic
    /// retries after it.
    pub fn manual_retry(&mut self) {
        self.attempts = 0;
        self.scheduled = None;
        self.retrying = true;
    }

    /// A retry is loading (its result is not in yet).
    pub fn retrying(&self) -> bool {
        self.retrying
    }

    /// Why the page's last load failed, until Noise starts in it.
    pub fn failure(&self) -> Option<&Failure> {
        self.failure.as_ref()
    }

    /// When the waiting automatic retry is due, from `now`.
    pub fn retry_in(&self, now: Instant) -> Option<Duration> {
        self.scheduled
            .map(|(_, at)| at.saturating_duration_since(now))
    }
}

/// How long the probe may take before the page counts as unknown.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Evaluated in a loaded page: `"noise"` when the Noise web client is in
/// it (its build marker, or the sign-in form every version has), `"other"`
/// when not, `"skip"` for a document that is not a web page.
pub const APP_PROBE: &str = r#"(function () {
  try {
    if (!/^https?:$/.test(location.protocol)) return 'skip';
    return document.querySelector('meta[name="noise-build"]') || document.getElementById('submit-login') ? 'noise' : 'other';
  } catch (e) {
    return 'skip';
  }
})()"#;

/// `APP_PROBE`'s answer (a JSON string), for `PageLoad::probed`.
pub fn parse_probe(result: &str) -> Option<bool> {
    match serde_json::from_str::<String>(result).ok()?.as_str() {
        "noise" => Some(true),
        "other" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_disconnected_main_request_can_use_saved_files_and_only_once() {
        for error in 0..=19 {
            let mut page = PageLoad::default();
            let plan = page.finished(Some(0), false, error);
            if let Plan::Probe(g) = plan {
                page.probed(g, Some(false), Instant::now());
            }
            assert_eq!(page.take_offline(), matches!(error, 6 | 7 | 9..=13));
            assert!(!page.take_offline());
        }
        let mut page = PageLoad::default();
        page.finished(None, false, 12);
        assert!(!page.take_offline(), "unknown HTTP status is not a confirmed outage");
        for status in [200, 302, 401, 403, 404, 408, 409, 429, 500, 502, 503, 504] {
            page.finished(Some(status), false, 12);
            assert!(!page.take_offline());
        }
        page.finished(Some(0), false, 13);
        page.navigation_started();
        assert!(!page.take_offline());
        page.replace_request("https://a.example/client/#invitation");
        page.finished(Some(0), false, 7);
        assert!(!page.take_offline());
    }

    #[test]
    fn main_document_results_are_classified() {
        // Gateway answers are retried; the server's own errors are not.
        for status in [502, 503, 504, 408, 429, 520, 522, 530] {
            let Verdict::Failed(f) = classify(status, false, 0) else {
                panic!("{status}")
            };
            assert_eq!(f, Failure::Gateway(status));
            assert!(f.transient());
        }
        for status in [400, 401, 403, 404, 500, 501, 505] {
            let Verdict::Failed(f) = classify(status, false, 0) else {
                panic!("{status}")
            };
            assert_eq!(f, Failure::Http(status));
            assert!(!f.transient(), "{status} is the server's own answer");
        }
        // A successful document, and one that did not need the network.
        assert_eq!(classify(200, true, 0), Verdict::Loaded);
        assert_eq!(classify(304, true, 0), Verdict::Loaded);
        assert_eq!(classify(302, false, 15), Verdict::Failed(Failure::Refused(15)));
        assert_eq!(classify(200, false, 12), Verdict::Failed(Failure::Network(12)));
        assert_eq!(classify(0, true, 0), Verdict::Loaded);
        // No answer at all: refused, reset, unresolved, timed out.
        for code in [6, 7, 9, 10, 11, 12, 13, 0, 16] {
            assert_eq!(
                classify(0, false, code),
                Verdict::Failed(Failure::Network(code)),
                "{code}"
            );
        }
        // Certificates, redirects and credentials are not retried.
        for code in [1, 2, 3, 4, 5, 15, 17, 18] {
            let Verdict::Failed(f) = classify(0, false, code) else {
                panic!("{code}")
            };
            assert!(!f.transient(), "{code}");
        }
        // A navigation replaced or refused by the navigation handler.
        assert_eq!(
            classify(0, false, WEB_ERROR_OPERATION_CANCELED),
            Verdict::Ignore
        );
        assert_eq!(
            classify(200, false, WEB_ERROR_OPERATION_CANCELED),
            Verdict::Ignore
        );
    }

    /// A failed navigation whose page is then probed with `seen`.
    fn fail(load: &mut PageLoad, failure: Failure, seen: Option<bool>, now: Instant) -> Plan {
        let Plan::Probe(document) = load.completed(Verdict::Failed(failure)) else {
            panic!("a failure is probed first")
        };
        load.probed(document, seen, now)
    }

    /// A load whose page is then probed with `seen`.
    fn load_seen(load: &mut PageLoad, seen: Option<bool>, now: Instant) -> Plan {
        let Plan::Probe(document) = load.completed(Verdict::Loaded) else {
            panic!("a load is probed")
        };
        load.probed(document, seen, now)
    }

    #[test]
    fn a_gateway_outage_backs_off_then_waits_for_the_person() {
        let now = Instant::now();
        let mut load = PageLoad::default();
        let mut waits = Vec::new();
        for _ in 0..MAX_AUTOMATIC {
            load.navigation_started();
            // The proxy's own error page is not Noise.
            let Plan::Failed {
                retry: Some((wait, number)),
            } = fail(&mut load, Failure::Gateway(502), Some(false), now)
            else {
                panic!("retried automatically")
            };
            assert_eq!(load.retry_in(now), Some(wait));
            assert!(!load.retrying());
            assert!(load.due(number));
            assert!(load.retrying());
            assert!(!load.due(number), "once");
            waits.push(wait.as_secs());
        }
        assert_eq!(waits, [2, 5, 10, 20, 40, 60, 60, 60]);
        // The budget is spent: only the person's Retry is left.
        load.navigation_started();
        assert_eq!(
            fail(&mut load, Failure::Gateway(502), Some(false), now),
            Plan::Failed { retry: None }
        );
        assert_eq!(load.retry_in(now), None);
        assert_eq!(load.failure(), Some(&Failure::Gateway(502)));
        load.manual_retry();
        load.navigation_started();
        assert!(matches!(
            fail(&mut load, Failure::Gateway(503), Some(false), now),
            Plan::Failed { retry: Some((w, _)) } if w == BACKOFF[0]
        ));
    }

    /// WebView2's own error page (no network) cannot be probed: an unknown
    /// page after a failure is that failure.
    #[test]
    fn an_unknown_page_after_a_failure_is_that_failure() {
        let now = Instant::now();
        let mut load = PageLoad::default();
        load.navigation_started();
        assert!(matches!(
            fail(&mut load, Failure::Network(12), None, now),
            Plan::Failed { retry: Some(_) }
        ));
        assert_eq!(load.failure(), Some(&Failure::Network(12)));
        // The probe's late answer and its timeout both arrive: nothing more.
        load.navigation_started();
        let Plan::Probe(document) = load.completed(Verdict::Failed(Failure::Network(13))) else {
            panic!()
        };
        assert!(matches!(
            load.probed(document, None, now),
            Plan::Failed { .. }
        ));
        assert_eq!(load.probed(document, None, now), Plan::Nothing, "once");
        assert_eq!(load.probed(document, Some(true), now), Plan::Nothing, "late answer");
    }

    /// A download, or a navigation the page refused, ends without success
    /// while Noise keeps running: no failure, no reload.
    #[test]
    fn a_failure_that_left_noise_running_is_ignored() {
        let now = Instant::now();
        let mut load = PageLoad::default();
        load.navigation_started();
        assert_eq!(
            fail(&mut load, Failure::Network(9), Some(true), now),
            Plan::Nothing
        );
        assert!(load.failure().is_none());
        assert_eq!(load.retry_in(now), None);
    }

    #[test]
    fn a_navigation_cancels_the_waiting_retry() {
        let now = Instant::now();
        let mut load = PageLoad::default();
        load.navigation_started();
        let Plan::Failed {
            retry: Some((_, number)),
        } = fail(&mut load, Failure::Network(12), None, now)
        else {
            panic!()
        };
        // The person (or the page, or the watchdog) navigated meanwhile.
        load.navigation_started();
        assert!(!load.due(number));
        assert_eq!(load.retry_in(now), None);
        // The failure stays until Noise actually starts.
        assert!(load.failure().is_some());
        // A probe of the older document changes nothing.
        load.navigation_started();
        let Plan::Probe(document) = load.completed(Verdict::Failed(Failure::Gateway(502))) else {
            panic!()
        };
        load.navigation_started();
        assert_eq!(load.probed(document, Some(false), now), Plan::Nothing);
        assert_eq!(load.retry_in(now), None);
    }

    #[test]
    fn noise_starting_ends_the_failure_and_the_count() {
        let now = Instant::now();
        let mut load = PageLoad::default();
        load.navigation_started();
        let Plan::Failed {
            retry: Some((_, number)),
        } = fail(&mut load, Failure::Gateway(504), Some(false), now)
        else {
            panic!()
        };
        assert!(load.due(number));
        load.navigation_started();
        let Plan::Probe(document) = load.completed(Verdict::Loaded) else {
            panic!()
        };
        // A stale check (an older document) changes nothing.
        assert_eq!(load.probed(document - 1, Some(true), now), Plan::Nothing);
        assert_eq!(load.probed(document, Some(true), now), Plan::Recovered);
        assert!(load.failure().is_none());
        // A healthy start with no failure before is not a recovery.
        load.navigation_started();
        assert_eq!(load_seen(&mut load, Some(true), now), Plan::Nothing);
        // The count started over: the next outage waits the shortest time.
        load.navigation_started();
        assert!(matches!(
            fail(&mut load, Failure::Gateway(502), Some(false), now),
            Plan::Failed { retry: Some((w, _)) } if w == BACKOFF[0]
        ));
    }

    /// A successful non-Noise page can be an interactive proxy login.
    #[test]
    fn a_page_that_is_not_noise_waits_for_manual_retry() {
        let now = Instant::now();
        let mut load = PageLoad::default();
        load.navigation_started();
        assert!(matches!(
            load_seen(&mut load, Some(false), now),
            Plan::Failed { retry: None }
        ));
        assert_eq!(load.failure(), Some(&Failure::NotNoise));
        assert_eq!(load.retry_in(now), None);
        // Not a web page (about:blank) or no answer: nothing to judge.
        load.navigation_started();
        assert_eq!(load_seen(&mut load, None, now), Plan::Nothing);
        assert_eq!(load.failure(), Some(&Failure::NotNoise), "unchanged");
    }

    #[test]
    fn the_servers_own_errors_wait_for_the_person() {
        let now = Instant::now();
        let mut load = PageLoad::default();
        load.navigation_started();
        assert_eq!(
            fail(&mut load, Failure::Http(404), Some(false), now),
            Plan::Failed { retry: None }
        );
        assert_eq!(load.completed(Verdict::Ignore), Plan::Nothing);
        assert_eq!(load.failure(), Some(&Failure::Http(404)));
    }

    #[test]
    fn each_page_retries_on_its_own() {
        let now = Instant::now();
        let (mut a, mut b) = (PageLoad::default(), PageLoad::default());
        a.navigation_started();
        b.navigation_started();
        let Plan::Failed {
            retry: Some((_, number)),
        } = fail(&mut a, Failure::Gateway(502), Some(false), now)
        else {
            panic!()
        };
        assert!(!b.due(number), "not B's");
        assert_eq!(load_seen(&mut b, Some(true), now), Plan::Nothing);
        assert!(a.due(number));
    }

    #[test]
    fn invite_survives_gateway_retries_only_until_noise_starts() {
        let now = Instant::now();
        let base = "https://one.invalid/client/";
        let other = "https://two.invalid/client/";
        let url = "https://one.invalid/client/#synthetic";
        let mut load = PageLoad::opening(url);
        load.navigation_started();
        let Plan::Failed { retry: Some((_, id)) } =
            fail(&mut load, Failure::Gateway(502), Some(false), now)
        else { panic!() };
        assert!(load.due(id));
        assert_eq!(load.retry_url(base), url);
        assert_eq!(load.retry_url(other), other);
        load.navigation_started();
        let Plan::Probe(old) = load.completed(Verdict::Loaded) else { panic!() };
        let next = "https://one.invalid/client/#new";
        load.replace_request(next);
        load.probed(old, Some(true), now);
        load.manual_retry();
        assert_eq!(load.retry_url(base), next);
        load.navigation_started();
        assert_eq!(load_seen(&mut load, Some(true), now), Plan::Recovered);
        assert_eq!(load.retry_url(base), base);

        let mut fresh = PageLoad::opening(url);
        fresh.navigation_started();
        assert_eq!(load_seen(&mut fresh, Some(true), now), Plan::Nothing);
        assert_eq!(fresh.retry_url(base), base);
    }

    #[test]
    fn probe_answers_are_parsed() {
        assert_eq!(parse_probe("\"noise\""), Some(true));
        assert_eq!(parse_probe("\"other\""), Some(false));
        assert_eq!(parse_probe("\"skip\""), None);
        assert_eq!(parse_probe("null"), None);
        assert_eq!(parse_probe(""), None);
        assert!(APP_PROBE.contains("noise-build") && APP_PROBE.contains("submit-login"));
    }
}
