import { once } from 'node:events';
import { readFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { text } from 'node:stream/consumers';
import {
  collectRollbacks, combineErrors, disconnectSharedBrowser, drainReclaimedBrowsers, getBrowser,
  isErrorObject, setProfileRemovalHook, withRollbacks,
} from './cdp.mjs';

export { disconnectSharedBrowser, drainReclaimedBrowsers, setProfileRemovalHook };

const asset = name => readFileSync(
  new URL('../../../../../cli/src/ui/assets/' + name, import.meta.url), 'utf8'
);
const indexHtml = asset('index.html');
const styleCss = asset('style.css');
const appJs = ['branch/picker.js', 'branch/metrics.js', 'slop/evidence.js', 'branch.js', 'app.js'].map(asset).join('\n');

function editorPage(storage, bodyClass = '') {
  const seed = JSON.stringify(Object.fromEntries(storage));
  const script = `<script>
(() => {
  let state = ${seed};
  window.__editorState = () => state;
  window.__copied = [];
  window.__sentApi = [];
  const bridgeHandlers = {
    'hookah:copy': msg => { window.__copied.push(msg.text); },
    'hookah:api': msg => {
      window.__sentApi.push(msg);
      fetch('/__bridge', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(msg),
      }).then(r => r.json()).then(reply => window.postMessage(reply, '*'));
    },
  };
  window.acquireVsCodeApi = () => ({
    getState: () => state,
    setState: next => { state = { ...next }; },
    postMessage: msg => bridgeHandlers[msg.type]?.(msg),
  });
})();
</script>`;
  return indexHtml
    .replace('<body>', `<body class="${bodyClass}">`)
    .replace('<script src="/app.js" defer></script>', `${script}\n  <script src="/app.js" defer></script>`);
}

const METHOD_NOT_ALLOWED = { ok: false, status: 405, body: { error: 'Method not allowed' } };

async function lookupRoute(routes, requests, method, path) {
  requests.push({ method, path });
  return await (routes.get(`${method} ${path}`) ?? METHOD_NOT_ALLOWED);
}

function sendStatic(res, kind, body, status = 200) {
  res.statusCode = status;
  res.setHeader('Content-Type', kind);
  res.end(body);
}

const serverSockets = new WeakMap();

function trackServerSockets(server) {
  let sockets = serverSockets.get(server);
  if (sockets) return sockets;
  sockets = new Set();
  serverSockets.set(server, sockets);
  server.on('connection', socket => {
    sockets.add(socket);
    socket.once('close', () => sockets.delete(socket));
  });
  return sockets;
}

function destroyTrackedSockets(server) {
  const sockets = serverSockets.get(server);
  if (!sockets) return;
  for (const socket of sockets) socket.destroy();
}

export async function closeServer(server, timeoutMs = 2000) {
  let timer = null;
  const closed = new Promise((resolve, reject) => {
    timer = setTimeout(() => {
      destroyTrackedSockets(server);
      reject(new Error('Timed out waiting for HTTP server close.'));
    }, timeoutMs);
    server.close(error => {
      clearTimeout(timer);
      if (error) reject(error);
      else resolve();
    });
  });
  const dropConnections = Promise.resolve()
    .then(() => server.closeAllConnections?.())
    .catch(error => {
      destroyTrackedSockets(server);
      throw error;
    });
  const results = await Promise.allSettled([closed, dropConnections]);
  const failures = results.filter(result => result.status === 'rejected').map(result => result.reason);
  const failure = combineErrors(failures, 'HTTP server close failed');
  if (failure !== null) throw failure;
}

function createLoadWaiter(browser, timeoutMs) {
  let settled = false;
  let resolveWait = null;
  let rejectWait = null;
  const markLoaded = () => {
    settled = true;
    resolveWait?.();
  };
  const wait = () => {
    if (settled) return Promise.resolve();
    return new Promise((resolve, reject) => {
      let done = false;
      let offDisconnect = () => {};
      const finish = (callback, value) => {
        if (done) return;
        done = true;
        clearTimeout(timer);
        const unsubscribe = offDisconnect;
        offDisconnect = () => {};
        unsubscribe();
        callback(value);
      };
      resolveWait = () => finish(resolve);
      rejectWait = error => finish(reject, error);
      const timer = setTimeout(
        () => rejectWait(new Error('Timed out waiting for Page.loadEventFired.')),
        timeoutMs,
      );
      const unsubscribe = browser.onDisconnect(reason => rejectWait(new Error(reason)));
      if (done) unsubscribe();
      else offDisconnect = unsubscribe;
    });
  };
  return { markLoaded, wait };
}

function describeObjectTag(reason) {
  try {
    return Object.prototype.toString.call(reason);
  } catch {
    return '[unprintable object]';
  }
}

function describeRejectionReason(reason) {
  if (reason === null) return 'null';
  if (reason === undefined) return 'undefined';
  if (typeof reason !== 'object' && typeof reason !== 'function') return String(reason);
  try {
    return String(reason);
  } catch {
    return describeObjectTag(reason);
  }
}

function normalizeHandlerError(reason) {
  if (isErrorObject(reason)) return reason;
  return new Error(`Fixture HTTP handler rejected with ${describeRejectionReason(reason)}`, { cause: reason });
}

function handleFixtureError(onServerError, res, error) {
  try {
    onServerError(normalizeHandlerError(error));
    if (!res.headersSent && !res.destroyed) {
      sendStatic(res, 'text/plain; charset=utf-8', 'Fixture handler failed', 500);
    } else if (!res.writableEnded && !res.destroyed) {
      res.destroy();
    }
  } catch (handlingError) {
    onServerError(normalizeHandlerError(handlingError));
    if (!res.destroyed) res.destroy();
  }
}

async function settleOperation(run) {
  return Promise.resolve().then(run).then(
    () => ({ rejected: false, reason: undefined }),
    reason => ({ rejected: true, reason }),
  );
}

async function teardownFixtureServer(server, waitActiveHandlers, serverErrors) {
  const teardownErrors = [];
  const closeResult = await settleOperation(() => closeServer(server));
  if (closeResult.rejected) teardownErrors.push(closeResult.reason);
  const waitResult = await settleOperation(() => waitActiveHandlers());
  if (waitResult.rejected) teardownErrors.push(waitResult.reason);
  teardownErrors.push(...serverErrors.splice(0));
  const failure = combineErrors(teardownErrors, 'Fixture server teardown failed');
  if (failure !== null) throw failure;
}

async function waitForHandlers(activeHandlers, timeoutMs = 2000) {
  if (activeHandlers.size === 0) return;
  let timer = null;
  const timeout = new Promise((_, reject) => {
    timer = setTimeout(
      () => reject(new Error('Timed out waiting for active fixture HTTP handlers to settle.')),
      timeoutMs,
    );
  });
  try {
    await Promise.race([Promise.allSettled([...activeHandlers]), timeout]);
  } finally {
    clearTimeout(timer);
  }
}

async function startFixtureServer({ routes, storage, requests, bodyClass, onEditorStatus, onAppJs, onServerError }) {
  const sendAppJs = (_req, res) => sendStatic(res, 'application/javascript; charset=utf-8', appJs, 200);
  const serveDefaultAppJs = (req, res, sendDefault) => sendDefault(req, res);
  const appJsRoute = onAppJs ?? serveDefaultAppJs;
  const handlers = new Map([
    ['GET /', (_req, res) => sendStatic(res, 'text/html; charset=utf-8', indexHtml, 200)],
    ['GET /editor', (_req, res) => sendStatic(res, 'text/html; charset=utf-8', editorPage(storage, bodyClass), 200)],
    ['GET /style.css', (_req, res) => sendStatic(res, 'text/css; charset=utf-8', styleCss, 200)],
    ['GET /app.js', (req, res) => appJsRoute(req, res, () => sendAppJs(req, res))],
    ['GET /favicon.ico', (_req, res) => sendStatic(res, 'image/x-icon', '', 204)],
    ['POST /__bridge', async (req, res) => {
      const msg = JSON.parse(await text(req));
      const reply = await lookupRoute(routes, requests, msg.method, msg.path);
      onEditorStatus(msg.method, msg.path, reply.status);
      sendStatic(res, 'application/json', JSON.stringify({
        type: 'hookah:api:response',
        id: msg.id,
        ok: reply.ok,
        status: reply.status,
        data: reply.body,
        body: reply.body,
        error: reply.body?.error ?? null,
      }));
    }],
  ]);
  const apiHandler = async (req, res) => {
    const reply = await lookupRoute(routes, requests, req.method, req.url ?? '/');
    sendStatic(res, 'application/json', JSON.stringify(reply.body), reply.status);
  };
  const activeHandlers = new Set();
  const server = createServer((req, res) => {
    const handler = handlers.get(`${req.method} ${req.url ?? '/'}`) ?? apiHandler;
    const run = async () => {
      try {
        await handler(req, res);
      } catch (error) {
        handleFixtureError(onServerError, res, error);
      }
    };
    const task = run();
    activeHandlers.add(task);
    void task.finally(() => { activeHandlers.delete(task); });
  });
  trackServerSockets(server);
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const { port } = server.address();
  return { server, port, waitActiveHandlers: timeoutMs => waitForHandlers(activeHandlers, timeoutMs) };
}

function formatConsoleArgs(args) {
  return (args ?? []).map(arg => arg.value ?? arg.description ?? arg.type).join(' ');
}

function createSessionMonitor(errors, allowedStatuses, onLoad) {
  const requestUrls = new Map();
  const cdpHandlers = {
    'Page.loadEventFired': () => { onLoad(); },
    'Runtime.exceptionThrown': params => {
      const detail = params.exceptionDetails;
      errors.push(detail?.exception?.description ?? detail?.text ?? 'Uncaught browser exception');
    },
    'Runtime.consoleAPICalled': params => {
      if (params.type === 'error' || params.type === 'warning') {
        errors.push(`console.${params.type}: ${formatConsoleArgs(params.args)}`);
      }
    },
    'Network.requestWillBeSent': params => {
      requestUrls.set(params.requestId, `${params.request.method} ${params.request.url}`);
    },
    'Network.loadingFailed': params => {
      if (params.canceled) return;
      const target = requestUrls.get(params.requestId) ?? params.requestId;
      errors.push(`network failure: ${target} (${params.errorText})`);
    },
    'Network.responseReceived': params => {
      const status = params.response?.status ?? 0;
      if (status >= 500 && !allowedStatuses.has(status)) {
        errors.push(`HTTP ${status}: ${params.response.url}`);
      }
    },
  };
  return (method, params) => cdpHandlers[method]?.(params);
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

export async function mountDashboard(t, {
  routes, storage = new Map(), editor = false, bodyClass = '', allowedHttpStatuses = [],
  loadTimeoutMs = 15_000, onServer, wrapSend, onAppJs,
} = {}) {
  const requests = [];
  const errors = [];
  const serverErrors = [];
  const allowedStatuses = new Set(allowedHttpStatuses);
  const rollbacks = [];
  let closed = false;

  const close = async () => {
    if (closed) return;
    closed = true;
    const cleanupErrors = await collectRollbacks(rollbacks);
    const diagnosticError = errors.length > 0
      ? new Error(`Unexpected browser errors:\n${errors.join('\n')}`)
      : null;
    const allErrors = diagnosticError ? [diagnosticError, ...cleanupErrors] : cleanupErrors;
    const failure = combineErrors(allErrors, 'Dashboard close failed');
    if (failure !== null) throw failure;
  };

  return withRollbacks(rollbacks, async () => {
    const browser = await getBrowser();
    const send = wrapSend ? wrapSend(browser.send.bind(browser)) : browser.send.bind(browser);
    rollbacks.push(() => browser.waitReclaimed());
    const { server, port, waitActiveHandlers } = await startFixtureServer({
      routes, storage, requests, bodyClass, onAppJs,
      onServerError: error => serverErrors.push(error),
      onEditorStatus: (method, path, status) => {
        if (status >= 500 && !allowedStatuses.has(status)) {
          errors.push(`editor HTTP ${status}: ${method} ${path}`);
        }
      },
    });
    rollbacks.push(() => teardownFixtureServer(server, waitActiveHandlers, serverErrors));
    onServer?.(server);

    const { browserContextId } = await send('Target.createBrowserContext', { disposeOnDetach: true });
    rollbacks.push(() => send('Target.disposeBrowserContext', { browserContextId }));

    if (!editor) {
      await send('Browser.grantPermissions', {
        permissions: ['clipboardReadWrite', 'clipboardSanitizedWrite'],
        origin: `http://127.0.0.1:${port}`,
        browserContextId,
      });
    }

    const { targetId } = await send('Target.createTarget', { url: 'about:blank', browserContextId });
    rollbacks.push(() => send('Target.closeTarget', { targetId }));

    const { sessionId } = await send('Target.attachToTarget', { targetId, flatten: true });
    const loadWaiter = createLoadWaiter(browser, loadTimeoutMs);
    browser.subscribe(sessionId, createSessionMonitor(errors, allowedStatuses, loadWaiter.markLoaded));
    rollbacks.push(() => browser.unsubscribe(sessionId));

    await send('Runtime.enable', {}, sessionId);
    await send('Page.enable', {}, sessionId);
    await send('Network.enable', {}, sessionId);

    if (!editor && storage.size > 0) {
      const entries = JSON.stringify([...storage.entries()]);
      await send('Page.addScriptToEvaluateOnNewDocument', {
        source: `if (location.origin !== 'null') { for (const [k, v] of ${entries}) localStorage.setItem(k, v); }`,
      }, sessionId);
    }

    await send('Page.navigate', { url: `http://127.0.0.1:${port}${editor ? '/editor' : '/'}` }, sessionId);
    await loadWaiter.wait();

    const helpers = createHelpers(browser, sessionId, editor);
    await helpers.waitFor("document.getElementById('name')?.textContent !== 'Dashboard' || document.getElementById('error')?.hidden === false");
    await helpers.settle();
    t.after(close);
    return { ...helpers, requests, errors, close };
  }, () => { closed = true; });
}
