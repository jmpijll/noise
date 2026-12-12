// node --test scripts/test-avatar-gif.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { encodeAvatar, encodePicture, imageUrl, saveProfile, Settings, showImage } from '../src/browser/settings.mjs';

// Two palette entries and alternating one-pixel frames on a larger canvas.
// The comment intentionally contains image and trailer markers.
function gif(side = 64, frames = 2, metadata = true) {
  const size = [side & 255, side >> 8];
  const bytes = [...Buffer.from('GIF89a'), ...size, ...size, 128, 0, 0, 0, 0, 0, 255, 255, 255];
  if (metadata) bytes.push(0x21, 0xfe, 2, 0x2c, 0x3b, 0);
  bytes.push(0x21, 0xff, 11, ...Buffer.from('NETSCAPE2.0'), 3, 1, 0, 0, 0);
  for (let i = 0; i < frames; i++) {
    if (metadata) bytes.push(0x21, 0xff, 11, ...Buffer.from('XMP DataXMP'), 3, 9, 8, 7, 0);
    bytes.push(0x21, 0xf9, 4, 0, 10, 0, 0, 0,
      0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, i % 2 ? 0x4c : 0x44, 1, 0);
  }
  return Buffer.from([...bytes, 0x3b]);
}
const image = data => ({ content_type: 'image/gif', data_b64: data.toString('base64') });
const file = data => new Blob([data], { type: 'image/gif' });

test('invalid GIFs never reach the preview decoder or a member badge', async () => {
  const outOfBounds = gif();
  outOfBounds[outOfBounds.lastIndexOf(0x2c) + 1] = 64;
  const rectangle = gif();
  rectangle[8] = 65;
  for (const bad of [Buffer.alloc(256 * 1024 + 1), Buffer.from('not a gif'), gif(63), gif(513),
    rectangle, gif(64, 0), gif(64, 101), gif(512, 17), outOfBounds, gif().subarray(0, -1)]) {
    await assert.rejects(encodeAvatar(file(bad)), /GIF/);
    assert.equal(imageUrl(image(bad)), null);
  }
  await assert.rejects(encodePicture(file(gif())), /PNG/); // channel icons are unchanged
  for (const valid of [gif(64, 100), gif(512, 16)]) {
    const url = imageUrl(image(valid));
    assert.ok(url?.startsWith('blob:'));
    URL.revokeObjectURL(url);
  }
});

test('upload strips metadata, keeps frames, timing and loop, and retries with the poster on image refusal', async t => {
  const data = new Uint8ClampedArray(4096).fill(17);
  let closed = false;
  globalThis.createImageBitmap = async () => ({ width: 64, height: 64, close() { closed = true; } });
  globalThis.document = { createElement: () => ({ getContext: () => ({ drawImage() {}, getImageData: () => ({ data }) }) }) };
  t.after(() => { delete globalThis.createImageBitmap; delete globalThis.document; });
  const picture = await encodeAvatar(file(gif()));
  t.after(() => URL.revokeObjectURL(picture.url));
  assert.ok(closed && picture.animated);
  const clean = image(gif(64, 2, false));
  assert.deepEqual(picture.image, clean);
  assert.equal(picture.rgba, Buffer.from(data).toString('base64'));
  const attempts = [];
  await saveProfile(async patch => {
    attempts.push({ ...patch });
    if (patch.avatar_image) throw Error('invalid_input:avatar_image');
  }, { display_name: 'Fox' }, picture);
  const poster = { display_name: 'Fox', avatar_rgba: picture.rgba };
  assert.deepEqual(attempts, [{ ...poster, avatar_image: clean }, poster]);
  await assert.rejects(saveProfile(async () => { throw Error('server_busy'); }, {}, picture), /server_busy/);
});

test('cached GIFs and previews track both motion settings and use the poster on error', async t => {
  const media = Object.assign(new EventTarget(), { matches: false });
  const badge = {
    replaceChildren(child) {
      if (this.firstElementChild) this.firstElementChild.parentElement = null;
      this.firstElementChild = child;
      child.parentElement = this;
    },
  };
  const dataset = { motion: 'off' };
  globalThis.window = Object.assign(new EventTarget(), { matchMedia: () => media });
  globalThis.document = {
    documentElement: { dataset },
    createElement: tag => ({ tag, dataset: {}, getContext: () => ({ putImageData() {} }) }),
    querySelectorAll: () => [badge.firstElementChild],
  };
  globalThis.ImageData = class {};
  t.after(() => { delete globalThis.document; delete globalThis.window; delete globalThis.ImageData; });
  const rgba = Buffer.alloc(4096).toString('base64');
  const settings = Object.assign(Object.create(Settings.prototype), {
    pictures: new Map(), store: { host: async () => ({ hash: 'h', rgba, image: image(gif()) }) },
  });
  const picture = await settings.picture('member', 7, 'h');
  t.after(() => settings.dropPicture('member/7/h'));
  assert.equal(await settings.overlayAvatar(7, 'h'), rgba);
  showImage(badge, picture.url, picture.rgba, picture.animated);
  assert.equal(badge.firstElementChild.tag, 'canvas');
  dataset.motion = 'on';
  window.dispatchEvent(new Event('noise-motion-change'));
  assert.equal(badge.firstElementChild.src, picture.url);
  media.matches = true;
  media.dispatchEvent(new Event('change'));
  assert.equal(badge.firstElementChild.tag, 'canvas');
  media.matches = false;
  media.dispatchEvent(new Event('change'));
  assert.equal(badge.firstElementChild.src, picture.url);
  badge.firstElementChild.onerror();
  assert.equal(badge.firstElementChild.tag, 'canvas');
});
