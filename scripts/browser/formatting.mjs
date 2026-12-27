// W243. Run with NOISE_TEST_SERVER_BINARY pointing at the debug server.
import assert from 'node:assert/strict';
import { startDevUi } from '../dev-ui.mjs';
import { inspectAppState } from '../ui-shots.mjs';

const host = await startDevUi({ port: 0, seed: 'demo', voice: false, fixture: 'threads',
  binary: process.env.NOISE_TEST_SERVER_BINARY, sessionFile: false, log: () => {} });
try {
  const info = { seed: 'demo', signIn: { jamie: host.signInUrl('jamie') } };
  const scene = { size: [1240, 740], name: 'formatting', setup: app => app.ready() };
  await inspectAppState(scene, info, false, async (app, browser) => {
    const { eval: read, waitFor, click } = app;
    const frame = () => read('new Promise(done => requestAnimationFrame(() => requestAnimationFrame(() => done(true))))');
    const select = async selector => {
      await read("window.f = document.querySelector('" + selector + "'); f.focus(); f.value = 'the build'; f.dispatchEvent(new Event('input',{bubbles:true})); f.setSelectionRange(4,9,'backward')");
      await frame();
      await waitFor('formatting tools in ' + selector, "!document.querySelector('.format-bar').hidden", 3000);
    };
    const tool = label => click('.format-tools [aria-label="' + label + '"]');
    const key = (key, options = {}) => read("document.activeElement.dispatchEvent(new KeyboardEvent('keydown', " +
      JSON.stringify({ key, bubbles: true, cancelable: true, ...options }) + '))');
    await select('#message');
    assert.deepEqual(await read("[...document.querySelectorAll('.format-tools button')].map(b=>b.title)"),
      ['Bold', 'Italic', 'Strikethrough', 'Code', 'Link', 'Spoiler']);
    for (const [label, mark] of [['Bold', '**'], ['Italic', '*'], ['Strikethrough', '~~'], ['Code', '\x60'], ['Spoiler', '||']]) {
      await select('#message');
      await tool(label);
      assert.deepEqual(await read('[f.value,document.activeElement === f]'), ['the ' + mark + 'build' + mark, true]);
      assert.equal(await read("document.execCommand('undo'); f.value"), 'the build');
    }
    await select('#message');
    await tool('Link');
    assert.equal(await read("document.activeElement.matches('.format-link input')"), true);
    await read("document.activeElement.value='javascript:alert(1)'; document.querySelector('.format-link').requestSubmit()");
    assert.equal(await read('f.value'), 'the build');
    await key('Escape');
    assert.deepEqual(await read('[document.activeElement === f, f.selectionStart, f.selectionEnd]'), [true, 4, 9]);
    await frame();
    await tool('Link');
    await read("document.activeElement.value='example.org'; document.querySelector('.format-link').requestSubmit()");
    assert.equal(await read('f.value'), 'the [build](https://example.org)');
    assert.equal(await read("document.execCommand('undo'); f.value"), 'the build');
    await select('#message');
    await key('b', { ctrlKey: true });
    assert.equal(await read('f.value'), 'the **build**');
    await select('#message');
    await key('i', { metaKey: true });
    assert.equal(await read('f.value'), 'the *build*');
    await select('#message');
    await key('b', { ctrlKey: true, isComposing: true });
    assert.equal(await read('f.value'), 'the build');
    await key('Tab');
    assert.equal(await read('document.activeElement.title'), 'Bold');
    await key('Escape');
    assert.equal(await read('document.activeElement === f'), true);

    // Force the rightmost selection up against the native caption buttons.
    await read("document.body.dataset.chrome='custom'; document.documentElement.style.setProperty('--caption-h','54px'); f.style.cssText='position:fixed;top:56px;right:0;width:120px;z-index:5'; f.select()");
    await frame();
    assert.equal(await read("(() => {const r=document.querySelector('.format-bar').getBoundingClientRect();return r.top>=f.getBoundingClientRect().bottom && r.right<=innerWidth-8 && r.top>=62;})()"), true);
    await read("f.removeAttribute('style'); delete document.body.dataset.chrome; f.value=''; f.dispatchEvent(new Event('input',{bubbles:true})); f.blur()");
    await click('#feed .hovbar [aria-label="Edit message"]');
    await select('.inline-edit-form textarea');
    await key('b', { ctrlKey: true });
    assert.equal(await read('f.value'), 'the **build**');
    await click('.inline-edit-form .ghost');
    await click('#feed .thr');
    await waitFor('thread', "!document.querySelector('#thread-pane').hidden");
    await select('#thread-message');
    await tool('Spoiler');
    assert.equal(await read('f.value'), 'the ||build||');
    await click('#thread-close');
    await click('#rail-dms');
    await click('#inbox-list button[data-id]');
    await waitFor('direct message', "document.querySelector('#inbox-list [aria-current]')");
    await select('#message');
    await tool('Italic');
    assert.equal(await read('f.value'), 'the *build*');
    // A small desktop window still has a mouse. A coarse pointer at
    // desktop size keeps the OS selection UI as well.
    await browser.send('Emulation.setDeviceMetricsOverride', { width: 320, height: 480, deviceScaleFactor: 1.5, mobile: false });
    await frame();
    await select('#message');
    const fit = await read("[document.querySelector('.format-bar').getBoundingClientRect().toJSON(), f.getBoundingClientRect().toJSON(), innerWidth]");
    assert.ok(fit[0].left >= 8 && fit[0].right <= fit[2] - 8 && fit[0].bottom <= fit[1].top, JSON.stringify(fit));
    await browser.send('Emulation.setDeviceMetricsOverride', { width: 1240, height: 740, deviceScaleFactor: 1, mobile: false });
    await select('#message');
    await browser.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
    await frame();
    assert.equal(await read("document.querySelector('.format-bar').hidden"), true);
    assert.deepEqual(browser.pageErrors, []);
  });
  console.log('Formatting selection, undo, links, keyboard, caption, edit, thread, DM and touch passed');
} finally { await host.close(); }
