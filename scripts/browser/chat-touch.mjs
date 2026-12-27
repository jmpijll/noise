// Live RC15 reading and sending behavior. Uses the same synthetic workspace
// as chat.mjs. Run with node scripts/browser/chat-touch.mjs [server binary].
import assert from 'node:assert/strict';
import { launchBrowser } from './cdp.mjs';
import { startDevUi, installCleanup } from '../dev-ui.mjs';
import { poller, click, q } from './util.mjs';

installCleanup();
const host = await startDevUi({ port: 0, seed: 'demo', sessionFile: false, binary: process.argv[2], log: () => {} });
const { waitFor } = poller(150, 45000);
const b = await launchBrowser({ label: 'chat-touch', disableGpu: true, headless: true });
const size = (width, height, mobile = false) => b.send('Emulation.setDeviceMetricsOverride', {
  width, height, mobile, deviceScaleFactor: 1.5,
});
const frame = () => b.evaluate('new Promise(done => requestAnimationFrame(() => requestAnimationFrame(() => done(true))))');
async function tap(x, y) {
  await b.send('Input.dispatchTouchEvent', { type:'touchStart', touchPoints:[{ x, y }] });
  await b.send('Input.dispatchTouchEvent', { type:'touchEnd', touchPoints:[] });
}
const row = (text) => `[...document.querySelectorAll('#feed .post')].find(p => p.textContent.includes(${JSON.stringify(text)}))`;
const follow = row("here's the frame-time graph");
const send = (target, key, props = {}) => b.evaluate(`!${target}.dispatchEvent(new KeyboardEvent('keydown', {
  key:${JSON.stringify(key)}, bubbles:true, cancelable:true, ...${JSON.stringify(props)}
}))`);
try {
  await size(1440, 900);
  await b.navigate(host.signInUrl('jamie'));
  await waitFor(b, 'signed in', `!!${follow} && !!${q('#feed .newline')}`);
  const own = row('joining after Mara');
  for (const [density, expected] of [['compact', 58], ['default', 70], ['comfy', 72]]) {
    await b.evaluate(`document.body.dataset.density = '${density}'`);
    await frame();
    const geometry = await b.evaluate(`(() => {
      const feed = ${q('#feed')}, article = ${follow}, badge = feed.querySelector('.newline');
      const box = el => el.getBoundingClientRect();
      return [
        box(feed.querySelector('.post-who')).left - box(feed).left,
        box(${q('#typing-text')}).left - box(feed).left,
        box(article).top + parseFloat(getComputedStyle(article).paddingTop)
          - box(article.previousElementSibling).bottom + parseFloat(getComputedStyle(article.previousElementSibling).paddingBottom),
        box(badge.nextElementSibling).top - box(badge).bottom,
      ];
    })()`);
    assert.ok(geometry.every((n, i) => Math.abs(n - [expected, expected, 4, 8][i]) < .51), density + ' ' + geometry);
  }
  // Change only the available chat width. The measured text column
  // determines the toolbar, independently of the excerpt's actual length.
  for (const width of [480, 479]) {
    await b.evaluate(`(() => {
      const feed = ${q('#feed')}, main = ${own}.querySelector('.post-main');
      feed.style.maxWidth = feed.getBoundingClientRect().width - main.getBoundingClientRect().width + ${width} + 'px';
    })()`);
    await frame();
    const [text, controls, gap] = await b.evaluate(`(() => {
      const row = ${own}, quote = row.querySelector('.rp'), bar = row.querySelector('.hovbar');
      row.focus({preventScroll:true});
      return [row.querySelector('.post-main').getBoundingClientRect().width,
        [...bar.children].filter(b=>b.getClientRects().length).map(b=>b.getAttribute('aria-label')),
        bar.getBoundingClientRect().left - quote.getBoundingClientRect().right];
    })()`);
    assert.equal(text, width);
    if (width === 479) assert.deepEqual(controls, ['More']);
    // W209: your own message has the pencil where Reply shows on others'.
    else assert.deepEqual([controls.includes('Edit message'), controls.includes('Reply'), controls.at(-1)], [true, false, 'More'], String(controls));
    assert.ok(gap >= 7.5, 'quote clearance ' + gap);
  }
  await b.evaluate(`${q('#feed')}.style.removeProperty('max-width')`);
  await b.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
  await size(320, 568, true);
  await waitFor(b, 'phone', `document.body.dataset.layout === 'phone' && matchMedia('(pointer:coarse)').matches`);
  await b.evaluate('document.fonts.ready.then(() => true)');
  await waitFor(b, 'follow-up inside the feed after rotation', `(async () => {
    const row = ${follow};
    row.dispatchEvent(new PointerEvent('pointerdown', {bubbles:true}));
    row.scrollIntoView({block:'center'});
    await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    const r = row.getBoundingClientRect(), feed = ${q('#feed')}.getBoundingClientRect();
    return row.isConnected && r.top >= feed.top && r.bottom <= feed.bottom;
  })()`);
  const reading = await b.evaluate(`${q('#feed')}.scrollTop`);
  const action = await b.evaluate(`(() => {
    ${follow}.querySelector('.post-text').click();
    const row = ${follow}, button = row.querySelector('.post-more'), r = button.getBoundingClientRect();
    return [document.querySelectorAll('#feed .post[data-action-selected]').length,
      getComputedStyle(button).opacity, r.width, r.height, button.contains(document.elementFromPoint(r.left + 5, r.top + 5))];
  })()`);
  assert.deepEqual(action, [1, '1', 44, 44, true]);
  const [x,y] = await b.evaluate(`(() => {
    const r = ${follow}.querySelector('.post-more').getBoundingClientRect();
    return [r.left + 5, r.top + 5];
  })()`);
  await tap(x,y);
  await waitFor(b, 'phone message actions', `${q('#message-menu')}.matches(':popover-open')`);
  assert.deepEqual(await b.evaluate(`[...document.querySelectorAll('.message-shortcuts button')].map(b=>b.textContent)`), ['React', 'Reply', 'Thread']);
  assert.ok(await b.evaluate(`${q('#message-menu')}.textContent.includes('View Mara’s profile')`));
  await send('document.activeElement', 'Escape');
  await frame();
  assert.equal(await b.evaluate(`${q('#feed')}.scrollTop`), reading);
  assert.equal(await b.evaluate(`document.activeElement === ${follow}.querySelector('.post-more')`), true);
  await tap(x,y);
  await waitFor(b, 'reopened sheet', `${q('#message-menu')}.matches(':popover-open')`);
  await tap(12, 4);
  await waitFor(b, 'outside tap closes sheet', `!${q('#message-menu')}.matches(':popover-open')`);
  assert.notEqual(await b.evaluate('document.body.dataset.navOpen'), 'true');
  assert.equal(await b.evaluate(`${q('#feed')}.scrollTop`), reading);
  await b.evaluate(`${follow}.querySelector('.post-more').click();
    [...document.querySelectorAll('#message-menu button')].find(b => b.textContent === 'View Mara’s profile').click()`);
  await waitFor(b, 'profile opened from a follow-up', `${q('#member-card')}.matches(':popover-open')`);
  await b.evaluate(`${q('#member-card')}.hidePopover()`);
  await frame();
  assert.equal(await b.evaluate(`document.activeElement === ${follow}.querySelector('.post-more')`), true);
  assert.equal(await b.evaluate(`${q('#feed')}.scrollTop`), reading);
  await b.evaluate(`${follow}.querySelector('.post-more').click();
    [...document.querySelectorAll('.message-shortcuts button')].find(b => b.textContent === 'Reply').click()`);
  await waitFor(b, 'reply preview', `!${q('#reply-bar')}.hidden`);
  const preview = await b.evaluate(`(() => {
    const box = selector => document.querySelector(selector).getBoundingClientRect();
    const who = box('.reply-bar-author'), quote = box('.reply-bar-preview'), cancel = box('#reply-cancel');
    return [who.left === quote.left, who.bottom <= quote.top, cancel.width, cancel.height];
  })()`);
  assert.deepEqual(preview, [true, true, 44, 44]);
  await click(b, '#reply-cancel');
  assert.equal(await b.evaluate(`document.activeElement === ${q('#message')}`), true);
  await b.evaluate(`${own}.scrollIntoView({block:'center'}); ${own}.querySelector('.post-text').click(); ${own}.querySelector('.post-more').click()`);
  await b.evaluate(`[...document.querySelectorAll('#message-menu button')].find(b => b.textContent === 'Edit message').click()`);
  const edit = q('.inline-edit-form textarea');
  await waitFor(b, 'editor', '!!' + edit);
  assert.equal(await send(edit, 'Enter'), false);
  assert.equal(await send(edit, 'Enter', { isComposing:true, ctrlKey:true }), false);
  assert.equal(await send(edit, 'Enter', { ctrlKey:true }), true);
  await waitFor(b, 'unchanged editor closes', '!' + edit);
  await b.evaluate(`(() => {
    const input = ${q('#attach-files')}, dt = new DataTransfer();
    for(let i=0;i<4;i++) dt.items.add(new File(['sample'], 'the-longest-attachment-in-this-example-' + i + '.txt', { type:'text/plain' }));
    input.files = dt.files;
    input.dispatchEvent(new Event('change'));
  })()`);
  await waitFor(b, 'file count', `!!${q('#draft-files .draft-count')}`);
  assert.deepEqual(await b.evaluate(`(() => {
    const list = ${q('.draft-rows')}, button = list.querySelector('button');
    return [list.clientHeight, button.offsetHeight, list.scrollHeight > list.clientHeight, button.getAttribute('aria-label').endsWith('0.txt')];
  })()`), [96, 44, true, true]);
  const removed = await b.evaluate(`(() => {
    const btn = document.querySelector('.draft-rows button');
    btn.focus();
    btn.click();
    return [document.querySelectorAll('.draft-rows .attachment').length, document.activeElement.getAttribute('aria-label')];
  })()`);
  assert.deepEqual(removed, [3, 'Remove the-longest-attachment-in-this-example-1.txt']);
  // A refused upload stays local until a second, explicit send action.
  // Keep another draft in place while the dialog expands or confirms.
  await b.evaluate(`(() => {
    const input = ${q('#attach-files')}, dt = new DataTransfer();
    dt.items.add(new File(['sample'], 'bad\\u0001name.txt', { type:'text/plain' }));
    input.files = dt.files;
    input.dispatchEvent(new Event('change'));
    const field = ${q('#message')};
    field.value = 'local caption ||spoiler||';
    field.dispatchEvent(new Event('input',{bubbles:true}));
    field.form.requestSubmit();
  })()`);
  await waitFor(b, 'refused upload', `!!${q('#feed .post.is-failed .unsent-acts')}`);
  // A second item, with no text to send on its own. Removing the first
  // should take focus to this item, and removing the last to the draft.
  await b.evaluate(`(() => {
    const input = ${q('#attach-files')}, dt = new DataTransfer();
    dt.items.add(new File(['sample'], 'bad\\u0001only.txt', { type:'text/plain' }));
    input.files = dt.files;
    input.dispatchEvent(new Event('change'));
    ${q('#message')}.form.requestSubmit();
  })()`);
  await waitFor(b, 'file-only failure', `document.querySelectorAll('#feed .post.is-failed').length === 2`);
  await b.evaluate(`(() => {
    const field = ${q('#message')};
    field.value = 'keep this draft';
    field.dispatchEvent(new Event('input',{bubbles:true}));
    ${q('#feed')}.dispatchEvent(new PointerEvent('pointerdown', {bubbles:true}));
    ${q('#feed')}.scrollTop = 0;
  })()`);
  await waitFor(b, 'failed item offscreen', `!${q('#unsent-notice')}.hidden`);
  await click(b, '#unsent-notice');
  await waitFor(b, 'review list', `${q('#unsent-dialog')}.open && !!${q('#unsent-list .unsent-file')}`);
  const summary = await b.evaluate(`(() => {
    const row = ${q('#unsent-list .unsent-item')};
    return [row.querySelectorAll('.unsent-file:not([hidden])').length,
      row.textContent.includes('spoiler'), [...row.querySelectorAll('[data-recover]')].map(b=>b.textContent)];
  })()`);
  assert.deepEqual(summary, [3, false, ['Retry','Send text only','Discard']]);
  await click(b, '#unsent-list .unsent-files > button');
  assert.equal(await b.evaluate("document.querySelectorAll('#unsent-list .unsent-item:first-child .unsent-file:not([hidden])').length"), 4);
  await click(b, '#unsent-list [data-recover="discard"]');
  await waitFor(b, 'cancel first', `${q('#unsent-confirm')}.open && document.activeElement === ${q('#unsent-cancel')}`);
  await b.evaluate(`(() => {
    // Capture the blob before the platform download handoff. The client's
    // connect-src policy intentionally prevents a fetch of a blob URL.
    const urls = new Map(), create = URL.createObjectURL;
    URL.createObjectURL = (blob) => {
      const url = create.call(URL, blob);
      urls.set(url, blob);
      return url;
    };
    const click = HTMLAnchorElement.prototype.click;
    HTMLAnchorElement.prototype.click = async function () {
      HTMLAnchorElement.prototype.click = click;
      URL.createObjectURL = create;
      window.downloaded = [this.download, await urls.get(this.href).text()];
    };
  })()`);
  await click(b, '#unsent-summary .unsent-file button');
  await waitFor(b, 'download handoff', '!!window.downloaded');
  assert.deepEqual(await b.evaluate('window.downloaded'), ['the-longest-attachment-in-this-example-1.txt', 'sample']);
  await click(b, '#unsent-cancel');
  await waitFor(b, 'review preserved', `${q('#unsent-dialog')}.open && !${q('#unsent-confirm')}.open`);
  await click(b, '#unsent-list [data-recover="text"]');
  await waitFor(b, 'text only warning', `${q('#unsent-confirm')}.open && ${q('#unsent-apply')}.textContent === 'Send text only'`);
  await click(b, '#unsent-apply');
  await waitFor(b, 'next unsent item', `document.querySelectorAll('#unsent-list .unsent-item').length === 1 &&
    document.activeElement === ${q('#unsent-list .unsent-item')}`);
  assert.deepEqual(await b.evaluate(`[...document.querySelectorAll('#unsent-list [data-recover]')].map(b=>b.textContent)`), ['Retry', 'Discard']);
  await click(b, '#unsent-list [data-recover="discard"]');
  await waitFor(b, 'file-only confirmation', `${q('#unsent-confirm')}.open && document.activeElement === ${q('#unsent-cancel')}`);
  await click(b, '#unsent-apply');
  await waitFor(b, 'sent once', `!${q('#unsent-dialog')}.open && !${q('#feed .is-pending')} && !!${row('local caption')}`);
  assert.equal(await b.evaluate(`document.activeElement === ${q('#message')}`), true);
  assert.equal(await b.evaluate(`${q('#message')}.value`), 'keep this draft');
  for (const input of ['message', 'thread-message']) {
    const actions = await b.evaluate(`(() => {
      const field = document.getElementById('${input}');
      const before = (isComposing = false) => !field.dispatchEvent(new InputEvent('beforeinput',
        { inputType:'insertLineBreak', isComposing, cancelable:true, bubbles:true }));
      let sends = 0;
      field.form.requestSubmit = () => { sends++; };
      const handled = [before(true), before()];
      field.dispatchEvent(new KeyboardEvent('keydown',{key:'Enter',shiftKey:true}));
      handled.push(before(), sends);
      return handled;
    })()`);
    assert.deepEqual(actions, [false,true,false,1]);
  }
  console.log('Chat geometry, selected messages, sheet actions, touch Return, draft attachments and file recovery passed');
} finally {
  await b.close().catch(() => {});
  await host.close();
}
