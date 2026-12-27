//! Windows copies a small overlay onto the taskbar button. Explorer drops
//! that copy when it restarts or when the button is recreated.
use image::{Rgba, RgbaImage};
use std::sync::LazyLock;
use windows::Win32::{
    Foundation::HWND,
    System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
    UI::{
        HiDpi::GetDpiForWindow,
        Shell::{ITaskbarList3, TaskbarList},
        WindowsAndMessaging::{
            CreateIconFromResourceEx, DestroyIcon, HICON, LR_DEFAULTCOLOR, RegisterWindowMessageW,
        },
    },
};
use windows::core::{HSTRING, w};

pub fn button_created(msg: u32) -> bool {
    static CREATED: LazyLock<u32> =
        LazyLock::new(|| unsafe { RegisterWindowMessageW(w!("TaskbarButtonCreated")) });
    msg != 0 && msg == *CREATED
}

#[derive(Default)]
pub struct Badge(u64);

impl Badge {
    pub fn update(&mut self, hwnd: HWND, count: u64) {
        if self.0 == count {
            return;
        }
        // WebView2 has initialized COM on this UI thread. A missing shell
        // (e.g. during Explorer restart) must not prevent a later refresh.
        let Ok(list): windows::core::Result<ITaskbarList3> =
            (unsafe { CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER) })
        else {
            return;
        };
        if unsafe { list.HrInit() }.is_err() {
            return;
        }
        let icon = if count == 0 {
            HICON::default()
        } else {
            let size = pixels(unsafe { GetDpiForWindow(hwnd) });
            let Some(icon) = make_icon(count, size) else {
                return;
            };
            icon
        };
        // SAFETY: hwnd belongs to our main window. The shell copies the
        // image before returning, including when a later call replaces it.
        unsafe {
            let result = list.SetOverlayIcon(hwnd, icon, &HSTRING::from(description(count)));
            if !icon.is_invalid() {
                let _ = DestroyIcon(icon);
            }
            if result.is_ok() {
                self.0 = count;
            }
        }
    }
}

fn pixels(dpi: u32) -> u32 {
    (dpi.clamp(96, 384) + 3) / 6
}

fn make_icon(count: u64, size: u32) -> Option<HICON> {
    let mut png = std::io::Cursor::new(Vec::new());
    draw(count, size)
        .write_to(&mut png, image::ImageFormat::Png)
        .ok()?;
    // A PNG is a 32-bit icon resource. Do not share the returned handle.
    unsafe {
        CreateIconFromResourceEx(
            png.get_ref(),
            true,
            0x30000,
            size as i32,
            size as i32,
            LR_DEFAULTCOLOR,
        )
        .ok()
    }
}

fn description(count: u64) -> String {
    match count {
        0 => String::new(),
        1 => "1 unread direct message or mention".into(),
        _ => format!("{count} unread direct messages and mentions"),
    }
}

fn label(count: u64) -> String {
    if count > 99 {
        "99+".into()
    } else {
        count.to_string()
    }
}

// Same white fill and near-black rim as the tray dot. Snap the strokes to
// whole pixels, even at fractional display scales. Only round the corners.
fn draw(count: u64, size: u32) -> RgbaImage {
    const INK: Rgba<u8> = Rgba([9, 9, 10, 255]);
    const GLYPHS: [[u8; 5]; 11] = [
        [7, 5, 5, 5, 7],
        [2, 6, 2, 2, 7],
        [7, 1, 7, 4, 7],
        [7, 1, 7, 1, 7],
        [5, 5, 7, 1, 1],
        [7, 4, 7, 1, 7],
        [7, 4, 7, 5, 7],
        [7, 1, 1, 1, 1],
        [7, 5, 7, 5, 7],
        [7, 5, 7, 1, 7],
        [0, 2, 7, 2, 0],
    ];
    let label = label(count);
    let columns = label.len() as u32 * 4 - 1;
    let width = ((size * columns) + 8) / 16;
    let height = (size * 7 + 8) / 16;
    let mut image = RgbaImage::from_fn(size, size, |x, y| {
        let scale = 16.0 / size as f32;
        let edge = |p: u32| ((p as f32 + 0.5) * scale - 8.0).abs();
        let half_width = (columns as f32 / 2.0 + 2.5).max(6.0);
        let radius = if columns > 7 { 3.0 } else { 6.0 };
        let dx = (edge(x) - (half_width - radius)).max(0.0);
        let distance = dx.hypot((edge(y) - (6.0 - radius)).max(0.0));
        if distance < radius - 1.0 {
            Rgba([255; 4])
        } else {
            Rgba([
                9,
                9,
                10,
                (((radius - distance) / scale + 0.5).clamp(0.0, 1.0) * 255.0) as u8,
            ])
        }
    });
    let glyphs: Vec<_> = label
        .bytes()
        .map(|b| GLYPHS[if b == b'+' { 10 } else { (b - b'0') as usize }])
        .collect();
    for x in 0..width {
        let col = (2 * x + 1) * columns / (2 * width);
        for y in 0..height {
            let row = ((2 * y + 1) * 5 / (2 * height)) as usize;
            if col % 4 < 3 && glyphs[(col / 4) as usize][row] & (4 >> (col % 4)) != 0 {
                image.put_pixel((size - width) / 2 + x, (size - height) / 2 + y, INK);
            }
        }
    }
    image
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overlay_is_legible_at_taskbar_sizes_and_announces_the_full_count() {
        assert_eq!(label(99), "99");
        assert_eq!(label(100), "99+");
        assert!(description(0).is_empty());
        assert_eq!(description(1), "1 unread direct message or mention");
        assert!(description(124).starts_with("124 "));
        for dpi in [96, 120, 144, 168, 192] {
            let size = pixels(dpi);
            assert_eq!(size * 6, dpi);
            let mut last = None;
            for count in [1, 7, 42, 99, 124] {
                let img = draw(count, size);
                assert!(img.pixels().any(|p| p[3] == 0));
                assert!(img.pixels().any(|p| p.0 == [255; 4]));
                assert_ne!(last.as_ref(), Some(&img));
                last = Some(img);
                let icon = make_icon(count, size).expect("Windows accepted generated icon");
                unsafe { DestroyIcon(icon).unwrap() };
            }
            if let Some(dir) = std::env::var_os("NOISE_TASKBAR_SHOTS") {
                let step = size * 3;
                let mut strip = RgbaImage::from_fn(step * 5, step * 2, |_, y| {
                    if y < step {
                        Rgba([239, 240, 244, 255])
                    } else {
                        Rgba([31, 32, 34, 255])
                    }
                });
                let side = size * 2;
                let icon = RgbaImage::from_raw(
                    side,
                    side,
                    super::super::icon::render_noise_icon_rgba(side),
                )
                .unwrap();
                for (i, count) in [0, 1, 42, 99, 124].into_iter().enumerate() {
                    for row in 0..2 {
                        let x = i as u32 * step + size / 2;
                        let y = row * step + size / 2;
                        image::imageops::overlay(&mut strip, &icon, x.into(), y.into());
                        if count != 0 {
                            image::imageops::overlay(
                                &mut strip,
                                &draw(count, size),
                                (x + size).into(),
                                (y + size).into(),
                            );
                        }
                    }
                }
                strip
                    .save(std::path::Path::new(&dir).join(format!("N5-{dpi}.png")))
                    .unwrap();
            }
        }
    }
}
