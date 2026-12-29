const comparisons = new Map();
const comparisonKey = root => 'hookah.branchBase:' + root;

function comparisonFor({ root, branch_base: detected }) {
  if (!comparisons.has(root)) {
    const override = saved(comparisonKey(root)) || '';
    comparisons.set(root, {
      override, ref: override || detected || '', includeUncommitted: false, result: null,
      picker: false, refQuery: '', refs: null, refsPending: false, refError: false,
    });
  }
  return comparisons.get(root);
}

function renderComparison(root) {
  if (state.tab === 'slop' && state.scope === 'branch' && state.snapshot?.root === root) render();
}

async function compareBranch(data, attempt = null) {
  const entry = comparisonFor(data);
  const ref = attempt?.ref ?? entry.ref.trim();
  if (!ref) return;
  const includeUncommitted = attempt?.includeUncommitted ?? entry.includeUncommitted;
  const result = { ref, includeUncommitted, loading: true };
  entry.result = result;
  const params = new URLSearchParams({ base: ref, include_uncommitted: includeUncommitted });
  if (state.worktree !== null) params.set('worktree', state.worktree);
  renderComparison(data.root);
  try {
    result.document = await request('/api/slop/branch?' + params);
  } catch (error) {
    result.error = error.message;
  } finally {
    result.loading = false;
    if (entry.result === result) renderComparison(data.root);
  }
}

function ensureBranchComparison(data) {
  const entry = comparisonFor(data);
  if (entry.result === null && entry.ref) compareBranch(data);
}

function refreshComparison() {
  const data = state.snapshot;
  if (state.tab !== 'slop' || state.scope !== 'branch' || !data) return;
  const { result } = comparisonFor(data);
  if (result && !result.loading) compareBranch(data, result);
}

function submitBranch(data, ref) {
  const entry = comparisonFor(data);
  entry.ref = ref.trim();
  entry.override = entry.ref === data.branch_base ? '' : entry.ref;
  entry.picker = false;
  saved(comparisonKey(data.root), entry.override);
  state.file = null;
  compareBranch(data);
}

function resetBranch(data) {
  const entry = comparisonFor(data);
  entry.result = null;
  entry.ref = data.branch_base ?? '';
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
