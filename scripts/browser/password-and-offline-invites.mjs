// Password self-service (Part 2) and offline voice invites (Part 3) headless browser check.
//   NOISE_TEST_SERVER_BINARY=<exe> node scripts/browser/password-and-offline-invites.mjs
import assert from 'node:assert/strict';
import { launchBrowser } from './cdp.mjs';
import { startDevUi, installCleanup } from '../dev-ui.mjs';
import { q, poller, click } from './util.mjs';

const { waitFor } = poller(60);
const setValue = (b, sel, v) => b.evaluate(`(() => { const el = ${q(sel)}; if (!el) throw Error('missing ' + ${JSON.stringify(sel)}); el.value = ${JSON.stringify(v)}; el.dispatchEvent(new Event('input', { bubbles: true })); el.dispatchEvent(new Event('change', { bubbles: true })); })()`);

installCleanup();
const h = await startDevUi({ port: 0, seed: 'demo', voice: false, sessionFile: false, log: () => {} });
const browsers = [];
let passed = 0;
let failed = 0;

async function check(name, fn) {
  try {
    await fn();
    passed++;
    console.log('ok  ', name);
  } catch (e) {
    failed++;
    console.log('FAIL', name, e?.message || e);
  }
}

async function openClient(label, who = null) {
  const b = await launchBrowser({ label, disableGpu: true });
  browsers.push(b);
  await b.send('Emulation.setFocusEmulationEnabled', { enabled: true });
  await b.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false });
  await b.navigate(who ? h.signInUrl(who) : h.origin + '/client/');
  if (who) {
    await waitFor(b, who + ' signed in', "!document.getElementById('panes').hidden && !!document.querySelector('#channels [data-id]')", 30000);
  } else {
    await waitFor(b, 'sign-in form', "!document.getElementById('entry').hidden && !document.getElementById('login').hidden", 20000);
  }
  return b;
}

try {
  // 1. Settings -> Account -> Change password (owner with account)
  const J = await openClient('p8h-jamie', 'jamie');
  const secondJamie = await h.api(null, 'account', { op: 'sign_in', username: 'jamie', password: h.password });
  const newJamiePw = 'JamieNewPass!2026';

  await check('Settings › Account shows Change password and updates password while revoking other sessions', async () => {
    await click(J, '#open-settings');
    await waitFor(J, 'settings open', "!!document.querySelector('#settings-editor[open]')");
    await click(J, '.settings-pages [data-page="connection"]');
    await waitFor(J, 'change password card visible', "!document.getElementById('change-password-card').hidden");
    await setValue(J, '#pw-current', h.password);
    await setValue(J, '#pw-new', newJamiePw);
    await setValue(J, '#pw-confirm', 'mismatch123');
    await click(J, '#pw-submit');
    await waitFor(J, 'mismatch error', "document.getElementById('change-password-card').textContent.includes('do not match')");
    await setValue(J, '#pw-confirm', newJamiePw);
    await click(J, '#pw-submit');
    await waitFor(J, 'password changed feedback', "document.getElementById('change-password-card').textContent.includes('recovery code did not change')", 15000);
    // Second session revoked while Jamie's own session stays valid.
    const r = await fetch(h.hostBase + '/api/v1/request', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ session: secondJamie.token, request: { area: 'account', command: { op: 'whoami' } } }),
    }).then((x) => x.json());
    assert.equal(r.ok, false);
    assert.equal(r.error, 'unauthenticated');
  });

  // 2. Owner issues one-time reset code for Sanne (offline guest) via Settings › Members -> "Reset password…"
  let resetCode = '';
  const sanneId = h.members.sanne.member_id;
  await check('Settings › Members (owner only) issues a 24 h reset code with Copy button', async () => {
    await click(J, '.settings-pages [data-page="members"]');
    const sel = `[data-ctl="members:${sanneId}:reset-password"]`;
    await waitFor(J, 'reset button for Sanne', `!!document.querySelector(${JSON.stringify(sel)})`);
    await click(J, sel);
    await waitFor(J, 'reset confirm dialog', "!!document.querySelector('#mgmt-dialog[open] [data-action=\"issue-reset\"]')");
    await click(J, '#mgmt-dialog[open] [data-action="issue-reset"]');
    await waitFor(J, 'reset code shown', "!!document.querySelector('[data-ctl=\"reset-code:value\"]')?.value", 15000);
    resetCode = await J.evaluate("document.querySelector('[data-ctl=\"reset-code:value\"]').value");
    assert.ok(resetCode.length >= 43, 'expected full reset code');
    const dialogText = await J.evaluate("document.querySelector('#mgmt-dialog[open]').textContent");
    assert.ok(dialogText.includes('24 hours'), 'expected 24 h expiry note');
    assert.ok(await J.evaluate("!!document.querySelector('[data-ctl=\"reset-code:copy\"]')"), 'expected Copy button');
    await click(J, '#mgmt-dialog[open] [data-action="cancel"]');
    await click(J, '#settings-close');
  });

  // 3. Sign-in screen -> Forgot password -> Owner reset code -> shows new recovery code + Copy -> Continue
  const S = await openClient('p8h-sanne', null);
  let recoveryCode = '';
  await check('Sign-in Forgot password redeems owner reset code, displays new recovery code, and signs in', async () => {
    await click(S, '#forgot-password');
    await waitFor(S, 'forgot form visible', "!document.getElementById('forgot-form').hidden");
    await click(S, '#forgot-mode input[value="redeem"]');
    await waitFor(S, 'redeem fields visible', "!document.getElementById('forgot-redeem-fields').hidden");
    await setValue(S, '#forgot-reset-code', resetCode);
    await setValue(S, '#forgot-redeem-username', 'sanne_acc');
    await setValue(S, '#forgot-new-password', 'SannePass!2026');
    await setValue(S, '#forgot-confirm-password', 'SannePass!2026');
    await click(S, '#forgot-submit');
    await waitFor(S, 'new recovery code displayed', "!document.getElementById('forgot-done').hidden && !!document.getElementById('forgot-new-recovery').value", 15000);
    recoveryCode = await S.evaluate("document.getElementById('forgot-new-recovery').value");
    assert.ok(recoveryCode.length >= 43, 'expected new recovery code');
    assert.ok(await S.evaluate("document.getElementById('forgot-done-note').textContent.includes('Save this new recovery code')"));
    assert.ok(await S.evaluate("!!document.getElementById('forgot-copy-recovery')"));
    await click(S, '#forgot-continue');
    await waitFor(S, 'Sanne signed in', "!document.getElementById('panes').hidden && document.getElementById('user-name').textContent === 'Sanne'", 20000);
  });

  // 4. Sign out -> Forgot password -> Personal recovery code (`recover`) -> shows new recovery code + signs in
  await check('Sign-in Forgot password recovers account with personal recovery code', async () => {
    await click(S, '#open-settings');
    await waitFor(S, 'settings open', "!!document.querySelector('#settings-editor[open]')");
    await click(S, '.settings-pages [data-page="connection"]');
    await click(S, '#logout');
    await waitFor(S, 'returned to login', "!document.getElementById('entry').hidden && !document.getElementById('login').hidden", 15000);
    await click(S, '#forgot-password');
    await waitFor(S, 'forgot form visible', "!document.getElementById('forgot-form').hidden");
    await setValue(S, '#forgot-username', 'sanne_acc');
    await setValue(S, '#forgot-recovery-code', recoveryCode);
    await setValue(S, '#forgot-new-password', 'SanneRecovered!2026');
    await setValue(S, '#forgot-confirm-password', 'SanneRecovered!2026');
    await click(S, '#forgot-submit');
    await waitFor(S, 'recovered code shown', "!document.getElementById('forgot-done').hidden && !!document.getElementById('forgot-new-recovery').value", 15000);
    const nextRecovery = await S.evaluate("document.getElementById('forgot-new-recovery').value");
    assert.notEqual(nextRecovery, recoveryCode, 'recovery code rotates on recover');
    await click(S, '#forgot-continue');
    await waitFor(S, 'Sanne signed in again', "!document.getElementById('panes').hidden && document.getElementById('user-name').textContent === 'Sanne'", 20000);
  });

  // 5. Part 3: Offline voice invite persists and surfaces as toast + sidebar unread mark when target comes online
  await check('Offline voice invite appears as notification toast and unread mark when member comes online', async () => {
    // Sign Sanne out so she is offline.
    await click(S, '#open-settings');
    await waitFor(S, 'settings open', "!!document.querySelector('#settings-editor[open]')");
    await click(S, '.settings-pages [data-page="connection"]');
    await click(S, '#logout');
    await waitFor(S, 'Sanne offline on login screen', "!document.getElementById('entry').hidden && !document.getElementById('login').hidden", 15000);

    // Jamie joins Lounge in presence and invites offline Sanne.
    await h.api('jamie', 'account', { op: 'online_members', client_id: 'jamie-voice-bot', voice_channel: h.channels.lounge });
    const inv = await h.api('jamie', 'account', { op: 'invite_to_voice', channel_id: h.channels.lounge, member_ids: [sanneId] });
    assert.equal(inv.invites[0].offline, true);

    // Sanne signs back in with her recovered password -> immediately sees invite card + sidebar unread mark!
    await setValue(S, '#username', 'sanne_acc');
    await setValue(S, '#password', 'SanneRecovered!2026');
    await click(S, '#submit-login');
    await waitFor(S, 'offline voice invite card visible', "!!document.querySelector('.voice-invite-card')", 20000);
    const cardText = await S.evaluate("document.querySelector('.voice-invite-card').textContent");
    assert.ok(cardText.includes('Jamie') && cardText.includes('Lounge'), 'card names inviter and room: ' + cardText);
    const hasMark = await S.evaluate(`!!document.querySelector('#channels [data-id="${h.channels.lounge}"].has-voice-invite')`);
    assert.equal(hasMark, true, 'voice channel carries unread invite mark');

    // Dismissing clears both the card and the unread mark.
    await click(S, '.voice-invite-card [data-action="vi-dismiss"]');
    await waitFor(S, 'card and mark cleared', `!document.querySelector('.voice-invite-card') && !document.querySelector('#channels [data-id="${h.channels.lounge}"].has-voice-invite')`);

    // Both sides see the same invitation once. Reopening its history has
    // no popup side effect and a dismissed invitation cannot offer Join.
    const dm = '#inbox-list .dm-channel[data-id="' + inv.invites[0].dm_channel_id + '"]';
    const row = '#feed .ev-voice-invite[data-invite-id="' + inv.invites[0].invite_id + '"]';
    for (const page of [S, J]) {
      await waitFor(page, 'invitation DM listed', `!!document.querySelector('${dm}')`, 15000);
      await page.evaluate(`document.querySelector('${dm}').click()`);
      await waitFor(page, 'one invitation row', `document.querySelectorAll('${row}').length === 1`);
      assert.ok(await page.evaluate(`document.querySelector('${row}').textContent.includes('Lounge')`));
      assert.ok(await page.evaluate(`!document.querySelector('${row} .ev-join:not([hidden]), .voice-invite-card')`));
    }
  });

  console.log(`\npassword-and-offline-invites: ${passed}/${passed + failed} passed`);
  if (failed > 0) process.exitCode = 1;
} finally {
  for (const b of browsers) await b.close().catch(() => {});
  await h.close();
}
