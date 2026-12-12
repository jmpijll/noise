// Colour maths for themes: WCAG contrast and the custom-theme derivation.
// Pure functions, no DOM, so scripts/check-theme-contrast.mjs can run the same
// code the client runs. Exposes globalThis.NoisePalette.
(root => {
  const hex6 = /^#[0-9a-f]{6}$/i;

  // '#rrggbb', '#rgb', 'rgb(r,g,b)' or 'rgba(r,g,b,a)' → [r, g, b, a].
  function parse(color) {
    const value = String(color).trim();
    let m = /^#([0-9a-f]{3})$/i.exec(value);
    if (m) return [...m[1]].map(c => parseInt(c + c, 16)).concat(1);
    m = /^#([0-9a-f]{6})$/i.exec(value);
    if (m) return [0, 2, 4].map(i => parseInt(m[1].slice(i, i + 2), 16)).concat(1);
    m = /^rgba?\(\s*([\d.]+)\s*,\s*([\d.]+)\s*,\s*([\d.]+)\s*(?:,\s*([\d.]+)\s*)?\)$/i.exec(value);
    if (m) return [+m[1], +m[2], +m[3], m[4] === undefined ? 1 : +m[4]];
    throw new Error('Unsupported colour: ' + color);
  }
  const toHex = rgb => '#' + rgb.slice(0, 3).map(v => Math.round(Math.max(0, Math.min(255, v))).toString(16).padStart(2, '0')).join('');
  const rgba = (color, alpha) => { const [r, g, b] = parse(color); return `rgba(${r}, ${g}, ${b}, ${alpha})`; };

  // Paint translucent layers (topmost first) over an opaque base; returns hex.
  function composite(...layers) {
    let [r, g, b] = parse(layers[layers.length - 1]);
    for (let i = layers.length - 2; i >= 0; i--) {
      const [lr, lg, lb, a] = parse(layers[i]);
      r += (lr - r) * a; g += (lg - g) * a; b += (lb - b) * a;
    }
    return toHex([r, g, b]);
  }
  function mix(a, b, amount) {
    const x = parse(a), y = parse(b);
    return toHex(x.map((v, i) => v + (y[i] - v) * amount));
  }
  function luminance(color) {
    return parse(color).slice(0, 3).reduce((sum, byte, i) => {
      const v = byte / 255;
      return sum + [0.2126, 0.7152, 0.0722][i] * (v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4);
    }, 0);
  }
  function contrast(a, b) {
    const x = luminance(a), y = luminance(b);
    return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05);
  }
  // Move `color` toward `ink` until it reaches `min` against every surface.
  function readable(color, surfaces, ink, min = 4.5) {
    for (let step = 0; step <= 40; step++) {
      const adjusted = mix(color, ink, step / 40);
      if (surfaces.every(s => contrast(adjusted, s) >= min)) return adjusted;
    }
    return ink;
  }
  const bestInk = color => contrast(color, '#ffffff') >= contrast(color, '#000000') ? '#ffffff' : '#000000';

  // Full token set from a canvas and an accent. Every text pair that
  // check-theme-contrast.mjs asserts for built-in themes holds here too:
  // the canvas is nudged away from the text colour until it leaves room for
  // 4.5:1 text on all surfaces, and every text colour is moved toward the
  // ink until it passes on the surfaces it is drawn on.
  function derive(canvas, accent) {
    if (!hex6.test(canvas) || !hex6.test(accent)) throw new Error('Expected #rrggbb colours');
    const tone = contrast(canvas, '#ffffff') >= contrast(canvas, '#000000') ? 'dark' : 'light';
    const dark = tone === 'dark';
    const ink = dark ? '#ffffff' : '#000000';
    const depth = dark ? '#000000' : '#ffffff';
    let s = canvas.toLowerCase();
    for (let i = 0; i < 40 && contrast(s, ink) < 9; i++) s = mix(s, depth, 0.06);
    const bg = dark
      ? [mix(s, '#000000', 0.45), mix(s, '#000000', 0.25), s, mix(s, '#ffffff', 0.045), mix(s, '#ffffff', 0.085), mix(s, '#ffffff', 0.13)]
      : [mix(s, '#000000', 0.08), mix(s, '#000000', 0.04), s, mix(s, '#ffffff', 0.7), mix(s, '#000000', 0.065), mix(s, '#000000', 0.11)];
    const upTo = n => bg.slice(0, n + 1);
    const lines = dark ? [0.06, 0.1, 0.16] : [0.08, 0.13, 0.22];
    const soft = dark ? 0.12 : 0.14;
    const accentSoft = rgba(accent, soft);
    // The accent also marks matched letters on the palette's selected row (bg4).
    const amber = readable(accent, [...upTo(4), composite(accentSoft, bg[1]), composite(accentSoft, bg[3])], ink);
    // A warning (keybind conflicts) is fg / fg2 on the accent wash over bg2.
    const warn = composite(accentSoft, bg[2]);
    const mentionBg = rgba(accent, 0.15), mentionRow = rgba(accent, 0.06);
    const status = dark
      ? {green: '#3ecf8e', red: '#f25f5c', blue: '#7aa7ff', live: '#c62f2f'}
      : {green: '#146c43', red: '#b42318', blue: '#1d4ed8', live: '#c62f2f'};
    const redSoft = rgba(status.red, dark ? 0.13 : 0.1);
    const red = readable(status.red, [...upTo(3), composite(redSoft, bg[1]), composite(redSoft, bg[3])], ink);
    const shade = dark ? '0, 0, 0' : '24, 24, 27';
    const tokens = {
      bg0: bg[0], bg1: bg[1], bg2: bg[2], bg3: bg[3], bg4: bg[4], bg5: bg[5],
      line: rgba(ink, lines[0]), line2: rgba(ink, lines[1]), line3: rgba(ink, lines[2]),
      fg: readable(mix(ink, s, 0.07), [...bg, warn], ink),
      fg2: readable(mix(s, ink, 0.7), [...upTo(4), warn], ink),
      // fg3 also sits on the palette's selected row (bg4).
      fg3: readable(mix(s, ink, 0.56), upTo(4), ink),
      fg4: mix(s, ink, 0.32),
      txt: readable(mix(ink, s, 0.13), upTo(3), ink),
      live: status.live, 'live-ink': '#ffffff', 'live-soft': rgba(status.live, dark ? 0.16 : 0.12),
      amber, 'amber-ink': bestInk(amber), 'amber-soft': accentSoft, 'amber-line': rgba(accent, 0.36),
      green: readable(status.green, upTo(3), ink), 'green-soft': rgba(status.green, 0.12), 'green-line': rgba(status.green, 0.4),
      red, 'red-ink': bestInk(red), 'red-soft': redSoft, 'red-line': rgba(status.red, 0.34),
      // Links also sit on mentioned messages (mention-row over bg2).
      blue: readable(status.blue, [...upTo(3), composite(mentionRow, bg[2])], ink), 'blue-soft': rgba(status.blue, 0.12),
      focus: amber,
      mention: readable(amber, [composite(mentionBg, mentionRow, bg[2])], ink),
      'mention-bg': mentionBg, 'mention-row': mentionRow,
      scrim: dark ? 'rgba(0, 0, 0, 0.6)' : 'rgba(24, 24, 27, 0.34)',
      'shadow-1': `0 6px 18px rgba(${shade}, ${dark ? 0.35 : 0.1})`,
      'shadow-2': `0 16px 40px rgba(${shade}, ${dark ? 0.5 : 0.14})`,
      'shadow-3': `0 40px 100px rgba(${shade}, ${dark ? 0.6 : 0.22})`,
      'wordmark-filter': dark ? 'brightness(0) invert(1)' : 'none',
    };
    return {tone, tokens};
  }

  root.NoisePalette = {parse, composite, mix, luminance, contrast, readable, derive};
})(globalThis);
