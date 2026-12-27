// Throwaway browser profiles, removed however their suite ends.
//
// cdp.mjs removes a profile in close(). A guard process covers a suite that
// throws, exits without closing, is interrupted or is killed outright: it
// watches the suite's process and cleans up once that is gone. The next run
// removes what even the guard could not (a reboot, the end of the session).
import { spawn, execFile, execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';

const execFileAsync = promisify(execFile);

// Exactly what launchBrowser makes: the label, then 12 hex characters.
export const PROFILE_NAME = /^noise-browser-profile-.+-[0-9a-f]{12}$/;
export const STALE_MS = 6 * 60 * 60 * 1000;

function parseProcesses(out) {
  return out.split(/\r?\n/).map((line) => line.match(/^\s*(\d+)\s+(.*)$/)).filter(Boolean)
    .map(([, pid, args]) => ({ pid: Number(pid), args: args.toLowerCase() }));
}

function processListCommand(filter = '') {
  const windows = process.platform === 'win32';
  const where = filter ? ` -Filter "${filter}"` : '';
  return windows
    ? ['powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', `Get-CimInstance Win32_Process${where} -Property ProcessId,CommandLine | ForEach-Object { "$($_.ProcessId) $($_.CommandLine)" }`]]
    : ['ps', ['-A', '-ww', '-o', 'pid=,args=']];
}

// Every process with its command line, or null when they cannot be listed.
function processes(filter = '') {
  try {
    const [cmd, args] = processListCommand(filter);
    const out = execFileSync(cmd, args,
      { encoding: 'utf8', windowsHide: true, timeout: 60000, maxBuffer: 32 * 1024 * 1024, stdio: ['ignore', 'pipe', 'ignore'] });
    return parseProcesses(out);
  } catch {
    return null;
  }
}

async function processesAsync(filter = '') {
  try {
    const [cmd, args] = processListCommand(filter);
    const { stdout } = await execFileAsync(cmd, args,
      { encoding: 'utf8', windowsHide: true, timeout: 60000, maxBuffer: 32 * 1024 * 1024 });
    return parseProcesses(stdout);
  } catch {
    return null;
  }
}

function profileFilter(dir) {
  const name = path.basename(dir);
  return PROFILE_NAME.test(name) ? `CommandLine LIKE '%${name}%'` : '';
}

// The browser processes started on this profile.
export function profileUsers(dir) {
  const name = path.basename(dir).toLowerCase();
  return (processes(profileFilter(dir)) || []).filter((p) => p.args.includes('user-data-dir') && p.args.includes(name));
}

export function killProfileUsers(dir) {
  for (const { pid } of profileUsers(dir)) {
    try {
      process.kill(pid, 'SIGKILL');
    } catch {
      // Already gone
    }
  }
}

// Non-blocking variant for async close() paths so a dev-ui proxy running in
// the same Node process stays responsive to live WebRTC peers during cleanup.
export async function killProfileUsersAsync(dir) {
  const name = path.basename(dir).toLowerCase();
  const list = (await processesAsync(profileFilter(dir))) || [];
  for (const { pid } of list.filter((p) => p.args.includes('user-data-dir') && p.args.includes(name))) {
    try {
      process.kill(pid, 'SIGKILL');
    } catch {
      // Already gone
    }
  }
}

// Windows holds a closed browser's files for a moment, so try again.
export async function removeProfile(dir, { retries = 15, delayMs = 200 } = {}) {
  if (!dir) return true;
  for (let i = 0; i < retries && fs.existsSync(dir); i++) {
    try {
      fs.rmSync(dir, { recursive: true, force: true });
    } catch {
      await new Promise((r) => setTimeout(r, delayMs));
    }
  }
  return !fs.existsSync(dir);
}

// Leftovers of earlier runs: only a real directory (never a link or junction)
// with the exact name, untouched for six hours, that no process mentions.
export async function sweepProfiles(root, { olderThan = STALE_MS } = {}) {
  let names;
  try {
    names = fs.readdirSync(root);
  } catch {
    return [];
  }
  const stale = names.filter((name) => PROFILE_NAME.test(name)).map((name) => path.join(root, name)).filter((dir) => {
    try {
      const stat = fs.lstatSync(dir);
      return stat.isDirectory() && Date.now() - stat.mtimeMs > olderThan;
    } catch {
      return false;
    }
  });
  if (!stale.length) return [];
  const running = await processesAsync("CommandLine LIKE '%noise-browser-profile-%'");
  if (!running) return [];
  const removed = [];
  for (const dir of stale) {
    const name = path.basename(dir).toLowerCase();
    if (running.some((p) => p.args.includes(name))) continue;
    if (await removeProfile(dir, { retries: 3 })) removed.push(dir);
  }
  return removed;
}

const self = fileURLToPath(import.meta.url);

// On Windows a detached process has no console, so no window.
function detached(args) {
  const child = spawn(process.execPath, [self, ...args], { cwd: os.tmpdir(), stdio: 'ignore', detached: true, windowsHide: true });
  child.on('error', () => {});
  child.unref();
}

// The guard is started through a process that exits at once: MSYS `timeout`
// and `taskkill /T` kill a suite's descendants, and it must not be one.
export function guardProfile(dir) {
  detached(['--guard-launch', String(process.pid), dir]);
}

function alive(pid) {
  try {
    process.kill(pid, 0);
    return true;
  } catch (e) {
    return e.code === 'EPERM';
  }
}

async function runGuard(owner, dir) {
  if (!PROFILE_NAME.test(path.basename(dir))) return;
  while (alive(owner)) {
    if (!fs.existsSync(dir)) return;
    await new Promise((r) => setTimeout(r, 1000));
  }
  if (!fs.existsSync(dir)) return;
  killProfileUsers(dir);
  await removeProfile(dir, { retries: 450 });
}

if (path.resolve(process.argv[1] || '') === self) {
  const [mode, owner, dir] = process.argv.slice(2);
  if (mode === '--guard-launch') detached(['--guard', owner, dir]);
  if (mode === '--guard') await runGuard(Number(owner), dir);
}
