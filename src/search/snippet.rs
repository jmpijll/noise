//! Where an FTS5 snippet came from in its document (WP5 summary,
//! `first_mark_in_code`).
//!
//! FTS5 does not report where a `snippet()` starts, and its text can occur
//! in the document more than once: as a substring of other tokens
//! (`needle` inside `needlesuffix`), or as an identical run of tokens that
//! FTS5 passed over (its sentence-start bonus can pick a later copy). So
//! the host works the window out as FTS5 does, on token positions:
//!
//! - [`tokens`]: the token boundaries of the index's tokenizer (`unicode61
//!   remove_diacritics 2`), from SQLite 3.50's own tables, the same table
//!   the client mirrors (`FTS5_SEPARATORS` in `src/browser/search.mjs`).
//! - [`fold_token`]: the tokenizer's case and diacritic fold (`FTS5_FOLDS`),
//!   so phrase instances are found in Rust from the already-loaded `body`
//!   without any per-result SQLite `highlight()` re-MATCH queries.
//! - [`select`] is `fts5SnippetFunction`'s window choice
//!   (`fts5SnippetScore`, `fts5SentenceFinderCb`): every instance's centred
//!   window and the sentence start before it (+120 at the start, +100
//!   elsewhere), the first best kept.
//! - The window is checked against the snippet's text (the ellipses and the
//!   run of the document between them). Should it ever not match, the
//!   first token-aligned window whose text matches is used instead: equal
//!   text, and so the same answer unless two windows are identical.

use std::sync::OnceLock;

/// What `snippet()` puts before and after a window that does not reach the
/// document's start or end.
const ELLIPSIS: &str = "…";

const FTS5_SEPARATORS: &str = concat!(
    "0,2f;b,6;1b,5;1b,2e;2,6;3,0;2,2;3,0;4,0;18,0;20,0;1cb,3;d,d;6,6;2,0;2,80;6,0;9,0;6,1;2,0;6",
    "f,0;8c,7;d1,5;2a,1;5,0;2,36;2c,1;c,4;2,15;3,1;2c,14;b,3;3,0;64,0;2,e;3,6;10,1;2,d;2,0;2,0;",
    "1f,1a;5c,a;3b,8;3,3;1d,3;2,8;2,2;2,4;3,e;1b,2;3,0;86,1a;2,3;37,2;2,11;2,6;b,3;b,0;11,2;39,",
    "0;2,6;3,1;3,2;a,0;b,1;f,1;7,1;6,2;39,0;2,4;5,1;3,2;4,0;1f,1;4,0;c,2;39,0;2,7;2,2;2,2;15,1;",
    "d,1;10,2;39,0;2,6;3,1;3,2;9,1;b,1;d,0;12,0;3c,4;4,2;2,3;a,0;1c,7;7,2;3b,6;2,2;2,3;8,1;c,1;",
    "1c,0;3,1;39,0;2,6;2,2;2,3;8,1;c,1;1f,1;3b,6;2,2;2,3;a,0;b,1;16,0;9,1;47,0;5,5;2,0;2,7;13,2",
    ";3d,0;3,6;5,0;8,8;b,1;56,0;3,5;2,1;c,5;34,1e;15,b;32,16;6,a;2,23;2,e;2,c;51,13;c,5;7,3;5,2",
    ";2,2;3,6;4,3;e,b;2,0;b,5;5c,0;262,b;28,9;67,0;26d,1;12,0;1b,1;4f,2;25,2;1e,4;1c,1;1f,1;41,",
    "22;2,3;2,0;23,e;9b,0;77,b;5,b;5,0;4,1;6b,10;8,1;15,21;18,4;3,1;36,9;2,1c;3,0;21,6;2,5;53,4",
    ";30,10;16,22;4,2;1f,c;39,d;9,3;25,13;4,4;3f,1;41,7;9,18;5,0;5,2;cc,26;16,3;1be,0;2,2;c,2;e",
    ",2;e,2;e,1;2,64;6,5;b,4;c,4;12,19;17,20;10,1;2,3;2,1;b,0;2,2;6,5;2,0;2,0;2,0;5,0;c,1;5,4;6",
    ",3;2,0;41,263;d,26;1a,a;52,4d;17,1ff;2,74;1f,3b8;4,9;18c,5;5,2;8,3;2,1;71,0;f,0;61,4e;2,b;",
    "45,19;2,58;d,d5;1b,b;5,4;4,18;a,6;6,1;6,2;5a,3;4,0;5b,0;95,1;5,9;21,23;1d,1e;c,1d;9,0;10,1",
    "f;b,26;10,3e;2,ff;19c1,3f;5691,36;38,1;10e,2;60,f;21,0;51,7;9,16;a,1;68,1;78,0;4,0;5,0;18,",
    "8;b,3;3b,3;9,1;33,10;a,1;11,11;7,2;2c,9;18,c;c,0;21,3;30,1a;11,1;4a,d;d,0;9,1;f,3;18,2;2,0",
    ";35,0;2,2;3,1;6,1;2,0;1d,1;c,6;4,1;ed,a;2c13,0;37f,1;7f,1;3ff,0;1b1f,0;b,0;89,f;17d,1;bd,1",
    ";3,19;7,6;a,22;2,12;2,3;94,0;2,e;b,6;1b,5;1b,a;7b,6;2,6;b,4;103,2;35,8;3a,10;7,b;35,2d;1a2",
    ",0;31,0;487,0;c8,0;20,0;c2,2;2,1;6,3;29,2;5,0;11,8;27,0;ba,6;4c1,2;36,15;33,2;2e,11;3f,2;2",
    "5,d;c,3;3d,2;31,d;5,3;4e3,c;db9,3;4ade,2d;11,3;606e,f5;b,26;3,b4;23,45;bb,56;36b,0;1a,0;20",
    ",0;1a,0;20,0;1a,0;20,0;1a,0;20,0;1a,0;172d,1;10f,2b;5,63;d,e;3,d;3,e;2,e;31,1e;2,3b;5,2a;4",
    "c,1c;e,2a;6,8;8,1;af,20;10,5;2,45;4,13;d,24;2,4;16,10;10,3e;2,0;2,b5;2,3;4,3d;3,3;d,17;94,",
    "45;5,a;31,45;3b,73;c088e,0;1f,5f;81,ef",
);

/// The separator ranges of [`FTS5_SEPARATORS`] (hex "gap,len" pairs, the
/// gap from the previous range's end): inclusive code point ranges.
fn separators() -> &'static [(u32, u32)] {
    static RANGES: OnceLock<Vec<(u32, u32)>> = OnceLock::new();
    RANGES.get_or_init(|| {
        let mut out = Vec::new();
        let mut end = 0u32;
        for pair in FTS5_SEPARATORS.split(';') {
            let (gap, len) = pair.split_once(',').expect("gap,len");
            let gap = u32::from_str_radix(gap, 16).expect("hex gap");
            let len = u32::from_str_radix(len, 16).expect("hex len");
            out.push((end + gap, end + gap + len));
            end += gap + len;
        }
        out
    })
}

/// A token character of unicode61 (categories L*, N*, Co, and code points
/// SQLite's table does not know).
fn token_char(c: u32) -> bool {
    if c >= 0x10_0000 {
        return true;
    }
    let seps = separators();
    let at = seps.partition_point(|&(_, hi)| hi < c);
    seps.get(at).is_none_or(|&(lo, _)| lo > c)
}

/// `sqlite3Fts5UnicodeIsdiacritic`: a combining diacritic, which stays in
/// a token it does not start.
fn diacritic(c: u32) -> bool {
    (768..=817).contains(&c)
        && if c < 800 {
            (0x0802_9FDFu32 >> (c - 768)) & 1 == 1
        } else {
            (0x0003_61F8u32 >> (c - 800)) & 1 == 1
        }
}

/// The tokens of `text` as unicode61 reads them: `[start, end)` byte
/// offsets, in order (a token's position is its index).
pub(crate) fn tokens(text: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    for (i, ch) in text.char_indices() {
        let mut c = u32::from(ch);
        // As SQLite reads UTF-8 (READ_UTF8): U+FFFE and U+FFFF are U+FFFD.
        if c & 0xFFFF_FFFE == 0xFFFE {
            c = 0xFFFD;
        }
        if token_char(c) || (start.is_some() && diacritic(c)) {
            start.get_or_insert(i);
        } else if let Some(s) = start.take() {
            out.push((s, i));
        }
    }
    if let Some(s) = start {
        out.push((s, text.len()));
    }
    out
}

/// `sqlite3Fts5UnicodeFold` with `remove_diacritics 2`, mirrored from
/// `src/browser/search.mjs` (`scripts/fts5-tables.py`).
const FTS5_FOLDS: &str = concat!(
    "b5,1,1,307;b,6,1,=61;6,1,1,20;1,1,1,-64;1,4,1,=65;4,4,1,=69;4,1,1,20;1,2,1,-63;2,4,1,=6f;",
    "5,1,1,20;1,4,1,=75;4,1,1,-64;1,1,1,20;2,5,1,=61;5,2,2,-84;3,4,1,=65;4,4,1,=69;5,2,1,-83;",
    "2,4,1,=6f;6,4,1,=75;4,1,1,-84;2,1,1,-86;1,6,1,=61;6,7,1,=63;7,2,1,-aa;2,1,1,-ab;1,1,1,1;",
    "2,a,1,=65;a,7,1,=67;7,2,1,-bc;2,1,1,-bd;1,1,1,1;2,9,1,=69;a,1,1,1;2,1,1,-ca;1,2,1,-cb;2,1,1,-cc;",
    "2,6,1,=6c;6,2,2,1;4,6,1,=6e;7,1,1,1;2,6,1,=6f;6,1,1,1;2,5,1,=72;5,2,1,-e7;2,6,1,=73;6,2,1,-ee;",
    "2,3,1,=74;3,1,1,1;2,c,1,=75;c,2,1,=77;2,2,1,=79;2,2,1,-ff;2,5,1,=7a;5,1,1,-10c;2,1,1,d2;1,2,2,1;",
    "4,1,1,ce;1,1,1,1;2,2,1,cd;2,1,1,1;3,1,1,4f;1,1,1,ca;1,1,1,cb;1,1,1,1;2,1,1,cd;1,1,1,cf;2,1,1,d3;",
    "1,1,1,d1;1,1,1,1;4,1,1,d3;1,1,1,d5;2,1,1,d6;1,2,1,=6f;2,2,2,1;4,1,1,da;1,1,1,1;2,1,1,da;3,1,1,1;",
    "2,1,1,da;1,2,1,=75;2,2,1,d9;2,2,2,1;4,1,1,db;1,1,1,1;4,1,1,1;8,2,1,=1c6;3,2,1,=1c9;3,2,1,=1cc;",
    "3,2,1,=61;2,2,1,=69;2,2,1,=6f;2,a,1,=75;b,2,1,=61;2,3,2,1;6,2,1,=67;2,2,1,=6b;2,4,1,=6f;4,1,1,1;",
    "2,1,1,-186;1,2,1,=1f3;3,2,1,=67;2,1,1,-61;1,1,1,-38;1,2,1,=6e;2,2,1,=61;2,2,2,1;4,4,1,=61;",
    "4,4,1,=65;4,4,1,=69;4,4,1,=6f;4,4,1,=72;4,4,1,=75;4,1,1,-1a5;1,2,1,-1a6;2,1,1,-1a7;1,1,1,1;",
    "2,2,1,=68;2,1,1,-82;2,2,2,1;4,2,1,=61;2,2,1,=65;2,8,1,=6f;8,2,1,=79;8,1,1,2a2b;1,1,1,1;2,1,1,-a3;",
    "1,1,1,2a28;3,1,1,1;2,1,1,-c3;1,1,1,45;1,1,1,47;1,5,2,1;ba,5,1,=0;6,7,1,=0;9,2,2,=0;c,1,1,=0;",
    "8,6,1,=0;a,2,1,=0;3,2,1,=0;15,1,1,74;2b,2,2,1;6,1,1,1;10,1,1,26;2,3,1,25;4,1,1,40;2,2,1,3f;",
    "3,11,1,20;12,9,1,20;1f,1,1,1;d,1,1,8;1,1,1,-1e;1,1,1,-19;4,1,1,-f;1,1,1,-16;2,c,2,1;18,1,1,-36;",
    "1,1,1,-30;3,1,1,-3c;1,1,1,-40;2,1,1,1;2,1,1,-7;1,1,1,1;3,3,1,-82;3,10,1,50;10,20,1,20;50,11,2,1;",
    "2a,1b,2,1;36,1,1,f;1,7,2,1;f,2c,2,1;61,26,1,30;b6f,26,1,1c60;27,1,1,1c60;6,1,1,1c60;",
    "d33,1,1,-1d9f;1,2,1,-1da0;2,4,1,=62;4,2,1,-1da5;2,2,1,-1da6;2,8,1,=64;8,2,1,-1daf;2,8,1,=65;",
    "8,2,1,-1db8;2,2,1,-1db9;2,2,1,-1dba;2,8,1,=68;8,2,1,-1dc3;2,3,1,=69;3,5,1,=6b;5,2,1,-1dca;",
    "2,6,1,=6c;6,2,1,-1dd1;2,4,1,=6d;4,2,1,-1dd6;2,6,1,=6e;6,2,1,-1ddd;2,6,1,=6f;6,2,1,-1de4;",
    "2,3,1,=70;3,7,1,=72;7,2,1,-1ded;2,8,1,=73;8,2,1,-1df6;2,6,1,=74;6,2,1,-1dfd;2,8,1,=75;",
    "8,2,1,-1e06;2,2,1,=76;2,2,1,-1e09;2,8,1,=77;8,2,1,-1e12;2,2,1,=78;2,2,1,-1e15;2,2,1,-1e16;",
    "2,5,1,=7a;5,1,1,-1e2e;1,1,1,-1e23;1,1,1,-1e21;1,1,1,-1e20;2,1,1,-1e28;3,1,1,-1dbf;2,18,1,=61;",
    "18,10,1,=65;10,4,1,=69;4,18,1,=6f;18,e,1,=75;e,8,1,=79;8,3,2,1;e,8,1,-8;10,6,1,-8;10,8,1,-8;",
    "10,8,1,-8;10,6,1,-8;11,4,2,-8;f,8,1,-8;20,8,1,-8;10,8,1,-8;10,8,1,-8;10,2,1,-8;2,2,1,-4a;",
    "2,1,1,-9;2,1,1,-1c05;a,4,1,-56;4,1,1,-9;c,2,1,-8;2,2,1,-64;e,2,1,-8;2,2,1,-70;2,1,1,-7;c,2,1,-80;",
    "2,2,1,-7e;2,1,1,-9;12a,1,1,-1d5d;4,1,1,-20bf;1,1,1,-20ca;7,1,1,1c;2e,10,1,10;23,1,1,1;",
    "333,1a,1,1a;74a,2f,1,30;60,1,1,1;2,1,1,-29f7;1,1,1,-ee6;1,1,1,-29e7;3,3,2,1;6,1,1,-2a1c;",
    "1,1,1,-29fd;1,1,1,-2a1f;1,1,1,-2a1e;2,1,1,1;3,1,1,1;9,2,1,-2a3f;2,32,2,1;6b,2,2,1;7,1,1,1;",
    "794e,17,2,1;40,c,2,1;a2,7,2,1;10,1f,2,1;47,2,2,1;4,1,1,-8a04;1,5,2,1;d,1,1,1;2,1,1,-a528;3,2,2,1;",
    "10,5,2,1;a,1,1,-a544;5777,1a,1,20;4df,28,1,28",
);

struct FoldRun {
    start: u32,
    last: u32,
    step: u32,
    fixed: bool,
    val: i32,
}

fn fold_runs() -> &'static [FoldRun] {
    static RUNS: OnceLock<Vec<FoldRun>> = OnceLock::new();
    RUNS.get_or_init(|| {
        let mut out = Vec::new();
        let mut start = 0u32;
        for run in FTS5_FOLDS.split(';') {
            let mut parts = run.split(',');
            let gap = u32::from_str_radix(parts.next().expect("gap"), 16).expect("hex gap");
            let n = u32::from_str_radix(parts.next().expect("n"), 16).expect("hex n");
            let step: u32 = parts.next().expect("step").parse().expect("step");
            let to = parts.next().expect("to");
            start += gap;
            let (fixed, val) = if let Some(hex) = to.strip_prefix('=') {
                (true, i32::from_str_radix(hex, 16).expect("hex fixed"))
            } else if let Some(hex) = to.strip_prefix('-') {
                (false, -i32::from_str_radix(hex, 16).expect("hex neg"))
            } else {
                (false, i32::from_str_radix(to, 16).expect("hex pos"))
            };
            out.push(FoldRun {
                start,
                last: start + (n - 1) * step,
                step,
                fixed,
                val,
            });
        }
        out
    })
}

fn fold_code(c: u32) -> u32 {
    if c < 128 {
        return if (65..=90).contains(&c) { c + 32 } else { c };
    }
    let runs = fold_runs();
    let idx = runs.partition_point(|r| r.start <= c);
    if idx > 0 {
        let r = &runs[idx - 1];
        if c <= r.last && (c - r.start).is_multiple_of(r.step) {
            return if r.fixed {
                r.val as u32
            } else {
                (c as i32 + r.val) as u32
            };
        }
    }
    c
}

/// Fold a token exactly as SQLite FTS5's `unicode61 remove_diacritics 2` does.
pub(crate) fn fold_token(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        let mut c = u32::from(ch);
        if c & 0xFFFF_FFFE == 0xFFFE {
            c = 0xFFFD;
        }
        let f = fold_code(c);
        if f != 0
            && let Some(fc) = char::from_u32(f)
        {
            out.push(fc);
        }
    }
    out
}

/// One phrase of a query's body: its FTS5 expression (`body : "word" *`),
/// its folded tokens and whether its last token matches as a prefix.
#[derive(Debug, Clone)]
pub(crate) struct Phrase {
    pub expr: String,
    pub size: usize,
    pub folded: Vec<String>,
    pub prefix: bool,
}

impl Phrase {
    pub(crate) fn new(word: &str, prefix: bool) -> Self {
        let quoted = format!("\"{}\"", word.replace('"', "\"\""));
        let folded: Vec<String> = tokens(word)
            .into_iter()
            .map(|(a, b)| fold_token(&word[a..b]))
            .collect();
        let size = folded.len();
        Self {
            expr: format!("body : {quoted}{}", if prefix { " *" } else { "" }),
            size,
            folded,
            prefix,
        }
    }
}

/// How the window was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Found {
    /// FTS5's own choice, worked out and matching the snippet.
    Chosen(usize),
    /// The first window whose text matches the snippet (FTS5's choice did
    /// not; never expected).
    Matched(usize),
}

impl Found {
    pub(crate) fn at(self) -> usize {
        match self {
            Found::Chosen(at) | Found::Matched(at) => at,
        }
    }
}

/// Where the first mark of `snippet` (the row's `snippet()` over `body`,
/// before clipping: plain text and marks alternating) starts in `body`,
/// in bytes; `None` without a mark. `phrases`: the query's body phrases,
/// in the order of the expression; `n_token`: the snippet's tokens.
pub(crate) fn first_mark(
    body: &str,
    phrases: &[Phrase],
    snippet: &[String],
    n_token: usize,
) -> Option<Found> {
    if snippet.len() < 2 || snippet[1].is_empty() {
        return None;
    }
    let toks = tokens(body);
    let shown = snippet.concat();
    let lead = snippet[0].len();
    let inst = instances(body, &toks, phrases);
    let sizes: Vec<usize> = phrases.iter().map(|p| p.size).collect();
    let start = select(body, &toks, &inst, &sizes, n_token);
    if let Some(at) = check(body, &toks, start, n_token, &shown, lead) {
        return Some(Found::Chosen(at));
    }
    (0..toks.len().max(1))
        .find_map(|start| check(body, &toks, start, n_token, &shown, lead))
        .map(Found::Matched)
}

/// The instances of every phrase in `body` as `(position, phrase)`, in
/// FTS5's order (position, then phrase), computed directly in Rust from the
/// folded tokens without any per-result SQLite queries.
fn instances(body: &str, toks: &[(usize, usize)], phrases: &[Phrase]) -> Vec<(usize, usize)> {
    let doc_tokens: Vec<String> = toks.iter().map(|&(a, b)| fold_token(&body[a..b])).collect();
    let mut out = Vec::new();
    for (k, phrase) in phrases.iter().enumerate() {
        let m = phrase.folded.len();
        if m == 0 || m > doc_tokens.len() {
            continue;
        }
        let last = m - 1;
        for p in 0..=doc_tokens.len() - m {
            let mut matched = true;
            for j in 0..last {
                if doc_tokens[p + j] != phrase.folded[j] {
                    matched = false;
                    break;
                }
            }
            if matched {
                let last_ok = if phrase.prefix {
                    doc_tokens[p + last].starts_with(&phrase.folded[last])
                } else {
                    doc_tokens[p + last] == phrase.folded[last]
                };
                if last_ok {
                    out.push((p, k));
                }
            }
        }
    }
    out.sort_unstable();
    out
}

/// The first token of every sentence (`fts5SentenceFinderCb`): the first
/// token, and each one preceded by white space after a `.` or `:`.
fn sentence_starts(body: &str, toks: &[(usize, usize)]) -> Vec<usize> {
    let bytes = body.as_bytes();
    let mut out = Vec::new();
    for (pos, &(start, _)) in toks.iter().enumerate() {
        if pos == 0 {
            out.push(0);
            continue;
        }
        let mut i = start;
        let mut c = 0u8;
        while i > 0 {
            c = bytes[i - 1];
            if !matches!(c, b' ' | b'\t' | b'\n' | b'\r') {
                break;
            }
            i -= 1;
        }
        // White space all the way back leaves c white space: no sentence.
        if i != start && (c == b'.' || c == b':') {
            out.push(pos);
        }
    }
    out
}

/// `fts5SnippetScore`: the score of the window of `n_token` tokens from
/// `from`, and the start of a window centred on its instances.
fn score(inst: &[(usize, usize)], sizes: &[usize], n_doc: usize, from: usize, n_token: usize) -> (u64, usize) {
    let end = from + n_token;
    let mut seen = vec![false; sizes.len()];
    let (mut score, mut first, mut last) = (0u64, None::<i64>, 0i64);
    for &(off, phrase) in inst {
        if off >= from && off < end {
            score += if seen[phrase] { 1 } else { 1000 };
            seen[phrase] = true;
            first.get_or_insert(off as i64);
            last = (off + sizes[phrase]) as i64;
        }
    }
    let first = first.unwrap_or(-1);
    let (n_doc, n_token) = (n_doc as i64, n_token as i64);
    // C division: truncated toward zero, as Rust's.
    let mut adj = first - (n_token - (last - first)) / 2;
    if adj + n_token > n_doc {
        adj = n_doc - n_token;
    }
    (score, adj.max(0) as usize)
}

/// `fts5SnippetFunction`'s choice of the window's first token.
fn select(body: &str, toks: &[(usize, usize)], inst: &[(usize, usize)], sizes: &[usize], n_token: usize) -> usize {
    let n_doc = toks.len();
    let firsts = sentence_starts(body, toks);
    let (mut best, mut best_start) = (0u64, 0usize);
    for &(io, _) in inst {
        let (s, adj) = score(inst, sizes, n_doc, io, n_token);
        if s > best {
            best = s;
            best_start = adj;
        }
        if !firsts.is_empty() && n_doc > n_token {
            let mut jj = 0;
            while jj + 1 < firsts.len() && firsts[jj + 1] <= io {
                jj += 1;
            }
            if firsts[jj] < io {
                let (s, _) = score(inst, sizes, n_doc, firsts[jj], n_token);
                let s = s + if firsts[jj] == 0 { 120 } else { 100 };
                if s > best {
                    best = s;
                    best_start = firsts[jj];
                }
            }
        }
    }
    best_start
}

/// Whether the window from token `start` gives the snippet's text
/// (`shown`, marks left out): where its first mark (`lead` bytes in) is in
/// `body`.
fn check(body: &str, toks: &[(usize, usize)], start: usize, n_token: usize, shown: &str, lead: usize) -> Option<usize> {
    let n_doc = toks.len();
    if start > 0 && start >= n_doc {
        return None;
    }
    let from = if start > 0 { toks[start].0 } else { 0 };
    let range_end = start + n_token - 1;
    let to_end = range_end + 1 >= n_doc;
    let to = if to_end { body.len() } else { toks[range_end].1 };
    let head = if start > 0 { ELLIPSIS } else { "" };
    let tail = if to_end { "" } else { ELLIPSIS };
    let text = &body[from..to];
    let same = shown.len() == head.len() + text.len() + tail.len()
        && shown.starts_with(head)
        && shown[head.len()..].starts_with(text)
        && shown.ends_with(tail);
    (same && lead >= head.len()).then(|| from + lead - head.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::{MARK_CLOSE, MARK_OPEN};
    use rusqlite::{Connection, params};

    /// The table is the client's (`src/browser/search.mjs`), character for
    /// character: both come from scripts/fts5-tables.py.
    #[test]
    fn separators_are_the_clients() {
        let js = include_str!("../browser/search.mjs");
        let start = js.find("const FTS5_SEPARATORS =").expect("the client's table");
        let end = start + js[start..].find(";\n").or_else(|| js[start..].find(";\r\n")).expect("its end");
        let table: String = js[start..end]
            .split('\'')
            .skip(1)
            .step_by(2)
            .collect();
        assert_eq!(table, FTS5_SEPARATORS);
    }

    #[test]
    fn folds_are_the_clients() {
        let js = include_str!("../browser/search.mjs");
        let start = js.find("const FTS5_FOLDS =").expect("the client's fold table");
        let end = start + js[start..].find(";\n").or_else(|| js[start..].find(";\r\n")).expect("its end");
        let table: String = js[start..end]
            .split('\'')
            .skip(1)
            .step_by(2)
            .collect();
        assert_eq!(table, FTS5_FOLDS);
    }

    #[test]
    fn folds_match_sqlite() {
        let db = Connection::open_in_memory().unwrap();
        fts(&db);
        let samples = [
            "Hello", "NAÏVE", "Café", "Été", "ÜBER", "Straße", "Μήλο", "Привет",
            "e\u{0301}x", "a\u{0308}o\u{0308}u\u{0308}", "ﬁle", "X-RAY", "A\u{0300}B",
        ];
        let tx = db.unchecked_transaction().unwrap();
        for (i, s) in samples.iter().enumerate() {
            tx.execute(
                "INSERT INTO history_search (rowid, body, scope) VALUES (?1, ?2, '')",
                params![i as i64 + 1, s],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        let mut stmt = db
            .prepare("SELECT term FROM vocab WHERE doc = ?1 AND col = 'body' ORDER BY offset")
            .unwrap();
        for (i, s) in samples.iter().enumerate() {
            let sqlite_terms: Vec<String> = stmt
                .query_map([i as i64 + 1], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            let rust_terms: Vec<String> = tokens(s)
                .into_iter()
                .map(|(a, b)| fold_token(&s[a..b]))
                .collect();
            assert_eq!(rust_terms, sqlite_terms, "sample {s:?}");
        }
    }

    fn fts(db: &Connection) {
        db.execute_batch(
            "CREATE VIRTUAL TABLE history_search USING fts5(body, scope,
                 tokenize = 'unicode61 remove_diacritics 2', prefix = '2 3');
             CREATE VIRTUAL TABLE vocab USING fts5vocab(history_search, instance);",
        )
        .unwrap();
    }

    /// Token boundaries as SQLite's own unicode61 finds them: each code
    /// point below U+3000 and a sample above, between two letters, and
    /// some runs of several.
    #[test]
    fn tokens_match_sqlite() {
        let db = Connection::open_in_memory().unwrap();
        fts(&db);
        let mut docs: Vec<String> = (0u32..0x3000)
            .chain((0x3000..0x11_0000).step_by(61))
            .chain([0xFFFE, 0xFFFF, 0xFFFD, 0x10_0000, 0x10_FFFF, 0x1F600, 0x0301, 0x0331, 0x0332])
            .filter_map(char::from_u32)
            .filter(|&c| c != '\0')
            .map(|c| format!("a{c}b"))
            .collect();
        docs.extend(
            [
                "e\u{301}x \u{301}a a_b x▒y 😀z 中文 l'été naïve",
                "  lead. Next: one\ttwo\n\nthree ‘quoted’ — dash 3.14 v1.2.3",
                "\u{301}\u{301} ̃ ́a",
                "",
                "   ",
            ]
            .map(str::to_owned),
        );
        let tx = db.unchecked_transaction().unwrap();
        for (i, d) in docs.iter().enumerate() {
            tx.execute("INSERT INTO history_search (rowid, body, scope) VALUES (?1, ?2, '')", params![i as i64 + 1, d])
                .unwrap();
        }
        tx.commit().unwrap();
        let mut counts = std::collections::HashMap::new();
        {
            let mut all = db.prepare("SELECT doc, count(*) FROM vocab WHERE col = 'body' GROUP BY doc").unwrap();
            let rows = all.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, usize>(1)?))).unwrap();
            for row in rows {
                let (doc, n) = row.unwrap();
                counts.insert(doc, n);
            }
        }
        let mut wrong = Vec::new();
        for (i, d) in docs.iter().enumerate() {
            let want = counts.get(&(i as i64 + 1)).copied().unwrap_or(0);
            if tokens(d).len() != want {
                wrong.push((d.chars().map(|c| format!("{:04X}", u32::from(c))).collect::<Vec<_>>().join(" "), want));
            }
        }
        assert!(wrong.is_empty(), "{} differ, e.g. {:?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    }

    /// A small deterministic generator (no dependency).
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self, n: usize) -> usize {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 33) % n as u64) as usize
        }
    }

    /// The window worked out here is the one FTS5's snippet() took, for
    /// bodies built to tie: repeated words and runs, sentence starts (`.`
    /// and `:` before white space, at and away from the start), words
    /// inside longer ones, multi-token words and prefixes.
    #[test]
    fn windows_are_the_ones_fts5_chose() {
        let db = Connection::open_in_memory().unwrap();
        fts(&db);
        let words = [
            "needle", "needlesuffix", "hay", "stack", "alpha", "beta", "x-ray", "gamma", "é", "naïve", "intro",
        ];
        let seps = [" ", " ", " ", ". ", ": ", ", ", "\n", ".\n", " — ", "  ", "."];
        let mut rng = Lcg(0x5EED);
        let mut bodies = Vec::new();
        for i in 0..600 {
            let n = 1 + rng.next(if i % 3 == 0 { 120 } else { 40 });
            let mut body = String::new();
            // Some bodies repeat one run, so identical windows exist.
            let run: Vec<usize> = (0..rng.next(30) + 1).map(|_| rng.next(words.len())).collect();
            for k in 0..n {
                if i % 4 == 0 && k % 37 == 0 {
                    for &w in &run {
                        body.push_str(words[w]);
                        body.push(' ');
                    }
                }
                body.push_str(words[rng.next(words.len())]);
                body.push_str(seps[rng.next(seps.len())]);
            }
            bodies.push(body);
        }
        // Built to mislead a text search: the window's text also ends inside
        // a longer word earlier (`needle` in `needlesuffix`), and identical
        // runs where the sentence-start bonus takes the later copy.
        for k in [1, 11, 22, 23, 24, 30] {
            let run = format!("{}needle", "intro ".repeat(k));
            bodies.push(format!("{run}suffix {}
{run}", "padding ".repeat(30)));
        }
        for at in [0, 5, 23] {
            let copy: Vec<String> = (0..30).map(|i| if i == at { "needle".to_owned() } else { format!("w{i}") }).collect();
            let copy = copy.join(" ");
            bodies.push(format!("{}, {copy} end.
{copy}", "lead ".repeat(30).trim_end()));
            bodies.push(format!("{}, {copy} end:	{copy} after", "lead ".repeat(30).trim_end()));
        }
        let tx = db.unchecked_transaction().unwrap();
        for (i, b) in bodies.iter().enumerate() {
            tx.execute("INSERT INTO history_search (rowid, body, scope) VALUES (?1, ?2, '')", params![i as i64 + 1, b])
                .unwrap();
        }
        tx.commit().unwrap();
        let queries: Vec<Vec<(&str, bool)>> = vec![
            vec![("needle", false)],
            vec![("needle", true)],
            vec![("ne", true)],
            vec![("hay", false), ("stack", false)],
            vec![("alpha", false), ("alpha", false)],
            vec![("x-ray", false)],
            vec![("e", false)],
            vec![("naive", false), ("be", true)],
            vec![("intro", false), ("gamma", false), ("st", true)],
        ];
        let (mut chosen, mut marked, mut elsewhere) = (0, 0, 0);
        for q in &queries {
            let phrases: Vec<Phrase> = q.iter().map(|&(w, prefix)| Phrase::new(w, prefix)).collect();
            let expr = phrases.iter().map(|p| p.expr.clone()).collect::<Vec<_>>().join(" AND ");
            let mut stmt = db
                .prepare(
                    "SELECT rowid, snippet(history_search, 0, char(1), char(2), '…', 24), body
                     FROM history_search WHERE history_search MATCH ?1",
                )
                .unwrap();
            let rows: Vec<(i64, String, String)> = stmt
                .query_map([&expr], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            for (id, snip, body) in rows {
                let mut parts = vec![String::new()];
                for c in snip.chars() {
                    match c {
                        MARK_OPEN | MARK_CLOSE => parts.push(String::new()),
                        c => parts.last_mut().unwrap().push(c),
                    }
                }
                let Some(found) = first_mark(&body, &phrases, &parts, 24) else {
                    assert!(parts.len() < 2, "{expr} in {id}: a mark not placed: {snip:?}");
                    continue;
                };
                marked += 1;
                assert!(matches!(found, Found::Chosen(_)), "{expr} in {id}: not FTS5's window: {snip:?}\n{body:?}");
                chosen += 1;
                let at = found.at();
                assert!(body[at..].starts_with(&parts[1]), "{expr} in {id}: the mark's own text is there");
                // Where the snippet's text first occurs as a string (the
                // rule this replaced) is often not where FTS5 took it from.
                let joined = parts.concat();
                let head = if joined.starts_with(ELLIPSIS) && parts[0].starts_with(ELLIPSIS) { ELLIPSIS.len() } else { 0 };
                let tail = if joined.ends_with(ELLIPSIS) { ELLIPSIS.len() } else { 0 };
                let naive = body.find(&joined[head..joined.len() - tail]).map(|p| p + parts[0].len() - head);
                if naive != Some(at) {
                    elsewhere += 1;
                }
            }
        }
        assert!(marked > 1_000, "{marked} marked snippets");
        assert_eq!(chosen, marked);
        assert!(elsewhere > 0, "the bodies include windows a text search would misplace");
    }
}
