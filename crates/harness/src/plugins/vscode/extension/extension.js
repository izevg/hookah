'use strict';

const { spawn } = require('node:child_process');
const { request } = require('node:http');
const { randomBytes } = require('node:crypto');

const VIEW = 'hookah.dashboard', OPEN = 'hookah.openDashboard';
const CHECK = 'hookah.checkChanged', REFRESH = 'hookah.refresh';
const HOST = '127.0.0.1';
const POLL_MS = 10_000, CHECK_POLL_MS = 1000, HTTP_TIMEOUT_MS = 20_000;
const validPort = port => Number.isInteger(port) && port > 0 && port <= 65535;

function parsePort(line) {
  const match = /^hookah ui: http:\/\/127\.0\.0\.1:(\d{1,5})\r?$/.exec(line);
  const port = match && Number(match[1]);
  return validPort(port) ? port : null;
}

function isApiRequest(method, path, body) {
  if (body !== undefined && (method !== 'POST' || typeof body !== 'string')) return false;
  if ((method !== 'GET' && method !== 'POST') ||
      typeof path !== 'string' || /[^!-~]|[#\\]/.test(path)) return false;
  return /^\/api\/[A-Za-z0-9_-]+(?:\/[A-Za-z0-9_-]+)*$/.test(path.split('?', 1)[0]);
}

function loopback(port, method, path, body) {
  if (!validPort(port)) return Promise.reject(new Error('The Hookah server is unavailable.'));
  return new Promise((resolve, reject) => {
    const headers = { Host: HOST + ':' + port };
    if (method === 'POST') Object.assign(headers, {
      'X-Hookah-UI': '1', 'Content-Type': 'application/json',
      'Content-Length': Buffer.byteLength(body ?? ''),
    });
    const req = request({ hostname: HOST, port, method, path, headers, agent: false }, response => {
      let text = '';
      response.setEncoding('utf8');
      response.on('data', chunk => { text += chunk; });
      response.on('error', reject);
      response.on('end', () => resolve({ status: response.statusCode, text }));
    });
    const timer = setTimeout(() => req.destroy(new Error('The Hookah request timed out.')), HTTP_TIMEOUT_MS);
    req.on('error', reject);
    req.on('close', () => clearTimeout(timer));
    req.end(body);
  });
}

async function bridgeApi(port, { id, method, path, body }) {
  const type = 'hookah:api:response';
  const fail = (status, error) => ({ type, id, ok: false, status, data: null, error });
  if (!isApiRequest(method, path, body)) return fail(400, 'Invalid Hookah API request.');
  if (!validPort(port)) return fail(503, 'The Hookah server is unavailable.');
  try {
    const { status, text } = await loopback(port, method, path, body);
    const data = JSON.parse(text);
    const ok = status >= 200 && status < 300;
    return { type, id, ok, status, data, error: ok ? null : data?.error ?? 'Hookah API request failed.' };
  } catch (error) {
    return fail(502, error.message);
  }
}

function renderDashboard(html, css, js, nonce) {
  const stylesheet = '<link rel="stylesheet" href="/style.css">';
  const script = '<script src="/app.js" defer></script>';
  if (!html.includes('<head>') || !html.includes(stylesheet) || !html.includes(script) || !html.includes('</body>') ||
      /<\/style/i.test(css) || /<\/script/i.test(js)) {
    throw new Error('The Hookah dashboard assets do not match the extension.');
  }
  const policy = "default-src 'none'; style-src 'unsafe-inline'; script-src 'nonce-" + nonce + "'";
  const meta = '<meta http-equiv="Content-Security-Policy" content="' + policy + '">';
  return html.replace('<head>', '<head>\n  ' + meta)
    .replace(stylesheet, () => '<style>' + css + '</style>')
    .replace(script, '')
    .replace('</body>', () => '<script nonce="' + nonce + '">' + js + '</script>\n</body>');
}

const SHARED_COUNTERS = ['structural_excess', 'over_limit_entities', 'duplicated_lines', 'review_sites', 'findings_count'];
const SUMMARY_COUNTERS = [...SHARED_COUNTERS, 'total_findings', 'measured_production_files', 'measured_test_files'];
const ROLE_COUNTERS = [...SHARED_COUNTERS, 'files', 'measured_files'];
const STATUS_LABELS = { pass: '$(pass) Hookah', degraded: '$(warning) Hookah' };
const isU32 = v => Number.isInteger(v) && v >= 0 && v <= 0xffffffff;
const validRole = (v, fields = ROLE_COUNTERS) => typeof v === 'object' && v !== null && (Object.getPrototypeOf(v) === Object.prototype || Object.getPrototypeOf(v) === null) && fields.every(f => isU32(v[f]));
const validSlopSummary = s => validRole(s, SUMMARY_COUNTERS) && typeof s.partial === 'boolean' && validRole(s.production) && validRole(s.test);
const roleEvidence = (role, fallback) => {
  const parts = [role.structural_excess && role.structural_excess + ' excess', role.duplicated_lines && role.duplicated_lines + ' dup lines', role.review_sites && role.review_sites + ' review'].filter(Boolean);
  if (parts.length) return parts.join(', ');
  const count = role.findings_count || fallback;
  return count ? count + (count === 1 ? ' finding' : ' findings') : null;
};
const unmeasuredEvidence = (slop, suffix) => {
  const test = slop.measured_test_files > 0;
  const detail = roleEvidence(test ? slop.test : slop.production, slop.total_findings);
  return detail ? (test ? 'test: ' : '') + detail + suffix : slop.partial ? (test ? 'test (partial)' : 'partial') : (test ? 'tests clean' : 'unmeasured');
};
function evidenceText(slop) {
  const suffix = slop.partial ? ' (partial)' : '';
  if (slop.measured_production_files === 0) return unmeasuredEvidence(slop, suffix);
  const prod = roleEvidence(slop.production, 0);
  if (prod) return prod + suffix;
  return slop.total_findings > 0 ? 'test: ' + (roleEvidence(slop.test, slop.total_findings) ?? slop.total_findings + ' findings') + suffix : slop.partial ? 'partial' : 'clean';
}
function statusText({ status, slop, slop_index: score, check }) {
  if (check?.running) return '$(sync~spin) Hookah';
  const label = status.overall === 'fail' ? '$(error) Hookah: ' + status.problems : STATUS_LABELS[status.overall] ?? '$(circle-outline) Hookah';
  if (slop != null) return validSlopSummary(slop) ? label + ' · ' + evidenceText(slop) : label;
  return typeof score === 'number' && Number.isFinite(score) ? label + ' · ' + score + '/100 (v1)' : label;
}

class DashboardServer {
  constructor(root, binary, changed) {
    Object.assign(this, { root, binary, changed, connection: null, checks: new Map(), retryDelay: 1000 });
    this.start();
  }

  start() {
    if (this.stopped) return;
    const startTime = Date.now();
    const options = { cwd: this.root, stdio: ['ignore', 'pipe', 'ignore'], windowsHide: true };
    let child;
    try {
      child = spawn(this.binary, ['ui', '--port', '0', '--root', this.root], options);
    } catch (error) {
      return this.retry(error.message);
    }
    this.child = child;
    let announce;
    this.ready = new Promise(resolve => { announce = resolve; });
    let reason = 'The Hookah server exited.';
    let line = '';
    this.startupTimer = setTimeout(() => {
      reason = 'The Hookah server did not announce a loopback port.';
      child.kill();
    }, 8000);
    child.stdout.setEncoding('utf8');
    child.stdout.on('data', chunk => {
      if (this.stopped || this.connection) return;
      const lines = (line + chunk).split('\n');
      line = lines.pop();
      if (line.length > 4096) line = '';
      const port = lines.map(parsePort).find(Boolean);
      if (!port) return;
      clearTimeout(this.startupTimer);
      this.connection = { port };
      announce(this.connection);
      this.error = null;
      this.changed();
    });
    child.on('error', error => { reason = error.message; });
    child.once('close', () => {
      clearTimeout(this.startupTimer);
      clearTimeout(this.checkTimer);
      announce(null);
      Object.assign(this, { child: null, connection: null, ready: null });
      this.checks.clear();
      if (Date.now() - startTime >= 30_000) this.retryDelay = 1000;
      this.retry(reason);
    });
  }

  retry(reason) {
    if (this.stopped) return;
    this.error = reason;
    this.retryTimer = setTimeout(() => this.start(), this.retryDelay);
    this.retryDelay = Math.min(this.retryDelay * 2, 30_000);
    this.changed();
  }

  stop() {
    this.stopped = true;
    [this.startupTimer, this.retryTimer, this.checkTimer].forEach(clearTimeout);
    this.child?.kill();
  }
}

function dashboardAssets(port) {
  return Promise.all(['/', '/style.css', '/app.js'].map(async path => {
    const response = await loopback(port, 'GET', path);
    if (response.status !== 200) throw new Error('Unable to load Hookah dashboard assets.');
    return response.text;
  }));
}

class Sidebar {
  constructor(app) { this.app = app; }

  showMessage(text) {
    this.rendered = null;
    this.view.webview.html = '<!doctype html><html lang="en"><head><meta charset="utf-8">' +
      '<meta http-equiv="Content-Security-Policy" content="default-src \'none\'">' +
      '<title>Hookah Dashboard</title></head><body><p>' + text + '</p></body></html>';
  }

  isCurrent(task) {
    return this.loading === task && this.view === task.view && this.app.active?.connection === task.connection;
  }

  async mount() {
    if (!this.view?.visible) return;
    const server = this.app.active;
    const connection = server?.connection;
    if (!connection) return this.showMessage(server
      ? 'Waiting for the Hookah server. Check the Hookah status bar for details.'
      : 'Open a workspace folder to use the Hookah dashboard.');
    if (this.rendered === connection || (this.loading && this.isCurrent(this.loading))) return;
    const task = { connection, view: this.view };
    this.loading = task;
    this.showMessage('Loading the Hookah dashboard…');
    await dashboardAssets(connection.port).then(assets => {
      if (!this.isCurrent(task)) return;
      this.view.webview.html = renderDashboard(...assets, randomBytes(18).toString('base64'));
      this.rendered = connection;
    }).catch(() => {
      if (this.isCurrent(task)) this.showMessage('Unable to load the Hookah dashboard. It will retry automatically.');
    }).finally(() => {
      if (this.loading === task) this.loading = null;
    });
  }

  refresh() {
    const ready = this.view?.visible && this.rendered && this.rendered === this.app.active?.connection;
    return ready ? this.view.webview.postMessage({ type: 'hookah:refresh' }) : this.mount();
  }

  async receive(view, message) {
    if (view !== this.view || !message) return;
    if (message.type === 'hookah:copy') return this.copy(message.text);
    if (message.type !== 'hookah:api' || !Number.isSafeInteger(message.id)) return;
    const server = this.app.active;
    const connection = this.rendered === server?.connection ? this.rendered : null;
    const result = await bridgeApi(connection?.port, message);
    if (this.stale(view, server, connection)) return;
    this.recordCheck(server, message, result);
    await view.webview.postMessage(result);
  }

  copy(text) {
    if (typeof text === 'string') return this.app.vscode.env.clipboard.writeText(text);
  }

  stale(view, server, connection) {
    return this.view !== view || this.app.active !== server || (connection && connection !== this.rendered);
  }

  recordCheck(server, { method, path, body }, result) {
    if (!result.ok || method !== 'POST' || path !== '/api/check') return;
    const worktree = body ? JSON.parse(body).worktree : null;
    this.app.trackCheck(server, worktree ?? '', false);
  }

  resolveWebviewView(view) {
    this.view = view;
    this.rendered = null;
    view.webview.options = { enableScripts: true, localResourceRoots: [] };
    const visibility = view.onDidChangeVisibility(() => { if (view.visible) void this.refresh(); });
    const messages = view.webview.onDidReceiveMessage(message => this.receive(view, message).catch(() =>
      this.app.vscode.window.showWarningMessage('Unable to complete the Hookah dashboard request.')));
    view.onDidDispose(() => {
      visibility.dispose();
      messages.dispose();
      if (this.view === view) this.view = this.rendered = null;
    });
    return this.mount();
  }

  open() {
    return this.view ? this.view.show(false) : this.app.vscode.commands.executeCommand(VIEW + '.focus');
  }
}

class Dashboard {
  constructor(vscode) {
    this.vscode = vscode;
    this.servers = new Map();
    this.sidebar = new Sidebar(this);
    this.status = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Right, -100);
    this.status.command = OPEN;
  }

  showStatus(server, snapshot) {
    const { status } = this;
    if (!server) return status.hide();
    status.text = snapshot ? statusText(snapshot) : server.error ? '$(warning) Hookah' : '$(sync~spin) Hookah';
    status.tooltip = server.error ?? 'Hookah Dashboard';
    status.show();
  }

  notifyCheck({ check, status }) {
    const { window } = this.vscode;
    if (check.last_error) return window.showWarningMessage('Hookah check skipped: ' + check.last_error);
    if (status.overall !== 'fail') return window.showInformationMessage('Hookah check passed.');
    const count = status.problems;
    return window.showWarningMessage('Hookah found ' + count + (count === 1 ? ' problem.' : ' problems.'));
  }

  pollError(server, worktree, check, result) {
    if (!worktree && server === this.active) Object.assign(this.status, { text: '$(warning) Hookah', tooltip: result.error });
    if (worktree && result.status === 403 && server.checks.get(worktree) === check) server.checks.delete(worktree);
  }

  async readSnapshot(server, connection, worktree) {
    const check = server.checks.get(worktree);
    const query = worktree ? '?' + new URLSearchParams({ worktree }) : '';
    const result = await bridgeApi(connection.port, { method: 'GET', path: '/api/snapshot' + query });
    if (server.stopped || server.connection !== connection) return;
    if (!result.ok) return this.pollError(server, worktree, check, result);
    if (!worktree && server === this.active) this.showStatus(server, result.data);
    if (check && !result.data.check.running) await this.finishCheck(server, worktree, check, result.data);
  }

  async finishCheck(server, worktree, check, snapshot) {
    if (server.checks.get(worktree) !== check) return;
    server.checks.delete(worktree);
    if (check.notify) void this.notifyCheck(snapshot);
    if (server === this.active) await this.sidebar.refresh();
  }

  async poll(server) {
    const connection = server?.connection;
    if (!connection || server.polling === connection) return;
    clearTimeout(server.checkTimer);
    server.polling = connection;
    const worktrees = new Set(server.checks.keys());
    if (server === this.active) worktrees.add('');
    await Promise.all([...worktrees].map(w => this.readSnapshot(server, connection, w)))
      .finally(() => this.schedulePoll(server, connection));
  }

  schedulePoll(server, connection) {
    if (server.polling !== connection) return;
    server.polling = null;
    if (!server.stopped && server.connection === connection && server.checks.size) {
      server.checkTimer = setTimeout(() => this.refreshStatus(server), CHECK_POLL_MS);
    }
  }

  refreshStatus(server = this.active) {
    void this.poll(server).catch(() => {
      if (server && server === this.active) this.showStatus({ error: 'Unable to read the Hookah status.' });
    });
  }

  trackCheck(server, worktree, notify) {
    server.checks.set(worktree, { notify: notify || server.checks.get(worktree)?.notify });
    this.refreshStatus(server);
  }

  changed(refresh = false) {
    if (!refresh) this.showStatus(this.active);
    this.refreshStatus();
    return refresh ? this.sidebar.refresh() : this.sidebar.mount();
  }

  selectActive() {
    const { vscode, servers, active } = this;
    const editor = vscode.window.activeTextEditor;
    const folder = editor && vscode.workspace.getWorkspaceFolder(editor.document.uri);
    const selected = (folder && servers.get(folder.uri.fsPath)) ?? servers.get(active?.root) ?? servers.values().next().value;
    if (active === selected) return;
    this.active = selected;
    this.changed();
  }

  reconcile() {
    const { vscode, servers } = this;
    const binary = uri => vscode.workspace.getConfiguration('hookah', uri).get('binary', 'hookah');
    const wanted = new Map((vscode.workspace.workspaceFolders ?? [])
      .filter(folder => folder.uri.scheme === 'file' || folder.uri.scheme === 'vscode-remote')
      .map(({ uri }) => [uri.fsPath, binary(uri)]));
    for (const [root, server] of servers) {
      if (wanted.get(root) === server.binary) continue;
      server.stop();
      servers.delete(root);
    }
    for (const [root, binary] of wanted) {
      if (servers.has(root)) continue;
      servers.set(root, new DashboardServer(root, binary, () => {
        if (this.active && servers.get(root) === this.active) this.changed();
      }));
    }
    this.selectActive();
  }

  async check() {
    const server = this.active;
    const connection = server && await (server.connection ?? server.ready);
    if (server?.stopped) return;
    const result = await bridgeApi(connection?.port, { method: 'POST', path: '/api/check' });
    if (server?.stopped || (connection && connection !== server.connection)) return;
    await this.checkResult(server, result);
  }

  async checkResult(server, result) {
    const { window } = this.vscode;
    if (!result.ok) return void window.showWarningMessage(result.error);
    if (!result.data.started) void window.showInformationMessage('A Hookah check is already running.');
    this.trackCheck(server, '', true);
    if (server === this.active) await this.sidebar.refresh();
  }
}

let dispose;
function activate(context) {
  const vscode = require('vscode');
  const app = new Dashboard(vscode);
  const { status, sidebar, servers } = app;
  const reconcile = () => app.reconcile();
  context.subscriptions.push(
    status,
    vscode.window.registerWebviewViewProvider(VIEW, sidebar),
    vscode.commands.registerCommand(OPEN, () => sidebar.open()),
    vscode.commands.registerCommand(CHECK, () => app.check()),
    vscode.commands.registerCommand(REFRESH, () => app.changed(true)),
    vscode.workspace.onDidChangeWorkspaceFolders(reconcile),
    vscode.workspace.onDidChangeConfiguration(e => { if (e.affectsConfiguration('hookah.binary')) reconcile(); }),
    vscode.window.onDidChangeActiveTextEditor(() => app.selectActive()),
    vscode.workspace.onDidSaveTextDocument(document => {
      const folder = vscode.workspace.getWorkspaceFolder(document.uri);
      if (folder?.uri.fsPath === app.active?.root) app.refreshStatus();
    }),
  );

  const timer = setInterval(() => {
    if (app.active) void sidebar.mount();
    for (const server of servers.values()) if (server === app.active || server.checks.size) app.refreshStatus(server);
  }, POLL_MS);
  dispose = () => {
    clearInterval(timer);
    for (const server of servers.values()) server.stop();
    servers.clear();
  };
  context.subscriptions.push({ dispose });
  reconcile();
}

function deactivate() {
  dispose?.();
  dispose = undefined;
}

if (typeof module !== 'undefined') {
  module.exports = { activate, deactivate, parsePort, isApiRequest, renderDashboard, bridgeApi, statusText };
}
