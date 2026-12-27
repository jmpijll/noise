import assert from 'node:assert/strict';

const q = (selector) => 'document.querySelector(' + JSON.stringify(selector) + ')';
// The centre pixel of a 32 × 32 canvas (the host's RGBA avatar) or of a
// full-size avatar image, on any match (an <img>, lossy WebP: within 4 per channel).
const pixel = (selector, rgb) =>
  `[...document.querySelectorAll(${JSON.stringify(selector)})].some((el) => { if (!el) return false; let data;
    if (el.tagName === 'CANVAS') data = el.getContext('2d').getImageData(16, 16, 1, 1).data;
    else { if (!el.complete || !el.naturalWidth) return false; const c = document.createElement('canvas'); c.width = c.height = 32; const x = c.getContext('2d'); x.drawImage(el, 0, 0, 32, 32); data = x.getImageData(16, 16, 1, 1).data; }
    const want = ${JSON.stringify(rgb)}.split(',').map(Number);
    return Array.from(data).every((v, i) => Math.abs(v - want[i]) <= (el.tagName === 'CANVAS' ? 0 : 4)); })`;

async function setValue(browser, selector, value) {
  await browser.evaluate(`${q(selector)}.value=${JSON.stringify(value)};
    ${q(selector)}.dispatchEvent(new Event('input',{bubbles:true}));
    ${q(selector)}.dispatchEvent(new Event('change',{bubbles:true})); void 0`);
}

async function attachPicture(browser, selector, colour) {
  await browser.evaluate(`(async () => {
    const canvas = document.createElement('canvas');
    canvas.width = 32; canvas.height = 32;
    const context = canvas.getContext('2d');
    context.fillStyle = ${JSON.stringify(colour)};
    context.fillRect(0, 0, canvas.width, canvas.height);
    const png = await new Promise(resolve => canvas.toBlob(resolve, 'image/png'));
    const transfer = new DataTransfer();
    transfer.items.add(new File([png], 'generated.png', {type: 'image/png'}));
    const input = ${q(selector)};
    input.files = transfer.files;
    input.dispatchEvent(new Event('change',{bubbles:true}));
  })()`);
}

export async function checkWorkspaceSettings(owner, member, base, { click, waitFor, until }) {
  for (const browser of [owner, member]) {
    await browser.send('Emulation.setDeviceMetricsOverride', {
      width: 1440, height: 900, deviceScaleFactor: 1, mobile: false,
    });
  }
  // A save whose follow-up refresh the host delayed says so after the message.
  const saved = (b, text) => waitFor(b, text, q('#settings-status') + '.textContent.startsWith(' + JSON.stringify(text) + ')');
  const submit = (b, form) => b.evaluate(q(form) + '.requestSubmit()');
  // The waits below without a refresh prove event delivery only if the
  // page's 20 s fallback refresh is off (test-web-rooms sets the switch, and
  // its host serves the page with the test-hooks mark the client requires).
  for (const b of [owner, member]) {
    assert.equal(await b.evaluate('window.__noiseTest?.periodicRefresh'), false, 'fallback refresh still on');
    assert.equal(await b.evaluate(`!!document.querySelector('meta[name="noise-test-hooks"][content="on"]')`), true, 'page served without test hooks');
  }
  // Who is online is not an event: it follows each page's heartbeat (every
  // 20 s, or a refresh). Waits on it ask that page for a refresh at most
  // every 2 s; everything else (channels, roles, profiles) follows the
  // host's events with no refresh asked for.
  const nudged = (b, label, fn) => {
    let last = 0;
    return until(label, async () => {
      if (Date.now() - last > 2000) {
        last = Date.now();
        await b.evaluate("window.dispatchEvent(new Event('noise:refresh'))");
      }
      return fn();
    }, 30000);
  };
  await nudged(member, 'chat-only members grouped by activity, owner crowned', async () => {
    return member.evaluate(`(() => {
      const group = Array.from(document.querySelectorAll('.member-group')).find(g => g.querySelector('h3').textContent === 'Online');
      const rows = Array.from(group?.querySelectorAll('.member') || []);
      const amber = rows.find(r => r.lastChild.textContent === 'Amber');
      const blue = rows.find(r => r.lastChild.textContent === 'Blue');
      return !!(amber && blue && amber.querySelector('.member-crown') && !blue.querySelector('.member-crown'));
    })()`);
  });

  await click(member, '#open-settings');
  await click(member, '[data-page=profile]');
  await waitFor(member, 'Account opens connection settings', q('[data-settings=profile]') + '.checkVisibility()');
  await click(member, '#settings-close');
  await click(member, '#add-server');
  await waitFor(member, 'server picker dialog', q('#server-picker') + '.open');
  await setValue(member, '#server-address', 'https://reader:password@example.invalid');
  await submit(member, '#open-server-form');
  await waitFor(member, 'unsafe server address rejected', q('#picker-error') + '.textContent');
  // Opening a different host sends an explicit invite only to that host; the rail saves only its origin.
  await member.evaluate("window.originalWindowOpen = window.open; window.open = (...args) => { window.openedServer = args; }");
  const origin = 'https://noise.friends.invalid', invite = origin + '/client/#' + 'a'.repeat(64) + '.' + 'b'.repeat(43);
  await setValue(member, '#server-address', invite);
  await submit(member, '#open-server-form');
  assert.deepEqual(await member.evaluate('window.openedServer'), [invite,'_blank','noopener,noreferrer']);
  const shortcuts = await member.evaluate("JSON.parse(localStorage.getItem('noise.serverShortcuts.v1'))");
  assert.ok(shortcuts.includes(origin) && shortcuts.every(s => new URL(s).origin === s));
  const remote = '#server-list a';
  assert.equal(await member.evaluate(q(remote) + '.href'),origin + '/client/');
  await member.evaluate(q(remote) + ".dispatchEvent(new MouseEvent('contextmenu',{bubbles:true,cancelable:true}))");
  await waitFor(member, 'shortcut removal menu', q('#server-disconnect') + ".textContent==='Remove shortcut'");
  await click(member, '#server-disconnect');
  assert.equal(await member.evaluate(q(remote)), null);
  await member.evaluate("window.open = window.originalWindowOpen; delete window.originalWindowOpen; delete window.openedServer");
  await click(member, '#open-settings');
  await waitFor(member, 'member profile settings', q('#settings-editor') + '.open');
  for (const selector of ['#people-invites', '[data-page=server]', '[data-page=members]', '[data-page=health]', '#people-access']) {
    assert.equal(await member.evaluate(q(selector) + '.hidden'), true, selector);
  }
  // W241: the picture shown on the invite is saved on joining.
  assert.equal(await member.evaluate(q('#profile-default') + '.disabled'), false);
  await setValue(member, '#profile-name', 'Indigo Pilot');
  await attachPicture(member, '#profile-image', '#2244cc');
  await waitFor(member, 'profile picker previews selected image', pixel('#profile-preview .avatar-image', '34,68,204,255') + ' && !' + q('#profile-default') + '.disabled');
  await submit(member, '#profile-form');
  await saved(member, 'Profile saved.');
  await waitFor(member, 'uploaded avatar on signed-in identity', pixel('#my-avatar :is(canvas, img.avatar-image)', '34,68,204,255'));
  assert.equal(await member.evaluate(q('#profile-default') + '.disabled'), false);

  await click(member, '[data-page=media]');
  assert.equal(await member.evaluate(q('#prefs-microphone')+'.checkVisibility()'),true);
  await click(member, '#more-voice');
  await setValue(member,'#prefs-gain','85');
  await click(member, '#prefs-transmit input[value=ptt]');
  await setValue(member, '#voice-volume', '75');
  assert.equal(await member.evaluate(q('#voice-volume-label') + '.textContent'), 'Voice volume · 75%');
  assert.ok(await member.evaluate(q('#share-fps') + '.checkVisibility()'));
  await member.evaluate("document.querySelector('#share-fps input[value=\"60\"]').click()");
  await click(member, '[data-page=appearance]');
  assert.deepEqual(await member.evaluate("Array.from(document.querySelectorAll('#theme-library input'), o => o.value).slice(0,4)"), ['system','dark','light','nord']);
  await click(member, '#theme-library label:has(input[value=nord])');
  await waitFor(member, 'Nord theme applied', "document.body.dataset.theme === 'nord'");
  await click(member, '#appearance-advanced summary');
  await click(member, '#settings-create-theme');
  await waitFor(member, 'custom theme editor', q('#theme-editor') + '.open');
  await setValue(member, '#theme-name', 'Synthetic storm');
  await click(member, '#save-theme');
  await member.navigate(base + '/client/');
  await waitFor(member, 'restored server nickname', q('#user-name') + ".textContent==='Indigo Pilot'");
  await waitFor(member, 'stored avatar pixels', pixel('#my-avatar :is(canvas, img.avatar-image)', '34,68,204,255'));
  await waitFor(member, 'custom theme survives reload', "document.body.dataset.theme === 'custom' && document.querySelector('#theme-library input:checked').parentElement.textContent === 'Synthetic storm'");
  await click(member, '#open-settings');
  await click(member, '[data-page=media]');
  await click(member, '#more-voice');
  assert.equal(await member.evaluate(q('#prefs-gain')+'.value'),'85');
  assert.equal(await member.evaluate(q('#prefs-transmit input:checked')+'.value'),'ptt');
  await setValue(member,'#prefs-gain','100');
  await click(member, '#prefs-transmit input[value=vad]');
  assert.equal(await member.evaluate(q('#voice-volume') + '.value'), '75');
  assert.ok(await member.evaluate(q('#share-fps') + '.checkVisibility()'));
  assert.equal(await member.evaluate(q('#share-fps input:checked') + '.value'), '60');
  await click(member, '#settings-close');
  await waitFor(member, 'text channel ready for uploads', '!' + q('#attach') + '.disabled');
  const limit = /64\s*(?:MiB|MB)/i;
  assert.doesNotMatch(await member.evaluate("document.body.innerText + '\\n' + document.querySelector('#attach').title"), limit);
  await member.evaluate(`const transfer = new DataTransfer(), chunk = new Blob([new Uint8Array(1024 * 1024)]);
    transfer.items.add(new File(Array(65).fill(chunk), 'too-large.bin'));
    document.querySelector('#attach-files').files = transfer.files;
    document.querySelector('#attach-files').dispatchEvent(new Event('change')); void 0`);
  await waitFor(member, 'oversize-only feedback', `${limit}.test(${q('#channel-description')}.textContent)`);
  assert.equal(await member.evaluate(q('#draft-files') + '.children.length'), 0);

  await setValue(member, '#message', 'Synthetic profile check');
  await submit(member, '#compose-form');
  await until('member nickname and avatar in another browser', async () => {
    return owner.evaluate(`${q('#feed')}.textContent.includes('Indigo Pilot') &&
      ${q('#feed')}.textContent.includes('Synthetic profile check') && ${pixel('#feed :is(canvas, img.avatar-image)', '34,68,204,255')} &&
      ${q('#online-members')}.textContent.includes('Indigo Pilot') && ${pixel('#online-members :is(canvas, img.avatar-image)', '34,68,204,255')}`);
  }, 30000);

  await click(owner, '#open-settings');
  await click(owner, '[data-page=server]');
  await waitFor(owner, 'channel creation page', q('[data-settings=server]') + '.checkVisibility()');
  await setValue(owner, '#section-name', 'Studio');
  await submit(owner, '#section-form');
  await saved(owner, 'Section created.');
  assert.equal(await owner.evaluate(q('#channel-section') + '.selectedOptions[0].textContent'), 'Studio');
  assert.equal(await owner.evaluate(q('#channel-image-default') + '.disabled'), true);
  await setValue(owner, '#channel-create-name', 'Mix desk');
  await attachPicture(owner, '#channel-image', '#ee7711');
  await waitFor(owner, 'create channel picker previews icon', pixel('#channel-preview canvas', '238,119,17,255') + ' && !' + q('#channel-image-default') + '.disabled');
  await submit(owner, '#channel-form');
  await saved(owner, 'Channel created.');
  const id = await owner.evaluate(q('#manage-channel') + '.value');
  assert.match(id, /^\d+$/);
  await waitFor(owner, 'manage channel picker shows current custom icon', pixel('#manage-preview canvas', '238,119,17,255') + ' && !' + q('#channel-default') + '.disabled');
  const channel = '#channels button[data-id="' + id + '"]';
  const visibleInSection = (section) => `${q(channel)}?.closest('section')?.querySelector('h2')?.textContent === ${JSON.stringify(section)}`;
  await until('member sees new channel in its section with uploaded icon', async () => {
    return member.evaluate(`${visibleInSection('Studio')} && ${pixel(channel + ' canvas', '238,119,17,255')}`);
  }, 30000);
  await setValue(owner, '#manage-section', '');
  await saved(owner, 'Channel moved. Existing channel access was kept.');
  assert.match(await owner.evaluate(q('#manage-section-hint') + '.textContent'), /keeps who can already see it/);
  assert.equal(await owner.evaluate(q('#manage-section') + '.getAttribute("aria-describedby")'), 'manage-section-hint');
  await attachPicture(owner, '#manage-image', '#66aa22');
  await saved(owner, 'Channel icon saved.');
  await waitFor(owner, 'manage picker updated to new icon', pixel('#manage-preview canvas', '102,170,34,255'));
  await until('changed icon and section propagate', async () => {
    return member.evaluate(`${q(channel)} && ${q(channel)}.closest('section')?.querySelector('h2')?.textContent !== 'Studio' &&
      ${pixel(channel + ' canvas', '102,170,34,255')}`);
  }, 30000);
  await click(owner, '#channel-default');
  await saved(owner, 'Default icon restored.');
  await waitFor(owner, 'manage picker disables Use default on default icon', q('#channel-default') + '.disabled && ' + q('#manage-preview svg'));
  await click(owner, '#settings-close');
  await click(owner, '#open-settings');
  await click(owner, '[data-page=server]');
  await waitFor(owner, 'server settings entry', q('[data-settings=server]') + '.checkVisibility()');
  await checkPrivateRole(owner, member, {click, waitFor, until, nudged, submit, saved});
  await click(owner, '#settings-close');
  await click(member, '#open-settings');
  await click(member, '#profile-default');
  await submit(member, '#profile-form');
  await saved(member, 'Profile saved.');
  await click(member, '#settings-close');
  await member.navigate(base + '/client/');
  await waitFor(member, 'default avatar restored after reload', q('#my-avatar img.default-portrait') + '?.naturalWidth>0');
  await waitFor(member, 'default channel icon restored after reload', q(channel + ' svg'));
  assert.equal(await member.evaluate(q('#my-avatar canvas') + ' || ' + q(channel + ' canvas')), null);
  for (const browser of [owner, member]) await browser.send('Emulation.setDeviceMetricsOverride',{width:1200,height:800,deviceScaleFactor:1,mobile:false});
  console.log('Passed signed-in profile and avatar, channel sections and icons, owner/member settings, theme persistence and oversized-file feedback.');
}

async function checkPrivateRole(owner, member, {click, waitFor, until, nudged, submit, saved}) {
  await setValue(owner, '#channel-create-name', 'Private studio');
  if (!await owner.evaluate(q('#channel-advanced') + '.open')) await click(owner, '#channel-advanced > summary');
  await click(owner, '#channel-private');
  await submit(owner, '#channel-form');
  await saved(owner, 'Channel created.');
  const channelId = await owner.evaluate(q('#manage-channel') + '.value');
  const channel = '#channels button[data-id="' + channelId + '"]';
  await member.evaluate("window.dispatchEvent(new Event('noise:refresh'))");
  assert.equal(await member.evaluate(q(channel)), null);
  // Roles & permissions (rc.4): create the role, give it to the member.
  await click(owner,'[data-page=members]');
  await click(owner,'#people-access summary');
  await waitFor(owner, 'roles editor', q('#role-create-name'));
  await setValue(owner, '#role-create-name', 'Studio editors');
  await owner.evaluate(q('#role-create-form') + '.requestSubmit(); void 0');
  await waitFor(owner, 'role created and selected', q('#role-rail .role-row[aria-selected=true] .role-name') + "?.textContent==='Studio editors'");
  const selectByLabel = async (selector, label) => {
    const value = await owner.evaluate('Array.from(' + q(selector) + '.options).find(o=>o.textContent===' + JSON.stringify(label) + ')?.value');
    assert.ok(value, selector + ' is missing ' + label);
    await setValue(owner, selector, value);
  };
  await selectByLabel('[data-ctl="role:add-member"]', 'Indigo Pilot');
  await click(owner, '[data-ctl="role:add"]');
  // Verify the mutation on the owner's side, then read the online roster.
  // Role labels come from online_members on heartbeat. Use the same refresh
  // as the other roster checks. Access grants below still require events.
  await waitFor(owner, 'owner sees the role holder', "Array.from(document.querySelectorAll('.role-holders .role-chip')).some(el => el.textContent.includes('Indigo Pilot'))").catch(async error => {
    const state = await owner.evaluate(`({
      error: document.querySelector('.roles-error')?.textContent,
      selected: document.querySelector('[data-ctl="role:add-member"]')?.value,
      disabled: document.querySelector('[data-ctl="role:add"]')?.disabled
    })`);
    throw new Error(error.message + ' ' + JSON.stringify(state), { cause: error });
  });
  await nudged(member, 'member row shows the assigned role', async () => {
    return member.evaluate(`Array.from(document.querySelectorAll('.member-group')).some(g =>
      g.querySelector('h3').textContent === 'Online' && Array.from(g.querySelectorAll('.member')).some(m =>
        m.lastChild.textContent === 'Indigo Pilot' && m.querySelector('.member-activity')?.textContent === 'Studio editors')) &&
      Array.from(document.querySelectorAll('#online-members .member')).filter(m => m.textContent.includes('Indigo Pilot')).length === 1`);
  });
  // The private channel's permissions: the role may see it, then not.
  await click(owner, '[data-page=server]');
  await setValue(owner, '#manage-channel', channelId);
  await click(owner, '#manage-permissions');
  await waitFor(owner, 'channel permissions', q('#mgmt-dialog[open] [data-ctl="ovr:private"]') + '?.checked');
  const roleBox = async () => owner.evaluate(`Array.from(document.querySelectorAll('#mgmt-dialog[open] .ovr-who label')).find(l => l.textContent.includes('Studio editors'))?.querySelector('input')?.dataset.roleId`);
  await until('role listed under Who can see it', roleBox);
  const roleId = await roleBox();
  const box = '#mgmt-dialog[open] .ovr-who input[data-role-id="' + roleId + '"]';
  await click(owner, box);
  await waitFor(owner, 'role can see the channel', q(box) + '.checked && !' + q(box) + '.disabled');
  await until('granted private channel appears for member', async () => {
    return member.evaluate('!!' + q(channel));
  }, 30000);
  await click(owner, box);
  await waitFor(owner, 'role grant removed', '!' + q(box) + '.checked && !' + q(box) + '.disabled');
  await owner.evaluate(q('#mgmt-dialog') + '.close(); void 0');
  await until('revoked private channel disappears for member', async () => {
    return member.evaluate('!' + q(channel));
  }, 30000);
}
