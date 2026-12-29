'use strict';

const vscodeApi = typeof acquireVsCodeApi === 'function' ? acquireVsCodeApi() : null;
const byId = id => document.getElementById(id);
const view = byId('view');
const tabs = [...document.querySelectorAll('[data-tab]')];
const state = {
  tab: 'overview', worktree: null, snapshot: null, worktrees: null,
  scope: 'overall', includeTests: false, sort: 'structural_excess', ascending: false,
  file: null, category: 'All', search: '',
  checks: new Set(), setups: new Map(), fetching: null,
};

function saved(key, value) {
  try {
    if (vscodeApi) {
      const settings = vscodeApi.getState() ?? {};
      return value === undefined ? settings[key] : vscodeApi.setState({ ...settings, [key]: value });
    }
    return value === undefined ? localStorage.getItem(key) : localStorage.setItem(key, value);
  } catch {
    return null;
  }
}

function el(tag, classes, ...children) {
  const node = document.createElement(tag);
  if (classes) node.className = classes;
  node.append(...children);
  return node;
}

function button(text, action, classes = 'button small') {
  const node = el('button', classes, text);
  node.type = 'button';
  node.addEventListener('click', action);
  return node;
}

function chip(text, active, action) {
  const node = button(text, action, 'chip');
  node.setAttribute('aria-pressed', active);
  return node;
}

const empty = text => el('p', 'empty', text);
const badge = (text, tone = '') => el('span', 'pill ' + tone, text);
const code = text => el('code', 'break', text);
const heading = (title, ...actions) => el('div', 'panel-head', el('h2', '', title), ...actions);
const panel = (title, ...children) => el('section', 'panel', heading(title), ...children);
const count = (amount, name) => amount + ' ' + name + (amount === 1 ? '' : 's');
const roleUnits = role => [
  count(role.structural_excess, 'excess unit'),
  count(role.duplicated_lines, 'duplicate line'),
  count(role.review_sites, 'review site'),
].join(' · ');
const evidenceLabel = summary => {
  if (summary == null) return 'Unavailable';
  const prod = summary.production;
  const test = summary.test;
  if (summary.measured_production_files === 0) {
    return summary.measured_test_files > 0 ? 'Test only · ' + roleUnits(test) : 'No measured files';
  }
  return roleUnits(prod);
};
const partialBadge = summary => summary?.partial ? badge('Partial evidence', 'warn') : '';

function standing(status) {
  const labels = { pass: ['Passed', 'good'], fail: [count(status.problems, 'problem'), 'bad'], degraded: ['Skipped', 'warn'] };
  return labels[status.overall] ?? ['Unchecked', ''];
}

function age(ms) {
  if (ms == null) return 'No recorded check';
  const seconds = (Date.now() - ms) / 1000;
  for (const [size, label] of [[86400, 'day'], [3600, 'hour'], [60, 'minute']]) {
    if (seconds >= size) return count(Math.floor(seconds / size), label) + ' ago';
  }
  return 'Just now';
}

let toastTimeout;
function notify(text) {
  const toast = byId('toast');
  Object.assign(toast, { textContent: text, hidden: false });
  clearTimeout(toastTimeout);
  toastTimeout = setTimeout(() => { toast.hidden = true; }, 2200);
}

async function copy(text) {
  try {
    if (vscodeApi) vscodeApi.postMessage({ type: 'hookah:copy', text });
    else await navigator.clipboard.writeText(text);
    notify('Copied');
  } catch {
    const field = el('textarea', 'toast', text);
    field.readOnly = true;
    field.setAttribute('aria-label', 'Text to copy');
    document.body.append(field);
    field.select();
    field.addEventListener('blur', () => field.remove(), { once: true });
    notify('Press your copy shortcut to copy the selected text');
  }
}

const copyButton = text => button('Copy', () => copy(text));

function stat(label, value, detail, tone = '', action = null) {
  const node = action ? button('', action, 'stat stat-link') : el('div', 'stat');
  node.append(el('span', 'stat-label', label), el('strong', 'stat-value ' + tone, value), el('span', 'caption', detail));
  return node;
}

const reasonRows = reasons => reasons.map(reason => el('p', 'caption', reason));

function evidencePanel({ error, summary, reasons, families }) {
  if (error) return panel('Slop evidence', empty(error));
  const totalFindings = summary.total_findings ?? summary.findings_count;
  const testFindings = summary.test?.findings_count ?? 0;
  const findingsDetail = testFindings > 0
    ? summary.findings_count + ' production, ' + testFindings + ' test'
    : 'Production';
  return panel('Slop evidence', partialBadge(summary), ...reasonRows(reasons), el('div', 'kpis',
    stat('Structural excess', String(summary.structural_excess), summary.over_limit_entities + ' over limit'),
    stat('Duplicated lines', String(summary.duplicated_lines), families[1].status),
    stat('Review sites', String(summary.review_sites), families[2].status),
    stat('Findings', String(totalFindings), findingsDetail)));
}

function table(headers, rows) {
  const head = headers.map(value => el('th', '', value));
  return el('div', 'table-wrap', el('table', 'table', el('thead', '', el('tr', '', ...head)), el('tbody', '', ...rows)));
}

function diagnosticKind(line, tools) {
  const message = line.replace(/^.*?:(?:\d+:){0,2}\s+/, '').trim();
  const tagged = /^\[(format|lint|typecheck|architecture|unused|test|mutation|slop)\]/.exec(message);
  if (tagged) return tagged[1];
  if (/^(?:test .+ failed|test suite failed to run)|\bAssertionError:|\bfailed: (?:assert|expected:)/i.test(message)) return 'test';
  return tools.some(tool => tool.kind === 'lint') ? 'lint' : 'test';
}

function toolBadge(project, tool) {
  const { status, tools } = project;
  if (tool.hint) return badge('missing', 'warn');
  const issues = status?.lines.filter(line => !/^\+\d+ more$/.test(line) && diagnosticKind(line, tools) === tool.kind).length;
  if (issues) return badge(count(issues, 'issue'), 'bad');
  if (!status?.check_kinds.includes(tool.kind) || status.standing === 'degraded') return badge('idle');
  return badge('ok', 'good');
}

function toolHealth(projects) {
  const rows = projects.flatMap(project => [...project.tools, ...project.missing].map(tool => {
    const row = el('tr', '', el('td', 'muted', tool.kind), el('td', 'mono break', tool.name), el('td', '', toolBadge(project, tool)));
    row.title = project.root;
    return row;
  }));
  return panel('Tool health', rows.length ? table(['Check', 'Tool', 'Status'], rows) : empty('No configured tools detected.'));
}

function findingLine(line) {
  const match = /^(.+?:\d+(?::\d+)?):\s+(.+)$/.exec(line);
  return match
    ? el('li', '', el('div', 'break', el('code', 'finding-path', match[1]), el('span', 'finding-message', match[2])))
    : el('li', '', code(line));
}

function activeFindings({ status, check }) {
  const lines = [...new Set(status.projects.flatMap(project => [
    ...(project.status?.lines ?? []), project.status?.detail, project.detection_error,
  ]).concat(check.last_error).filter(Boolean))];
  return lines.length
    ? el('section', 'panel', heading('Active findings', copyButton(lines.join('\n'))), el('ul', 'list', ...lines.map(findingLine)))
    : '';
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

const familyTitles = { structural: 'Structural', duplication: 'Duplication', review: 'Review' };
const rate = (value, unit) => value == null ? 'N/A' : value.toFixed(1) + unit;
function family(row) {
  const context = {
    structural: rate(row.context.excess_per_ksloc, ' excess/kSLOC'),
    duplication: rate(row.context.duplicated_fraction == null ? null : row.context.duplicated_fraction * 100, '% of eligible lines'),
    review: rate(row.context.sites_per_ksloc, ' sites/kSLOC'),
  };
  return el('article', 'dimension',
    el('div', 'section-head', el('h3', '', familyTitles[row.family]), badge(row.status, ['incomplete', 'unavailable'].includes(row.status) ? 'warn' : '')),
    el('strong', '', row.summary),
    el('span', 'caption mono', context[row.family]),
    ...reasonRows(row.reasons),
  );
}

function slopScope(data) {
  const choose = scope => {
    state.scope = scope;
    clearFilters();
    render();
  };
  return el('div', 'controls',
    chip('Project (' + (data.slop.overall.files?.length ?? 'N/A') + ')', state.scope === 'overall', () => choose('overall')),
    chip('Changed (' + data.changed_files + ')', state.scope === 'changed', () => choose('changed')),
    data.changed_files === 0 && !data.slop.changed.error ? badge('Clean tree', 'good') : '');
}

function sortBy(key) {
  state.ascending = state.sort === key && !state.ascending;
  state.sort = key;
  render();
}

function hotspotRow(file) {
  const select = button(file.path, () => {
    state.file = file.path;
    render();
    byId('finding-search').focus();
  }, 'file-link mono');
  return el('tr', '', el('td', 'break', select, file.is_test ? el('span', 'caption', ' · test') : '',
    file.status === 'complete' ? '' : badge(file.status, file.status === 'incomplete' ? 'warn' : '')),
    ...['structural_excess', 'duplicated_lines', 'review_sites', 'sloc', 'max_cc', 'findings']
      .map(key => el('td', 'number', String(file[key] ?? 'N/A'))));
}

function hotspots(files) {
  const columns = [['Excess', 'structural_excess'], ['Duplicate lines', 'duplicated_lines'],
    ['Review sites', 'review_sites'], ['SLOC', 'sloc'], ['Max CC', 'max_cc'], ['Findings', 'findings']];
  const arrow = state.ascending ? ' ↑' : ' ↓';
  const headers = columns.map(([label, key]) => button(key === state.sort ? label + arrow : label, () => sortBy(key), 'sort'));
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
  return panel('Hotspots', controls, rows.length ? table(['File', ...headers], rows.map(hotspotRow)) : empty('No files in this scope.'));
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

function explorer(findings) {
  const results = el('div', 'findings');
  const search = el('input', 'search');
  search.type = 'search';
  search.id = 'finding-search';
  search.placeholder = 'Search findings…';
  search.setAttribute('aria-label', 'Search findings');
  search.value = state.search;
  const update = () => {
    state.search = search.value;
    const query = state.search.toLowerCase();
    const rows = findings.filter(finding =>
      (!state.file || finding.path === state.file) &&
      (state.category === 'All' || category(finding.rule) === state.category) &&
      [finding.path, finding.rule, finding.message].join(' ').toLowerCase().includes(query));
    results.replaceChildren(rows.length ? el('ul', 'list', ...rows.map(explorerRow)) : empty('No matching findings.'));
  };
  search.addEventListener('input', update);
  const filters = categories.map(label => chip(label, state.category === label, () => {
    state.category = label;
    render();
  }));
  if (state.file) filters.push(button('Clear file · ' + state.file, () => { state.file = null; render(); }, 'file-link mono'));
  update();
  return panel('Findings explorer', search, el('div', 'controls', ...filters), results);
}

function slop(data) {
  const report = data.slop[state.scope];
  const controls = slopScope(data);
  if (report.error) return el('div', 'view-grid', controls, panel('Analysis unavailable', empty(report.error)));
  const shown = new Set(report.families.flatMap(row => row.reasons));
  return el('div', 'view-grid', controls, partialBadge(report.summary),
    ...reasonRows(report.reasons.filter(reason => !shown.has(reason))),
    el('div', 'dimensions', ...report.families.map(family)),
    el('div', 'slop-details view-grid', hotspots(report.files), explorer(data.slop.finding_details[state.scope])));
}

function inspect(path) {
  const tree = state.worktrees?.find(row => row.path === path);
  Object.assign(state, { worktree: tree?.current ? null : path, fetching: null, snapshot: null });
  clearFilters();
  selectTab('overview');
  refresh();
}

function worktreeRow(row) {
  const [label, tone] = standing(row);
  const details = el('div', 'break', el('h3', '', row.name, row.current ? ' · Current' : ''),
    el('div', 'caption mono', row.branch ?? 'Detached or non-Git'),
    el('div', 'controls', badge(row.running ? 'Checking…' : label, row.running ? 'info' : tone),
      badge(count(row.changed_files, 'changed file')), badge(evidenceLabel(row.diff_slop)), partialBadge(row.diff_slop)));
  details.title = row.path;
  return el('li', 'worktree-row', details, button('Inspect', () => inspect(row.path)));
}

function worktrees(rows) {
  const total = predicate => String(rows.filter(predicate).length);
  const totals = el('div', 'worktree-stats', stat('Total', String(rows.length), 'worktrees'),
    stat('Passing', total(row => row.overall === 'pass'), 'latest record', 'good'),
    stat('Failing', total(row => row.overall === 'fail'), 'latest record', 'bad'),
    stat('Dirty diffs', total(row => row.changed_files > 0), 'worktrees with changes', 'warn'));
  return el('div', 'view-grid', totals, panel('Repository worktrees', el('ul', 'list', ...rows.map(worktreeRow))));
}

const hookStatus = { ok: ['Configured', 'good'], missing: ['Project hooks missing', 'warn'], user: ['User hooks required', 'info'] };
function hookRow(agent) {
  return el('li', 'hook-row',
    el('div', 'break', el('h3', '', agent.harness), badge(...hookStatus[agent.status]),
      agent.user_command ? el('p', 'caption', code(agent.user_command)) : ''),
    agent.user_command ? copyButton(agent.user_command) : '',
  );
}

function hooks(data) {
  const setup = state.setups.get(data.root);
  const action = button(setup?.running ? 'Setting up…' : 'Setup project hooks', () => setupHooks(data.root));
  action.disabled = Boolean(setup?.running) || !data.agents.some(agent => agent.status === 'missing');
  const messages = setup?.messages?.length ? el('pre', '', setup.messages.join('\n')) : '';
  if (messages) messages.setAttribute('role', 'status');
  const list = data.agents.length ? el('ul', 'list', ...data.agents.map(hookRow)) : empty('No installed agents detected.');
  return el('section', 'panel', heading('Agent hooks', action), list, messages);
}

function missingTools(projects) {
  const tools = projects.flatMap(project => project.missing);
  const unique = [...new Map(tools.map(tool => [tool.name + ':' + tool.hint, tool])).values()];
  const rows = unique.map(tool => el('li', '',
    el('div', 'break', el('h3', '', tool.name), code(tool.hint)), copyButton(tool.hint),
  ));
  return panel('Missing tools', rows.length ? el('ul', 'list', ...rows) : empty('No missing tools reported.'));
}

function slopConfig(config) {
  const values = [['Mode', config.slop_mode], ['Profile', config.slop_profile], ['Source', config.slop_source ?? 'Built-in defaults']];
  const entries = values.flatMap(([label, value]) => [el('dt', '', label), el('dd', '', code(value))]);
  const files = config.files.length ? el('ul', 'list config-files', ...config.files.map(path => el('li', '', code(path)))) : empty('No config files in effect.');
  return panel('Slop configuration', el('dl', 'config', ...entries), files);
}

function setupView(data) {
  const t3 = el('section', 'panel', heading('T3 Code integration', copyButton(data.t3_snippet)),
    el('p', 'caption', 'Add this action to t3.json or run ', code('hookah ui --install-t3'), ' from the project.'),
    el('pre', '', data.t3_snippet));
  return el('div', 'setup-grid view-grid',
    el('div', 'view-grid', hooks(data), missingTools(data.status.projects)),
    el('div', 'view-grid', slopConfig(data.config), t3));
}

const renderTab = { overview, slop, worktrees: () => worktrees(state.worktrees), setup: setupView };

function updateHeader() {
  const { name, root, branch, status, check } = state.snapshot ?? {};
  byId('name').textContent = name ?? 'Dashboard';
  byId('name').title = root ?? '';
  byId('branch').textContent = branch ?? 'Detached or non-Git';
  byId('branch').hidden = !status;
  byId('standing').hidden = !status;
  if (status) byId('standing').replaceChildren(badge(...standing(status)));
  byId('sibling').hidden = state.worktree == null;
  updateCheck(Boolean(check?.running || state.checks.has(root)), Boolean(root));
}

function updateCheck(running, ready) {
  const button = byId('check');
  button.disabled = !ready || running;
  button.querySelector('.play').hidden = running;
  button.querySelector('.spinner').hidden = !running;
  byId('check-label').textContent = running ? 'Checking…' : 'Check now';
}

function render() {
  updateHeader();
  for (const tab of tabs) {
    if (tab.dataset.tab === state.tab) tab.setAttribute('aria-current', 'page');
    else tab.removeAttribute('aria-current');
  }
  const ready = state.tab === 'worktrees' ? state.worktrees : state.snapshot;
  const search = document.activeElement?.id === 'finding-search' ? document.activeElement : null;
  view.replaceChildren(ready ? renderTab[state.tab](state.snapshot) : empty('Loading workspace…'));
  const newSearch = byId('finding-search');
  if (search && newSearch) {
    newSearch.focus();
    newSearch.setSelectionRange(search.selectionStart, search.selectionEnd);
  }
}

function selectTab(tab) {
  state.tab = tab;
  saved('hookah.tab', tab);
  render();
  if (tab === 'worktrees') refresh(true);
}

function clearFilters() {
  Object.assign(state, { file: null, category: 'All', search: '' });
}

const pending = new Map();
let nextRequestId = 0;

function webviewRequest(path, { method = 'GET', body } = {}) {
  return new Promise((resolve, reject) => {
    const id = ++nextRequestId;
    const timer = setTimeout(() => {
      pending.delete(id);
      reject(new Error('The Hookah request timed out.'));
    }, 25000);
    pending.set(id, { resolve, reject, timer });
    try {
      vscodeApi.postMessage({ type: 'hookah:api', id, method, path, body });
    } catch (error) {
      clearTimeout(timer);
      pending.delete(id);
      reject(error);
    }
  });
}

async function request(route, options) {
  if (vscodeApi) return webviewRequest(route, options);
  const response = await fetch(route, options);
  const body = await response.json();
  if (!response.ok) throw new Error(body.error ?? 'Request failed');
  return body;
}

function showError(error) {
  const banner = byId('error');
  Object.assign(banner, { hidden: !error, textContent: error?.message ?? '' });
}

async function refresh(force = false) {
  if (state.fetching && !force) return;
  const worktree = state.worktree;
  const token = {};
  state.fetching = token;
  const query = worktree === null ? '' : '?' + new URLSearchParams({ worktree });
  try {
    const overviewData = request('/api/overview' + query);
    const treeData = state.tab === 'worktrees' ? request('/api/worktrees') : state.worktrees;
    const [snapshot, rows] = await Promise.all([overviewData, treeData]);
    if (state.fetching !== token) return;
    Object.assign(state, { snapshot, worktrees: rows });
    showError(null);
    render();
  } catch (error) {
    if (state.fetching === token) showError(error);
  } finally {
    if (state.fetching === token) state.fetching = null;
  }
}

function post(route, worktree) {
  return request('/api/' + route, {
    method: 'POST',
    headers: { 'X-Hookah-UI': '1', 'Content-Type': 'application/json' },
    body: JSON.stringify({ worktree }),
  });
}

async function checkNow() {
  const root = state.snapshot?.root;
  if (!root) return;
  state.checks.add(root);
  updateHeader();
  try {
    await post('check', root);
    await refresh(true);
  } catch (error) {
    showError(error);
  } finally {
    state.checks.delete(root);
    updateHeader();
  }
}

async function setupHooks(root) {
  state.setups.set(root, { running: true });
  render();
  try {
    const result = await post('setup', root);
    state.setups.set(root, { messages: result.messages.length ? result.messages : ['Project hooks are up to date.'] });
    await refresh(true);
  } catch (error) {
    state.setups.set(root, { messages: [error.message] });
  }
  render();
}

const systemTheme = matchMedia('(prefers-color-scheme: dark)');
function theme() {
  return document.documentElement.dataset.theme ?? (systemTheme.matches ? 'dark' : 'light');
}

const storedTheme = saved('hookah.theme');
let explicitTheme = storedTheme === 'dark' || storedTheme === 'light';
if (explicitTheme) document.documentElement.dataset.theme = storedTheme;
if (vscodeApi) {
  const syncTheme = () => {
    if (explicitTheme) return;
    const classes = document.body.classList;
    if (classes.contains('vscode-light') || classes.contains('vscode-high-contrast-light')) {
      document.documentElement.dataset.theme = 'light';
    } else if (classes.contains('vscode-dark') || classes.contains('vscode-high-contrast')) {
      document.documentElement.dataset.theme = 'dark';
    }
  };
  syncTheme();
  new MutationObserver(syncTheme).observe(document.body, { attributes: true, attributeFilter: ['class'] });

  window.addEventListener('message', ({ data }) => {
    if (data?.type === 'hookah:refresh') {
      refresh(true);
      return;
    }
    if (data?.type !== 'hookah:api:response') return;
    const request = pending.get(data.id);
    if (!request) return;
    clearTimeout(request.timer);
    pending.delete(data.id);
    if (data.ok) request.resolve(data.data);
    else request.reject(new Error(data.error ?? 'Request failed'));
  });
}
byId('theme').addEventListener('click', () => {
  const next = theme() === 'dark' ? 'light' : 'dark';
  explicitTheme = true;
  document.documentElement.dataset.theme = next;
  saved('hookah.theme', next);
});
const previousTab = saved('hookah.tab');
if (tabs.some(tab => tab.dataset.tab === previousTab)) state.tab = previousTab;
for (const tab of tabs) tab.addEventListener('click', () => selectTab(tab.dataset.tab));
byId('refresh').addEventListener('click', () => refresh(true));
byId('check').addEventListener('click', checkNow);
byId('back').addEventListener('click', () => inspect(null));

function visibility() {
  const live = byId('live');
  live.dataset.paused = String(document.hidden);
  live.lastElementChild.textContent = document.hidden ? 'Paused' : 'Live';
  if (!document.hidden) refresh();
}

document.addEventListener('visibilitychange', visibility);
setInterval(() => { if (!document.hidden) refresh(); }, 5000);
visibility();
