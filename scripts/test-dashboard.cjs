'use strict';
const { test } = require('node:test');
const assert = require('node:assert/strict');
const C = require('../crates/fsonos-api/src/remote/dashboard-core.js');
const V = require('../crates/fsonos-api/src/remote/dashboard-visualizer.js');
const z = (changes = {}) => ({ household: 'S2', coordinator_room: 'Studio', members: ['Studio', 'Kitchen'], transport_state: 'playing', ...changes });
const p = (zone = z(), changes = {}) => ({ zone, transport_state: 'playing', volume: 20, group_volume: 22,
  track: { uri: 'synthetic:track', title: 'Synthetic track', position_secs: 30, duration_secs: 180, queue_position: 1 }, ...changes });
const deferred = () => { let resolve, reject; const promise = new Promise((a, b) => { resolve = a; reject = b; }); return { resolve, reject, promise }; };
const tick = () => new Promise((r) => setImmediate(r));
function fixture(options = {}) {
  let inventory = [z()], position = p(), hook = null, now = 1000;
  const calls = [];
  const model = C.model({ now: () => now, ...options, call: async (url, body) => {
    calls.push({ url, body });
    if (hook) return hook(url, body);
    if (url === '/zones') return structuredClone(inventory);
    if (body !== undefined) return { done: 'Accepted', changed: true };
    return structuredClone(position);
  } });
  return { model, calls, setZones(v) { inventory = v; }, setPlayback(v) { position = v; },
    hook(v) { hook = v; }, time(v) { now = v; }, writes: () => calls.filter((c) => c.body !== undefined),
    async ready() { assert.equal(await model.refresh(), true); return model; } };
}
test('qualified groups are immutable and same-name rooms in separate households stay distinct', () => {
  const rows = C.zones([z(), z({ household: 'S1' })]);
  assert.deepEqual(rows.map(C.key), ['Studio@S2', 'Studio@S1']);
  assert.throws(() => rows[0].members.push('Uninvited'));
});
test('invalid topology, duplicate members and ambiguous target encodings are rejected', () => {
  for (const input of [null, {}, [null], [z({ members: [] })], [z({ members: ['Studio', 'Studio'] })],
    [z(), z()], [z({ transport_state: 'invalid' })], [z({ degraded: ['Missing'] })],
    [z({ household: 'b@c', coordinator_room: 'a', members: ['a'] }), z({ household: 'c', coordinator_room: 'a@b', members: ['a@b'] })]]) {
    assert.throws(() => C.zones(input));
  }
});
test('playback must belong to the exact selected group and carry valid timing and volume', () => {
  for (const bad of [null, p(z({ household: 'S1' })), p(z({ members: ['Studio'] })), p(z(), { volume: 101 }),
    p(z(), { transport_state: 'invalid' }), p(z(), { track: { uri: 'x', queue_position: 0 } }),
    p(z(), { track: { uri: 'x', duration_secs: 20, position_secs: 21 } })]) assert.throws(() => C.playback(bad, z()));
  assert.equal(C.playback(p(z(), { track: null }), z()).track, null);
});
test('estimated clocks advance only fresh playing samples and never beyond a known duration', () => {
  const item = { state: p(), at: 1000, fresh: true };
  assert.equal(C.elapsed(item, 4000), 33); assert.equal(C.elapsed(item, 999999), 180);
  item.fresh = false; assert.equal(C.elapsed(item, 4000), 30);
  item.fresh = true; item.state.transport_state = 'paused'; assert.equal(C.elapsed(item, 4000), 30);
  assert.equal(C.elapsed({ state: { track: { uri: 'stream' } } }, 5000), null);
  assert.equal(C.clock(3661), '1:01:01'); assert.equal(C.clock(null), '—:—');
});
test('initial reading selects a playing group but never invents an empty house', async () => {
  const f = fixture(), m = await f.ready(); assert.equal(m.state.selected, 'Studio@S2'); assert.equal(m.canControl(), true);
  f.setZones([]); assert.equal(await m.refresh(), true); assert.equal(m.state.selected, ''); assert.equal(m.canControl(), false);
  assert.equal(await m.command('resume'), false); assert.equal(f.writes().length, 0);
});
test('removed selected rooms are not silently replaced as a control target', async () => {
  const f = fixture(), m = await f.ready(); const other = z({ household: 'S1' }); f.setZones([other]); f.setPlayback(p(other));
  await m.refresh(); assert.equal(m.state.selected, ''); assert.equal(m.canControl(), false);
  assert.equal(m.select('Studio@S1'), true); assert.equal(m.canControl(), true);
});
test('state reads are capped at four concurrent requests', async () => {
  let active = 0, peak = 0;
  const rows = Array.from({ length: 15 }, (_, i) => z({ household: `synthetic-${i}` }));
  const model = C.model({ call: async (url) => {
    if (url === '/zones') return rows;
    active++; peak = Math.max(peak, active); await tick(); active--;
    return p(rows.find((zone) => url.includes(encodeURIComponent(C.key(zone)))));
  } });
  await model.refresh(); assert.equal(peak, 4); assert.equal(model.state.items.length, 15);
});
test('failed room reads preserve stale observations without presenting them as current', async () => {
  const f = fixture(), m = await f.ready(); f.hook((url) => { if (url === '/zones') return [z()]; throw new Error('Offline'); });
  assert.equal(await m.refresh(), false); assert.equal(m.selected().fresh, false); assert.equal(m.selected().state.track.title, 'Synthetic track');
  assert.equal(m.canControl(), false);
});
test('pending refreshes are not duplicated and hidden results cannot repopulate state', async () => {
  const f = fixture(), d = deferred(); f.hook(() => d.promise);
  const first = f.model.refresh(); assert.equal(await f.model.refresh(), false); f.model.suspend();
  d.resolve([z()]); assert.equal(await first, false); assert.equal(f.model.state.items.length, 0);
  assert.equal(f.calls.length, 1);
});
test('controls expire when state has not been observed for thirty seconds', async () => {
  const f = fixture(), m = await f.ready(); f.time(31001); assert.equal(m.canControl(), false);
  assert.equal(await m.command('next'), false); assert.equal(f.writes().length, 0);
});
test('next performs an exact-group preflight and sends one native command without source changes', async () => {
  const f = fixture(), m = await f.ready(); assert.equal(await m.command('next'), true);
  assert.deepEqual(f.writes(), [{ url: '/next', body: { zone: 'Studio@S2' } }]);
});
test('play and pause remain available when transport is known but track metadata is absent', async () => {
  for (const [transport_state, verb] of [['playing', 'pause'], ['paused', 'resume']]) {
    for (const track of [null, undefined]) {
      const f = fixture(); f.setPlayback(p(z(), { transport_state, track }));
      const m = await f.ready();
      assert.equal(C.transportAvailable(m.selected().state, verb), true);
      for (const skip of ['next', 'previous']) {
        assert.equal(C.transportAvailable(m.selected().state, skip), false);
        assert.equal(await m.command(skip), false);
      }
      assert.equal(f.writes().length, 0);
      assert.equal(await m.command(verb), true);
      assert.deepEqual(f.writes(), [{ url: `/${verb}`, body: { zone: 'Studio@S2' } }]);
    }
  }
});

test('failed track reads retain transport controls and explain incomplete metadata', async () => {
  for (const [transport_state, verb] of [['playing', 'pause'], ['paused', 'resume']]) {
    const f = fixture(); f.setPlayback(p(z(), { transport_state, track: null, track_error: 'Position read failed.' }));
    const m = await f.ready();
    assert.match(C.playbackNotice(m.selected().state), /Track details unavailable: Position read failed/);
    assert.equal(C.transportAvailable(m.selected().state, 'next'), false);
    assert.equal(await m.command(verb), true);
    assert.deepEqual(f.writes(), [{ url: `/${verb}`, body: { zone: 'Studio@S2' } }]);
  }
});
test('missing track details do not turn stopped, unknown or transitioning states into resume commands', async () => {
  for (const transport_state of ['stopped', 'unknown', 'transitioning']) {
    const f = fixture(); f.setPlayback(p(z(), { transport_state, track: null }));
    const m = await f.ready();
    for (const verb of ['resume', 'next', 'previous']) {
      assert.equal(C.transportAvailable(m.selected().state, verb), false);
      assert.equal(await m.command(verb), false);
    }
    assert.equal(f.writes().length, 0);
  }
});
test('metadata-less transport still rechecks the observed state and never repeats an uncertain pause', async () => {
  const f = fixture(); f.setPlayback(p(z(), { track: null })); const m = await f.ready();
  f.setPlayback(p(z(), { track: null, transport_state: 'paused' }));
  assert.equal(await m.command('pause'), false); assert.equal(f.writes().length, 0);
  f.setPlayback(p(z(), { track: null })); await m.refresh();
  f.hook((url, body) => body ? null : p(z(), { track: null }));
  assert.equal(await m.command('pause'), false); assert.equal(m.state.uncertain, true);
  assert.equal(await m.command('pause'), false); assert.equal(f.writes().length, 1);
});
test('group volume steps use native policy and ignore unexpected input properties', async () => {
  const f = fixture(), m = await f.ready();
  assert.equal(await m.command('volume', { delta: 200 }), false);
  assert.equal(await m.command('volume', { delta: -5, source_uri: 'untrusted' }), true);
  assert.deepEqual(f.writes()[0], { url: '/volume', body: { zone: 'Studio@S2', delta: -5, group: true } });
});
test('a changed track or transport state consumes the click without sending it elsewhere', async () => {
  for (const change of [{ transport_state: 'paused' }, { track: { ...p().track, queue_position: 2 } }]) {
    const f = fixture(), m = await f.ready(); f.setPlayback(p(z(), change));
    assert.equal(await m.command('next'), false); assert.equal(f.writes().length, 0); assert.match(m.state.message, /No command was sent/);
  }
});
test('double submit, target changes and refresh cannot interleave with a pending command', async () => {
  const f = fixture(), m = await f.ready(), d = deferred();
  f.hook((url, body) => body ? d.promise : p());
  const first = m.command('next'); await tick();
  assert.equal(await m.command('next'), false); assert.equal(m.select('Studio@S2'), false); assert.equal(await m.refresh(), false);
  assert.equal(f.writes().length, 1); d.resolve({ done: 'Accepted', changed: true }); await first;
});
test('hiding during preflight prevents dispatch even if the read later succeeds', async () => {
  const f = fixture(), m = await f.ready(), d = deferred(); f.hook(() => d.promise);
  const work = m.command('next'); m.suspend(); d.resolve(p()); assert.equal(await work, false);
  assert.equal(f.writes().length, 0);
});
test('lost or malformed write results remain uncertain across passive reads until explicit refresh', async () => {
  for (const result of [null, {}, { done: 'ok', changed: 'yes' }]) {
    const f = fixture(), m = await f.ready(); f.hook((url, body) => body ? result : p());
    assert.equal(await m.command('next'), false); assert.equal(m.state.uncertain, true); assert.equal(f.writes().length, 1);
    f.hook(null); await m.refresh(); assert.equal(m.canControl(), false);
    assert.equal(await m.command('next'), false); assert.equal(f.writes().length, 1);
    await m.refresh(true); assert.equal(m.state.uncertain, false); assert.equal(m.canControl(), true);
  }
});
test('server refusal retains actionable policy text and is never retried', async () => {
  const f = fixture(), m = await f.ready();
  f.hook((url, body) => { if (!body) return p(); throw Object.assign(new Error('Policy denied'), { hint: 'Ask the owner.' }); });
  await m.command('resume'); assert.equal(f.writes().length, 1); assert.match(m.state.message, /Ask the owner/);
});
test('design-preview mode cannot issue any command', async () => {
  const f = fixture({ demo: true }), m = await f.ready();
  for (const verb of ['next', 'previous', 'pause', 'resume', 'volume']) assert.equal(await m.command(verb, { delta: 5 }), false);
  assert.equal(f.writes().length, 0);
});
test('disposal prevents all subsequent reads and writes', async () => {
  const f = fixture(), m = await f.ready(); m.dispose(); const count = f.calls.length; m.resume();
  assert.equal(await m.refresh(), false); assert.equal(await m.command('next'), false); assert.equal(f.calls.length, count);
});
test('request deadline covers an indefinitely stalled response body', async () => {
  let timeout, cleared = false;
  const req = C.request({ fetcher: async () => ({ ok: true, text: () => new Promise(() => {}) }),
    schedule: (fn) => { timeout = fn; return 1; }, cancel: () => { cleared = true; } });
  const waiting = req('/zones'); await tick(); timeout(); await assert.rejects(waiting, /did not answer/); assert.equal(cleared, true);
});
test('the HTTP client uses same-origin JSON, refuses redirects and never repeats POST', async () => {
  const calls = [];
  const req = C.request({ fetcher: async (url, init) => { calls.push({ url, init }); throw new Error('Lost reply'); } });
  await assert.rejects(req('/next', { zone: 'Studio@S2' }), /Lost reply/);
  assert.equal(calls.length, 1); assert.equal(calls[0].init.redirect, 'error'); assert.equal(calls[0].init.credentials, 'same-origin');
  assert.equal(calls[0].init.headers['Content-Type'], 'application/json');
});
test('visualizer backing stores are bounded even on high-DPI displays', () => {
  for (const [w, h, dpr] of [[400, 500, 3], [3840, 2160, 4], [1, 1, 1]]) {
    const [x, y] = V.dimensions(w, h, dpr); assert.ok(x * y <= 1803000); assert.ok(x >= 1 && y >= 1);
  }
});
test('a missing canvas context degrades without throwing or scheduling animations', () => {
  const renderer = V.create({ getContext: () => null }, { raf: () => { throw new Error('must not animate'); }, caf: () => {}, now: () => 0 });
  renderer.resize(100, 100, 2); renderer.visible(true); renderer.mode('contour'); renderer.track(1, true); renderer.dispose();
  assert.equal(renderer.supported, false);
});


test('dashboard playback statuses preserve unknown values and identify only explicit renderer errors', () => {
  for (const transport_status of ['ERROR_OCCURRED', 'OK', null, undefined, 'FUTURE_STATUS', 'error_occurred']) {
    const observed = C.playback(p(z(), { transport_state: 'stopped', transport_status }), z());
    assert.equal(observed.transport_status, transport_status);
    assert.equal(C.playbackLabel(observed), transport_status === 'ERROR_OCCURRED' ? 'Playback error' : 'stopped');
    if (transport_status === 'ERROR_OCCURRED') assert.match(C.playbackNotice(observed), /playback error/);
    else if (transport_status == null || transport_status === 'OK') assert.equal(C.playbackNotice(observed), '');
    else assert.equal(C.playbackNotice(observed), 'Renderer status: ' + transport_status + '.');
  }
  for (const transport_status of [{}, 7, false, '', ' '.repeat(4), 'x'.repeat(4097)]) {
    assert.throws(() => C.playback(p(z(), { transport_status }), z()));
  }
});

test('dashboard status-only failure and recovery update the selected group without automatic playback', async () => {
  const f = fixture(), m = await f.ready();
  for (const transport_status of ['ERROR_OCCURRED', 'OK', null, undefined]) {
    f.setPlayback(p(z(), { transport_state: 'stopped', transport_status }));
    m.invalidate(['Studio@S2']);
    assert.equal(await m.refresh(false, { targets: ['Studio@S2'] }), true);
    assert.equal(m.selected().state.transport_status, transport_status);
    assert.equal(C.playbackLabel(m.selected().state), transport_status === 'ERROR_OCCURRED' ? 'Playback error' : 'stopped');
    assert.equal(m.canControl(), true, 'an owner can still choose how to continue');
  }
  assert.equal(f.writes().length, 0);
});


test('the shipped dashboard renders failure and recovery in its stage, notice and player dock', () => {
  const fs = require('node:fs'), path = require('node:path'), vm = require('node:vm');
  const script = fs.readFileSync(path.join(__dirname, '../crates/fsonos-api/src/remote/dashboard.js'), 'utf8');
  const begin = script.indexOf('  function render(state) {'), end = script.indexOf('  function renderHero() {', begin);
  assert.ok(begin >= 0 && end > begin);
  const nodes = new Map(), element = () => ({ textContent: '', hidden: false, dataset: {}, append() {}, replaceChildren() {}, removeAttribute() {} });
  const $ = id => { if (!nodes.has(id)) nodes.set(id, element()); return nodes.get(id); };
  const item = { zone: z(), state: p(z(), { track: null, transport_state: 'stopped' }), fresh: true };
  const state = { items: [item], selected: 'Studio@S2', initialized: true, active: true, connected: true, error: '', message: '' };
  const context = { C, $, disposed: false, demo: false, controller: { selected: () => item },
    el: element, icon: element, artKey: '', visualKey: '', selectedKey: state.selected,
    renderer: { track() {} }, renderRooms() {}, renderMap() {}, renderHero() {}, timing() {}, controls() {}, workspace: null };
  const render = vm.runInNewContext(script.slice(begin, end) + '\nrender;', context);
  for (const transport_status of ['ERROR_OCCURRED', 'OK', null]) {
    item.state.transport_status = transport_status; render(state);
    const failed = transport_status === 'ERROR_OCCURRED';
    assert.equal($('stage-status').textContent, failed ? 'PLAYBACK ERROR' : 'STOPPED');
    assert.equal($('playback-notice').hidden, !failed);
    assert.equal($('dock-target').textContent.includes('Playback error'), failed);
    if (failed) assert.match($('playback-notice').textContent, /Studio \+ Kitchen · S2: The speaker reported a playback error/);
  }
  item.state.transport_status = 'ERROR_OCCURRED'; item.fresh = false; render(state);
  assert.equal($('stage-status').textContent, 'WAITING FOR FRESH STATE');
  assert.equal($('playback-notice').hidden, true, 'an old error is not presented as fresh speaker state');
});


test('Find speakers scans once from an empty house, keeps partial diagnostics, and opens the first discovered group', async () => {
  const f = fixture(), m = f.model, gate = deferred();
  f.setZones([]); await m.refresh();
  assert.equal(m.selected(), undefined);
  f.hook((url, body) => {
    assert.deepEqual([url, body], ['/discovery/refresh', {}]);
    return gate.promise;
  });
  const scan = m.findSpeakers();
  assert.equal(m.state.discovery.pending, true);
  assert.equal(await m.findSpeakers(), false);
  gate.resolve({ players: [{ household: 'S1', room: 'Studio', model: 'One' }],
    unreachable: [['192.0.2.4', 'Device description timed out']], ssdp_error: 'Multicast unavailable' });
  assert.equal(await scan, true);
  assert.deepEqual(m.state.discovery.report, { players: ['Studio · S1'],
    issues: ['192.0.2.4: Device description timed out', 'LAN discovery: Multicast unavailable'] });
  f.hook(null); f.setZones([z()]); await m.refresh();
  assert.equal(m.state.selected, 'Studio@S2', 'the first playable target comes from live topology');
  assert.deepEqual(f.writes(), [{ url: '/discovery/refresh', body: {} }]);
});

test('Find speakers preserves policy errors and Retry-After; an explicit later scan recovers', async () => {
  const f = fixture(), m = f.model;
  f.hook(() => { throw Object.assign(new Error('Discovery denied'), { code: 'POLICY_DENIED', hint: 'Ask the owner.', retryAfter: 4000 }); });
  assert.equal(await m.findSpeakers(), false);
  assert.match(m.state.discovery.error, /POLICY_DENIED.*Discovery denied.*Ask the owner.*4 seconds/);
  assert.equal(m.canDiscover(), false); assert.equal(await m.findSpeakers(), false);
  f.time(5000); assert.equal(m.canDiscover(), true);
  f.hook(() => ({ players: [], unreachable: [], ssdp_error: null }));
  assert.equal(await m.findSpeakers(), true);
  assert.deepEqual(m.state.discovery.report, { players: [], issues: [] });
  assert.equal(f.writes().length, 2); assert.equal(m.state.uncertain, false);
});

test('malformed or obsolete scans do not replace device diagnostics or trigger automatic discovery', async () => {
  const f = fixture(), m = f.model, gate = deferred();
  f.hook(() => ({ players: [], unreachable: [['192.0.2.5']], ssdp_error: null }));
  assert.equal(await m.findSpeakers(), false); assert.match(m.state.discovery.error, /could not be read/);
  f.hook(() => gate.promise);
  const run = m.findSpeakers(); m.suspend(); m.resume();
  assert.equal(await m.findSpeakers(), false, 'the old scan must drain first');
  gate.resolve({ players: [], unreachable: [], ssdp_error: null });
  assert.equal(await run, false); assert.equal(m.state.discovery.report, null);
  assert.equal(f.writes().length, 2); assert.equal(await fixture({ demo: true }).model.findSpeakers(), false);
});

test('the delivered Find speakers button follows discovery with only a passive household refresh', async () => {
  const fs = require('node:fs'), path = require('node:path'), vm = require('node:vm');
  const assets = path.join(__dirname, '../crates/fsonos-api/src/remote');
  const html = fs.readFileSync(path.join(assets, 'dashboard.html'), 'utf8');
  assert.equal(html.match(/id="find-speakers"/g)?.length, 1);
  const js = fs.readFileSync(path.join(assets, 'dashboard.js'), 'utf8');
  const start = js.indexOf("  $('find-speakers').addEventListener"), end = js.indexOf("  $('refresh').addEventListener", start);
  assert.ok(start >= 0 && end > start);
  let callback, accepted = false;
  const refreshes = [];
  vm.runInNewContext(js.slice(start, end), { controller: { findSpeakers: async () => accepted },
    $: () => ({ addEventListener: (_, fn) => { callback = fn; } }), kick: (...args) => refreshes.push(args) });
  await callback(); assert.deepEqual(refreshes, []);
  accepted = true; await callback(); assert.deepEqual(refreshes, [[]]);
});

test('discovery diagnostics render as text in the empty House view and remain visible in Map view', () => {
  const fs = require('node:fs'), path = require('node:path'), vm = require('node:vm');
  const script = fs.readFileSync(path.join(__dirname, '../crates/fsonos-api/src/remote/dashboard.js'), 'utf8');
  const begin = script.indexOf('  function renderRooms(state)'), end = script.indexOf('  function renderMap(state)', begin);
  assert.ok(begin >= 0 && end > begin);
  const nodes = new Map(), el = (_tag, _class, copy = '') => ({ textContent: copy, children: [],
    append(item) { this.children.push(item); }, replaceChildren() { this.children = []; } });
  const $ = id => { if (!nodes.has(id)) nodes.set(id, el()); return nodes.get(id); };
  const render = vm.runInNewContext(script.slice(begin, end) + '\nrenderRooms;', {
    C, $, el, discoveryShown: null, roomKey: '', document: { activeElement: null },
  });
  const state = { items: [], initialized: true, discovery: { pending: true, report: null, error: '' } };
  render(state);
  assert.match($('discovery-status').textContent, /Looking for speakers/);
  assert.match($('rooms').children[0].textContent, /Find speakers/);
  $('rooms').hidden = true;
  state.discovery = { pending: false, report: { players: ['Office · S1'], issues: ['192.0.2.9: <timed out>'] }, error: '' };
  render(state);
  assert.match($('discovery-status').textContent, /Found 1 Sonos device/);
  assert.equal($('discovery-details').open, true);
  assert.deepEqual($('discovery-devices').children.map(row => row.textContent), ['Office · S1', '192.0.2.9: <timed out>']);
});
