import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { EventEmitter, once } from 'node:events';
import { createServer } from 'node:http';
import { test } from 'node:test';
import { runInNewContext } from 'node:vm';
import extension from '../extension/extension.js';
import './dashboard.mjs';

const { bridgeApi, isApiRequest, parsePort, renderDashboard, statusText } = extension;
const asset = name => readFileSync(
  new URL('../../../../../cli/src/ui/assets/' + name, import.meta.url), 'utf8'
);
const appSource = ['branch/picker.js', 'branch/metrics.js', 'slop/evidence.js', 'branch.js', 'app.js'].map(asset).join('\n');
const extensionSource = readFileSync(new URL('../extension/extension.js', import.meta.url), 'utf8');
const branchPath = '/api/slop/branch?worktree=C%3A%5Cproject+name&base=release%2F0.9.0&include_uncommitted=true';

test('accepts only a complete loopback startup announcement with a valid port', () => {
  assert.equal(parsePort('hookah ui: http://127.0.0.1:43117'), 43117);
  assert.equal(parsePort('hookah ui: http://127.0.0.1:9\r'), 9);
  for (const line of [
    'hookah ui: http://localhost:43117',
    'hookah ui: http://127.0.0.1:0',
    'hookah ui: http://127.0.0.1:65536',
    'hookah ui: http://127.0.0.1:9/',
    'prefix hookah ui: http://127.0.0.1:9',
  ]) assert.equal(parsePort(line), null, line);
});

test('restricts the bridge to GET and POST under /api/', () => {
  assert.equal(isApiRequest('GET', '/api/overview?worktree=C%3A%5Cproject+name'), true);
  assert.equal(isApiRequest('GET', branchPath), true);
  assert.equal(isApiRequest('GET', '/api/slop/refs?worktree=../sibling'), true);
  assert.equal(isApiRequest('POST', '/api/check'), true);
  for (const path of [
    '/', '/api/', '/api', '/apiish/x', '//127.0.0.1/api/check',
    'http://127.0.0.1/api/check', '/api/../style.css', '/api/%2e%2e/x',
    '/api/overview?x=1\n', '/api/overview#fragment', '/api/overview?worktree=a\\b',
  ]) assert.equal(isApiRequest('GET', path), false, path);
  for (const method of ['get', 'HEAD', 'PUT', 'CONNECT']) {
    assert.equal(isApiRequest(method, '/api/check'), false, method);
  }
});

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
    let body = '';
    for await (const chunk of request) body += chunk;
    seen.push([request.method, request.url, request.headers.host, request.headers['x-hookah-ui'], body]);
    const reply = replies.get(request.method + ' ' + request.url) ?? { status: 500, body: '{"error":"Unexpected"}' };
    response.setHeader('Content-Type', 'application/json');
    response.statusCode = reply.status;
    response.end(reply.body);
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  t.after(() => new Promise(resolve => server.close(resolve)));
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

test('shared app keeps the browser fetch and clipboard transport', async () => {
  const calls = [];
  const dashboard = runDashboard({
    fetch: async (path, options) => {
      calls.push([path, options]);
      return { ok: true, json: async () => ({ result: 'browser' }) };
    },
    navigator: { clipboard: { writeText: async text => calls.push(text) } },
  });

  assert.equal((await dashboard.run("request('/api/overview')")).result, 'browser');
  await dashboard.run("copy('fixture finding')");
  assert.deepEqual(calls, [['/api/overview', undefined], 'fixture finding']);
});

test('shared app sends API requests and clipboard messages and follows the editor theme', async () => {
  const sent = [];
  let settings;
  let observedTheme;
  const dashboard = runDashboard({
    acquireVsCodeApi: () => ({
      getState: () => settings,
      setState: next => { settings = next; },
      postMessage: message => sent.push(message),
    }),
    MutationObserver: class {
      constructor(callback) { observedTheme = callback; }
      observe() {}
    },
  });
  assert.equal(dashboard.theme(), 'light');
  dashboard.classes.delete('vscode-light');
  dashboard.classes.add('vscode-high-contrast');
  observedTheme();
  assert.equal(dashboard.theme(), 'dark');
  dashboard.buttons.get('theme')();
  observedTheme();
  assert.equal(dashboard.theme(), 'light');
  assert.equal(settings['hookah.theme'], 'light');

  const pending = dashboard.run("post('check', '/fixture')");
  assert.equal(sent[0].type, 'hookah:api');
  assert.equal(sent[0].method, 'POST');
  assert.equal(sent[0].path, '/api/check');
  assert.equal(sent[0].body, '{"worktree":"/fixture"}');
  dashboard.deliver({ type: 'hookah:api:response', id: sent[0].id, ok: true, data: { started: true } });
  assert.equal((await pending).started, true);
  await dashboard.run("copy('fixture finding')");
  assert.equal(sent[1].type, 'hookah:copy');
  assert.equal(sent[1].text, 'fixture finding');
  dashboard.deliver({ type: 'hookah:refresh' });
  assert.equal(sent[2].path, '/api/overview');
  dashboard.deliver({ type: 'hookah:api:response', id: sent[2].id, ok: false, error: 'Fixture failure' });
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(dashboard.element('error').textContent, 'Fixture failure');
  assert.equal(dashboard.run('pending.size'), 0);
});

function runDashboard(environment) {
  const classes = new Set(['vscode-light']);
  const buttons = new Map();
  const elements = new Map();
  const element = id => {
    if (!elements.has(id)) elements.set(id, {
      dataset: {}, lastElementChild: {}, addEventListener: (_, callback) => buttons.set(id, callback),
    });
    return elements.get(id);
  };
  let message;
  const context = {
    document: {
      hidden: true,
      body: { classList: { contains: name => classes.has(name) } },
      documentElement: { dataset: {} },
      getElementById: element,
      querySelectorAll: () => [],
      addEventListener() {},
    },
    window: { addEventListener: (_, callback) => { message = callback; } },
    matchMedia: () => ({ matches: false }),
    setTimeout() {},
    clearTimeout() {},
    setInterval() {},
    ...environment,
  };
  const run = script => runInNewContext(script, context);
  run(appSource);
  return { run, buttons, classes, element, theme: () => run('theme()'), deliver: data => message({ data }) };
}
