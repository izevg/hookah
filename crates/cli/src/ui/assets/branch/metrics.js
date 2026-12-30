function metricRing(label, fraction, tone = 'info') {
  const value = percent(fraction);
  const display = rate(value, '%');
  const ring = el('div', 'metric-ring ' + tone, el('span', 'mono', display));
  ring.setAttribute('role', 'img');
  ring.setAttribute('aria-label', label + ', ' + (value == null ? 'unavailable' : display));
  if (value == null) ring.classList.add('ring-unavailable');
  else ring.style.setProperty('--ratio', value + '%');
  return ring;
}

const roleMetrics = [
  ['Structural excess', 'structural_excess'], ['Over-limit entities', 'over_limit_entities'],
  ['Duplicated lines', 'duplicated_lines'], ['Review sites', 'review_sites'], ['Findings', 'findings_count'],
];
const signed = value => (value > 0 ? '+' : '') + value;
const changeTone = value => value > 0 ? 'bad' : value < 0 ? 'good' : '';

function comparisonRoles(before, after) {
  const hasProd = before.measured_production_files > 0 || after.measured_production_files > 0;
  const hasTest = before.measured_test_files > 0 || after.measured_test_files > 0;
  return { hasProd, hasTest };
}

function roleDeltas(beforeRole, afterRole) {
  return roleMetrics.map(([, key]) => afterRole[key] - beforeRole[key]);
}

function direction(deltas, partial, measuredAny) {
  if (partial) return badge('Partial comparison', 'warn');
  const higher = deltas.some(delta => delta > 0);
  const lower = deltas.some(delta => delta < 0);
  if (higher && lower) return badge('Mixed changes', 'warn');
  if (higher) return badge('Regressed', 'bad');
  if (lower) return badge('Improved', 'good');
  return badge(measuredAny ? 'No change' : 'Unmeasured');
}

function roleChangeNote(label, beforeRole, afterRole) {
  const parts = [0, 2, 3, 4].map(index => {
    const [name, key] = roleMetrics[index];
    const delta = afterRole[key] - beforeRole[key];
    return name + ' ' + signed(delta) + ' (' + beforeRole[key] + ' → ' + afterRole[key] + ')';
  });
  return el('p', 'caption', label + ': ' + parts.join(' · '));
}

function roleLabel(hasProd, hasTest) {
  if (hasProd && hasTest) return 'Production and test files';
  if (hasProd) return 'Production files';
  if (hasTest) return 'Test files';
  return 'No measured files';
}

function comparisonScope(before, after) {
  const { hasProd, hasTest } = comparisonRoles(before, after);
  const primaryKey = !hasProd && hasTest ? 'test' : 'production';
  const primaryBefore = before[primaryKey];
  const primaryAfter = after[primaryKey];
  const primaryDeltas = roleDeltas(primaryBefore, primaryAfter);
  const allDeltas = hasProd && hasTest
    ? primaryDeltas.concat(roleDeltas(before.test, after.test))
    : hasProd || hasTest ? primaryDeltas : [after.total_findings - before.total_findings];
  return { hasProd, hasTest, primaryBefore, primaryAfter, primaryDeltas, allDeltas };
}

function comparisonKpis(before, after) {
  const { hasProd, hasTest, primaryBefore, primaryAfter, primaryDeltas, allDeltas } = comparisonScope(before, after);
  const cards = [0, 2, 3].map(index => {
    const [name, key] = roleMetrics[index];
    return stat(name, signed(primaryDeltas[index]), primaryBefore[key] + ' → ' + primaryAfter[key], changeTone(primaryDeltas[index]));
  });
  return el('section', 'branch-impact',
    heading('Evidence change', direction(allDeltas, before.partial || after.partial, hasProd || hasTest)),
    el('p', 'caption', roleLabel(hasProd, hasTest)),
    el('div', 'impact-grid', ...cards),
    hasProd && hasTest ? roleChangeNote('Test files', before.test, after.test) : '');
}

function ratioPair(label, key, before, after, target) {
  const left = before[key];
  const right = after[key];
  const tone = left == null || right == null ? 'info' : changeTone(right - left) || 'info';
  const reading = (side, value, color) => el('div', 'ring-reading',
    metricRing(label + ', ' + side, value, color), el('span', 'caption', side));
  return el('article', 'ratio-card', el('h3', '', label),
    el('div', 'ring-pair', reading('Merge base', left, 'info'), reading(target, right, tone)));
}

function branchRatios({ before, after }, target) {
  const prior = familyContexts(before.families);
  const next = familyContexts(after.families);
  return el('div', 'ratio-grid',
    ratioPair('Entities over limit', 'over_limit_fraction', prior.structural, next.structural, target),
    ratioPair('Duplicated eligible lines', 'duplicated_fraction', prior.duplication, next.duplication, target));
}

function comparisonRow(before, after, label, key) {
  const delta = after[key] - before[key];
  return el('tr', '', Object.assign(el('th', '', label), { scope: 'row' }),
    el('td', 'number', measured(before[key])), el('td', 'number', measured(after[key])),
    el('td', 'number', badge(signed(delta), changeTone(delta))));
}

function comparisonRows(beforeRole, afterRole, prefix = '') {
  return roleMetrics.map(([label, key]) => comparisonRow(beforeRole, afterRole, prefix + label, key));
}

function branchComparisonTable(before, after, target) {
  const { hasProd, hasTest } = comparisonRoles(before, after);
  const rows = hasProd && hasTest
    ? [...comparisonRows(before.production, after.production, 'Production · '),
      ...comparisonRows(before.test, after.test, 'Test · ')]
    : !hasProd && hasTest
      ? comparisonRows(before.test, after.test, 'Test · ')
      : comparisonRows(before.production, after.production);
  const metrics = table(['Metric', 'Merge base', target, 'Delta'], rows);
  metrics.classList.add('branch-table');
  return disclosure('branch-metrics', el('summary', '', 'Metric comparison'), metrics);
}
