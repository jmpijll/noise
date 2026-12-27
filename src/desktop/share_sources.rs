//! Go live source catalogue for the Windows app (WP8): visible top-level
//! windows and displays, with small JPEG thumbnails, enumerated only while a
//! bundled document has a picker open (`crate::share_bridge` decides that).
//!
//! The platform identity of a source (window handle and owning process, or
//! the display's device name) stays in this process; the page sees only the
//! bridge's list IDs. Selection revalidates the window or display, so a
//! closed window, a reused handle or a different owning process is refused.
use std::{
    collections::{HashMap, HashSet},
    hash::Hash,
    sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, mpsc},
    time::{Duration, Instant},
};

use base64::Engine as _;
use windows::Win32::{
    Foundation::{HWND, LPARAM, RECT, WPARAM},
    Graphics::{
        Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
        Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC,
            DIB_RGB_COLORS, DeleteDC, DeleteObject, EnumDisplayMonitors, GetDC, GetDIBits,
            GetMonitorInfoW, HALFTONE, HDC, HGDIOBJ, HMONITOR, MONITORINFO, MONITORINFOEXW,
            MONITOR_DEFAULTTONULL, MonitorFromWindow, ReleaseDC, SRCCOPY, SelectObject,
            SetStretchBltMode, StretchBlt,
        },
    },
    Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow},
    UI::WindowsAndMessaging::{
        EnumWindows, GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetClassNameW, GetWindow, GetWindowLongPtrW,
        GetWindowPlacement, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
        GetWindowThreadProcessId, IsHungAppWindow, IsIconic, IsWindow, IsWindowVisible,
        MONITORINFOF_PRIMARY, PW_RENDERFULLCONTENT, SMTO_ABORTIFHUNG, SendMessageTimeoutW,
        WINDOWPLACEMENT, WM_NULL, WS_CAPTION, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    },
};

use super::game_follow::Liveness;
use crate::share_bridge::{NativeSource, SourceKind};

/// A source's platform identity. Never sent to a page.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SourceKey {
    /// A top-level window and the process that owned it when listed.
    Window { hwnd: isize, pid: u32 },
    /// A display, by its stable device name (`\\.\DISPLAY1`).
    Display { device: String },
}

pub type Source = NativeSource<SourceKey>;

/// Thumbnail size bound (16:9 box) and quality.
const THUMB_WIDTH: i32 = 480;
const THUMB_HEIGHT: i32 = 270;
const THUMB_QUALITY: u8 = 70;
/// Thumbnails older than this are taken again; the page lists every 3 s.
const THUMB_MAX_AGE: Duration = Duration::from_secs(9);
/// Time budget for new thumbnails per listing; the rest show without one.
const THUMB_BUDGET: Duration = Duration::from_millis(1500);
/// A window that does not answer this fast is not asked to paint.
const RESPONSIVE_MS: u32 = 100;
/// A paint running this long is stalled: its painter is left behind and a
/// new one paints the other sources (WP14 item 27).
const PAINT_STALL: Duration = Duration::from_secs(10);
/// Stalled painters left behind at once, at most: a thread cap (WP14 round
/// 2). Each is a thread stuck in one hung window's paint; that window is
/// never asked again while it is stuck. What a stuck paint holds is bounded
/// by [`SURFACE_BUDGET`].
const MAX_ABANDONED: usize = crate::share_bridge::MAX_SOURCES;
/// Bytes of paint surfaces alive at once, stuck paints included (WP14 round
/// 3). A window paints into a full-size 32 bpp bitmap (`w * h * 4`, about
/// 32 MiB at 4K) that a paint stuck in `PrintWindow` keeps until it returns.
/// Each paint reserves its surface before it starts and releases it when it
/// returns; a paint that would pass the budget does not start, and its
/// source shows its cached thumbnail, or none, until a stuck paint returns.
const SURFACE_BUDGET: u64 = 256 * 1024 * 1024;
/// A painter's stack: it only waits on a paint and encodes one small JPEG,
/// so a thread left behind holds little.
const PAINTER_STACK: usize = 512 * 1024;

static THUMBS: LazyLock<Thumbnails<SourceKey>> = LazyLock::new(Thumbnails::new);

/// Forget cached thumbnails (the picker closed, the document retired).
/// Never waits for a window that is painting.
pub fn release_cache() {
    THUMBS.release();
}

/// Enumerate displays then windows, with thumbnails. Runs on a worker
/// thread and returns within the thumbnail budget, however slowly a
/// window paints.
pub fn list() -> Vec<Source> {
    let mut sources = displays();
    sources.extend(windows());
    THUMBS.fill(&mut sources, THUMB_BUDGET, THUMB_MAX_AGE, thumbnail);
    sources
}

/// Enumerate audio-capable application windows (no displays, never Noise or
/// its WebView2 browser process tree). Minimized windows with a live process
/// are included for audio-only selection without GDI thumbnails.
pub fn list_audio(exclude_pid: u32) -> Vec<Source> {
    let table = process_table();
    let excluded = audio_excluded_roots(exclude_pid);
    let mut sources: Vec<Source> = enumerate_top_level_hwnds()
        .into_iter()
        .filter_map(|hwnd| audio_window(hwnd, &excluded, &table))
        .collect();
    THUMBS.fill(&mut sources, THUMB_BUDGET, THUMB_MAX_AGE, thumbnail);
    sources
}

/// Revalidate an audio-only window selection: still exists, owned by the same
/// non-zero process, and never part of Noise's own or WebView2's process tree.
pub fn revalidate_audio(key: &SourceKey, exclude_pid: u32) -> Option<Source> {
    let SourceKey::Window { hwnd, pid } = key else {
        return None;
    };
    if *pid == 0 {
        return None;
    }
    let table = process_table();
    let excluded = audio_excluded_roots(exclude_pid);
    let source = audio_window(HWND(*hwnd as *mut _), &excluded, &table)?;
    (source.key == *key && source.pid == Some(*pid)).then_some(source)
}

/// Thumbnails by source: when taken, and the JPEG (none if it failed).
struct Cache<K> {
    entries: HashMap<K, (Instant, Option<String>)>,
    /// Bumped by [`Thumbnails::release`]: a painter's late result for an
    /// older generation is dropped.
    generation: u64,
    /// The painter thread that is running, if any. There is at most one: a
    /// window that stalls inside `PrintWindow` holds it, and listings
    /// meanwhile go on with cached thumbnails only, until the paint has run
    /// past the stall limit; then that painter is left behind (it cannot be
    /// stopped) and its source is not painted again while it stalls.
    painter: Option<Painter<K>>,
    /// Painters left behind, still inside a stalled paint.
    abandoned: usize,
    /// Sources whose paint stalled and has not returned.
    stalled: HashSet<K>,
    next_painter: u64,
    /// Surface bytes reserved by paints running now, stuck ones included
    /// (at most the budget, [`SURFACE_BUDGET`]).
    reserved: u64,
}

/// The paint surface of a `width` x `height` source: a 32 bpp bitmap.
fn surface_bytes(width: u32, height: u32) -> u64 {
    u64::from(width) * u64::from(height) * 4
}

/// The running painter: which one, and the paint it is in (since when).
struct Painter<K> {
    id: u64,
    current: Option<(K, Instant)>,
}

/// The catalogue's thumbnail cache. Its lock is held only to read or store
/// entries, never while a window paints, so the UI thread (close,
/// confirmation, navigation) never waits for a paint.
pub(super) struct Thumbnails<K> {
    cache: Arc<Mutex<Cache<K>>>,
    stall_limit: Duration,
    surface_budget: u64,
}

fn lock<K>(cache: &Mutex<Cache<K>>) -> MutexGuard<'_, Cache<K>> {
    cache.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<K: Clone + Eq + Hash + Send + 'static> Thumbnails<K> {
    pub fn new() -> Self {
        Self::with_stall_limit(PAINT_STALL)
    }

    fn with_stall_limit(stall_limit: Duration) -> Self {
        Self::with_limits(stall_limit, SURFACE_BUDGET)
    }

    fn with_limits(stall_limit: Duration, surface_budget: u64) -> Self {
        Self {
            cache: Arc::new(Mutex::new(Cache {
                entries: HashMap::new(),
                generation: 0,
                painter: None,
                abandoned: 0,
                stalled: HashSet::new(),
                next_painter: 0,
                reserved: 0,
            })),
            stall_limit,
            surface_budget,
        }
    }

    pub fn release(&self) {
        let mut cache = lock(&self.cache);
        cache.entries.clear();
        cache.generation += 1;
    }

    /// Whether the painter thread is still running.
    #[cfg(test)]
    fn painting(&self) -> bool {
        lock(&self.cache).painter.is_some()
    }

    /// Painters left behind in a stalled paint.
    #[cfg(test)]
    fn abandoned(&self) -> usize {
        lock(&self.cache).abandoned
    }

    /// Give `sources` their thumbnails within `budget`: cached ones at once,
    /// new ones from the painter thread (`paint(key, width, height)`).
    /// What is not painted in time shows without a thumbnail; the painter
    /// still caches it for the next listing unless the cache was released,
    /// and stops once nobody waits for it.
    pub fn fill<F>(&self, sources: &mut [NativeSource<K>], budget: Duration, max_age: Duration, paint: F)
    where
        F: Fn(&K, u32, u32) -> Option<String> + Send + 'static,
    {
        let deadline = Instant::now() + budget;
        let (todo, generation) = {
            let mut cache = lock(&self.cache);
            cache.entries.retain(|key, (taken, _)| {
                taken.elapsed() < max_age && sources.iter().any(|s| &s.key == key)
            });
            // A paint past the stall limit: leave that painter behind and
            // never ask its source again while it stalls, so the other
            // thumbnails keep coming, however many windows hang in turn.
            let stalled = cache
                .painter
                .as_ref()
                .and_then(|p| p.current.as_ref())
                .filter(|(_, since)| since.elapsed() >= self.stall_limit)
                .map(|(key, _)| key.clone());
            if let Some(key) = stalled
                && cache.abandoned < MAX_ABANDONED
            {
                cache.painter = None;
                cache.abandoned += 1;
                cache.stalled.insert(key);
            }
            let mut todo = Vec::new();
            for source in sources.iter_mut() {
                match cache.entries.get(&source.key) {
                    Some((_, jpeg)) => source.jpeg = jpeg.clone(),
                    None if cache.stalled.contains(&source.key) => {}
                    None => todo.push((source.key.clone(), source.width, source.height)),
                }
            }
            if cache.painter.is_some() || todo.is_empty() {
                return;
            }
            cache.next_painter += 1;
            let id = cache.next_painter;
            cache.painter = Some(Painter { id, current: None });
            (todo, (cache.generation, id))
        };
        let (generation, id) = generation;
        let budget = self.surface_budget;
        let (sender, painted) = mpsc::channel();
        let shared = self.cache.clone();
        let painter = std::thread::Builder::new()
            .name("noise-thumbnails".into())
            .stack_size(PAINTER_STACK)
            .spawn(move || {
                /// Frees the painter slot however the thread ends, or, for a
                /// painter left behind, its place among the abandoned.
                struct Slot<K>(Arc<Mutex<Cache<K>>>, u64);
                impl<K> Drop for Slot<K> {
                    fn drop(&mut self) {
                        let mut cache = lock(&self.0);
                        if cache.painter.as_ref().is_some_and(|p| p.id == self.1) {
                            cache.painter = None;
                        } else {
                            cache.abandoned = cache.abandoned.saturating_sub(1);
                        }
                    }
                }
                let _slot = Slot(shared.clone(), id);
                for (key, width, height) in todo {
                    let bytes = surface_bytes(width, height);
                    {
                        let mut cache = lock(&shared);
                        if cache.painter.as_ref().is_none_or(|p| p.id != id) {
                            break; // Left behind: paint no more.
                        }
                        if cache.reserved.saturating_add(bytes) > budget {
                            // Stuck paints hold the budget: no thumbnail
                            // (and nothing cached) until one returns.
                            continue;
                        }
                        cache.reserved += bytes;
                        if let Some(painter) = cache.painter.as_mut() {
                            painter.current = Some((key.clone(), Instant::now()));
                        }
                    }
                    /// Releases the surface's bytes however the paint ends.
                    struct Surface<K>(Arc<Mutex<Cache<K>>>, u64);
                    impl<K> Drop for Surface<K> {
                        fn drop(&mut self) {
                            let mut cache = lock(&self.0);
                            cache.reserved = cache.reserved.saturating_sub(self.1);
                        }
                    }
                    let surface = Surface(shared.clone(), bytes);
                    let jpeg = paint(&key, width, height);
                    drop(surface);
                    {
                        let mut cache = lock(&shared);
                        cache.stalled.remove(&key);
                        if cache.generation == generation {
                            cache.entries.insert(key.clone(), (Instant::now(), jpeg.clone()));
                        }
                        if let Some(painter) = cache.painter.as_mut().filter(|p| p.id == id) {
                            painter.current = None;
                        }
                    }
                    if sender.send((key, jpeg)).is_err() {
                        break; // The listing returned: paint no more.
                    }
                }
            });
        if painter.is_err() {
            // No thread: free the slot so the next listing tries again.
            let mut cache = lock(&self.cache);
            if cache.painter.as_ref().is_some_and(|p| p.id == id) {
                cache.painter = None;
            }
            return;
        }
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            let Ok((key, jpeg)) = painted.recv_timeout(left) else { break };
            if let Some(source) = sources.iter_mut().find(|s| s.key == key) {
                source.jpeg = jpeg;
            }
        }
    }
}

/// The source behind `key` now, if it is still the same window (same
/// owning process, visible, not minimised) or display.
pub fn revalidate(key: &SourceKey) -> Option<Source> {
    match key {
        SourceKey::Window { hwnd, pid } => {
            let table = process_table();
            let source = window_with_table(HWND(*hwnd as *mut _), &table)?;
            (source.key == *key && source.pid == Some(*pid)).then_some(source)
        }
        SourceKey::Display { device } => displays().into_iter().find(|s| {
            matches!(&s.key, SourceKey::Display { device: d } if d == device)
        }),
    }
}

/// A minimised window can still be the original source. Check its owner
/// and visibility without building a fresh catalogue or classifying the game.
pub(super) fn resume_source(key: &SourceKey) -> super::lifecycle::ResumeSource {
    use super::lifecycle::ResumeSource;
    match key {
        SourceKey::Window { hwnd, pid } => {
            match inspect_window(HWND(*hwnd as *mut _), true).filter(|w| w.pid == *pid) {
                Some(w) if w.minimized => ResumeSource::Minimized,
                Some(_) => ResumeSource::Ready,
                None => ResumeSource::Gone,
            }
        }
        SourceKey::Display { .. } if revalidate(key).is_some() => ResumeSource::Ready,
        SourceKey::Display { .. } => ResumeSource::Gone,
    }
}

fn wide(text: &[u16]) -> String {
    let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
    String::from_utf16_lossy(&text[..end])
}

fn size(rect: &RECT) -> Option<(u32, u32)> {
    let w = u32::try_from(rect.right - rect.left).ok().filter(|w| *w > 0)?;
    let h = u32::try_from(rect.bottom - rect.top).ok().filter(|h| *h > 0)?;
    Some((w, h))
}

struct DisplayInfo {
    device: String,
    rect: RECT,
    primary: bool,
}

fn display_infos() -> Vec<DisplayInfo> {
    unsafe extern "system" fn visit(
        monitor: HMONITOR,
        _: HDC,
        _: *mut RECT,
        data: LPARAM,
    ) -> windows::core::BOOL {
        // SAFETY: `data` is the `Vec` passed below, alive for the call.
        let found = unsafe { &mut *(data.0 as *mut Vec<DisplayInfo>) };
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: a correctly sized MONITORINFOEXW for a live monitor handle.
        if unsafe { GetMonitorInfoW(monitor, &mut info as *mut _ as *mut MONITORINFO) }.as_bool() {
            found.push(DisplayInfo {
                device: wide(&info.szDevice),
                rect: info.monitorInfo.rcMonitor,
                primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
            });
        }
        true.into()
    }
    let mut found: Vec<DisplayInfo> = Vec::new();
    // SAFETY: the callback only runs during this call.
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(visit), LPARAM(&mut found as *mut _ as isize));
    }
    // The primary display is Display 1, then the order Windows reports.
    found.sort_by_key(|d| !d.primary);
    found
}

fn display_title(number: usize, primary: bool, (width, height): (u32, u32)) -> String {
    format!("Display {number}{} · {width}×{height}", if primary { " (primary)" } else { "" })
}

fn displays() -> Vec<Source> {
    display_infos()
        .into_iter()
        .enumerate()
        .filter_map(|(i, d)| {
            let (width, height) = size(&d.rect)?;
            Some(Source {
                key: SourceKey::Display { device: d.device },
                kind: SourceKind::Screen,
                // Which one is which (rc.3 F-18): primary marked, with its size.
                title: display_title(i + 1, d.primary, (width, height)),
                width,
                height,
                fps: None,
                jpeg: None,
                pid: None,
            })
        })
        .collect()
}

fn enumerate_top_level_hwnds() -> Vec<HWND> {
    unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> windows::core::BOOL {
        // SAFETY: `data` is the `Vec` passed below, alive for the call.
        let found = unsafe { &mut *(data.0 as *mut Vec<HWND>) };
        found.push(hwnd);
        true.into()
    }
    let mut handles: Vec<HWND> = Vec::new();
    // SAFETY: the callback only runs during this call.
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM(&mut handles as *mut _ as isize));
    }
    handles
}

fn windows() -> Vec<Source> {
    let table = process_table();
    enumerate_top_level_hwnds()
        .into_iter()
        .filter_map(|hwnd| window_with_table(hwnd, &table))
        .collect()
}

/// Core metadata for a visible, shareable top-level window (before classifying
/// `SourceKind::Game` or querying the executable name).
struct VisibleWindow {
    hwnd: HWND,
    pid: u32,
    title: String,
    window_class: String,
    rect: RECT,
    width: u32,
    height: u32,
    style: u32,
    minimized: bool,
}

fn window_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: plain user32 query tolerating stale handles.
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

fn window_title(hwnd: HWND) -> Option<String> {
    // SAFETY: plain user32 queries tolerating stale handles.
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return None;
        }
        let mut text = vec![0u16; len as usize + 1];
        let copied = GetWindowTextW(hwnd, &mut text);
        let title = String::from_utf16_lossy(&text[..copied.max(0) as usize]);
        (!title.trim().is_empty()).then_some(title)
    }
}

/// Pure overlay game-window check: accepts known standalone game executables
/// and validated Minecraft Java windows (never arbitrary `javaw.exe` or GLFW alone).
pub(super) fn is_overlay_game_window(
    exe_name: &str,
    window_class: &str,
    title: &str,
    ancestors: &[(u32, String)],
) -> bool {
    super::game_follow::game_executable(exe_name)
        || super::game_follow::is_minecraft_game_window(exe_name, window_class, title, ancestors)
}

/// Validate whether a live foreground window is a known game (including
/// validated vanilla/modded Minecraft Java windows, never unrelated Java apps).
pub(super) fn is_validated_game_window(hwnd: HWND, pid: u32, exe_name: &str) -> bool {
    if super::game_follow::game_executable(exe_name) {
        return true;
    }
    if !matches!(exe_name, "javaw.exe" | "java.exe") {
        return false;
    }
    let Some(title) = window_title(hwnd) else {
        return false;
    };
    let window_class = window_class_name(hwnd);
    let table = process_table();
    let ancestors = ancestors_of(&table, pid);
    is_overlay_game_window(exe_name, &window_class, &title, &ancestors)
}

/// A shareable top-level window: visible, not cloaked, no owner, not a tool
/// window, titled, not Noise itself. When `allow_minimized` is true (audio or Resume
/// selection), minimized windows are accepted using their normal placement size.
fn inspect_window(hwnd: HWND, allow_minimized: bool) -> Option<VisibleWindow> {
    // SAFETY: plain queries on a window handle; all tolerate a stale handle.
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() || !IsWindowVisible(hwnd).as_bool() {
            return None;
        }
        let minimized = IsIconic(hwnd).as_bool();
        if minimized && !allow_minimized {
            return None;
        }
        if GetWindow(hwnd, GW_OWNER).is_ok_and(|owner| !owner.is_invalid()) {
            return None;
        }
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0 {
            return None;
        }
        let mut cloaked = 0u32;
        if DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4).is_ok()
            && cloaked != 0
        {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == std::process::id() {
            return None;
        }
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return None;
        }
        let mut text = vec![0u16; len as usize + 1];
        let copied = GetWindowTextW(hwnd, &mut text);
        let title = String::from_utf16_lossy(&text[..copied.max(0) as usize]);
        if title.trim().is_empty() {
            return None;
        }
        let (rect, width, height) = if minimized {
            let mut placement = WINDOWPLACEMENT {
                length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            let normal = if GetWindowPlacement(hwnd, &mut placement).is_ok() {
                placement.rcNormalPosition
            } else {
                RECT::default()
            };
            let (w, h) = size(&normal).unwrap_or((1280, 720));
            (normal, w, h)
        } else {
            let mut rect = RECT::default();
            GetWindowRect(hwnd, &mut rect).ok()?;
            let (w, h) = size(&rect)?;
            (rect, w, h)
        };
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let window_class = window_class_name(hwnd);
        Some(VisibleWindow {
            hwnd,
            pid,
            title,
            window_class,
            rect,
            width,
            height,
            style,
            minimized,
        })
    }
}

fn visible_window(hwnd: HWND) -> Option<VisibleWindow> {
    inspect_window(hwnd, false)
}

pub(super) fn classify_window_kind(
    exe_name: Option<&str>,
    window_class: &str,
    title: &str,
    ancestors: &[(u32, String)],
    covers: bool,
    has_caption: bool,
) -> SourceKind {
    if let Some(exe) = exe_name {
        if super::game_follow::league_window(exe) {
            return SourceKind::Game;
        }
        if super::game_follow::is_minecraft_game_window(exe, window_class, title, ancestors) {
            return SourceKind::Game;
        }
        if super::game_follow::game_executable(exe) && !not_a_game(exe) {
            return SourceKind::Game;
        }
        if not_a_game(exe) {
            return SourceKind::Window;
        }
    }
    if covers && !has_caption {
        SourceKind::Game
    } else {
        SourceKind::Window
    }
}

fn audio_excluded_roots(exclude_pid: u32) -> HashSet<u32> {
    let mut set = HashSet::new();
    let self_pid = std::process::id();
    if self_pid != 0 {
        set.insert(self_pid);
    }
    if exclude_pid != 0 {
        set.insert(exclude_pid);
    }
    set
}

pub(super) fn is_excluded_audio_pid(
    pid: u32,
    excluded_roots: &HashSet<u32>,
    ancestors: &[(u32, String)],
) -> bool {
    pid == 0
        || excluded_roots.contains(&pid)
        || ancestors.iter().any(|(apid, _)| excluded_roots.contains(apid))
}

fn name_from_table_or_query(pid: u32, table: &HashMap<u32, (u32, String)>) -> Option<String> {
    query_name(pid).or_else(|| table.get(&pid).map(|(_, name)| name.clone()))
}

fn window_with_table(hwnd: HWND, table: &HashMap<u32, (u32, String)>) -> Option<Source> {
    let w = visible_window(hwnd)?;
    let name = name_from_table_or_query(w.pid, table);
    let ancestors = ancestors_of(table, w.pid);
    let kind = classify_window_kind(
        name.as_deref(),
        &w.window_class,
        &w.title,
        &ancestors,
        covers_display(w.hwnd, &w.rect),
        w.style & WS_CAPTION.0 == WS_CAPTION.0,
    );
    Some(Source {
        key: SourceKey::Window { hwnd: w.hwnd.0 as isize, pid: w.pid },
        kind,
        title: w.title,
        width: w.width,
        height: w.height,
        fps: None,
        jpeg: None,
        pid: Some(w.pid),
    })
}

fn audio_window(
    hwnd: HWND,
    excluded_roots: &HashSet<u32>,
    table: &HashMap<u32, (u32, String)>,
) -> Option<Source> {
    let w = inspect_window(hwnd, true)?;
    let ancestors = ancestors_of(table, w.pid);
    if is_excluded_audio_pid(w.pid, excluded_roots, &ancestors) {
        return None;
    }
    let name = name_from_table_or_query(w.pid, table);
    let kind = classify_window_kind(
        name.as_deref(),
        &w.window_class,
        &w.title,
        &ancestors,
        !w.minimized && covers_display(w.hwnd, &w.rect),
        w.style & WS_CAPTION.0 == WS_CAPTION.0,
    );
    Some(Source {
        key: SourceKey::Window { hwnd: w.hwnd.0 as isize, pid: w.pid },
        kind,
        title: w.title,
        width: w.width,
        height: w.height,
        fps: None,
        jpeg: None,
        pid: Some(w.pid),
    })
}

/// The executable's file name, lower case.
pub(super) fn process_name(pid: u32) -> Option<String> {
    query_name(pid).or_else(|| snapshot_name(pid))
}

fn query_name(pid: u32) -> Option<String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    // SAFETY: a limited query handle, closed before returning.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(process);
        ok.ok()?;
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        let name = path.rsplit_once(['\\', '/']).map_or(path.as_str(), |(_, n)| n);
        Some(name.to_ascii_lowercase())
    }
}

/// Snapshot of every existing top-level `(hwnd, pid)` regardless of visibility,
/// minimisation, or virtual desktop cloaking. Used as the game-follow baseline
/// so pre-existing game windows are never mistaken for newly launched ones.
pub(super) fn all_top_level_windows() -> HashSet<(isize, u32)> {
    enumerate_top_level_hwnds()
        .into_iter()
        .filter_map(|hwnd| {
            let mut pid = 0u32;
            // SAFETY: plain user32 query tolerating stale handles.
            unsafe {
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
            }
            (pid != 0).then_some((hwnd.0 as isize, pid))
        })
        .collect()
}

/// Only for an already selected source. The launcher can minimize between
/// the picker and start. A follow target still requires visible_window.
pub(super) fn window_info(hwnd: isize, pid: u32, title: &str) -> Option<super::game_follow::WindowInfo> {
    if !game_window_exists(hwnd, pid) {
        return None;
    }
    let table = process_table();
    let exe_name = name_from_table_or_query(pid, &table)?;
    let h = HWND(hwnd as *mut _);
    let window_class = window_class_name(h);
    let mut rect = RECT::default();
    let area = unsafe { GetWindowRect(h, &mut rect) }
        .ok()
        .and_then(|()| size(&rect))
        .map_or(0, |(w, h)| u64::from(w) * u64::from(h));
    Some(super::game_follow::WindowInfo {
        hwnd,
        pid,
        exe_name,
        title: title.to_owned(),
        window_class,
        ancestors: ancestors_of(&table, pid),
        area,
    })
}

/// Enumerate visible shareable windows for game-follow without capturing any
/// GDI thumbnails or opening any process more than once.
pub(super) fn list_follow_windows() -> Vec<super::game_follow::WindowInfo> {
    let table = process_table();
    let mut names = HashMap::new();
    let mut windows: Vec<_> = enumerate_top_level_hwnds()
        .into_iter()
        .filter_map(|hwnd| {
            let w = visible_window(hwnd)?;
            let exe_name = names
                .entry(w.pid)
                .or_insert_with(|| name_from_table_or_query(w.pid, &table))
                .clone()?;
            let area = u64::from(w.width) * u64::from(w.height);
            // Prefer primary League client and full surfaces over small helper
            // windows; preserve enumeration order for unrelated apps.
            let league_rank = super::game_follow::league_client_rank(&exe_name);
            let sort_area = if super::game_follow::league_window(&exe_name) {
                area
            } else {
                0
            };
            let info = super::game_follow::WindowInfo {
                hwnd: w.hwnd.0 as isize,
                pid: w.pid,
                exe_name,
                title: w.title,
                window_class: w.window_class,
                ancestors: ancestors_of(&table, w.pid),
                area,
            };
            Some((league_rank, sort_area, info))
        })
        .collect();
    windows.sort_by_key(|(rank, area, _)| (rank.unwrap_or(usize::MAX), std::cmp::Reverse(*area)));
    windows.into_iter().map(|(_, _, info)| info).collect()
}

/// A hidden or minimized game still owns its window. Only search for a
/// replacement when the handle is gone or has changed owners.
pub(super) fn game_window_exists(hwnd: isize, pid: u32) -> bool {
    let h = HWND(hwnd as *mut _);
    // SAFETY: plain user32 queries tolerating stale handles.
    unsafe {
        if IsWindow(Some(h)).as_bool() {
            let mut owner = 0u32;
            GetWindowThreadProcessId(h, Some(&mut owner));
            if owner == pid {
                return true;
            }
        }
    }
    false
}

/// Whether `pid` still runs `exe_name`. A lookup that fails for any reason
/// other than the process being gone is [`Liveness::Unknown`]: a transient
/// failure must not end game following, and with it the game's audio.
pub(super) fn process_liveness(pid: u32, exe_name: &str) -> Liveness {
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, WaitForSingleObject,
    };
    if pid == 0 {
        return Liveness::Exited;
    }
    // SAFETY: limited process handle / Toolhelp snapshot closed before returning.
    unsafe {
        match OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            pid,
        ) {
            Ok(handle) => {
                let wait = WaitForSingleObject(handle, 0);
                let liveness = if wait == WAIT_OBJECT_0 {
                    Liveness::Exited
                } else if wait != WAIT_TIMEOUT {
                    Liveness::Unknown
                } else {
                    let mut buf = [0u16; 1024];
                    let mut len = buf.len() as u32;
                    if QueryFullProcessImageNameW(
                        handle,
                        PROCESS_NAME_WIN32,
                        windows::core::PWSTR(buf.as_mut_ptr()),
                        &mut len,
                    )
                    .is_ok()
                    {
                        let path = String::from_utf16_lossy(&buf[..len as usize]);
                        let name = path
                            .rsplit_once(['\\', '/'])
                            .map_or(path.as_str(), |(_, n)| n);
                        if name.eq_ignore_ascii_case(exe_name) {
                            Liveness::Alive
                        } else {
                            Liveness::Exited
                        }
                    } else {
                        // Running, name unreadable: as before, keep the game.
                        Liveness::Alive
                    }
                };
                let _ = CloseHandle(handle);
                liveness
            }
            Err(err) if err.code() == windows::core::HRESULT::from_win32(ERROR_ACCESS_DENIED.0) => {
                snapshot_liveness(process_table_checked().as_ref(), pid, exe_name)
            }
            // OpenProcess reports a PID that names no process this way.
            Err(err)
                if err.code() == windows::core::HRESULT::from_win32(ERROR_INVALID_PARAMETER.0) =>
            {
                Liveness::Exited
            }
            Err(_) => Liveness::Unknown,
        }
    }
}

/// [`process_liveness`] from a process snapshot, or `None` when no snapshot
/// could be taken.
fn snapshot_liveness(
    table: Option<&HashMap<u32, (u32, String)>>,
    pid: u32,
    exe_name: &str,
) -> Liveness {
    match table {
        None => Liveness::Unknown,
        Some(table) => match table.get(&pid) {
            Some((_, name)) if name.eq_ignore_ascii_case(exe_name) => Liveness::Alive,
            _ => Liveness::Exited,
        },
    }
}

/// Single-pass Toolhelp32 process table: `pid -> (parent_pid, exe_name_lower)`.
fn process_table() -> HashMap<u32, (u32, String)> {
    process_table_checked().unwrap_or_default()
}

/// [`process_table`], or `None` when Windows could not take a snapshot, so a
/// failed snapshot is not mistaken for every process having exited.
fn process_table_checked() -> Option<HashMap<u32, (u32, String)>> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    let mut table = HashMap::new();
    // SAFETY: initialized entry; snapshot handle is always closed before returning.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return None;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(snap, &mut entry).is_ok();
        // A snapshot always lists at least the calling process.
        let listed = more;
        while more {
            table.insert(
                entry.th32ProcessID,
                (
                    entry.th32ParentProcessID,
                    wide(&entry.szExeFile).to_ascii_lowercase(),
                ),
            );
            more = Process32NextW(snap, &mut entry).is_ok();
        }
        let _ = CloseHandle(snap);
        listed.then_some(table)
    }
}

/// Walk up to 8 parent hops in `table`, breaking on 0, self-loops, or cycles.
pub(super) fn ancestors_of(table: &HashMap<u32, (u32, String)>, pid: u32) -> Vec<(u32, String)> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    seen.insert(pid);
    let mut current = pid;
    for _ in 0..8 {
        let Some(&(ppid, _)) = table.get(&current) else {
            break;
        };
        if ppid == 0 || !seen.insert(ppid) {
            break;
        }
        let Some((_, exe)) = table.get(&ppid) else {
            break;
        };
        out.push((ppid, exe.clone()));
        current = ppid;
    }
    out
}

// Use the same Windows process-name fallback for detection and liveness.
// Some games do not expose their full path through a query handle.
fn snapshot_name(pid: u32) -> Option<String> {
    process_table().remove(&pid).map(|(_, name)| name)
}

/// Apps that fill a display without being games: browsers in fullscreen or
/// kiosk mode, video players, slideshows, launchers, the shell (rc.3 F-09).
pub(super) fn not_a_game(exe: &str) -> bool {
    const APPS: &[&str] = &[
        "chrome.exe", "msedge.exe", "firefox.exe", "brave.exe", "opera.exe", "vivaldi.exe", "arc.exe",
        "msedgewebview2.exe", "explorer.exe", "applicationframehost.exe", "vlc.exe", "mpc-hc64.exe",
        "mpc-be64.exe", "mpv.exe", "potplayermini64.exe", "powerpnt.exe", "acrord32.exe", "acrobat.exe",
        "code.exe", "windowsterminal.exe", "obs64.exe", "spotify.exe", "netflix.exe", "kodi.exe",
        "discord.exe", "slack.exe", "teams.exe", "ms-teams.exe", "telegram.exe", "notion.exe",
        "obsidian.exe", "steam.exe", "steamwebhelper.exe", "epicgameslauncher.exe", "eadesktop.exe",
        "upc.exe", "galaxyclient.exe", "battle.net.exe",
        "riotclientux.exe", "noise.exe", "mstsc.exe", "parsec.exe", "moonlight.exe", "zoom.exe",
    ];
    APPS.contains(&exe) || super::game_follow::is_minecraft_launcher_exe(exe)
}

/// A borderless window exactly covering its display: how games run
/// fullscreen today. This is a heuristic; anything else is a window.
fn covers_display(hwnd: HWND, rect: &RECT) -> bool {
    // SAFETY: monitor queries on a window handle.
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL);
        if monitor.is_invalid() {
            return false;
        }
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(monitor, &mut info).as_bool() && info.rcMonitor == *rect
    }
}

/// A JPEG thumbnail, base64, fitted into 480×270. Windows that are hung or
/// slow to answer get none.
fn thumbnail(key: &SourceKey, width: u32, height: u32) -> Option<String> {
    let scale = (THUMB_WIDTH as f64 / width as f64).min(THUMB_HEIGHT as f64 / height as f64).min(1.0);
    let tw = ((width as f64 * scale).round() as i32).max(1);
    let th = ((height as f64 * scale).round() as i32).max(1);
    /// The screen DC, released however the capture ends (WP14 item 25: a
    /// display gone since listing returned early and leaked it).
    struct ScreenDc(HDC);
    impl Drop for ScreenDc {
        fn drop(&mut self) {
            // SAFETY: the DC `GetDC(None)` returned, released once.
            unsafe { ReleaseDC(None, self.0) };
        }
    }
    // SAFETY: GDI objects are created, used and released in this scope.
    let pixels = unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return None;
        }
        let _release = ScreenDc(screen);
        let pixels = match key {
            SourceKey::Display { device } => {
                let display = display_infos().into_iter().find(|d| &d.device == device)?;
                let r = display.rect;
                scaled(screen, tw, th, |dst| {
                    StretchBlt(dst, 0, 0, tw, th, Some(screen), r.left, r.top, r.right - r.left, r.bottom - r.top, SRCCOPY).as_bool()
                })
            }
            SourceKey::Window { hwnd, .. } => {
                let hwnd = HWND(*hwnd as *mut _);
                if IsIconic(hwnd).as_bool() {
                    return None;
                }
                let responsive = !IsHungAppWindow(hwnd).as_bool()
                    && SendMessageTimeoutW(hwnd, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, RESPONSIVE_MS, None).0 != 0;
                if responsive {
                    full_window(screen, hwnd, width as i32, height as i32, tw, th)
                } else {
                    None
                }
            }
        };
        pixels?
    };
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, THUMB_QUALITY)
        .encode(&pixels, tw as u32, th as u32, image::ExtendedColorType::Rgb8)
        .ok()?;
    let encoded = base64::engine::general_purpose::STANDARD.encode(jpeg);
    (encoded.len() <= crate::share_bridge::MAX_JPEG_CHARS).then_some(encoded)
}

/// Paint the window at full size (it may be covered), then scale it down.
unsafe fn full_window(screen: HDC, hwnd: HWND, w: i32, h: i32, tw: i32, th: i32) -> Option<Vec<u8>> {
    // SAFETY: as in `thumbnail`.
    unsafe {
        let dc = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, w, h);
        if dc.is_invalid() || bitmap.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let _ = DeleteDC(dc);
            return None;
        }
        let old = SelectObject(dc, HGDIOBJ(bitmap.0));
        let painted = PrintWindow(hwnd, dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool();
        let pixels = painted
            .then(|| {
                scaled(screen, tw, th, |dst| {
                    StretchBlt(dst, 0, 0, tw, th, Some(dc), 0, 0, w, h, SRCCOPY).as_bool()
                })
            })
            .flatten();
        SelectObject(dc, old);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(dc);
        pixels
    }
}

/// Draw into a `tw`×`th` bitmap with `draw` (halftone scaling) and read it
/// back as tightly packed RGB.
unsafe fn scaled(screen: HDC, tw: i32, th: i32, draw: impl FnOnce(HDC) -> bool) -> Option<Vec<u8>> {
    // SAFETY: as in `thumbnail`.
    unsafe {
        let dc = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, tw, th);
        if dc.is_invalid() || bitmap.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let _ = DeleteDC(dc);
            return None;
        }
        let old = SelectObject(dc, HGDIOBJ(bitmap.0));
        SetStretchBltMode(dc, HALFTONE);
        let drawn = draw(dc);
        SelectObject(dc, old);
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: tw,
                biHeight: -th,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; (tw * th * 4) as usize];
        let rows = if drawn {
            GetDIBits(dc, bitmap, 0, th as u32, Some(bgra.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS)
        } else {
            0
        };
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(dc);
        (rows == th).then(|| bgra.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::share_bridge::SourceKind;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn source(key: u32) -> NativeSource<u32> {
        NativeSource {
            key,
            kind: SourceKind::Window,
            title: format!("Window {key}"),
            width: 1920,
            height: 1080,
            fps: None,
            jpeg: None,
            pid: Some(key),
        }
    }

    fn wait_until(what: &str, done: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < end, "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_stalled_paint_never_blocks_the_ui_or_a_listing() {
        let thumbs = Thumbnails::new();
        let calls = Arc::new(AtomicUsize::new(0));
        // Window 2 answers WM_NULL, then hangs inside its paint until released.
        let (release_paint, stalled) = mpsc::channel::<()>();
        let stalled = Arc::new(Mutex::new(stalled));
        let painter = {
            let (calls, stalled) = (calls.clone(), stalled.clone());
            move |key: &u32, _: u32, _: u32| {
                calls.fetch_add(1, Ordering::SeqCst);
                if *key == 2 {
                    let _ = stalled.lock().unwrap().recv();
                }
                Some(format!("jpeg{key}"))
            }
        };
        let mut sources = vec![source(1), source(2), source(3)];
        let started = Instant::now();
        thumbs.fill(&mut sources, Duration::from_millis(150), Duration::from_secs(9), painter.clone());
        // The listing returns on its budget, with the thumbnail painted before the stall.
        assert!(started.elapsed() < Duration::from_millis(1000), "{:?}", started.elapsed());
        assert_eq!(sources[0].jpeg.as_deref(), Some("jpeg1"));
        assert_eq!((sources[1].jpeg.as_deref(), sources[2].jpeg.as_deref()), (None, None));
        // Close, confirmation and navigation release the cache at once.
        let started = Instant::now();
        thumbs.release();
        assert!(started.elapsed() < Duration::from_millis(50));
        // The next listing paints nothing new while the painter is stuck:
        // one painter at most.
        let mut again = vec![source(1), source(4)];
        let started = Instant::now();
        thumbs.fill(&mut again, Duration::from_millis(150), Duration::from_secs(9), painter.clone());
        assert!(started.elapsed() < Duration::from_millis(50));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(again.iter().all(|s| s.jpeg.is_none()));
        // The paint finishes late: its result predates the release, so it
        // is dropped, and the painter stops (nobody waits for window 3).
        release_paint.send(()).unwrap();
        wait_until("painter ends", || !thumbs.painting());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        let mut later = vec![source(2)];
        thumbs.fill(&mut later, Duration::from_millis(500), Duration::from_secs(9), |_: &u32, _: u32, _: u32| Some("fresh".into()));
        assert_eq!(later[0].jpeg.as_deref(), Some("fresh"));
    }

    /// WP14 item 25. A display that disappeared since it was listed gets
    /// no thumbnail and leaks no screen DC.
    #[test]
    fn a_vanished_display_releases_the_screen_dc() {
        use windows::Win32::System::Threading::{GR_GDIOBJECTS, GetCurrentProcess, GetGuiResources};
        let gone = SourceKey::Display { device: r"\.\DISPLAY_GONE".into() };
        // SAFETY: a count query on this process.
        let objects = || unsafe { GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS) };
        assert_eq!(thumbnail(&gone, 1920, 1080), None);
        let before = objects();
        for _ in 0..200 {
            assert_eq!(thumbnail(&gone, 1920, 1080), None);
        }
        let after = objects();
        assert!(after <= before + 2, "{} GDI objects leaked over 200 captures", after.saturating_sub(before));
    }

    /// WP14 item 27. A paint that never returns stops thumbnails only for
    /// its own source: past the stall limit, a new painter paints the rest,
    /// and the stalled source is not asked again while it stalls.
    #[test]
    fn thumbnails_recover_from_a_painter_stalled_for_good() {
        let thumbs = Thumbnails::with_stall_limit(Duration::from_millis(200));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let (release_paint, stalled) = mpsc::channel::<()>();
        let stalled = Arc::new(Mutex::new(stalled));
        let painter = {
            let (calls, stalled) = (calls.clone(), stalled.clone());
            move |key: &u32, _: u32, _: u32| {
                calls.lock().unwrap().push(*key);
                if *key == 2 {
                    let _ = stalled.lock().unwrap().recv();
                }
                Some(format!("jpeg{key}"))
            }
        };
        let mut sources = vec![source(1), source(2), source(3)];
        thumbs.fill(&mut sources, Duration::from_millis(150), Duration::from_secs(60), painter.clone());
        assert_eq!(sources[0].jpeg.as_deref(), Some("jpeg1"));
        // Before the stall limit: cached thumbnails only, as before.
        let mut again = vec![source(1), source(2), source(3)];
        thumbs.fill(&mut again, Duration::from_millis(50), Duration::from_secs(60), painter.clone());
        assert_eq!(again[2].jpeg, None);
        std::thread::sleep(Duration::from_millis(250));
        let mut later = vec![source(1), source(2), source(3), source(4)];
        thumbs.fill(&mut later, Duration::from_secs(2), Duration::from_secs(60), painter.clone());
        let jpegs: Vec<_> = later.iter().map(|s| s.jpeg.as_deref()).collect();
        assert_eq!(jpegs, [Some("jpeg1"), None, Some("jpeg3"), Some("jpeg4")]);
        assert_eq!(thumbs.abandoned(), 1);
        wait_until("the new painter ends", || !thumbs.painting());
        assert_eq!(calls.lock().unwrap().iter().filter(|k| **k == 2).count(), 1, "the stalled window is not asked again");
        // The stalled paint returns at last: its thread ends and the source
        // is painted again from then on.
        release_paint.send(()).unwrap();
        wait_until("the stalled painter ends", || thumbs.abandoned() == 0);
        let mut back = vec![source(2)];
        thumbs.fill(&mut back, Duration::from_secs(2), Duration::from_secs(60), painter);
        assert_eq!(back[0].jpeg.as_deref(), Some("jpeg2"));
    }

    /// WP14 round 2 (blocker 4). Windows that hang for good, one after
    /// another, each cost one stuck painter; every time, the healthy
    /// sources still get thumbnails, and the stuck painters are reclaimed
    /// when their paints return.
    #[test]
    fn thumbnails_recover_from_every_stall_in_turn() {
        let thumbs = Thumbnails::with_stall_limit(Duration::from_millis(100));
        let gates: Vec<_> = (0..3).map(|_| mpsc::channel::<()>()).collect();
        let (releases, stalls): (Vec<_>, Vec<_>) = gates.into_iter().unzip();
        let stalls: Arc<Vec<Mutex<mpsc::Receiver<()>>>> = Arc::new(stalls.into_iter().map(Mutex::new).collect());
        let painter = {
            let stalls = stalls.clone();
            move |key: &u32, _: u32, _: u32| {
                // Windows 100, 101 and 102 hang until released.
                if let Some(stall) = key.checked_sub(100).and_then(|i| stalls.get(i as usize)) {
                    let _ = stall.lock().unwrap().recv();
                }
                Some(format!("jpeg{key}"))
            }
        };
        for round in 0..3u32 {
            let hung = 100 + round;
            let mut first = vec![source(hung)];
            thumbs.fill(&mut first, Duration::from_millis(20), Duration::from_secs(60), painter.clone());
            std::thread::sleep(Duration::from_millis(150));
            let healthy = 10 + round;
            let mut later = vec![source(hung), source(healthy)];
            thumbs.fill(&mut later, Duration::from_secs(2), Duration::from_secs(60), painter.clone());
            assert_eq!(later[1].jpeg, Some(format!("jpeg{healthy}")), "stall {}: the healthy window", round + 1);
            assert_eq!(later[0].jpeg, None);
            assert_eq!(thumbs.abandoned(), round as usize + 1);
            wait_until("the new painter ends", || !thumbs.painting());
        }
        // A fourth healthy window after three permanent stalls.
        let mut fourth = vec![source(13)];
        thumbs.fill(&mut fourth, Duration::from_secs(2), Duration::from_secs(60), painter.clone());
        assert_eq!(fourth[0].jpeg.as_deref(), Some("jpeg13"));
        for release in releases {
            release.send(()).unwrap();
        }
        wait_until("every stuck painter is reclaimed", || thumbs.abandoned() == 0);
    }

    /// WP14 round 3. Stuck paints keep their full-size surfaces, so new
    /// paints start only while every surface alive fits the byte budget;
    /// a healthy window over it gets no thumbnail until a stuck paint
    /// returns, then it is painted. No real bitmap: the fake paint counts
    /// the 4K surfaces it holds.
    #[test]
    fn abandoned_paints_respect_the_surface_budget() {
        const UHD: u64 = 3840 * 2160 * 4;
        let budget = 2 * UHD + UHD / 2; // two 4K surfaces, not three
        let thumbs = Thumbnails::with_limits(Duration::from_millis(100), budget);
        let gates: Vec<_> = (0..2).map(|_| mpsc::channel::<()>()).collect();
        let (releases, stalls): (Vec<_>, Vec<_>) = gates.into_iter().unzip();
        let stalls: Arc<Vec<Mutex<mpsc::Receiver<()>>>> = Arc::new(stalls.into_iter().map(Mutex::new).collect());
        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let healthy_calls = Arc::new(AtomicUsize::new(0));
        let painter = {
            let (stalls, live, peak, healthy_calls) = (stalls.clone(), live.clone(), peak.clone(), healthy_calls.clone());
            move |key: &u32, w: u32, h: u32| {
                let bytes = surface_bytes(w, h) as usize;
                peak.fetch_max(live.fetch_add(bytes, Ordering::SeqCst) + bytes, Ordering::SeqCst);
                // Windows 100 and 101 hang until released.
                if let Some(stall) = key.checked_sub(100).and_then(|i| stalls.get(i as usize)) {
                    let _ = stall.lock().unwrap().recv();
                } else {
                    healthy_calls.fetch_add(1, Ordering::SeqCst);
                }
                live.fetch_sub(bytes, Ordering::SeqCst);
                Some(format!("jpeg{key}"))
            }
        };
        let uhd = |key| NativeSource { width: 3840, height: 2160, ..source(key) };
        // Two 4K windows hang in turn; each is left behind holding its surface.
        for hung in [100, 101] {
            let mut first = vec![uhd(hung)];
            thumbs.fill(&mut first, Duration::from_millis(20), Duration::from_secs(60), painter.clone());
            std::thread::sleep(Duration::from_millis(150));
        }
        let mut full = vec![uhd(100), uhd(101), uhd(7)];
        thumbs.fill(&mut full, Duration::from_millis(300), Duration::from_secs(60), painter.clone());
        assert_eq!(thumbs.abandoned(), 2);
        assert_eq!(full[2].jpeg, None, "a third 4K surface would pass the budget");
        assert_eq!(healthy_calls.load(Ordering::SeqCst), 0, "a paint over the budget started");
        assert!(peak.load(Ordering::SeqCst) as u64 <= budget, "{} bytes alive", peak.load(Ordering::SeqCst));
        wait_until("the new painter ends", || !thumbs.painting());
        // One stuck paint returns: its surface is released and the healthy
        // window is painted.
        releases[0].send(()).unwrap();
        wait_until("the first stuck painter ends", || thumbs.abandoned() == 1);
        let mut back = vec![uhd(7)];
        thumbs.fill(&mut back, Duration::from_secs(2), Duration::from_secs(60), painter.clone());
        assert_eq!(back[0].jpeg.as_deref(), Some("jpeg7"));
        assert!(peak.load(Ordering::SeqCst) as u64 <= budget, "{} bytes alive", peak.load(Ordering::SeqCst));
        releases[1].send(()).unwrap();
        wait_until("every stuck painter is reclaimed", || thumbs.abandoned() == 0);
        assert_eq!(lock(&thumbs.cache).reserved, 0, "every surface released");
    }

    #[test]
    fn thumbnails_are_cached_until_released() {
        let thumbs = Thumbnails::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let painter = {
            let calls = calls.clone();
            move |key: &u32, _: u32, _: u32| {
                calls.fetch_add(1, Ordering::SeqCst);
                (*key != 9).then(|| format!("jpeg{key}"))
            }
        };
        let mut sources = vec![source(1), source(9)];
        thumbs.fill(&mut sources, Duration::from_secs(2), Duration::from_secs(9), painter.clone());
        assert_eq!((sources[0].jpeg.as_deref(), sources[1].jpeg.as_deref()), (Some("jpeg1"), None));
        wait_until("painter ends", || !thumbs.painting());
        let mut again = vec![source(1), source(9)];
        thumbs.fill(&mut again, Duration::from_secs(2), Duration::from_secs(9), painter.clone());
        assert_eq!(calls.load(Ordering::SeqCst), 2, "a failed thumbnail is cached too");
        assert_eq!(again[0].jpeg.as_deref(), Some("jpeg1"));
        thumbs.release();
        let mut fresh = vec![source(1)];
        thumbs.fill(&mut fresh, Duration::from_secs(2), Duration::from_secs(9), painter);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }
}

#[cfg(test)]
mod game_tests {
    use super::{Liveness, not_a_game};

    /// rc.3 F-09: a fullscreen or kiosk browser is a window, not a game.
    #[test]
    fn browsers_and_players_are_not_games() {
        assert!(not_a_game("chrome.exe") && not_a_game("msedge.exe") && not_a_game("vlc.exe"));
        assert!(not_a_game("gdlauncher-carbon.exe") && not_a_game("ftb app.exe"));
        assert!(!not_a_game("eldenring.exe") && !not_a_game("cs2.exe"));
    }

    #[test]
    fn displays_say_which_is_primary_and_their_size() {
        assert_eq!(super::display_title(1, true, (2560, 1440)), "Display 1 (primary) · 2560×1440");
        assert_eq!(super::display_title(2, false, (2160, 3840)), "Display 2 · 2160×3840");
    }

    #[test]
    fn process_liveness_checks_running_process_and_exe_name() {
        let pid = std::process::id();
        let exe = super::process_name(pid).expect("current test executable name");
        assert_eq!(super::snapshot_name(pid).as_ref(), Some(&exe));
        assert_eq!(super::process_liveness(pid, &exe), Liveness::Alive);
        assert_eq!(
            super::process_liveness(pid, "not-this-process.exe"),
            Liveness::Exited
        );
        assert_eq!(super::process_liveness(0, &exe), Liveness::Exited);
        // PIDs are multiples of four, so this one never names a process.
        assert_eq!(
            super::process_liveness(u32::MAX - 2, &exe),
            Liveness::Exited
        );
    }

    #[test]
    fn failed_process_snapshot_is_unknown_not_exited() {
        let table = std::collections::HashMap::from([(40u32, (4u32, "game.exe".to_owned()))]);
        assert_eq!(
            super::snapshot_liveness(None, 40, "game.exe"),
            Liveness::Unknown
        );
        assert_eq!(
            super::snapshot_liveness(Some(&table), 40, "Game.exe"),
            Liveness::Alive
        );
        assert_eq!(
            super::snapshot_liveness(Some(&table), 40, "other.exe"),
            Liveness::Exited
        );
        assert_eq!(
            super::snapshot_liveness(Some(&table), 44, "game.exe"),
            Liveness::Exited
        );
        assert!(
            super::process_table_checked().is_some_and(|t| t.contains_key(&std::process::id()))
        );
    }

    #[test]
    fn classify_window_kind_distinguishes_games_modded_minecraft_and_apps() {
        use super::{classify_window_kind, SourceKind};
        let prism_anc = vec![(100u32, "prismlauncher.exe".to_owned())];
        let ide_anc = vec![(50u32, "idea64.exe".to_owned())];

        assert_eq!(classify_window_kind(Some("leagueclientux.exe"), "RCLIENT", "League of Legends", &[], false, true), SourceKind::Game);
        assert_eq!(classify_window_kind(Some("league of legends.exe"), "RiotWindowClass", "League of Legends (TM) Client", &[], false, true), SourceKind::Game);
        assert_eq!(classify_window_kind(Some("cs2.exe"), "SDL_app", "Counter-Strike 2", &[], false, true), SourceKind::Game);
        assert_eq!(classify_window_kind(Some("valorant-win64-shipping.exe"), "UnrealWindow", "VALORANT", &[], false, true), SourceKind::Game);
        assert_eq!(classify_window_kind(Some("minecraft.windows.exe"), "ApplicationFrameWindow", "Minecraft", &[], false, true), SourceKind::Game);

        // Vanilla & modded Minecraft -> Game.
        assert_eq!(classify_window_kind(Some("javaw.exe"), "GLFW30", "Minecraft* 1.21.4", &[], false, true), SourceKind::Game);
        assert_eq!(classify_window_kind(Some("javaw.exe"), "GLFW30", "All the Mods 10", &prism_anc, false, true), SourceKind::Game);

        // Non-Minecraft GLFW Java app -> Window (never guessed from GLFW alone).
        assert_eq!(classify_window_kind(Some("javaw.exe"), "GLFW30", "Shader Sandbox", &ide_anc, false, true), SourceKind::Window);
        // Java IDE or launcher UI -> Window.
        assert_eq!(classify_window_kind(Some("javaw.exe"), "SunAwtFrame", "Minecraft Mod - IntelliJ IDEA", &[], false, true), SourceKind::Window);
        assert_eq!(classify_window_kind(Some("javaw.exe"), "GlassWndClass-1", "HMCL 3.5.8 - Minecraft", &[], false, true), SourceKind::Window);

        // Launchers & non-game fullscreen apps -> Window.
        assert_eq!(classify_window_kind(Some("prismlauncher.exe"), "Qt6QWindowIcon", "Prism Launcher", &[], true, false), SourceKind::Window);
        assert_eq!(classify_window_kind(Some("discord.exe"), "Chrome_WidgetWin_1", "Discord", &[], true, false), SourceKind::Window);
        // Unknown borderless fullscreen game -> Game.
        assert_eq!(classify_window_kind(Some("indiegame.exe"), "SDL_app", "Indie", &[], true, false), SourceKind::Game);
    }

    #[test]
    fn ancestors_of_handles_chains_and_cycles_and_audio_excludes_noise_tree() {
        use std::collections::{HashMap, HashSet};
        let mut table = HashMap::new();
        table.insert(10, (0, "system".into()));
        table.insert(100, (10, "noise.exe".into()));
        table.insert(200, (100, "msedgewebview2.exe".into()));
        table.insert(300, (200, "msedgewebview2.exe".into()));
        // Cycle guard.
        table.insert(400, (401, "a.exe".into()));
        table.insert(401, (400, "b.exe".into()));
        // Unrelated app.
        table.insert(500, (10, "spotify.exe".into()));

        let anc300 = super::ancestors_of(&table, 300);
        assert_eq!(anc300.iter().map(|(p, _)| *p).collect::<Vec<_>>(), vec![200, 100, 10]);
        let anc_cycle = super::ancestors_of(&table, 400);
        assert_eq!(anc_cycle.len(), 1);

        let excluded: HashSet<u32> = [100, 200].into_iter().collect();
        assert!(super::is_excluded_audio_pid(0, &excluded, &[]));
        assert!(super::is_excluded_audio_pid(100, &excluded, &super::ancestors_of(&table, 100)));
        assert!(super::is_excluded_audio_pid(200, &excluded, &super::ancestors_of(&table, 200)));
        assert!(super::is_excluded_audio_pid(300, &excluded, &anc300));
        assert!(!super::is_excluded_audio_pid(500, &excluded, &super::ancestors_of(&table, 500)));
    }
}
