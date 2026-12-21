//! Click-through voice HUD. The desktop owns the window and its placement.
//! No hooks in the game and no additional audio capture.
#[cfg(test)]
use super::game_follow;
use super::share_sources;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::{Duration, Instant};
use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, POINT, RECT, SIZE},
        Graphics::Gdi::*,
        UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
    },
    core::w,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Corner {
    #[default]
    Off,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

const LIMIT: usize = 8;
const SIDE: usize = 32;
const PIXELS: usize = SIDE * SIDE * 4;
const WIDTH: i32 = 184;
const ROW: i32 = 44;
const POLL: Duration = Duration::from_millis(400);
const LEASE: Duration = Duration::from_secs(16);

#[derive(Debug, PartialEq)]
struct Member {
    id: u64,
    name: String,
    speaking: bool,
    muted: bool,
    avatar: Option<Vec<u8>>,
}

fn roster(value: &Value, old: &[Member]) -> Option<Vec<Member>> {
    let list = value.as_array().filter(|v| v.len() <= LIMIT)?;
    let mut rows: Vec<Member> = Vec::new();
    for row in list {
        let id = row.get("id")?.as_u64()?;
        if id == 0 || rows.iter().any(|r| r.id == id) {
            return None;
        }
        let name: String = row["name"]
            .as_str()?
            .chars()
            .filter(|c| !c.is_control())
            .take(48)
            .collect();
        let muted = row["muted"].as_bool()?;
        let avatar = if let Some(data) = row.get("avatar") {
            let text = data.as_str()?;
            if text.is_empty() {
                None
            } else {
                if text.len() != PIXELS.div_ceil(3) * 4 {
                    return None;
                }
                let bytes = STANDARD.decode(text).ok()?;
                if bytes.len() != PIXELS {
                    return None;
                }
                Some(bytes)
            }
        } else {
            old.iter()
                .find(|r| r.id == id)
                .and_then(|r| r.avatar.clone())
        };
        rows.push(Member {
            id,
            name,
            muted,
            speaking: row["speaking"].as_bool()? && !muted,
            avatar,
        });
    }
    Some(rows)
}

pub(super) struct Overlay {
    corner: Corner,
    rows: Vec<Member>,
    expires: Option<Instant>,
    check: Option<Instant>,
    target: Option<(HWND, u32, bool, bool)>,
    surface: Option<Surface>,
    layout: Option<Layout>,
    dirty: bool,
}

impl Overlay {
    pub fn new(corner: Corner) -> Self {
        Self {
            corner,
            rows: vec![],
            expires: None,
            check: None,
            target: None,
            surface: None,
            layout: None,
            dirty: false,
        }
    }

    pub fn configure(&mut self, corner: Corner) {
        if self.corner != corner {
            self.corner = corner;
            self.check = None;
            if corner == Corner::Off {
                self.clear();
            }
        }
    }

    pub fn clear(&mut self) {
        self.rows.clear();
        self.target = None;
        self.expires = None;
        self.check = None;
        self.hide();
    }

    fn hide(&mut self) {
        self.surface = None;
        self.layout = None;
    }

    pub fn report(&mut self, payload: &Value) {
        if self.corner == Corner::Off {
            return;
        }
        let Some(rows) = roster(payload, &self.rows) else {
            return;
        };
        if rows.is_empty() {
            self.clear();
            return;
        }
        self.expires = Some(Instant::now() + LEASE);
        if self.rows != rows {
            self.rows = rows;
            self.dirty = true;
            self.check = None;
        }
    }

    // Only the foreground window is considered. Cache classification while
    // its HWND and process remain the same. Never send this information to a page.
    fn placement(&mut self) -> Option<Layout> {
        // SAFETY: reads only foreground window geometry and ownership.
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.is_invalid() || IsIconic(hwnd).as_bool() {
                return None;
            }
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 || pid == std::process::id() {
                return None;
            }
            let (game, excluded) = if let Some((_, _, game, excluded)) =
                self.target.filter(|(h, p, _, _)| *h == hwnd && *p == pid)
            {
                (game, excluded)
            } else {
                let name = share_sources::process_name(pid)?;
                let game = share_sources::is_validated_game_window(hwnd, pid, &name);
                let excluded = share_sources::not_a_game(&name);
                self.dirty = true;
                self.target = Some((hwnd, pid, game, excluded));
                (game, excluded)
            };
            if excluded {
                return None;
            }
            let mut rect = RECT::default();
            GetClientRect(hwnd, &mut rect).ok()?;
            let mut origin = POINT::default();
            ClientToScreen(hwnd, &mut origin).ok().ok()?;
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL), &mut info)
                .ok()
                .ok()?;
            let display = info.rcMonitor;
            let area = RECT {
                left: origin.x.max(display.left),
                top: origin.y.max(display.top),
                right: (origin.x + rect.right).min(display.right),
                bottom: (origin.y + rect.bottom).min(display.bottom),
            };
            if !game && area != display {
                return None;
            }
            layout(area, self.corner, self.rows.len(), GetDpiForWindow(hwnd))
        }
    }

    /// The event loop sleeps indefinitely while the overlay is inactive.
    pub fn pump(&mut self) -> Option<Instant> {
        let now = Instant::now();
        if now >= self.expires? {
            self.clear();
            return None;
        }
        if self.check.is_some_and(|t| t > now) {
            return self.check;
        }
        self.check = Some(now + POLL);
        if let Some(next) = self.placement() {
            if self.dirty || self.layout != Some(next) {
                if self.surface.is_none() {
                    self.surface = Surface::open();
                }
                if self
                    .surface
                    .as_ref()
                    .is_some_and(|s| s.paint(next, &self.rows))
                {
                    self.layout = Some(next);
                    self.dirty = false;
                } else {
                    self.hide();
                }
            }
        } else {
            self.hide();
        }
        self.check
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Layout {
    x: i32,
    y: i32,
    width: i32,
    row: i32,
    count: i32,
}

fn layout(area: RECT, corner: Corner, count: usize, dpi: u32) -> Option<Layout> {
    let scale = |v| (v * dpi.clamp(96, 240) as i32 + 48) / 96;
    let (width, row, pad) = (scale(WIDTH), scale(ROW), scale(18));
    let count = (count.min(LIMIT) as i32).min((area.bottom - area.top - 2 * pad) / row);
    if corner == Corner::Off || count <= 0 || area.right - area.left < width + 2 * pad {
        return None;
    }
    let right = matches!(corner, Corner::TopRight | Corner::BottomRight);
    let bottom = matches!(corner, Corner::BottomLeft | Corner::BottomRight);
    let x = if right {
        area.right - pad - width
    } else {
        area.left + pad
    };
    let y = if bottom {
        area.bottom - pad - row * count
    } else {
        area.top + pad
    };
    Some(Layout {
        x,
        y,
        width,
        row,
        count,
    })
}

struct Surface(HWND);
impl Drop for Surface {
    fn drop(&mut self) {
        // SAFETY: this window is owned solely by this instance on the UI thread.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

impl Surface {
    fn open() -> Option<Self> {
        // SAFETY: the built-in STATIC class needs no user data. Never take
        // focus, participate in hit testing, or get an Alt-Tab entry.
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("Noise voice overlay"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                None,
                None,
            )
            .ok()?;
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            Some(Self(hwnd))
        }
    }

    fn paint(&self, pos: Layout, rows: &[Member]) -> bool {
        // SAFETY: bitmap keeps the source DC alive through both calls.
        Self::bitmap(pos, rows, |dc, _| unsafe {
            let (width, height) = (pos.width, pos.row * pos.count);
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
                BlendFlags: 0,
            };
            UpdateLayeredWindow(
                self.0,
                None,
                Some(&POINT { x: pos.x, y: pos.y }),
                Some(&SIZE {
                    cx: width,
                    cy: height,
                }),
                Some(dc),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
            .is_ok()
                && SetWindowPos(
                    self.0,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                )
                .is_ok()
        })
    }

    fn bitmap(pos: Layout, rows: &[Member], present: impl FnOnce(HDC, &[u8]) -> bool) -> bool {
        assert!(pos.count > 0 && pos.count as usize <= rows.len());
        let (width, height) = (pos.width, pos.row * pos.count);
        let desc = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: bounded dimensions, top-down 32-bit DIB. Finish GDI text
        // writes before touching the bits and restore objects before deletion.
        unsafe {
            let mut bits = std::ptr::null_mut();
            let Ok(bitmap) = CreateDIBSection(None, &desc, DIB_RGB_COLORS, &mut bits, None, 0)
            else {
                return false;
            };
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() || bits.is_null() {
                let _ = DeleteObject(HGDIOBJ(bitmap.0));
                if !dc.is_invalid() {
                    let _ = DeleteDC(dc);
                }
                return false;
            }
            let old = SelectObject(dc, HGDIOBJ(bitmap.0));
            let font = CreateFontW(
                -pos.row * 14 / ROW,
                0,
                0,
                0,
                600,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                FF_DONTCARE.0 as u32,
                w!("Segoe UI"),
            );
            let prev = SelectObject(dc, HGDIOBJ(font.0));
            let _ = PatBlt(dc, 0, 0, width, height, BLACKNESS);
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, COLORREF(0xffffff));
            for (i, person) in rows.iter().take(pos.count as usize).enumerate() {
                let top = i as i32 * pos.row;
                let mut rect = RECT {
                    left: 48 * width / WIDTH,
                    right: 158 * width / WIDTH,
                    top,
                    bottom: top + pos.row,
                };
                let mut label: Vec<_> = person.name.encode_utf16().collect();
                DrawTextW(
                    dc,
                    &mut label,
                    &mut rect,
                    DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                );
            }
            let _ = GdiFlush();
            let buf =
                std::slice::from_raw_parts_mut(bits.cast::<u8>(), (width * height * 4) as usize);
            composite(buf, pos, rows);
            let ok = present(dc, buf);
            SelectObject(dc, prev);
            SelectObject(dc, old);
            let _ = DeleteObject(HGDIOBJ(font.0));
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let _ = DeleteDC(dc);
            ok
        }
    }
}

// Convert the white-on-black glyph mask to premultiplied BGRA, with
// antialiased portraits, green speaking rings and a non-colour activity cue.
fn composite(buf: &mut [u8], pos: Layout, rows: &[Member]) {
    const GREEN: [u8; 4] = [138, 212, 77, 255];
    const MUTED: [u8; 4] = [112, 112, 248, 255];
    let unit = ROW as f32 / pos.row as f32;
    let mix = |a: [u8; 4], b: [u8; 4], f: f32| -> [u8; 4] {
        let f = f.clamp(0., 1.);
        std::array::from_fn(|i| (f32::from(a[i]) * (1. - f) + f32::from(b[i]) * f).round() as u8)
    };
    for (offset, p) in buf.chunks_exact_mut(4).enumerate() {
        let line = offset / pos.width as usize;
        let member = &rows[line / pos.row as usize];
        let x = ((offset % pos.width as usize) as f32 + 0.5) * WIDTH as f32 / pos.width as f32;
        let y = ((line % pos.row as usize) as f32 + 0.5) * unit - 22.;
        let d = (x - 22.).hypot(y);
        let mut color = [0; 4];
        if y.abs() <= 16.5 && x > 22. {
            let edge = (x - 171.).max(0.).hypot((y.abs() - 6.).max(0.));
            let ink = if member.speaking {
                [196, 255, 190, 255]
            } else {
                [246, 242, 241, 255]
            };
            let bg = if member.speaking {
                [38, 47, 19, 238]
            } else {
                [20, 16, 14, 216]
            };
            let mut plate = mix(bg, ink, f32::from(p[0]) / 255.);
            if member.muted {
                let dx = x - 168.;
                let slash = (dx - y).abs() * std::f32::consts::FRAC_1_SQRT_2;
                let mic = dx.hypot((y + 2.).abs().max(2.) - 2.) < 2.5;
                let arc = (dx.hypot(y) - 5.).abs() <= 0.8 && y >= 0.;
                let stem = dx.abs() < 0.85 && (5.0..=7.).contains(&y);
                if (slash < 0.9 && dx.hypot(y) < 8.) || (slash > 2. && (mic || arc || stem)) {
                    plate = MUTED;
                }
            } else if member.speaking {
                for (dx, h) in [(-4., 3.), (0., 7.), (4., 4.)] {
                    if (x - 168. - dx).abs() <= 1.25 && y.abs() <= h {
                        plate = GREEN;
                    }
                }
            }
            color = mix(color, plate, (10. - edge) / unit + 0.5);
        }
        if d < 21. {
            color = mix(color, [14, 12, 11, 245], (20.5 - d) / unit + 0.5);
            let ring = if member.speaking {
                GREEN
            } else {
                [73, 62, 54, 255]
            };
            color = mix(color, ring, (19. - d) / unit + 0.5);
            color = mix(
                color,
                [24, 20, 18, 255],
                (if member.speaking { 16.5 } else { 18. } - d) / unit + 0.5,
            );
            let mut face = [68, 57, 51, 255];
            if let Some(pic) = &member.avatar {
                let col = (x - 6.).clamp(0., 31.) as usize;
                let row = (y + 16.).clamp(0., 31.) as usize;
                let k = 4 * (row * SIDE + col);
                face = mix(
                    face,
                    [pic[k + 2], pic[k + 1], pic[k], 255],
                    f32::from(pic[k + 3]) / 255.,
                );
            } else if (x - 22.).hypot(y + 4.) < 5. || ((x - 22.).hypot(y - 13.) < 10. && y > 3.) {
                face = [180, 176, 168, 255];
            }
            color = mix(color, face, (15.5 - d) / unit + 0.5);
        }
        p.copy_from_slice(&color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample() -> Value {
        json!([
            {"id":1,"name":"Rowan","speaking":false,"muted":false},
            {"id":2,"name":"Mira","speaking":true,"muted":false},
            {"id":3,"name":"Ellis","speaking":true,"muted":true}
        ])
    }

    #[test]
    fn bounded_roster_reuses_portraits_by_id_and_mute_wins() {
        let mut data = sample();
        data[1]["avatar"] = json!(STANDARD.encode([43; PIXELS]));
        let first = roster(&data, &[]).unwrap();
        assert!(!first[2].speaking);
        let mut changed = sample();
        changed.as_array_mut().unwrap().swap(0, 1);
        let next = roster(&changed, &first).unwrap();
        assert_eq!(next[0].avatar, first[1].avatar);
        assert!(next[1].avatar.is_none());
        changed[0]["avatar"] = json!("");
        assert!(roster(&changed, &next).unwrap()[0].avatar.is_none());
        changed[0]["avatar"] = json!("broken");
        assert!(roster(&changed, &first).is_none());
        assert!(roster(&json!([data[0], data[0]]), &[]).is_none());
        assert!(
            roster(
                &Value::Array(
                    (1..=9)
                        .map(|id| json!({"id":id,"name":"A","muted":false,"speaking":false}))
                        .collect()
                ),
                &[]
            )
            .is_none()
        );
    }

    #[test]
    fn disabled_empty_and_stale_calls_never_schedule_work() {
        let mut overlay = Overlay::new(Corner::Off);
        overlay.report(&sample());
        assert!(overlay.pump().is_none());
        overlay.configure(Corner::TopLeft);
        overlay.report(&sample());
        assert!(overlay.dirty);
        overlay.dirty = false;
        overlay.report(&sample());
        assert!(!overlay.dirty);
        overlay.expires = Some(Instant::now());
        assert!(overlay.pump().is_none());
        assert!(overlay.rows.is_empty());
        overlay.report(&sample());
        overlay.report(&json!([]));
        assert!(overlay.pump().is_none());
        overlay.report(&sample());
        overlay.configure(Corner::Off);
        assert!(overlay.rows.is_empty());
    }

    #[test]
    fn placement_respects_dpi_negative_monitors_and_window_size() {
        let area = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        let p = layout(area, Corner::BottomRight, 3, 192).unwrap();
        assert_eq!((p.x, p.y, p.width, p.row), (-404, 780, 368, 88));
        let p = layout(area, Corner::TopLeft, 9, 96).unwrap();
        assert_eq!((p.x, p.y, p.count), (-1902, 18, 8));
        assert!(layout(RECT::default(), Corner::TopLeft, 1, 96).is_none());
        assert!(game_follow::game_executable("league of legends.exe"));
        assert!(!game_follow::game_executable("javaw.exe"));
        assert!(share_sources::not_a_game("msedge.exe"));
        // Overlay accepts validated Minecraft Java windows (explicit title or
        // proven Minecraft launcher lineage + GLFW/LWJGL) without broadening to
        // arbitrary Java or GLFW windows.
        assert!(share_sources::is_overlay_game_window(
            "javaw.exe",
            "GLFW30",
            "Minecraft* 1.21.4",
            &[],
        ));
        assert!(share_sources::is_overlay_game_window(
            "javaw.exe",
            "GLFW30",
            "All the Mods 10",
            &[(100, "prismlauncher.exe".into())],
        ));
        assert!(!share_sources::is_overlay_game_window(
            "javaw.exe",
            "GLFW30",
            "Shader Sandbox",
            &[(50, "idea64.exe".into())],
        ));
        assert!(!share_sources::is_overlay_game_window(
            "javaw.exe",
            "SunAwtFrame",
            "Minecraft Mod - IntelliJ IDEA",
            &[],
        ));
    }

    #[test]
    fn hidden_window_is_click_through_and_cannot_take_focus() {
        let window = Surface::open().unwrap();
        // SAFETY: the window is owned by this test thread and remains hidden.
        unsafe {
            let flags = GetWindowLongW(window.0, GWL_EXSTYLE) as u32;
            let expected = WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
            assert_eq!(flags & expected.0, expected.0);
            assert!(!IsWindowVisible(window.0).as_bool());
        }
    }

    #[test]
    fn offscreen_voice_bitmap_has_transparent_edges_text_and_speaking_ring() {
        let mut rows = roster(&sample(), &[]).unwrap();
        let pos = layout(
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            Corner::TopLeft,
            rows.len(),
            192,
        )
        .unwrap();
        let preview = std::env::var_os("NOISE_TEST_OVERLAY_PNG").map(std::path::PathBuf::from);
        if let Some(path) = &preview {
            let sheet = image::open(path.with_file_name("overlay-sheet.png"))
                .unwrap()
                .into_rgba8();
            for (i, r) in rows.iter_mut().enumerate() {
                r.avatar = Some(
                    image::imageops::crop_imm(&sheet, i as u32 * 32, 0, 32, 32)
                        .to_image()
                        .into_raw(),
                );
            }
        }
        assert!(Surface::bitmap(pos, &rows, |_, pixels| {
            let pixel = |x: usize, y: usize| {
                let i = (y * pos.width as usize + x) * 4;
                &pixels[i..i + 4]
            };
            assert_eq!(pixel(0, 0), [0; 4]);
            assert_eq!(pixel(79, 132), [138, 212, 77, 255]);
            assert_ne!(pixel(79, 44), pixel(79, 132));
            assert!((25..64).any(|y| (99..175).any(|x| pixel(x, y)[0] > 200)));
            assert!(
                pixels
                    .chunks_exact(4)
                    .all(|p| p[..3].iter().all(|v| *v <= p[3]))
            );
            if let Some(path) = preview {
                let mut rgba = pixels.to_vec();
                for p in rgba.chunks_exact_mut(4) {
                    p.swap(0, 2);
                    let alpha = u32::from(p[3]).max(1);
                    for v in &mut p[..3] {
                        *v = (u32::from(*v) * 255 / alpha) as u8;
                    }
                }
                image::save_buffer(
                    path,
                    &rgba,
                    pos.width as u32,
                    (pos.row * pos.count) as u32,
                    image::ColorType::Rgba8,
                )
                .unwrap();
            }
            true
        }));
    }
}
