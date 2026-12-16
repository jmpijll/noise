// Standalone library, with the same stylesheets as the live client. No host or login.
import assert from 'node:assert/strict';
import { mkdir, writeFile } from 'node:fs/promises';
import { launchBrowser } from './cdp.mjs';

const page = await launchBrowser({ label: 'design', disableGpu: true });
const read = code => page.evaluate(code);
const resize = async width => {
  await page.send('Emulation.setDeviceMetricsOverride', {
    width, height: 1100, deviceScaleFactor: 1, mobile: false,
  });
  // Let the resize handler apply the phone layout before reading transition targets.
  await read('new Promise(resolve => requestAnimationFrame(() => resolve(true)))');
  await settle();
};
const settle = () => read('Promise.allSettled(document.getAnimations().filter(a => a instanceof CSSTransition).map(a => a.finished)).then(() => true)');
const out = process.env.NOISE_DESIGN_SHOTS;
async function capture(name) {
  if (!out) return;
  await mkdir(out, { recursive: true });
  // Avoid capturing a blend of the previous theme and the new one.
  await settle();
  const { data } = await page.send('Page.captureScreenshot', { format: 'png' });
  await writeFile(out + '/' + name + '.png', Buffer.from(data, 'base64'));
}

try {
  await resize(728);
  await page.navigate(new URL('../../docs/design-system/index.html', import.meta.url).href);
  await read('document.fonts.ready.then(() => true)');
  const themes = await read('[...document.querySelector("#theme").options].map(o=>o.value)');
  assert.equal(themes.length, 9);
  const widths = [320, 390, 667, 728, 1240];
  for (const width of widths) {
    await resize(width);
    for (const theme of themes) {
      for (const size of ['standard', 'roomy']) {
        await read(`(() => {
          for (const [id, value] of [['theme','${theme}'], ['density','${size}']]) {
            const select = document.getElementById(id);
            select.value = value;
            select.dispatchEvent(new Event('change'));
          }
        })()`);
        await settle();
        const metrics = await read(`(() => {
          const [a,b] = [...document.querySelectorAll('.join-actions button')];
          const style = getComputedStyle(b);
          const box = b.getBoundingClientRect(), left = a.getBoundingClientRect();
          const mic = document.querySelector('.mic-test-toggle').getBoundingClientRect();
          const field = document.querySelector('.sel select').getBoundingClientRect();
          return [box.height, box.left - left.right, left.top - box.top, mic.height, field.height,
            parseFloat(style.paddingLeft), parseFloat(style.borderRadius),
            document.documentElement.scrollWidth <= innerWidth && document.body.scrollWidth <= innerWidth &&
            [...document.querySelectorAll('button, .sample-area, .join-prompt, .join-actions, .tools')].every(e =>
              e.getBoundingClientRect().right <= innerWidth && e.scrollWidth <= e.clientWidth+1)];
        })()`);
        const roomy = size === 'roomy';
        const height = width < 700 ? 44 : roomy ? 32 : 28;
        assert.deepEqual(metrics, [height, roomy ? 12 : 8, 0, height, width < 700 ? 44 : 32,
          roomy ? 14 : 12, 8, true], JSON.stringify({ width, theme, size, metrics }));
        if (width === 728 && ['dark','paper'].includes(theme)) await capture(theme + '-' + size);
      }
    }
  }
  await read('document.querySelector(".join-options button").focus()');
  await page.send('Input.dispatchKeyEvent', { type:'keyDown', key:'ArrowDown', windowsVirtualKeyCode:40 });
  assert.equal(await read('document.activeElement.getAttribute("aria-checked")'), 'true');
  assert.equal(await read('document.querySelector(".join-actions .btn-accent").textContent'), 'Listen only');
  await read('document.querySelector("#open").focus(); document.querySelector("#open").click()');
  assert.equal(await read('document.activeElement.value'), 'keep');
  await page.send('Input.dispatchKeyEvent', { type:'keyDown', key:'Escape', windowsVirtualKeyCode:27 });
  assert.equal(await read('document.activeElement.id'), 'open');
  await page.send('Emulation.setTouchEmulationEnabled', { enabled:true });
  await page.send('Emulation.setDeviceMetricsOverride', {
    width:844, height:390, screenWidth:844, screenHeight:390, deviceScaleFactor:1, mobile:true,
  });
  await read("document.getElementById('density').dispatchEvent(new Event('change'))");
  await settle();
  assert.deepEqual(await read(`(() => {
    return [document.body.dataset.layout, ...['.mic-test-toggle','.sel select','.join-actions button']
      .map(s=>document.querySelector(s).offsetHeight)];
  })()`), ['phone',44,44,44]);
  console.log('PASS library · 9 themes × 5 widths × 2 densities, landscape touch controls, radio keys and dialog focus');
} finally {
  await page.close();
}
