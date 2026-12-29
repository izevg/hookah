'use strict';

const { spawn } = require('node:child_process');
const { request } = require('node:http');
const { randomBytes } = require('node:crypto');

const VIEW = 'hookah.dashboard';
const OPEN = 'hookah.openDashboard';
const CHECK = 'hookah.checkChanged';
const REFRESH = 'hookah.refresh';
const HOST = '127.0.0.1';
const POLL_MS = 10_000;
const CHECK_POLL_MS = 1000;
const HTTP_TIMEOUT_MS = 20_000;

function validPort(port) {
  return Number.isInteger(port) && port > 0 && port <= 65535;
}

function parsePort(line) {
  const match = /^hookah ui: http:\/\/127\.0\.0\.1:(\d{1,5})\r?$/.exec(line);
  const port = match && Number(match[1]);
  return validPort(port) ? port : null;
}

function isApiRequest(method, path) {
  if ((method !== 'GET' && method !== 'POST') ||
      typeof path !== 'string' || /[^!-~]|[#\\]/.test(path)) return false;
  return /^\/api\/[A-Za-z0-9_-]+(?:\/[A-Za-z0-9_-]+)*$/.test(path.split('?', 1)[0]);
}

function loopback(port, method, path, body) {
  if (!validPort(port)) return Promise.reject(new Error('The Hookah server is unavailable.'));
  return new Promise((resolve, reject) => {
    const headers = { Host: HOST + ':' + port };
    if (method === 'POST') Object.assign(headers, {
      'X-Hookah-UI': '1',
      'Content-Type': 'application/json',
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
  if (!isApiRequest(method, path) ||
      (body !== undefined && (method !== 'POST' || typeof body !== 'string'))) {
    return { type, id, ok: false, status: 400, data: null, error: 'Invalid Hookah API request.' };
  }
  if (!validPort(port)) {
    return { type, id, ok: false, status: 503, data: null, error: 'The Hookah server is unavailable.' };
  }
  try {
    const { status, text } = await loopback(port, method, path, body);
    const data = JSON.parse(text);
    const ok = status >= 200 && status < 300;
    return { type, id, ok, status, data, error: ok ? null : data?.error ?? 'Hookah API request failed.' };
  } catch (error) {
    return { type, id, ok: false, status: 502, data: null, error: error.message };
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
    this.root = root;
    this.binary = binary;
    this.changed = changed;
    this.connection = null;
    this.checks = new Map();
    this.retryDelay = 1000;
    this.start();
  }

  start() {
    if (this.stopped) return;
    const startTime = Date.now();
    let child;
    try {
      child = spawn(this.binary, ['ui', '--port', '0', '--root', this.root], {
        cwd: this.root, stdio: ['ignore', 'pipe', 'ignore'], windowsHide: true,
      });
    } catch (error) {
      this.retry(error.message);
      return;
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
      line += chunk;
      const lines = line.split('\n');
      line = lines.pop();
      if (line.length > 4096) line = '';
      for (const candidate of lines) {
        const port = parsePort(candidate);
        if (!port) continue;
        clearTimeout(this.startupTimer);
        this.connection = { port };
        announce(this.connection);
        this.error = null;
        this.changed();
        break;
      }
    });
    child.on('error', error => { reason = error.message; });
    child.once('close', () => {
      clearTimeout(this.startupTimer);
      clearTimeout(this.checkTimer);
      announce(null);
      this.child = null;
      this.connection = null;
      this.ready = null;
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
    clearTimeout(this.startupTimer);
    clearTimeout(this.retryTimer);
    clearTimeout(this.checkTimer);
    this.child?.kill();
  }
}

function createSidebar(vscode, current, trackCheck) {
  let view;
  let rendered;
  let loading;

  function showMessage(text) {
    rendered = null;
    view.webview.html = '<!doctype html><html lang="en"><head><meta charset="utf-8">' +
      '<meta http-equiv="Content-Security-Policy" content="default-src \'none\'">' +
      '<title>Hookah Dashboard</title></head><body><p>' + text + '</p></body></html>';
  }

  function isCurrent(task) {
    return loading === task && view === task.view && current()?.connection === task.connection;
  }

  async function mount() {
    if (!view?.visible) return;
    const server = current();
    const connection = server?.connection;
    if (!connection) {
      showMessage(server ? 'Waiting for the Hookah server. Check the Hookah status bar for details.' :
        'Open a workspace folder to use the Hookah dashboard.');
      return;
    }
    if (rendered === connection || isCurrentLoading(connection)) return;
    const task = { connection, view };
    loading = task;
    showMessage('Loading the Hookah dashboard…');
    try {
      const assets = await Promise.all(['/', '/style.css', '/app.js'].map(async path => {
        const response = await loopback(connection.port, 'GET', path);
        if (response.status !== 200) throw new Error('Unable to load Hookah dashboard assets.');
        return response.text;
      }));
      if (!isCurrent(task)) return;
      view.webview.html = renderDashboard(...assets, randomBytes(18).toString('base64'));
      rendered = connection;
    } catch {
      if (isCurrent(task)) showMessage('Unable to load the Hookah dashboard. It will retry automatically.');
    } finally {
      if (loading === task) loading = null;
    }
  }

  function isCurrentLoading(connection) {
    return loading?.connection === connection && loading.view === view;
  }

  function refresh() {
    if (view?.visible && rendered && rendered === current()?.connection) {
      return view.webview.postMessage({ type: 'hookah:refresh' });
    }
    return mount();
  }

  async function receive(resolved, incoming) {
    if (view !== resolved) return;
    if (incoming?.type === 'hookah:copy' && typeof incoming.text === 'string') {
      await vscode.env.clipboard.writeText(incoming.text);
      return;
    }
    if (incoming?.type !== 'hookah:api' || !Number.isSafeInteger(incoming.id)) return;
    const server = current();
    const connection = rendered === server?.connection ? rendered : null;
    const result = await bridgeApi(connection?.port, incoming);
    if (view !== resolved || current() !== server || (connection && connection !== rendered)) return;
    if (result.ok && incoming.method === 'POST' && incoming.path === '/api/check') {
      const worktree = incoming.body ? JSON.parse(incoming.body).worktree : null;
      trackCheck(server, worktree ?? '', false);
    }
    await resolved.webview.postMessage(result);
  }

  function resolveWebviewView(resolved) {
    view = resolved;
    rendered = null;
    view.webview.options = { enableScripts: true, localResourceRoots: [] };
    const subscriptions = [
      resolved.onDidChangeVisibility(() => {
        if (resolved.visible) void refresh();
      }),
      resolved.webview.onDidReceiveMessage(incoming => receive(resolved, incoming).catch(() =>
        vscode.window.showWarningMessage('Unable to complete the Hookah dashboard request.')
      )),
    ];
    resolved.onDidDispose(() => {
      for (const subscription of subscriptions) subscription.dispose();
      if (view === resolved) {
        view = null;
        rendered = null;
      }
    });
    return mount();
  }

  return {
    provider: { resolveWebviewView },
    open: () => view ? view.show(false) : vscode.commands.executeCommand(VIEW + '.focus'),
    mount,
    refresh,
  };
}

let dispose;

function activate(context) {
  const vscode = require('vscode');
  const servers = new Map();
  let active;
  const sidebar = createSidebar(vscode, () => active, trackCheck);
  const status = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Right, -100);
  status.command = OPEN;

  function showStatus(server, snapshot) {
    if (!server) {
      status.hide();
      return;
    }
    status.text = snapshot ? statusText(snapshot) : server.error ? '$(warning) Hookah' : '$(sync~spin) Hookah';
    status.tooltip = server.error ?? 'Hookah Dashboard';
    status.show();
  }

  function notifyCheck(snapshot) {
    if (snapshot.check.last_error) {
      void vscode.window.showWarningMessage('Hookah check skipped: ' + snapshot.check.last_error);
    } else if (snapshot.status.overall === 'fail') {
      const count = snapshot.status.problems;
      void vscode.window.showWarningMessage('Hookah found ' + count + (count === 1 ? ' problem.' : ' problems.'));
    } else {
      void vscode.window.showInformationMessage('Hookah check passed.');
    }
  }

  async function poll(server) {
    const connection = server?.connection;
    if (!connection || server.polling === connection) return;
    clearTimeout(server.checkTimer);
    server.polling = connection;
    try {
      const worktrees = new Set(server.checks.keys());
      if (server === active) worktrees.add('');
      await Promise.all([...worktrees].map(async worktree => {
        const check = server.checks.get(worktree);
        const query = worktree ? '?' + new URLSearchParams({ worktree }) : '';
        const result = await bridgeApi(connection.port, { method: 'GET', path: '/api/snapshot' + query });
        if (server.stopped || server.connection !== connection) return;
        if (!result.ok) {
          if (!worktree && server === active) {
            status.text = '$(warning) Hookah';
            status.tooltip = result.error;
          }
          if (worktree && result.status === 403 && server.checks.get(worktree) === check) {
            server.checks.delete(worktree);
          }
          return;
        }
        const snapshot = result.data;
        if (!worktree && server === active) showStatus(server, snapshot);
        if (check && server.checks.get(worktree) === check && !snapshot.check.running) {
          server.checks.delete(worktree);
          if (check.notify) notifyCheck(snapshot);
          if (server === active) await sidebar.refresh();
        }
      }));
    } finally {
      if (server.polling === connection) {
        server.polling = null;
        if (!server.stopped && server.connection === connection && server.checks.size) {
          server.checkTimer = setTimeout(() => refreshStatus(server), CHECK_POLL_MS);
        }
      }
    }
  }

  function refreshStatus(server = active) {
    void poll(server).catch(() => {
      if (server && server === active) {
        status.text = '$(warning) Hookah';
        status.tooltip = 'Unable to read the Hookah status.';
      }
    });
  }

  function trackCheck(server, worktree, notify) {
    const check = server.checks.get(worktree);
    server.checks.set(worktree, { notify: notify || check?.notify });
    refreshStatus(server);
  }

  function selectActive() {
    const editor = vscode.window.activeTextEditor;
    const folder = editor && vscode.workspace.getWorkspaceFolder(editor.document.uri);
    const selected = (folder && servers.get(folder.uri.fsPath)) ??
      (servers.get(active?.root) ?? servers.values().next().value);
    if (active === selected) return;
    active = selected;
    showStatus(active);
    refreshStatus();
    void sidebar.mount();
  }

  function reconcile() {
    const wanted = new Map((vscode.workspace.workspaceFolders ?? [])
      .filter(folder => folder.uri.scheme === 'file' || folder.uri.scheme === 'vscode-remote')
      .map(folder => [
        folder.uri.fsPath, vscode.workspace.getConfiguration('hookah', folder.uri).get('binary', 'hookah'),
      ]));
    for (const [root, server] of servers) {
      if (wanted.get(root) === server.binary) continue;
      server.stop();
      servers.delete(root);
    }
    for (const [root, binary] of wanted) {
      if (servers.has(root)) continue;
      const server = new DashboardServer(root, binary, () => {
        if (servers.get(root) !== active || !active) return;
        showStatus(active);
        refreshStatus();
        void sidebar.mount();
      });
      servers.set(root, server);
    }
    selectActive();
  }

  context.subscriptions.push(
    status,
    vscode.window.registerWebviewViewProvider(VIEW, sidebar.provider),
    vscode.commands.registerCommand(OPEN, sidebar.open),
    vscode.commands.registerCommand(CHECK, async () => {
      const server = active;
      const connection = server && await (server.connection ?? server.ready);
      if (server?.stopped) return;
      const result = await bridgeApi(connection?.port, { method: 'POST', path: '/api/check' });
      if (server?.stopped || (connection && connection !== server.connection)) return;
      if (!result.ok) {
        void vscode.window.showWarningMessage(result.error);
        return;
      }
      if (!result.data.started) void vscode.window.showInformationMessage('A Hookah check is already running.');
      trackCheck(server, '', true);
      if (server === active) await sidebar.refresh();
    }),
    vscode.commands.registerCommand(REFRESH, async () => {
      refreshStatus();
      await sidebar.refresh();
    }),
    vscode.workspace.onDidChangeWorkspaceFolders(reconcile),
    vscode.workspace.onDidChangeConfiguration(event => {
      if (event.affectsConfiguration('hookah.binary')) reconcile();
    }),
    vscode.window.onDidChangeActiveTextEditor(selectActive),
    vscode.workspace.onDidSaveTextDocument(document => {
      const folder = vscode.workspace.getWorkspaceFolder(document.uri);
      if (folder?.uri.fsPath === active?.root) refreshStatus();
    }),
  );

  const timer = setInterval(() => {
    if (active) void sidebar.mount();
    for (const server of servers.values()) {
      if (server === active || server.checks.size) refreshStatus(server);
    }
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
