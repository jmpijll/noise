# Generates src/browser/emoji-data.mjs: every RGI emoji (the current Unicode
# set) for the emoji picker, in the Unicode emoji order and groups, with
# names, search keywords and skin-tone variants (owner feedback 1).
#
#   py -3.14 scripts/gen-emoji-data.py [--gemoji path/to/emoji.json]
#
# Offline, from what this machine has:
# - the set: Node's own ICU (`node` on PATH, ICU 78 / Unicode 17 in Node 26)
#   enumerates every string matching /^\p{RGI_Emoji}$/v (single code points,
#   keycaps, flags, tag flags, modifier and ZWJ sequences);
# - the order and groups: Windows' ICU (icu.dll) sorts them with the CLDR
#   emoji collation (und-u-co-emoji), which is the Unicode emoji order; each
#   group starts at its first emoji (GROUP_STARTS). Emoji newer than that ICU
#   (NEWER below) are placed by hand at the end of their group;
# - names: Python's unicodedata (Unicode 16 in Python 3.14) and ICU's
#   u_charName, sequence names composed from their parts (with the CLDR
#   names of the common ZWJ sequences, SEQUENCE_NAMES), country names from
#   ICU's uloc_getDisplayCountry;
# - keywords: the gemoji list (MIT) GitHub Desktop ships, if found or given
#   (aliases such as "thumbsup", "+1", "joy" and their tags), and the
#   shortcodes extras.mjs has always rendered.
import argparse, ctypes, functools, json, os, subprocess, sys, unicodedata

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = os.path.join(ROOT, 'src', 'browser', 'emoji-data.mjs')

ENUMERATE = r"""
const RGI = /^\p{RGI_Emoji}$/v, EMO = /^\p{Emoji}$/u, MODBASE = /^\p{Emoji_Modifier_Base}$/u;
const ZWJ = '‍', VS = '️';
const MODS = [0x1F3FB, 0x1F3FC, 0x1F3FD, 0x1F3FE, 0x1F3FF].map((c) => String.fromCodePoint(c));
const out = new Set(), elems = new Set();
for (let cp = 0x20; cp <= 0x10FFFF; cp++) {
  if (cp >= 0xD800 && cp <= 0xDFFF) continue;
  const c = String.fromCodePoint(cp);
  if (!EMO.test(c)) continue;
  for (const s of [c, c + VS]) if (RGI.test(s)) { out.add(s); elems.add(s); }
  if (cp > 0x2000) { elems.add(c); elems.add(c + VS); }
  if (MODBASE.test(c)) for (const m of MODS) if (RGI.test(c + m)) { out.add(c + m); elems.add(c + m); }
}
for (const k of '#*0123456789') if (RGI.test(k + VS + '⃣')) out.add(k + VS + '⃣');
for (let a = 0; a < 26; a++) for (let b = 0; b < 26; b++) { const s = String.fromCodePoint(0x1F1E6 + a, 0x1F1E6 + b); if (RGI.test(s)) out.add(s); }
for (const t of ['gbeng', 'gbsct', 'gbwls']) { const s = '\u{1F3F4}' + [...t].map((ch) => String.fromCodePoint(0xE0000 + ch.charCodeAt(0))).join('') + '\u{E007F}'; if (RGI.test(s)) out.add(s); }
const E = [...elems];
const found = [];
for (const x of E) for (const y of E) { const s = x + ZWJ + y; if (RGI.test(s)) { out.add(s); found.push([x, y]); } }
const P = [];
for (const p of ['🧑', '👨', '👩', '👧', '👦', '🧒']) { P.push(p); for (const m of MODS) P.push(p + m); }
for (const a of P) for (const m of E) for (const b of P) { const s = a + ZWJ + m + ZWJ + b; if (RGI.test(s)) { out.add(s); found.push([a, m, b]); } }
// Longer sequences: one more part anywhere in a shorter one, until none.
let layer = found;
while (layer.length) {
  const next = [], seen = new Set();
  for (const seq of layer) for (let i = 0; i <= seq.length; i++) for (const e of E) {
    const cand = [...seq.slice(0, i), e, ...seq.slice(i)], s = cand.join(ZWJ);
    if (seen.has(s)) continue;
    seen.add(s);
    if (RGI.test(s) && !out.has(s)) { out.add(s); next.push(cand); }
  }
  layer = next;
}
process.stdout.write(JSON.stringify({ icu: process.versions.icu, unicode: process.versions.unicode, list: [...out] }));
"""

GROUPS = ['Smileys & Emotion', 'People & Body', 'Animals & Nature', 'Food & Drink', 'Travel & Places', 'Activities', 'Objects', 'Symbols', 'Flags']
# The first emoji of each group in the Unicode emoji order (the Component
# group, 🏻 to 🦳, is left out: skin tones are chosen, hair goes in sequences).
GROUP_STARTS = ['😀', '👋', '🏻', '🐵', '🍇', '🌍', '🎃', '👓', '🏧', '🏁']
COMPONENT = 2
# Newer than Windows' ICU: name and group by hand (Unicode 16.0 and 17.0).
NEWER = {
    0x1FAE9: ('face with bags under eyes', 0), 0x1FAEA: ('distorted face', 0), 0x1FAEF: ('fight cloud', 0),
    0x1FAC6: ('fingerprint', 1),
    0x1FABE: ('leafless tree', 2), 0x1FAC8: ('hairy creature', 2), 0x1FACD: ('orca', 2),
    0x1FADC: ('root vegetable', 3),
    0x1F6D8: ('landslide', 4),
    0x1FADF: ('splatter', 5),
    0x1FA89: ('harp', 6), 0x1FA8A: ('trombone', 6), 0x1FA8E: ('treasure chest', 6), 0x1FA8F: ('shovel', 6),
}
SEQUENCE_NAMES = {
    '🐻‍❄️': 'polar bear', '🐈‍⬛': 'black cat', '🐕‍🦺': 'service dog', '🐦‍⬛': 'black bird', '🐦‍🔥': 'phoenix',
    '🍋‍🟩': 'lime', '🍄‍🟫': 'brown mushroom', '⛓️‍💥': 'broken chain', '😶‍🌫️': 'face in clouds', '😮‍💨': 'face exhaling',
    '😵‍💫': 'face with spiral eyes', '❤️‍🔥': 'heart on fire', '❤️‍🩹': 'mending heart', '🙂‍↔️': 'head shaking horizontally',
    '🙂‍↕️': 'head shaking vertically', '🏳️‍🌈': 'rainbow flag', '🏳️‍⚧️': 'transgender flag', '🏴‍☠️': 'pirate flag',
    '👁️‍🗨️': 'eye in speech bubble', '🧑‍🤝‍🧑': 'people holding hands', '👩‍❤️‍👨': 'couple with heart: woman, man',
    '🧑‍🎄': 'mx claus', '🧑‍🧑‍🧒': 'family: adult, adult, child', '🧑‍🧑‍🧒‍🧒': 'family: adult, adult, child, child',
    '🧑‍🧒': 'family: adult, child', '🧑‍🧒‍🧒': 'family: adult, child, child',
}
ROLES = {
    '⚕️': 'health worker', '🎓': 'student', '🏫': 'teacher', '⚖️': 'judge', '🌾': 'farmer', '🍳': 'cook', '🔧': 'mechanic',
    '🏭': 'factory worker', '💼': 'office worker', '🔬': 'scientist', '💻': 'technologist', '🎤': 'singer', '🎨': 'artist',
    '✈️': 'pilot', '🚀': 'astronaut', '🚒': 'firefighter', '🦯': 'with white cane', '🦼': 'in motorized wheelchair',
    '🦽': 'in manual wheelchair', '🍼': 'feeding baby', '🦰': 'red hair', '🦱': 'curly hair', '🦳': 'white hair', '🦲': 'bald',
    '🤝‍🧑': 'holding hands', '🩰': 'ballet dancer', '🐰': 'with bunny ears', '🫯': 'wrestling',
}
REGIONS = {'CQ': 'Sark', 'DG': 'Diego Garcia', 'EA': 'Ceuta & Melilla', 'EH': 'Western Sahara', 'IC': 'Canary Islands'}
PEOPLE = {'🧑': 'person', '👨': 'man', '👩': 'woman', '👧': 'girl', '👦': 'boy', '🧒': 'child'}
TONES = ['light skin tone', 'medium-light skin tone', 'medium skin tone', 'medium-dark skin tone', 'dark skin tone']
MODS = [chr(c) for c in range(0x1F3FB, 0x1F400)]
LEGACY = {
    '😀': 'grin', '😂': 'joy', '🤣': 'rofl', '😊': 'blush', '😍': 'heart_eyes', '🥰': 'smiling_hearts', '😎': 'sunglasses',
    '🤔': 'thinking', '😮': 'open_mouth', '😭': 'sob', '😤': 'triumph', '😡': 'rage', '🤯': 'mind_blown', '🥳': 'party',
    '😴': 'sleeping', '🫠': 'melting', '🫡': 'salute', '🤡': 'clown', '💀': 'skull', '👻': 'ghost', '👍': 'thumbsup',
    '👎': 'thumbsdown', '👏': 'clap', '🙌': 'raised_hands', '🙏': 'pray', '🤝': 'handshake', '👌': 'ok_hand', '✌️': 'peace',
    '🤞': 'crossed_fingers', '💪': 'muscle', '🫶': 'heart_hands', '👀': 'eyes', '❤️': 'heart', '🔥': 'fire', '✨': 'sparkles',
    '💯': '100', '🎉': 'tada', '🏆': 'trophy', '🚀': 'rocket', '🎮': 'video_game', '🎧': 'headphones', '🎤': 'mic',
    '📯': 'airhorn', '🎵': 'musical_note', '🍕': 'pizza', '☕': 'coffee', '🍺': 'beer', '🍿': 'popcorn',
}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--gemoji', default=os.path.expandvars(r'%LOCALAPPDATA%\GitHubDesktop'))
    args = ap.parse_args()

    run = subprocess.run(['node', '-'], input=ENUMERATE, capture_output=True, text=True, encoding='utf-8', check=True)
    data = json.loads(run.stdout)
    rgi = data['list']

    icu = ctypes.CDLL('icu.dll')
    err = ctypes.c_int(0)
    icu.ucol_open.restype = ctypes.c_void_p
    col = icu.ucol_open(b'und@collation=emoji', ctypes.byref(err))
    assert err.value <= 0, 'no emoji collation in icu.dll'
    icu.ucol_strcoll.argtypes = [ctypes.c_void_p, ctypes.c_wchar_p, ctypes.c_int, ctypes.c_wchar_p, ctypes.c_int]
    icu.u_isdefined.argtypes = [ctypes.c_int32]
    icu.u_isdefined.restype = ctypes.c_int8
    icu.u_charName.argtypes = [ctypes.c_int32, ctypes.c_int, ctypes.c_char_p, ctypes.c_int32, ctypes.POINTER(ctypes.c_int)]
    icu.uloc_getDisplayCountry.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_wchar_p, ctypes.c_int32, ctypes.POINTER(ctypes.c_int)]

    def char_name(c):
        if ord(c) in NEWER:
            return NEWER[ord(c)][0]
        n = unicodedata.name(c, '')
        if not n:
            buf = ctypes.create_string_buffer(256)
            e = ctypes.c_int(0)
            icu.u_charName(ord(c), 0, buf, 256, ctypes.byref(e))
            n = buf.value.decode()
        return n.lower()

    def country(code):
        if code in REGIONS:
            return REGIONS[code]
        buf = ctypes.create_unicode_buffer(128)
        e = ctypes.c_int(0)
        icu.uloc_getDisplayCountry(('und_' + code).encode(), b'en', buf, 128, ctypes.byref(e))
        return buf.value if buf.value and buf.value != code else code

    strip = lambda s: ''.join(c for c in s if c not in MODS)
    bare = lambda s: s.replace('️', '')
    parts = lambda s: s.split('‍')

    def name(s):
        if s in SEQUENCE_NAMES:
            return SEQUENCE_NAMES[s]
        cps = [ord(c) for c in s]
        if len(cps) == 2 and all(0x1F1E6 <= c <= 0x1F1FF for c in cps):
            return 'flag: ' + country(''.join(chr(c - 0x1F1E6 + 65) for c in cps))
        if cps[0] == 0x1F3F4 and len(cps) > 2 and 0xE0000 < cps[1] < 0xE007F:
            sub = ''.join(chr(c - 0xE0000) for c in cps[1:-1])
            return 'flag: ' + {'gbeng': 'England', 'gbsct': 'Scotland', 'gbwls': 'Wales'}.get(sub, sub)
        if s.endswith('⃣'):
            return 'keycap: ' + s[0]
        tones = [TONES[MODS.index(c)] for c in s if c in MODS]
        if tones:
            base = name_of_base(strip(s))
            seen = []
            for t in tones:
                if t not in seen:
                    seen.append(t)
            return base + ': ' + ', '.join(seen)
        return name_of_base(s)

    def name_of_base(s):
        if s in SEQUENCE_NAMES:
            return SEQUENCE_NAMES[s]
        p = parts(s)
        if len(p) == 1:
            return char_name(bare(s)[0]) if len(bare(s)) == 1 else ' '.join(char_name(c) for c in bare(s))
        # A person and a sign: "woman running", "man technologist".
        gender = {'♀️': 'woman', '♂️': 'man'}
        head, rest = p[0], p[1:]
        if all(x in PEOPLE for x in p):
            return 'family: ' + ', '.join(PEOPLE[x] for x in p)
        if len(p) == 3 and p[1] in ('❤️',) and p[0] in PEOPLE and p[2] in PEOPLE:
            return 'couple with heart: ' + PEOPLE[p[0]] + ', ' + PEOPLE[p[2]]
        if len(p) == 4 and p[1] == '❤️' and p[2] == '💋':
            return 'kiss: ' + PEOPLE.get(p[0], 'person') + ', ' + PEOPLE.get(p[3], 'person')
        if len(p) == 3 and p[1] == '🤝' and p[0] in PEOPLE:
            return {'👩👨': 'woman and man holding hands', '👨👨': 'men holding hands', '👩👩': 'women holding hands'}.get(p[0] + p[2], 'people holding hands')
        words = []
        who = None
        arrow = rest and rest[-1] == '➡️'
        if arrow:
            rest = rest[:-1]
        for x in rest:
            if x in gender:
                who = gender[x]
        others = [x for x in rest if x not in gender]
        if head in PEOPLE and others:
            role = ' '.join(ROLES.get(x, char_name(bare(x)[0])) for x in others)
            if len(others) == 2 and others[-1] in PEOPLE:
                role = ROLES.get(others[0], char_name(bare(others[0])[0]))
                words = ['people ' + role] if head == '🧑' else [PEOPLE[head] + ' and ' + PEOPLE[others[-1]] + ' ' + role]
            else:
                words = [PEOPLE[head] + ' ' + role]
        else:
            base = char_name(bare(head)[0])
            for prefix in ('person ', 'man ', 'woman '):
                if base.startswith(prefix):
                    base = base[len(prefix):]
                    break
            if who and ' person' in ' ' + base + ' ':
                words = [(' ' + base + ' ').replace(' person ', ' ' + who + ' ').strip()]
            elif who:
                words = [who + ' ' + base]
            else:
                words = [base] + [ROLES.get(x, char_name(bare(x)[0])) for x in others]
        if arrow:
            words.append('facing right')
        return ' '.join(words)

    def compare(a, b):
        return icu.ucol_strcoll(col, a, -1, b, -1)

    rgi = [s for s in rgi if s not in MODS and s not in ('🦰', '🦱', '🦳', '🦲')]
    # Skin-tone variants: the same sequence with every modifier one tone.
    by_base = {}
    for s in rgi:
        if any(c in MODS for c in s):
            by_base.setdefault(bare(strip(s)), []).append(s)
    entries = [s for s in rgi if not any(c in MODS for c in s)]
    plain = {bare(s): s for s in entries}
    tones = {}
    for key, variants in by_base.items():
        base = plain.get(key)
        if base is None:
            # Two people of different tones (🫱🏻‍🫲🏼, 👩🏻‍🤝‍👨🏼): the picker offers
            # their plain emoji (🤝, 👫) in one tone; these stay typeable.
            continue
        pick = []
        for m in MODS:
            same = [v for v in variants if set(c for c in v if c in MODS) == {m}]
            if same:
                pick.append(min(same, key=len))
        if len(pick) == 5:
            tones[base] = pick

    newer = lambda s: any(not icu.u_isdefined(ord(c)) for c in s)
    components = MODS + ['🦰', '🦱', '🦳', '🦲']
    known = sorted([s for s in entries if not newer(s)] + components, key=functools.cmp_to_key(compare))
    starts = [known.index(x) if x in known else None for x in GROUP_STARTS]
    assert all(x is not None for x in starts), 'a group start is missing'
    group_of = {}
    for i, s in enumerate(known):
        # The group whose start is the last one at or before it.
        group_of[s] = max((at, k) for k, at in enumerate(starts) if at <= i and k != COMPONENT)[1] if i >= starts[0] else 0
    ordered = [s for s in known if group_of[s] != COMPONENT and s not in components]
    late = [s for s in entries if newer(s)]
    for s in late:
        lead = [ord(c) for c in s if ord(c) in NEWER]
        if len(s.replace('️', '')) == 1 and lead:
            g = [k for k, at in enumerate(starts) if k != COMPONENT][NEWER[lead[0]][1]]
        else:
            # A sequence with a newer part goes in its first part's group.
            first = parts(s)[0]
            g = group_of.get(first, group_of.get(strip(first), 1))
        group_of[s] = g
    # Newer ones after the last of their group.
    for s in late:
        g = group_of[s]
        at = max((i for i, x in enumerate(ordered) if group_of[x] == g), default=len(ordered) - 1)
        ordered.insert(at + 1, s)

    keywords = {}
    gem = None
    for root, _, files in os.walk(args.gemoji) if os.path.isdir(args.gemoji) else []:
        if 'emoji.json' in files and os.path.basename(root) == 'app':
            gem = os.path.join(root, 'emoji.json')
    if os.path.isfile(args.gemoji):
        gem = args.gemoji
    if gem:
        for e in json.load(open(gem, encoding='utf-8')):
            if e.get('emoji'):
                keywords.setdefault(bare(e['emoji']), []).extend(e.get('aliases', []) + e.get('tags', []))
    for g, code in LEGACY.items():
        keywords.setdefault(bare(g), []).append(code)

    group_index = [k for k in range(len(GROUP_STARTS)) if k != COMPONENT]
    rows = []
    for s in ordered:
        n = name(s)
        words = set(n.replace(':', ' ').replace(',', ' ').split())
        kw = []
        for k in keywords.get(bare(s), []):
            if k not in kw and k not in words:
                kw.append(k)
        if group_of[s] not in group_index:
            raise SystemExit('no group for ' + s + ' ' + n + ' ' + str(group_of[s]))
        row = [s, n, ' '.join(kw), group_index.index(group_of[s])]
        if s in tones:
            row.append(tones[s])
        rows.append(row)

    with open(OUT, 'w', encoding='utf-8', newline='\n') as f:
        f.write('// Generated by scripts/gen-emoji-data.py: every RGI emoji of Unicode ' + data['unicode'] + '\n')
        f.write('// (ICU ' + data['icu'] + '), in the Unicode emoji order. Do not edit by hand.\n')
        f.write('// EMOJI rows: [emoji, name, keywords, group, skin tones (the five\n')
        f.write('// variants, light to dark, when it has them)]. Keywords include the\n')
        f.write('// gemoji aliases and tags (MIT, github.com/github/gemoji).\n')
        f.write('export const EMOJI_UNICODE = ' + json.dumps(data['unicode']) + ';\n')
        f.write('export const EMOJI_GROUPS = ' + json.dumps(GROUPS, ensure_ascii=False) + ';\n')
        f.write('export const EMOJI = [\n')
        for r in rows:
            f.write(json.dumps(r, ensure_ascii=False, separators=(',', ':')) + ',\n')
        f.write('];\n')
    print('wrote', OUT, len(rows), 'emoji,', sum(1 for r in rows if len(r) > 4), 'with skin tones,', len(rgi), 'sequences in all')


if __name__ == '__main__':
    main()
