import assert from 'node:assert/strict';
import { test } from 'node:test';
import { mountDashboard } from './browser.mjs';

const emptyRole = (files = 0, measured = files) => ({
  files, measured_files: measured, structural_excess: 0, over_limit_entities: 0,
  duplicated_lines: 0, review_sites: 0, findings_count: 0,
});

function makeSummary({ prod = emptyRole(1), testRole = emptyRole(0), partial = false } = {}) {
  return {
    structural_excess: prod.structural_excess, over_limit_entities: prod.over_limit_entities,
    duplicated_lines: prod.duplicated_lines, review_sites: prod.review_sites,
    findings_count: prod.findings_count, total_findings: prod.findings_count + testRole.findings_count,
    measured_production_files: prod.measured_files, measured_test_files: testRole.measured_files,
    production: prod, test: testRole, partial,
  };
}

function makeReport({ summary = makeSummary(), external = [], partial = false } = {}) {
  const metric = { excess: 0, over_limit: 0, n: 1, p50: 1, p90: 1, max: 1 };
  return {
    partial, summary, reasons: [], files: [], external,
    selection: { total_files: 1 },
    families: [
      {
        family: 'structural', status: 'complete', reasons: [],
        extensive: { over_limit_entities: summary.over_limit_entities },
        context: {
          functions: 1, files: 1, sloc: 10, cc_p50: 1, cc_p90: 1, cc_max: 1,
          over_limit_fraction: 0, excess_per_ksloc: 0,
          metrics: { cc: metric, nesting: metric, arity: metric, function_sloc: metric, file_sloc: metric },
        },
      },
      {
        family: 'duplication', status: 'complete', reasons: [],
        extensive: { exact_lines: 0, parameterized_lines: 0, clone_groups: 0, duplicated_lines: summary.duplicated_lines },
        context: { eligible_lines: 10, duplicated_fraction: 0 },
      },
      {
        family: 'review', status: 'complete', reasons: [],
        extensive: { handlers: 0, placeholders: 0, suppressions: 0, comment_spans: 0, suppression_affected_lines: 0 },
        context: { sloc: 10, sites_per_ksloc: 0, advisory_comments: 0 },
      },
    ],
  };
}

export function makeOverview({ root = '/repo', branchBase = 'main', external = [], projects = [] } = {}) {
  const overall = makeReport({ external });
  const changed = makeReport();
  return {
    name: 'repo', root, branch: 'feature', branch_base: branchBase, changed_files: 0,
    status: { overall: projects.length ? 'fail' : 'pass', problems: projects.length, at_ms: Date.now(), projects },
    check: { running: false, last_error: null },
    agents: [], config: { slop_mode: 'warn', slop_profile: 'default', slop_source: null, files: [] },
    t3_snippet: '{}',
    slop: { overall, changed, finding_details: { overall: [], changed: [] } },
  };
}

function makeBranchDoc({
  base = 'main', includeUncommitted = false, afterCount = 1,
  beforeSummary = makeSummary(), afterSummary = makeSummary(),
  changedLines = {}, findings = [], external = [],
} = {}) {
  const before = makeReport({ summary: beforeSummary });
  const after = makeReport({ summary: afterSummary, external });
  return {
    branch: {
      resolved_base: base, merge_base: 'abcdef1234567890', include_uncommitted: includeUncommitted,
      before, after, changed_lines: changedLines,
      touched_files: { before: 1, after: afterCount, shared: 1, added: Math.max(0, afterCount - 1), modified: 1, renamed: 0, deleted: 0 },
    },
    after_finding_details: findings,
  };
}

function deferred() {
  let resolve;
  const promise = new Promise(finish => { resolve = finish; });
  return { promise, resolve };
}

test('shared dashboard keeps the previous saved override when Git rejects a submitted ref', async t => {
  const special = 'release/a+b&c#d';
  const encodedSpecial = encodeURIComponent(special);
  const routes = new Map([
    ['GET /api/overview', { ok: true, status: 200, body: makeOverview() }],
    ['GET /api/slop/branch?base=main&include_uncommitted=false', { ok: true, status: 200, body: makeBranchDoc({ base: 'main' }) }],
    [`GET /api/slop/branch?base=${encodedSpecial}&include_uncommitted=false`, { ok: true, status: 200, body: makeBranchDoc({ base: special }) }],
    ['GET /api/slop/branch?base=main..HEAD&include_uncommitted=false', { ok: false, status: 400, body: { error: 'Cannot resolve base ref main..HEAD' } }],
  ]);

  const first = await mountDashboard(t, { routes });
  await first.clickButton('Branch diff');
  await first.waitFor("Boolean(document.querySelector('.branch-ref'))");
  await first.setInput('#base-ref', special);
  await first.submit();
  await first.waitFor(`document.querySelector('.branch-ref')?.textContent.includes(${JSON.stringify(special)})`);
  const savedAfterSuccess = await first.storageGet('hookah.branchBase:/repo');

  await first.setInput('#base-ref', 'main..HEAD');
  await first.submit();
  await first.waitFor("Boolean(document.getElementById('retry-branch'))");
  const draftAfterReject = await first.value('#base-ref');
  const savedAfterReject = await first.storageGet('hookah.branchBase:/repo');
  const resetVisible = await first.exists('#reset-branch');
  const persisted = await first.storageSnapshot();

  const reloaded = await mountDashboard(t, { routes, storage: persisted });
  await reloaded.clickButton('Branch');
  await reloaded.waitFor(`document.querySelector('.branch-ref')?.textContent.includes(${JSON.stringify(special)})`);
  const reloadedInput = await reloaded.value('#base-ref');
  const reloadedRequests = reloaded.requests.filter(({ path }) => path.startsWith('/api/slop/branch'));

  assert.equal(savedAfterSuccess, special);
  assert.equal(draftAfterReject, 'main..HEAD');
  assert.equal(savedAfterReject, special);
  assert.equal(resetVisible, true);
  assert.equal(reloadedInput, special);
  assert.deepEqual(reloadedRequests, [
    { method: 'GET', path: `/api/slop/branch?base=${encodedSpecial}&include_uncommitted=false` },
  ]);
});

test('shared dashboard Reset explicitly clears the saved override and restores detected base', async t => {
  const storage = new Map([['hookah.branchBase:/repo', 'stack']]);
  const routes = new Map([
    ['GET /api/overview', { ok: true, status: 200, body: makeOverview({ branchBase: 'main' }) }],
    ['GET /api/slop/branch?base=stack&include_uncommitted=false', { ok: true, status: 200, body: makeBranchDoc({ base: 'stack' }) }],
    ['GET /api/slop/branch?base=main&include_uncommitted=false', { ok: true, status: 200, body: makeBranchDoc({ base: 'main' }) }],
  ]);

  const app = await mountDashboard(t, { routes, storage });
  await app.clickButton('Branch diff');
  await app.waitFor("document.querySelector('.branch-ref')?.textContent.includes('stack')");
  await app.click('#reset-branch');
  await app.waitFor("document.querySelector('.branch-ref')?.textContent.includes('main')");
  const savedValue = await app.storageGet('hookah.branchBase:/repo');
  const inputValue = await app.value('#base-ref');
  const branchCalls = app.requests.filter(({ path }) => path.startsWith('/api/slop/branch'));

  assert.equal(savedValue, '');
  assert.equal(inputValue, 'main');
  assert.deepEqual(branchCalls, [
    { method: 'GET', path: '/api/slop/branch?base=stack&include_uncommitted=false' },
    { method: 'GET', path: '/api/slop/branch?base=main&include_uncommitted=false' },
  ]);
});

test('hidden Refresh invalidates Branch and drains once on return, and hookah:refresh refreshes visible Branch', async t => {
  const workingRoute = 'GET /api/slop/branch?base=main&include_uncommitted=true';
  const routes = new Map([
    ['GET /api/overview', { ok: true, status: 200, body: makeOverview() }],
    ['GET /api/slop/branch?base=main&include_uncommitted=false', { ok: true, status: 200, body: makeBranchDoc({ afterCount: 2 }) }],
    [workingRoute, { ok: true, status: 200, body: makeBranchDoc({ includeUncommitted: true, afterCount: 2 }) }],
  ]);

  const app = await mountDashboard(t, { routes, editor: true });
  await app.clickButton('Branch diff');
  await app.waitFor("Boolean(document.getElementById('include-uncommitted'))");
  await app.setChecked('#include-uncommitted', true);
  await app.submit();
  await app.waitFor("document.querySelector('.branch-counts')?.textContent.includes('2 after') && document.getElementById('include-uncommitted')?.checked");
  const initialCounts = await app.text('.branch-counts');

  await app.tab('setup');
  routes.set(workingRoute, { ok: true, status: 200, body: makeBranchDoc({ includeUncommitted: true, afterCount: 3 }) });
  await app.click('#refresh');
  await app.settle();
  const requestsWhileHidden = app.requests.filter(({ path }) => path.includes('include_uncommitted=true')).length;

  await app.tab('slop');
  await app.waitFor("document.querySelector('.branch-counts')?.textContent.includes('3 after')");
  const countsAfterReturn = await app.text('.branch-counts');

  routes.set(workingRoute, { ok: true, status: 200, body: makeBranchDoc({ includeUncommitted: true, afterCount: 4 }) });
  await app.deliver({ type: 'hookah:refresh' });
  await app.waitFor("document.querySelector('.branch-counts')?.textContent.includes('4 after')");
  const countsAfterEditorRefresh = await app.text('.branch-counts');
  const workingCalls = app.requests.filter(({ path }) => path.includes('include_uncommitted=true'));

  assert.match(initialCounts, /2 after/);
  assert.equal(requestsWhileHidden, 1);
  assert.match(countsAfterReturn, /3 after/);
  assert.match(countsAfterEditorRefresh, /4 after/);
  assert.deepEqual(workingCalls, [
    { method: 'GET', path: '/api/slop/branch?base=main&include_uncommitted=true' },
    { method: 'GET', path: '/api/slop/branch?base=main&include_uncommitted=true' },
    { method: 'GET', path: '/api/slop/branch?base=main&include_uncommitted=true' },
  ]);
});

test('Refresh updates automatic base ref while preserving a dirty draft', async t => {
  const routes = new Map([
    ['GET /api/overview', { ok: true, status: 200, body: makeOverview({ branchBase: 'main' }) }],
    ['GET /api/slop/branch?base=main&include_uncommitted=false', { ok: true, status: 200, body: makeBranchDoc({ base: 'main' }) }],
    ['GET /api/slop/branch?base=origin%2Fmain&include_uncommitted=false', { ok: true, status: 200, body: makeBranchDoc({ base: 'origin/main' }) }],
  ]);

  const app = await mountDashboard(t, { routes });
  await app.clickButton('Branch diff');
  await app.waitFor("document.querySelector('.branch-ref')?.textContent.includes('main')");
  await app.setInput('#base-ref', 'typed-draft');
  routes.set('GET /api/overview', { ok: true, status: 200, body: makeOverview({ branchBase: 'origin/main' }) });
  await app.click('#refresh');
  await app.waitFor("document.querySelector('.branch-ref')?.textContent.includes('origin/main')");
  const preservedDraft = await app.value('#base-ref');
  const branchCalls = app.requests.filter(({ path }) => path.startsWith('/api/slop/branch'));

  assert.equal(preservedDraft, 'typed-draft');
  assert.deepEqual(branchCalls, [
    { method: 'GET', path: '/api/slop/branch?base=main&include_uncommitted=false' },
    { method: 'GET', path: '/api/slop/branch?base=origin%2Fmain&include_uncommitted=false' },
  ]);
});

test('returning to Branch before delayed overview resolves still compares against the new automatic base', async t => {
  const pendingOverview = deferred();
  const routes = new Map([
    ['GET /api/overview', { ok: true, status: 200, body: makeOverview({ branchBase: 'main' }) }],
    ['GET /api/slop/branch?base=main&include_uncommitted=false', { ok: true, status: 200, body: makeBranchDoc({ base: 'main', afterCount: 1 }) }],
    ['GET /api/slop/branch?base=prior&include_uncommitted=false', { ok: true, status: 200, body: makeBranchDoc({ base: 'prior', afterCount: 2 }) }],
  ]);

  const app = await mountDashboard(t, { routes });
  await app.clickButton('Branch diff');
  await app.waitFor("document.querySelector('.branch-ref')?.textContent.includes('main')");
  await app.tab('setup');
  routes.set('GET /api/overview', pendingOverview.promise);
  await app.click('#refresh');
  await app.tab('slop');
  await app.waitFor("document.querySelector('.branch-counts')?.textContent.includes('1 after')");
  pendingOverview.resolve({ ok: true, status: 200, body: makeOverview({ branchBase: 'prior' }) });
  await app.waitFor("document.querySelector('.branch-ref')?.textContent.includes('prior')");

  const inputValue = await app.value('#base-ref');
  const refText = await app.text('.branch-ref');
  const countsText = await app.text('.branch-counts');
  const branchCalls = app.requests.filter(({ path }) => path.startsWith('/api/slop/branch'));

  assert.equal(inputValue, 'prior');
  assert.match(refText, /Resolved base prior/);
  assert.match(countsText, /2 after/);
  assert.deepEqual(branchCalls, [
    { method: 'GET', path: '/api/slop/branch?base=main&include_uncommitted=false' },
    { method: 'GET', path: '/api/slop/branch?base=main&include_uncommitted=false' },
    { method: 'GET', path: '/api/slop/branch?base=prior&include_uncommitted=false' },
  ]);
});

test('Refresh invalidated during an in-flight comparison drains once when the old comparison finishes', async t => {
  const pendingComparison = deferred();
  const branchRoute = 'GET /api/slop/branch?base=main&include_uncommitted=false';
  const routes = new Map([
    ['GET /api/overview', { ok: true, status: 200, body: makeOverview({ branchBase: 'main' }) }],
    [branchRoute, pendingComparison.promise],
  ]);

  const app = await mountDashboard(t, { routes });
  await app.clickButton('Branch diff');
  await app.waitFor("document.querySelector('[role=\"status\"]')?.textContent.includes('Comparing branch')");
  routes.set(branchRoute, { ok: true, status: 200, body: makeBranchDoc({ base: 'main', afterCount: 2 }) });
  await app.click('#refresh');
  await app.settle();
  const callsWhilePending = app.requests.filter(({ path }) => path.startsWith('/api/slop/branch'));

  pendingComparison.resolve({ ok: true, status: 200, body: makeBranchDoc({ base: 'main', afterCount: 1 }) });
  await app.waitFor("document.querySelector('.branch-counts')?.textContent.includes('2 after')");
  const callsAfterRelease = app.requests.filter(({ path }) => path.startsWith('/api/slop/branch'));
  const countsText = await app.text('.branch-counts');

  assert.deepEqual(callsWhilePending, [
    { method: 'GET', path: '/api/slop/branch?base=main&include_uncommitted=false' },
  ]);
  assert.deepEqual(callsAfterRelease, [
    { method: 'GET', path: '/api/slop/branch?base=main&include_uncommitted=false' },
    { method: 'GET', path: '/api/slop/branch?base=main&include_uncommitted=false' },
  ]);
  assert.match(countsText, /2 after/);
});

test('shipped branch.js filters findings on changed lines inclusively and reveals all on toggle', async t => {
  const findings = [
    { path: 'src/app.ts', line: 9, rule: 'slop/complexity', message: 'before start' },
    { path: 'src/app.ts', line: 10, rule: 'slop/complexity', message: 'at start' },
    { path: 'src/app.ts', line: 12, rule: 'slop/complexity', message: 'at end' },
    { path: 'src/app.ts', line: 13, rule: 'slop/complexity', message: 'after end' },
    { path: 'src/other.ts', line: 10, rule: 'slop/complexity', message: 'other path' },
  ];
  const routes = new Map([
    ['GET /api/overview', { ok: true, status: 200, body: makeOverview() }],
    ['GET /api/slop/branch?base=main&include_uncommitted=false', {
      ok: true, status: 200, body: makeBranchDoc({ changedLines: { 'src/app.ts': [[10, 12]] }, findings }),
    }],
  ]);

  const app = await mountDashboard(t, { routes });
  await app.clickButton('Branch diff');
  await app.waitFor("Boolean(document.querySelector('.finding-path'))");
  const changedPressedBefore = await app.buttonAttr('On changed lines (2)', 'aria-pressed');
  const pathsBefore = await app.texts('.finding-path');

  await app.clickButton('All findings (5)');
  const allPressedAfter = await app.buttonAttr('All findings (5)', 'aria-pressed');
  const pathsAfter = await app.texts('.finding-path');

  assert.equal(changedPressedBefore, 'true');
  assert.deepEqual(pathsBefore, ['src/app.ts:10', 'src/app.ts:12']);
  assert.equal(allPressedAfter, 'true');
  assert.deepEqual(pathsAfter, ['src/app.ts:9', 'src/app.ts:10', 'src/app.ts:12', 'src/app.ts:13', 'src/other.ts:10']);
});

test('Web branch metrics report Regressed for a measured test-only regression with unchanged finding count', async t => {
  const beforeSummary = makeSummary({ prod: emptyRole(0), testRole: { ...emptyRole(1), structural_excess: 1, findings_count: 1 } });
  const afterSummary = makeSummary({ prod: emptyRole(0), testRole: { ...emptyRole(1), structural_excess: 3, findings_count: 1 } });
  const routes = new Map([
    ['GET /api/overview', { ok: true, status: 200, body: makeOverview() }],
    ['GET /api/slop/branch?base=main&include_uncommitted=false', { ok: true, status: 200, body: makeBranchDoc({ beforeSummary, afterSummary }) }],
  ]);

  const app = await mountDashboard(t, { routes });
  await app.clickButton('Branch diff');
  await app.waitFor("Boolean(document.querySelector('.branch-impact'))");
  const impactText = await app.text('.branch-impact');

  assert.match(impactText, /Regressed/);
  assert.doesNotMatch(impactText, /No change/);
  assert.match(impactText, /Test files/);
  assert.match(impactText, /\+2/);
  assert.match(impactText, /1 → 3/);
});

test('Web branch metrics report Regressed and show test deltas in mixed scopes and Unmeasured when empty', async t => {
  const mixedBefore = makeSummary({ prod: emptyRole(1), testRole: { ...emptyRole(1), structural_excess: 1, findings_count: 1 } });
  const mixedAfter = makeSummary({ prod: emptyRole(1), testRole: { ...emptyRole(1), structural_excess: 3, findings_count: 1 } });
  const unmeasured = makeSummary({ prod: emptyRole(0), testRole: emptyRole(0) });
  const mixedApp = await mountDashboard(t, { routes: new Map([
    ['GET /api/overview', { ok: true, status: 200, body: makeOverview() }],
    ['GET /api/slop/branch?base=main&include_uncommitted=false', { ok: true, status: 200, body: makeBranchDoc({ beforeSummary: mixedBefore, afterSummary: mixedAfter }) }],
  ]) });
  const emptyApp = await mountDashboard(t, { routes: new Map([
    ['GET /api/overview', { ok: true, status: 200, body: makeOverview() }],
    ['GET /api/slop/branch?base=main&include_uncommitted=false', { ok: true, status: 200, body: makeBranchDoc({ beforeSummary: unmeasured, afterSummary: unmeasured }) }],
  ]) });
  await mixedApp.clickButton('Branch diff');
  await emptyApp.clickButton('Branch diff');
  await mixedApp.waitFor("Boolean(document.querySelector('.branch-impact'))");
  await emptyApp.waitFor("Boolean(document.querySelector('.branch-impact'))");
  const mixedText = await mixedApp.text('.branch-impact');
  const emptyText = await emptyApp.text('.branch-impact');

  assert.match(mixedText, /Regressed/);
  assert.match(mixedText, /Production and test files/);
  assert.match(mixedText, /Test files: Complexity excess \+2 \(1 → 3\)/);
  assert.match(emptyText, /Unmeasured/);
  assert.doesNotMatch(emptyText, /No change/);
  assert.match(emptyText, /No measured files/);
});

test('Web branch picker refreshes refs on reopen and while open preserving the search query, and shows failure reasons', async t => {
  const routes = new Map([
    ['GET /api/overview', { ok: true, status: 200, body: makeOverview() }],
    ['GET /api/slop/branch?base=main&include_uncommitted=false', { ok: true, status: 200, body: makeBranchDoc() }],
    ['GET /api/slop/refs', { ok: false, status: 400, body: { error: 'fatal: not a git repository' } }],
  ]);

  const app = await mountDashboard(t, { routes });
  await app.clickButton('Branch diff');
  await app.waitFor("Boolean(document.getElementById('browse-branches'))");
  await app.click('#browse-branches');
  await app.waitFor("document.getElementById('branch-ref-results')?.textContent.includes('fatal: not a git repository')");
  const errorText = await app.text('#branch-ref-results');

  routes.set('GET /api/slop/refs', { ok: true, status: 200, body: { refs: ['main'] } });
  await app.clickButton('Retry branches');
  await app.waitFor("document.getElementById('branch-ref-results')?.textContent.includes('main')");
  await app.setInput('#base-ref', 'newly');
  const beforeNewRef = await app.text('#branch-ref-results');

  routes.set('GET /api/slop/refs', { ok: true, status: 200, body: { refs: ['main', 'newly-created'] } });
  await app.click('#refresh');
  await app.waitFor("document.getElementById('branch-ref-results')?.textContent.includes('newly-created')");
  const afterOpenRefresh = await app.text('#branch-ref-results');

  await app.click('#browse-branches');
  routes.set('GET /api/slop/refs', { ok: true, status: 200, body: { refs: ['main', 'newly-created', 'after-reopen'] } });
  await app.click('#browse-branches');
  await app.waitFor("document.getElementById('branch-ref-results')?.textContent.includes('after-reopen')");
  const afterReopen = await app.text('#branch-ref-results');

  assert.match(errorText, /fatal: not a git repository/);
  assert.match(beforeNewRef, /No matching branches/);
  assert.match(afterOpenRefresh, /newly-created/);
  assert.doesNotMatch(afterOpenRefresh, /main/);
  assert.match(afterReopen, /after-reopen/);
});

test('Web external analyzers isolate malformed health scores, non-string status values, and null findings while preserving native evidence', async t => {
  const external = [
    { engine: 'bad-str', status: 'fail', health_score: 'bad', findings_count: 1, findings: [], detail: null },
    { engine: 'bad-high', status: 'fail', health_score: 120, findings_count: 1, findings: [], detail: null },
    { engine: 'bad-list', status: 'fail', health_score: 50, findings_count: 1, findings: null, detail: null },
    { engine: 'bad-status-array', status: ['pass'], health_score: 90, findings_count: 0, findings: [], detail: null },
    { engine: 'bad-status-obj', status: { toString: 'bad' }, health_score: 90, findings_count: 0, findings: [], detail: null },
    { engine: 'polyscan', status: 'fail', health_score: 77, findings_count: 1, findings: ['a.ts:1: x [polyscan/cc]'], detail: null },
  ];
  const routes = new Map([['GET /api/overview', { ok: true, status: 200, body: makeOverview({ external }) }]]);

  const app = await mountDashboard(t, { routes });
  await app.tab('slop');
  await app.waitFor("document.getElementById('view')?.textContent.includes('polyscan')");
  const meters = await app.attrsAll('[role="progressbar"]', ['aria-label', 'aria-valuenow']);
  const viewText = await app.text('#view');

  assert.match(viewText, /Complexity & size/);
  assert.match(viewText, /Statistical details/);
  assert.match(viewText, /polyscan/);
  assert.doesNotMatch(viewText, /bad-str|bad-high|bad-list|bad-status-array|bad-status-obj/);
  assert.equal(meters.some(([, value]) => value === 'bad' || value === '120' || value === '90'), false);
  assert.equal(meters.some(([label, value]) => label === 'polyscan health score' && value === '77'), true);
});
