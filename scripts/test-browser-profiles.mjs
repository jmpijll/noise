// Throwaway browser profiles go away however a suite ends, and the start-up
// sweep removes only old, unused directories with the exact name.
//   node --test scripts/test-browser-profiles.mjs
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { profileUsers, sweepProfiles, STALE_MS } from './browser/profiles.mjs';

const cdp = new URL('./browser/cdp.mjs', import.meta.url).href;
const profiles = new URL('./browser/profiles.mjs', import.meta.url).href;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const temp = () => fs.mkdtempSync(path.join(os.tmpdir(), 'noise-profile-test-'));
const drop = (dir) => fs.rmSync(dir, { recursive: true, force: true, maxRetries: 20, retryDelay: 200 });

test('the sweep removes only old, unused profiles with the exact name', async () => {
  const root = temp();
  const target = temp();
  let holder;
  try {
    const old = new Date(Date.now() - STALE_MS - 60_000);
    const make = (name, when = old) => {
      const dir = path.join(root, name);
      fs.mkdirSync(path.join(dir, 'Default'), { recursive: true });
      fs.writeFileSync(path.join(dir, 'Default', 'Preferences'), '{}');
      fs.utimesSync(dir, when, when);
      return dir;
    };
    const stale = make('noise-browser-profile-peer-0123456789ab');
    const kept = [
      make('noise-browser-profile-peer-ba9876543210', new Date()),
      make('noise-browser-profile-peer-0123456789'),
      make('noise-browser-profile-peer-0123456789ab-copy'),
      make('noise-browser-profile-peer-ZZ23456789ab'),
      make('other-browser-profile-peer-0123456789ab'),
    ];
    const used = make('noise-browser-profile-peer-aaaaaaaaaaaa');
    holder = spawn(process.execPath, ['-e', 'setInterval(() => {}, 1000)', used], { stdio: 'ignore', windowsHide: true });
    await new Promise((resolve, reject) => holder.once('spawn', resolve).once('error', reject));

    fs.writeFileSync(path.join(target, 'keep.txt'), 'keep');
    const link = path.join(root, 'noise-browser-profile-peer-bbbbbbbbbbbb');
    fs.symlinkSync(target, link, process.platform === 'win32' ? 'junction' : 'dir');
    fs.lutimesSync(link, old, old);

    assert.deepEqual(await sweepProfiles(root), [stale]);
    assert.equal(fs.existsSync(stale), false);
    for (const dir of [...kept, used]) assert.ok(fs.existsSync(dir), path.basename(dir) + ' is kept');
    assert.ok(fs.lstatSync(link).isSymbolicLink(), 'the link is kept');
    assert.equal(fs.readFileSync(path.join(target, 'keep.txt'), 'utf8'), 'keep');
  } finally {
    holder?.kill();
    drop(root);
    drop(target);
  }
});

// A suite in its own process: launch, say where the profile is, then end.
const suite = `
  const [root, ending] = process.argv.slice(1);
  const { launchBrowser } = await import(${JSON.stringify(cdp)});
  const { killProfileUsers } = await import(${JSON.stringify(profiles)});
  const b = await launchBrowser({ label: 'profile-test', profileRoot: root, disableGpu: true });
  await new Promise((r) => process.stdout.write(b.profileDir + '\\n', r));
  if (ending === 'fails') throw new Error('expected failure');
  if (ending === 'exits') process.exit(0);
  if (ending === 'browser-killed') {
    killProfileUsers(b.profileDir);
    const { profileRemoved } = await b.close();
    process.exit(profileRemoved ? 0 : 3);
  }
  setInterval(() => {}, 1000);
`;

for (const [ending, label] of [
  ['fails', 'an uncaught failure'],
  ['exits', 'an exit without close()'],
  ['killed', 'a hard kill (a timeout, or Ctrl+C on Windows)'],
  ['browser-killed', 'a killed browser'],
  ...(process.platform === 'win32' ? [] : [['interrupted', 'Ctrl+C']]),
]) {
  test('the profile is removed after ' + label, { timeout: 180_000 }, async () => {
    const root = temp();
    const child = spawn(process.execPath, ['--input-type=module', '-e', suite, root, ending], { stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true });
    let out = '', err = '';
    child.stdout.on('data', (d) => { out += d; });
    child.stderr.on('data', (d) => { err += d; });
    const exited = new Promise((r) => child.once('exit', (code) => r(code)));
    try {
      const launchBy = Date.now() + 90_000;
      while (!out.includes('\n')) {
        assert.ok(Date.now() < launchBy && child.exitCode === null, 'the browser did not launch: ' + err);
        await sleep(100);
      }
      const dir = out.split('\n')[0];
      assert.ok(dir.startsWith(root), dir);
      if (ending === 'killed') child.kill('SIGKILL');
      if (ending === 'interrupted') child.kill('SIGINT');
      const code = await exited;
      if (ending === 'browser-killed') assert.equal(code, 0, err);
      const goneBy = Date.now() + 100_000;
      while (fs.existsSync(dir)) {
        assert.ok(Date.now() < goneBy, 'the profile is still there: ' + dir);
        await sleep(250);
      }
      assert.deepEqual(profileUsers(dir), [], 'no browser is left running');
    } finally {
      child.kill('SIGKILL');
      drop(root);
    }
  });
}
