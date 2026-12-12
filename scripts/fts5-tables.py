# Generator for the FTS5 unicode61 tables in src/browser/search.mjs
# (FTS5_SEPARATORS, FTS5_FOLDS), from the bundled SQLite's sqlite3.c
# (libsqlite3-sys 0.35.0, SQLite 3.50.2, in the cargo registry): ports
# sqlite3Fts5UnicodeCategory, sqlite3Fts5UnicodeFold and
# fts5_remove_diacritic over their own arrays. Writes the two encoded
# tables to the current directory:
#   python scripts/fts5-tables.py [path/to/sqlite3.c]  ->  fts5-seps.txt, fts5-folds.txt
# Without a path, the source is found through `cargo metadata` (the
# libsqlite3-sys package this workspace locks), run from the repository.
import json, os, re, subprocess, sys
def source():
    if len(sys.argv) > 1:
        return sys.argv[1]
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    meta = json.loads(subprocess.run(['cargo', 'metadata', '--format-version', '1', '--locked'], cwd=root, check=True, capture_output=True, text=True).stdout)
    pkg = next(p for p in meta['packages'] if p['name'] == 'libsqlite3-sys')
    return os.path.join(os.path.dirname(pkg['manifest_path']), 'sqlite3', 'sqlite3.c')
F = source()
s = open(F, encoding='utf-8', errors='replace').read()
assert '#define SQLITE_VERSION        "3.50.2"' in s
def nums(body):
    return [int(x, 0) for x in re.findall(r'0x[0-9A-Fa-f]+|\d+', body)]
def arr(name):
    m = re.search(r'static u16 ' + name + r'\[\] = \{(.*?)\};', s, re.S)
    return nums(m.group(1))
# --- categories (separators)
B, M, D = arr('aFts5UnicodeBlock'), arr('aFts5UnicodeMap'), arr('aFts5UnicodeData')
def cat(c):
    if c >= 1 << 20: return 0
    lo, hi = B[c >> 16], B[1 + (c >> 16)]
    key = c & 0xFFFF; res = -1
    while hi > lo:
        t = (hi + lo) // 2
        if key >= M[t]: res = t; lo = t + 1
        else: hi = t
    if res < 0: return 0
    if key >= M[res] + (D[res] >> 5): return 0
    r = D[res] & 0x1F
    if r != 30: return r
    return 5 if ((key - M[res]) & 1) else 9
TOK = {0, 5, 6, 7, 8, 9, 30, 13, 14, 15, 31}
# --- folding
fold_src = s[s.index('static int fts5_remove_diacritic(int c, int bComplex){'):]
aDia = nums(re.search(r'unsigned short aDia\[\] = \{(.*?)\};', fold_src, re.S).group(1))
chars_body = re.search(r'unsigned char aChar\[\] = \{(.*?)\};', fold_src, re.S).group(1)
aChar = []
for tok in [t.strip() for t in chars_body.split(',') if t.strip()]:
    hib = '|HIBIT' in tok
    v = tok.replace('|HIBIT', '').strip()
    v = 0 if v in ('0', '\'\\0\'') else (ord(v[1]) if v.startswith("'") else int(v, 0))
    aChar.append(v | (0x80 if hib else 0))
assert len(aChar) == len(aDia), (len(aChar), len(aDia))
fsrc = s[s.index('static int sqlite3Fts5UnicodeFold(int c, int eRemoveDiacritic){'):]
aEntry = [tuple(map(int, t)) for t in re.findall(r'\{(\d+), (\d+), (\d+)\}', re.search(r'aEntry\[\] = \{(.*?)\};', fsrc, re.S).group(1))]
aiOff = nums(re.search(r'aiOff\[\] = \{(.*?)\};', fsrc, re.S).group(1))
def remove_diacritic(c, complex_):
    key = (c << 3) | 7; res = 0; lo, hi = 0, len(aDia) - 1
    while hi >= lo:
        t = (hi + lo) // 2
        if key >= aDia[t]: res = t; lo = t + 1
        else: hi = t - 1
    if not complex_ and (aChar[res] & 0x80): return c
    return c if c > (aDia[res] >> 3) + (aDia[res] & 7) else (aChar[res] & 0x7F)
def fold(c, rd=2):
    ret = c
    if c < 128:
        if 65 <= c <= 90: ret = c + 32
    elif c < 65536:
        lo, hi, res = 0, len(aEntry) - 1, -1
        while hi >= lo:
            t = (hi + lo) // 2
            if c - aEntry[t][0] >= 0: res = t; lo = t + 1
            else: hi = t - 1
        code, flags, n = aEntry[res]
        if c < code + n and 0 == (1 & flags & (code ^ c)):
            ret = (c + aiOff[flags >> 1]) & 0xFFFF
        if rd: ret = remove_diacritic(ret, rd == 2)
    elif 66560 <= c < 66600:
        ret = c + 40
    return ret
if __name__ == '__main__':
    # Separators: hex "gap,len" from the previous range's end.
    ranges = []; start = None
    for c in range(0x100000):
        sep = cat(c) not in TOK
        if sep and start is None: start = c
        if not sep and start is not None: ranges.append((start, c - 1)); start = None
    out = []; prev = 0
    for a, b in ranges:
        out.append(format(a - prev, 'x') + ',' + format(b - a, 'x')); prev = b
    open('fts5-seps.txt', 'w').write(';'.join(out))
    # Folds of non-ASCII code points that change: runs "gap,count,step,to"
    # (hex; gap from the previous run's start; `to`: the first one's fold
    # as a delta, d<hex> / -<hex>, or =<hex> when every one folds to that
    # same code point, 0 meaning dropped).
    changed = [(c, fold(c)) for c in range(128, 0x110000) if fold(c) != c]
    runs = []
    for c, f in changed:
        if runs:
            r = runs[-1]
            last = r['start'] + (r['n'] - 1) * r['step']
            for step in ([r['step']] if r['n'] > 1 else [1, 2]):
                if c == last + step and ((r['kind'] == 'd' and f - c == r['v']) or (r['kind'] == '=' and f == r['v'])):
                    r['n'] += 1; r['step'] = step; break
            else:
                r = None
            if r: continue
        kind, v = ('=', 0) if f == 0 else ('d', f - c)
        runs.append({'start': c, 'n': 1, 'step': 1, 'kind': kind, 'v': v})
    # A run of one that folds to a fixed letter (accents removed) is better as `=`: merge those.
    merged = []
    for r in runs:
        target = r['start'] + r['v']
        if merged:
            m = merged[-1]
            mlast = m['start'] + (m['n'] - 1) * m['step']
            if r['n'] == 1 and m['kind'] == '=' and m['v'] == target and r['start'] == mlast + m['step']:
                m['n'] += 1; continue
            if r['n'] == 1 and m['n'] == 1 and m['start'] + m['v'] == target and r['start'] == m['start'] + 1:
                m['kind'] = '='; m['v'] = target; m['n'] = 2; m['step'] = 1; continue
        merged.append(dict(r))
    enc = []; prev = 0
    for r in merged:
        v = ('=' + format(r['v'], 'x')) if r['kind'] == '=' else (('-' + format(-r['v'], 'x')) if r['v'] < 0 else format(r['v'], 'x'))
        enc.append(','.join([format(r['start'] - prev, 'x'), format(r['n'], 'x'), str(r['step']), v])); prev = r['start']
    open('fts5-folds.txt', 'w').write(';'.join(enc))
    print('seps', len(ranges), 'folds changed', len(changed), 'runs', len(merged), 'bytes', len(';'.join(enc)), file=sys.stderr)
    for ch in 'ήηΗÉéйЙİıß':
        print(ch, hex(ord(ch)), '->', hex(fold(ord(ch))), repr(chr(fold(ord(ch)))) if fold(ord(ch)) else 'drop', file=sys.stderr)
    print('U+0301 ->', fold(0x301), file=sys.stderr)
