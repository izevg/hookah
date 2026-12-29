import assert from 'node:assert/strict';
import { test } from 'node:test';
import { flush, mountDashboard } from './dom.mjs';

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

function makeOverview({ root = '/repo', branchBase = 'main', external = [] } = {}) {
  const overall = makeReport({ external });
  const changed = makeReport();
  return {
    name: 'repo', root, branch: 'feature', branch_base: branchBase, changed_files: 0,
    status: { overall: 'pass', problems: 0, at_ms: Date.now(), projects: [] },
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

test('shared dashboard keeps the previous saved override when Git rejects a submitted ref', async () => {
  const storage = new Map();
  const special = 'release/a+b&c#d';
  const encodedSpecial = encodeURIComponent(special);
  const routes = new Map([
    ['GET /api/overview', { ok: true, status: 200, body: makeOverview() }],
    ['GET /api/slop/branch?base=main&include_uncommitted=false', { ok: true, status: 200, body: makeBranchDoc({ base: 'main' }) }],
    [`GET /api/slop/branch?base=${encodedSpecial}&include_uncommitted=false`, { ok: true, status: 200, body: makeBranchDoc({ base: special }) }],
    ['GET /api/slop/branch?base=main..HEAD&include_uncommitted=false', { ok: false, status: 400, body: { error: 'Cannot resolve base ref main..HEAD' } }],
  ]);

  const first = mountDashboard({ routes, storage });
  await flush();
  first.buttonByText('Branch diff').click();
  await flush();
  const baseInput = first.doc.getElementById('base-ref');
  baseInput.value = special;
  baseInput.dispatchEvent({ type: 'input' });
  first.doc.querySelector('form').dispatchEvent({ type: 'submit', preventDefault() {} });
  await flush();
  const savedAfterSuccess = storage.get('hookah.branchBase:/repo');
  const nextInput = first.doc.getElementById('base-ref');
  nextInput.value = 'main..HEAD';
  nextInput.dispatchEvent({ type: 'input' });
  first.doc.querySelector('form').dispatchEvent({ type: 'submit', preventDefault() {} });
  await flush();
  const draftAfterReject = first.doc.getElementById('base-ref').value;
  const savedAfterReject = storage.get('hookah.branchBase:/repo');
  const resetVisible = Boolean(first.doc.getElementById('reset-branch'));

  const reloaded = mountDashboard({ routes, storage });
  await flush();
  reloaded.buttonByText('Branch').click();
  await flush();
  const reloadedInput = reloaded.doc.getElementById('base-ref').value;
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

test('shared dashboard Reset explicitly clears the saved override and restores detected base', async () => {
  const storage = new Map([['hookah.branchBase:/repo', 'stack']]);
  const routes = new Map([
    ['GET /api/overview', { ok: true, status: 200, body: makeOverview({ branchBase: 'main' }) }],
    ['GET /api/slop/branch?base=stack&include_uncommitted=false', { ok: true, status: 200, body: makeBranchDoc({ base: 'stack' }) }],
    ['GET /api/slop/branch?base=main&include_uncommitted=false', { ok: true, status: 200, body: makeBranchDoc({ base: 'main' }) }],
  ]);

  const app = mountDashboard({ routes, storage });
  await flush();
  app.buttonByText('Branch diff').click();
  await flush();
  app.doc.getElementById('reset-branch').click();
  await flush();
  const savedValue = storage.get('hookah.branchBase:/repo');
  const inputValue = app.doc.getElementById('base-ref').value;
  const branchCalls = app.requests.filter(({ path }) => path.startsWith('/api/slop/branch'));

  assert.equal(savedValue, '');
  assert.equal(inputValue, 'main');
  assert.deepEqual(branchCalls, [
    { method: 'GET', path: '/api/slop/branch?base=stack&include_uncommitted=false' },
    { method: 'GET', path: '/api/slop/branch?base=main&include_uncommitted=false' },
  ]);
});

test('hidden Refresh invalidates Branch and drains once on return, and hookah:refresh refreshes visible Branch', async () => {
  const workingRoute = 'GET /api/slop/branch?base=main&include_uncommitted=true';
  const routes = new Map([
    ['GET /api/overview', { ok: true, status: 200, body: makeOverview() }],
    ['GET /api/slop/branch?base=main&include_uncommitted=false', { ok: true, status: 200, body: makeBranchDoc({ afterCount: 2 }) }],
    [workingRoute, { ok: true, status: 200, body: makeBranchDoc({ includeUncommitted: true, afterCount: 2 }) }],
  ]);

  const app = mountDashboard({ routes, editor: true });
  await flush();
  app.buttonByText('Branch diff').click();
  await flush();
  const checkbox = app.doc.getElementById('include-uncommitted');
  checkbox.checked = true;
  checkbox.dispatchEvent({ type: 'change' });
  app.doc.querySelector('form').dispatchEvent({ type: 'submit', preventDefault() {} });
  await flush();
  const initialCounts = app.doc.querySelector('.branch-counts').textContent;

  app.tab('setup');
  routes.set(workingRoute, { ok: true, status: 200, body: makeBranchDoc({ includeUncommitted: true, afterCount: 3 }) });
  app.doc.getElementById('refresh').click();
  await flush();
  const requestsWhileHidden = app.requests.filter(({ path }) => path.includes('include_uncommitted=true')).length;

  app.tab('slop');
  await flush();
  const countsAfterReturn = app.doc.querySelector('.branch-counts').textContent;

  routes.set(workingRoute, { ok: true, status: 200, body: makeBranchDoc({ includeUncommitted: true, afterCount: 4 }) });
  app.deliver({ type: 'hookah:refresh' });
  await flush();
  const countsAfterEditorRefresh = app.doc.querySelector('.branch-counts').textContent;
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

test('Refresh updates automatic base ref while preserving a dirty draft', async () => {
  const routes = new Map([
    ['GET /api/overview', { ok: true, status: 200, body: makeOverview({ branchBase: 'main' }) }],
    ['GET /api/slop/branch?base=main&include_uncommitted=false', { ok: true, status: 200, body: makeBranchDoc({ base: 'main' }) }],
    ['GET /api/slop/branch?base=origin%2Fmain&include_uncommitted=false', { ok: true, status: 200, body: makeBranchDoc({ base: 'origin/main' }) }],
  ]);

  const app = mountDashboard({ routes });
  await flush();
  app.buttonByText('Branch diff').click();
  await flush();
  const baseInput = app.doc.getElementById('base-ref');
  baseInput.value = 'typed-draft';
  baseInput.dispatchEvent({ type: 'input' });
  routes.set('GET /api/overview', { ok: true, status: 200, body: makeOverview({ branchBase: 'origin/main' }) });
  app.doc.getElementById('refresh').click();
  await flush();
  const preservedDraft = app.doc.getElementById('base-ref').value;
  const branchCalls = app.requests.filter(({ path }) => path.startsWith('/api/slop/branch'));

  assert.equal(preservedDraft, 'typed-draft');
  assert.deepEqual(branchCalls, [
    { method: 'GET', path: '/api/slop/branch?base=main&include_uncommitted=false' },
    { method: 'GET', path: '/api/slop/branch?base=origin%2Fmain&include_uncommitted=false' },
  ]);
});

test('returning to Branch before delayed overview resolves still compares against the new automatic base', async () => {
  const pendingOverview = deferred();
  const routes = new Map([
    ['GET /api/overview', { ok: true, status: 200, body: makeOverview({ branchBase: 'main' }) }],
    ['GET /api/slop/branch?base=main&include_uncommitted=false', { ok: true, status: 200, body: makeBranchDoc({ base: 'main', afterCount: 1 }) }],
    ['GET /api/slop/branch?base=prior&include_uncommitted=false', { ok: true, status: 200, body: makeBranchDoc({ base: 'prior', afterCount: 2 }) }],
  ]);

  const app = mountDashboard({ routes });
  await flush();
  app.buttonByText('Branch diff').click();
  await flush();
  app.tab('setup');
  routes.set('GET /api/overview', pendingOverview.promise);
  app.doc.getElementById('refresh').click();
  app.tab('slop');
  await flush();
  pendingOverview.resolve({ ok: true, status: 200, body: makeOverview({ branchBase: 'prior' }) });
  await flush();

  const inputValue = app.doc.getElementById('base-ref').value;
  const refText = app.doc.querySelector('.branch-ref').textContent;
  const countsText = app.doc.querySelector('.branch-counts').textContent;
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

test('Refresh invalidated during an in-flight comparison drains once when the old comparison finishes', async () => {
  const pendingComparison = deferred();
  const branchRoute = 'GET /api/slop/branch?base=main&include_uncommitted=false';
  const routes = new Map([
    ['GET /api/overview', { ok: true, status: 200, body: makeOverview({ branchBase: 'main' }) }],
    [branchRoute, pendingComparison.promise],
  ]);

  const app = mountDashboard({ routes });
  await flush();
  app.buttonByText('Branch diff').click();
  await flush();
  routes.set(branchRoute, { ok: true, status: 200, body: makeBranchDoc({ base: 'main', afterCount: 2 }) });
  app.doc.getElementById('refresh').click();
  await flush();
  const callsWhilePending = app.requests.filter(({ path }) => path.startsWith('/api/slop/branch'));

  pendingComparison.resolve({ ok: true, status: 200, body: makeBranchDoc({ base: 'main', afterCount: 1 }) });
  await flush();
  const callsAfterRelease = app.requests.filter(({ path }) => path.startsWith('/api/slop/branch'));
  const countsText = app.doc.querySelector('.branch-counts').textContent;

  assert.deepEqual(callsWhilePending, [
    { method: 'GET', path: '/api/slop/branch?base=main&include_uncommitted=false' },
  ]);
  assert.deepEqual(callsAfterRelease, [
    { method: 'GET', path: '/api/slop/branch?base=main&include_uncommitted=false' },
    { method: 'GET', path: '/api/slop/branch?base=main&include_uncommitted=false' },
  ]);
  assert.match(countsText, /2 after/);
});

test('shipped branch.js filters findings on changed lines inclusively and reveals all on toggle', async () => {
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

  const app = mountDashboard({ routes });
  await flush();
  app.buttonByText('Branch diff').click();
  await flush();
  const changedChipBefore = app.buttonByText('On changed lines (2)');
  const allChipBefore = app.buttonByText('All findings (5)');
  const changedPressedBefore = changedChipBefore?.getAttribute('aria-pressed');
  const pathsBefore = app.doc.querySelectorAll('.finding-path').map(node => node.textContent);

  allChipBefore.click();
  const allPressedAfter = app.buttonByText('All findings (5)')?.getAttribute('aria-pressed');
  const pathsAfter = app.doc.querySelectorAll('.finding-path').map(node => node.textContent);

  assert.equal(changedPressedBefore, 'true');
  assert.deepEqual(pathsBefore, ['src/app.ts:10', 'src/app.ts:12']);
  assert.equal(allPressedAfter, 'true');
  assert.deepEqual(pathsAfter, ['src/app.ts:9', 'src/app.ts:10', 'src/app.ts:12', 'src/app.ts:13', 'src/other.ts:10']);
});

test('Web branch metrics report Regressed for a measured test-only regression with unchanged finding count', async () => {
  const beforeSummary = makeSummary({ prod: emptyRole(0), testRole: { ...emptyRole(1), structural_excess: 1, findings_count: 1 } });
  const afterSummary = makeSummary({ prod: emptyRole(0), testRole: { ...emptyRole(1), structural_excess: 3, findings_count: 1 } });
  const routes = new Map([
    ['GET /api/overview', { ok: true, status: 200, body: makeOverview() }],
    ['GET /api/slop/branch?base=main&include_uncommitted=false', { ok: true, status: 200, body: makeBranchDoc({ beforeSummary, afterSummary }) }],
  ]);

  const app = mountDashboard({ routes });
  await flush();
  app.buttonByText('Branch diff').click();
  await flush();
  const impactText = app.doc.querySelector('.branch-impact').textContent;

  assert.match(impactText, /Regressed/);
  assert.doesNotMatch(impactText, /No change/);
  assert.match(impactText, /Test files/);
  assert.match(impactText, /\+2/);
  assert.match(impactText, /1 → 3/);
});

test('Web branch metrics report Regressed and show test deltas in mixed scopes and Unmeasured when empty', async () => {
  const mixedBefore = makeSummary({ prod: emptyRole(1), testRole: { ...emptyRole(1), structural_excess: 1, findings_count: 1 } });
  const mixedAfter = makeSummary({ prod: emptyRole(1), testRole: { ...emptyRole(1), structural_excess: 3, findings_count: 1 } });
  const unmeasured = makeSummary({ prod: emptyRole(0), testRole: emptyRole(0) });
  const mixedApp = mountDashboard({ routes: new Map([
    ['GET /api/overview', { ok: true, status: 200, body: makeOverview() }],
    ['GET /api/slop/branch?base=main&include_uncommitted=false', { ok: true, status: 200, body: makeBranchDoc({ beforeSummary: mixedBefore, afterSummary: mixedAfter }) }],
  ]) });
  const emptyApp = mountDashboard({ routes: new Map([
    ['GET /api/overview', { ok: true, status: 200, body: makeOverview() }],
    ['GET /api/slop/branch?base=main&include_uncommitted=false', { ok: true, status: 200, body: makeBranchDoc({ beforeSummary: unmeasured, afterSummary: unmeasured }) }],
  ]) });
  await flush();
  mixedApp.buttonByText('Branch diff').click();
  emptyApp.buttonByText('Branch diff').click();
  await flush();
  const mixedText = mixedApp.doc.querySelector('.branch-impact').textContent;
  const emptyText = emptyApp.doc.querySelector('.branch-impact').textContent;

  assert.match(mixedText, /Regressed/);
  assert.match(mixedText, /Production and test files/);
  assert.match(mixedText, /Test files: Structural excess \+2 \(1 → 3\)/);
  assert.match(emptyText, /Unmeasured/);
  assert.doesNotMatch(emptyText, /No change/);
  assert.match(emptyText, /No measured files/);
});

test('Web branch picker refreshes refs on reopen and while open preserving the search query, and shows failure reasons', async () => {
  const routes = new Map([
    ['GET /api/overview', { ok: true, status: 200, body: makeOverview() }],
    ['GET /api/slop/branch?base=main&include_uncommitted=false', { ok: true, status: 200, body: makeBranchDoc() }],
    ['GET /api/slop/refs', { ok: false, status: 400, body: { error: 'fatal: not a git repository' } }],
  ]);

  const app = mountDashboard({ routes });
  await flush();
  app.buttonByText('Branch diff').click();
  await flush();
  app.doc.getElementById('browse-branches').click();
  await flush();
  const errorText = app.doc.getElementById('branch-ref-results').textContent;

  routes.set('GET /api/slop/refs', { ok: true, status: 200, body: { refs: ['main'] } });
  app.buttonByText('Retry branches').click();
  await flush();
  const baseInput = app.doc.getElementById('base-ref');
  baseInput.value = 'newly';
  baseInput.dispatchEvent({ type: 'input' });
  const beforeNewRef = app.doc.getElementById('branch-ref-results').textContent;

  routes.set('GET /api/slop/refs', { ok: true, status: 200, body: { refs: ['main', 'newly-created'] } });
  app.doc.getElementById('refresh').click();
  await flush();
  const afterOpenRefresh = app.doc.getElementById('branch-ref-results').textContent;

  app.doc.getElementById('browse-branches').click();
  routes.set('GET /api/slop/refs', { ok: true, status: 200, body: { refs: ['main', 'newly-created', 'after-reopen'] } });
  app.doc.getElementById('browse-branches').click();
  await flush();
  const afterReopen = app.doc.getElementById('branch-ref-results').textContent;

  assert.match(errorText, /fatal: not a git repository/);
  assert.match(beforeNewRef, /No matching branches/);
  assert.match(afterOpenRefresh, /newly-created/);
  assert.doesNotMatch(afterOpenRefresh, /main/);
  assert.match(afterReopen, /after-reopen/);
});

test('Web external analyzers isolate malformed health scores, non-string status values, and null findings while preserving native evidence', async () => {
  const external = [
    { engine: 'bad-str', status: 'fail', health_score: 'bad', findings_count: 1, findings: [], detail: null },
    { engine: 'bad-high', status: 'fail', health_score: 120, findings_count: 1, findings: [], detail: null },
    { engine: 'bad-list', status: 'fail', health_score: 50, findings_count: 1, findings: null, detail: null },
    { engine: 'bad-status-array', status: ['pass'], health_score: 90, findings_count: 0, findings: [], detail: null },
    { engine: 'bad-status-obj', status: { toString: 'bad' }, health_score: 90, findings_count: 0, findings: [], detail: null },
    { engine: 'polyscan', status: 'fail', health_score: 77, findings_count: 1, findings: ['a.ts:1: x [polyscan/cc]'], detail: null },
  ];
  const routes = new Map([['GET /api/overview', { ok: true, status: 200, body: makeOverview({ external }) }]]);

  const app = mountDashboard({ routes });
  await flush();
  app.tab('slop');
  const meters = app.doc.querySelectorAll('[role="progressbar"]').map(node => [node.getAttribute('aria-label'), node.getAttribute('aria-valuenow')]);
  const viewText = app.doc.getElementById('view').textContent;

  assert.match(viewText, /Structural/);
  assert.match(viewText, /polyscan/);
  assert.doesNotMatch(viewText, /bad-str|bad-high|bad-list|bad-status-array|bad-status-obj/);
  assert.equal(meters.some(([, value]) => value === 'bad' || value === '120' || value === '90'), false);
  assert.equal(meters.some(([label, value]) => label === 'polyscan health score' && value === '77'), true);
});
