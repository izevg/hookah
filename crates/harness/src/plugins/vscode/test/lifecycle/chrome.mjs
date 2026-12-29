import assert from 'node:assert/strict';
import { once } from 'node:events';
import { existsSync } from 'node:fs';
import { createServer } from 'node:http';
import { test } from 'node:test';
import {
  closeServer, disconnectSharedBrowser, drainReclaimedBrowsers, mountDashboard, setProfileRemovalHook,
} from '../browser.mjs';
import { makeOverview } from '../dashboard.mjs';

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

function deferred() {
  let resolve;
  const promise = new Promise(finish => { resolve = finish; });
  return { promise, resolve };
}

function overviewRoutes() {
  return new Map([['GET /api/overview', { ok: true, status: 200, body: makeOverview() }]]);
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
  await appJsReached.promise;
  const origin = `http://127.0.0.1:${server.address().port}`;
  await disconnectSharedBrowser();
  const mountError = await captureRejection(withTimeout(mounting, 5000, 'mountDashboard hung after pre-load disconnect'));
  const listeningAfterDisconnect = server.listening;
  const staleFetchError = await captureRejection(fetch(origin + '/api/overview'));
  const recovered = await mountDashboard(t, { routes });
  const recoveredName = await recovered.text('#name');
  const recoveredCloseError = await captureRejection(recovered.close());

  assert.ok(mountError instanceof AggregateError);
  assert.match(mountError.errors[0].message, /Chrome DevTools WebSocket (?:closed|errored)\./);
  assert.equal(listeningAfterDisconnect, false);
  assert.ok(staleFetchError instanceof Error);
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
  let server = null;
  let realSend = null;
  let createdContextId = null;
  let createdTargetId = null;

  let setupError;
  let listeningAfterFailure;
  try {
    setupError = await captureRejection(mountDashboard(t, {
      routes,
      onServer: created => { server = created; },
      wrapSend: send => {
        realSend = send;
        return async (method, params, sessionId) => {
          const rewritten = rewrites.get(method) ?? method;
          const result = await send(rewritten, params, sessionId);
          if (method === 'Target.createBrowserContext') createdContextId = result.browserContextId;
          if (method === 'Target.createTarget') createdTargetId = result.targetId;
          return result;
        };
      },
    }));
    listeningAfterFailure = server.listening;
  } finally {
    if (realSend && createdTargetId) await captureRejection(realSend('Target.closeTarget', { targetId: createdTargetId }));
    if (realSend && createdContextId) {
      await captureRejection(realSend('Target.disposeBrowserContext', { browserContextId: createdContextId }));
    }
  }

  assert.ok(setupError instanceof AggregateError);
  assert.equal(setupError.errors.length, 3);
  assert.match(setupError.errors[0].message, /Hookah\.missingAttach.*-32601/);
  assert.match(setupError.errors[1].message, /Hookah\.missingCloseTarget.*-32601/);
  assert.match(setupError.errors[2].message, /Hookah\.missingDisposeContext.*-32601/);
  assert.equal(listeningAfterFailure, false);
});
