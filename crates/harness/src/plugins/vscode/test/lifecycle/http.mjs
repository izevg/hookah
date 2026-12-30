import assert from 'node:assert/strict';
import { test } from 'node:test';
import { mountDashboard, setProfileRemovalHook } from '../browser.mjs';
import { awaitMountSignal, captureRejection, deferred, overviewRoutes, withTimeout } from './chrome.mjs';

const defaultAppJs = (_req, _res, sendDefault) => sendDefault();

function routeByProbe(appJsByProbe) {
  return (req, res, sendDefault) => (appJsByProbe.get(req.headers['x-probe']) ?? defaultAppJs)(req, res, sendDefault);
}

async function runProbeRejection(t, probeName, handler) {
  const routes = overviewRoutes();
  const unhandled = [];
  const onUnhandled = reason => unhandled.push(reason);
  let server = null;
  process.on('unhandledRejection', onUnhandled);

  try {
    const app = await mountDashboard(t, {
      routes,
      onServer: created => { server = created; },
      onAppJs: routeByProbe(new Map([[probeName, handler]])),
    });
    const response = await fetch(`http://127.0.0.1:${server.address().port}/app.js`, {
      headers: { 'x-probe': probeName },
      signal: AbortSignal.timeout(1500),
    });
    const closeError = await captureRejection(app.close());
    return { status: response.status, closeError, unhandled: [...unhandled] };
  } finally {
    process.off('unhandledRejection', onUnhandled);
  }
}

test('fixture HTTP handler failing after partial write destroys response without ERR_HTTP_HEADERS_SENT and surfaces error at close', async t => {
  const routes = overviewRoutes();
  const unhandled = [];
  const onUnhandled = reason => unhandled.push(reason);
  const appJsByProbe = new Map([
    ['partial', async (_req, res) => {
      res.write('partial');
      await Promise.resolve();
      throw new Error('partial-handler-exploded');
    }],
  ]);
  let server = null;
  process.on('unhandledRejection', onUnhandled);

  let fetchError;
  let closeError;
  let unhandledAfterClose;
  try {
    const app = await mountDashboard(t, {
      routes,
      onServer: created => { server = created; },
      onAppJs: routeByProbe(appJsByProbe),
    });
    fetchError = await captureRejection(
      fetch(`http://127.0.0.1:${server.address().port}/app.js`, {
        headers: { 'x-probe': 'partial' },
        signal: AbortSignal.timeout(1500),
      }).then(response => response.text()),
    );
    closeError = await captureRejection(app.close());
    unhandledAfterClose = [...unhandled];
  } finally {
    process.off('unhandledRejection', onUnhandled);
  }

  assert.ok(fetchError instanceof Error);
  assert.notEqual(fetchError.name, 'TimeoutError');
  assert.deepEqual(unhandledAfterClose, []);
  assert.ok(closeError instanceof Error);
  assert.match(closeError.message, /partial-handler-exploded/);
});

test('dashboard close waits for active async HTTP handlers and surfaces late rejection after client disconnect', async t => {
  const routes = overviewRoutes();
  const handlerEntered = deferred();
  const releaseHandler = deferred();
  const appJsByProbe = new Map([
    ['late', async () => {
      handlerEntered.resolve();
      await releaseHandler.promise;
      throw new Error('late-handler');
    }],
  ]);
  let server = null;
  const app = await mountDashboard(t, {
    routes,
    onServer: created => { server = created; },
    onAppJs: routeByProbe(appJsByProbe),
  });
  const origin = `http://127.0.0.1:${server.address().port}`;

  const clientFailure = captureRejection(fetch(origin + '/app.js', { headers: { 'x-probe': 'late' } }));
  await withTimeout(handlerEntered.promise, 5000, 'late handler did not enter');
  const closing = captureRejection(withTimeout(app.close(), 5000, 'app.close hung waiting for late handler'));
  const clientError = await withTimeout(clientFailure, 5000, 'late client did not disconnect');
  releaseHandler.resolve();
  const closeError = await closing;

  assert.ok(clientError instanceof Error);
  assert.ok(closeError instanceof Error);
  assert.match(closeError.message, /late-handler/);
});

test('awaitMountSignal timeout preserves an empty AggregateError from profile removal with its message', async t => {
  const routes = overviewRoutes();
  const appJsReached = deferred();
  const neverArrives = deferred();
  const restoreHook = setProfileRemovalHook(() => {
    throw new AggregateError([], 'empty-profile-aggregate');
  });

  let waitError;
  try {
    const mounting = mountDashboard(t, {
      routes,
      onAppJs: () => { appJsReached.resolve(); },
    });
    await withTimeout(
      Promise.race([appJsReached.promise.then(() => 'ready'), mounting]),
      5000,
      'pre-load /app.js did not arrive',
    );
    waitError = await captureRejection(awaitMountSignal(mounting, neverArrives.promise, 50));
  } finally {
    restoreHook();
  }

  assert.ok(waitError instanceof AggregateError);
  assert.equal(waitError.errors.length, 5);
  assert.ok(waitError.errors[4] instanceof AggregateError);
  assert.equal(waitError.errors[4].errors.length, 0);
  assert.equal(waitError.errors[4].message, 'empty-profile-aggregate');
});

test('fixture HTTP handler empty AggregateError is preserved with its message at close', async t => {
  const routes = overviewRoutes();
  const appJsByProbe = new Map([
    ['empty-aggregate', async () => {
      await Promise.resolve();
      throw new AggregateError([], 'empty-handler-aggregate');
    }],
  ]);
  let server = null;
  const app = await mountDashboard(t, {
    routes,
    onServer: created => { server = created; },
    onAppJs: routeByProbe(appJsByProbe),
  });

  const response = await fetch(`http://127.0.0.1:${server.address().port}/app.js`, {
    headers: { 'x-probe': 'empty-aggregate' },
    signal: AbortSignal.timeout(1500),
  });
  const closeError = await captureRejection(app.close());

  assert.equal(response.status, 500);
  assert.ok(closeError instanceof AggregateError);
  assert.equal(closeError.errors.length, 0);
  assert.equal(closeError.message, 'empty-handler-aggregate');
});

test('fixture HTTP handler rejecting with undefined returns 500 without unhandled rejection and surfaces normalized Error at close', async t => {
  const { status, closeError, unhandled } = await runProbeRejection(t, 'reject-undefined', () => Promise.reject());

  assert.equal(status, 500);
  assert.deepEqual(unhandled, []);
  assert.ok(closeError instanceof Error);
  assert.equal(closeError.cause, undefined);
  assert.match(closeError.message, /Fixture HTTP handler rejected with undefined/);
});

test('fixture HTTP handler throwing empty string returns 500 without unhandled rejection and surfaces normalized Error at close', async t => {
  const { status, closeError, unhandled } = await runProbeRejection(t, 'throw-empty', async () => {
    await Promise.resolve();
    throw '';
  });

  assert.equal(status, 500);
  assert.deepEqual(unhandled, []);
  assert.ok(closeError instanceof Error);
  assert.equal(closeError.cause, '');
  assert.match(closeError.message, /Fixture HTTP handler rejected with /);
});

test('fixture HTTP handler rejecting with null-prototype object returns 500 without unhandled rejection and surfaces normalized Error at close', async t => {
  const reason = Object.create(null);
  const { status, closeError, unhandled } = await runProbeRejection(t, 'reject-null-proto', () => Promise.reject(reason));

  assert.equal(status, 500);
  assert.deepEqual(unhandled, []);
  assert.ok(closeError instanceof Error);
  assert.equal(closeError.cause, reason);
  assert.match(closeError.message, /Fixture HTTP handler rejected with /);
});

test('fixture HTTP handler rejecting with a revoked proxy returns 500 without unhandled rejection and surfaces normalized Error at close', async t => {
  const pair = Proxy.revocable({}, {});
  pair.revoke();
  const { status, closeError, unhandled } = await runProbeRejection(t, 'reject-revoked-proxy', () => Promise.reject(pair.proxy));

  assert.equal(status, 500);
  assert.deepEqual(unhandled, []);
  assert.ok(closeError instanceof Error);
  assert.equal(Object.is(closeError.cause, pair.proxy), true);
  assert.match(closeError.message, /Fixture HTTP handler rejected with /);
});

test('fixture HTTP handler rejecting with AggregateError containing null returns 500 and preserves the AggregateError at close', async t => {
  const { status, closeError, unhandled } = await runProbeRejection(
    t,
    'reject-aggregate-null',
    () => Promise.reject(new AggregateError([null], 'original handler failure')),
  );

  assert.equal(status, 500);
  assert.deepEqual(unhandled, []);
  assert.ok(closeError instanceof AggregateError);
  assert.equal(closeError.message, 'original handler failure');
  assert.equal(closeError.errors.length, 1);
  assert.equal(closeError.errors[0], null);
});

test('fixture HTTP handler rejecting with AggregateError containing undefined returns 500 and preserves the AggregateError at close', async t => {
  const { status, closeError, unhandled } = await runProbeRejection(
    t,
    'reject-aggregate-undefined',
    () => Promise.reject(new AggregateError([undefined], 'original handler failure')),
  );

  assert.equal(status, 500);
  assert.deepEqual(unhandled, []);
  assert.ok(closeError instanceof AggregateError);
  assert.equal(closeError.message, 'original handler failure');
  assert.equal(closeError.errors.length, 1);
  assert.equal(closeError.errors[0], undefined);
});

test('fixture HTTP handler rejecting with sparse AggregateError returns 500 and preserves the AggregateError at close', async t => {
  const sparse = new AggregateError([null], 'sparse');
  delete sparse.errors[0];
  const { status, closeError, unhandled } = await runProbeRejection(
    t,
    'reject-aggregate-sparse',
    () => Promise.reject(sparse),
  );

  assert.equal(status, 500);
  assert.deepEqual(unhandled, []);
  assert.equal(closeError, sparse);
});

test('fixture HTTP handler rejecting with AggregateError whose errors getter throws returns 500 and preserves the AggregateError at close', async t => {
  const inaccessible = new AggregateError([null], 'inaccessible');
  Object.defineProperty(inaccessible, 'errors', {
    get() { throw new Error('unreadable members'); },
  });
  const { status, closeError, unhandled } = await runProbeRejection(
    t,
    'reject-aggregate-throwing-errors',
    () => Promise.reject(inaccessible),
  );

  assert.equal(status, 500);
  assert.deepEqual(unhandled, []);
  assert.equal(closeError, inaccessible);
});

test('dashboard close normalizes raw null thrown by closeAllConnections and still stops the server', async t => {
  const routes = overviewRoutes();
  const unhandled = [];
  const onUnhandled = reason => unhandled.push(reason);
  let server = null;
  process.on('unhandledRejection', onUnhandled);

  let result;
  let listeningAfterClose;
  let unhandledAfterClose;
  try {
    const app = await mountDashboard(t, {
      routes,
      onServer: created => { server = created; },
    });
    const drop = server.closeAllConnections.bind(server);
    server.closeAllConnections = () => {
      drop();
      throw null;
    };
    result = await app.close().then(
      () => ({ fulfilled: true }),
      error => ({ fulfilled: false, error }),
    );
    listeningAfterClose = server.listening;
    await new Promise(resolve => setImmediate(resolve));
    unhandledAfterClose = [...unhandled];
  } finally {
    process.off('unhandledRejection', onUnhandled);
  }

  assert.equal(listeningAfterClose, false);
  assert.equal(result.fulfilled, false);
  assert.ok(result.error instanceof Error);
  assert.equal(result.error.cause, null);
  assert.deepEqual(unhandledAfterClose, []);
});

test('dashboard close rejects with handler timeout when an active HTTP handler stays pending past the real deadline', async t => {
  const routes = overviewRoutes();
  const unhandled = [];
  const onUnhandled = reason => unhandled.push(reason);
  const handlerEntered = deferred();
  const releaseHandler = deferred();
  const appJsByProbe = new Map([
    ['stuck', async () => {
      handlerEntered.resolve();
      await releaseHandler.promise;
    }],
  ]);
  let server = null;
  process.on('unhandledRejection', onUnhandled);

  let clientError;
  let closeError;
  let closeElapsedMs;
  let unhandledAfterClose;
  try {
    const app = await mountDashboard(t, {
      routes,
      onServer: created => { server = created; },
      onAppJs: routeByProbe(appJsByProbe),
    });
    const origin = `http://127.0.0.1:${server.address().port}`;
    const clientFailure = captureRejection(fetch(origin + '/app.js', { headers: { 'x-probe': 'stuck' } }));
    await withTimeout(handlerEntered.promise, 5000, 'stuck handler did not enter');
    const closeStartedAt = performance.now();
    const closing = captureRejection(
      withTimeout(app.close(), 5000, 'app.close exceeded independent outer deadline'),
    );
    clientError = await withTimeout(clientFailure, 5000, 'stuck client did not disconnect');
    closeError = await closing;
    closeElapsedMs = performance.now() - closeStartedAt;
    unhandledAfterClose = [...unhandled];
  } finally {
    releaseHandler.resolve();
    process.off('unhandledRejection', onUnhandled);
  }

  assert.ok(clientError instanceof Error);
  assert.deepEqual(unhandledAfterClose, []);
  assert.ok(closeError instanceof Error);
  assert.match(closeError.message, /Timed out waiting for active fixture HTTP handlers to settle\./);
  assert.ok(
    closeElapsedMs >= 1800,
    `expected close deadline to wait near 2000ms, got ${closeElapsedMs.toFixed(1)}ms`,
  );
});
