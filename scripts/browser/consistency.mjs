// Opens the shipped surfaces with synthetic data and measures them against the
// general rules in docs/design-system/README.md: button, dialog, touch, focus
// and name. A new variant fails here even when its CSS uses the right tokens.
//   node scripts/browser/consistency.mjs [--binary <noise-server>] [--only desktop,touch,phone]
// NOISE_DESIGN_SHOTS=<folder> also saves a PNG of each surface.
import assert from 'node:assert/strict';
import { mkdir, writeFile } from 'node:fs/promises';
import { launchBrowser } from './cdp.mjs';
import { startDevUi, installCleanup } from '../dev-ui.mjs';
import { poller, q, wait } from './util.mjs';

const arg = name => { const i = process.argv.indexOf(name); return i < 0 ? undefined : process.argv[i + 1]; };
const shots = process.env.NOISE_DESIGN_SHOTS;
const { waitFor } = poller(100, 45000);
const MODES = {
  desktop: { width: 1240, height: 800 },
  touch: { width: 1240, height: 800, touch: true },
  phone: { width: 390, height: 844, touch: true, mobile: true },
};

// Departures already on record. Add one only with the decision or the reason.
const EXEMPT = {
  // A list with its own header, and the sign-in card, which tightens on a phone.
  dialog: ['context-dialog', 'reauth'],
  // W122: two short Test buttons share an 80 px column.
  button: ['.mic-test-toggle', '#play-test-sound'],
  // Search boxes draw one field around an icon, the text and a key.
  field: ['#palette-input', '#settings-search', '#reauth-password'], // and sign-in keeps its 40 px field
  // The focus ring is drawn on the wrapper or by the control's own handle.
  focus: ['#message', '#split-people', '#split-chat', '#palette-input', '#settings-search', '.sr-only'],
  touch: [
    '#channels button', '.sec-add', '.sec-toggle', '.channels-create-section', // W25, W26: docked rows and headings
    '.post-who', // the avatar beside it opens the same profile
    // Neighbours are closer than 44 px, so these stop where they meet them.
    '.pal-f > button',
    '#message', '#split-people', '#split-chat', // the text itself, and drag handles for a mouse
  ],
};

const show = id => `document.getElementById('${id}').showModal()`;
const menuOn = sel => `${q(sel)}.dispatchEvent(new MouseEvent('contextmenu', { bubbles:true, cancelable:true, clientX:120, clientY:200 }))`;
const key = init => `document.activeElement?.blur(); document.body.dispatchEvent(new KeyboardEvent('keydown', { bubbles:true, cancelable:true, ...${JSON.stringify(init)} }))`;
const managed = (title, label, kind) => `import('/client/management.mjs').then(m => m.openDialog({ title:'${title}', lead:'Synthetic text.',
  actions:[{ label:'Cancel', kind:'cancel' }, { label:'${label}', kind:'${kind}', run() {} }] }))`;
// [name, how to open it, what to measure, modes it exists in]
const SURFACES = [
  ['chat', 'true', 'body'],
  ['server menu', "document.querySelector('#server-actions').click()", '#server-menu', ['desktop', 'touch']],
  ['message menu', menuOn('#feed .post'), ':popover-open'],
  ['channel menu', menuOn('#channels button[data-id]'), ':popover-open', ['desktop', 'touch']],
  ...['server-picker', 'account-editor', 'delete-dialog', 'unsent-dialog', 'invite-editor', 'theme-editor', 'context-dialog']
    .map(id => [id, show(id), '#' + id]),
  ['saved theme', "document.querySelector('#delete-theme').hidden = false; " + show('theme-editor'), '#theme-editor'],
  ['sign in again', show('reauth'), '#reauth'],
  ['question', "window.noiseAsk({ title:'Sign out?', lead:'Synthetic text.', action:'Sign out', danger:true })", '.ask-dialog'],
  ['form dialog', managed('Create channel', 'Create channel', 'primary'), '#mgmt-dialog'],
  ['delete dialog', managed('Delete Raiders?', 'Delete role', 'danger'), '#mgmt-dialog'],
  ['direct messages', "document.querySelector('.server-mark.home').click()", '#navigation', ['desktop', 'touch']],
  ['back', "document.querySelector('.server-mark:not(.home)').click()", '#navigation', ['desktop', 'touch']],
  ['palette', key({ key: 'k', code: 'KeyK', ctrlKey: true }), 'dialog.palette'],
  ['toast', "import('/client/streaming.mjs').then(m => m.toast('probe', 'Sharing video only', 'The browser didn’t include audio.', 'Change source', () => {}, { persistent:true, dismissible:true }))", '.stream-toast'],
];

// Runs in the page and returns the departures it finds.
function measure(name, selector, touch, exempt) {
  const root = document.querySelector(selector);
  if (!root) return ['is missing: ' + selector];
  const out = [];
  const shown = e => e.checkVisibility({ opacityProperty: true, visibilityProperty: true }) && e.getBoundingClientRect().width > 1;
  const px = v => parseFloat(v) || 0;
  const near = (a, b) => Math.abs(a - b) < .6;
  const token = (prop, value) => { const e = document.createElement('i'); e.style[prop] = value; document.body.append(e); const v = px(getComputedStyle(e)[prop]); e.remove(); return v; };
  const text = e => (e?.textContent || '').replace(/\s+/g, ' ').trim();
  const label = e => e.getAttribute('aria-label')?.trim()
    || (e.getAttribute('aria-labelledby') || '').split(/\s+/).map(id => text(document.getElementById(id))).join(' ').trim()
    || [...(e.labels || [])].map(text).join(' ').trim() || (e.matches('input,select,textarea') ? '' : text(e)) || e.title;
  const say = e => (e.id ? '#' + e.id : e.tagName.toLowerCase() + '.' + String(e.className?.baseVal ?? e.className).trim().replace(/\s+/g, '.')) + ' “' + (label(e) || '').slice(0, 30) + '”';
  const probe = document.createElement('i'); probe.style.color = 'var(--line2)'; root.append(probe);
  const lineColour = getComputedStyle(probe).color; probe.remove();
  const tap = token('width', 'var(--tap)');

  const controls = [...root.querySelectorAll('button,a[href],input:not([type=hidden]),select,textarea,summary,[role=button],[role=slider],[tabindex="0"]')].filter(shown);
  const grown = [];
  for (const e of controls) {
    const s = getComputedStyle(e), r = e.getBoundingClientRect(), off = e.disabled || e.getAttribute('aria-disabled') === 'true';
    if (!label(e) && !(e.tabIndex < 0 && e.matches('[aria-hidden=true]'))) out.push('name: ' + say(e) + ' has no accessible name');

    // design: button. Full-width sign-in and stage controls are not `.btn`.
    if (e.matches('.btn, .dialog-actions button') && !e.matches('.icon-button') && !e.matches(exempt.button.join())) {
      const want = [['height', r.height, touch ? tap : token('height', 'var(--ctl-h)')], ['side padding', px(s.paddingLeft), token('width', 'var(--control-pad-x)')],
        ['corners', px(s.borderTopLeftRadius), token('width', 'var(--control-radius)')], ['weight', px(s.fontWeight), 600]];
      for (const [what, got, expected] of want) {
        const fits = what === 'height' ? got > expected - .6 && (touch || got < expected + .6 || e.scrollHeight > 32) : near(got, expected);
        if (!fits) out.push(`button: ${say(e)} ${what} is ${got}, not ${expected}`);
      }
    }

    // design: field. One text field for Settings and dialogs.
    if (e.closest('dialog') && e.matches('select, input:not([type=checkbox], [type=radio], [type=range], [type=file], [type=color]), textarea') && !e.closest('.sel') && !e.matches(exempt.field.join())) {
      const least = touch ? tap : token('height', 'var(--text-field-h)');
      if (r.height < least - .6 || (!touch && !e.matches('textarea') && r.height > least + .6)) out.push(`field: ${say(e)} is ${r.height} high, not ${least}`);
      if (!near(px(s.paddingLeft), token('width', 'var(--control-pad-x)'))) out.push(`field: ${say(e)} side padding is ${s.paddingLeft}`);
      if (!near(px(s.borderTopLeftRadius), token('width', 'var(--control-radius)'))) out.push(`field: ${say(e)} corners are ${s.borderTopLeftRadius}`);
      if (s.borderTopColor !== lineColour) out.push(`field: ${say(e)} has its own border colour`);
    }

    if (!off && !e.matches(exempt.focus.join())) {
      // The ring must come with the focus, on the control or on its wrapper.
      const parts = [e, e.closest('label'), e.nextElementSibling, e.parentElement].filter(Boolean).flatMap(n => ['', '::before', '::after'].map(part => [n, part]));
      const rings = () => parts.map(([n, part]) => { const f = getComputedStyle(n, part); return f.outlineStyle !== 'none' && px(f.outlineWidth) >= 2 && f.outlineColor !== 'rgba(0, 0, 0, 0)'; });
      document.activeElement?.blur();
      const before = rings();
      e.focus({ preventScroll: true, focusVisible: true });
      if (document.activeElement === e) {
        if (!rings().some((on, i) => on && !before[i])) out.push('focus: ' + say(e) + ' shows no focus outline');
      }
    }

    // design: touch. The drawn box, its ::after hit area or its label counts.
    if (touch && !off && !e.matches(exempt.touch.join())) {
      const after = getComputedStyle(e, '::after');
      const boxes = [[r.width, r.height]];
      if (after.content !== 'none' && after.position === 'absolute')
        {
        boxes.push([px(after.width), px(after.height)]);
        const x = r.left + e.clientLeft + px(after.left), y = r.top + e.clientTop + px(after.top);
        grown.push([e, { left: x, top: y, right: x + px(after.width), bottom: y + px(after.height) }]);
      }
      for (const l of [...(e.labels || [])]) { const b = l.getBoundingClientRect(); boxes.push([b.width, b.height]); }
      const inline = s.display === 'inline' || e.matches('.sr-only');
      if (!inline && !boxes.some(([w, h]) => w > tap - .6 && h > tap - .6)) {
        const best = boxes.at(-1).map(Math.round).join(' × ');
        out.push('touch: ' + say(e) + ' is ' + best);
      }
    }
  }

  if (root.matches('dialog')) {
    const s = getComputedStyle(root);
    const own = root.matches('.palette') || exempt.dialog.includes(root.id);
    if (!near(px(s.borderTopLeftRadius), token('width', 'var(--dialog-radius)'))) out.push('dialog: corners are ' + s.borderTopLeftRadius);
    if (!own && !near(px(s.paddingLeft), token('width', 'var(--dialog-pad)'))) out.push('dialog: side padding is ' + s.paddingLeft);
    if (!root.matches('[aria-label],[aria-labelledby]') || !label(root)) out.push('name: the dialog has no accessible name');
    const primary = controls.filter(e => e.matches('.btn-accent'));
    if (primary.length > 1) out.push('button: more than one primary, ' + primary.map(say).join(', '));
    const row = [...root.querySelectorAll('.dialog-actions button')].filter(shown);
    const cancel = row.findIndex(e => /^(Cancel|Close|Not now)$/.test(text(e)));
    // An action set apart on the left, such as Delete beside a saved theme, may precede it.
    if (cancel >= 0 && row.length > 1 && cancel === row.length - 1) out.push('button: ' + text(row[cancel]) + ' comes after the action');
  }
  // design: touch. A tap area may meet its neighbour's face and never cover it.
  for (const [e, hit] of grown) for (let clip = e.parentElement; clip; clip = clip.parentElement) {
    if (getComputedStyle(clip).overflowY === 'visible') continue;
    const c = clip.getBoundingClientRect();
    hit.top = Math.max(hit.top, c.top); hit.bottom = Math.min(hit.bottom, c.bottom);
  }
  for (const [e, hit] of grown) for (const other of controls) {
    if (other === e || e.contains(other) || other.contains(e) || other.matches('#feed, #message, pre')) continue;
    const o = other.getBoundingClientRect();
    const w = Math.min(hit.right, o.right) - Math.max(hit.left, o.left), h = Math.min(hit.bottom, o.bottom) - Math.max(hit.top, o.top);
    if (w > 1 && h > 1) out.push(`touch: ${say(e)} covers ${Math.round(w)} × ${Math.round(h)} of ${say(other)}`);
  }
  for (const e of root.querySelectorAll('*')) {
    if (/auto|scroll/.test(getComputedStyle(e).overflowY) && getComputedStyle(e).scrollbarColor === 'auto' && getComputedStyle(e).scrollbarWidth !== 'none') out.push('scrollbar: ' + say(e) + ' uses the system colours');
  }
  return [...new Set(out)];
}

async function run(host, mode) {
  const { width, height, touch = false, mobile = false } = MODES[mode];
  const b = await launchBrowser({ label: 'consistency-' + mode, disableGpu: true });
  const found = [];
  let surfaces = 0;
  try {
    await b.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
    if (touch) {
      await b.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
      await b.send('Emulation.setEmulatedMedia', { features: [{ name: 'pointer', value: 'coarse' }, { name: 'hover', value: 'none' }] });
    }
    // A phone says so and has no screen capture. Desktop Chromium in a small window has both wrong.
    if (mobile) await b.send('Page.addScriptToEvaluateOnNewDocument', { source: 'delete MediaDevices.prototype.getDisplayMedia' });
    if (mobile) await b.send('Emulation.setUserAgentOverride', { userAgent: 'Mozilla/5.0 (Linux; Android 16; Phone) AppleWebKit/537.36 Chrome/140.0 Mobile Safari/537.36',
      platform: 'Android', userAgentMetadata: { platform: 'Android', platformVersion: '16', architecture: '', model: 'Phone', mobile: true } });
    await b.navigate(host.signInUrl('jamie'));
    await waitFor(b, 'the demo server', "!document.querySelector('#panes').hidden && !!document.querySelector('#feed .post') && document.fonts.status === 'loaded'");
    if (touch) assert.ok(await b.evaluate("matchMedia('(pointer: coarse)').matches"), 'touch emulation is off');
    const check = async (name, selector) => {
      surfaces++;
      for (const line of await b.evaluate(`(${measure})(${JSON.stringify(name)}, ${JSON.stringify(selector)}, ${touch}, ${JSON.stringify(EXEMPT)})`)) found.push(`${mode} / ${name} / ${line}`);
      if (!shots) return;
      await mkdir(shots, { recursive: true });
      const { data } = await b.send('Page.captureScreenshot', { format: 'png' });
      await writeFile(`${shots}/${mode}-${name.replace(/\W+/g, '-')}.png`, Buffer.from(data, 'base64'));
    };
    for (const [name, code, selector, modes] of SURFACES) {
      if (modes && !modes.includes(mode)) continue;
      await b.evaluate(`(() => { ${code}; return true; })()`);
      await waitFor(b, name + ' to open', `!!document.querySelector(${JSON.stringify(selector)})?.checkVisibility()`, 5000).catch(() => {});
      await wait(200); // past --motion-surface
      await check(name, selector);
      await b.evaluate(`(() => { document.querySelectorAll('dialog[open]').forEach(d => d.close());
        document.querySelectorAll(':popover-open').forEach(p => p.hidePopover()); document.querySelectorAll('.stream-toast').forEach(t => t.remove()); return true; })()`);
      await wait(60);
    }
    await b.evaluate("(document.querySelector('#open-settings')).click(); true");
    await waitFor(b, 'Settings to open', "document.querySelector('#settings-editor').open", 5000);
    const pages = await b.evaluate("[...document.querySelectorAll('.settings-pages [data-page]')].filter(p => p.checkVisibility()).map(p => p.dataset.page)");
    const expected = ['profile', 'media', 'notif', 'appearance', 'keybinds', 'accessibility',
      'desktop', 'health', 'server', 'members', 'emojis'];
    assert.deepEqual(pages, expected.filter(page => !mobile || page !== 'keybinds'));
    if (mobile) {
      assert.ok(await b.evaluate("document.querySelector('#settings-editor').classList.contains('page-list') && !document.querySelector('[data-settings=profile]').checkVisibility()"));
      await b.evaluate(`(() => {
        const input = document.querySelector('#settings-search');
        input.value = 'echo cancellation';
        input.dispatchEvent(new Event('input'));
        document.querySelector('#settings-results [data-target="prefs-echo"]').click();
      })()`);
      await waitFor(b, 'Advanced result from the phone list', "document.querySelector('#prefs-echo').checkVisibility() && document.activeElement.id === 'prefs-echo'");
      assert.ok(await b.evaluate("document.querySelector('#settings-back').checkVisibility()"));
      await b.evaluate("document.querySelector('#settings-back').click(); true");
      await waitFor(b, 'Back to settings pages', "document.querySelector('#settings-editor').classList.contains('page-list') && document.activeElement.dataset.page === 'media'");
    }
    for (const page of pages) {
      await b.evaluate(`document.querySelector('.settings-pages [data-page="${page}"]').click(); true`);
      await wait(250);
      await check('settings ' + page, `#settings-editor [data-settings="${page}"]`);
    }
    // design: phone. What the device can't do is not offered.
    const wrong = await b.evaluate(`[${mobile ? "'windows-get','mac-get','share-resolution','share-codec','share-audio'" : "'install-card'"}]
      .filter(id => !document.getElementById(id).closest('[hidden]:not([data-settings],[data-disclosure])'))`);
    if (wrong.length) found.push(`${mode} / settings / phone: offers ${wrong.join(', ')}`);
    if (mobile && await b.evaluate("[...document.querySelectorAll('button')].some(e => /share (your )?screen/i.test(e.ariaLabel || e.textContent) && e.checkVisibility())")) found.push(mode + ' / chat / phone: offers screen sharing');
  } finally { await b.close().catch(() => {}); }
  return { mode, surfaces, found };
}

installCleanup();
const modes = (arg('--only') || Object.keys(MODES).join()).split(',');
const host = await startDevUi({ port: 0, seed: 'demo', sessionFile: false, binary: arg('--binary') || process.env.NOISE_TEST_SERVER_BINARY, log: () => {} });
try {
  const results = await Promise.all(modes.map(mode => run(host, mode)));
  for (const { mode, surfaces, found } of results) console.log(`${mode}: ${surfaces} surfaces, ${found.length} departures`);
  const all = results.flatMap(result => result.found);
  assert.deepEqual(all, [], 'See docs/design-system/README.md:\n' + all.join('\n'));
} finally { await host.close(); }
