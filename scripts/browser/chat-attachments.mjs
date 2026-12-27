// Fresh, muted, software-only browser. Clipboard contents are synthetic.
// Optional arguments after the server are a generated large test clip and an
// output path for the received copy, for offline frame and sound checks.
import assert from 'node:assert/strict';
import { writeFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { launchBrowser } from './cdp.mjs';
import { recoveryHost, until } from './recovery-host.mjs';

const host = await recoveryHost(process.argv[2] || process.env.NOISE_TEST_SERVER_BINARY);
const source = process.argv[3];
const pages = [];
async function login() {
  const page = await launchBrowser({ label: 'chat-files-' + pages.length, disableGpu: true, headless: true });
  pages.push(page);
  await page.navigate(host.client);
  await until('login', () => page.evaluate("!!document.querySelector('#username')"));
  await page.evaluate("document.querySelector('#username').value='testguest'; document.querySelector('#password').value='test-password-918'; document.querySelector('#login').requestSubmit()");
  await until('composer', () => page.evaluate("!!document.querySelector('#menu-refresh')?.dataset.synced && !document.querySelector('#attach')?.disabled"));
  return page;
}

try {
  const page = await login();
  const read = code => page.evaluate(code);
  // W199: a browser tab keeps the system's text menu (Noise leaves the
  // right-click alone). Only an older Windows app, without that menu, gets
  // Noise's Paste: its bridge is there for that one right-click.
  const rightClick = (olderApp) => read(`(() => {
    const field = document.querySelector('#message'), r = field.getBoundingClientRect();
    field.focus();
    if (${olderApp}) window.__noiseDesktop = {};
    try { return field.dispatchEvent(new MouseEvent('contextmenu', {bubbles:true,cancelable:true,clientX:r.left+14,clientY:r.top+10})); }
    finally { if (${olderApp}) delete window.__noiseDesktop; }
  })()`);
  const paste = async () => {
    assert.equal(await rightClick(false), true, 'the browser keeps its own text menu');
    assert.equal(await read("document.querySelector('#context-menu').matches(':popover-open')"), false, 'no Noise menu over a text field in a browser');
    assert.equal(await rightClick(true), false, 'an older Windows app gets the Noise text menu');
    const selector = '#context-menu button[data-key=paste]';
    await until('paste menu', () => read("!!document.querySelector('" + selector + "')?.checkVisibility()"));
    await read("document.querySelector('" + selector + "').click()");
  };
  await read(`(() => {
    window.q = selector => document.querySelector(selector);
    const field = q('#message');
    field.value = 'hello world';
    field.setSelectionRange(6,11);
    Object.defineProperty(navigator,'clipboard',{value:{readText: async () => 'chat'}});
  })()`);
  await paste();
  await until('selected text replaced', () => read("q('#message').value==='hello chat'"));
  await read(`(async () => {
    const png = await new Promise(r=>document.createElement('canvas').toBlob(r));
    navigator.clipboard.readText = async ()=>'';
    navigator.clipboard.read = async ()=>[new ClipboardItem({'image/png':png,'text/plain':new Blob(['ignore'],{type:'text/plain'})})];
    const transfer = new DataTransfer();
    transfer.items.add(new File([png],'test.png',{type:'image/png'}));
    q('#message').dispatchEvent(new ClipboardEvent('paste',{cancelable:true,bubbles:true,clipboardData:transfer}));
  })()`);
  await paste();
  await until('both image previews', () => read("document.querySelectorAll('#draft-files .post-image').length === 2"));
  assert.equal(await read("q('#message').value"),'hello chat');
  await read("q('#draft-files button').click();q('#draft-files button').click()");
  console.log('PASS menu text selection, image priority and keyboard paste');
  if (source) {
    const {root} = await page.send('DOM.getDocument');
    const {nodeId} = await page.send('DOM.querySelector', { nodeId:root.nodeId, selector:'#attach-files' });
    await page.send('DOM.setFileInputFiles', { nodeId, files:[resolve(source)] });
    await until('compression option', () => read("!!q('.clip-tools button')"));
    const oversized = await read("q('#draft-files').innerText.includes(' limit')");
    assert.deepEqual(await read(`(() => {
      const initial=q('#send').disabled;
      q('.clip-tools button').click();
      const blocked=q('#send').disabled;
      q('.clip-tools button').click();
      return [initial,blocked,q('#send').disabled,q('.clip-tools button').textContent];
    })()`), [oversized,true,oversized,'Compress video']);
    for (let i=0; i<2; ++i) {
      await read("q('.clip-tools button').click()");
      await until('local encoding', () => read("q('.clip-tools button')?.textContent!=='Cancel'"), 120000);
      const note = await read("q('#draft-files').innerText");
      console.log(note);
      assert.match(note,/Saved/);
      if (!i) {
        await read("q('.clip-tools button').click()");
        assert.equal(await read("q('#send').disabled"),oversized);
      }
    }
  } else {
    await read(`(async () => {
      const canvas=document.createElement('canvas'), ctx=canvas.getContext('2d');
      const stream=canvas.captureStream(25), parts=[];
      const rec=new MediaRecorder(stream,{mimeType:'video/webm;codecs=vp8'});
      rec.ondataavailable=e=>parts.push(e.data);
      const done = new Promise(resolve=>rec.onstop=resolve);
      rec.start();
      for (let n=0;n<24;n++) {
        ctx.fillStyle=n%2?'#010203':'#ffb562';ctx.fillRect(0,0,300,150);
        await new Promise(r=>setTimeout(r,45));
      }
      rec.stop();await done;stream.getTracks().forEach(t=>t.stop());
      const files=new DataTransfer();
      files.items.add(new File(parts,'fixture.webm',{type:'video/webm'}));
      q('#message').dispatchEvent(new ClipboardEvent('paste',{cancelable:true,bubbles:true,clipboardData:files}));
    })()`);
  }
  assert.equal(await read("q('#send').disabled"),false);
  await read("q('#send').click()");
  await until('upload', () => read("!!q('#feed .post:not(.is-pending) .attachment')"), 60000);
  const receiver = await login();
  const get = code => receiver.evaluate(code);
  await get("window.q=selector=>document.querySelector(selector)");
  await until('second profile', () => get("!!q('#feed .attachment')"));
  if (process.argv[4]) await get(`(() => {
    const create=URL.createObjectURL.bind(URL);
    URL.createObjectURL=file=>{
      if (file.type.startsWith('video/')) window.receivedClip=file;
      return create(file);
    };
  })()`);
  if (source) {
    assert.equal(await get("q('#feed .attachment video')===null"),true);
    await get("q('#feed .attachment button[aria-label^=Play]').click()");
  }
  await until('loaded media', () => get("q('#feed video')?.readyState>=1"),45000);
  assert.deepEqual(await get(`(async()=>{
    const v=q('#feed video');v.muted=true;
    const before=[v.controls,v.playsInline,!!q('#feed .attachment-video a[download]'),v.src.startsWith('blob:')];
    await v.play();return before;
  })()`), [true,true,true,true]);
  await until('advancing playback', () => get("q('#feed video').currentTime>0.15"));
  await get("window.firstPlayer=q('#feed video');q('#feed .hovbar button[aria-label^=React]').click()");
  await until('reaction update', () => get("!!q('#feed .reaction-chip')"));
  assert.equal(await get("q('#feed video')===firstPlayer && firstPlayer.currentTime>0.1"),true);
  if (process.argv[4]) {
    const data = await get(`(async()=>{
      const file=window.receivedClip;
      const reader=new FileReader();
      return new Promise(resolve=>{reader.onload=()=>resolve(reader.result.split(',')[1]);reader.readAsDataURL(file)});
    })()`);
    await writeFile(process.argv[4], Buffer.from(data, 'base64'));
  }
  console.log('PASS second profile playback, download and continuity across a reaction');
  assert.deepEqual(await get(`(async () => {
    const {AttachmentList} = await import('/client/attachments.mjs');
    const list = new AttachmentList(), host = document.createElement('div');
    document.body.append(host);
    const file = { filename:'offline.webm', size_bytes:2000000, content_type:'application/octet-stream' };
    let loads=0;
    const fetch = async () => ++loads===1 ? null : new Blob(['invalid video']);
    host.append(list.row(file, {key:'video',fetch}));
    const before = loads;
    host.querySelector('button').click();
    await new Promise(r=>setTimeout(r,50));
    const retry=host.querySelector('button');
    retry.click();
    for(let i=0;i<80 && !host.querySelector('.video-unavailable');i++) await new Promise(r=>setTimeout(r,25));
    const result = [before, retry.textContent, loads, !!host.querySelector('.video-unavailable'), !!host.querySelector('a[download]')];
    list.clear();host.remove();return result;
  })()`), [0,'Retry',2,true,true]);
  console.log('PASS lazy loading, retry and download fallback for unsupported video');
} finally {
  try { await Promise.all(pages.map(page => page.close())); } finally { await host.dispose(); }
}
