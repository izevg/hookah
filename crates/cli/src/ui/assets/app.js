'use strict';

const vscodeApi = typeof acquireVsCodeApi === 'function' ? acquireVsCodeApi() : null;
const byId = id => document.getElementById(id);
const view = byId('view');
const tabs = [...document.querySelectorAll('[data-tab]')];
const state = {
  tab: 'overview', worktree: null, snapshot: null, worktrees: null,
  scope: 'overall', includeTests: false, sort: 'structural_excess', ascending: false,
  file: null, category: 'All', search: '', onChangedLines: true,
  checks: new Set(), setups: new Map(), fetching: null,
};

function saved(key, value) {
  try {
    if (vscodeApi) {
      const settings = vscodeApi.getState() ?? {};
      return value === undefined ? settings[key] : vscodeApi.setState({ ...settings, [key]: value });
    }
    return value === undefined ? localStorage.getItem(key) : localStorage.setItem(key, value);
  } catch (error) {
    console.debug('Dashboard storage unavailable. Using in-memory settings.', error?.name);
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

function chip(text, active, action, focusKey = text) {
  const node = button(text, action, 'chip');
  node.setAttribute('aria-pressed', active);
  node.dataset.focus = focusKey;
  return node;
}

const empty = text => el('p', 'empty break', text);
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

async function writeClipboard(text) {
  if (vscodeApi) vscodeApi.postMessage({ type: 'hookah:copy', text });
  else await navigator.clipboard.writeText(text);
  notify('Copied');
}

function copy(text) {
  return writeClipboard(text).catch(() => {
    const field = el('textarea', 'toast', text);
    field.readOnly = true;
    field.setAttribute('aria-label', 'Text to copy');
    document.body.append(field);
    field.select();
    field.addEventListener('blur', () => field.remove(), { once: true });
    notify('Press your copy shortcut to copy the selected text');
  });
}

const copyButton = text => button('Copy', () => copy(text));

function stat(label, value, detail, tone = '', action = null) {
  const node = action ? button('', action, 'stat stat-link') : el('div', 'stat');
  node.append(el('span', 'stat-label', label), el('strong', 'stat-value ' + tone, value), el('span', 'caption', detail));
  return node;
}

const reasonRows = reasons => reasons.map(reason => el('p', 'caption break', reason));

function table(headers, rows) {
  const head = headers.map(value => Object.assign(el('th', '', value), { scope: 'col' }));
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
  const active = view.contains(document.activeElement) ? document.activeElement : null;
  const content = ready ? renderTab[state.tab](state.snapshot) : empty('Loading workspace…');
  preserveDisclosures(content);
  view.replaceChildren(content);
  restoreFocus(active);
}

function restoreFocus(active) {
  if (!active) return;
  const next = active.id ? byId(active.id) : [...view.querySelectorAll('[data-focus]')]
    .find(node => node.dataset.focus === active.dataset.focus);
  if (!next) return;
  next.focus({ preventScroll: true });
  if (typeof active.selectionStart === 'number') next.setSelectionRange(active.selectionStart, active.selectionEnd);
}

function selectTab(tab) {
  state.tab = tab;
  saved('hookah.tab', tab);
  render();
  if (tab === 'worktrees') refresh(true);
  if (tab === 'slop' && state.scope === 'branch' && state.snapshot) ensureBranchComparison(state.snapshot);
}

function clearFilters() {
  Object.assign(state, { file: null, category: 'All', search: '', onChangedLines: true });
}

const pending = new Map();
let nextRequestId = 0;

function webviewRequest(path, { method = 'GET', body } = {}) {
  const id = ++nextRequestId;
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error('The Hookah request timed out.')), 25000);
    pending.set(id, { resolve, reject, timer });
    vscodeApi.postMessage({ type: 'hookah:api', id, method, path, body });
  }).finally(() => {
    clearTimeout(pending.get(id)?.timer);
    pending.delete(id);
  });
}

async function request(route, options) {
  if (vscodeApi) return webviewRequest(route, options);
  const response = await fetch(route, options);
  const body = await response.json();
  if (!response.ok) throw new Error(body.error ?? 'Request failed');
  return body;
}

function requestResult(route, options) {
  return request(route, options).then(
    data => ({ ok: true, data }),
    error => ({ ok: false, error: error instanceof Error ? error.message : String(error) }),
  );
}

function showError(error) {
  Object.assign(byId('error'), { hidden: !error, textContent: error?.message ?? '' });
}

async function refresh(force = false) {
  if (state.fetching && !force) return;
  const token = {};
  state.fetching = token;
  const query = state.worktree === null ? '' : '?' + new URLSearchParams({ worktree: state.worktree });
  const [overviewRes, treeRes] = await Promise.all([
    requestResult('/api/overview' + query),
    state.tab === 'worktrees' ? requestResult('/api/worktrees') : { ok: true, data: state.worktrees },
  ]);
  if (state.fetching !== token) return;
  state.fetching = null;
  const failure = !overviewRes.ok ? overviewRes.error : !treeRes.ok ? treeRes.error : null;
  if (failure !== null) { showError(new Error(failure)); return; }
  Object.assign(state, { snapshot: overviewRes.data, worktrees: treeRes.data });
  showError(null);
  render();
  syncBranchAfterRefresh(overviewRes.data);
}

function triggerRefresh() {
  invalidateBranch(state.snapshot?.root);
  refresh(true);
}

function postOptions(worktree) {
  return { method: 'POST', headers: { 'X-Hookah-UI': '1', 'Content-Type': 'application/json' }, body: JSON.stringify({ worktree }) };
}

const post = (route, worktree) => request('/api/' + route, postOptions(worktree));

async function checkNow() {
  const root = state.snapshot?.root;
  if (!root) return;
  state.checks.add(root);
  updateHeader();
  const result = await requestResult('/api/check', postOptions(root));
  if (result.ok) await refresh(true);
  else showError(new Error(result.error));
  state.checks.delete(root);
  updateHeader();
}

async function setupHooks(root) {
  state.setups.set(root, { running: true });
  render();
  const result = await requestResult('/api/setup', postOptions(root));
  if (result.ok) {
    state.setups.set(root, { messages: result.data.messages.length ? result.data.messages : ['Project hooks are up to date.'] });
    await refresh(true);
  } else {
    state.setups.set(root, { messages: [result.error] });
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
      triggerRefresh();
      return;
    }
    if (data?.type !== 'hookah:api:response') return;
    const request = pending.get(data.id);
    if (!request) return;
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
byId('refresh').addEventListener('click', triggerRefresh);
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
