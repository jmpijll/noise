// Real WebView2, synthetic voice and a borderless fixture in a disposable guest.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { recoveryHost, until } from './browser/recovery-host.mjs';

assert.equal(process.platform, 'win32');
assert.equal(process.env.NOISE_TEST_DISPOSABLE_GUEST, '1', 'Run only in a disposable Windows guest');
const exe = path.resolve(process.argv[2]);
const profile = await fs.mkdtemp(path.join(os.tmpdir(), 'noise-overlay-'));

// Served by the test proxy only. Report phase names, never page contents.
async function drive() {
  const desktop = window.__noiseDesktop;
  if (!desktop) return;
  const report = async name => (await fetch('/fixture/' + name)).json();
  const wait = async (label, test) => {
    await report(label);
    for (let i = 0; i < 180; i++) {
      if (await test()) return;
      await new Promise(resolve => setTimeout(resolve, 150));
    }
    throw Error(label);
  };
  const el = selector => document.querySelector(selector);
  try {
    const send = desktop.reportGameOverlay;
    let roster;
    desktop.reportGameOverlay = rows => { roster = rows; send(rows); };
    Object.defineProperty(navigator.mediaDevices, 'getUserMedia', { value: async constraints => {
      if (!constraints.audio || constraints.video) throw Error('Expected only a synthetic microphone');
      const ctx = new AudioContext();
      const tone = ctx.createOscillator();
      tone.frequency.value = 370;
      const out = ctx.createMediaStreamDestination();
      tone.connect(out);
      tone.start();
      await ctx.resume();
      return out.stream;
    }});
    Object.defineProperty(navigator.mediaDevices, 'enumerateDevices', { value: async () => [
      { kind: 'audioinput', label: 'Synthetic microphone', deviceId: 'synthetic-mic' },
    ]});
    await wait('login', () => document.readyState === 'complete' && el('#login'));
    el('#username').value = 'testguest';
    el('#password').value = 'test-password-918';
    el('#login').requestSubmit();
    await wait('synced', () => el('#menu-refresh')?.dataset.synced && !el('#panes').hidden);
    await wait('settings', () => el('#desktop-overlay-row')?.hidden === false);
    const select = el('#desktop-overlay');
    if (select.value !== 'off') throw Error('Expected opt-in');
    const change = async value => {
      select.value = value;
      select.dispatchEvent(new Event('change'));
      await wait(value, async () => !select.disabled && (await desktop.getState()).prefs.gameOverlay === value);
    };
    await change('top-left');
    const join = '.live-room[data-room-name=recovery-room] [data-action=join-voice]';
    await wait('join', () => el(join) && !el(join).disabled);
    el(join).click();
    await wait('choice', () => el('.join-options > :first-child'));
    el('.join-options > :first-child').click();
    el('.join-actions button:last-child').click();
    await wait('speaking', () => roster?.length === 1 && roster[0].speaking && roster[0].avatar?.length === 5464);
    await wait('game', async () => (await report('poll')).left);
    el('[data-action=dock-mute]').click();
    await wait('muted', () => roster[0].muted && !roster[0].speaking);
    await change('bottom-right');
    await wait('moved', async () => (await report('poll')).right);
    await change('off');
    await wait('off-confirmed', async () => (await report('poll')).off);
    await change('top-right');
    await wait('restored', async () => (await report('poll')).restored);
    el('[data-action=leave-voice]').click();
    await wait('left', () => roster?.length === 0);
    await report('done');
  } catch {
    await report('failure');
  }
}

// The guest reports only foreground status, placement and window styles.
const form = String.raw`
$ErrorActionPreference='Stop'
Add-Type -AssemblyName System.Windows.Forms
Add-Type -Name Fixture -Namespace Test -MemberDefinition '
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] static extern int GetWindowLong(IntPtr h, int index);
    [DllImport("user32.dll",CharSet=CharSet.Unicode)] static extern IntPtr FindWindow(string cls,string title);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h,out Rect r);
    struct Rect { public int l,t,r,b; }
    public static string Check(IntPtr game, int width, int height) {
        if (GetForegroundWindow()!=game) return "background";
        var h=FindWindow("Static","Noise voice overlay");
        Rect r;
        if(h==IntPtr.Zero || !IsWindowVisible(h)) return "hidden";
        if ((GetWindowLong(h,-20) & 0x080800A8)!=0x080800A8 || !GetWindowRect(h,out r)) return "bad-styles";
        return (r.t>height/2?"bottom":"top") + (r.l>width/2?"-right":"-left");
    }
'
[void][Test.Fixture]::SetProcessDPIAware()
$f = New-Object System.Windows.Forms.Form
$f.FormBorderStyle = 'None'
$f.StartPosition = 'Manual'
$f.Bounds = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
$f.Show()
$f.Activate()
[void][Test.Fixture]::SetForegroundWindow($f.Handle)
while ($f.Visible) {
  [System.Windows.Forms.Application]::DoEvents()
  [Console]::WriteLine([Test.Fixture]::Check($f.Handle, $f.Width, $f.Height))
  Start-Sleep -Milliseconds 150
}
`;
let host, child, game;
let phase, failed, observed;
const status = {};
const wait = (title, ready) => until(title, () => {
  if (failed || child.exitCode !== null || game?.exitCode != null) throw Error('Failure during ' + phase);
  return ready();
}, 20000);
try {
  host = await recoveryHost(path.join(path.dirname(exe), 'noise-server.exe'), {
    script: () => '(' + drive.toString() + ')()',
    report: name => {
      if (name !== 'poll') {
        console.log('WebView2', name);
        if (name === 'failure') failed = true;
        else phase = name;
      }
      return status;
    },
  });
  const dir = path.join(profile, 'Noise');
  await fs.mkdir(dir);
  const config = path.join(dir, 'desktop.json');
  await fs.writeFile(config, JSON.stringify({
    prefs: {}, servers: [{url:host.client, name:'Fixture', lastUsed:1}], lastServer:host.client,
  }));
  child = spawn(exe, [], {windowsHide:true, stdio:'ignore', env:{...process.env, LOCALAPPDATA:profile}});
  await once(child, 'spawn');
  await wait('voice and avatar', () => phase === 'game');
  game = spawn('powershell.exe', ['-NoProfile', '-STA', '-WindowStyle', 'Hidden', '-EncodedCommand',
    Buffer.from(form, 'utf16le').toString('base64')], {windowsHide:true, stdio:['ignore','pipe','inherit']});
  game.stdout.on('data', data => {
    const value = data.toString().trim().split(/\s+/).at(-1);
    if (observed !== value) console.log('Game', value);
    observed = value;
  });
  for (const [step, expected, key] of [
    ['game', 'top-left', 'left'], ['moved', 'bottom-right', 'right'],
    ['off-confirmed', 'hidden', 'off'], ['restored', 'top-right', 'restored'], ['done', 'hidden', 'done'],
  ]) {
    await wait(step, () => phase === step && observed === expected);
    status[key] = true;
  }
  assert.equal(JSON.parse(await fs.readFile(config, 'utf8')).prefs.gameOverlay, 'top-right');
  console.log('PASS Windows overlay, voice, portrait, mute, focus, window styles, placement, disable, persistence and leave');
} finally {
  for (const proc of [game, child]) if (proc?.pid && proc.exitCode === null) {
    const exited = once(proc,'exit');
    proc.kill();
    await exited;
  }
  await host?.dispose();
  await fs.rm(profile, {recursive:true, force:true, maxRetries:10, retryDelay:200});
}
