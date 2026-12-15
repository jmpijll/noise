import test from 'node:test';
import assert from 'node:assert/strict';
import { readChatClipboard } from '../src/browser/attachments.mjs';
import { canCompress, clipBitrate, videoType } from '../src/browser/chat-video.mjs';

test('chat clipboard reads files first and chooses a single representation per item', async () => {
  const item = (types, data) => ({types, getType: async type => data ?? new Blob(['a'], {type})});
  const file = new File(['hello'], 'notes.txt', {type:'application/octet-stream'});
  const clip = await readChatClipboard({read: async () => [
    item(['text/plain','image/png','image/jpeg']), item(['video/mp4']), item(['application/octet-stream'],file),
  ]});
  assert.deepEqual(clip.files.map(f=>f.type), ['image/png','video/mp4','application/octet-stream']);
  assert.equal(clip.files[2],file);
  assert.equal(clip.text, undefined);
});

test('clipboard text fallback covers restricted rich reads, empty selection and plain items', async () => {
  assert.deepEqual(await readChatClipboard({readText: async () => ''}), {text:''});
  assert.deepEqual(await readChatClipboard({read: async () => { throw Error('unsupported'); },readText: async () => 'ok'}), {text:'ok'});
  const item = {types:['text/html','text/plain'],getType:async type=>new Blob([type])};
  assert.deepEqual(await readChatClipboard({read: async () => [item]}), {text:'text/plain'});
});

test('known video files accept missing type and preserve explicit non-video types', () => {
  assert.equal(videoType({filename:'test.MP4',content_type:'application/octet-stream'}),'video/mp4');
  assert.equal(videoType({name:'clip',type:'video/webm;codecs=vp9'}),'video/webm');
  assert.equal(videoType({name:'clip.MOV'}),'video/quicktime');
  assert.equal(videoType({name:'text.mp4',type:'text/plain'}),null);
  assert.equal(videoType({filename:'clip.mp4.txt'}),null);
  assert.equal(videoType({name:'mp4'}),null);
});

test('suggest compression only for large or oversized clips with WebCodecs', () => {
  const saved = [globalThis.VideoEncoder,globalThis.VideoDecoder];
  try {
    globalThis.VideoEncoder=globalThis.VideoDecoder=class {};
    const allowed=(size,limit=64,name='clip.mp4')=>canCompress({name,size:size*1048576},limit*1048576);
    assert.equal(allowed(15),false);
    assert.equal(allowed(16),true);
    assert.equal(allowed(12,10),true);
    assert.equal(allowed(513),false);
    assert.equal(allowed(32,64,'notes.pdf'),false);
    globalThis.VideoEncoder=undefined;
    assert.equal(allowed(30),false);
  } finally { [globalThis.VideoEncoder,globalThis.VideoDecoder]=saved; }
});

test('preserve resolution, make room for fast motion and decline unsupported input', () => {
  const target=(fps)=>clipBitrate(1920,1080,fps,'avc');
  assert.equal(target(30),10368000);
  assert.ok(target(60)>target(30));
  assert.equal(target(0),null);
  assert.equal(clipBitrate(7680,4320,30,'vp9'),null);
});
