import { spawn, spawnSync } from 'node:child_process';
import { once } from 'node:events';
import { existsSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { after } from 'node:test';

function findChrome() {
  const explicit = process.env.CHROME_BIN;
  if (explicit && existsSync(explicit)) return explicit;
  const fixed = [
    '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
    '/usr/bin/google-chrome',
    '/usr/bin/google-chrome-stable',
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
  ];
  const direct = fixed.find(path => existsSync(path));
  if (direct) return direct;
  for (const name of ['google-chrome', 'google-chrome-stable', 'chromium', 'chromium-browser']) {
    const probe = spawnSync('which', [name], { encoding: 'utf8' });
    const resolved = probe.status === 0 ? probe.stdout.trim() : '';
    if (resolved && existsSync(resolved)) return resolved;
  }
  throw new Error('No Chrome or Chromium executable found; set CHROME_BIN to run real browser tests.');
}

function waitForDevToolsUrl(child) {
  return new Promise((resolve, reject) => {
    let buffer = '';
    const timer = setTimeout(() => reject(new Error('Timed out waiting for headless Chrome DevTools URL.')), 15_000);
    const onData = chunk => {
      buffer += chunk.toString('utf8');
      const match = /DevTools listening on (ws:\/\/\S+)/.exec(buffer);
      if (!match) return;
      clearTimeout(timer);
      child.stderr.off('data', onData);
      resolve(match[1]);
    };
    child.stderr.on('data', onData);
    child.once('error', error => { clearTimeout(timer); reject(error); });
    child.once('exit', code => { clearTimeout(timer); reject(new Error(`Headless Chrome exited early (${code}): ${buffer}`)); });
  });
}

async function openCdpSocket(wsUrl, onDisconnect) {
  const ws = new WebSocket(wsUrl);
  await new Promise((resolve, reject) => {
    ws.addEventListener('open', resolve, { once: true });
    ws.addEventListener('error', () => reject(new Error(`Could not connect to Chrome DevTools at ${wsUrl}`)), { once: true });
  });
  let nextId = 0;
  const pending = new Map();
  const listeners = new Map();
  const disconnectListeners = new Set();
  let disconnected = false;
  let disconnectReason = null;
  let resolveClosed;
  const closed = new Promise(resolve => { resolveClosed = resolve; });
  const handleDisconnect = reason => {
    if (disconnected) return;
    disconnected = true;
    disconnectReason = reason;
    for (const waiter of pending.values()) waiter.reject(new Error(reason));
    pending.clear();
    listeners.clear();
    for (const listener of disconnectListeners) listener(reason);
    disconnectListeners.clear();
    onDisconnect?.();
    resolveClosed();
  };
  ws.addEventListener('message', event => {
    const msg = JSON.parse(String(event.data));
    if (msg.id !== undefined) {
      const waiter = pending.get(msg.id);
      if (!waiter) return;
      pending.delete(msg.id);
      if (msg.error) waiter.reject(new Error(`${msg.error.message} (${msg.error.code})`));
      else waiter.resolve(msg.result);
      return;
    }
    if (msg.sessionId) listeners.get(msg.sessionId)?.(msg.method, msg.params);
  });
  ws.addEventListener('close', () => handleDisconnect('Chrome DevTools WebSocket closed.'));
  ws.addEventListener('error', () => handleDisconnect('Chrome DevTools WebSocket errored.'));
  return {
    send(method, params = {}, sessionId = undefined) {
      if (ws.readyState !== WebSocket.OPEN) {
        return Promise.reject(new Error(`CDP WebSocket closed before ${method}`));
      }
      const id = ++nextId;
      const payload = sessionId ? { id, method, params, sessionId } : { id, method, params };
      return new Promise((resolve, reject) => {
        ws.send(JSON.stringify(payload));
        pending.set(id, { resolve, reject });
      });
    },
    subscribe: (sessionId, fn) => listeners.set(sessionId, fn),
    unsubscribe: sessionId => listeners.delete(sessionId),
    onDisconnect(fn) {
      if (disconnected) {
        fn(disconnectReason ?? 'Chrome DevTools WebSocket closed.');
        return () => {};
      }
      disconnectListeners.add(fn);
      return () => disconnectListeners.delete(fn);
    },
    close: () => {
      if (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING) ws.close();
    },
    closed,
  };
}

let sharedBrowser = null;
let profileRemovalHook = null;
const reclaiming = new Set();
const liveBrowsers = new Set();
let exitHookRegistered = false;

export function setProfileRemovalHook(hook) {
  const previous = profileRemovalHook;
  profileRemovalHook = hook;
  return () => { profileRemovalHook = previous; };
}

function registerExitHook() {
  if (exitHookRegistered) return;
  exitHookRegistered = true;
  process.once('exit', () => {
    for (const cleanup of liveBrowsers) cleanup();
  });
}

function isInstanceOf(value, Ctor) {
  try {
    return value instanceof Ctor;
  } catch {
    return false;
  }
}

export function isErrorObject(value) {
  return isInstanceOf(value, Error);
}

function normalizeFailure(value) {
  if (isErrorObject(value)) return value;
  return new Error('Failure with non-Error value', { cause: value });
}

function readFlattenableMembers(error) {
  if (!isInstanceOf(error, AggregateError)) return null;
  try {
    const members = error.errors;
    if (!Array.isArray(members) || members.length === 0) return null;
    const snapshot = [];
    for (let i = 0; i < members.length; i += 1) {
      if (!Object.prototype.hasOwnProperty.call(members, i)) return null;
      const item = members[i];
      if (!isErrorObject(item)) return null;
      snapshot.push(item);
    }
    return snapshot;
  } catch {
    return null;
  }
}

function flattenErrors(errors) {
  const flat = [];
  for (let i = 0; i < errors.length; i += 1) {
    const item = errors[i];
    const members = readFlattenableMembers(item);
    if (members !== null) flat.push(...flattenErrors(members));
    else flat.push(item);
  }
  return flat;
}

export function combineErrors(errors, summary) {
  if (errors.length === 0) return null;
  const flat = flattenErrors(errors).map(normalizeFailure);
  return flat.length === 1 ? flat[0] : new AggregateError(flat, summary);
}

export async function collectRollbacks(rollbacks) {
  const failures = [];
  while (rollbacks.length > 0) {
    try {
      await rollbacks.pop()();
    } catch (error) {
      failures.push(error);
    }
  }
  return failures;
}

export async function runRollbacks(rollbacks) {
  const failure = combineErrors(await collectRollbacks(rollbacks), 'Cleanup failed');
  if (failure !== null) throw failure;
}

export async function withRollbacks(rollbacks, work, onFailure = () => {}) {
  try {
    return await work();
  } catch (setupError) {
    onFailure();
    const cleanupErrors = await collectRollbacks(rollbacks);
    throw combineErrors([setupError, ...cleanupErrors], 'Setup and cleanup failed');
  }
}

function signalChildTree(child, signal) {
  if (!child?.pid) return;
  if (process.platform !== 'win32') {
    try {
      process.kill(-child.pid, signal);
      return;
    } catch {
      // Fall back to the direct child when process-group signaling is unavailable.
    }
  }
  try {
    child.kill(signal);
  } catch {
    // Process already exited.
  }
}

async function stopChild(child) {
  if (!child.pid || child.exitCode !== null || child.signalCode !== null) return;
  const exited = once(child, 'exit');
  signalChildTree(child, 'SIGTERM');
  const timeout = setTimeout(() => { if (child.exitCode === null) signalChildTree(child, 'SIGKILL'); }, 2000);
  await exited;
  clearTimeout(timeout);
  signalChildTree(child, 'SIGKILL');
}

async function startBrowser(onBroken) {
  const chromeBin = findChrome();
  const userDataDir = mkdtempSync(join(tmpdir(), 'hookah-chrome-'));
  const removeProfile = () => {
    rmSync(userDataDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
    profileRemovalHook?.(userDataDir);
  };
  let child = null;
  const forceCleanup = () => {
    liveBrowsers.delete(forceCleanup);
    if (child && child.exitCode === null) signalChildTree(child, 'SIGKILL');
    rmSync(userDataDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
  };
  const rollbacks = [() => {
    liveBrowsers.delete(forceCleanup);
    removeProfile();
  }];
  liveBrowsers.add(forceCleanup);
  registerExitHook();
  let shutdownPromise = null;
  let reclaimRecord = null;
  const shutdown = () => {
    shutdownPromise ??= runRollbacks(rollbacks);
    return shutdownPromise;
  };
  return withRollbacks(rollbacks, async () => {
    child = spawn(chromeBin, [
      '--headless=new', '--disable-gpu', '--no-sandbox', '--disable-dev-shm-usage',
      '--disable-crash-reporter', '--disable-breakpad',
      '--no-first-run', '--no-default-browser-check', '--remote-debugging-port=0',
      `--user-data-dir=${userDataDir}`, 'about:blank',
    ], { stdio: ['ignore', 'ignore', 'pipe'], detached: process.platform !== 'win32' });
    rollbacks.push(() => stopChild(child));
    const wsUrl = await waitForDevToolsUrl(child);
    const cdp = await openCdpSocket(wsUrl, () => {
      onBroken();
      if (shutdownPromise) return;
      reclaimRecord = {
        settled: shutdown().then(() => null, error => error),
        claimed: false,
      };
      reclaiming.add(reclaimRecord);
    });
    rollbacks.push(() => cdp.close());
    return {
      ...cdp,
      shutdown,
      waitReclaimed: async () => {
        if (reclaimRecord === null) return;
        reclaimRecord.claimed = true;
        const failure = await reclaimRecord.settled;
        if (failure !== null) throw failure;
      },
    };
  });
}

export function getBrowser() {
  if (!sharedBrowser) {
    let pending = null;
    pending = startBrowser(() => {
      if (sharedBrowser === pending) sharedBrowser = null;
    }).catch(error => {
      if (sharedBrowser === pending) sharedBrowser = null;
      throw error;
    });
    sharedBrowser = pending;
  }
  return sharedBrowser;
}

export async function disconnectSharedBrowser() {
  const active = sharedBrowser;
  if (!active) return;
  const browser = await active;
  browser.close();
  await browser.closed;
}

async function collectUnclaimedReclamations() {
  const records = [...reclaiming];
  reclaiming.clear();
  const unclaimed = records.filter(record => !record.claimed);
  const settled = await Promise.all(unclaimed.map(record => record.settled));
  return settled.filter(error => error !== null);
}

export async function drainReclaimedBrowsers() {
  const failure = combineErrors(await collectUnclaimedReclamations(), 'Browser shutdown failed');
  if (failure !== null) throw failure;
}

after(async () => {
  const active = sharedBrowser;
  sharedBrowser = null;
  const failures = await collectUnclaimedReclamations();
  if (active) {
    const activeError = await active.then(browser => browser.shutdown()).then(() => null, error => error);
    if (activeError !== null) failures.push(activeError);
  }
  const failure = combineErrors(failures, 'Browser shutdown failed');
  if (failure !== null) throw failure;
});
