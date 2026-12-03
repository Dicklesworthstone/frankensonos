'use strict';
const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const D = require('../crates/fsonos-api/src/remote/studio-diagnostics.js');
const Dashboard = require('../crates/fsonos-api/src/remote/dashboard-diagnostics.js');

// A small DOM double exercises the production panels and their event handlers;
// it does not claim browser layout, network or physical-speaker coverage.
class Events {
  constructor() { this.handlers = new Map(); }
  addEventListener(name, handler) { const list = this.handlers.get(name) || new Set(); list.add(handler); this.handlers.set(name, list); }
  removeEventListener(name, handler) { this.handlers.get(name)?.delete(handler); }
  emit(name, fields = {}) {
    const event = { target: this, currentTarget: this, defaultPrevented: false,
      preventDefault() { this.defaultPrevented = true; }, ...fields };
    for (const handler of [...(this.handlers.get(name) || [])]) handler(event);
    return event;
  }
}
class Element extends Events {
  constructor(tag, doc) {
    super(); this.tagName = tag; this.doc = doc; this.children = []; this.attributes = {};
    this.open = false; this.disabled = false; this.parentNode = null; this.value = ''; this._text = '';
  }
  setAttribute(key, value) { this.attributes[key] = value; if (key === 'open') this.open = true; if (key === 'value') this.value = value; }
  getAttribute(key) { return this.attributes[key] ?? null; }
  append(...nodes) { for (const node of nodes) { this.children.push(node); if (node instanceof Element) node.parentNode = this; } }
  replaceChildren(...nodes) { this.children = []; this._text = ''; this.append(...nodes); }
  set textContent(value) { this.children = []; this._text = String(value); }
  get textContent() { return this._text + this.children.map(node => node instanceof Element ? node.textContent : String(node)).join(''); }
  get isConnected() { return this === this.doc.body || !!this.parentNode?.isConnected; }
  descendants() { return this.children.flatMap(child => child instanceof Element ? [child, ...child.descendants()] : []); }
  querySelector(selector) { return this.querySelectorAll(selector)[0] || null; }
  querySelectorAll(selector) { return this.descendants().filter(node => selector.startsWith('[')
    ? Object.hasOwn(node.attributes, selector.slice(1, -1)) : node.tagName === selector); }
  focus() { this.doc.activeElement = this; }
  showModal() { this.open = true; }
  close() { if (this.open) { this.open = false; this.emit('close'); } }
}
class Document extends Events {
  constructor() { super(); this.hidden = false; this.defaultView = new Events(); this.body = new Element('body', this); this.activeElement = null; }
  createElement(tag) { return new Element(tag, this); }
  querySelectorAll(selector) { return this.body.querySelectorAll(selector); }
}
const deferred = () => { let resolve, reject; const promise = new Promise((yes, no) => { resolve = yes; reject = no; }); return { promise, resolve, reject }; };
const tick = async () => { for (let n = 0; n < 8; n++) await Promise.resolve(); };
const report = () => ({ schema: 1, exit_code: 7, counts: { pass: 1, warn: 0, fail: 1, skip: 1 }, checks: [
  { id: 'lan.ssdp', title: 'Speaker discovery', status: 'pass', summary: 'Speakers answered', duration_ms: 3 },
  { id: 'lan.callback', title: 'GENA callback', status: 'fail', summary: 'Callback unavailable', duration_ms: 1000,
    remedy: 'Review the firewall on the daemon host.', evidence: { observed: '<script>literal evidence</script>' } },
  { id: 'spotify.render', title: 'Spotify renderer', status: 'skip', summary: 'Prerequisite unavailable', duration_ms: 0 },
] });
const policy = () => ({ you: 'listener@example.test', you_are_capped: true, quiet_hours_now: true,
  defaults: { max_volume: 70, max_step: 15, fade_secs: 0 },
  quiet_hours: { start: '22:00', end: '07:00', max_volume: 25 },
  rooms: [{ room: 'Study@S1', max_volume: 35 }],
  clients: [{ client: 'listener@example.test', allow: [], deny: [], capped: true }] });
function fixture(options = {}) {
  const doc = new Document(), requests = [];
  const opener = doc.createElement('button'); opener.setAttribute('data-open-diagnostics', '');
  doc.body.append(opener);
  const panel = Dashboard.panel({ document: doc, diagnostics: D,
    readDiagnostics: async signal => { requests.push(['/doctor', undefined, signal]); return report(); },
    call: async (url, body, { signal }) => { requests.push([url, body, signal]); return policy(); },
    ...options });
  const nodes = tag => panel.node.querySelectorAll(tag);
  const button = text => nodes('button').find(node => node.textContent === text);
  const expand = kind => {
    const node = panel.node.querySelectorAll('section')[kind === 'policy' ? 1 : 0].querySelector('details');
    node.open = true; node.emit('toggle'); return node;
  };
  return { panel, doc, opener, requests, nodes, button, expand };
}

test('dashboard diagnostics open with no room dependency and stay lazy until requested', () => {
  const f = fixture(); assert.equal(f.panel.node.open, false); assert.deepEqual(f.requests, []);
  f.opener.emit('click'); assert.equal(f.panel.node.open, true);
  assert.equal(f.opener.getAttribute('aria-expanded'), 'true');
  f.expand('doctor'); f.expand('policy'); assert.deepEqual(f.requests, []);
  assert.equal(f.panel.doctor.state.open, true); assert.equal(f.panel.policy.state.open, true);
  assert.equal(f.doc.activeElement, f.button('Close')); f.panel.dispose();
});

test('explicit diagnostic read renders real failures, skipped checks, remedies and literal evidence', async () => {
  const f = fixture(); f.opener.emit('click'); f.expand('doctor');
  f.button('Run diagnostics').emit('click'); await tick();
  assert.deepEqual(f.requests.map(([url, body]) => [url, body]), [['/doctor', undefined]]);
  assert.equal(f.panel.doctor.state.report.exit_code, 7);
  assert.match(f.panel.node.textContent, /1 failed, 0 warned, 1 passed, 1 skipped/);
  assert.match(f.panel.node.textContent, /Review the firewall/);
  assert.match(f.panel.node.textContent, /<script>literal evidence<\/script>/);
  assert.equal(f.nodes('script').length, 0); assert.equal(f.nodes('a').length, 0);
  assert.equal(f.nodes('button').some(node => /firewall/.test(node.textContent)), false);
  f.panel.dispose();
});

test('policy reads remain usable while diagnostic checks are pending', async () => {
  const pending = deferred(); const f = fixture({ readDiagnostics: () => pending.promise });
  f.opener.emit('click'); f.expand('doctor'); f.expand('policy');
  const work = f.panel.doctor.run(); f.button('Read house policy').emit('click'); await tick();
  assert.equal(f.panel.doctor.state.busy, true); assert.equal(f.panel.policy.state.report.you, 'listener@example.test');
  assert.deepEqual(f.requests.map(([url, body]) => [url, body]), [['/policy', undefined]]);
  assert.match(f.panel.node.textContent, /volume caps apply/); assert.match(f.panel.node.textContent, /22:00–07:00/);
  pending.resolve(report()); assert.equal(await work, true); f.panel.dispose();
});

test('diagnostic filtering and searching are local and keep skipped distinct from pass', async () => {
  const f = fixture(); f.opener.emit('click'); f.expand('doctor'); await f.panel.doctor.run();
  const select = f.nodes('select')[0]; select.value = 'skip'; select.emit('change');
  assert.match(f.panel.node.textContent, /1 of 3 checks shown/);
  assert.equal(f.panel.node.textContent.includes('FAIL · GENA'), false);
  select.value = 'all'; select.emit('change');
  const search = f.nodes('input')[0]; search.value = 'firewall'; search.emit('input');
  assert.match(f.panel.node.textContent, /1 of 3 checks shown/);
  assert.match(f.panel.node.textContent, /FAIL · GENA callback/); assert.equal(f.requests.length, 1);
  f.panel.dispose();
});

test('failed rereads retain visibly stale reports and the daemon hint', async () => {
  let fail = false;
  const f = fixture({ readDiagnostics: async () => {
    if (fail) throw Object.assign(new Error('Diagnostics denied'), { hint: 'Ask the owner to allow doctor.' });
    return report();
  } });
  f.opener.emit('click'); f.expand('doctor'); await f.panel.doctor.run(); const before = f.panel.doctor.state.report;
  fail = true; assert.equal(await f.panel.doctor.run(), false);
  assert.equal(f.panel.doctor.state.report, before); assert.equal(f.panel.doctor.state.stale, true);
  assert.match(f.panel.node.textContent, /Previous report — not current/);
  assert.match(f.panel.node.textContent, /Ask the owner to allow doctor/); f.panel.dispose();
});

test('closing a pending view rejects late adoption and does not dispatch again on reopen', async () => {
  const pending = deferred(); let calls = 0, signal;
  const f = fixture({ readDiagnostics: s => { calls++; signal = s; return pending.promise; } });
  f.opener.emit('click'); f.expand('doctor'); const work = f.panel.doctor.run();
  f.button('Close').emit('click');
  assert.equal(signal.aborted, true); assert.equal(f.panel.node.open, false);
  assert.equal(f.doc.activeElement, f.opener); assert.equal(f.opener.getAttribute('aria-expanded'), 'false');
  f.opener.emit('click'); f.expand('doctor'); assert.equal(await f.panel.doctor.run(), false); assert.equal(calls, 1);
  pending.resolve(report()); assert.equal(await work, false); assert.equal(f.panel.doctor.state.report, null);
  f.panel.dispose();
});

test('suspension closes the modal and resume does not automatically read reports', async () => {
  const pending = deferred(); const f = fixture({ readDiagnostics: () => pending.promise });
  f.opener.emit('click'); f.expand('doctor'); const work = f.panel.doctor.run();
  f.panel.suspend(); assert.equal(f.panel.node.open, false); assert.equal(f.opener.disabled, true);
  assert.equal(f.panel.open(), false); f.doc.hidden = true; f.panel.resume(); assert.equal(f.opener.disabled, true);
  pending.resolve(report()); assert.equal(await work, false);
  f.doc.hidden = false; f.panel.resume(); assert.equal(f.opener.disabled, false);
  assert.equal(f.panel.node.open, false); assert.deepEqual(f.requests, []); f.panel.dispose();
});

test('Escape and native dialog close retire both panels and restore opener focus', async () => {
  const f = fixture(); f.opener.emit('click'); f.expand('doctor'); f.expand('policy');
  await f.panel.doctor.run(); await f.panel.policy.run();
  const event = f.panel.node.emit('cancel'); assert.equal(event.defaultPrevented, true);
  assert.equal(f.panel.node.open, false); assert.equal(f.panel.doctor.state.stale, true);
  assert.equal(f.panel.policy.state.stale, true); assert.equal(f.doc.activeElement, f.opener);
  f.opener.emit('click'); f.expand('doctor'); f.panel.node.close();
  assert.equal(f.panel.doctor.state.open, false); assert.equal(f.panel.policy.state.open, false);
  f.panel.dispose();
});

test('design preview exposes help without calling either live endpoint', async () => {
  let reads = 0;
  const f = fixture({ demo: true, readDiagnostics: async () => { reads++; return report(); },
    call: async () => { reads++; return policy(); } });
  f.opener.emit('click'); f.expand('doctor'); f.expand('policy');
  assert.equal(await f.panel.doctor.run(), false); assert.equal(await f.panel.policy.run(), false);
  assert.equal(reads, 0); assert.match(f.panel.node.textContent, /Design preview/);
  assert.equal(f.panel.doctor.state.report, null); assert.equal(f.panel.policy.state.report, null);
  f.panel.dispose();
});

test('malformed reports cannot replace the last diagnostic observation', async () => {
  let answer = report(); const f = fixture({ readDiagnostics: async () => answer });
  f.opener.emit('click'); f.expand('doctor'); await f.panel.doctor.run(); const before = f.panel.doctor.state.report;
  answer = { ...report(), exit_code: 0 }; assert.equal(await f.panel.doctor.run(), false);
  assert.equal(f.panel.doctor.state.report, before); assert.equal(f.panel.doctor.state.stale, true);
  f.panel.dispose();
});

test('disposal removes launchers and shared lifecycle handlers', () => {
  const f = fixture(); f.opener.emit('click'); f.panel.dispose();
  f.opener.emit('click'); f.panel.resume(); assert.equal(f.panel.open(), false);
  assert.equal(f.panel.node.open, false); assert.equal(f.opener.disabled, true);
  assert.equal([...f.doc.handlers.values()].reduce((n, handlers) => n + handlers.size, 0), 0);
  assert.equal([...f.doc.defaultView.handlers.values()].reduce((n, handlers) => n + handlers.size, 0), 0);
});

test('production and preview bundles load shared diagnostics before the dashboard adapter', () => {
  const root = path.join(__dirname, '..');
  const read = file => fs.readFileSync(path.join(root, file), 'utf8');
  const rust = read('crates/fsonos-api/src/http/remote/dashboard.rs');
  assert.match(rust, /\{DIAGNOSTICS\}\\n\{DIAGNOSTICS_PANEL\}\\n\{SCRIPT\}/);
  assert.match(rust, /\{DIAGNOSTICS_STYLE\}/);
  const preview = read('scripts/dashboard-preview.py');
  assert.ok(preview.indexOf('"studio-diagnostics.js"') < preview.indexOf('"dashboard-diagnostics.js"'));
  assert.ok(preview.indexOf('"dashboard-diagnostics.js"') < preview.indexOf('"dashboard.js"'));
  assert.match(preview, /"dashboard-diagnostics.css"/);
  const markup = read('crates/fsonos-api/src/remote/dashboard.html');
  assert.equal((markup.match(/data-open-diagnostics/g) || []).length, 2);
  const script = read('crates/fsonos-api/src/remote/dashboard.js');
  assert.match(script, /DashboardDiagnostics.panel\(\{ call, demo \}\)/);
  for (const action of ['suspend', 'resume', 'observe']) assert.ok(script.includes('diagnostics?.' + action + '();'));
});
