import assert from 'node:assert/strict';
import { once } from 'node:events';
import { existsSync } from 'node:fs';
import { createServer } from 'node:http';
import { test } from 'node:test';
import {
  closeServer, disconnectSharedBrowser, drainReclaimedBrowsers, mountDashboard, setProfileRemovalHook,
} from '../browser.mjs';
import { collectRollbacks, combineErrors } from '../cdp.mjs';
import { makeOverview } from '../dashboard.mjs';
import './http.mjs';

export function captureRejection(promise) {
  return Promise.resolve(promise).then(() => null, error => error);
}

export function withTimeout(promise, ms, message) {
  let timer = null;
  const timeout = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error(message)), ms);
  });
  return Promise.race([promise, timeout]).finally(() => clearTimeout(timer));
}

export function deferred() {
  let resolve;
  const promise = new Promise(finish => { resolve = finish; });
  return { promise, resolve };
}

export function overviewRoutes() {
  return new Map([['GET /api/overview', { ok: true, status: 200, body: makeOverview() }]]);
}

export async function awaitMountSignal(mountPromise, signalPromise, timeoutMs) {
  const settled = mountPromise.then(
    app => ({ kind: 'mounted', app, error: null }),
    error => ({ kind: 'rejected', app: null, error }),
  );
  const raced = await withTimeout(
    Promise.race([signalPromise.then(() => ({ kind: 'signal' })), settled]),
    timeoutMs,
    'Timed out waiting for pre-load signal',
  ).then(
    outcome => ({ ok: true, outcome, error: null }),
    error => ({ ok: false, outcome: null, error }),
  );
  if (!raced.ok) {
    const cleanupError = await captureRejection(disconnectSharedBrowser());
    const settledOutcome = await withTimeout(settled, 5000, 'mountDashboard hung during timeout cleanup')
      .catch(error => ({ kind: 'rejected', app: null, error }));
    const closeError = settledOutcome.app ? await captureRejection(settledOutcome.app.close()) : null;
    throw combineErrors(
      [raced.error, cleanupError, settledOutcome.error, closeError].filter(Boolean),
      'Pre-load signal wait failed',
    );
  }
  if (raced.outcome.kind === 'mounted') {
    await raced.outcome.app.close();
    throw new Error('mountDashboard resolved before pre-load signal arrived');
  }
  if (raced.outcome.kind === 'rejected') throw raced.outcome.error;
  return { settled };
}

async function withRealCleanups(cleanups, work) {
  const outcome = await Promise.resolve().then(work).then(
    value => ({ ok: true, value, error: null }),
    error => ({ ok: false, value: undefined, error }),
  );
  const cleanupErrors = await collectRollbacks(cleanups);
  const combined = combineErrors(
    outcome.ok ? cleanupErrors : [outcome.error, ...cleanupErrors],
    'Setup test cleanup failed',
  );
  if (combined !== null) throw combined;
  return outcome.value;
}

test('pre-load DevTools disconnect rejects mount, closes the fixture server, and allows clean remount', async t => {
  const routes = overviewRoutes();
  const appJsReached = deferred();
  let server = null;

  const mounting = mountDashboard(t, {
    routes,
    onServer: created => { server = created; },
    onAppJs: () => { appJsReached.resolve(); },
  });
  const { settled: mountSettled } = await awaitMountSignal(mounting, appJsReached.promise, 5000);
  const origin = `http://127.0.0.1:${server.address().port}`;
  await disconnectSharedBrowser();
  const mountOutcome = await withTimeout(mountSettled, 5000, 'mountDashboard hung after pre-load disconnect');
  const mountError = mountOutcome.error;
  const listeningAfterDisconnect = server.listening;
  const staleFetchError = await captureRejection(fetch(origin + '/api/overview'));
  const recovered = await mountDashboard(t, { routes });
  const recoveredName = await recovered.text('#name');
  const recoveredCloseError = await captureRejection(recovered.close());

  assert.ok(mountError instanceof AggregateError);
  assert.equal(mountError.errors.length, 3);
  assert.match(mountError.errors[0].message, /Chrome DevTools WebSocket (?:closed|errored)\./);
  assert.match(mountError.errors[1].message, /CDP WebSocket closed before Target\.closeTarget/);
  assert.match(mountError.errors[2].message, /CDP WebSocket closed before Target\.disposeBrowserContext/);
  assert.equal(listeningAfterDisconnect, false);
  assert.ok(staleFetchError instanceof Error);
  assert.equal(recoveredName, 'repo');
  assert.equal(recoveredCloseError, null);
});

test('awaitMountSignal timeout preserves disconnect, CDP cleanup, and profile removal failures in order', async t => {
  const routes = overviewRoutes();
  const appJsReached = deferred();
  const neverArrives = deferred();
  let server = null;
  const restoreHook = setProfileRemovalHook(() => {
    throw new Error('lost-profile-error');
  });

  let waitError;
  let listeningAfterTimeout;
  try {
    const mounting = mountDashboard(t, {
      routes, onServer: created => { server = created; }, onAppJs: () => { appJsReached.resolve(); },
    });
    await withTimeout(Promise.race([appJsReached.promise.then(() => 'ready'), mounting]), 5000, 'pre-load /app.js did not arrive');
    waitError = await captureRejection(awaitMountSignal(mounting, neverArrives.promise, 50));
    listeningAfterTimeout = server.listening;
  } finally {
    restoreHook();
  }
  const recovered = await mountDashboard(t, { routes });
  const recoveredName = await recovered.text('#name');
  const recoveredCloseError = await captureRejection(recovered.close());

  assert.ok(waitError instanceof AggregateError);
  assert.equal(waitError.errors.length, 5);
  assert.match(waitError.errors[0].message, /Timed out waiting for pre-load signal/);
  assert.match(waitError.errors[1].message, /Chrome DevTools WebSocket (?:closed|errored)\./);
  assert.match(waitError.errors[2].message, /CDP WebSocket closed before Target\.closeTarget/);
  assert.match(waitError.errors[3].message, /CDP WebSocket closed before Target\.disposeBrowserContext/);
  assert.match(waitError.errors[4].message, /lost-profile-error/);
  assert.equal(listeningAfterTimeout, false);
  assert.equal(recoveredName, 'repo');
  assert.equal(recoveredCloseError, null);
});

test('disconnect between Page.navigate response and load listener registration rejects with disconnect error, not ReferenceError', async t => {
  const routes = overviewRoutes();
  let server = null;
  const passThrough = (send, method, params, sessionId) => send(method, params, sessionId);
  const handlers = new Map([
    ['Page.navigate', async (send, _method, params, sessionId) => {
      const result = await send('Page.navigate', params, sessionId);
      await disconnectSharedBrowser();
      return result;
    }],
  ]);

  const mountError = await captureRejection(withTimeout(
    mountDashboard(t, {
      routes,
      onServer: created => { server = created; },
      onAppJs: () => {},
      wrapSend: send => (method, params, sessionId) =>
        (handlers.get(method) ?? passThrough)(send, method, params, sessionId),
    }),
    5000,
    'mountDashboard hung after disconnect during Page.navigate',
  ));
  const listeningAfterDisconnect = server.listening;
  const recovered = await mountDashboard(t, { routes });
  const recoveredName = await recovered.text('#name');
  const recoveredCloseError = await captureRejection(recovered.close());

  assert.ok(mountError instanceof AggregateError);
  assert.equal(mountError.errors.length, 3);
  assert.equal(mountError.errors[0] instanceof ReferenceError, false);
  assert.match(mountError.errors[0].message, /Chrome DevTools WebSocket (?:closed|errored)\./);
  assert.match(mountError.errors[1].message, /CDP WebSocket closed before Target\.closeTarget/);
  assert.match(mountError.errors[2].message, /CDP WebSocket closed before Target\.disposeBrowserContext/);
  assert.equal(listeningAfterDisconnect, false);
  assert.equal(recoveredName, 'repo');
  assert.equal(recoveredCloseError, null);
});

test('pre-load bounded deadline rejects mount and closes the fixture server when Page.loadEventFired never arrives', async t => {
  const routes = overviewRoutes();
  let server = null;

  const mountError = await captureRejection(withTimeout(
    mountDashboard(t, {
      routes,
      loadTimeoutMs: 120,
      onServer: created => { server = created; },
      onAppJs: () => {},
    }),
    5000,
    'mountDashboard hung past loadTimeoutMs',
  ));
  const listeningAfterTimeout = server.listening;

  assert.ok(mountError instanceof Error);
  assert.match(mountError.message, /Timed out waiting for Page\.loadEventFired/);
  assert.equal(listeningAfterTimeout, false);
});

test('throwing onServer observer rejects mount and closes the fixture server', async t => {
  const routes = overviewRoutes();
  let server = null;
  let origin = null;

  const mountError = await captureRejection(withTimeout(
    mountDashboard(t, {
      routes,
      onServer: created => {
        server = created;
        origin = `http://127.0.0.1:${created.address().port}`;
        throw new Error('onServer threw');
      },
    }),
    5000,
    'mountDashboard hung after throwing onServer',
  ));
  const listeningAfterThrow = server.listening;
  const staleFetchError = await captureRejection(fetch(origin + '/api/overview'));

  assert.ok(mountError instanceof Error);
  assert.match(mountError.message, /onServer threw/);
  assert.equal(listeningAfterThrow, false);
  assert.ok(staleFetchError instanceof Error);
});

test('dashboard close preserves a failing server.close callback error alongside browser diagnostics', async t => {
  const routes = overviewRoutes();
  let server = null;
  const app = await mountDashboard(t, { routes, onServer: created => { server = created; } });
  await app.evalJs("console.warn('close-diagnostic')");
  await app.settle();
  const realClose = server.close.bind(server);
  server.close = callback => realClose(() => callback(new Error('server-close-failed')));

  const closeError = await captureRejection(app.close());
  const listeningAfterClose = server.listening;

  assert.ok(closeError instanceof AggregateError);
  assert.equal(closeError.errors.length, 2);
  assert.match(closeError.errors[0].message, /close-diagnostic/);
  assert.match(closeError.errors[1].message, /server-close-failed/);
  assert.equal(listeningAfterClose, false);
});

test('closeServer still closes the HTTP server when closeAllConnections throws and combines dual failures', async () => {
  const single = createServer((_req, res) => res.end('ok'));
  single.listen(0, '127.0.0.1');
  await once(single, 'listening');
  let singleCloseCalled = false;
  const singleRealClose = single.close.bind(single);
  single.close = callback => { singleCloseCalled = true; return singleRealClose(callback); };
  single.closeAllConnections = () => { throw new Error('drop-connections-failed'); };

  const both = createServer((_req, res) => res.end('ok'));
  both.listen(0, '127.0.0.1');
  await once(both, 'listening');
  const bothRealClose = both.close.bind(both);
  both.close = callback => bothRealClose(() => callback(new Error('server-close-cb-failed')));
  both.closeAllConnections = () => { throw new Error('drop-both-failed'); };

  const singleError = await captureRejection(closeServer(single));
  const singleListening = single.listening;
  const bothError = await captureRejection(closeServer(both));
  const bothListening = both.listening;

  assert.equal(singleCloseCalled, true);
  assert.equal(singleListening, false);
  assert.ok(singleError instanceof Error);
  assert.match(singleError.message, /drop-connections-failed/);
  assert.equal(bothListening, false);
  assert.ok(bothError instanceof AggregateError);
  assert.equal(bothError.errors.length, 2);
  assert.match(bothError.errors[0].message, /server-close-cb-failed/);
  assert.match(bothError.errors[1].message, /drop-both-failed/);
});

test('dashboard close destroys held client sockets when closeAllConnections throws and preserves ordered close errors', async t => {
  const routes = overviewRoutes();
  const clientHeld = deferred();
  const appJsByProbe = new Map([
    ['held', () => { clientHeld.resolve(); }],
  ]);
  const defaultAppJs = (_req, _res, sendDefault) => sendDefault();
  let server = null;
  const app = await mountDashboard(t, {
    routes,
    onServer: created => { server = created; },
    onAppJs: (req, res, sendDefault) => (appJsByProbe.get(req.headers['x-probe']) ?? defaultAppJs)(req, res, sendDefault),
  });
  const origin = `http://127.0.0.1:${server.address().port}`;
  const unrelatedResponse = await fetch(origin + '/app.js', { headers: { 'x-probe': 'unrelated' } });
  const unrelatedBody = await unrelatedResponse.text();
  const clientFailure = captureRejection(fetch(origin + '/app.js', { headers: { 'x-probe': 'held' } }));
  await withTimeout(clientHeld.promise, 5000, 'held client /app.js request did not arrive');
  const realClose = server.close.bind(server);
  server.close = callback => realClose(() => callback(new Error('callback failed')));
  server.closeAllConnections = () => { throw new Error('drop failed'); };

  const closeError = await captureRejection(withTimeout(app.close(), 5000, 'app.close hung with active client'));
  const clientError = await withTimeout(clientFailure, 5000, 'held client socket did not close');
  const listeningAfterClose = server.listening;

  assert.equal(unrelatedResponse.status, 200);
  assert.ok(unrelatedBody.length > 0);
  assert.ok(closeError instanceof AggregateError);
  assert.equal(closeError.errors.length, 2);
  assert.match(closeError.errors[0].message, /callback failed/);
  assert.match(closeError.errors[1].message, /drop failed/);
  assert.ok(clientError instanceof Error);
  assert.equal(listeningAfterClose, false);
});

test('fixture HTTP handler errors respond 500 without unhandledRejection and surface at close', async t => {
  const routes = overviewRoutes();
  const unhandled = [];
  const onUnhandled = reason => unhandled.push(reason);
  const appJsByProbe = new Map([['explode', async () => { await Promise.resolve(); throw new Error('probe-handler-exploded'); }]]);
  const defaultAppJs = (_req, _res, sendDefault) => sendDefault();
  let server = null;
  process.on('unhandledRejection', onUnhandled);

  let responseStatus;
  let closeError;
  let unhandledAfterClose;
  try {
    const app = await mountDashboard(t, {
      routes, onServer: created => { server = created; },
      onAppJs: (req, res, sendDefault) => (appJsByProbe.get(req.headers['x-probe']) ?? defaultAppJs)(req, res, sendDefault),
    });
    const response = await fetch(`http://127.0.0.1:${server.address().port}/app.js`, { headers: { 'x-probe': 'explode' }, signal: AbortSignal.timeout(1500) });
    responseStatus = response.status;
    closeError = await captureRejection(app.close());
    unhandledAfterClose = [...unhandled];
  } finally {
    process.off('unhandledRejection', onUnhandled);
  }

  assert.equal(responseStatus, 500);
  assert.deepEqual(unhandledAfterClose, []);
  assert.ok(closeError instanceof Error);
  assert.match(closeError.message, /probe-handler-exploded/);
});

test('delayed close after disconnect observes profile removal errors with zero unhandledRejection and single reporting', async t => {
  const routes = overviewRoutes();
  const unhandled = [];
  const onUnhandled = reason => unhandled.push(reason);
  const profileHookEntered = deferred();
  let removedDir = null;
  process.on('unhandledRejection', onUnhandled);
  const restoreHook = setProfileRemovalHook(dir => {
    removedDir = dir;
    profileHookEntered.resolve();
    throw new Error('profile-remove-failed');
  });

  let unhandledBeforeClose;
  let closeError;
  let teardownError;
  let profileStillExists;
  let unhandledAfterClose;
  try {
    const app = await mountDashboard(t, { routes });
    await app.evalJs("console.warn('delayed-reclaim-diagnostic')");
    await app.settle();

    await disconnectSharedBrowser();
    await withTimeout(profileHookEntered.promise, 5000, 'profile removal hook did not run');
    await new Promise(resolve => setTimeout(resolve, 100));
    unhandledBeforeClose = [...unhandled];
    closeError = await captureRejection(withTimeout(app.close(), 5000, 'app.close timed out'));
    teardownError = await captureRejection(drainReclaimedBrowsers());
    profileStillExists = existsSync(removedDir);
    unhandledAfterClose = [...unhandled];
  } finally {
    restoreHook();
    process.off('unhandledRejection', onUnhandled);
  }

  assert.deepEqual(unhandledBeforeClose, []);
  assert.deepEqual(unhandledAfterClose, []);
  assert.equal(profileStillExists, false);
  assert.ok(closeError instanceof AggregateError);
  assert.equal(closeError.errors.length, 4);
  assert.match(closeError.errors[0].message, /delayed-reclaim-diagnostic/);
  assert.match(closeError.errors[1].message, /CDP WebSocket closed before Target\.closeTarget/);
  assert.match(closeError.errors[2].message, /CDP WebSocket closed before Target\.disposeBrowserContext/);
  assert.match(closeError.errors[3].message, /profile-remove-failed/);
  assert.equal(teardownError, null);
});

test('setup failure with failing CDP rollbacks preserves all three errors in order and closes the HTTP server', async t => {
  const routes = overviewRoutes();
  const rewrites = new Map([
    ['Target.attachToTarget', 'Hookah.missingAttach'],
    ['Target.closeTarget', 'Hookah.missingCloseTarget'],
    ['Target.disposeBrowserContext', 'Hookah.missingDisposeContext'],
  ]);
  const realCleanups = [];
  const recordResource = new Map([
    ['Target.createBrowserContext', (send, { browserContextId }) => {
      realCleanups.push(() => send('Target.disposeBrowserContext', { browserContextId }));
    }],
    ['Target.createTarget', (send, { targetId }) => {
      realCleanups.push(() => send('Target.closeTarget', { targetId }));
    }],
  ]);
  let server = null;

  const { setupError, listeningAfterFailure } = await withRealCleanups(realCleanups, async () => {
    const error = await captureRejection(mountDashboard(t, {
      routes,
      onServer: created => { server = created; },
      wrapSend: send => async (method, params, sessionId) => {
        const result = await send(rewrites.get(method) ?? method, params, sessionId);
        recordResource.get(method)?.(send, result);
        return result;
      },
    }));
    return { setupError: error, listeningAfterFailure: server.listening };
  });

  assert.ok(setupError instanceof AggregateError);
  assert.equal(setupError.errors.length, 3);
  assert.match(setupError.errors[0].message, /Hookah\.missingAttach.*-32601/);
  assert.match(setupError.errors[1].message, /Hookah\.missingCloseTarget.*-32601/);
  assert.match(setupError.errors[2].message, /Hookah\.missingDisposeContext.*-32601/);
  assert.equal(listeningAfterFailure, false);
});
