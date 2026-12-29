import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';

const asset = name => readFileSync(
  new URL('../../../../../cli/src/ui/assets/' + name, import.meta.url), 'utf8'
);
const appSource = ['branch/picker.js', 'branch/metrics.js', 'slop/evidence.js', 'branch.js', 'app.js'].map(asset).join('\n');

function matchesSelector(node, selector) {
  if (selector.startsWith('#')) return node.id === selector.slice(1);
  if (selector.startsWith('.')) return node.classList.contains(selector.slice(1));
  const attr = /^([a-z]*)\[([^\]=]+)(?:="([^"]*)")?\]$/i.exec(selector);
  if (attr) {
    const [, tag, name, value] = attr;
    if (tag && node.tagName.toLowerCase() !== tag.toLowerCase()) return false;
    const actual = node.getAttribute(name);
    return value === undefined ? actual !== null : actual === value;
  }
  return node.tagName.toLowerCase() === selector.toLowerCase();
}

function makeDataset(attrs) {
  const attrKey = key => 'data-' + String(key).replace(/[A-Z]/g, c => '-' + c.toLowerCase());
  return new Proxy({}, {
    get: (_, key) => attrs.get(attrKey(key)),
    set: (_, key, val) => { attrs.set(attrKey(key), String(val)); return true; },
  });
}

function attachDomMethods(node, attrs, listeners, doc) {
  Object.assign(node, {
    setAttribute(name, value) { attrs.set(name, String(value)); },
    getAttribute(name) { return attrs.has(name) ? attrs.get(name) : null; },
    removeAttribute(name) { attrs.delete(name); },
    append(...items) {
      for (const item of items) {
        if (item === '' || item == null) continue;
        if (typeof item === 'object') item.parentNode = node;
        node.childNodes.push(typeof item === 'object' ? item : String(item));
      }
    },
    replaceChildren(...items) { node.childNodes = []; node.append(...items); },
    remove() {
      if (!node.parentNode) return;
      node.parentNode.childNodes = node.parentNode.childNodes.filter(c => c !== node);
      node.parentNode = null;
    },
    addEventListener(type, fn) {
      const list = listeners.get(type) ?? [];
      list.push(fn);
      listeners.set(type, list);
    },
    dispatchEvent(event) { for (const fn of listeners.get(event.type) ?? []) fn(event); },
    click() { if (!node.disabled) node.dispatchEvent({ type: 'click', preventDefault() {} }); },
    focus() { doc.activeElement = node; },
    select() {},
    setSelectionRange() {},
    contains(target) {
      let cur = target;
      while (cur) { if (cur === node) return true; cur = cur.parentNode; }
      return false;
    },
    querySelectorAll(selector) {
      const found = [];
      const walk = cur => {
        for (const child of cur.children) {
          if (matchesSelector(child, selector)) found.push(child);
          walk(child);
        }
      };
      walk(node);
      return found;
    },
    querySelector(selector) { return node.querySelectorAll(selector)[0] ?? null; },
  });
}

function createNode(tag, doc) {
  const attrs = new Map();
  const listeners = new Map();
  const styleProps = new Map();
  const node = {
    tagName: tag.toUpperCase(), id: '', className: '', hidden: false, disabled: false,
    value: '', checked: false, open: false, title: '', type: '', childNodes: [], parentNode: null,
    dataset: makeDataset(attrs),
    style: { setProperty: (k, v) => styleProps.set(k, String(v)), getPropertyValue: k => styleProps.get(k) ?? '' },
    classList: {
      add: (...names) => {
        const set = new Set(node.className.split(/\s+/).filter(Boolean));
        names.forEach(n => set.add(n));
        node.className = [...set].join(' ');
      },
      contains: name => node.className.split(/\s+/).includes(name),
    },
    get children() { return node.childNodes.filter(c => typeof c !== 'string'); },
    get lastElementChild() { const list = node.children; return list[list.length - 1] ?? null; },
    get textContent() { return node.childNodes.map(c => typeof c === 'string' ? c : c.textContent).join(''); },
    set textContent(text) { node.childNodes = [String(text)]; },
  };
  attachDomMethods(node, attrs, listeners, doc);
  return node;
}

function buildDocument() {
  const doc = {
    hidden: false,
    activeElement: null,
    documentElement: { dataset: {} },
    body: null,
    createElement: tag => createNode(tag, doc),
    getElementById: id => doc.body.querySelector('#' + id),
    querySelectorAll: selector => doc.body.querySelectorAll(selector),
    querySelector: selector => doc.body.querySelector(selector),
    addEventListener() {},
  };
  const body = createNode('body', doc);
  doc.body = body;
  const ids = ['name', 'branch', 'standing', 'sibling', 'check-label', 'error', 'view', 'toast', 'theme', 'refresh', 'back'];
  for (const id of ids) {
    const node = createNode('div', doc);
    node.id = id;
    body.append(node);
  }
  const live = createNode('span', doc);
  live.id = 'live';
  live.append(createNode('i', doc), createNode('span', doc));
  body.append(live);
  const check = createNode('button', doc);
  check.id = 'check';
  const play = createNode('span', doc); play.className = 'play';
  const spin = createNode('span', doc); spin.className = 'spinner';
  check.append(play, spin);
  body.append(check);
  for (const tab of ['overview', 'slop', 'worktrees', 'setup']) {
    const btn = createNode('button', doc);
    btn.dataset.tab = tab;
    body.append(btn);
  }
  return doc;
}

export const flush = () => new Promise(resolve => setTimeout(resolve, 10));

export function mountDashboard({ routes, storage = new Map(), editor = false } = {}) {
  const doc = buildDocument();
  const requests = [];
  let onMessage = () => {};
  const respond = (method, path) => {
    requests.push({ method, path });
    return routes.get(`${method} ${path}`) ?? { ok: false, status: 405, body: { error: 'Method not allowed' } };
  };
  const messageHandlers = {
    'hookah:api': msg => {
      Promise.resolve(respond(msg.method, msg.path)).then(reply => {
        assert.equal(typeof reply.status, 'number');
        onMessage({
          data: {
            type: 'hookah:api:response',
            id: msg.id,
            ok: reply.ok,
            status: reply.status,
            data: reply.body,
            error: reply.body?.error ?? null,
          },
        });
      });
    },
    'hookah:copy': () => {},
  };
  const editorEnv = editor ? {
    acquireVsCodeApi: () => ({
      getState: () => Object.fromEntries(storage),
      setState: next => { storage.clear(); Object.entries(next).forEach(([k, v]) => storage.set(k, v)); },
      postMessage: msg => messageHandlers[msg.type]?.(msg),
    }),
    MutationObserver: class { observe() {} },
  } : {
    localStorage: {
      getItem: key => storage.has(key) ? storage.get(key) : null,
      setItem: (key, val) => storage.set(key, String(val)),
    },
    fetch: async (path, options) => {
      const reply = await respond(options?.method ?? 'GET', path);
      assert.equal(typeof reply.status, 'number');
      return { ok: reply.ok, status: reply.status, json: async () => reply.body };
    },
  };
  const context = {
    document: doc,
    window: { addEventListener: (_, fn) => { onMessage = fn; } },
    URLSearchParams,
    matchMedia: () => ({ matches: false }),
    setTimeout,
    clearTimeout,
    setInterval: () => 0,
    ...editorEnv,
  };
  const run = script => runInNewContext(script, context);
  run(appSource);
  return {
    doc, requests, storage, run,
    deliver: data => onMessage({ data }),
    tab: name => doc.querySelector(`[data-tab="${name}"]`).click(),
    buttonByText: text => doc.querySelectorAll('button').find(b => b.textContent === text),
  };
}
