import { spawn, spawnSync } from 'node:child_process';
import { once } from 'node:events';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { after } from 'node:test';

const asset = name => readFileSync(
  new URL('../../../../../cli/src/ui/assets/' + name, import.meta.url), 'utf8'
);
const indexHtml = asset('index.html');
const styleCss = asset('style.css');
const appJs = ['branch/picker.js', 'branch/metrics.js', 'slop/evidence.js', 'branch.js', 'app.js'].map(asset).join('\n');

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

async function openCdpSocket(wsUrl) {
  const ws = new WebSocket(wsUrl);
  await new Promise((resolve, reject) => {
    ws.addEventListener('open', resolve, { once: true });
    ws.addEventListener('error', () => reject(new Error(`Could not connect to Chrome DevTools at ${wsUrl}`)), { once: true });
  });
  let nextId = 0;
  const pending = new Map();
  const listeners = new Map();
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
  ws.addEventListener('close', () => {
    for (const waiter of pending.values()) waiter.reject(new Error('Chrome DevTools WebSocket closed.'));
    pending.clear();
  });
  return {
    send(method, params = {}, sessionId = undefined) {
      const id = ++nextId;
      const payload = sessionId ? { id, method, params, sessionId } : { id, method, params };
      return new Promise((resolve, reject) => {
        pending.set(id, { resolve, reject });
        ws.send(JSON.stringify(payload));
      });
    },
    subscribe: (sessionId, fn) => listeners.set(sessionId, fn),
    unsubscribe: sessionId => listeners.delete(sessionId),
    close: () => ws.close(),
  };
}

let sharedBrowser = null;
let exitHookRegistered = false;

async function startBrowser() {
  const userDataDir = mkdtempSync(join(tmpdir(), 'hookah-chrome-'));
  const child = spawn(findChrome(), [
    '--headless=new', '--disable-gpu', '--no-sandbox', '--disable-dev-shm-usage',
    '--no-first-run', '--no-default-browser-check', '--remote-debugging-port=0',
    `--user-data-dir=${userDataDir}`, 'about:blank',
  ], { stdio: ['ignore', 'ignore', 'pipe'] });
  let closed = false;
  const forceCleanup = () => {
    if (closed) return;
    closed = true;
    if (child.exitCode === null) child.kill('SIGKILL');
    rmSync(userDataDir, { recursive: true, force: true });
  };
  if (!exitHookRegistered) {
    exitHookRegistered = true;
    process.once('exit', forceCleanup);
  }
  let started = false;
  try {
    const wsUrl = await waitForDevToolsUrl(child);
    const cdp = await openCdpSocket(wsUrl);
    const shutdown = async () => {
      if (closed) return;
      closed = true;
      cdp.close();
      if (child.exitCode === null) {
        const exited = once(child, 'exit');
        child.kill('SIGTERM');
        const timeout = setTimeout(() => { if (child.exitCode === null) child.kill('SIGKILL'); }, 2000);
        await exited;
        clearTimeout(timeout);
      }
      rmSync(userDataDir, { recursive: true, force: true });
    };
    started = true;
    return { ...cdp, shutdown };
  } finally {
    if (!started) forceCleanup();
  }
}

function getBrowser() {
  sharedBrowser ??= startBrowser();
  return sharedBrowser;
}

after(async () => {
  const active = sharedBrowser;
  sharedBrowser = null;
  if (active) await (await active).shutdown();
});

function editorPage(storage) {
  const seed = JSON.stringify(Object.fromEntries(storage));
  const script = `<script>
(() => {
  let state = ${seed};
  window.__editorState = () => state;
  window.__copied = [];
  window.acquireVsCodeApi = () => ({
    getState: () => state,
    setState: next => { state = { ...next }; },
    postMessage: msg => {
      if (msg.type === 'hookah:copy') { window.__copied.push(msg.text); return; }
      if (msg.type !== 'hookah:api') return;
      fetch('/__bridge', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(msg),
      }).then(r => r.json()).then(reply => window.postMessage(reply, '*'));
    },
  });
})();
</script>`;
  return indexHtml.replace('<script src="/app.js" defer></script>', `${script}\n  <script src="/app.js" defer></script>`);
}

async function readBody(req) {
  let text = '';
  for await (const chunk of req) text += chunk;
  return text;
}

async function lookupRoute(routes, requests, method, path) {
  requests.push({ method, path });
  const entry = routes.get(`${method} ${path}`);
  return entry === undefined
    ? { ok: false, status: 405, body: { error: 'Method not allowed' } }
    : await entry;
}

function sendStatic(res, kind, body, status = 200) {
  res.statusCode = status;
  res.setHeader('Content-Type', kind);
  res.end(body);
}

async function startFixtureServer({ routes, storage, requests }) {
  const staticPages = new Map([
    ['GET /', ['text/html; charset=utf-8', () => indexHtml, 200]],
    ['GET /editor', ['text/html; charset=utf-8', () => editorPage(storage), 200]],
    ['GET /style.css', ['text/css; charset=utf-8', () => styleCss, 200]],
    ['GET /app.js', ['application/javascript; charset=utf-8', () => appJs, 200]],
    ['GET /favicon.ico', ['image/x-icon', () => '', 204]],
  ]);
  const server = createServer(async (req, res) => {
    const url = req.url ?? '/';
    const page = staticPages.get(`${req.method} ${url}`);
    if (page) return sendStatic(res, page[0], page[1](), page[2]);
    if (req.method === 'POST' && url === '/__bridge') {
      const msg = JSON.parse(await readBody(req));
      const reply = await lookupRoute(routes, requests, msg.method, msg.path);
      return sendStatic(res, 'application/json', JSON.stringify({
        type: 'hookah:api:response',
        id: msg.id,
        ok: reply.ok,
        status: reply.status,
        data: reply.body,
        error: reply.body?.error ?? null,
      }));
    }
    const reply = await lookupRoute(routes, requests, req.method, url);
    sendStatic(res, 'application/json', JSON.stringify(reply.body), reply.status);
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const { port } = server.address();
  return { server, port };
}

function formatConsoleArgs(args) {
  return (args ?? []).map(arg => arg.value ?? arg.description ?? arg.type).join(' ');
}

function recordSessionErrors(errors) {
  return (method, params) => {
    if (method === 'Runtime.exceptionThrown') {
      const detail = params.exceptionDetails;
      errors.push(detail?.exception?.description ?? detail?.text ?? 'Uncaught browser exception');
    }
    if (method === 'Runtime.consoleAPICalled' && (params.type === 'error' || params.type === 'warning')) {
      errors.push(`console.${params.type}: ${formatConsoleArgs(params.args)}`);
    }
  };
}

function createHelpers(browser, sessionId, editor) {
  const evalJs = async expression => {
    const { result, exceptionDetails } = await browser.send('Runtime.evaluate', {
      expression, returnByValue: true, awaitPromise: true,
    }, sessionId);
    if (exceptionDetails) {
      throw new Error(exceptionDetails.exception?.description ?? exceptionDetails.text ?? 'Browser eval failed');
    }
    return result?.value;
  };
  const waitFor = async (expression, timeoutMs = 4000) => {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      const value = await evalJs(expression);
      if (value) return value;
      await new Promise(resolve => setTimeout(resolve, 15));
    }
    throw new Error(`Timed out waiting for condition: ${expression}`);
  };
  const settle = () => evalJs('new Promise(r => requestAnimationFrame(() => setTimeout(r, 0)))');
  return {
    evalJs,
    waitFor,
    settle,
    click: selector => evalJs(`(() => { const n = document.querySelector(${JSON.stringify(selector)}); if (!n) throw new Error('Missing element: ' + ${JSON.stringify(selector)}); n.click(); })()`),
    clickButton: label => evalJs(`(() => { const b = [...document.querySelectorAll('button')].find(n => n.textContent === ${JSON.stringify(label)}); if (!b) throw new Error('Missing button: ' + ${JSON.stringify(label)}); b.click(); })()`),
    tab: name => evalJs(`(() => { document.querySelector('[data-tab=' + ${JSON.stringify(name)} + ']').click(); })()`),
    setInput: (selector, value) => evalJs(`(() => { const n = document.querySelector(${JSON.stringify(selector)}); n.value = ${JSON.stringify(value)}; n.dispatchEvent(new Event('input', { bubbles: true })); })()`),
    setChecked: (selector, checked) => evalJs(`(() => { const n = document.querySelector(${JSON.stringify(selector)}); n.checked = ${Boolean(checked)}; n.dispatchEvent(new Event('change', { bubbles: true })); })()`),
    submit: (selector = 'form') => evalJs(`(() => { document.querySelector(${JSON.stringify(selector)}).dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })); })()`),
    text: selector => evalJs(`document.querySelector(${JSON.stringify(selector)})?.textContent ?? null`),
    texts: selector => evalJs(`[...document.querySelectorAll(${JSON.stringify(selector)})].map(n => n.textContent)`),
    value: selector => evalJs(`document.querySelector(${JSON.stringify(selector)})?.value ?? null`),
    exists: selector => evalJs(`Boolean(document.querySelector(${JSON.stringify(selector)}))`),
    buttonAttr: (label, attr) => evalJs(`[...document.querySelectorAll('button')].find(n => n.textContent === ${JSON.stringify(label)})?.getAttribute(${JSON.stringify(attr)}) ?? null`),
    attrsAll: (selector, attrs) => evalJs(`[...document.querySelectorAll(${JSON.stringify(selector)})].map(n => ${JSON.stringify(attrs)}.map(a => n.getAttribute(a)))`),
    storageGet: key => evalJs(editor
      ? `window.__editorState()[${JSON.stringify(key)}] ?? null`
      : `localStorage.getItem(${JSON.stringify(key)})`),
    storageSnapshot: async () => new Map(await evalJs(editor
      ? 'Object.entries(window.__editorState())'
      : 'Object.entries(localStorage)')),
    deliver: data => evalJs(`window.postMessage(${JSON.stringify(data)}, '*')`),
  };
}

export async function mountDashboard(t, { routes, storage = new Map(), editor = false } = {}) {
  const requests = [];
  const errors = [];
  const browser = await getBrowser();
  const { server, port } = await startFixtureServer({ routes, storage, requests });
  const { browserContextId } = await browser.send('Target.createBrowserContext', { disposeOnDetach: true });
  let closed = false;
  let sessionId = null;

  const close = async () => {
    if (closed) return;
    closed = true;
    try {
      if (sessionId) browser.unsubscribe(sessionId);
      await browser.send('Target.disposeBrowserContext', { browserContextId });
    } finally {
      server.closeAllConnections();
      await new Promise(resolve => server.close(resolve));
    }
    if (errors.length > 0) throw new Error(`Unexpected browser errors:\n${errors.join('\n')}`);
  };
  t.after(close);

  const { targetId } = await browser.send('Target.createTarget', { url: 'about:blank', browserContextId });
  ({ sessionId } = await browser.send('Target.attachToTarget', { targetId, flatten: true }));
  browser.subscribe(sessionId, recordSessionErrors(errors));
  await browser.send('Runtime.enable', {}, sessionId);
  await browser.send('Page.enable', {}, sessionId);

  if (!editor && storage.size > 0) {
    const entries = JSON.stringify([...storage.entries()]);
    await browser.send('Page.addScriptToEvaluateOnNewDocument', {
      source: `if (location.origin !== 'null') { for (const [k, v] of ${entries}) localStorage.setItem(k, v); }`,
    }, sessionId);
  }

  const loaded = new Promise(resolve => {
    const prev = recordSessionErrors(errors);
    browser.subscribe(sessionId, (method, params) => {
      prev(method, params);
      if (method === 'Page.loadEventFired') resolve();
    });
  });
  await browser.send('Page.navigate', { url: `http://127.0.0.1:${port}${editor ? '/editor' : '/'}` }, sessionId);
  await loaded;

  const helpers = createHelpers(browser, sessionId, editor);
  await helpers.waitFor("document.getElementById('name')?.textContent !== 'Dashboard' || document.getElementById('error')?.hidden === false");
  await helpers.settle();
  return { ...helpers, requests, errors, close };
}
