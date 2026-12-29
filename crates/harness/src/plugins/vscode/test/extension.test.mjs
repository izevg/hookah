import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { EventEmitter, once } from 'node:events';
import { createServer } from 'node:http';
import { text } from 'node:stream/consumers';
import { test } from 'node:test';
import { runInNewContext } from 'node:vm';
import extension from '../extension/extension.js';
import { closeServer, disconnectSharedBrowser, mountDashboard } from './browser.mjs';
import { makeOverview } from './dashboard.mjs';
import { captureRejection, withTimeout } from './lifecycle/chrome.mjs';

const { bridgeApi, isApiRequest, parsePort, renderDashboard, statusText } = extension;
const asset = name => readFileSync(
  new URL('../../../../../cli/src/ui/assets/' + name, import.meta.url), 'utf8'
);
const appSource = ['branch/picker.js', 'branch/metrics.js', 'slop/evidence.js', 'branch.js', 'app.js'].map(asset).join('\n');
const extensionSource = readFileSync(new URL('../extension/extension.js', import.meta.url), 'utf8');
const branchPath = '/api/slop/branch?worktree=C%3A%5Cproject+name&base=release%2F0.9.0&include_uncommitted=true';

for (const [label, line, expected] of [
  ['accepts a complete loopback startup announcement with a standard port', 'hookah ui: http://127.0.0.1:43117', 43117],
  ['accepts a loopback startup announcement terminated by CR', 'hookah ui: http://127.0.0.1:9\r', 9],
  ['rejects a localhost hostname announcement', 'hookah ui: http://localhost:43117', null],
  ['rejects port zero', 'hookah ui: http://127.0.0.1:0', null],
  ['rejects an out-of-range port', 'hookah ui: http://127.0.0.1:65536', null],
  ['rejects a trailing slash after the port', 'hookah ui: http://127.0.0.1:9/', null],
  ['rejects leading text before the announcement', 'prefix hookah ui: http://127.0.0.1:9', null],
]) {
  test(`parsePort ${label}`, () => {
    const actual = parsePort(line);

    assert.equal(actual, expected);
  });
}

for (const [method, path, expected] of [
  ['GET', '/api/overview?worktree=C%3A%5Cproject+name', true],
  ['GET', branchPath, true],
  ['GET', '/api/slop/refs?worktree=../sibling', true],
  ['POST', '/api/check', true],
  ['GET', '/', false],
  ['GET', '/api/', false],
  ['GET', '/api', false],
  ['GET', '/apiish/x', false],
  ['GET', '//127.0.0.1/api/check', false],
  ['GET', 'http://127.0.0.1/api/check', false],
  ['GET', '/api/../style.css', false],
  ['GET', '/api/%2e%2e/x', false],
  ['GET', '/api/overview?x=1\n', false],
  ['GET', '/api/overview#fragment', false],
  ['GET', '/api/overview?worktree=a\\b', false],
  ['get', '/api/check', false],
  ['HEAD', '/api/check', false],
  ['PUT', '/api/check', false],
  ['CONNECT', '/api/check', false],
]) {
  test(`isApiRequest ${expected ? 'allows' : 'rejects'} ${method} ${JSON.stringify(path)}`, () => {
    const actual = isApiRequest(method, path);

    assert.equal(actual, expected);
  });
}

test('inlines the real assets with a nonce and leaves the dashboard markup intact', () => {
  const html = asset('index.html');
  const css = asset('style.css');
  const js = appSource;
  const page = renderDashboard(html, css, js, 'test-nonce');
  assert.ok(page.includes("default-src 'none'; style-src 'unsafe-inline'; script-src 'nonce-test-nonce'"));
  assert.ok(page.includes('<style>' + css + '</style>'));
  assert.ok(page.includes('<script nonce="test-nonce">' + js + '</script>'));
  assert.ok(page.includes(html.slice(html.indexOf('<body>'), html.indexOf('</body>'))));
  assert.doesNotMatch(page, /(?:href="\/style\.css"|src="\/app\.js")/);
});

test('forwards HTTP verb, path, host, and POST authorization and returns JSON outcomes', async t => {
  const seen = [];
  const replies = new Map([
    ['POST /api/check', { status: 202, body: '{"started":true}' }],
    ['GET /api/overview', { status: 403, body: '{"error":"Forbidden"}' }],
    ['GET ' + branchPath, { status: 200, body: JSON.stringify({ v: 2, branch: { target: 'working_tree' }, after_finding_details: [] }) }],
  ]);
  const server = createServer(async (request, response) => {
    const body = await text(request);
    seen.push([request.method, request.url, request.headers.host, request.headers['x-hookah-ui'], body]);
    const reply = replies.get(request.method + ' ' + request.url) ?? { status: 500, body: '{"error":"Unexpected"}' };
    response.setHeader('Content-Type', 'application/json');
    response.statusCode = reply.status;
    response.end(reply.body);
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  t.after(() => closeServer(server));
  const { port } = server.address();

  const body = '{"worktree":"résumé"}';
  const check = await bridgeApi(port, { id: 1, method: 'POST', path: '/api/check', body });
  const forbidden = await bridgeApi(port, { id: 2, method: 'GET', path: '/api/overview' });
  const rejected = await bridgeApi(port, { id: 3, method: 'POST', path: '/style.css' });
  const branch = await bridgeApi(port, { id: 4, method: 'GET', path: branchPath });

  assert.deepEqual(check, {
    type: 'hookah:api:response', id: 1, ok: true, status: 202, data: { started: true }, error: null,
  });
  assert.deepEqual(forbidden, {
    type: 'hookah:api:response', id: 2, ok: false, status: 403, data: { error: 'Forbidden' }, error: 'Forbidden',
  });
  assert.equal(rejected.status, 400);
  assert.equal(rejected.ok, false);
  assert.equal(branch.ok, true);
  assert.deepEqual(branch.data, { v: 2, branch: { target: 'working_tree' }, after_finding_details: [] });
  assert.deepEqual(seen, [
    ['POST', '/api/check', '127.0.0.1:' + port, '1', body],
    ['GET', '/api/overview', '127.0.0.1:' + port, undefined, ''],
    ['GET', branchPath, '127.0.0.1:' + port, undefined, ''],
  ]);
});

const emptyRole = (files = 0, measured = files) => ({
  files, measured_files: measured, structural_excess: 0, over_limit_entities: 0,
  duplicated_lines: 0, review_sites: 0, findings_count: 0,
});
function slopSummary(prod = {}, testRole = {}, extra = {}) {
  const production = { ...emptyRole(1), ...prod };
  const test = { ...emptyRole(0), ...testRole };
  return {
    structural_excess: production.structural_excess,
    over_limit_entities: production.over_limit_entities,
    duplicated_lines: production.duplicated_lines,
    review_sites: production.review_sites,
    findings_count: production.findings_count,
    total_findings: production.findings_count + test.findings_count,
    measured_production_files: production.measured_files,
    measured_test_files: test.measured_files,
    production,
    test,
    partial: false,
    ...extra,
  };
}
const cleanSlop = slopSummary();
const passed = { overall: 'pass' };
const degraded = { overall: 'degraded' };

const statusCases = [
  ['prefers measured clean production v2 evidence over a legacy score', { status: passed, slop: cleanSlop, slop_index: 24 }, '$(pass) Hookah · clean'],
  ['formats production excess, duplicate lines, and review sites as individual units', {
    status: { overall: 'fail', problems: 3 },
    slop: slopSummary({ structural_excess: 2, duplicated_lines: 8, review_sites: 1 }),
  }, '$(error) Hookah: 3 · 2 excess, 8 dup lines, 1 review'],
  ['formats a single review site without using a debt sum', {
    status: passed,
    slop: slopSummary({ review_sites: 1 }),
  }, '$(pass) Hookah · 1 review'],
  ['marks partial measured production with zero metrics as partial', {
    status: passed,
    slop: slopSummary({}, {}, { partial: true }),
  }, '$(pass) Hookah · partial'],
  ['shows a single production finding', {
    status: passed,
    slop: slopSummary({ findings_count: 1 }),
  }, '$(pass) Hookah · 1 finding'],
  ['shows plural production findings', {
    status: passed,
    slop: slopSummary({ findings_count: 2 }),
  }, '$(pass) Hookah · 2 findings'],
  ['marks findings-only production evidence as partial', {
    status: passed,
    slop: slopSummary({ findings_count: 2 }, {}, { partial: true }),
  }, '$(pass) Hookah · 2 findings (partial)'],
  ['never labels test-only CC 13 finding as clean', {
    status: passed,
    slop: slopSummary(emptyRole(0), { files: 1, measured_files: 1, structural_excess: 3, over_limit_entities: 1, findings_count: 1 }),
  }, '$(pass) Hookah · test: 3 excess'],
  ['labels test-only findings without excess as test findings', {
    status: passed,
    slop: slopSummary(emptyRole(0), { files: 1, measured_files: 1, findings_count: 1 }),
  }, '$(pass) Hookah · test: 1 finding'],
  ['labels clean test-only scope as tests clean rather than production clean', {
    status: passed,
    slop: slopSummary(emptyRole(0), { files: 2, measured_files: 2 }),
  }, '$(pass) Hookah · tests clean'],
  ['marks partial test-only scope without debt as test partial', {
    status: passed,
    slop: slopSummary(emptyRole(0), { files: 1, measured_files: 1 }, { partial: true }),
  }, '$(pass) Hookah · test (partial)'],
  ['never labels clean production plus test finding as clean', {
    status: passed,
    slop: slopSummary(emptyRole(1), { files: 1, measured_files: 1, structural_excess: 3, over_limit_entities: 1, findings_count: 1 }),
  }, '$(pass) Hookah · test: 3 excess'],
  ['never labels empty unmeasured exposure as clean', {
    status: passed,
    slop: slopSummary(emptyRole(0), emptyRole(0)),
  }, '$(pass) Hookah · unmeasured'],
  ['never labels fully disabled rules with unmeasured files as clean', {
    status: passed,
    slop: slopSummary(emptyRole(1, 0), emptyRole(1, 0)),
  }, '$(pass) Hookah · unmeasured'],
  ['labels empty partial exposure as partial', {
    status: passed,
    slop: slopSummary(emptyRole(0), emptyRole(0), { partial: true }),
  }, '$(pass) Hookah · partial'],
  ['accepts the u32 maximum in individual units', {
    status: passed,
    slop: slopSummary({ structural_excess: 0xffffffff }),
  }, '$(pass) Hookah · 4294967295 excess'],
  ['labels a legacy score when v2 is absent', { status: degraded, slop_index: 24 }, '$(warning) Hookah · 24/100 (v1)'],
  ['labels a zero legacy score when v2 is null', { status: degraded, slop: null, slop_index: 0 }, '$(warning) Hookah · 0/100 (v1)'],
  ['omits absent evidence', { status: degraded }, '$(warning) Hookah'],
  ['omits null evidence', { status: degraded, slop: null, slop_index: null }, '$(warning) Hookah'],
  ['shows a running check', { status: {}, check: { running: true } }, '$(sync~spin) Hookah'],
];

for (const [name, snapshot, expected] of statusCases) {
  test(name, () => {
    const text = statusText(snapshot);

    assert.equal(text, expected);
  });
}

const malformedSlop = [
  ['empty summary', {}],
  ['array summary', Object.assign([], cleanSlop)],
  ['non-plain summary', Object.assign(new Date(0), cleanSlop)],
  ...Object.keys(cleanSlop).map(field => [`missing ${field}`, { ...cleanSlop, [field]: undefined }]),
  ['negative structural_excess', { ...cleanSlop, structural_excess: -5 }],
  ['fractional over_limit_entities', { ...cleanSlop, over_limit_entities: 0.5 }],
  ['non-numeric duplicated_lines', { ...cleanSlop, duplicated_lines: '1' }],
  ['overflowing review_sites', { ...cleanSlop, review_sites: 0x100000000 }],
  ['non-finite findings_count', { ...cleanSlop, findings_count: Infinity }],
  ['negative total_findings', { ...cleanSlop, total_findings: -1 }],
  ['fractional measured_production_files', { ...cleanSlop, measured_production_files: 0.5 }],
  ['missing production.files', { ...cleanSlop, production: { ...cleanSlop.production, files: undefined } }],
  ['negative test.findings_count', { ...cleanSlop, test: { ...cleanSlop.test, findings_count: -1 } }],
  ['array production role', { ...cleanSlop, production: Object.assign([], cleanSlop.production) }],
  ['non-boolean partial', { ...cleanSlop, partial: 0 }],
];

for (const [name, slop] of malformedSlop) {
  test(`omits evidence for ${name} even with a legacy score present`, () => {
    const snapshot = { status: passed, slop, slop_index: 24 };

    const text = statusText(snapshot);

    assert.equal(text, '$(pass) Hookah');
  });
}

for (const [name, score] of [['non-numeric', 'bad'], ['infinite', Infinity], ['NaN', NaN]]) {
  test(`omits the legacy score when it is ${name}`, () => {
    const snapshot = { status: passed, slop: null, slop_index: score };

    const text = statusText(snapshot);

    assert.equal(text, '$(pass) Hookah');
  });
}

test('maintains one child per workspace folder and retries an unexpected exit', () => {
  const children = [];
  const timers = new Map();
  const events = new Map();
  const subscribe = name => callback => {
    events.set(name, callback);
    return { dispose() {} };
  };
  const folder = fsPath => ({ uri: { fsPath, scheme: 'file' } });
  const first = folder('/workspace/first');
  const second = folder('/workspace/second');
  const workspace = {
    workspaceFolders: [first, second],
    getConfiguration: () => ({ get: () => '/bin/hookah-fixture' }),
    getWorkspaceFolder: uri => workspace.workspaceFolders.find(entry => entry.uri === uri),
    onDidChangeWorkspaceFolders: subscribe('folders'),
    onDidChangeConfiguration: subscribe('config'),
    onDidSaveTextDocument: subscribe('save'),
  };
  const vscode = {
    workspace,
    StatusBarAlignment: { Right: 2 },
    window: {
      createStatusBarItem: () => ({ show() {}, hide() {} }),
      onDidChangeActiveTextEditor: subscribe('editor'),
      registerWebviewViewProvider() {},
    },
    commands: { registerCommand() {} },
  };
  const runtime = { exports: {} };
  const spawn = (binary, args, options) => {
    const child = new EventEmitter();
    child.stdout = new EventEmitter();
    child.stdout.setEncoding = () => {};
    child.kill = () => { child.killed = true; child.emit('close'); };
    children.push({ binary, args: [...args], cwd: options.cwd, child });
    return child;
  };
  runInNewContext(extensionSource, {
    require: name => ({ 'vscode': vscode, 'node:child_process': { spawn }, 'node:http': {}, 'node:crypto': {} })[name],
    module: runtime,
    setInterval() {},
    clearInterval() {},
    setTimeout: (callback, delay) => { timers.set(callback, delay); return callback; },
    clearTimeout: callback => timers.delete(callback),
  });

  const context = { subscriptions: [] };
  runtime.exports.activate(context);
  assert.deepEqual(children.map(({ binary, args, cwd }) => [binary, args, cwd]), [first, second].map(({ uri }) => [
    '/bin/hookah-fixture', ['ui', '--port', '0', '--root', uri.fsPath], uri.fsPath,
  ]));
  children[0].child.emit('close');
  const [retry] = [...timers].find(([, delay]) => delay === 1000);
  timers.delete(retry);
  retry();
  assert.equal(children[2].cwd, first.uri.fsPath);
  assert.equal(children.length, 3);

  workspace.workspaceFolders = [second];
  events.get('folders')();
  assert.equal(children[2].child.killed, true);
  assert.equal(children[1].child.killed, undefined);
  runtime.exports.deactivate();
  assert.equal(children[1].child.killed, true);
  assert.equal(timers.size, 0);
});

const findingOverview = () => makeOverview({
  projects: [{
    root: '/repo', tools: [], missing: [],
    status: { phase: 'stop', standing: 'fail', problems: 1, lines: ['src/app.ts:1: fixture finding'], check_kinds: ['lint'] },
  }],
});

test('shared app keeps the browser fetch and clipboard transport', async t => {
  const routes = new Map([['GET /api/overview', { ok: true, status: 200, body: findingOverview() }]]);

  const app = await mountDashboard(t, { routes });
  await app.waitFor("Boolean([...document.querySelectorAll('button')].find(b => b.textContent === 'Copy'))");
  await app.clickButton('Copy');
  await app.waitFor("document.getElementById('toast')?.textContent === 'Copied'");
  const copied = await app.evalJs('navigator.clipboard.readText()');
  const name = await app.text('#name');

  assert.deepEqual(app.requests, [{ method: 'GET', path: '/api/overview' }]);
  assert.equal(name, 'repo');
  assert.equal(copied, 'src/app.ts:1: fixture finding');
});

test('shared app sends API requests and clipboard messages and follows the editor theme', async t => {
  const routes = new Map([
    ['GET /api/overview', { ok: true, status: 200, body: findingOverview() }],
    ['POST /api/check', { ok: true, status: 202, body: { started: true } }],
  ]);

  const app = await mountDashboard(t, { routes, editor: true, bodyClass: 'vscode-light' });
  const initialTheme = await app.evalJs('document.documentElement.dataset.theme');
  await app.evalJs("document.body.classList.remove('vscode-light'); document.body.classList.add('vscode-high-contrast');");
  await app.waitFor("document.documentElement.dataset.theme === 'dark'");
  const highContrastTheme = await app.evalJs('document.documentElement.dataset.theme');

  await app.click('#theme');
  await app.waitFor("document.documentElement.dataset.theme === 'light'");
  await app.evalJs("document.body.classList.remove('vscode-high-contrast'); document.body.classList.add('vscode-dark');");
  await app.settle();
  const explicitTheme = await app.evalJs('document.documentElement.dataset.theme');
  const savedTheme = await app.storageGet('hookah.theme');

  await app.click('#check');
  await app.waitFor("window.__sentApi.some(msg => msg.method === 'POST' && msg.path === '/api/check') && !document.getElementById('check').disabled");
  await app.clickButton('Copy');
  await app.waitFor("document.getElementById('toast')?.textContent === 'Copied'");
  const sentApi = await app.evalJs('window.__sentApi');
  const copied = await app.evalJs('window.__copied');

  routes.set('GET /api/overview', { ok: false, status: 400, body: { error: 'Fixture failure' } });
  await app.deliver({ type: 'hookah:refresh' });
  await app.waitFor("document.getElementById('error')?.hidden === false");
  const errorText = await app.text('#error');

  routes.set('GET /api/overview', {
    ok: true,
    status: 200,
    body: { ...makeOverview({ root: '/repo' }), name: 'recovered-repo' },
  });
  const requestsBeforeRecovery = app.requests.length;
  await app.deliver({ type: 'hookah:refresh' });
  await app.waitFor("document.getElementById('error')?.hidden === true && document.getElementById('name')?.textContent === 'recovered-repo'");
  const errorHiddenAfterRecovery = await app.evalJs("document.getElementById('error')?.hidden");
  const recoveredName = await app.text('#name');
  const recoveryRequests = app.requests.slice(requestsBeforeRecovery);

  assert.equal(initialTheme, 'light');
  assert.equal(highContrastTheme, 'dark');
  assert.equal(explicitTheme, 'light');
  assert.equal(savedTheme, 'light');
  const checkCall = sentApi.find(msg => msg.path === '/api/check');
  assert.equal(checkCall?.type, 'hookah:api');
  assert.equal(checkCall?.method, 'POST');
  assert.equal(checkCall?.body, '{"worktree":"/repo"}');
  assert.deepEqual(copied, ['src/app.ts:1: fixture finding']);
  assert.equal(errorText, 'Fixture failure');
  assert.equal(errorHiddenAfterRecovery, true);
  assert.equal(recoveredName, 'recovered-repo');
  assert.deepEqual(recoveryRequests, [{ method: 'GET', path: '/api/overview' }]);
});

test('shared browser recovers cleanly and closes the fixture server after a mid-test DevTools disconnect', async t => {
  const routes = new Map([['GET /api/overview', { ok: true, status: 200, body: findingOverview() }]]);
  const first = await mountDashboard(t, { routes });
  const origin = await first.evalJs('location.origin');
  await first.evalJs("console.error('disconnect-diagnostic')");
  await first.settle();

  await disconnectSharedBrowser();
  const closeError = await captureRejection(withTimeout(first.close(), 5000, 'first.close timed out'));
  const staleFetchError = await captureRejection(fetch(origin + '/api/overview'));
  const recovered = await mountDashboard(t, { routes });
  const recoveredName = await recovered.text('#name');
  const recoveredCloseError = await captureRejection(recovered.close());

  assert.ok(closeError instanceof AggregateError);
  assert.equal(closeError.errors.length, 3);
  assert.match(closeError.errors[0].message, /disconnect-diagnostic/);
  assert.match(closeError.errors[1].message, /CDP WebSocket closed before Target\.closeTarget/);
  assert.match(closeError.errors[2].message, /CDP WebSocket closed before Target\.disposeBrowserContext/);
  assert.ok(staleFetchError instanceof Error);
  assert.equal(recoveredName, 'repo');
  assert.equal(recoveredCloseError, null);
});
