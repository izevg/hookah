const comparisons = new Map();
const comparisonKey = root => 'hookah.branchBase:' + root;

function isBranchVisible(root = state.snapshot?.root) {
  return state.tab === 'slop' && state.scope === 'branch' && state.snapshot?.root === root;
}

function automaticBaseChanged(entry, base, previousDetected) {
  if (previousDetected === base || entry.override || !entry.result) return false;
  if (entry.result.commitOverride && (entry.result.loading || entry.result.error)) return false;
  return entry.result.ref !== base;
}

function comparisonFor({ root, branch_base: detected }) {
  const base = detected || '';
  if (!comparisons.has(root)) {
    const override = saved(comparisonKey(root)) || '';
    comparisons.set(root, {
      override, detected: base, ref: override || base, dirty: false,
      includeUncommitted: false, result: null, stale: false,
      picker: false, refQuery: '', refs: null, refsPending: false,
      refsStale: false, refsSeq: 0, refError: '',
    });
  }
  const entry = comparisons.get(root);
  const previousDetected = entry.detected;
  entry.detected = base;
  if (!entry.override && !entry.dirty) entry.ref = base;
  if (automaticBaseChanged(entry, base, previousDetected)) entry.stale = true;
  return entry;
}

function activeBranchRef(data, entry) {
  return entry.override || data.branch_base || '';
}

function renderComparison(root) {
  if (isBranchVisible(root)) render();
}

function commitOverride(data, entry, ref) {
  const detected = state.snapshot?.root === data.root ? (state.snapshot.branch_base || '') : (data.branch_base || '');
  const next = ref === detected ? '' : ref;
  entry.override = next;
  saved(comparisonKey(data.root), next);
  if (entry.ref.trim() === ref) {
    entry.ref = ref;
    entry.dirty = false;
  }
}

function finishBranchAttempt(data, entry, result, outcome) {
  result.loading = false;
  if (entry.result !== result) return;
  if (outcome.ok) {
    result.document = outcome.data;
    if (result.commitOverride) commitOverride(data, entry, result.ref);
  } else {
    result.error = outcome.error;
  }
  renderComparison(data.root);
  if (entry.stale && isBranchVisible(data.root)) ensureBranchComparison(state.snapshot);
}

async function compareBranch(data, attempt = null) {
  const entry = comparisonFor(data);
  const ref = (attempt?.ref ?? activeBranchRef(data, entry)).trim();
  if (!ref) return;
  const includeUncommitted = attempt?.includeUncommitted ?? entry.includeUncommitted;
  const result = { ref, includeUncommitted, commitOverride: Boolean(attempt?.commitOverride), loading: true };
  entry.result = result;
  entry.stale = false;
  const params = new URLSearchParams({ base: ref, include_uncommitted: includeUncommitted });
  if (state.worktree !== null) params.set('worktree', state.worktree);
  renderComparison(data.root);
  const outcome = await requestResult('/api/slop/branch?' + params);
  finishBranchAttempt(data, entry, result, outcome);
}

function ensureBranchComparison(data) {
  if (!data) return;
  const entry = comparisonFor(data);
  if (entry.result?.loading) return;
  if (entry.result === null || entry.stale) {
    const ref = activeBranchRef(data, entry);
    if (ref) {
      const includeUncommitted = entry.result?.includeUncommitted ?? entry.includeUncommitted;
      compareBranch(data, { ref, includeUncommitted });
    } else {
      entry.stale = false;
      entry.result = null;
      renderComparison(data.root);
    }
  }
}

function invalidateBranch(root) {
  if (!root || !comparisons.has(root)) return;
  const entry = comparisons.get(root);
  entry.stale = true;
  entry.refsStale = true;
}

function syncBranchAfterRefresh(data) {
  if (!data) return;
  const entry = comparisons.has(data.root) ? comparisonFor(data) : null;
  if (!isBranchVisible(data.root)) return;
  ensureBranchComparison(data);
  if (entry?.picker && entry.refsStale) loadBranchRefs(data);
}

function submitBranch(data, ref) {
  const entry = comparisonFor(data);
  const candidate = ref.trim();
  entry.ref = candidate;
  entry.dirty = true;
  entry.picker = false;
  state.file = null;
  compareBranch(data, { ref: candidate, includeUncommitted: entry.includeUncommitted, commitOverride: true });
}

function resetBranch(data) {
  const entry = comparisonFor(data);
  entry.result = null;
  entry.stale = false;
  entry.ref = data.branch_base ?? '';
  entry.dirty = false;
  entry.picker = false;
  entry.override = '';
  saved(comparisonKey(data.root), '');
  state.file = null;
  renderComparison(data.root);
  ensureBranchComparison(data);
  byId('base-ref')?.focus();
}

function branchForm(data, entry) {
  const base = el('input', 'search');
  Object.assign(base, { id: 'base-ref', type: 'text', placeholder: 'origin/main', value: entry.ref, required: true });
  const uncommitted = el('input', '');
  Object.assign(uncommitted, { type: 'checkbox', id: 'include-uncommitted', checked: entry.includeUncommitted });
  uncommitted.addEventListener('change', () => { entry.includeUncommitted = uncommitted.checked; });
  const include = el('label', 'check-field', uncommitted, 'Include uncommitted changes');
  const submit = el('button', 'button primary', 'Compare');
  Object.assign(submit, { type: 'submit', disabled: !entry.ref.trim(), id: 'compare-branch' });
  const [field, results] = branchPicker(data, entry, base, submit);
  const reset = button('Reset', () => resetBranch(data), 'button');
  reset.id = 'reset-branch';
  const form = el('form', 'branch-form', field, results, el('div', 'controls', submit, entry.override ? reset : ''), include);
  form.addEventListener('submit', event => {
    event.preventDefault();
    if (base.value.trim()) submitBranch(data, base.value);
  });
  return form;
}

function branchCoverage(label, side) {
  const title = el('summary', '', label + ' coverage', partialBadge(side.summary));
  const coverage = disclosure('coverage-' + label, title,
    el('div', 'controls', ...side.families.map(row =>
      badge(familyTitles[row.family] + ' · ' + row.status, ['incomplete', 'unavailable'].includes(row.status) ? 'warn' : ''))),
    ...reasonRows(side.reasons));
  coverage.open = side.partial;
  return coverage;
}

function fileCounts(files) {
  return el('div', 'branch-counts',
    el('p', 'caption', files.before + ' before · ' + files.after + ' after · ' + files.shared + ' shared'),
    el('p', 'caption', files.added + ' added · ' + files.modified + ' modified · ' + files.renamed + ' renamed · ' + files.deleted + ' deleted'));
}

function branchEvidence(branch) {
  const { before, after, resolved_base: base, merge_base: mergeBase, touched_files: files } = branch;
  const target = branch.include_uncommitted ? 'Working tree' : 'HEAD';
  const coverage = el('div', 'branch-coverage', branchCoverage('Merge base', before), branchCoverage(target, after));
  const unchanged = files.before === 0 && files.after === 0
    ? empty('No net file changes. Choose a different base or include uncommitted changes to compare more files.') : '';
  return panel('Before and after evidence',
    el('p', 'branch-ref', 'Resolved base ', code(base), ' · Merge base ', code(mergeBase.slice(0, 12))),
    fileCounts(files), unchanged, comparisonKpis(before.summary, after.summary),
    branchRatios(branch, target), branchComparisonTable(before.summary, after.summary, target), coverage);
}

function branchResult(entry, data) {
  const { result } = entry;
  if (result === null) return el('p', 'empty', 'Enter a Git ref such as main or release/0.9.0, then choose Compare.');
  if (result.loading) {
    const status = empty('Comparing branch against ' + result.ref + '…');
    status.setAttribute('role', 'status');
    return status;
  }
  if (result.error) {
    const message = el('p', 'danger-text', result.error + '. Check the base ref and try again.');
    message.setAttribute('role', 'alert');
    const retry = button('Retry', () => compareBranch(data, result));
    retry.id = 'retry-branch';
    return panel('Branch comparison failed', message, retry);
  }
  const { branch, after_finding_details: findings } = result.document;
  return el('div', 'view-grid', branchEvidence(branch),
    el('h2', 'after-heading', 'After evidence'),
    ...reportDetails(branch.after, findings, branch.changed_lines));
}

function branchView(data) {
  const entry = comparisonFor(data);
  return el('div', 'view-grid', panel('Branch comparison', branchForm(data, entry)), branchResult(entry, data));
}

function isChangedLine(finding, ranges) {
  if (!Object.hasOwn(ranges, finding.path)) return false;
  return ranges[finding.path].some(([start, end]) => finding.line >= start && finding.line <= end);
}
