import assert from 'node:assert/strict';

const q = (selector) => 'document.querySelector(' + JSON.stringify(selector) + ')';
const pixel = (selector, rgb) =>
  `((canvas) => canvas && Array.from(canvas.getContext('2d').getImageData(16, 16, 1, 1).data).join(',') === ${JSON.stringify(rgb)})(${q(selector)})`;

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
  const saved = (b, text) => waitFor(b, text, q('#settings-status') + '.textContent===' + JSON.stringify(text));
  const submit = (b, form) => b.evaluate(q(form) + '.requestSubmit()');

  await click(member, '#open-settings');
  await waitFor(member, 'member profile settings', q('#settings-editor') + '.open');
  for (const selector of ['#new-channel', '#open-admin', '[data-page=server]']) {
    assert.equal(await member.evaluate(q(selector) + '.hidden'), true, selector);
  }
  await setValue(member, '#profile-name', 'Indigo Pilot');
  await attachPicture(member, '#profile-image', '#2244cc');
  await submit(member, '#profile-form');
  await saved(member, 'Profile saved.');
  await waitFor(member, 'uploaded avatar on signed-in identity', pixel('#my-avatar canvas', '34,68,204,255'));

  await click(member, '[data-page=media]');
  await setValue(member, '#voice-volume', '75');
  await setValue(member, '#share-fps', '60');
  await click(member, '[data-page=appearance]');
  assert.deepEqual(await member.evaluate("Array.from(document.querySelector('#settings-theme').options, o => o.value).slice(0,4)"), ['system','dark','light','nord']);
  await setValue(member, '#settings-theme', 'nord');
  await waitFor(member, 'Nord theme applied', "document.body.dataset.theme === 'nord'");
  await click(member, '#settings-create-theme');
  await waitFor(member, 'custom theme editor', q('#theme-editor') + '.open');
  await setValue(member, '#theme-name', 'Synthetic storm');
  await click(member, '#save-theme');
  await member.navigate(base + '/client/');
  await waitFor(member, 'restored server nickname', q('#user-name') + ".textContent==='Indigo Pilot'");
  await waitFor(member, 'stored avatar pixels', pixel('#my-avatar canvas', '34,68,204,255'));
  await waitFor(member, 'custom theme survives reload', "document.body.dataset.theme === 'custom' && document.querySelector('#shell-theme').selectedOptions[0].textContent === 'Synthetic storm'");
  await click(member, '#open-settings');
  await click(member, '[data-page=media]');
  assert.equal(await member.evaluate(q('#voice-volume') + '.value'), '75');
  assert.equal(await member.evaluate(q('#share-fps') + '.value'), '60');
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
    await click(owner, '#refresh');
    return owner.evaluate(`${q('#feed')}.textContent.includes('Indigo Pilot') &&
      ${q('#feed')}.textContent.includes('Synthetic profile check') && ${pixel('#feed canvas', '34,68,204,255')}`);
  });

  await waitFor(owner, 'owner channel creation control', q('#new-channel') + '.checkVisibility()');
  await click(owner, '#new-channel');
  await waitFor(owner, 'channel creation page', q('[data-settings=server]') + '.checkVisibility()');
  await setValue(owner, '#section-name', 'Studio');
  await submit(owner, '#section-form');
  await saved(owner, 'Section created.');
  assert.equal(await owner.evaluate(q('#channel-section') + '.selectedOptions[0].textContent'), 'Studio');
  await setValue(owner, '#channel-create-name', 'Mix desk');
  await attachPicture(owner, '#channel-image', '#ee7711');
  await submit(owner, '#channel-form');
  await saved(owner, 'Channel created.');
  const id = await owner.evaluate(q('#manage-channel') + '.value');
  assert.match(id, /^\d+$/);
  const channel = '#channels button[data-id="' + id + '"]';
  const visibleInSection = (section) => `${q(channel)}?.closest('section')?.querySelector('h2')?.textContent === ${JSON.stringify(section)}`;
  await until('member sees new channel in its section with uploaded icon', async () => {
    await click(member, '#refresh');
    return member.evaluate(`${visibleInSection('Studio')} && ${pixel(channel + ' canvas', '238,119,17,255')}`);
  });
  await setValue(owner, '#manage-section', '');
  await submit(owner, '#move-form');
  await saved(owner, 'Channel moved.');
  await attachPicture(owner, '#manage-image', '#66aa22');
  await submit(owner, '#icon-form');
  await saved(owner, 'Channel icon saved.');
  await until('changed icon and section propagate', async () => {
    await click(member, '#refresh');
    return member.evaluate(`${q(channel)} && ${q(channel)}.closest('section')?.querySelector('h2')?.textContent !== 'Studio' &&
      ${pixel(channel + ' canvas', '102,170,34,255')}`);
  });
  await click(owner, '#channel-default');
  await saved(owner, 'Default icon restored.');
  await click(owner, '#settings-close');
  await click(owner, '#open-admin');
  await waitFor(owner, 'server settings entry', q('[data-settings=server]') + '.checkVisibility()');
  await checkPrivateRole(owner, member, {click, waitFor, until, submit, saved});
  await click(owner, '#settings-close');
  await click(member, '#open-settings');
  await click(member, '#profile-default');
  await submit(member, '#profile-form');
  await saved(member, 'Profile saved.');
  await click(member, '#settings-close');
  await member.navigate(base + '/client/');
  await waitFor(member, 'default avatar restored after reload', q('#my-avatar') + ".innerText==='I'");
  await waitFor(member, 'default channel icon restored after reload', q(channel + ' svg'));
  assert.equal(await member.evaluate(q('#my-avatar canvas') + ' || ' + q(channel + ' canvas')), null);
  for (const browser of [owner, member]) await browser.send('Emulation.clearDeviceMetricsOverride');
  console.log('Passed signed-in profile and avatar, channel sections and icons, owner/member settings, theme persistence and oversized-file feedback.');
}

async function checkPrivateRole(owner, member, {click, waitFor, until, submit, saved}) {
  await setValue(owner, '#channel-create-name', 'Private studio');
  await click(owner, '#channel-private');
  await submit(owner, '#channel-form');
  await saved(owner, 'Channel created.');
  const channelId = await owner.evaluate(q('#manage-channel') + '.value');
  const channel = '#channels button[data-id="' + channelId + '"]';
  await click(member, '#refresh');
  assert.equal(await member.evaluate(q(channel)), null);
  await owner.evaluate(q('#role-settings') + '.open=true');
  await setValue(owner, '#role-name', 'Studio editors');
  await submit(owner, '#role-form');
  await saved(owner, 'Role created.');
  const selectByLabel = async (id, label) => {
    const value = await owner.evaluate('Array.from(' + q(id) + '.options).find(o=>o.textContent===' + JSON.stringify(label) + ')?.value');
    assert.ok(value, id + ' is missing ' + label);
    await setValue(owner, id, value);
  };
  await selectByLabel('#role-member', 'Indigo Pilot');
  await submit(owner, '#role-member-form');
  await saved(owner, 'Access updated.');
  await selectByLabel('#role-channel', 'Private studio');
  await submit(owner, '#role-channel-form');
  await waitFor(owner, 'role can access channel', q('#role-channel-form button') + ".textContent==='Revoke channel access'");
  await until('granted private channel appears for member', async () => {
    await click(member, '#refresh');
    return member.evaluate('!!' + q(channel));
  });
  await submit(owner, '#role-channel-form');
  await waitFor(owner, 'private channel grant removed', q('#role-channel-form button') + ".textContent==='Grant channel access'");
  await until('revoked private channel disappears for member', async () => {
    await click(member, '#refresh');
    return member.evaluate('!' + q(channel));
  });
}
