'use strict';

const familyTitles = { structural: 'Structural', duplication: 'Duplication', review: 'Review' };
const axes = [['cc', 'CC'], ['nesting', 'Nesting'], ['arity', 'Arity'],
  ['function_sloc', 'Fn SLOC'], ['file_sloc', 'File SLOC']];
const rate = (value, unit) => value == null ? 'N/A' : value.toFixed(1) + unit;
const percent = fraction => fraction == null ? null : fraction * 100;
const measured = value => String(value ?? 'N/A');
const familyContexts = families => Object.fromEntries(families.map(row => [row.family, row.context]));

function disclosure(key, summary, ...children) {
  const node = el('details', 'coverage', summary, ...children);
  node.dataset.disclosure = key;
  summary.dataset.focus = key;
  return node;
}

function preserveDisclosures(content) {
  const previous = new Map([...view.querySelectorAll('details[data-disclosure]')]
    .map(detail => [detail.dataset.disclosure, detail.open]));
  for (const detail of content.querySelectorAll('details[data-disclosure]')) {
    if (previous.has(detail.dataset.disclosure)) detail.open = previous.get(detail.dataset.disclosure);
  }
}

function meter(label, value, tone = value === 0 ? 'good' : value < 10 ? 'warn' : 'bad') {
  if (value == null) return '';
  const node = el('div', 'meter ' + tone, el('span', 'meter-fill'));
  node.setAttribute('role', 'progressbar');
  node.setAttribute('aria-label', label);
  node.setAttribute('aria-valuemin', '0');
  node.setAttribute('aria-valuemax', '100');
  node.setAttribute('aria-valuenow', value);
  node.style.setProperty('--value', value + '%');
  return node;
}

function familyStatus(row) {
  return row.status === 'complete' ? '' : badge(row.status, ['incomplete', 'unavailable'].includes(row.status) ? 'warn' : '');
}

function familyHeader(row, value) {
  return el('div', 'section-head',
    el('div', 'controls', el('h3', '', familyTitles[row.family]), familyStatus(row)),
    el('strong', 'family-rate mono', value));
}

function axisTable(metrics) {
  const rows = axes.map(([key, name]) => {
    const { over_limit, p90, max, excess } = metrics[key];
    return el('tr', '', Object.assign(el('th', '', name), { scope: 'row' }),
      ...[over_limit, p90, max, excess].map(value => el('td', 'number', measured(value))));
  });
  const node = table(['Axis', 'Over', 'P90', 'Max', 'Excess'], rows);
  node.classList.add('axis-table');
  node.querySelector('table').setAttribute('aria-label', 'Structural axes');
  return node;
}

function structural(row) {
  const ctx = row.context;
  const value = percent(ctx.over_limit_fraction);
  return [
    familyHeader(row, rate(value, '% over limit')),
    structuralGauges(ctx, row.extensive.over_limit_entities, value),
    el('p', 'caption', ctx.functions + ' functions across ' + count(ctx.files, 'file')),
    el('p', 'caption', 'CC p50 ' + measured(ctx.cc_p50) + ' / p90 ' + measured(ctx.cc_p90) + ' / max ' + measured(ctx.cc_max)),
    el('p', 'caption', rate(ctx.excess_per_ksloc, ' excess/kSLOC')),
    axisTable(ctx.metrics),
  ];
}

function structuralGauges(context, over, value) {
  if (value == null) return '';
  const population = context.functions + context.files;
  const gauge = (label, amount, pct, tone) => el('div', 'structural-gauge',
    el('span', 'caption', label), el('strong', 'mono', measured(amount)), meter(label, pct, tone));
  return el('div', 'structural-gauges',
    gauge('Measured entities', population, 100, 'info'),
    gauge('Entities over limit', over, value));
}

function cloneMix(exact, parameterized) {
  const exactShare = exact / (exact + parameterized) * 100;
  const split = el('div', 'clone-mix', el('span', 'clone-exact'), el('span', 'clone-parameterized'));
  split.style.setProperty('--exact', exactShare + '%');
  split.setAttribute('aria-hidden', 'true');
  return split;
}

function duplication(row) {
  const { exact_lines: exact, parameterized_lines: parameterized, clone_groups: groups, duplicated_lines: lines } = row.extensive;
  const value = percent(row.context.duplicated_fraction);
  return [
    familyHeader(row, rate(value, '%')),
    el('div', 'dup-measure', metricRing('Duplicated eligible lines', row.context.duplicated_fraction, value >= 10 ? 'bad' : value > 0 ? 'warn' : 'good'),
      el('div', 'dup-counts', el('p', 'caption', count(lines, 'duplicated line')), el('p', 'caption', count(groups, 'clone group')),
        meter('Share of eligible lines duplicated', value))),
    lines > 0 && exact + parameterized > 0 ? cloneMix(exact, parameterized) : '',
    el('div', 'clone-legend',
      el('span', 'caption exact-key', exact + ' exact'),
      el('span', 'caption parameterized-key', parameterized + ' parameterized')),
    el('p', 'caption', row.context.eligible_lines + ' eligible lines'),
  ];
}

function review(row) {
  const { handlers, placeholders, suppressions, comment_spans, suppression_affected_lines } = row.extensive;
  const categories = [
    ['Handlers', handlers], ['Placeholders', placeholders], ['Suppressions', suppressions],
    ['Comments', comment_spans], ['Advisory', row.context.advisory_comments],
  ];
  const counts = categories.filter(([, value]) => value > 0).map(([label, value]) => badge(label + ' ' + value));
  return [
    familyHeader(row, rate(row.context.sites_per_ksloc, ' / kSLOC')),
    counts.length ? el('div', 'controls', ...counts) : el('p', 'caption', 'No review sites'),
    suppression_affected_lines > 0 ? el('p', 'caption', count(suppression_affected_lines, 'line') + ' affected by suppressions') : '',
    el('p', 'caption', row.context.sloc + ' source lines'),
  ];
}

const familyContent = { structural, duplication, review };
function family(row) {
  return el('article', 'dimension', ...familyContent[row.family](row), ...reasonRows(row.reasons));
}

function reportDetails(report, findings, changedLines = null) {
  const shown = new Set(report.families.flatMap(row => row.reasons));
  return [
    ...reasonRows(report.reasons.filter(reason => !shown.has(reason))),
    el('div', 'dimensions native-families', ...report.families.map(family)),
    externalAnalyzers(report.external),
    el('div', 'slop-details view-grid', hotspots(report.files), explorer(findings, changedLines)),
  ];
}

const analyzerStatus = {
  pass: ['ok', 'good'], ok: ['ok', 'good'], fail: ['fail', 'bad'], skipped: ['skipped', ''],
  unavailable: ['unavailable', 'warn'], error: ['error', 'warn'], timeout: ['timeout', 'warn'],
};

function analyzerRules(findings) {
  const counts = new Map();
  for (const line of findings) {
    const rule = /\[([\w./:-]+)\]$/.exec(line)?.[1];
    if (rule) counts.set(rule, (counts.get(rule) ?? 0) + 1);
  }
  if (counts.size === 0) return '';
  return el('div', 'controls', el('span', 'caption', 'Listed rules'),
    ...Array.from(counts, ([rule, amount]) => badge(rule + ' (' + amount + ')')));
}

function analyzerFindings(entry, index) {
  if (!entry.findings.length) return '';
  const list = entry.findings.map(line => el('li', '', code(line),
    /^\+\d+ more$/.test(line) ? '' : copyButton(line)));
  return disclosure('analyzer-' + entry.engine + '-' + index,
    el('summary', '', entry.engine + ' findings'), el('ul', 'list', ...list));
}

function analyzer(entry, index) {
  const score = entry.health_score;
  const health = score == null ? '' : el('div', 'analyzer-health',
    el('span', 'caption mono', 'Health ' + score + '/100'),
    meter(entry.engine + ' health score', score, score >= 80 ? 'good' : score >= 50 ? 'warn' : 'bad'));
  return el('article', 'dimension',
    el('div', 'section-head', el('h3', '', entry.engine), badge(...(analyzerStatus[entry.status] ?? [entry.status, 'warn']))),
    health, el('p', 'caption', count(entry.findings_count, 'finding')),
    entry.detail ? el('p', 'caption', entry.detail) : '',
    analyzerRules(entry.findings), analyzerFindings(entry, index));
}

const isCount = value => typeof value === 'number' && Number.isSafeInteger(value) && value >= 0;
const isHealthScore = value => value === null || (isCount(value) && value <= 100);
const isStringList = value => Array.isArray(value) && value.every(line => typeof line === 'string');
const isPlainObject = value => Boolean(value) && typeof value === 'object' && !Array.isArray(value);

function validAnalyzer(entry) {
  if (!isPlainObject(entry)) return false;
  const { engine, status, health_score: score, findings_count: total, findings, detail } = entry;
  const headerOk = typeof engine === 'string' && engine.trim() !== '' && typeof status === 'string' && Object.hasOwn(analyzerStatus, status);
  const bodyOk = isHealthScore(score) && isCount(total) && isStringList(findings);
  return headerOk && bodyOk && (detail === null || typeof detail === 'string');
}

function externalAnalyzers(entries) {
  if (!Array.isArray(entries)) return '';
  const valid = entries.filter(validAnalyzer);
  return valid.length ? panel('External analyzers', el('div', 'dimensions', ...valid.map(analyzer))) : '';
}

function evidencePanel({ error, summary, reasons, families }) {
  const branch = button('Branch diff', () => {
    state.scope = 'branch';
    clearFilters();
    selectTab('slop');
    ensureBranchComparison(state.snapshot);
    byId('base-ref')?.focus();
  });
  if (error) return el('section', 'panel', heading('Slop evidence', branch),
    empty(error + ' Use Refresh to retry the analysis.'));
  const cx = familyContexts(families);
  return el('section', 'panel', heading('Slop evidence', branch), partialBadge(summary), ...reasonRows(reasons), el('div', 'kpis',
    stat('Structural excess', measured(summary.structural_excess), rate(percent(cx.structural.over_limit_fraction), '% over limit')),
    stat('Duplicated lines', measured(summary.duplicated_lines), rate(percent(cx.duplication.duplicated_fraction), '% of eligible lines')),
    stat('Review sites', measured(summary.review_sites), rate(cx.review.sites_per_ksloc, ' sites/kSLOC')),
    stat('Findings', measured(summary.total_findings), summary.production.findings_count + ' production · ' + summary.test.findings_count + ' test')));
}

function slopScope(data) {
  const choose = scope => {
    state.scope = scope;
    clearFilters();
    render();
    if (scope === 'branch') ensureBranchComparison(data);
  };
  const scopes = el('div', 'controls scope-chips',
    chip('Project (' + (data.slop.overall.selection?.total_files ?? 'N/A') + ')', state.scope === 'overall', () => choose('overall'), 'scope-project'),
    chip('Branch', state.scope === 'branch', () => choose('branch'), 'scope-branch'),
    chip('Changed (' + data.changed_files + ')', state.scope === 'changed', () => choose('changed'), 'scope-changed'));
  scopes.setAttribute('role', 'group');
  scopes.setAttribute('aria-label', 'Evidence scope');
  return el('div', 'controls scope-bar', scopes, data.changed_files === 0 && !data.slop.changed.error ? badge('Clean tree', 'good') : '');
}

function sortBy(key) {
  state.ascending = state.sort === key && !state.ascending;
  state.sort = key;
  render();
}

const hotspotColumns = [['Excess', 'structural_excess'], ['Dup', 'duplicated_lines'],
  ['Review', 'review_sites'], ['SLOC', 'sloc'], ['CC', 'max_cc'], ['Issues', 'findings']];

function hotspotRow(file) {
  const select = button(file.path, () => {
    state.file = file.path;
    render();
    byId('finding-search')?.focus();
  }, 'file-link mono');
  return el('tr', '', el('td', 'break', select, file.is_test ? el('span', 'caption', ' · test') : '',
    file.status === 'complete' ? '' : badge(file.status, file.status === 'incomplete' ? 'warn' : '')),
    ...hotspotColumns.map(([, key]) => el('td', 'number', measured(file[key]))));
}

function hotspotTable(rows) {
  const arrow = state.ascending ? ' ↑' : ' ↓';
  const headers = hotspotColumns.map(([label, key]) => {
    const sort = button(key === state.sort ? label + arrow : label, () => sortBy(key), 'sort');
    sort.dataset.focus = 'sort-' + key;
    return sort;
  });
  const list = table(['File', ...headers], rows.map(hotspotRow));
  list.classList.add('hotspot-table');
  list.querySelectorAll('th')[hotspotColumns.findIndex(([, key]) => key === state.sort) + 1]
    .setAttribute('aria-sort', state.ascending ? 'ascending' : 'descending');
  return list;
}

function hotspots(files) {
  const toggle = value => { state.includeTests = value; render(); };
  const controls = el('div', 'controls', chip('Production only', !state.includeTests, () => toggle(false)),
    chip('Include tests', state.includeTests, () => toggle(true)));
  const rows = files.filter(file => state.includeTests || !file.is_test);
  const rankTie = (a, b) => {
    for (const key of ['structural_excess', 'duplicated_lines', 'review_sites', 'findings', 'sloc']) {
      if (b[key] !== a[key]) return b[key] - a[key];
    }
    return Number(a.path > b.path) - Number(a.path < b.path);
  };
  const compareRows = (a, b) => {
    const x = a[state.sort];
    const y = b[state.sort];
    if (x == null || y == null) return x === y ? rankTie(a, b) : Number(x == null) - Number(y == null);
    return x !== y ? (state.ascending ? 1 : -1) * (x - y) : rankTie(a, b);
  };
  rows.sort(compareRows);
  return panel('Hotspots', controls, rows.length ? hotspotTable(rows) : empty(files.length
    ? 'No production files. Choose Include tests to inspect test files.'
    : 'No analyzed files in this scope. Choose another scope to inspect its files.'));
}

const categories = ['All', 'complexity', 'duplication', 'comments', 'escapes', 'other'];
const complexityRules = new Set(['slop/complexity', 'slop/nesting', 'slop/function-size', 'slop/param-bloat', 'slop/file-size']);
function category(rule) {
  if (complexityRules.has(rule)) return 'complexity';
  if (rule === 'slop/duplication') return 'duplication';
  if (rule?.startsWith('slop/comment-')) return 'comments';
  if (rule?.startsWith('slop/ui-') || ['slop/escape-hatch', 'slop/swallowed-error'].includes(rule)) return 'escapes';
  return 'other';
}

function explorerRow(finding) {
  const path = finding.path + (finding.line ? ':' + finding.line : '');
  const rule = finding.rule ?? '';
  const text = path + ': ' + finding.message + (rule ? ' [' + rule + ']' : '');
  return el('li', '', el('div', 'break', el('code', 'finding-path', path),
    el('span', 'finding-message', finding.message), el('code', 'caption', rule)), copyButton(text));
}

function lineFilter(findings, changed) {
  if (changed === null) return '';
  const choose = value => { state.onChangedLines = value; render(); };
  const filters = el('div', 'controls',
    chip('On changed lines (' + changed.length + ')', state.onChangedLines, () => choose(true), 'findings-changed'),
    chip('All findings (' + findings.length + ')', !state.onChangedLines, () => choose(false), 'findings-all'));
  filters.setAttribute('role', 'group');
  filters.setAttribute('aria-label', 'Finding lines');
  return filters;
}

function explorer(findings, changedLines = null) {
  const results = el('div', 'findings');
  const changed = changedLines === null ? null : findings.filter(finding => isChangedLine(finding, changedLines));
  const available = state.onChangedLines && changed !== null ? changed : findings;
  const search = el('input', 'search');
  search.type = 'search';
  search.id = 'finding-search';
  search.placeholder = 'Search findings…';
  const label = el('label', 'field-label', 'Search findings');
  label.htmlFor = search.id;
  search.value = state.search;
  const update = () => {
    state.search = search.value;
    const query = state.search.toLowerCase();
    const rows = available.filter(finding =>
      (!state.file || finding.path === state.file) &&
      (state.category === 'All' || category(finding.rule) === state.category) &&
      [finding.path, finding.rule, finding.message].join(' ').toLowerCase().includes(query));
    results.replaceChildren(rows.length ? el('ul', 'list', ...rows.map(explorerRow)) : empty(available.length
      ? 'No matching findings. Change the search or filters.'
      : changed !== null && state.onChangedLines
        ? 'No findings on changed lines. Choose All findings to inspect the touched files.'
        : 'No findings in this scope. Choose another scope to inspect its evidence.'));
  };
  search.addEventListener('input', update);
  const filters = categories.map(label => chip(label, state.category === label, () => {
    state.category = label;
    render();
  }));
  if (state.file) filters.push(button('Clear file · ' + state.file, () => { state.file = null; render(); }, 'file-link mono'));
  update();
  return panel('Findings explorer', lineFilter(findings, changed), label, search,
    el('div', 'controls', ...filters), results);
}

function slop(data) {
  const controls = slopScope(data);
  if (state.scope === 'branch') return el('div', 'view-grid', controls, branchView(data));
  const report = data.slop[state.scope];
  if (report.error) return el('div', 'view-grid', controls, panel('Analysis unavailable',
    empty(report.error + ' Use Refresh to retry the analysis.')));
  return el('div', 'view-grid', controls, partialBadge(report.summary),
    ...reportDetails(report, data.slop.finding_details[state.scope]));
}

function overview(data) {
  const { status, agents, slop, changed_files: changed } = data;
  const [label, tone] = standing(status);
  const tools = status.projects.reduce((sum, project) => sum + project.tools.length, 0);
  const missing = status.projects.flatMap(project => project.missing).length;
  const ready = agents.filter(agent => agent.status === 'ok').length;
  const kpis = el('div', 'kpis',
    stat('Checks', label, age(status.at_ms), tone),
    stat('Changed evidence', count(changed, 'changed file'),
      evidenceLabel(slop.changed.summary) + (slop.changed.partial ? ' · Partial evidence' : ''), slop.changed.partial ? 'warn' : ''),
    stat('Tools', count(tools, 'active tool'), count(missing, 'missing tool'), missing ? 'warn' : ''),
    stat('Agent Hooks', ready + ' / ' + agents.length, count(agents.length - ready, 'hook') + ' to configure', '', () => selectTab('setup')),
  );
  return el('div', 'view-grid',
    el('div', 'hero', evidencePanel(slop.overall), kpis),
    el('div', 'overview-details view-grid', toolHealth(status.projects), activeFindings(data)),
  );
}
