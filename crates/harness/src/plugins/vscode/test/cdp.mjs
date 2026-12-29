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
  let disconnected = false;
  let resolveClosed;
  const closed = new Promise(resolve => { resolveClosed = resolve; });
  const handleDisconnect = reason => {
    if (disconnected) return;
    disconnected = true;
    for (const waiter of pending.values()) waiter.reject(new Error(reason));
    pending.clear();
    listeners.clear();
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
    close: () => {
      if (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING) ws.close();
    },
    closed,
  };
}

let sharedBrowser = null;
const reclaiming = new Set();
const liveBrowsers = new Set();
let exitHookRegistered = false;

function registerExitHook() {
  if (exitHookRegistered) return;
  exitHookRegistered = true;
  process.once('exit', () => {
    for (const cleanup of liveBrowsers) cleanup();
  });
}

export function combineErrors(errors, summary) {
  if (errors.length === 0) return null;
  if (errors.length === 1) return errors[0];
  return new AggregateError(errors, summary);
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

async function stopChild(child) {
  if (!child.pid || child.exitCode !== null || child.signalCode !== null) return;
  const exited = once(child, 'exit');
  child.kill('SIGTERM');
  const timeout = setTimeout(() => { if (child.exitCode === null) child.kill('SIGKILL'); }, 2000);
  await exited;
  clearTimeout(timeout);
}

async function startBrowser(onBroken) {
  const chromeBin = findChrome();
  const userDataDir = mkdtempSync(join(tmpdir(), 'hookah-chrome-'));
  const removeProfile = () => rmSync(userDataDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
  let child = null;
  const forceCleanup = () => {
    liveBrowsers.delete(forceCleanup);
    if (child && child.exitCode === null) child.kill('SIGKILL');
    removeProfile();
  };
  const rollbacks = [() => {
    liveBrowsers.delete(forceCleanup);
    removeProfile();
  }];
  liveBrowsers.add(forceCleanup);
  registerExitHook();
  let shutdownPromise = null;
  let reclaimPromise = null;
  const shutdown = () => {
    shutdownPromise ??= runRollbacks(rollbacks);
    return shutdownPromise;
  };
  return withRollbacks(rollbacks, async () => {
    child = spawn(chromeBin, [
      '--headless=new', '--disable-gpu', '--no-sandbox', '--disable-dev-shm-usage',
      '--no-first-run', '--no-default-browser-check', '--remote-debugging-port=0',
      `--user-data-dir=${userDataDir}`, 'about:blank',
    ], { stdio: ['ignore', 'ignore', 'pipe'] });
    rollbacks.push(() => stopChild(child));
    const wsUrl = await waitForDevToolsUrl(child);
    const cdp = await openCdpSocket(wsUrl, () => {
      onBroken();
      if (shutdownPromise) return;
      reclaimPromise = shutdown();
      reclaiming.add(reclaimPromise);
    });
    rollbacks.push(() => cdp.close());
    return {
      ...cdp,
      shutdown,
      waitReclaimed: () => reclaimPromise ?? Promise.resolve(),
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

after(async () => {
  const active = sharedBrowser;
  sharedBrowser = null;
  const tasks = [...reclaiming];
  reclaiming.clear();
  if (active) tasks.push((await active).shutdown());
  const results = await Promise.allSettled(tasks);
  const failures = results.filter(result => result.status === 'rejected').map(result => result.reason);
  const failure = combineErrors(failures, 'Browser shutdown failed');
  if (failure !== null) throw failure;
});
