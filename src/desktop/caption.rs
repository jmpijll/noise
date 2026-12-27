//! Geometry and styling for the Windows app's native caption buttons.
//!
//! With custom chrome the page draws its own header and the app paints
//! Minimise / Maximise / Close itself, in a small child window at the top
//! right of the client area (`caption_window`). The page only tells the app
//! how tall its header is and which colours to use; it cannot press the
//! buttons. Everything here is plain data so it can be unit tested.

/// One caption button, in CSS px (`--winctl-w` in tokens.css).
pub const BUTTON_W: f64 = 46.0;
/// Header height bounds the page may ask for (CSS px). The chat header is
/// 51 px inside its border, the signed-out caption strip 36 px.
pub const MIN_HEADER: f64 = 24.0;
pub const MAX_HEADER: f64 = 96.0;
pub const DEFAULT_HEADER: f64 = 36.0;
/// The native top-edge resize strip, in px at 100 %.
pub const RESIZE_EDGE: f64 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Minimize,
    Maximize,
    Close,
}

impl Button {
    pub const ALL: [Button; 3] = [Button::Minimize, Button::Maximize, Button::Close];
}

/// A rectangle in physical pixels, relative to the parent's client area.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// Where the caption buttons and the resize strip go for a client area
/// `client_w` physical px wide at DPI `scale` (dpi / 96), with a header
/// `header` CSS px tall.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    pub buttons: Rect,
    pub button_w: i32,
    /// The top resize strip, left of the buttons; `None` while maximised.
    pub strip: Option<Rect>,
}

pub fn layout(client_w: i32, scale: f64, header: f64, maximized: bool) -> Layout {
    layout_zoomed(client_w, scale, 1.0, false, header, maximized)
}

/// Caption geometry at DPI `scale` and WebView page `zoom` (`0.8..=2.0`, W198).
///
/// The header height is always scaled by `scale * zoom` so the buttons match
/// the zoomed page header edge-for-edge. When `zoom_aware` is true (the page
/// adjusts `--caption-reserve` to `captionReserve`), each button stays at the
/// OS-standard `BUTTON_W * scale` physical width; otherwise the buttons scale
/// horizontally with `zoom` too so an older page's fixed 138 CSS px reserve
/// never overlaps the Minimize button at < 100 % zoom.
pub fn layout_zoomed(
    client_w: i32,
    scale: f64,
    zoom: f64,
    zoom_aware: bool,
    header: f64,
    maximized: bool,
) -> Layout {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let zoom = if zoom.is_finite() && zoom > 0.0 { zoom.clamp(0.8, 2.0) } else { 1.0 };
    // N1b caption rounding: for legacy pages with a fixed 138 CSS px reserve,
    // floor each button width so `3 * button_w` is never wider than
    // `138 * scale * zoom` physical px (e.g. 171 <= 172.5 at 125 % DPI).
    let button_w = if zoom_aware {
        (BUTTON_W * scale).round() as i32
    } else {
        (BUTTON_W * scale * zoom).floor() as i32
    };
    let width = (button_w * 3).min(client_w.max(0));
    let height = (clamp_header(header) * scale * zoom).round() as i32;
    let buttons = Rect { x: client_w.max(0) - width, y: 0, w: width, h: height };
    let strip = (!maximized && buttons.x > 0).then(|| Rect {
        x: 0,
        y: 0,
        w: buttons.x,
        h: ((RESIZE_EDGE * scale).round() as i32).max(1),
    });
    Layout { buttons, button_w, strip }
}

/// The button under a point in the caption window's own coordinates.
pub fn hit(layout: &Layout, x: i32, y: i32) -> Option<Button> {
    if x < 0 || y < 0 || x >= layout.buttons.w || y >= layout.buttons.h || layout.button_w <= 0 {
        return None;
    }
    // Buttons are laid out from the right, so a client narrower than three
    // buttons clips Minimise first, as Windows does.
    let from_right = (layout.buttons.w - 1 - x) / layout.button_w;
    match from_right {
        0 => Some(Button::Close),
        1 => Some(Button::Maximize),
        2 => Some(Button::Minimize),
        _ => None,
    }
}

/// The x range of a button inside the caption window.
pub fn button_rect(layout: &Layout, button: Button) -> Rect {
    let index_from_right = match button {
        Button::Close => 0,
        Button::Maximize => 1,
        Button::Minimize => 2,
    };
    let right = layout.buttons.w - index_from_right * layout.button_w;
    Rect { x: (right - layout.button_w).max(0), y: 0, w: right - (right - layout.button_w).max(0), h: layout.buttons.h }
}

pub fn clamp_header(header: f64) -> f64 {
    if header.is_finite() { header.clamp(MIN_HEADER, MAX_HEADER) } else { DEFAULT_HEADER }
}

/// An sRGB colour as `0x00BBGGRR` (Win32 COLORREF).
pub type ColorRef = u32;

/// `#rrggbb` only: the page converts its theme colours before sending them.
pub fn parse_color(text: &str) -> Option<ColorRef> {
    let hex = text.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(hex, 16).ok()?;
    let (r, g, b) = (value >> 16, (value >> 8) & 0xff, value & 0xff);
    Some(r | (g << 8) | (b << 16))
}

/// The caption colours. Defaults follow the dark theme (`--bg1`, `--fg3`,
/// `--fg`, `--bg4`, `--live`, `--live-ink`) until the page sends its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Colors {
    pub bg: ColorRef,
    pub fg: ColorRef,
    pub fg_hover: ColorRef,
    pub fg_inactive: ColorRef,
    pub hover_bg: ColorRef,
    pub pressed_bg: ColorRef,
    pub close_bg: ColorRef,
    pub close_fg: ColorRef,
    /// The focus ring (`--focus`), drawn when a button has keyboard focus.
    pub focus: ColorRef,
}

impl Default for Colors {
    fn default() -> Self {
        let c = |s| parse_color(s).unwrap_or(0);
        Self {
            bg: c("#141518"),
            fg: c("#a3a6ad"),
            fg_hover: c("#ededef"),
            fg_inactive: c("#6b6e76"),
            hover_bg: c("#2a2c31"),
            pressed_bg: c("#34363c"),
            close_bg: c("#e5484d"),
            close_fg: c("#ffffff"),
            focus: c("#ffb562"),
        }
    }
}

impl Colors {
    /// Colours from the page's `colors` object. Every field must be a
    /// `#rrggbb` string; a missing or malformed one keeps the default.
    pub fn from_json(value: &serde_json::Value) -> Self {
        let mut colors = Self::default();
        let get = |key: &str| value.get(key).and_then(serde_json::Value::as_str).and_then(parse_color);
        for (key, slot) in [
            ("bg", &mut colors.bg),
            ("fg", &mut colors.fg),
            ("fgHover", &mut colors.fg_hover),
            ("fgInactive", &mut colors.fg_inactive),
            ("hoverBg", &mut colors.hover_bg),
            ("pressedBg", &mut colors.pressed_bg),
            ("closeBg", &mut colors.close_bg),
            ("closeFg", &mut colors.close_fg),
            ("focus", &mut colors.focus),
        ] {
            if let Some(color) = get(key) {
                *slot = color;
            }
        }
        colors
    }
}

/// What a button looks like right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    pub bg: ColorRef,
    pub fg: ColorRef,
}

// Caption windows remain above dialogs. Check the actual opaque native
// background, including a pressed Close, rather than the underlying WebView.
fn luminance(color: ColorRef) -> f64 {
    let channel = |shift: u32| {
        let c = f64::from((color >> shift) & 255) / 255.0;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * channel(0) + 0.7152 * channel(8) + 0.0722 * channel(16)
}

pub fn readable_ink(bg: ColorRef, preferred: ColorRef, fallback: ColorRef) -> ColorRef {
    let base = luminance(bg) + 0.05;
    for ink in [preferred, fallback] {
        let value = luminance(ink) + 0.05;
        if value.max(base) >= 3.0 * value.min(base) {
            return ink;
        }
    }
    if base > 0.225 { 0 } else { 0xffffff }
}

pub fn look(colors: &Colors, button: Button, hover: bool, pressed: bool, active: bool) -> Look {
    let fg = if active { colors.fg } else { colors.fg_inactive };
    let mut look = match (button, pressed, hover) {
        (Button::Close, true, _) | (Button::Close, false, true) => Look {
            bg: if pressed { blend(colors.close_bg, colors.bg, 0.8) } else { colors.close_bg },
            fg: colors.close_fg,
        },
        (_, true, _) => Look { bg: colors.pressed_bg, fg: colors.fg_hover },
        (_, false, true) => Look { bg: colors.hover_bg, fg: colors.fg_hover },
        _ => Look { bg: colors.bg, fg },
    };
    look.fg = readable_ink(look.bg, look.fg, colors.fg);
    look
}

/// Width of the focus ring, in px at 100 %.
pub const FOCUS_RING: f64 = 2.0;

/// The focus ring inside `rect`: four bands (top, bottom, left, right),
/// `width` px thick, drawn just inside the edge. Empty bands when the
/// rectangle is too small.
pub fn focus_ring(rect: Rect, width: i32) -> [Rect; 4] {
    let t = width.clamp(0, rect.w.min(rect.h) / 2);
    [
        Rect { x: rect.x, y: rect.y, w: rect.w, h: t },
        Rect { x: rect.x, y: rect.y + rect.h - t, w: rect.w, h: t },
        Rect { x: rect.x, y: rect.y + t, w: t, h: rect.h - 2 * t },
        Rect { x: rect.x + rect.w - t, y: rect.y + t, w: t, h: rect.h - 2 * t },
    ]
}

/// `a` mixed with `b`, `t` of the way from `b` to `a`.
fn blend(a: ColorRef, b: ColorRef, t: f64) -> ColorRef {
    let channel = |shift: u32| {
        let (x, y) = (f64::from((a >> shift) & 0xff), f64::from((b >> shift) & 0xff));
        ((x * t + y * (1.0 - t)).round() as u32).min(255) << shift
    };
    channel(0) | channel(8) | channel(16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_sit_top_right_at_the_header_height() {
        let l = layout(1240, 1.0, 51.0, false);
        assert_eq!(l.buttons, Rect { x: 1240 - 138, y: 0, w: 138, h: 51 });
        assert_eq!(l.strip, Some(Rect { x: 0, y: 0, w: 1102, h: 4 }));
        // 150 %: 69 px buttons, 54 px for the 36 px signed-out strip.
        let l = layout(1860, 1.5, 36.0, false);
        assert_eq!(l.buttons, Rect { x: 1860 - 207, y: 0, w: 207, h: 54 });
        assert_eq!(l.button_w, 69);
        assert_eq!(l.strip.unwrap().h, 6);
        // Maximised: no resize strip.
        assert_eq!(layout(1240, 1.0, 51.0, true).strip, None);
        // 125 %: floor keeps three equal buttons inside the 138 CSS px reserve (171 <= 172.5).
        let l = layout(1550, 1.25, 51.0, false);
        assert_eq!((l.button_w, l.buttons.w, l.buttons.h), (57, 171, 64));
    }

    #[test]
    fn header_height_and_scale_are_clamped() {
        assert_eq!(layout(800, 1.0, 4000.0, false).buttons.h, 96);
        assert_eq!(layout(800, 1.0, 2.0, false).buttons.h, 24);
        assert_eq!(layout(800, 1.0, f64::NAN, false).buttons.h, 36);
        assert_eq!(layout(800, f64::INFINITY, 36.0, false).button_w, 46);
        assert_eq!(layout(800, -2.0, 36.0, false).button_w, 46);
        // Narrower than three buttons: the window holds what fits.
        let l = layout(100, 1.0, 36.0, false);
        assert_eq!((l.buttons.x, l.buttons.w), (0, 100));
        assert_eq!(l.strip, None);
    }

    #[test]
    fn hit_maps_points_inside_the_caption_window() {
        let l = layout(1240, 1.0, 51.0, false);
        assert_eq!(hit(&l, 137, 10), Some(Button::Close));
        assert_eq!(hit(&l, 92, 10), Some(Button::Close));
        assert_eq!(hit(&l, 91, 10), Some(Button::Maximize));
        assert_eq!(hit(&l, 46, 50), Some(Button::Maximize));
        assert_eq!(hit(&l, 45, 0), Some(Button::Minimize));
        assert_eq!(hit(&l, 0, 0), Some(Button::Minimize));
        assert_eq!(hit(&l, 0, 51), None);
        assert_eq!(hit(&l, 138, 10), None);
        assert_eq!(hit(&l, -1, 10), None);
        let narrow = layout(60, 1.0, 36.0, false);
        assert_eq!(hit(&narrow, 0, 0), Some(Button::Maximize));
        assert_eq!(hit(&narrow, 59, 0), Some(Button::Close));
    }

    #[test]
    fn button_rects_tile_the_caption_window() {
        let l = layout(1240, 1.5, 51.0, false);
        let rects: Vec<_> = Button::ALL.iter().map(|&b| button_rect(&l, b)).collect();
        assert_eq!(rects[0].x, 0);
        assert_eq!(rects[0].x + rects[0].w, rects[1].x);
        assert_eq!(rects[1].x + rects[1].w, rects[2].x);
        assert_eq!(rects[2].x + rects[2].w, l.buttons.w);
        for (r, b) in rects.iter().zip(Button::ALL) {
            assert_eq!(hit(&l, r.x, 0), Some(b));
            assert_eq!(hit(&l, r.x + r.w - 1, r.h - 1), Some(b));
        }
    }

    #[test]
    fn colors_are_validated() {
        assert_eq!(parse_color("#ff0000"), Some(0x0000ff));
        assert_eq!(parse_color("#00Ff00"), Some(0x00ff00));
        assert_eq!(parse_color("#0000ff"), Some(0xff0000));
        for bad in ["ff0000", "#fff", "#ff00000", "#gg0000", "rgb(1,2,3)", "", "#ff00 0"] {
            assert_eq!(parse_color(bad), None, "{bad}");
        }
        let defaults = Colors::default();
        let json = serde_json::json!({ "bg": "#010203", "fg": "nope", "closeBg": 7, "hoverBg": "#0a0b0c", "focus": "#6cb6ff" });
        let colors = Colors::from_json(&json);
        assert_eq!(colors.bg, 0x030201);
        assert_eq!(colors.focus, 0xffb66c);
        assert_eq!(colors.hover_bg, 0x0c0b0a);
        assert_eq!(colors.fg, defaults.fg, "a malformed colour keeps the default");
        assert_eq!(colors.close_bg, defaults.close_bg);
        assert_eq!(Colors::from_json(&serde_json::json!("x")), defaults);
    }

    #[test]
    fn caption_ink_remains_visible_on_light_dark_and_pressed_dialog_chrome() {
        for (bg, inactive, active) in [("#0e0e10", "#5c5c64", "#8b8b94"), ("#ededf0", "#8e8e97", "#5c5c66")] {
            let colors = Colors::from_json(&serde_json::json!({
                "bg":bg, "fgInactive":inactive, "fg":active, "closeBg":bg, "closeFg":bg, "focus":bg
            }));
            assert_eq!(look(&colors, Button::Minimize, false, false, false).fg, colors.fg);
            let close = look(&colors, Button::Close, true, true, true);
            assert_eq!(close.fg, colors.fg);
            assert_eq!(readable_ink(close.bg, colors.focus, close.fg), close.fg);
        }
    }

    #[test]
    fn looks_follow_hover_press_and_activation() {
        let c = Colors::default();
        assert_eq!(look(&c, Button::Minimize, false, false, true), Look { bg: c.bg, fg: c.fg });
        assert_eq!(look(&c, Button::Minimize, false, false, false), Look { bg: c.bg, fg: c.fg_inactive });
        assert_eq!(look(&c, Button::Maximize, true, false, true), Look { bg: c.hover_bg, fg: c.fg_hover });
        assert_eq!(look(&c, Button::Maximize, true, true, true), Look { bg: c.pressed_bg, fg: c.fg_hover });
        assert_eq!(look(&c, Button::Close, true, false, false), Look { bg: c.close_bg, fg: c.close_fg });
        let pressed = look(&c, Button::Close, true, true, true);
        assert_eq!(pressed.fg, c.close_fg);
        assert_ne!(pressed.bg, c.close_bg, "a pressed Close is a shade darker");
    }

    #[test]
    fn focus_ring_sits_inside_the_button() {
        let r = Rect { x: 0, y: 0, w: 46, h: 36 };
        let [top, bottom, left, right] = focus_ring(r, 2);
        assert_eq!(top, Rect { x: 0, y: 0, w: 46, h: 2 });
        assert_eq!(bottom, Rect { x: 0, y: 34, w: 46, h: 2 });
        assert_eq!(left, Rect { x: 0, y: 2, w: 2, h: 32 });
        assert_eq!(right, Rect { x: 44, y: 2, w: 2, h: 32 });
        // Scaled (150 %: 3 px) and degenerate sizes stay inside.
        let [top, _, _, right] = focus_ring(Rect { x: 69, y: 0, w: 69, h: 54 }, 3);
        assert_eq!((top.h, right.x, right.w), (3, 135, 3));
        for band in focus_ring(Rect { x: 0, y: 0, w: 3, h: 1 }, 2) {
            assert!(band.w >= 0 && band.h >= 0 && band.x + band.w <= 3 && band.y + band.h <= 1);
        }
    }

    #[test]
    fn zoomed_layout_matches_header_height_and_reserve_across_80_to_200_percent() {
        // Legacy page (fixed 138 CSS px reserve): width floors inside reserve and height tracks zoom.
        let l80 = layout_zoomed(1240, 1.0, 0.8, false, 51.0, false);
        assert_eq!((l80.button_w, l80.buttons.w, l80.buttons.h), (36, 108, 41));
        let l150 = layout_zoomed(1240, 1.0, 1.5, false, 51.0, false);
        assert_eq!((l150.button_w, l150.buttons.w, l150.buttons.h), (69, 207, 77));
        let l200 = layout_zoomed(1240, 1.0, 2.0, false, 51.0, false);
        assert_eq!((l200.button_w, l200.buttons.w, l200.buttons.h), (92, 276, 102));

        // Legacy buttons are never wider than the 138 CSS px reserve at any DPI or zoom.
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
            for zoom in [0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0] {
                let l = layout_zoomed(2400, scale, zoom, false, 51.0, false);
                let reserve_phys = 3.0 * BUTTON_W * scale * zoom;
                assert!(
                    f64::from(l.buttons.w) <= reserve_phys + 1e-9,
                    "scale={scale} zoom={zoom}: buttons.w={} > reserve={reserve_phys}",
                    l.buttons.w
                );
            }
        }

        // Zoom-aware page: buttons keep crisp OS width while matching zoomed header height.
        let a80 = layout_zoomed(1240, 1.5, 0.8, true, 51.0, false);
        assert_eq!((a80.button_w, a80.buttons.w, a80.buttons.h), (69, 207, 61));
        let a200 = layout_zoomed(1240, 1.5, 2.0, true, 51.0, false);
        assert_eq!((a200.button_w, a200.buttons.w, a200.buttons.h), (69, 207, 153));
        // Top resize strip stays at OS DPI height rather than zooming.
        assert_eq!(a200.strip.unwrap().h, 6);
    }
}
