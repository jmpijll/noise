//! Host-side @mention extraction (UX work package 4).
//!
//! Mention counts are kept by the host, never taken from a client, so the
//! host reads every stored body (on send and again on edit) with the same
//! rules as the client parser (`src/browser/chat.mjs`, `parseMarkdown`):
//!
//! - The body is split into lines on `\n` only (`\r\n` counts as `\n`).
//!   Fenced code (```` ``` ```` lines, also inside quotes) and one-line
//!   fences are code. Quotes (up to depth 6) and list items are read like
//!   paragraphs; a paragraph's lines are joined, so a code span may cross
//!   lines.
//! - Inline: `\` escapes, code spans (backtick runs matched by length),
//!   `<https://…>` autolinks and bar runs (`||`) are tokens, as in `lex()`;
//!   spoilers pair as in `pairSpoilers()` and wrap blocks and frames as in
//!   `buildTree()`; each frame is scanned on its own and is an atom in the
//!   one around it (a mention inside a spoiler counts: it is still a
//!   mention, and a count shows no content).
//! - In each text piece, a bare `http(s)://` URL is a link and its text is
//!   not read for mentions; `:shortcodes:` are skipped; `@` starts a mention
//!   when the character before it is not a letter, digit or `_` and a member
//!   name follows, compared case-insensitively, longest name first, and not
//!   followed by a letter, digit, `_` or `-`. Emphasis runs go through the
//!   client's delimiter stack, since an open `*` or `~~` ends a bare URL
//!   (`closerIn`): `*https://x/a*(@Jamie)` mentions Jamie.
//!
//! The client works on UTF-16 strings, and so does this where it matters:
//! a word character is judged on one UTF-16 unit (a character outside the
//! BMP, a surrogate pair there, is never one: `a𐐀@Jamie` mentions Jamie on
//! both sides), from the client regex's own BMP table; the name window (64)
//! and a URL's body (2100) and length (2048) are counted in UTF-16 units.
//! URLs are checked with the WHATWG URL parser (the `url` crate), as the
//! client's `new URL` does: `http://192.168.1.999/@Jamie` is no link, so it
//! mentions Jamie. Where the two URL parsers could still differ (their IDNA
//! data), the shared fixture and the differential fuzz are the check.

use std::collections::{HashMap, HashSet};

const MAX_DEPTH: usize = 6;
const TABLE_ROWS: usize = 50;
const TABLE_COLS: usize = 12;
const MAX_URL: usize = 2048;
const MAX_LINK_LABEL: usize = 256;
const MAX_LINK_PARENS: usize = 8;
const URL_BODY_MAX: usize = 2100;
/// Characters after `@` that a name is compared with (the client's window).
const NAME_WINDOW: usize = 64;
/// At most this many distinct names count per message.
pub const MAX_MENTIONS_PER_MESSAGE: usize = 50;
const ESCAPABLE: &str = "\\`*_~|>#-+.!()[]{}<@:";

/// The names of `names` that `body` mentions, each once, in the order they
/// first appear. `names` is every member's display name, as the client
/// passes them; blank and duplicate names are ignored.
pub fn mentioned<S: AsRef<str>>(body: &str, names: &[S]) -> Vec<String> {
    if !body.contains('@') {
        return Vec::new();
    }
    // First occurrence of each name, in the given order (a set, not a
    // linear search per name: a server's whole member list comes through).
    let mut seen: HashSet<&str> = HashSet::with_capacity(names.len());
    let mut list: Vec<&str> = Vec::with_capacity(names.len());
    for name in names {
        let name = name.as_ref();
        if !name.trim().is_empty() && seen.insert(name) {
            list.push(name);
        }
    }
    if list.is_empty() {
        return Vec::new();
    }
    // Longest first, keeping the given order among equals (the client's
    // stable sort by length).
    list.sort_by_key(|n| std::cmp::Reverse(n.chars().count()));
    let matcher = Matcher::new(&list);
    let src: Vec<char> = body.replace("\r\n", "\n").chars().collect();
    let (blocks, mut st) = lex_document(&src);
    let closes = pair_spoilers(&mut st);
    let mut walk = Walk {
        bars: &st.bars,
        closes: &closes,
        active: Vec::new(),
        m: &matcher,
        found: Found::default(),
        visible: None,
        summary: false,
    };
    walk.seq(&blocks, 0, 0, 0);
    walk.found.names.into_iter().map(|i| list[i].to_owned()).collect()
}

/// What a message shows before any spoiler is revealed (the client's
/// `visibleText`, as search needs it): its text outside spoilers, code
/// included, and whether that visible part holds code or a link. Spoiler
/// payloads are never in `text`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Visible {
    pub text: String,
    pub code: bool,
    pub link: bool,
    /// The fenced code blocks that show (one-line fences included; at the
    /// top level and in quotes, never in a spoiler): the client's code
    /// blocks outside spoiler blocks, as search's `codeBlocks` finds them.
    pub blocks: Vec<CodeBlock>,
    /// The links that show (the client's `visibleLinks`: not in code, not
    /// in a spoiler), by address: bare URLs and `<…>` autolinks.
    pub links: Vec<String>,
}

/// A fenced code block of [`Visible`]: where its text is in
/// [`Visible::text`] (bytes, `start..end`) and how many lines it has (the
/// client's `lineCount`: trailing line breaks left out, an empty block 1).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CodeBlock {
    pub start: usize,
    pub end: usize,
    pub lines: usize,
}

/// What shows in place of a concealed spoiler (the client's `CONCEALED`).
const CONCEALED: &str = "▒▒▒▒▒";

impl Visible {
    fn conceal(&mut self) {
        self.text.push_str(CONCEALED);
    }

    fn end_block(&mut self) {
        self.text.push('\n');
    }
}

/// The visible text of `body`, with the same lexer, spoiler pairing and
/// block wrapping as [`mentioned`] (the client's `lex`, `pairSpoilers` and
/// `buildTree`): a piece shows when no spoiler wraps its block and no
/// spoiler frame is open around it.
pub fn visible(body: &str) -> Visible {
    visible_with(body, true)
}

/// [`visible`] for the search index: the text and whether it shows code or
/// a link, without the summary's code blocks and link addresses (WP14),
/// which the index never reads.
pub fn visible_for_index(body: &str) -> Visible {
    visible_with(body, false)
}

fn visible_with(body: &str, summary: bool) -> Visible {
    let matcher = Matcher::new(&[]);
    let src: Vec<char> = body.replace("\r\n", "\n").chars().collect();
    let (blocks, mut st) = lex_document(&src);
    let closes = pair_spoilers(&mut st);
    let mut walk = Walk {
        bars: &st.bars,
        closes: &closes,
        active: Vec::new(),
        m: &matcher,
        found: Found {
            keep_urls: summary,
            ..Found::default()
        },
        visible: Some(Visible::default()),
        summary,
    };
    walk.seq(&blocks, 0, 0, 0);
    let mut out = walk.visible.unwrap_or_default();
    out.text.truncate(out.text.trim_end_matches(js_space).len());
    let len = out.text.len();
    for b in &mut out.blocks {
        b.start = b.start.min(len);
        b.end = b.end.min(len);
    }
    out
}

#[derive(Default)]
struct Found {
    names: Vec<usize>,
    /// Bare URLs that link.
    links: usize,
    /// Their addresses, kept only for [`visible`] (`keep_urls`).
    urls: Vec<String>,
    keep_urls: bool,
}

impl Found {
    fn add(&mut self, i: usize) {
        if !self.names.contains(&i) && self.names.len() < MAX_MENTIONS_PER_MESSAGE {
            self.names.push(i);
        }
    }
}

/// Names by their lower-case form, for one lookup per `@` and length.
struct Matcher {
    by_lower: HashMap<String, Vec<usize>>,
    byte_lens: Vec<usize>,
    char_lens: Vec<usize>,
}

impl Matcher {
    fn new(names: &[&str]) -> Self {
        let mut by_lower: HashMap<String, Vec<usize>> = HashMap::new();
        let mut byte_lens = Vec::new();
        for (i, n) in names.iter().enumerate() {
            let lower = n.to_lowercase();
            if !byte_lens.contains(&lower.len()) {
                byte_lens.push(lower.len());
            }
            by_lower.entry(lower).or_default().push(i);
        }
        Self {
            by_lower,
            byte_lens,
            char_lens: names.iter().map(|n| n.chars().count()).collect(),
        }
    }

    /// The name mentioned at `src[at]` (an `@`): the first in list order whose
    /// lower-case form starts the lower-cased window and whose end is a word
    /// edge in `src`.
    fn at(&self, src: &[char], at: usize) -> Option<usize> {
        let end = at + 1 + units_prefix(&src[at + 1..], NAME_WINDOW);
        let window: String = src[at + 1..end].iter().collect::<String>().to_lowercase();
        let mut best: Option<usize> = None;
        for &len in &self.byte_lens {
            if len > window.len() || !window.is_char_boundary(len) {
                continue;
            }
            let Some(hits) = self.by_lower.get(&window[..len]) else {
                continue;
            };
            for &i in hits {
                let after = src.get(at + 1 + self.char_lens[i]).copied();
                if after.is_some_and(name_char) || best.is_some_and(|b| b < i) {
                    continue;
                }
                best = Some(i);
            }
        }
        best
    }
}

// ------------------------------------------------------------ characters

/// JavaScript's `\s`.
fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n'
            | '\u{0b}'
            | '\u{0c}'
            | '\r'
            | ' '
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

/// The client's `WORD` (`[\p{L}\p{N}_]`) as the client applies it: to one
/// UTF-16 unit, so a character outside the BMP (a surrogate pair there) is
/// never a word character, letter or digit alike.
fn word(c: char) -> bool {
    let Ok(unit) = u16::try_from(u32::from(c)) else {
        return false;
    };
    WORD_BMP
        .binary_search_by(|&(lo, hi)| {
            if hi < unit {
                std::cmp::Ordering::Less
            } else if lo > unit {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// The BMP code points the client's `/[\p{L}\p{N}_]/u` matches (its
/// JavaScript engine's Unicode data), as inclusive ranges. Generated from
/// that regex; scripts/test-chat.mjs checks every BMP code point against it.
#[rustfmt::skip]
const WORD_BMP: &[(u16, u16)] = &[
    (0x0030, 0x0039), (0x0041, 0x005A), (0x005F, 0x005F), (0x0061, 0x007A), (0x00AA, 0x00AA),
    (0x00B2, 0x00B3), (0x00B5, 0x00B5), (0x00B9, 0x00BA), (0x00BC, 0x00BE), (0x00C0, 0x00D6),
    (0x00D8, 0x00F6), (0x00F8, 0x02C1), (0x02C6, 0x02D1), (0x02E0, 0x02E4), (0x02EC, 0x02EC),
    (0x02EE, 0x02EE), (0x0370, 0x0374), (0x0376, 0x0377), (0x037A, 0x037D), (0x037F, 0x037F),
    (0x0386, 0x0386), (0x0388, 0x038A), (0x038C, 0x038C), (0x038E, 0x03A1), (0x03A3, 0x03F5),
    (0x03F7, 0x0481), (0x048A, 0x052F), (0x0531, 0x0556), (0x0559, 0x0559), (0x0560, 0x0588),
    (0x05D0, 0x05EA), (0x05EF, 0x05F2), (0x0620, 0x064A), (0x0660, 0x0669), (0x066E, 0x066F),
    (0x0671, 0x06D3), (0x06D5, 0x06D5), (0x06E5, 0x06E6), (0x06EE, 0x06FC), (0x06FF, 0x06FF),
    (0x0710, 0x0710), (0x0712, 0x072F), (0x074D, 0x07A5), (0x07B1, 0x07B1), (0x07C0, 0x07EA),
    (0x07F4, 0x07F5), (0x07FA, 0x07FA), (0x0800, 0x0815), (0x081A, 0x081A), (0x0824, 0x0824),
    (0x0828, 0x0828), (0x0840, 0x0858), (0x0860, 0x086A), (0x0870, 0x0887), (0x0889, 0x088F),
    (0x08A0, 0x08C9), (0x0904, 0x0939), (0x093D, 0x093D), (0x0950, 0x0950), (0x0958, 0x0961),
    (0x0966, 0x096F), (0x0971, 0x0980), (0x0985, 0x098C), (0x098F, 0x0990), (0x0993, 0x09A8),
    (0x09AA, 0x09B0), (0x09B2, 0x09B2), (0x09B6, 0x09B9), (0x09BD, 0x09BD), (0x09CE, 0x09CE),
    (0x09DC, 0x09DD), (0x09DF, 0x09E1), (0x09E6, 0x09F1), (0x09F4, 0x09F9), (0x09FC, 0x09FC),
    (0x0A05, 0x0A0A), (0x0A0F, 0x0A10), (0x0A13, 0x0A28), (0x0A2A, 0x0A30), (0x0A32, 0x0A33),
    (0x0A35, 0x0A36), (0x0A38, 0x0A39), (0x0A59, 0x0A5C), (0x0A5E, 0x0A5E), (0x0A66, 0x0A6F),
    (0x0A72, 0x0A74), (0x0A85, 0x0A8D), (0x0A8F, 0x0A91), (0x0A93, 0x0AA8), (0x0AAA, 0x0AB0),
    (0x0AB2, 0x0AB3), (0x0AB5, 0x0AB9), (0x0ABD, 0x0ABD), (0x0AD0, 0x0AD0), (0x0AE0, 0x0AE1),
    (0x0AE6, 0x0AEF), (0x0AF9, 0x0AF9), (0x0B05, 0x0B0C), (0x0B0F, 0x0B10), (0x0B13, 0x0B28),
    (0x0B2A, 0x0B30), (0x0B32, 0x0B33), (0x0B35, 0x0B39), (0x0B3D, 0x0B3D), (0x0B5C, 0x0B5D),
    (0x0B5F, 0x0B61), (0x0B66, 0x0B6F), (0x0B71, 0x0B77), (0x0B83, 0x0B83), (0x0B85, 0x0B8A),
    (0x0B8E, 0x0B90), (0x0B92, 0x0B95), (0x0B99, 0x0B9A), (0x0B9C, 0x0B9C), (0x0B9E, 0x0B9F),
    (0x0BA3, 0x0BA4), (0x0BA8, 0x0BAA), (0x0BAE, 0x0BB9), (0x0BD0, 0x0BD0), (0x0BE6, 0x0BF2),
    (0x0C05, 0x0C0C), (0x0C0E, 0x0C10), (0x0C12, 0x0C28), (0x0C2A, 0x0C39), (0x0C3D, 0x0C3D),
    (0x0C58, 0x0C5A), (0x0C5C, 0x0C5D), (0x0C60, 0x0C61), (0x0C66, 0x0C6F), (0x0C78, 0x0C7E),
    (0x0C80, 0x0C80), (0x0C85, 0x0C8C), (0x0C8E, 0x0C90), (0x0C92, 0x0CA8), (0x0CAA, 0x0CB3),
    (0x0CB5, 0x0CB9), (0x0CBD, 0x0CBD), (0x0CDC, 0x0CDE), (0x0CE0, 0x0CE1), (0x0CE6, 0x0CEF),
    (0x0CF1, 0x0CF2), (0x0D04, 0x0D0C), (0x0D0E, 0x0D10), (0x0D12, 0x0D3A), (0x0D3D, 0x0D3D),
    (0x0D4E, 0x0D4E), (0x0D54, 0x0D56), (0x0D58, 0x0D61), (0x0D66, 0x0D78), (0x0D7A, 0x0D7F),
    (0x0D85, 0x0D96), (0x0D9A, 0x0DB1), (0x0DB3, 0x0DBB), (0x0DBD, 0x0DBD), (0x0DC0, 0x0DC6),
    (0x0DE6, 0x0DEF), (0x0E01, 0x0E30), (0x0E32, 0x0E33), (0x0E40, 0x0E46), (0x0E50, 0x0E59),
    (0x0E81, 0x0E82), (0x0E84, 0x0E84), (0x0E86, 0x0E8A), (0x0E8C, 0x0EA3), (0x0EA5, 0x0EA5),
    (0x0EA7, 0x0EB0), (0x0EB2, 0x0EB3), (0x0EBD, 0x0EBD), (0x0EC0, 0x0EC4), (0x0EC6, 0x0EC6),
    (0x0ED0, 0x0ED9), (0x0EDC, 0x0EDF), (0x0F00, 0x0F00), (0x0F20, 0x0F33), (0x0F40, 0x0F47),
    (0x0F49, 0x0F6C), (0x0F88, 0x0F8C), (0x1000, 0x102A), (0x103F, 0x1049), (0x1050, 0x1055),
    (0x105A, 0x105D), (0x1061, 0x1061), (0x1065, 0x1066), (0x106E, 0x1070), (0x1075, 0x1081),
    (0x108E, 0x108E), (0x1090, 0x1099), (0x10A0, 0x10C5), (0x10C7, 0x10C7), (0x10CD, 0x10CD),
    (0x10D0, 0x10FA), (0x10FC, 0x1248), (0x124A, 0x124D), (0x1250, 0x1256), (0x1258, 0x1258),
    (0x125A, 0x125D), (0x1260, 0x1288), (0x128A, 0x128D), (0x1290, 0x12B0), (0x12B2, 0x12B5),
    (0x12B8, 0x12BE), (0x12C0, 0x12C0), (0x12C2, 0x12C5), (0x12C8, 0x12D6), (0x12D8, 0x1310),
    (0x1312, 0x1315), (0x1318, 0x135A), (0x1369, 0x137C), (0x1380, 0x138F), (0x13A0, 0x13F5),
    (0x13F8, 0x13FD), (0x1401, 0x166C), (0x166F, 0x167F), (0x1681, 0x169A), (0x16A0, 0x16EA),
    (0x16EE, 0x16F8), (0x1700, 0x1711), (0x171F, 0x1731), (0x1740, 0x1751), (0x1760, 0x176C),
    (0x176E, 0x1770), (0x1780, 0x17B3), (0x17D7, 0x17D7), (0x17DC, 0x17DC), (0x17E0, 0x17E9),
    (0x17F0, 0x17F9), (0x1810, 0x1819), (0x1820, 0x1878), (0x1880, 0x1884), (0x1887, 0x18A8),
    (0x18AA, 0x18AA), (0x18B0, 0x18F5), (0x1900, 0x191E), (0x1946, 0x196D), (0x1970, 0x1974),
    (0x1980, 0x19AB), (0x19B0, 0x19C9), (0x19D0, 0x19DA), (0x1A00, 0x1A16), (0x1A20, 0x1A54),
    (0x1A80, 0x1A89), (0x1A90, 0x1A99), (0x1AA7, 0x1AA7), (0x1B05, 0x1B33), (0x1B45, 0x1B4C),
    (0x1B50, 0x1B59), (0x1B83, 0x1BA0), (0x1BAE, 0x1BE5), (0x1C00, 0x1C23), (0x1C40, 0x1C49),
    (0x1C4D, 0x1C7D), (0x1C80, 0x1C8A), (0x1C90, 0x1CBA), (0x1CBD, 0x1CBF), (0x1CE9, 0x1CEC),
    (0x1CEE, 0x1CF3), (0x1CF5, 0x1CF6), (0x1CFA, 0x1CFA), (0x1D00, 0x1DBF), (0x1E00, 0x1F15),
    (0x1F18, 0x1F1D), (0x1F20, 0x1F45), (0x1F48, 0x1F4D), (0x1F50, 0x1F57), (0x1F59, 0x1F59),
    (0x1F5B, 0x1F5B), (0x1F5D, 0x1F5D), (0x1F5F, 0x1F7D), (0x1F80, 0x1FB4), (0x1FB6, 0x1FBC),
    (0x1FBE, 0x1FBE), (0x1FC2, 0x1FC4), (0x1FC6, 0x1FCC), (0x1FD0, 0x1FD3), (0x1FD6, 0x1FDB),
    (0x1FE0, 0x1FEC), (0x1FF2, 0x1FF4), (0x1FF6, 0x1FFC), (0x2070, 0x2071), (0x2074, 0x2079),
    (0x207F, 0x2089), (0x2090, 0x209C), (0x2102, 0x2102), (0x2107, 0x2107), (0x210A, 0x2113),
    (0x2115, 0x2115), (0x2119, 0x211D), (0x2124, 0x2124), (0x2126, 0x2126), (0x2128, 0x2128),
    (0x212A, 0x212D), (0x212F, 0x2139), (0x213C, 0x213F), (0x2145, 0x2149), (0x214E, 0x214E),
    (0x2150, 0x2189), (0x2460, 0x249B), (0x24EA, 0x24FF), (0x2776, 0x2793), (0x2C00, 0x2CE4),
    (0x2CEB, 0x2CEE), (0x2CF2, 0x2CF3), (0x2CFD, 0x2CFD), (0x2D00, 0x2D25), (0x2D27, 0x2D27),
    (0x2D2D, 0x2D2D), (0x2D30, 0x2D67), (0x2D6F, 0x2D6F), (0x2D80, 0x2D96), (0x2DA0, 0x2DA6),
    (0x2DA8, 0x2DAE), (0x2DB0, 0x2DB6), (0x2DB8, 0x2DBE), (0x2DC0, 0x2DC6), (0x2DC8, 0x2DCE),
    (0x2DD0, 0x2DD6), (0x2DD8, 0x2DDE), (0x2E2F, 0x2E2F), (0x3005, 0x3007), (0x3021, 0x3029),
    (0x3031, 0x3035), (0x3038, 0x303C), (0x3041, 0x3096), (0x309D, 0x309F), (0x30A1, 0x30FA),
    (0x30FC, 0x30FF), (0x3105, 0x312F), (0x3131, 0x318E), (0x3192, 0x3195), (0x31A0, 0x31BF),
    (0x31F0, 0x31FF), (0x3220, 0x3229), (0x3248, 0x324F), (0x3251, 0x325F), (0x3280, 0x3289),
    (0x32B1, 0x32BF), (0x3400, 0x4DBF), (0x4E00, 0xA48C), (0xA4D0, 0xA4FD), (0xA500, 0xA60C),
    (0xA610, 0xA62B), (0xA640, 0xA66E), (0xA67F, 0xA69D), (0xA6A0, 0xA6EF), (0xA717, 0xA71F),
    (0xA722, 0xA788), (0xA78B, 0xA7DC), (0xA7F1, 0xA801), (0xA803, 0xA805), (0xA807, 0xA80A),
    (0xA80C, 0xA822), (0xA830, 0xA835), (0xA840, 0xA873), (0xA882, 0xA8B3), (0xA8D0, 0xA8D9),
    (0xA8F2, 0xA8F7), (0xA8FB, 0xA8FB), (0xA8FD, 0xA8FE), (0xA900, 0xA925), (0xA930, 0xA946),
    (0xA960, 0xA97C), (0xA984, 0xA9B2), (0xA9CF, 0xA9D9), (0xA9E0, 0xA9E4), (0xA9E6, 0xA9FE),
    (0xAA00, 0xAA28), (0xAA40, 0xAA42), (0xAA44, 0xAA4B), (0xAA50, 0xAA59), (0xAA60, 0xAA76),
    (0xAA7A, 0xAA7A), (0xAA7E, 0xAAAF), (0xAAB1, 0xAAB1), (0xAAB5, 0xAAB6), (0xAAB9, 0xAABD),
    (0xAAC0, 0xAAC0), (0xAAC2, 0xAAC2), (0xAADB, 0xAADD), (0xAAE0, 0xAAEA), (0xAAF2, 0xAAF4),
    (0xAB01, 0xAB06), (0xAB09, 0xAB0E), (0xAB11, 0xAB16), (0xAB20, 0xAB26), (0xAB28, 0xAB2E),
    (0xAB30, 0xAB5A), (0xAB5C, 0xAB69), (0xAB70, 0xABE2), (0xABF0, 0xABF9), (0xAC00, 0xD7A3),
    (0xD7B0, 0xD7C6), (0xD7CB, 0xD7FB), (0xF900, 0xFA6D), (0xFA70, 0xFAD9), (0xFB00, 0xFB06),
    (0xFB13, 0xFB17), (0xFB1D, 0xFB1D), (0xFB1F, 0xFB28), (0xFB2A, 0xFB36), (0xFB38, 0xFB3C),
    (0xFB3E, 0xFB3E), (0xFB40, 0xFB41), (0xFB43, 0xFB44), (0xFB46, 0xFBB1), (0xFBD3, 0xFD3D),
    (0xFD50, 0xFD8F), (0xFD92, 0xFDC7), (0xFDF0, 0xFDFB), (0xFE70, 0xFE74), (0xFE76, 0xFEFC),
    (0xFF10, 0xFF19), (0xFF21, 0xFF3A), (0xFF41, 0xFF5A), (0xFF66, 0xFFBE), (0xFFC2, 0xFFC7),
    (0xFFCA, 0xFFCF), (0xFFD2, 0xFFD7), (0xFFDA, 0xFFDC),
];

/// How many of `s`'s first characters fit in `max` UTF-16 units (the
/// client's string lengths).
fn units_prefix(s: &[char], max: usize) -> usize {
    let mut units = 0;
    s.iter()
        .take_while(|c| {
            units += c.len_utf16();
            units <= max
        })
        .count()
}

/// What may not follow a mentioned name: `[\p{L}\p{N}_-]`.
fn name_char(c: char) -> bool {
    word(c) || c == '-'
}

fn url_char(c: char) -> bool {
    !js_space(c) && !matches!(c, '<' | '>' | '"' | '\'' | '`')
}

fn starts_with(src: &[char], at: usize, s: &str) -> bool {
    let mut i = at;
    for c in s.chars() {
        if src.get(i) != Some(&c) {
            return false;
        }
        i += 1;
    }
    true
}

/// `http://` or `https://` at `at`: its length.
fn scheme_at(src: &[char], at: usize) -> Option<usize> {
    if starts_with(src, at, "https://") {
        Some(8)
    } else if starts_with(src, at, "http://") {
        Some(7)
    } else {
        None
    }
}

fn utf16_len(s: &[char]) -> usize {
    s.iter().map(|c| c.len_utf16()).sum()
}

// ----------------------------------------------------------------- lines

#[derive(Clone, Copy)]
struct Line<'a> {
    s: &'a [char],
    at: usize,
    top: bool,
}

fn split_lines(src: &[char]) -> Vec<Line<'_>> {
    let mut lines = Vec::new();
    let mut at = 0;
    loop {
        match src[at..].iter().position(|&c| c == '\n') {
            Some(n) => {
                lines.push(Line {
                    s: &src[at..at + n],
                    at,
                    top: true,
                });
                at += n + 1;
            }
            None => {
                lines.push(Line {
                    s: &src[at..],
                    at,
                    top: true,
                });
                return lines;
            }
        }
    }
}

fn filled(s: &[char]) -> bool {
    s.iter().any(|&c| c != ' ' && c != '\t')
}

fn only_space_tab(s: &[char]) -> bool {
    s.iter().all(|&c| c == ' ' || c == '\t')
}

/// Up to `max` leading spaces, then the rest.
fn indent(s: &[char], max: usize) -> usize {
    s.iter().take(max).take_while(|&&c| c == ' ').count()
}

/// `^ {0,3}```([A-Za-z0-9_+#.-]{0,24})[ \t]*$`
fn fence(s: &[char]) -> bool {
    let i = indent(s, 3);
    if !starts_with(s, i, "```") {
        return false;
    }
    let lang = s[i + 3..]
        .iter()
        .take_while(|&&c| c.is_ascii_alphanumeric() || "_+#.-".contains(c))
        .count();
    lang <= 24 && only_space_tab(&s[i + 3 + lang..])
}

/// `^ {0,3}```[ \t]*$`
fn fence_close(s: &[char]) -> bool {
    let i = indent(s, 3);
    starts_with(s, i, "```") && only_space_tab(&s[i + 3..])
}

/// `^ {0,3}```([^`]+)```[ \t]*$`
fn one_line_fence(s: &[char]) -> bool {
    let i = indent(s, 3);
    if !starts_with(s, i, "```") {
        return false;
    }
    let body = s[i + 3..].iter().take_while(|&&c| c != '`').count();
    let close = i + 3 + body;
    body > 0 && starts_with(s, close, "```") && only_space_tab(&s[close + 3..])
}

/// `^[ \t]*\|\|[ \t]*$`
fn bar_line(s: &[char]) -> bool {
    let i = s.iter().take_while(|&&c| c == ' ' || c == '\t').count();
    starts_with(s, i, "||") && only_space_tab(&s[i + 2..])
}

/// `^ {0,3}> ?(.*)$`: where the quoted text starts.
fn quote(s: &[char]) -> Option<usize> {
    let i = indent(s, 3);
    if s.get(i) != Some(&'>') {
        return None;
    }
    Some(if s.get(i + 1) == Some(&' ') { i + 2 } else { i + 1 })
}

/// Indent, ordered, where the item text starts.
fn list_item(s: &[char], legacy: bool) -> Option<(usize, bool, usize)> {
    let pad = if legacy {
        indent(s, 6)
    } else {
        s.iter().take(24).take_while(|&&c| matches!(c, ' ' | '\t')).count()
    };
    let mut i = pad;
    let ordered = match s.get(i) {
        Some('-' | '*' | '•') => {
            i += 1;
            false
        }
        Some(c) if c.is_ascii_digit() => {
            let digits = s[i..].iter().take_while(|c| c.is_ascii_digit()).count();
            if digits > 9 || !matches!(s.get(i + digits), Some('.' | ')')) {
                return None;
            }
            i += digits + 1;
            true
        }
        _ => return None,
    };
    let gap = s[i..].iter().take_while(|&&c| c == ' ' || c == '\t').count();
    if gap == 0 {
        return None;
    }
    Some((pad, ordered, i + gap))
}

fn heading(s: &[char]) -> Option<usize> {
    let i = indent(s, 3);
    let n = if starts_with(s, i, "-#") {
        2
    } else {
        s[i..].iter().take(3).take_while(|&&c| c == '#').count()
    };
    let gap = s[i + n..].iter().take_while(|&&c| matches!(c, ' ' | '\t')).count();
    (n > 0 && gap > 0 && i + n + gap < s.len()).then_some(i + n + gap)
}

fn table_columns(s: &[char]) -> Option<usize> {
    let mut cols = s.split(|&c| c == '|').peekable();
    if cols.peek().is_some_and(|c| !filled(c)) {
        cols.next();
    }
    let mut count = 0;
    while let Some(c) = cols.next() {
        if !filled(c) && cols.peek().is_none() {
            break;
        }
        let mut start = c.iter().take_while(|&&c| matches!(c, ' ' | '\t')).count();
        if c.get(start) == Some(&':') {
            start += 1;
        }
        let n = c[start..].iter().take_while(|&&c| c == '-').count();
        let end = start + n + usize::from(c.get(start + n) == Some(&':'));
        count += 1;
        if count > TABLE_COLS || n == 0 || !only_space_tab(&c[end..]) {
            return None;
        }
    }
    (count >= 2).then_some(count)
}

// ----------------------------------------------------------------- lexer

enum Tok {
    Text(Vec<char>),
    Esc(char),
    /// A code span's text.
    Code(Vec<char>, Vec<char>),
    /// An autolink's address.
    Link(Vec<char>),
    Bar(usize),
    Pipe,
    Task,
}

struct Bar {
    pos: usize,
    at: usize,
    line: usize,
    len: usize,
    open: bool,
    close: bool,
    block: bool,
    ops: Vec<Op>,
}

#[derive(Clone, Copy, PartialEq)]
enum Op {
    Text(usize),
    Open(usize),
    Close(usize),
}

#[derive(Default)]
struct Lexer {
    pos: usize,
    last_solid: Option<usize>,
    bars: Vec<Bar>,
    legacy: bool,
    disclosure: bool,
}

/// The client's blocks, as far as mentions and visible text need them
/// (code blocks hold no mentions and wrap nothing): each knows the position
/// of its last token, which decides whether a spoiler wraps it whole
/// (`buildTree`).
enum Block {
    Para(Vec<Tok>, usize),
    List(Vec<(Vec<Tok>, usize)>, usize),
    Table(Vec<Vec<Vec<Tok>>>, usize),
    Rule(usize),
    Quote(Vec<Block>, usize),
    Bar(usize, usize),
    /// A fenced or one-line code block's text.
    Code(Vec<char>, usize),
}

impl Block {
    fn last(&self) -> usize {
        match self {
            Block::Para(_, last)
            | Block::List(_, last)
            | Block::Table(_, last)
            | Block::Rule(last)
            | Block::Quote(_, last)
            | Block::Bar(_, last)
            | Block::Code(_, last) => *last,
        }
    }
}

impl Lexer {
    fn solid(&mut self) -> usize {
        let pos = self.pos;
        self.pos += 1;
        self.last_solid = Some(pos);
        pos
    }
}

// A new block boundary can change which backticks match. Extracting a
// summary can also remove the tag next to an old spoiler opener.
fn lex_document(src: &[char]) -> (Vec<Block>, Lexer) {
    let lines = split_lines(src);
    let read = |legacy| {
        let mut st = Lexer {
            legacy,
            ..Lexer::default()
        };
        (lex_blocks(&lines, 0, &mut st), st)
    };
    let doc = read(false);
    if src.windows(2).any(|s| s == ['|', '|'])
        && (doc.1.disclosure || src.contains(&'`') || src.windows(3).any(|s| s == ['>', '>', '>']))
    {
        let old = read(true);
        let same = |b: &Bar| (b.at, b.open, b.close, b.block);
        // A trailing bare || protects no text. It must not switch all
        // previous headings back to the legacy paragraph grammar.
        let protected_text = old.1.bars.iter().any(|b| {
            (b.block || b.open) && old.1.last_solid.is_some_and(|last| b.pos < last)
        });
        if protected_text && old.1.bars.iter().map(same).ne(doc.1.bars.iter().map(same)) {
            return old;
        }
    }
    doc
}

// Only single pipes become separators. A rejected row leaves no tokens or
// bars behind, so the normal paragraph lexer can read it exactly once.
fn table_row(line: &Line<'_>, cols: usize, st: &mut Lexer) -> Option<Vec<Vec<Tok>>> {
    let s = line.s;
    if !s.contains(&'|')
        || bar_line(s)
        || quote(s).is_some()
        || list_item(s, false).is_some()
        || heading(s).is_some()
        || one_line_fence(s)
    {
        return None;
    }
    let (pos, last, bars) = (st.pos, st.last_solid, st.bars.len());
    let mut cells = vec![vec![]];
    for t in lex_inline(&[line], st, true) {
        if matches!(t, Tok::Pipe) {
            cells.push(vec![]);
        } else {
            cells.last_mut().unwrap().push(t);
        }
    }
    for cell in &mut cells {
        if let Some(Tok::Text(v)) = cell.first_mut() {
            let n = v.iter().take_while(|&&c| matches!(c, ' ' | '\t')).count();
            v.drain(..n);
        }
        if let Some(Tok::Text(v)) = cell.last_mut() {
            while matches!(v.last(), Some(' ' | '\t')) {
                v.pop();
            }
        }
    }
    let blank = |v: &Vec<Tok>| v.is_empty() || matches!(v.as_slice(), [Tok::Text(s)] if s.is_empty());
    if cells.first().is_some_and(blank) {
        cells.remove(0);
    }
    if cells.last().is_some_and(blank) {
        cells.pop();
    }
    if cells.len() == cols {
        return Some(cells);
    }
    st.pos = pos;
    st.last_solid = last;
    st.bars.truncate(bars);
    None
}

fn tag_eq(s: &[char], tag: &str) -> bool {
    s.len() == tag.len() && s.iter().zip(tag.chars()).all(|(a, b)| a.eq_ignore_ascii_case(&b))
}

fn summary_line(s: &[char]) -> Option<&[char]> {
    let (a, z) = ("<summary>".len(), "</summary>".len());
    (s.len() >= a + z && tag_eq(&s[..a], "<summary>") && tag_eq(&s[s.len() - z..], "</summary>"))
        .then(|| &s[a..s.len() - z])
}

/// Standalone details can hold several blocks. Ignore apparent edges
/// inside fences and keep unmatched openers in the paragraph as typed.
fn detail_lines(lines: &[Line<'_>]) -> HashMap<usize, usize> {
    let mut pairs = HashMap::new();
    if !lines.iter().any(|l| tag_eq(l.s, "</details>")) {
        return pairs;
    }
    let mut stack = Vec::new();
    let mut fenced = false;
    for (i, l) in lines.iter().enumerate() {
        let s = l.s;
        if if fenced { fence_close(s) } else { fence(s) } {
            fenced = !fenced;
            continue;
        }
        if fenced || s.first() != Some(&'<') {
            continue;
        }
        let a = "<details>".len();
        if s.len() >= a && tag_eq(&s[..a], "<details>") && (s.len() == a || summary_line(&s[a..]).is_some()) {
            stack.push(i);
        } else if tag_eq(s, "</details>")
            && let Some(start) = stack.pop()
        {
            pairs.insert(start, i);
        }
    }
    pairs
}

fn lex_blocks(lines: &[Line<'_>], depth: usize, st: &mut Lexer) -> Vec<Block> {
    let mut blocks = Vec::new();
    let details = if depth < MAX_DEPTH && !st.legacy {
        detail_lines(lines)
    } else {
        HashMap::new()
    };
    let mut para: Vec<&Line<'_>> = Vec::new();
    let flush = |para: &mut Vec<&Line<'_>>, st: &mut Lexer, blocks: &mut Vec<Block>| {
        let mut a = 0;
        let mut z = para.len();
        while a < z && !filled(para[a].s) {
            a += 1;
        }
        while z > a && !filled(para[z - 1].s) {
            z -= 1;
        }
        if a < z {
            let toks = lex_inline(&para[a..z], st, false);
            blocks.push(Block::Para(toks, st.pos - 1));
        }
        para.clear();
    };
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].s;
        if fence(line) {
            flush(&mut para, st, &mut blocks);
            let mut j = i + 1;
            while j < lines.len() && !fence_close(lines[j].s) {
                j += 1;
            }
            let mut text = Vec::new();
            for (n, l) in lines[i + 1..j.min(lines.len())].iter().enumerate() {
                if n > 0 {
                    text.push('\n');
                }
                text.extend_from_slice(l.s);
            }
            blocks.push(Block::Code(text, st.solid()));
            i = j + 1;
            continue;
        }
        if one_line_fence(line) {
            flush(&mut para, st, &mut blocks);
            let start = indent(line, 3) + 3;
            let body = line[start..].iter().take_while(|&&c| c != '`').count();
            blocks.push(Block::Code(line[start..start + body].to_vec(), st.solid()));
            i += 1;
            continue;
        }
        if lines[i].top && bar_line(line) {
            flush(&mut para, st, &mut blocks);
            let pos = st.solid();
            blocks.push(Block::Bar(st.bars.len(), pos));
            st.bars.push(Bar {
                pos,
                at: lines[i].at + line.iter().position(|&c| c == '|').unwrap(),
                line: lines[i].at,
                len: 2,
                open: false,
                close: false,
                block: true,
                ops: Vec::new(),
            });
            i += 1;
            continue;
        }
        if depth < MAX_DEPTH && quote(line).is_some() {
            flush(&mut para, st, &mut blocks);
            let mut inner = Vec::new();
            while i < lines.len() && !fence(lines[i].s) {
                let Some(start) = quote(lines[i].s) else {
                    break;
                };
                let offset = indent(lines[i].s, 3);
                if !st.legacy
                    && starts_with(lines[i].s, offset, ">>>")
                    && matches!(lines[i].s.get(offset + 3), None | Some(' '))
                {
                    let start = (offset + 4).min(lines[i].s.len());
                    inner.push(Line {
                        s: &lines[i].s[start..],
                        at: lines[i].at + start,
                        top: false,
                    });
                    inner.extend_from_slice(&lines[i + 1..]);
                    i = lines.len();
                    break;
                }
                inner.push(Line {
                    s: &lines[i].s[start..],
                    at: lines[i].at + start,
                    top: false,
                });
                i += 1;
            }
            let children = lex_blocks(&inner, depth + 1, st);
            if let Some(last) = children.last().map(Block::last) {
                blocks.push(Block::Quote(children, last));
            }
            continue;
        }
        if !st.legacy {
            if let Some(&end) = details.get(&i) {
                st.disclosure = true;
                flush(&mut para, st, &mut blocks);
                let mut children = Vec::new();
                let prefix = "<details>".len();
                let mut summary = summary_line(&line[prefix..]);
                if summary.is_none() && i + 1 < end {
                    summary = summary_line(lines[i + 1].s);
                    if summary.is_some() {
                        i += 1;
                    }
                }
                if let Some(s) = summary
                    && !s.is_empty()
                {
                    let at = lines[i].at + lines[i].s.len() - "</summary>".len() - s.len();
                    let title = Line { s, at, top: false };
                    let toks = lex_inline(&[&title], st, false);
                    children.push(Block::Para(toks, st.pos - 1));
                }
                children.extend(lex_blocks(&lines[i + 1..end], depth + 1, st));
                // For visible words and mentions, the container is a quote.
                if let Some(last) = children.last().map(Block::last) {
                    blocks.push(Block::Quote(children, last));
                }
                i = end + 1;
                continue;
            }
            if let Some(start) = heading(line) {
                flush(&mut para, st, &mut blocks);
                let title = Line {
                    s: &line[start..],
                    at: lines[i].at + start,
                    top: false,
                };
                let toks = lex_inline(&[&title], st, false);
                blocks.push(Block::Para(toks, st.pos - 1));
                i += 1;
                continue;
            }
            let n = indent(line, 3);
            if starts_with(line, n, "---") && only_space_tab(&line[n + 3..]) {
                flush(&mut para, st, &mut blocks);
                blocks.push(Block::Rule(st.solid()));
                i += 1;
                continue;
            }
            if line.contains(&'|')
                && let Some(cols) = lines.get(i + 1).and_then(|l| table_columns(l.s))
                && table_row(&lines[i], cols, &mut Lexer::default()).is_some()
            {
                flush(&mut para, st, &mut blocks);
                let mut rows = vec![table_row(&lines[i], cols, st).unwrap()];
                i += 2;
                while rows.len() <= TABLE_ROWS && i < lines.len() {
                    let Some(row) = table_row(&lines[i], cols, st) else {
                        break;
                    };
                    rows.push(row);
                    i += 1;
                }
                blocks.push(Block::Table(rows, st.pos - 1));
                continue;
            }
        }
        if (st.legacy || depth < MAX_DEPTH)
            && let Some((base, ordered, start)) = list_item(line, st.legacy)
            && filled(&line[start..])
        {
            flush(&mut para, st, &mut blocks);
            let mut items = Vec::new();
            let mut indents = vec![base];
            while i < lines.len() {
                let s = lines[i].s;
                let Some((indent, o, mut start)) = list_item(s, st.legacy) else {
                    break;
                };
                let pad = if st.legacy { base } else { indent };
                if pad < base || (pad == base && o != ordered) || !filled(&s[start..]) {
                    break;
                }
                while indents.len() > 1 && pad < *indents.last().unwrap() {
                    indents.pop();
                }
                if pad > *indents.last().unwrap() && indents.len() + depth < MAX_DEPTH {
                    indents.push(pad);
                }
                let mut toks = Vec::new();
                if !st.legacy
                    && s.get(start) == Some(&'[')
                    && matches!(s.get(start + 1), Some(' ' | 'x' | 'X'))
                    && s.get(start + 2) == Some(&']')
                    && matches!(s.get(start + 3), None | Some(' ' | '\t'))
                {
                    start += 3;
                    while matches!(s.get(start), Some(' ' | '\t')) {
                        start += 1;
                    }
                    st.solid();
                    toks.push(Tok::Task);
                }
                let item = Line {
                    s: &s[start..],
                    at: lines[i].at + start,
                    top: false,
                };
                toks.extend(lex_inline(&[&item], st, false));
                items.push((toks, indents.len() - 1));
                i += 1;
            }
            blocks.push(Block::List(items, st.pos - 1));
            continue;
        }
        para.push(&lines[i]);
        i += 1;
    }
    flush(&mut para, st, &mut blocks);
    blocks
}

/// Start positions of every backtick run, by run length: the first run of
/// exactly `n` at or after `from`, with a cursor per length (linear).
struct CodeRuns {
    runs: HashMap<usize, Vec<usize>>,
    cursor: HashMap<usize, usize>,
}

impl CodeRuns {
    fn new(src: &[char]) -> Self {
        let mut runs: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut i = 0;
        while i < src.len() {
            if src[i] != '`' {
                i += 1;
                continue;
            }
            let n = src[i..].iter().take_while(|&&c| c == '`').count();
            runs.entry(n).or_default().push(i);
            i += n;
        }
        Self {
            runs,
            cursor: HashMap::new(),
        }
    }

    fn find(&mut self, n: usize, from: usize) -> Option<usize> {
        let list = self.runs.get(&n)?;
        let p = self.cursor.entry(n).or_insert(0);
        while *p < list.len() && list[*p] < from {
            #[cfg(test)]
            count_steps(1);
            *p += 1;
        }
        list.get(*p).copied()
    }
}

fn lex_inline(lines: &[&Line<'_>], st: &mut Lexer, table: bool) -> Vec<Tok> {
    let mut src: Vec<char> = Vec::new();
    for (k, l) in lines.iter().enumerate() {
        if k > 0 {
            src.push('\n');
        }
        src.extend_from_slice(l.s);
    }
    let mut toks = Vec::new();
    let mut buf: Vec<char> = Vec::new();
    let push = |t: Tok, toks: &mut Vec<Tok>, st: &mut Lexer| {
        let pos = st.pos;
        st.pos += 1;
        let solid = match &t {
            Tok::Text(v) => v.iter().any(|&c| !js_space(c)),
            _ => true,
        };
        if solid {
            st.last_solid = Some(pos);
        }
        if let Tok::Bar(i) = t {
            st.bars[i].pos = pos;
        }
        toks.push(t);
    };
    let flush = |buf: &mut Vec<char>, toks: &mut Vec<Tok>, st: &mut Lexer| {
        if !buf.is_empty() {
            push(Tok::Text(std::mem::take(buf)), toks, st);
        }
    };
    #[cfg(test)]
    count_steps(src.len());
    let mut code = None;
    let (mut line, mut line_start) = (0usize, 0usize);
    // The next '>', '<' and white space, found once and reused until passed.
    let (mut gt, mut lt, mut sp): (Option<usize>, Option<usize>, Option<usize>) = (Some(0), Some(0), Some(0));
    let next =
        |from: usize, f: &dyn Fn(char) -> bool| src[from.min(src.len())..].iter().position(|&c| f(c)).map(|p| p + from);
    let mut i = 0;
    while i < src.len() {
        let c = src[i];
        if c == '\\' && i + 1 < src.len() && ESCAPABLE.contains(src[i + 1]) {
            flush(&mut buf, &mut toks, st);
            push(Tok::Esc(src[i + 1]), &mut toks, st);
            i += 2;
            continue;
        }
        if c == '`' {
            let n = src[i..].iter().take_while(|&&c| c == '`').count();
            // Only index multiple runs. A failed lookahead here means
            // there are no more backticks in this paragraph.
            if code.is_none() && src[i + n..].contains(&'`') {
                code = Some(CodeRuns::new(&src));
            }
            if let Some(end) = code.as_mut().and_then(|runs| runs.find(n, i + n)) {
                flush(&mut buf, &mut toks, st);
                let raw = &src[i + n..end];
                let text = if raw.len() >= 3 && raw[0] == ' ' && raw[raw.len() - 1] == ' ' && raw[raw.len() - 2] != ' '
                {
                    &raw[1..raw.len() - 1]
                } else {
                    raw
                };
                push(Tok::Code(text.to_vec(), src[i..end + n].to_vec()), &mut toks, st);
                i = end + n;
                continue;
            }
            buf.extend(std::iter::repeat_n('`', n));
            i += n;
            continue;
        }
        if c == '<' && scheme_at(&src, i + 1).is_some() {
            if gt.is_some_and(|g| g <= i) {
                gt = next(i + 1, &|c| c == '>');
            }
            if lt.is_some_and(|l| l <= i) {
                lt = next(i + 1, &|c| c == '<');
            }
            if sp.is_some_and(|s| s <= i) {
                sp = next(i + 1, &js_space);
            }
            if let Some(g) = gt {
                let ok = g > i
                    && lt.is_none_or(|l| l > g)
                    && sp.is_none_or(|s| s > g)
                    && g - i - 1 <= MAX_URL;
                if ok && safe_href(&src[i + 1..g]) {
                    flush(&mut buf, &mut toks, st);
                    push(Tok::Link(src[i + 1..g].to_vec()), &mut toks, st);
                    i = g + 1;
                    continue;
                }
            }
        }
        if c == '|' && src.get(i + 1) == Some(&'|') {
            let n = src[i..].iter().take_while(|&&c| c == '|').count();
            flush(&mut buf, &mut toks, st);
            while line + 1 < lines.len() && line_start + lines[line].s.len() < i {
                line_start += lines[line].s.len() + 1;
                line += 1;
            }
            let blank = |c: char| matches!(c, ' ' | '\t' | '\n');
            st.bars.push(Bar {
                pos: 0,
                at: lines[line].at + i - line_start,
                line: lines[line].at,
                len: n,
                open: i + n < src.len() && !blank(src[i + n]),
                close: i > 0 && !blank(src[i - 1]),
                block: false,
                ops: Vec::new(),
            });
            let index = st.bars.len() - 1;
            push(Tok::Bar(index), &mut toks, st);
            i += n;
            continue;
        }
        if table && c == '|' {
            flush(&mut buf, &mut toks, st);
            push(Tok::Pipe, &mut toks, st);
            i += 1;
            continue;
        }
        buf.push(c);
        i += 1;
    }
    flush(&mut buf, &mut toks, st);
    toks
}

/// The client's `pairSpoilers`: each bar run gets its ops in order. Returns
/// each spoiler's closing position (`usize::MAX`: never closed).
fn pair_spoilers(st: &mut Lexer) -> Vec<usize> {
    struct Spoiler {
        o: usize,
        c: usize,
        bar: usize,
    }
    let mut spoilers: Vec<Spoiler> = Vec::new();
    let mut block: Option<usize> = None;
    let mut line: Option<usize> = None;
    let mut stack: Vec<usize> = Vec::new();
    let mut unclosed: Vec<usize> = Vec::new();
    for b in 0..st.bars.len() {
        #[cfg(test)]
        count_steps(1);
        let bar = &st.bars[b];
        let (pos, len, is_block, open, close, bar_line) =
            (bar.pos, bar.len, bar.block, bar.open, bar.close, bar.line);
        let mut ops = Vec::new();
        let new = |spoilers: &mut Vec<Spoiler>| {
            spoilers.push(Spoiler {
                o: pos,
                c: usize::MAX,
                bar: b,
            });
            spoilers.len() - 1
        };
        if is_block {
            match block.take() {
                Some(s) => {
                    spoilers[s].c = pos;
                    ops.push(Op::Close(s));
                }
                None => {
                    let s = new(&mut spoilers);
                    block = Some(s);
                    ops.push(Op::Open(s));
                }
            }
            st.bars[b].ops = ops;
            continue;
        }
        if block.is_some() {
            st.bars[b].ops = vec![Op::Text(len)];
            continue;
        }
        if line != Some(bar_line) {
            unclosed.append(&mut stack);
            line = Some(bar_line);
        }
        let mut left = len;
        if close {
            while left >= 2 {
                let Some(s) = stack.pop() else { break };
                spoilers[s].c = pos;
                ops.push(Op::Close(s));
                left -= 2;
            }
        }
        if open && left >= 2 {
            if left > 2 {
                ops.push(Op::Text(left - 2));
            }
            let s = new(&mut spoilers);
            stack.push(s);
            ops.push(Op::Open(s));
            left = 0;
        }
        if left > 0 {
            ops.push(Op::Text(left));
        }
        st.bars[b].ops = ops;
    }
    // Fail closed: an opener never closed hides the rest, unless nothing but
    // white space follows it; then it stays text.
    for s in block.into_iter().chain(unclosed).chain(stack) {
        let sp = &spoilers[s];
        if st.last_solid.is_some_and(|last| sp.o < last) {
            continue;
        }
        if let Some(op) = st.bars[sp.bar].ops.iter_mut().find(|op| **op == Op::Open(s)) {
            *op = Op::Text(2);
        }
    }
    spoilers.iter().map(|s| s.c).collect()
}

// ------------------------------------------------------------- mentions

enum Piece {
    Text(Vec<char>),
    Esc(char),
    Plain(Vec<char>),
    Code(Vec<char>, Vec<char>),
    Link(Vec<char>),
    Spoiler,
    Task,
    Tag { raw: Vec<char>, name: String, span: usize },
}

impl Piece {
    /// The client's `edge`: the character beside a piece.
    fn edge(p: Option<&Piece>, last: bool) -> char {
        let end = |s: &[char]| if last { s.last() } else { s.first() }.copied().unwrap_or(' ');
        match p {
            None => ' ',
            Some(Piece::Text(s) | Piece::Plain(s)) => end(s),
            Some(Piece::Esc(c)) => *c,
            Some(Piece::Code(..)) => '`',
            Some(Piece::Link(_) | Piece::Tag { .. }) => {
                if last {
                    '>'
                } else {
                    '<'
                }
            }
            Some(Piece::Spoiler | Piece::Task) => '|',
        }
    }

    fn literal(&self, out: &mut String) {
        match self {
            Piece::Text(s) | Piece::Plain(s) | Piece::Tag { raw: s, .. } | Piece::Code(_, s) => out.extend(s),
            Piece::Link(s) => {
                out.push('<');
                out.extend(s);
                out.push('>');
            }
            Piece::Esc(c) => {
                out.push('\\');
                out.push(*c);
            }
            Piece::Spoiler => out.push_str(CONCEALED),
            Piece::Task => {}
        }
    }
}

// Attribute-free tags pair within one frame, *after* spoilers. The stack
// stores indices, not recursive calls. Only accepted pairs (six deep at
// most) recurse in segment. Failed candidates stop at the next '<' or LF.
fn pair_tags(pieces: Vec<Piece>) -> Vec<Piece> {
    if !pieces.iter().any(|p| matches!(p, Piece::Text(s) if s.contains(&'<'))) {
        return pieces;
    }
    let mut parts = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    for piece in pieces {
        let Piece::Text(s) = piece else {
            parts.push(piece);
            continue;
        };
        let (mut i, mut last) = (0, 0);
        while i < s.len() {
            if s[i] != '<' {
                i += 1;
                continue;
            }
            let start = i;
            i += 1;
            if s.get(i) == Some(&'/') {
                i += 1;
            }
            if !s.get(i).is_some_and(char::is_ascii_alphabetic) {
                continue;
            }
            while i < s.len() && !matches!(s[i], '<' | '>' | '\n') {
                i += 1;
            }
            if s.get(i) != Some(&'>') {
                continue;
            }
            if last < start {
                parts.push(Piece::Text(s[last..start].to_vec()));
            }
            let raw = s[start..=i].to_vec();
            let name = s[start + 1..i].iter().collect::<String>().to_ascii_lowercase();
            match name.as_str() {
                "b" | "strong" | "i" | "em" | "u" | "ins" | "s" | "del" | "code" | "kbd" | "sub" | "sup" | "mark"
                | "small" | "details" | "summary" => {
                    stack.push(parts.len());
                    parts.push(Piece::Tag { raw, name, span: 0 });
                }
                "br" | "hr" => parts.push(Piece::Tag { raw, name, span: 0 }),
                _ => {
                    let end = parts.len();
                    if let Some(close) = name.strip_prefix('/')
                        && let Some(&j) = stack.last()
                        && let Piece::Tag { name, span, .. } = &mut parts[j]
                        && name == close
                    {
                        *span = end - j;
                        stack.pop();
                    }
                    parts.push(Piece::Plain(raw));
                }
            }
            i += 1;
            last = i;
        }
        if last == 0 {
            parts.push(Piece::Text(s));
        } else if last < s.len() {
            parts.push(Piece::Text(s[last..].to_vec()));
        }
    }
    parts
}

/// The client's `buildTree`, keeping only what decides mentions: which
/// spoilers wrap whole blocks, and the frames a paragraph's spoilers make
/// (each scanned on its own, then an atom in the one around it).
struct Walk<'a> {
    bars: &'a [Bar],
    closes: &'a [usize],
    /// The spoilers open at the current point, outermost first.
    active: Vec<usize>,
    m: &'a Matcher,
    found: Found,
    /// Collects the visible text ([`visible`]); `None` for mentions.
    visible: Option<Visible>,
    /// Also collect the summary's code blocks and links ([`visible`], not
    /// [`visible_for_index`]).
    summary: bool,
}

/// A spoiler frame of a paragraph; `real` frames get their own pieces.
struct Frame {
    s: usize,
    real: bool,
}

impl Walk<'_> {
    fn seq(&mut self, list: &[Block], k: usize, sd: usize, depth: usize) -> bool {
        #[cfg(test)]
        count_steps(list.len());
        let mut any = false;
        let mut i = 0;
        while i < list.len() {
            if let Some(&s) = self.active.get(k)
                && self.closes[s] > list[i].last()
            {
                if sd >= MAX_DEPTH {
                    let all = self.active.len();
                    any |= self.block(&list[i], all, sd, depth);
                    i += 1;
                    continue;
                }
                let start = i;
                while i < list.len() && list[i].last() < self.closes[s] {
                    i += 1;
                }
                let children = self.seq(&list[start..i], k + 1, sd + 1, depth);
                any |= children;
                if children
                    && k == 0
                    && let Some(v) = self.visible.as_mut()
                {
                    v.conceal();
                    v.end_block();
                }
                continue;
            }
            any |= self.block(&list[i], k, sd, depth);
            i += 1;
        }
        any
    }

    fn block(&mut self, b: &Block, k: usize, sd: usize, depth: usize) -> bool {
        match b {
            Block::Bar(bar, _) => match self.bars[*bar].ops.first() {
                Some(Op::Open(s)) => {
                    self.active.push(*s);
                    return false;
                }
                Some(Op::Close(_)) => {
                    self.active.pop();
                    return false;
                }
                Some(Op::Text(_)) if k == 0 => {
                    if let Some(v) = self.visible.as_mut() {
                        v.text.push_str("||\n");
                    }
                }
                _ => {}
            },
            Block::Quote(children, _) => return self.seq(children, k, sd, depth + 1),
            Block::Rule(_) => {}
            Block::Table(rows, _) => {
                for row in rows {
                    for (i, toks) in row.iter().enumerate() {
                        self.inline(toks, k, sd, depth, Some(if i + 1 == row.len() { '\n' } else { '\t' }));
                    }
                }
            }
            Block::List(items, _) => {
                let mut any = false;
                for (toks, level) in items {
                    any |= self.inline(toks, k, sd, depth + level + 1, None);
                }
                return any;
            }
            Block::Para(toks, _) => return self.inline(toks, k, sd, depth, None),
            // A block a spoiler wraps (k > 0) shows nothing.
            Block::Code(text, _) => {
                if k == 0
                    && let Some(v) = self.visible.as_mut()
                {
                    v.code = true;
                    let start = v.text.len();
                    v.text.extend(text);
                    if self.summary {
                        let shown: String = text.iter().collect();
                        v.blocks.push(CodeBlock {
                            start,
                            end: v.text.len(),
                            lines: shown.trim_end_matches('\n').split('\n').count(),
                        });
                    }
                    v.end_block();
                }
            }
        }
        true
    }

    /// A paragraph or list item (the client's `inline`).
    fn inline(&mut self, toks: &[Tok], k: usize, sd: usize, depth: usize, cell: Option<char>) -> bool {
        if self.visible.is_none() && self.found.names.len() >= MAX_MENTIONS_PER_MESSAGE {
            return false;
        }
        let mut frames = vec![Frame { s: usize::MAX, real: true }];
        // The pieces of each real frame, innermost last.
        let mut kids: Vec<Vec<Piece>> = vec![Vec::new()];
        let mut real = sd;
        let push = |kids: &mut Vec<Vec<Piece>>, piece: Piece| {
            let top = kids.last_mut().expect("root frame");
            match (top.last_mut(), piece) {
                (Some(Piece::Text(v)), Piece::Text(more)) => v.extend(more),
                (_, piece) => top.push(piece),
            }
        };
        let open = |s: usize, frames: &mut Vec<Frame>, kids: &mut Vec<Vec<Piece>>, real: &mut usize| {
            if *real < MAX_DEPTH {
                frames.push(Frame { s, real: true });
                kids.push(Vec::new());
                *real += 1;
            } else {
                frames.push(Frame { s, real: false });
            }
        };
        let close = |frames: &mut Vec<Frame>, kids: &mut Vec<Vec<Piece>>, real: &mut usize, w: &mut Self| {
            let f = frames.pop().expect("spoiler frame");
            if !f.real {
                return;
            }
            *real -= 1;
            let pieces = kids.pop().expect("frame pieces");
            // A spoiler frame's URLs never show: only counted (WP14).
            let keep = std::mem::replace(&mut w.found.keep_urls, false);
            let (shows, _, _) = w.segment(&pair_tags(pieces), depth, false, false);
            w.found.keep_urls = keep;
            if shows {
                push(kids, Piece::Spoiler);
            }
        };
        for j in k..self.active.len() {
            if real >= MAX_DEPTH {
                break;
            }
            #[cfg(test)]
            count_steps(1);
            open(self.active[j], &mut frames, &mut kids, &mut real);
        }
        for t in toks {
            match t {
                Tok::Text(v) => push(&mut kids, Piece::Text(v.clone())),
                Tok::Esc(c) => push(&mut kids, Piece::Esc(*c)),
                Tok::Code(s, raw) => push(&mut kids, Piece::Code(s.clone(), raw.clone())),
                Tok::Link(s) => push(&mut kids, Piece::Link(s.clone())),
                Tok::Task => push(&mut kids, Piece::Task),
                Tok::Pipe => unreachable!("consumed by table_row"),
                Tok::Bar(b) => {
                    for op in &self.bars[*b].ops {
                        match *op {
                            Op::Text(n) => push(&mut kids, Piece::Text(vec!['|'; n])),
                            Op::Open(s) => {
                                // A bare URL running straight into an opener
                                // stays plain text (the client's unlinkTail).
                                let top = kids.last_mut().expect("root frame");
                                if let Some(Piece::Text(v)) = top.last_mut()
                                    && let Some(at) = url_tail(v)
                                {
                                    let tail = v.split_off(at);
                                    if v.is_empty() {
                                        top.pop();
                                    }
                                    top.push(Piece::Plain(tail));
                                }
                                self.active.push(s);
                                open(s, &mut frames, &mut kids, &mut real);
                                if !frames.last().is_some_and(|f| f.real) {
                                    push(&mut kids, Piece::Text(vec!['|'; 2]));
                                }
                            }
                            Op::Close(s) => {
                                self.active.pop();
                                let f = frames.last().expect("root frame");
                                let (fs, freal) = (f.s, f.real);
                                if fs == s {
                                    close(&mut frames, &mut kids, &mut real, self);
                                }
                                if fs != s || !freal {
                                    push(&mut kids, Piece::Text(vec!['|'; 2]));
                                }
                            }
                        }
                    }
                }
            }
        }
        while frames.len() > 1 {
            close(&mut frames, &mut kids, &mut real, self);
        }
        let root = kids.pop().expect("root frame");
        let links = self.found.links;
        // Only the root frame's URLs show, and only in a block no spoiler
        // wraps: only theirs are collected (a spoiler frame's were counted
        // when it closed, above).
        self.found.urls.clear();
        let keep = self.found.keep_urls;
        self.found.keep_urls = keep && k == 0;
        let (shows, text, _) = self.segment(&pair_tags(root), depth, k == 0, false);
        self.found.keep_urls = keep;
        if let Some(v) = self.visible.as_mut() {
            // A bare URL in the root frame links in what shows.
            v.link |= k == 0 && self.found.links > links;
            if k == 0 && (shows || cell.is_some()) {
                if shows {
                    v.text.push_str(&text);
                }
                v.text.push(cell.unwrap_or('\n'));
                v.links.append(&mut self.found.urls);
            }
        }
        shows
    }

    /// The client's `parseSegment` for one frame's pieces: records the
    /// mentions and returns whether it shows anything, its plain text, and
    /// the depth of nested formatting. Only the root may contribute URLs.
    fn segment(&mut self, pieces: &[Piece], depth: usize, visible: bool, details: bool) -> (bool, String, usize) {
        let mut emphasis = Emphasis::new(MAX_DEPTH.saturating_sub(depth));
        let mut carry = false;
        let mut shows = false;
        let mut p = 0;
        while p < pieces.len() {
            let piece = &pieces[p];
            let esc_next = matches!(pieces.get(p + 1), Some(Piece::Esc(_)));
            let prior = shows;
            shows |= !matches!(piece, Piece::Text(s) if s.iter().all(|&c| js_space(c)));
            match piece {
                Piece::Text(s) => {
                    let mut start = 0;
                    let mut before = Piece::edge(p.checked_sub(1).and_then(|q| pieces.get(q)), true);
                    if carry {
                        let run = s.iter().take_while(|&&c| url_char(c)).count();
                        carry = run == s.len() && esc_next;
                        emphasis.text.extend(&s[..run]);
                        if run == s.len() {
                            p += 1;
                            continue;
                        }
                        start = run;
                        if run > 0 {
                            before = s[run - 1];
                        }
                    }
                    let after = Piece::edge(pieces.get(p + 1), false);
                    carry = scan_text(
                        &s[start..],
                        before,
                        after,
                        esc_next,
                        depth,
                        false,
                        &mut emphasis,
                        self.m,
                        &mut self.found,
                    );
                }
                Piece::Esc(c) => emphasis.text.push(*c),
                Piece::Tag { raw, name, span } => {
                    carry = false;
                    if matches!(name.as_str(), "br" | "hr") {
                        emphasis.text.push('\n');
                    } else if *span == 0 || depth >= MAX_DEPTH || (name == "summary" && (!details || prior)) {
                        emphasis.text.extend(raw);
                    } else {
                        let inside = &pieces[p + 1..p + span];
                        if name == "code" {
                            if visible && let Some(v) = &mut self.visible {
                                v.code = true;
                            }
                            for part in inside {
                                part.literal(&mut emphasis.text);
                            }
                        } else {
                            let (_, text, level) = self.segment(inside, depth + 1, visible, name == "details");
                            emphasis.out.push(level + 1);
                            emphasis.text.push_str(&text);
                            if name == "summary" {
                                emphasis.text.push('\n');
                            }
                        }
                        p += span;
                    }
                }
                Piece::Code(s, _) => {
                    carry = false;
                    if visible && let Some(v) = &mut self.visible {
                        v.code = true;
                    }
                    emphasis.text.extend(s);
                }
                Piece::Link(s) => {
                    carry = false;
                    self.found.links += 1;
                    if self.found.keep_urls {
                        self.found.urls.push(s.iter().collect());
                    }
                    emphasis.text.extend(s);
                }
                _ => {
                    carry = false;
                    piece.literal(&mut emphasis.text);
                }
            }
            p += 1;
        }
        let level = emphasis.out.iter().copied().max().unwrap_or(0);
        (shows, emphasis.finish(), level)
    }
}

/// The client's `delimiterStack`, as far as `closerIn` needs it: whether an
/// opener of `*`, `_` or `~` is waiting. Nodes are kept as their nesting
/// depth only (text, links and atoms are depth 0 and change nothing).
struct Emphasis {
    text: String,
    /// Byte positions of ASCII opener characters actually consumed. Keep
    /// unmatched marks and remove the paired ones in a single final pass.
    consumed: Vec<usize>,
    /// Openers (depth 0) and the emphasis nodes built after them.
    out: Vec<usize>,
    stack: Vec<Opener>,
    bottom: [usize; 3],
    limit: usize,
}

struct Opener {
    ch: char,
    idx: usize,
    left: usize,
    offset: usize,
}

const MAX_STACK: usize = 128;

impl Emphasis {
    fn new(limit: usize) -> Self {
        Self {
            text: String::new(),
            consumed: vec![],
            out: Vec::new(),
            stack: Vec::new(),
            bottom: [0; 3],
            limit,
        }
    }

    fn finish(mut self) -> String {
        if !self.consumed.is_empty() {
            let mut skip = vec![false; self.text.len()];
            for byte in self.consumed {
                skip[byte] = true;
            }
            let mut at = 0;
            self.text.retain(|c| {
                let keep = !skip[at];
                at += c.len_utf8();
                keep
            });
        }
        self.text
    }

    fn slot(ch: char) -> usize {
        match ch {
            '*' => 0,
            '_' => 1,
            _ => 2,
        }
    }

    fn feed(&mut self, ch: char, run: usize, open: bool, close: bool) {
        let min = if ch == '~' { 2 } else { 1 };
        let b = Self::slot(ch);
        let mut left = run;
        if close && self.limit > 0 {
            let mut blocked = false;
            let mut k = self.stack.len();
            while k > self.bottom[b] && left >= min {
                let o = &self.stack[k - 1];
                if o.ch != ch {
                    k -= 1;
                    continue;
                }
                let used = if min == 2 || (left >= 2 && o.left >= 2) { 2 } else { 1 };
                let d = 1 + self.out[o.idx + 1..].iter().copied().max().unwrap_or(0);
                if d > self.limit {
                    self.bottom[b] = k;
                    blocked = true;
                    break;
                }
                let idx = o.idx;
                self.out.truncate(idx + 1);
                let o = &mut self.stack[k - 1];
                o.left -= used;
                let offset = o.offset + o.left;
                self.consumed.extend(offset..offset + used);
                left -= used;
                if o.left >= min {
                    self.stack.truncate(k);
                } else {
                    let spent = o.left == 0;
                    self.stack.truncate(k - 1);
                    if spent {
                        self.out.pop();
                    }
                }
                self.out.push(d);
                let n = self.stack.len();
                for x in &mut self.bottom {
                    *x = (*x).min(n);
                }
                k = n;
            }
            if left >= min && !blocked {
                self.bottom[b] = self.stack.len();
            }
        }
        let offset = self.text.len();
        self.text.extend(std::iter::repeat_n(ch, left));
        if left == 0 || !open || left < min || self.limit == 0 {
            return;
        }
        if self.stack.len() >= MAX_STACK {
            let drop = MAX_STACK / 2;
            self.stack.drain(..drop);
            for x in &mut self.bottom {
                *x = x.saturating_sub(drop);
            }
        }
        self.out.push(0);
        self.stack.push(Opener {
            ch,
            idx: self.out.len() - 1,
            left,
            offset,
        });
    }

    /// Whether an opener of `ch` could still close.
    fn active(&self, ch: char) -> bool {
        self.stack[self.bottom[Self::slot(ch)].min(self.stack.len())..]
            .iter()
            .any(|o| o.ch == ch)
    }
}

/// Where a bare http(s) URL starts if `v` ends inside one.
fn url_tail(v: &[char]) -> Option<usize> {
    // At most one URL's length back, in UTF-16 units as the client counts.
    let mut a = v.len();
    let mut units = 0;
    while a > 0 && url_char(v[a - 1]) && units + v[a - 1].len_utf16() <= MAX_URL + 16 {
        units += v[a - 1].len_utf16();
        a -= 1;
    }
    let rest: String = v[a..].iter().collect::<String>().to_ascii_lowercase();
    let off = [rest.find("https://"), rest.find("http://")]
        .into_iter()
        .flatten()
        .min()?;
    let at = a + rest[..off].chars().count();
    (at == 0 || !word(v[at - 1])).then_some(at)
}

/// The client's `scanText`, for links, mentions and the emphasis runs that
/// can end a link. Returns true when a bare URL candidate ran into an
/// escape and was rejected there.
#[allow(clippy::too_many_arguments)]
fn scan_text(
    src: &[char],
    before: char,
    after: char,
    esc_next: bool,
    depth: usize,
    in_link: bool,
    emphasis: &mut Emphasis,
    m: &Matcher,
    found: &mut Found,
) -> bool {
    let mut carry = false;
    let mut dead_url = 0;
    let mut bar: Option<usize> = src.iter().position(|&c| c == '|');
    let mut copied = 0;
    let prev = |i: usize| if i > 0 { src[i - 1] } else { before };
    let mut i = 0;
    while i < src.len() {
        let c = src[i];
        if !in_link
            && c == '['
            && let Some((plain, href, level, end)) = parse_named_link(src, i, depth)
        {
            emphasis.text.extend(&src[copied..i]);
            emphasis.text.push_str(&plain);
            emphasis.text.push_str(" (");
            emphasis.text.push_str(&href);
            emphasis.text.push(')');
            emphasis.out.push(level);
            found.links += 1;
            if found.keep_urls {
                #[cfg(test)]
                URLS_KEPT.with(|n| n.set(n.get() + 1));
                found.urls.push(href);
            }
            i = end;
            copied = i;
            continue;
        }
        if !in_link
            && c == 'h'
            && i >= dead_url
            && !word(prev(i))
            && let Some(scheme) = scheme_at(src, i)
        {
            let run = src[i + scheme..]
                .iter()
                .take_while(|&&c| url_char(c))
                .count();
            if run >= 1 {
                // The client's {1,2100} counts UTF-16 units.
                let take = units_prefix(&src[i + scheme..i + scheme + run], URL_BODY_MAX);
                let full = scheme + take;
                // A URL ends where an open ~~strike~~ or *emphasis*
                // closes (the client's closerIn).
                let cut = closer_in(&src[i + scheme..i + full], emphasis).map(|at| scheme + at);
                let body = cut.unwrap_or(full);
                let tail = if cut.is_some() { 0 } else { run - take };
                let end = i + body + tail;
                if bar.is_some_and(|b| b < i) {
                    bar = src[i..].iter().position(|&c| c == '|').map(|p| p + i);
                }
                if bar.is_some_and(|b| b < end) || (esc_next && end == src.len()) {
                    carry = esc_next && end == src.len();
                    i = end;
                    continue;
                }
                let raw = if tail > 0 {
                    &src[i..i]
                } else {
                    trim_url(&src[i..i + body])
                };
                if !raw.is_empty() && safe_href(raw) {
                    found.links += 1;
                    if found.keep_urls {
                        #[cfg(test)]
                        URLS_KEPT.with(|n| n.set(n.get() + 1));
                        found.urls.push(raw.iter().collect());
                    }
                    i += raw.len();
                    continue;
                }
                dead_url = end;
            }
        }
        if c == '@'
            && !word(prev(i))
            && let Some(name) = m.at(src, i)
        {
            found.add(name);
            i += 1 + m.char_lens[name];
            continue;
        }
        if c == ':'
            && let Some(n) = shortcode(src, i)
        {
            i += n;
            continue;
        }
        if matches!(c, '*' | '_' | '~') {
            let n = src[i..].iter().take_while(|&&x| x == c).count();
            let before = prev(i);
            let after = src.get(i + n).copied().unwrap_or(after);
            let min = if c == '~' { 2 } else { 1 };
            let mut open = n >= min && !js_space(after);
            let mut close = n >= min && !js_space(before);
            // _ needs word edges, so snake_case stays literal.
            if c == '_' {
                open &= !word(before);
                close &= !word(after);
            }
            emphasis.text.extend(&src[copied..i]);
            emphasis.feed(c, n, open, close);
            i += n;
            copied = i;
            continue;
        }
        i += 1;
    }
    emphasis.text.extend(&src[copied..]);
    carry
}

/// Where in a URL (after its scheme) a delimiter that closes an open run
/// starts: the client's `closerIn`.
fn closer_in(url: &[char], emphasis: &Emphasis) -> Option<usize> {
    let strike = emphasis
        .active('~')
        .then(|| url.windows(2).position(|w| w == ['~', '~']))
        .flatten();
    let star = emphasis.active('*').then(|| url.iter().position(|&c| c == '*')).flatten();
    match (strike, star) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// `:([a-zA-Z0-9_+-]{2,32}):` at `at`: its length.
fn shortcode(src: &[char], at: usize) -> Option<usize> {
    let k = src[at + 1..]
        .iter()
        .take_while(|&&c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-'))
        .count();
    ((2..=32).contains(&k) && src.get(at + 1 + k) == Some(&':')).then_some(k + 2)
}

/// Trailing punctuation is not part of a URL, nor is a ')' without a '('.
fn trim_url(raw: &[char]) -> &[char] {
    let open = raw.iter().filter(|&&c| c == '(').count();
    let mut close = raw.iter().filter(|&&c| c == ')').count();
    let mut end = raw.len();
    while end > 0 {
        let last = raw[end - 1];
        if ".,!?;:*_~|".contains(last) {
            end -= 1;
        } else if last == ')' && open < close {
            end -= 1;
            close -= 1;
        } else {
            break;
        }
    }
    &raw[..end]
}

/// The client's `safeHref`: an http(s) URL of at most 2048 UTF-16 units,
/// without control characters or spaces, that the WHATWG URL parser accepts
/// (the browser's `new URL`: hosts, IPv4 and IPv6 addresses, IDNA, ports),
/// without user info.
fn parse_safe_url(raw: &[char]) -> Option<(String, String)> {
    if utf16_len(raw) > MAX_URL || raw.iter().any(|&c| c <= ' ' || c == '\x7f') {
        return None;
    }
    let raw: String = raw.iter().collect();
    let url = url::Url::parse(&raw).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some_and(|p| !p.is_empty())
    {
        return None;
    }
    let host_name = url.host_str()?;
    if host_name.is_empty() {
        return None;
    }
    let host = match url.port() {
        Some(port) => format!("{host_name}:{port}"),
        None => host_name.to_owned(),
    };
    Some((url.to_string(), host))
}

fn safe_href(raw: &[char]) -> bool {
    parse_safe_url(raw).is_some()
}

// design: truth, message (W244). Mirror of chat.mjs named-link validation.
fn is_forbidden_label_char(c: char) -> bool {
    let cp = u32::from(c);
    cp <= 0x1f
        || (0x7f..=0x9f).contains(&cp)
        || matches!(cp, 0x061c | 0x200e | 0x200f | 0x2028..=0x202e | 0x2066..=0x2069)
}

fn is_invisible_format_char(c: char) -> bool {
    let cp = u32::from(c);
    matches!(
        cp,
        0x00ad
            | 0x034f
            | 0x115f
            | 0x1160
            | 0x17b4
            | 0x17b5
            | 0x180e
            | 0x200b..=0x200d
            | 0x2060..=0x2064
            | 0x206a..=0x206f
            | 0x2800
            | 0x3164
            | 0xfe00..=0xfe0f
            | 0xfeff
            | 0xffa0
            | 0xe0000..=0xe007f
            | 0xe0100..=0xe01ef
    )
}

fn has_visible_label_text(s: &[char]) -> bool {
    s.iter().any(|&c| !js_space(c) && !is_invisible_format_char(c))
}

const STYLED: &[(u32, u32, u32)] = &[
    (0x1d400, 0x1d6a3, 26),
    (0x1d7ce, 0x1d7ff, 10),
    (0xff10, 0xff19, 10),
    (0xff21, 0xff3a, 26),
    (0xff41, 0xff5a, 26),
    (0x24b6, 0x24e9, 26),
    (0x1f130, 0x1f149, 26),
    (0x1f150, 0x1f169, 26),
    (0x1f170, 0x1f189, 26),
];

fn norm_addr_char(c: char) -> char {
    match c {
        '\u{2024}' | '\u{3002}' | '\u{ff0e}' | '\u{ff61}' => '.',
        '\u{2044}' | '\u{2215}' | '\u{ff0f}' => '/',
        '\u{ff1a}' => ':',
        '\u{ff20}' => '@',
        'A'..='Z' => c.to_ascii_lowercase(),
        _ => {
            // Styled letters and digits that read as plain ones.
            let cp = u32::from(c);
            STYLED.iter().find(|(from, to, _)| (*from..=*to).contains(&cp)).map_or(c, |&(from, _, size)| {
                let first = if size == 10 { b'0' } else { b'a' };
                char::from(first + u8::try_from((cp - from) % size).unwrap_or(0))
            })
        }
    }
}

fn is_host_word(c: char) -> bool {
    word(c) && c != '_'
}

fn is_addr_punct(c: char) -> bool {
    matches!(c, '.' | '-' | '/' | '@' | '?' | '#' | '[' | ']')
}

fn is_trim_punct(c: char) -> bool {
    matches!(c, '.' | ':' | '/' | '?' | '#' | '-')
}

const ADDR_SCHEMES: &[&str] = &[
    "http:",
    "https:",
    "mailto:",
    "javascript:",
    "data:",
    "file:",
    "ftp:",
    "tel:",
    "blob:",
    "vbscript:",
];

fn looks_like_other_address(label: &[char], target_host: &str) -> bool {
    let chars: Vec<char> = label
        .iter()
        .copied()
        .filter(|&c| !is_invisible_format_char(c))
        .map(norm_addr_char)
        .collect();
    if chars.windows(3).any(|w| w == [':', '/', '/']) {
        return true;
    }
    if chars.windows(3).any(|w| w[0] == '/' && w[1] == '/' && !js_space(w[2]) && w[2] != '/') {
        return true;
    }
    for k in 0..chars.len() {
        if k > 0 && word(chars[k - 1]) {
            continue;
        }
        if ADDR_SCHEMES.iter().any(|scheme| starts_with(&chars, k, scheme)) {
            return true;
        }
    }
    let in_run = |idx: usize| -> bool {
        let ch = chars[idx];
        if word(ch) || is_addr_punct(ch) {
            return true;
        }
        if ch == ':' {
            return matches!(chars.get(idx + 1), Some(&':') | Some('0'..='9'));
        }
        false
    };
    let mut i = 0;
    while i < chars.len() {
        while i < chars.len() && !in_run(i) {
            i += 1;
        }
        let start = i;
        while i < chars.len() && in_run(i) {
            i += 1;
        }
        if chars[start..i].windows(2).any(|w| w == [':', ':']) {
            return true;
        }
        let mut a = start;
        let mut z = i;
        while a < z && is_trim_punct(chars[a]) {
            a += 1;
        }
        while z > a && is_trim_punct(chars[z - 1]) {
            z -= 1;
        }
        if a >= z {
            continue;
        }
        let run = &chars[a..z];
        if let Some(at) = run.iter().rposition(|&c| c == '@') {
            let after_at = &run[at + 1..];
            if let Some(dot) = after_at.iter().position(|&c| c == '.')
                && dot > 0
                && dot + 1 < after_at.len()
            {
                return true;
            }
        }
        let sep = run.iter().position(|&c| matches!(c, '/' | '?' | '#'));
        let has_path = sep.is_some();
        let mut auth = sep.map_or(run, |s| &run[..s]);
        if auth.is_empty() {
            continue;
        }
        if auth.first() == Some(&'[') && auth.last() == Some(&']') {
            if auth.contains(&':') {
                return true;
            }
            auth = &auth[1..auth.len() - 1];
        }
        if auth.is_empty() {
            continue;
        }
        let auth_str: String = auth.iter().collect();
        let (host_part, has_port) = if let Some(colon) = auth.iter().position(|&c| c == ':') {
            let port = &auth[colon + 1..];
            if (1..=5).contains(&port.len()) && port.iter().all(char::is_ascii_digit) {
                (&auth[..colon], true)
            } else {
                continue;
            }
        } else {
            (auth, false)
        };
        let host_str: String = host_part.iter().collect();
        if host_str == "localhost" && (has_port || has_path) {
            if has_path || auth_str != target_host {
                return true;
            }
            continue;
        }
        let parts: Vec<&[char]> = host_part.split(|&c| c == '.').collect();
        if parts.len() == 4
            && parts.iter().all(|p| {
                (1..=3).contains(&p.len())
                    && p.iter().all(char::is_ascii_digit)
                    && p.iter().collect::<String>().parse::<u16>().is_ok_and(|n| n <= 255)
            })
        {
            if has_path || auth_str != target_host {
                return true;
            }
            continue;
        }
        if parts.len() >= 2 {
            let valid_labels = parts.iter().all(|p| {
                !p.is_empty()
                    && is_host_word(p[0])
                    && is_host_word(*p.last().unwrap())
                    && p.iter().all(|&c| is_host_word(c) || c == '-')
            });
            if valid_labels {
                let tld = parts[parts.len() - 1];
                let is_puny_tld = starts_with(tld, 0, "xn--")
                    && tld.len() >= 6
                    && tld
                        .iter()
                        .all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
                let is_word_tld = (2..=24).contains(&tld.len())
                    && tld.iter().all(|&c| is_host_word(c) && !c.is_ascii_digit());
                if (is_puny_tld || is_word_tld) && (has_path || auth_str != target_host) {
                    return true;
                }
            }
        }
    }
    false
}

fn collapse_spaces(raw: &[char]) -> Vec<char> {
    let mut out = Vec::with_capacity(raw.len());
    let mut in_space = false;
    for &c in raw {
        if js_space(c) {
            if !out.is_empty() {
                in_space = true;
            }
        } else {
            if in_space {
                out.push(' ');
                in_space = false;
            }
            out.push(c);
        }
    }
    out
}

fn parse_named_link(src: &[char], start: usize, depth: usize) -> Option<(String, String, usize, usize)> {
    let mut units = 0;
    let mut close = None;
    let mut k = start + 1;
    while k < src.len() {
        let ch = src[k];
        if ch == '[' {
            return None;
        }
        if ch == ']' {
            close = Some(k);
            break;
        }
        if ch == '\n' || is_forbidden_label_char(ch) {
            return None;
        }
        units += ch.len_utf16();
        if units > MAX_LINK_LABEL {
            return None;
        }
        k += 1;
    }
    let close = close?;
    if close <= start + 1 || src.get(close + 1) != Some(&'(') {
        return None;
    }
    let url_start = close + 2;
    scheme_at(src, url_start)?;
    let mut j = url_start;
    let mut url_units = 0;
    let mut paren = 0;
    let mut end_paren = None;
    while j < src.len() {
        let ch = src[j];
        if ch == ')' {
            if paren == 0 {
                end_paren = Some(j);
                break;
            }
            paren -= 1;
            url_units += 1;
            if url_units > MAX_URL {
                return None;
            }
            j += 1;
            continue;
        }
        if ch == '(' {
            paren += 1;
            if paren > MAX_LINK_PARENS {
                return None;
            }
            url_units += 1;
            if url_units > MAX_URL {
                return None;
            }
            j += 1;
            continue;
        }
        if ch == '|' || !url_char(ch) {
            return None;
        }
        url_units += ch.len_utf16();
        if url_units > MAX_URL {
            return None;
        }
        j += 1;
    }
    let end_paren = end_paren?;
    if end_paren <= url_start {
        return None;
    }
    let (href, host) = parse_safe_url(&src[url_start..end_paren])?;
    let norm_label = collapse_spaces(&src[start + 1..close]);
    if norm_label.is_empty()
        || !has_visible_label_text(&norm_label)
        || looks_like_other_address(&norm_label, &host)
    {
        return None;
    }
    let inner_limit = MAX_DEPTH.saturating_sub(depth + 1);
    let mut inner_emphasis = Emphasis::new(inner_limit);
    let empty_matcher = Matcher::new(&[]);
    let mut dummy_found = Found::default();
    scan_text(
        &norm_label,
        ' ',
        ' ',
        false,
        depth + 1,
        true,
        &mut inner_emphasis,
        &empty_matcher,
        &mut dummy_found,
    );
    let inner_level = inner_emphasis.out.iter().copied().max().unwrap_or(0);
    let plain = inner_emphasis.finish();
    let plain_chars: Vec<char> = plain.chars().collect();
    if plain_chars.is_empty()
        || !has_visible_label_text(&plain_chars)
        || looks_like_other_address(&plain_chars, &host)
    {
        return None;
    }
    Some((plain, href, 1 + inner_level, end_paren + 1))
}

#[cfg(test)]
thread_local! {
    /// URL addresses collected on this thread (WP14 tests).
    static URLS_KEPT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static PARSE_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

// Count inline input, tick cursor advances, bar visits, block ranges and
// carried frames. This is independent of CPU load and compiled out of the host.
#[cfg(test)]
fn count_steps(n: usize) {
    PARSE_STEPS.with(|steps| steps.set(steps.get() + n));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> Vec<String> {
        ["Jamie", "Jo", "Jojo", "Mara Lee", "Rik"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    }

    #[test]
    fn mentions_outside_code_only() {
        let n = names();
        assert_eq!(mentioned("hi @Jamie", &n), ["Jamie"]);
        assert_eq!(mentioned("hi @jamie!", &n), ["Jamie"]);
        assert!(mentioned("`@Jamie`", &n).is_empty());
        assert!(mentioned("```\n@Jamie\n```", &n).is_empty());
        assert!(mentioned("> ```\n> @Jamie", &n).is_empty());
        assert!(mentioned("```@Jamie```", &n).is_empty());
        assert!(mentioned("a\\@Jamie", &n).is_empty());
        assert!(mentioned("mail@Jamie", &n).is_empty());
        assert!(mentioned("@Jamies", &n).is_empty());
        assert!(mentioned("@Jamie-x", &n).is_empty());
        assert_eq!(mentioned("@Jojo and @Jo.", &n), ["Jojo", "Jo"]);
        assert_eq!(mentioned("@Mara Lee hi", &n), ["Mara Lee"]);
        assert_eq!(mentioned("> @Rik\n- @Jamie", &n), ["Rik", "Jamie"]);
        assert_eq!(mentioned("||@Jamie||", &n), ["Jamie"]);
        assert!(mentioned("https://example.com/@Jamie", &n).is_empty());
        assert!(mentioned("<https://example.com/@Jamie>", &n).is_empty());
        assert_eq!(mentioned("`a\nb` @Jamie", &n), ["Jamie"]);
        assert!(mentioned("`a\n@Jamie`", &n).is_empty());
        assert_eq!(mentioned(":wave:@Jamie", &n), ["Jamie"]);
    }

    #[test]
    fn named_links_match_client_and_enforce_security() {
        let v = visible("[Patch notes](https://example.org/patch) are out");
        assert_eq!(v.text, "Patch notes (https://example.org/patch) are out");
        assert!(v.link);
        assert_eq!(v.links, vec!["https://example.org/patch"]);
        // Look-alike IDN host always uses safe Punycode in visible text and links.
        let idn = visible("[Look-alike](https://аpple.com/login)");
        assert_eq!(idn.text, "Look-alike (https://xn--pple-43d.com/login)");
        assert_eq!(idn.links, vec!["https://xn--pple-43d.com/login"]);
        // Balanced parens and bold inside label.
        let wiki = visible("[**Noise** guide](https://en.wikipedia.org/wiki/Noise_(software))");
        assert_eq!(wiki.text, "Noise guide (https://en.wikipedia.org/wiki/Noise_(software))");
        // Reject unsafe schemes, userinfo, hidden/empty/bidi names and misleading addresses.
        for bad in [
            "[click](javascript:alert(1))",
            "[click](https://user:pass@evil.example/)",
            "[   ](https://example.org/)",
            "[\u{200b}](https://example.org/)",
            "[\u{202e}Patch](https://example.org/)",
            "[bank.example](https://evil.example/login)",
            "[bank**.**example](https://evil.example/)",
            "[pay\u{200b}pal.com](https://evil.example/)",
            "[::1](https://evil.example/)",
            "[аpple.com](https://apple.com/)",
            "[apple.com](https://аpple.com/)",
        ] {
            let shown = visible(bad);
            assert!(shown.text.starts_with('['), "must stay literal: {bad:?} -> {shown:?}");
        }
        // Spoilers still hide named links completely.
        let hidden = visible("||[secret](https://secret.example/x)||");
        assert_eq!(hidden.text, CONCEALED);
        assert!(!hidden.link && hidden.links.is_empty());
        assert_eq!(visible_for_index("||[secret](https://secret.example/x)||").text, CONCEALED);
    }

    #[test]
    fn extracting_a_summary_preserves_old_spoiler_edges() {
        for body in [
            "<details>\n<summary>||</summary>\nQuiet test word\n</details>",
            "<DETAILS><SUMMARY>||</SUMMARY>\nQuiet test word\n</DETAILS>",
        ] {
            let shown = visible_for_index(body);
            assert!(shown.text.contains(CONCEALED));
            assert!(!shown.text.contains("Quiet test word"));
            assert_eq!(visible(body).text, shown.text);
        }
    }

    #[test]
    fn formatted_messages_index_only_their_visible_words() {
        let body = "# Plan\n-# Friday\n- [x] @Alex\n  1. <code>@Casey **raw**</code>\n---\n\
                    | A | B |\n| --- | --- |\n| <kbd>V</kbd> | ||secret|| |\n>>> <b>First</b>\n**Last**";
        assert_eq!(mentioned(body, &["Alex", "Casey"]), ["Alex"]);
        let v = visible(body);
        assert_eq!(
            v.text,
            format!("Plan\nFriday\n@Alex\n@Casey **raw**\nA\tB\nV\t{CONCEALED}\nFirst\nLast")
        );
        assert!(v.code && !v.link);
        assert_eq!(visible("` x   `").text, " x");
        assert_eq!(visible("||hidden\n||\n||").text, CONCEALED);
        assert_eq!(visible("**abc** <mark>def</mark>").text, "abc def");
        for body in [
            ">>> quote\n||\nsecret\n||",
            "<details><summary>||secret||</summary>||secret</details>",
            "name | value\n--- | ---\n||secret|secret\nother|secret\n- [x] secret",
            "<code>||secret||</code>",
            "`start\n# title ` ||secret`",
        ] {
            let shown = visible_for_index(body);
            assert!(!shown.text.contains("secret"), "{body:?} -> {shown:?}");
            assert_eq!(visible(body).text, shown.text);
        }
    }

    /// Search indexes what a message shows: never a spoiler's payload, in
    /// any of the ways one can wrap text (inline, across lines, a block, an
    /// unclosed opener, inside quotes and lists, around code).
    #[test]
    fn visible_text_leaves_spoilers_out() {
        let v = visible("config that fixed my stutter, **for** `dual GPU`:");
        assert!(v.text.contains("stutter") && v.text.contains("dual GPU"), "{v:?}");
        assert!(v.code && !v.link);
        let v = visible("```toml\n[gpu]\nmode = \"discrete\"\n```");
        assert_eq!(v.text, "[gpu]\nmode = \"discrete\"");
        assert!(v.code);
        assert!(visible("see https://example.com/x").link);
        assert!(visible("<https://example.com/x>").link);
        assert!(!visible("`https://example.com/x`").link);
        for body in [
            "the ending is ||rosebud|| ok",
            "||rosebud",
            "a ||b\nrosebud|| c",
            "||\nrosebud\n||",
            "||\n> rosebud\n- rosebud\n```\nrosebud\n```\n||",
            "> ||rosebud||",
            "- ||rosebud||",
            "||`rosebud`||",
            "||https://rosebud.example/||",
            "||<https://rosebud.example/>||",
            "|| a ||b ||c ||d ||e ||f ||g rosebud|| || || || || || ||",
        ] {
            let v = visible(body);
            assert!(!v.text.to_lowercase().contains("rosebud"), "{body:?} -> {v:?}");
            assert!(!v.link, "{body:?}");
            assert!(v.text.contains(CONCEALED), "{body:?} -> {v:?}");
        }
        let v = visible("before ||hidden `code`|| after `shown`");
        assert_eq!(v.text, format!("before {CONCEALED} after shown"));
        assert!(v.code);
        assert!(!visible("||`code`||").code);
        assert_eq!(visible("a \\|| b").text, "a | b".replace('|', "||"));
    }

    /// Search's summary: the code blocks that show (where their text is, and
    /// the client's line count) and the links that show.
    #[test]
    fn visible_code_blocks_and_links() {
        let v = visible("intro\n```\na\nb\n\n```\n> ```\n> q\n> ```\n```one```\n||\n```\nhidden\n```\n||");
        let lines: Vec<usize> = v.blocks.iter().map(|b| b.lines).collect();
        assert_eq!(lines, vec![2, 1, 1], "{v:?}");
        let texts: Vec<&str> = v.blocks.iter().map(|b| &v.text[b.start..b.end]).collect();
        assert_eq!(texts, vec!["a\nb\n", "q", "one"]);
        assert_eq!(visible("```\n```").blocks, vec![CodeBlock { start: 0, end: 0, lines: 1 }]);
        assert!(visible("`inline`").blocks.is_empty());
        let v = visible("a https://x.example/p. <https://y.example/> `https://z.example/` ||https://s.example/||\n> https://q.example/");
        let mut links = v.links.clone();
        links.sort();
        assert_eq!(links, vec!["https://q.example/", "https://x.example/p", "https://y.example/"]);
        assert!(visible("x ||a\n\nhttps://s.example/").links.is_empty(), "an unclosed spoiler hides the rest");
    }

    /// WP14 item 16: URL addresses are collected only where they show, not
    /// in spoiler frames (or blocks a spoiler wraps) only to be dropped.
    #[test]
    fn urls_are_collected_only_where_they_show() {
        let kept = |body: &str| {
            URLS_KEPT.with(|n| n.set(0));
            let links = visible(body).links;
            (URLS_KEPT.with(std::cell::Cell::get), links)
        };
        let hidden = "a ||https://s.example/ https://t.example/|| b";
        assert_eq!(kept(hidden), (0, Vec::<String>::new()), "a spoiler frame's URLs");
        let wrapped = "||\nhttps://w.example/ https://v.example/\n||";
        assert_eq!(kept(wrapped), (0, Vec::<String>::new()), "a wrapped block's URLs");
        let shown = "https://x.example/ ||https://s.example/||";
        assert_eq!(kept(shown), (1, vec!["https://x.example/".to_owned()]));
    }

    /// WP14 item 15: the index's visible text is [`visible`]'s, without
    /// the summary's code blocks and link addresses (nothing allocated for
    /// them on the write path).
    #[test]
    fn the_index_skips_the_summary() {
        let body = "see https://x.example/ and <https://y.example/>\n```\ncode\n```\n||https://s.example/||";
        let full = visible(body);
        URLS_KEPT.with(|n| n.set(0));
        let index = visible_for_index(body);
        assert_eq!(URLS_KEPT.with(std::cell::Cell::get), 0, "no URL kept for the index");
        assert_eq!((&index.text, index.code, index.link), (&full.text, full.code, full.link));
        assert!(index.blocks.is_empty() && index.links.is_empty(), "{index:?}");
        assert!(!full.blocks.is_empty() && full.links.len() == 2, "{full:?}");
    }

    /// scripts/fuzz-search-visible.mjs: no secret word the client keeps
    /// behind a spoiler is in the host's visible (indexed) text.
    #[test]
    #[ignore = "run by scripts/fuzz-search-visible.mjs"]
    fn visible_differential() {
        let path = std::env::var("NOISE_VISIBLE_FUZZ").expect("NOISE_VISIBLE_FUZZ");
        let file: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let cases = file["cases"].as_array().unwrap();
        let (mut leaks, mut different) = (0, 0);
        for case in cases {
            let body = case["body"].as_str().unwrap();
            let shown: Vec<String> = serde_json::from_value(case["shown"].clone()).unwrap();
            let full = visible(body);
            let index = visible_for_index(body);
            let urls: Vec<_> = full
                .links
                .iter()
                .map(|s| url::Url::parse(s).unwrap().to_string())
                .collect();
            if full.text != case["text"].as_str().unwrap()
                || case["links"] != serde_json::json!(urls)
                || (&full.text, full.link, full.code) != (&index.text, index.link, index.code)
            {
                different += 1;
                if different <= 20 {
                    eprintln!(
                        "{body:?}: host {:?} {:?}, client {} {}",
                        full.text, urls, case["text"], case["links"]
                    );
                }
            }
            let text = full.text.to_lowercase();
            let mut word = String::new();
            for c in text.chars().chain([' ']) {
                if c.is_ascii_alphanumeric() {
                    word.push(c);
                    continue;
                }
                let w = std::mem::take(&mut word);
                let secret = w.len() > 2 && w.starts_with('s') && w.ends_with('x') && w[1..w.len() - 1].bytes().all(|b| b.is_ascii_digit());
                if secret && !shown.contains(&w) {
                    leaks += 1;
                    if leaks <= 20 {
                        eprintln!("{body:?}: host shows {w}, client {shown:?}");
                    }
                }
            }
        }
        eprintln!(
            "{} bodies, {leaks} leaks, {different} text or link mismatches",
            cases.len()
        );
        assert_eq!(leaks, 0);
        assert_eq!(different, 0);
    }

    /// The cases the client suite (scripts/test-chat.mjs) checks against
    /// chat.mjs: host and client must agree on who a message mentions.
    #[test]
    fn matches_the_shared_client_fixture() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/mentions.json")).unwrap();
        let names: Vec<String> = fixture["names"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_str().unwrap().to_owned())
            .collect();
        for case in fixture["cases"].as_array().unwrap() {
            let body = case["body"].as_str().unwrap();
            let mut got = mentioned(body, &names);
            got.sort();
            let mut want: Vec<String> = case["expect"]
                .as_array()
                .unwrap()
                .iter()
                .map(|n| n.as_str().unwrap().to_owned())
                .collect();
            want.sort();
            assert_eq!(got, want, "{body:?}");
        }
    }

    /// The differential fuzz (scripts/fuzz-mentions.mjs writes the bodies
    /// and what the client found in each, then runs this): every body must
    /// mention the same names here.
    #[test]
    #[ignore = "run by scripts/fuzz-mentions.mjs"]
    fn differential() {
        let path = std::env::var("NOISE_MENTIONS_FUZZ").expect("NOISE_MENTIONS_FUZZ");
        let file: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let names: Vec<String> = serde_json::from_value(file["names"].clone()).unwrap();
        let cases = file["cases"].as_array().unwrap();
        let mut wrong = 0;
        for case in cases {
            let body = case["body"].as_str().unwrap();
            let mut got = mentioned(body, &names);
            got.sort();
            let mut want: Vec<String> = serde_json::from_value(case["expect"].clone()).unwrap();
            want.sort();
            if got != want {
                wrong += 1;
                if wrong <= 20 {
                    eprintln!("{} {body:?}: host {got:?}, client {want:?}", case["kind"]);
                }
            }
        }
        eprintln!("{} bodies, {wrong} differ", cases.len());
        assert_eq!(wrong, 0);
    }

    #[test]
    fn split_code_and_spoiler_work_scales_with_input() {
        for unit in [
            "## `a\n||x`\n",
            "> ## `a\n> ||x`\n",
            "- `a\n- ||x`\n",
            "A|B\n---|---\n`a|b\n||x`|y\n\n",
            "<details>\n<summary>`a</summary>\n||x`\n</details>\n",
        ] {
            let measure = |len: usize| {
                let mut body = unit.repeat(len.div_ceil(unit.len()));
                body.truncate(len);
                PARSE_STEPS.with(|steps| steps.set(0));
                let text = visible(&body).text;
                if unit.starts_with("##") {
                    assert!(!text.contains('x'), "hidden word at {len}");
                    assert!(text.starts_with("`a\n"));
                }
                PARSE_STEPS.with(|steps| steps.get())
            };
            let quarter = measure(8192);
            let full = measure(32768);
            assert!(quarter > 0 && full < quarter * 6, "{unit:?} {quarter} -> {full}");
        }
    }

    #[test]
    fn hostile_input_stays_fast() {
        let n: Vec<String> = (0..1000).map(|i| format!("a{i:03}")).collect();
        let body = "@a".repeat(16_000);
        let started = std::time::Instant::now();
        assert!(mentioned(&body, &n).is_empty());
        let body = "`".repeat(30_000) + &"@a001 ".repeat(100);
        assert!(!mentioned(&body, &n).is_empty());
        // Emphasis runs go through the delimiter stack.
        let body = "*_~~a ".repeat(10_000) + &"**a_ ~~".repeat(10_000) + "https://x.y/*@a001";
        assert_eq!(mentioned(&body, &n), ["a001"]);
        let body = "||a ".repeat(5_000) + &"> *".repeat(2_000) + "@a002";
        assert_eq!(mentioned(&body, &n), ["a002"]);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }
}
