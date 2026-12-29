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

const comparisonMetrics = [
  ['Structural excess', 'structural_excess'], ['Over-limit entities', 'over_limit_entities'],
  ['Duplicated lines', 'duplicated_lines'], ['Review sites', 'review_sites'], ['Findings', 'total_findings'],
];
const signed = value => (value > 0 ? '+' : '') + value;
const changeTone = value => value > 0 ? 'bad' : value < 0 ? 'good' : '';

function direction(deltas, partial) {
  if (partial) return badge('Partial comparison', 'warn');
  const higher = deltas.some(delta => delta > 0);
  const lower = deltas.some(delta => delta < 0);
  if (higher && lower) return badge('Mixed changes', 'warn');
  if (higher) return badge('Regressed', 'bad');
  if (lower) return badge('Improved', 'good');
  return badge('No change');
}

function comparisonKpis(before, after) {
  const deltas = comparisonMetrics.map(([, key]) => after[key] - before[key]);
  const cards = [0, 2, 3].map(index => {
    const [name, key] = comparisonMetrics[index];
    return stat(name, signed(deltas[index]), before[key] + ' → ' + after[key], changeTone(deltas[index]));
  });
  return el('section', 'branch-impact',
    heading('Evidence change', direction(deltas, before.partial || after.partial)),
    el('div', 'impact-grid', ...cards));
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

function branchComparisonTable(before, after, target) {
  const rows = comparisonMetrics.map(([label, key]) => comparisonRow(before, after, label, key));
  const metrics = table(['Metric', 'Merge base', target, 'Delta'], rows);
  metrics.classList.add('branch-table');
  return disclosure('branch-metrics', el('summary', '', 'Metric comparison'), metrics);
}
