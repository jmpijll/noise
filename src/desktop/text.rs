//! Sanitization for untrusted text shown in native Windows chrome (tray
//! labels, tooltips, window titles, and desktop notifications).
//!
//! Room names, server names, share titles, and notification strings can come
//! from remote servers or peers. Strip ASCII/Unicode control characters and
//! bidirectional/direction override characters so untrusted text cannot spoof
//! labels or inject line breaks, then bound the length.

/// True for control characters, line/paragraph separators, and Unicode
/// bidirectional/direction control characters.
fn is_direction_or_control(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{061C}' // Arabic Letter Mark
                | '\u{200E}'..='\u{200F}' // LRM, RLM
                | '\u{2028}'..='\u{202E}' // Line/Paragraph Sep, LRE/RLE/PDF/LRO/RLO
                | '\u{2066}'..='\u{2069}' // LRI/RLI/FSI/PDI
                | '\u{FEFF}' // BOM / ZWNBSP
        )
}

/// Normalize untrusted text to a single safe line of at most `max_chars`
/// Unicode scalar values. Replaces whitespace/newlines with single spaces,
/// strips control and direction characters, and trims surrounding spaces.
pub fn sanitize_line(raw: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut out = String::with_capacity(raw.len().min(max_chars * 4));
    let mut count = 0usize;
    let mut pending_space = false;
    for ch in raw.chars() {
        if matches!(ch, '\r' | '\n' | '\t' | '\u{2028}' | '\u{2029}') || ch.is_whitespace() {
            if count > 0 {
                pending_space = true;
            }
            continue;
        }
        if is_direction_or_control(ch) {
            continue;
        }
        if pending_space {
            if count >= max_chars {
                break;
            }
            out.push(' ');
            count += 1;
            pending_space = false;
        }
        if count >= max_chars {
            break;
        }
        out.push(ch);
        count += 1;
    }
    out
}

/// Native window title for the Windows app (C31): `<server> · Noise` when on a
/// server, or `Noise` on the launcher or when no safe server name is available.
pub fn window_title(server_name: Option<&str>) -> String {
    match server_name
        .map(|s| sanitize_line(s, 80))
        .filter(|s| !s.is_empty())
    {
        Some(name) => format!("{name} · Noise"),
        None => "Noise".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_controls_bidi_and_limits_length() {
        assert_eq!(sanitize_line("  General\t\nVoice  ", 64), "General Voice");
        assert_eq!(
            sanitize_line(
                "Safe\u{202E}gnp.exe\u{202C}\u{2066}room\u{2069}\u{061C}\u{200F}\x07\x7F",
                64
            ),
            "Safegnp.exeroom"
        );
        assert_eq!(sanitize_line("abcdef", 4), "abcd");
        assert_eq!(sanitize_line("   \u{202E}\n\r\t  ", 64), "");
        assert_eq!(sanitize_line("a\u{2028}b\u{2029}c", 64), "a b c");
        assert_eq!(sanitize_line("hello world", 0), "");
    }

    #[test]
    fn window_title_formats_server_name_and_falls_back_to_noise() {
        assert_eq!(window_title(None), "Noise");
        assert_eq!(window_title(Some("")), "Noise");
        assert_eq!(window_title(Some("  \u{202E}\n ")), "Noise");
        assert_eq!(window_title(Some("After Hours")), "After Hours · Noise");
        assert_eq!(
            window_title(Some("Bad\r\n\u{202E}Title")),
            "Bad Title · Noise"
        );
        let long = "A".repeat(120);
        let expected = format!("{} · Noise", "A".repeat(80));
        assert_eq!(window_title(Some(&long)), expected);
    }
}
