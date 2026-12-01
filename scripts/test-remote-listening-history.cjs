'use strict';
const { test } = require('node:test');
const assert = require('node:assert/strict');
const http = require('node:http');
const history = require('../crates/fsonos-api/src/remote/listening-history.js');
const play = (extra = {}) => ({ source_uri: 'spotify:track:0000000000000000000001', played_at: 1792360800,
  title: '<Whole work & song>', artist: 'Earth, Wind & Fire', room: 'Study', ...extra });
const delayed = () => { let resolve, reject; const promise = new Promise((a, b) => { resolve = a; reject = b; }); return { promise, resolve, reject }; };
const fixture = (call = async () => [play()]) => {
  const calls = [];
  const m = history.model({ now: () => 1234, call: async (...args) => { calls.push(args); return { items: await call(...args), next_before: null }; } });
  return { m, calls };
};

test('lazy read-only model uses the public history route and an explicit bounded window', async () => {
  const { m, calls } = fixture();
  assert.deepEqual(history.routes, { listeningHistory: ['GET', '/history/page'], listeningGroups: ['GET', '/zones'] });
  assert.equal(calls.length, 0);
  assert.equal(await m.refresh(), true);
  assert.equal(calls[0][0], 'listeningHistory');
  assert.deepEqual(calls[0][1].query, { limit: 20 });
  assert.equal(calls[0][1].signal.aborted, false);
  assert.equal(m.state.observedAt, 1234);
  assert.equal(m.state.stale, false);
  m.search('fire'); assert.equal(calls.length, 1);
});

test('preserves duplicate listens and server order despite nonmonotonic timestamps', () => {
  const input = [play(), play({ played_at: 1 }), play()];
  const rows = history.playsOf(input, 20);
  assert.equal(rows.length, 3);
  assert.deepEqual(rows.map((r) => r.played_at), [1792360800, 1, 1792360800]);
  input[0].title = 'Changed'; assert.equal(rows[0].title, '<Whole work & song>');
  assert.throws(() => rows.push(play()));
  assert.throws(() => { rows[0].title = 'Changed'; });
});

test('unknown metadata and renderer sources remain visible without inventing identities', () => {
  const rows = history.playsOf([{ source_uri: 'x-rincon:synthetic-old-group', played_at: 0 }], 20);
  assert.deepEqual(rows[0], { source_uri: 'x-rincon:synthetic-old-group', played_at: 0, title: null, artist: null, room: null });
  assert.equal(history.playsOf([play({ title: null, room: null, artist: null })], 20)[0].room, null);
});

test('malformed and oversized snapshots fail as a whole', () => {
  for (const value of [null, {}, Array(21).fill(play()), [null], [play({ source_uri: '' })],
    [play({ played_at: '123' })], [play({ played_at: Infinity })], [play({ played_at: 8640000000001 })],
    [play({ room: {} })], [play({ title: ['x'] })], [play({ artist: 4 })], [play({ title: 'x'.repeat(65537) })]]) {
    assert.throws(() => history.playsOf(value, 20));
  }
  assert.throws(() => history.playsOf([], 1000));
});

test('current groups retain household-qualified targets independently of recorded room labels', () => {
  const choices = history.groupsOf(groups());
  assert.deepEqual(choices, [
    { target: 'Study@S1', label: 'Study + Hall (S1)' },
    { target: 'Study@S2', label: 'Study (S2)' },
  ]);
  assert.ok(Object.isFrozen(choices)); assert.ok(Object.isFrozen(choices[0]));
  for (const value of [null, {}, [null], [{ household: 'S1', coordinator_room: 'Study', members: [] }],
    [groups()[0], groups()[0]], [{ ...groups()[0], members: ['Other'] }]]) assert.throws(() => history.groupsOf(value));
});

test('window changes discard older results, including a late reply ignoring abort', async () => {
  const old = delayed(); let n = 0;
  const { m, calls } = fixture(() => ++n === 1 ? old.promise : Promise.resolve([play({ title: 'New' })]));
  const first = m.refresh();
  assert.equal(m.window(100), true); assert.equal(calls[0][1].signal.aborted, true);
  assert.equal(await m.refresh(), true);
  old.resolve([play({ title: 'Old' })]); assert.equal(await first, false);
  assert.equal(m.state.rows[0].title, 'New');
  assert.deepEqual(calls[1][1].query, { limit: 100 });
});

test('a later refresh wins and an old error cannot replace its outcome', async () => {
  const old = delayed(); let n = 0;
  const { m } = fixture(() => ++n === 1 ? old.promise : Promise.resolve([]));
  const first = m.refresh(); await m.refresh(); old.reject(new Error('obsolete failure'));
  assert.equal(await first, false); assert.equal(m.state.error, ''); assert.equal(m.state.loaded, true);
});

for (const stop of ['close', 'dispose']) test(`${stop} aborts reads and rejects late results`, async () => {
  const wait = delayed(), { m, calls } = fixture(() => wait.promise);
  const pending = m.refresh(); m[stop](); assert.equal(calls[0][1].signal.aborted, true);
  wait.resolve([play()]); assert.equal(await pending, false); assert.equal(m.state.loaded, false);
  assert.equal(m.state.open, false); assert.equal(m.state.loading, false);
  if (stop === 'dispose') { assert.equal(await m.refresh(), false); assert.equal(calls.length, 1); }
});

test('failed refreshes preserve a visibly stale snapshot with policy hints', async () => {
  let fail = false;
  const { m } = fixture(async () => { if (fail) throw Object.assign(new Error('POLICY_DENIED'), { hint: 'Allow recent_plays.' }); return [play()]; });
  await m.refresh(); const before = m.state.rows; fail = true;
  assert.equal(await m.refresh(), false); assert.equal(m.state.rows, before);
  assert.equal(m.state.stale, true); assert.equal(m.state.error, 'POLICY_DENIED Allow recent_plays.');
});

test('invalid windows and filters send nothing and do not discard good state', async () => {
  const { m, calls } = fixture(); await m.refresh(); const before = m.state.rows;
  for (const n of [0, -1, 501, 1000, 1.5, '100', null]) assert.equal(m.window(n), false);
  assert.equal(m.search('x'.repeat(2049)), false); assert.equal(m.search([], ''), false);
  assert.equal(m.state.rows, before); assert.equal(calls.length, 1);
});

test('presentation errors cannot turn a successful read into an application failure', async () => {
  const m = history.model({ call: async () => ({ items: [play()], next_before: null }), changed: () => { throw new Error('view failed'); } });
  assert.equal(await m.refresh(), true); assert.equal(m.state.loaded, true);
});

test('real loopback HTTP returns exact literal records and sends only GET history', async (t) => {
  const seen = [];
  const expected = [play({ title: 'Étude <&> 夜' }), play({ title: 'Étude <&> 夜' })];
  const server = http.createServer((req, res) => {
    seen.push([req.method, req.url]); res.setHeader('Content-Type', 'application/json'); res.end(JSON.stringify({ items: expected, next_before: null }));
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise((resolve) => { server.closeAllConnections(); server.close(resolve); }));
  const m = history.model({ call: async (name, { query, signal }) => {
    const [method, path] = history.routes[name];
    return (await fetch(`http://127.0.0.1:${server.address().port}${path}?${new URLSearchParams(query)}`, { method, signal })).json();
  } });
  m.window(100); assert.equal(await m.refresh(), true); assert.deepEqual(m.state.rows, expected);
  assert.deepEqual(seen, [['GET', '/history/page?limit=100']]); m.dispose();
});

const sourcePlayer = require('../crates/fsonos-api/src/remote/source-player.js');
const groups = () => [
  { household: 'S1', coordinator_room: 'Study', members: ['Study', 'Hall'] },
  { household: 'S2', coordinator_room: 'Study', members: ['Study'] },
];
const groupOf = (target) => groups().find((g) => `${g.coordinator_room}@${g.household}` === target);
const tick = () => new Promise((resolve) => setImmediate(resolve));
function playerFixture(extra = {}) {
  const calls = [];
  const m = sourcePlayer.model({ execute: extra.execute, call: async (name, args) => {
    calls.push([name, args]);
    if (extra.call) return extra.call(name, args);
    if (name === 'zones') return groups();
    if (name === 'state') return { zone: groupOf(args.params.room), transport_state: 'playing', track: { uri: 'test:current', title: 'Current', queue_position: 1 } };
    if (name === 'sourceQueueState') return { zone: 'Study', revision: extra.revision?.() ?? 'queue-original', total: 3, playing: 1, items: [{ position: 1 }] };
    if (name === 'sourceQueue') return { zone: 'Study', done: 'Added', first: 2, count: 1, playing_queue: true };
    if (name === 'sourcePlay') return { done: 'Playing', changed: true };
    throw new Error(`Unexpected call ${name}`);
  } });
  return { m, calls, writes: () => calls.filter(([name]) => ['sourceQueue', 'sourcePlay'].includes(name)) };
}

test('only a current visible history row can initiate the handoff', async () => {
  const { m } = fixture(); await m.refresh(); const row = m.state.rows[0];
  assert.equal(m.pick(row), row); assert.equal(m.pick({ ...row }), null);
  m.search('not loaded'); assert.equal(m.pick(row), null); m.search('');
  m.close(); assert.equal(m.pick(row), null); await m.refresh(); assert.equal(m.pick(row), null);
  const fresh = m.state.rows[0]; m.window(100); assert.equal(m.pick(fresh), null);
});

test('history handoff transfers only the supported source and an optional bounded title', () => {
  for (const kind of ['track', 'album', 'playlist', 'artist', 'episode', 'show']) {
    const row = play({ source_uri: `spotify:${kind}:0000000000000000000001` });
    const incoming = history.replayOf(row, sourcePlayer.source);
    assert.deepEqual(incoming, { source_uri: row.source_uri, title: row.title });
    assert.ok(Object.isFrozen(incoming));
    assert.equal(Object.hasOwn(incoming, 'room'), false);
    assert.equal(Object.hasOwn(incoming, 'played_at'), false);
  }
  for (const title of [null, 'x'.repeat(257), 'unsafe\nline']) {
    assert.deepEqual(history.replayOf(play({ title }), sourcePlayer.source), { source_uri: play().source_uri });
  }
  const uri = 'https://audio.example.org/Stream%2FName?a=Literal%2BValue';
  assert.equal(history.replayOf(play({ source_uri: uri }), sourcePlayer.source).source_uri, uri);
});

test('unsupported historical sources are never guessed into playable tracks or fetched', async () => {
  for (const source_uri of ['x-rincon:old-speaker', 'x-sonos-spotify:opaque-renderer', 'javascript:alert(1)',
    'spotify:genre:0000000000000000000001', 'spotify:local:0000000000000000000001', 'https://spotify.link/short']) {
    const f = playerFixture();
    assert.throws(() => history.replayOf(play({ source_uri }), sourcePlayer.source));
    assert.equal(await f.m.offer({ source_uri }), false); assert.equal(f.calls.length, 0);
  }
});

test('source imports cannot carry a destination, queue position, action or unknown fields', async () => {
  for (const value of [null, [], {}, { ...play() }, { source_uri: play().source_uri, zone: 'Study@S2' },
    { source_uri: play().source_uri, next: true }, { source_uri: play().source_uri, mode: 'play' },
    { source_uri: play().source_uri, title: 1 }, { source_uri: play().source_uri, title: 'x'.repeat(257) }]) {
    const f = playerFixture(); assert.equal(await f.m.offer(value), false); assert.equal(f.calls.length, 0);
  }
});

for (const kind of ['track', 'album', 'playlist', 'artist', 'episode', 'show']) for (const gen of ['S1', 'S2'])
  for (const mode of ['play', 'next', 'end']) {
  test(`recorded ${kind} reaches ${gen} ${mode} only after selecting, reviewing and confirming`, async () => {
    const f = playerFixture(), row = play({ room: 'Study', source_uri: `spotify:${kind}:0000000000000000000001` });
    assert.equal(await f.m.offer(history.replayOf(row, sourcePlayer.source)), true);
    assert.equal(f.m.state.target, ''); assert.equal(f.m.state.mode, 'play');
    assert.equal(await f.m.review(), false); assert.equal(f.writes().length, 0);
    assert.deepEqual(f.calls.map(([n]) => n), ['zones']);
    assert.equal(f.m.edit('target', `Study@${gen}`), true); f.m.edit('mode', mode);
    assert.equal(await f.m.review(), true); const review = f.m.state.pending;
    assert.equal(f.writes().length, 0);
    assert.equal(await f.m.confirm(review), true); assert.equal(await f.m.confirm(review), false);
    assert.equal(f.writes().length, 1);
    assert.deepEqual(f.writes()[0], [mode === 'play' ? 'sourcePlay' : 'sourceQueue', { body: {
      zone: `Study@${gen}`, source_uri: row.source_uri, title: row.title, ...(mode === 'play' ? {} : { next: mode === 'next' }),
    } }]);
    assert.ok(f.calls.filter(([n]) => n === 'state').every(([, a]) => a.params.room === `Study@${gen}`));
  });
}

for (const kind of ['artist', 'show']) for (const gen of ['S1', 'S2']) {
  test(`recorded ${kind} playback refuses a changed destination queue in ${gen}`, async () => {
    let revision = 'queue-original';
    const f = playerFixture({ revision: () => revision });
    const row = play({ room: 'Study', source_uri: `spotify:${kind}:0000000000000000000001` });
    assert.equal(await f.m.offer(history.replayOf(row, sourcePlayer.source)), true);
    assert.equal(f.m.edit('target', `Study@${gen}`), true);
    assert.equal(await f.m.review(), true);
    const pending = f.m.state.pending;
    assert.equal(f.writes().length, 0, 'a catalog history selection is only reviewed, never played automatically');
    revision = 'queue-replaced';
    assert.equal(await f.m.confirm(pending), false);
    assert.equal(await f.m.confirm(pending), false, 'a stale review cannot be replayed');
    assert.equal(f.writes().length, 0, 'catalog replacement must retain the reviewed destination queue');
    assert.equal(f.m.state.input, row.source_uri); assert.equal(f.m.state.mode, 'play');
    assert.equal(f.m.state.result.status, 'not_sent');
  });
}

test('existing draft and review are preserved until the owner explicitly clears them', async () => {
  const f = playerFixture(); await f.m.refresh(); f.m.edit('target', 'Study@S1');
  f.m.edit('input', 'spotify:track:0000000000000000000002'); await f.m.review();
  const before = f.m.state.pending, calls = f.calls.length;
  assert.equal(await f.m.offer({ source_uri: play().source_uri }), false);
  assert.equal(f.m.state.pending, before); assert.equal(f.calls.length, calls);
  assert.equal(f.m.clearDraft(), true); assert.equal(await f.m.confirm(before), false);
  assert.equal(await f.m.offer({ source_uri: play().source_uri }), true);
  assert.equal(f.m.state.target, ''); assert.equal(f.writes().length, 0);
});

test('closure or a user edit during imported destination discovery defeats late replies', async () => {
  for (const change of ['close', 'clearDraft', 'dispose']) {
    const wait = delayed(), f = playerFixture({ call: () => wait.promise });
    const offering = f.m.offer({ source_uri: play().source_uri }); f.m[change](); wait.resolve(groups());
    assert.equal(await offering, false); assert.equal(f.m.state.target, ''); assert.equal(f.writes().length, 0);
  }
});

test('a dispatched command retains its slot across another offered source or draft clearing', async () => {
  const hold = delayed(); let writes = 0;
  const f = playerFixture({ call: async (name, args) => {
    if (name === 'zones') return groups();
    if (name === 'state') return { zone: groupOf(args.params.room), transport_state: 'stopped' };
    writes++; return hold.promise;
  } });
  await f.m.offer({ source_uri: play().source_uri }); f.m.edit('target', 'Study@S2'); await f.m.review();
  const saving = f.m.confirm(f.m.state.pending); await tick(); assert.equal(writes, 1);
  assert.equal(await f.m.offer({ source_uri: 'spotify:track:0000000000000000000002' }), false);
  assert.equal(f.m.clearDraft(), false); assert.equal(f.m.state.writing, true);
  hold.resolve({ done: 'Played', changed: true }); assert.equal(await saving, true); assert.equal(writes, 1);
});

test('a changed destination or queue revision still rejects the imported source before writing', async () => {
  for (const change of ['group', 'queue']) {
    let drift = false, writes = 0;
    const f = playerFixture({ call: async (name, args) => {
      if (name === 'zones') return drift && change === 'group' ? [groups()[1]] : groups();
      if (name === 'state') return { zone: groups()[0], transport_state: 'playing', track: { uri: 'test:current', queue_position: 1 } };
      if (name === 'sourceQueueState') return { zone: 'Study', revision: drift ? 'new-revision' : 'old-revision', total: 3, playing: 1, items: [{ position: 1 }] };
      writes++; throw new Error('must not send');
    } });
    await f.m.offer({ source_uri: play().source_uri }); f.m.edit('target', 'Study@S1'); f.m.edit('mode', 'next');
    await f.m.review(); drift = true; assert.equal(await f.m.confirm(f.m.state.pending), false);
    assert.equal(writes, 0); assert.equal(f.m.state.result.status, 'not_sent');
  }
});

test('uncertain replay is not retried and clearing a draft retains its outcome evidence', async () => {
  let writes = 0;
  const f = playerFixture({ call: async (name, args) => {
    if (name === 'zones') return groups();
    if (name === 'state') return { zone: groupOf(args.params.room), transport_state: 'stopped' };
    writes++; throw new Error('connection ended after send');
  } });
  await f.m.offer({ source_uri: play().source_uri }); f.m.edit('target', 'Study@S2'); await f.m.review();
  const reviewed = f.m.state.pending;
  assert.equal(await f.m.confirm(reviewed), false); assert.equal(await f.m.confirm(reviewed), false);
  assert.equal(writes, 1); assert.equal(f.m.state.result.status, 'uncertain');
  const receipt = f.m.state.result; f.m.clearDraft(); assert.equal(f.m.state.result, receipt);
});

test('the existing shared command lane can stop a historical replay before dispatch', async () => {
  const f = playerFixture({ execute: async () => { throw new Error('another action is busy'); } });
  await f.m.offer({ source_uri: play().source_uri }); f.m.edit('target', 'Study@S2'); await f.m.review();
  assert.equal(await f.m.confirm(f.m.state.pending), false); assert.equal(f.writes().length, 0);
  assert.equal(f.m.state.result.status, 'not_sent');
});

test('real HTTP history-to-queue flow keeps literal source and selected household with one write', async (t) => {
  const seen = [], row = play({ room: 'Study', title: 'Literal <&> 夜' });
  const server = http.createServer(async (req, res) => {
    let text = ''; for await (const chunk of req) text += chunk;
    const body = text ? JSON.parse(text) : null;
    seen.push([req.method, req.url, body]);
    let answer;
    if (req.url.startsWith('/history/page?')) answer = { items: [row], next_before: null };
    else if (req.url === '/zones') answer = groups();
    else if (req.url.endsWith('/state')) answer = { zone: groups()[1], transport_state: 'stopped' };
    else if (req.method === 'GET') answer = { zone: 'Study', total: 0, revision: 'empty', items: [] };
    else answer = { zone: 'Study', done: 'Queued', first: 1, count: 1, playing_queue: false };
    res.setHeader('Content-Type', 'application/json'); res.end(JSON.stringify(answer));
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise((resolve) => { server.closeAllConnections(); server.close(resolve); }));
  const routes = { ...history.routes, ...sourcePlayer.routes, zones: ['GET', '/zones'], state: ['GET', '/zones/{room}/state'] };
  const call = async (name, { query, params = {}, body, signal } = {}) => {
    const [method, pattern] = routes[name];
    const path = pattern.replace(/\{(\w+)\}/g, (_, key) => encodeURIComponent(params[key]));
    return (await fetch(`http://127.0.0.1:${server.address().port}${path}${query ? '?' + new URLSearchParams(query) : ''}`, {
      method, signal, headers: { 'Content-Type': 'application/json' }, ...(body ? { body: JSON.stringify(body) } : {}),
    })).json();
  };
  const h = history.model({ call }), p = sourcePlayer.model({ call });
  await h.refresh(); await p.offer(history.replayOf(h.pick(h.state.rows[0]), sourcePlayer.source));
  assert.equal(seen.some(([method]) => method !== 'GET'), false);
  p.edit('target', 'Study@S2'); p.edit('mode', 'end'); await p.review(); await p.confirm(p.state.pending);
  assert.deepEqual(seen.filter(([method]) => method !== 'GET'), [['POST', '/queue', { zone: 'Study@S2', source_uri: row.source_uri, title: row.title, next: false }]]);
  assert.match(p.state.result.detail, /did not start/);
});

test('older pages preserve exact occurrence ordering, text cursors, filters and replay identity', async () => {
  const before = '9007199254740995', calls = [];
  const m = history.model({ call: async (_, { query }) => {
    calls.push(query);
    return query.before ? { items: [play({ title: 'Older match', played_at: 300 })], next_before: null }
      : { items: Array.from({ length: 20 }, () => play({ title: 'Newest match', played_at: 100 })), next_before: before };
  } });
  m.search('  match  ', 'Study@S2'); await m.refresh(); const previous = m.state.rows[0];
  assert.deepEqual(calls[0], { limit: 20, query: 'match', zone: 'Study@S2' });
  assert.equal(await m.older(), true); assert.deepEqual(calls[1], { limit: 20, before, query: 'match', zone: 'Study@S2' });
  assert.equal(m.state.query, '  match  '); assert.equal(m.pick(previous), null);
  assert.equal(m.pick(m.state.rows[0])?.title, 'Older match');
  assert.equal(await m.older(), false); assert.equal(calls.length, 2);
  await m.refresh(); assert.deepEqual(calls[2], { limit: 20, query: 'match', zone: 'Study@S2' }); assert.equal(m.state.before, null);
});

test('a late continuation cannot replace a refreshed first page', async () => {
  const gate = delayed(), full = { items: Array(20).fill(play()), next_before: '33' };
  const m = history.model({ call: async (_, { query }) => query.before ? gate.promise : full });
  await m.refresh(); const pending = m.older(); assert.equal(await m.older(), false);
  await m.refresh(); gate.resolve({ items: [], next_before: null });
  assert.equal(await pending, false); assert.equal(m.state.rows.length, 20); assert.equal(m.state.next, '33');
});

test('malformed, increasing and repeated page cursors cannot perpetuate a scan', async () => {
  for (const bad of [undefined, 3, '0', '11', '12', '9x', '9223372036854775808']) {
    const full = Array(20).fill(play());
    const m = history.model({ call: async (_, { query }) => ({ items: full, next_before: query.before ? bad : '11' }) });
    assert.equal(await m.refresh(), true); const previous = m.state.rows;
    assert.equal(await m.older(), false); assert.equal(m.state.rows, previous); assert.equal(m.state.stale, true);
    assert.equal(m.pick(previous[0]), null);
  }
});

test('literal archive search reaches an older match beyond the initial 500 records over HTTP', async t => {
  const needle = 'Étude %_ & 夜', calls = [];
  const archive = Array.from({ length: 900 }, (_, i) => play({ title: i === 850 ? needle : `Other recording ${i}` }));
  const server = http.createServer((req, res) => {
    calls.push([req.method, req.url]);
    const q = new URL(req.url, 'http://fixture.invalid').searchParams;
    const matching = archive.filter(row => !q.get('query') || row.title.toLowerCase().includes(q.get('query').toLowerCase()));
    res.setHeader('Content-Type', 'application/json');
    res.end(JSON.stringify({ items: matching.slice(0, Number(q.get('limit'))), next_before: matching.length > 20 ? '881' : null }));
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise(resolve => { server.closeAllConnections(); server.close(resolve); }));
  const m = history.model({ call: async (name, { query, signal }) => {
    const [method, route] = history.routes[name];
    return (await fetch(`http://127.0.0.1:${server.address().port}${route}?${new URLSearchParams(query)}`, { method, signal })).json();
  } });
  await m.refresh(); assert.ok(m.state.rows.every(row => row.title !== needle));
  const initial = m.state.rows;
  assert.equal(m.search('  ' + needle + '  '), true);
  assert.equal(m.pick(initial[0]), null); assert.equal(await m.older(), false);
  assert.equal(calls.length, 1, 'typing does not scan or send a command');
  assert.equal(await m.refresh(), true);
  assert.equal(m.state.rows.length, 1); assert.equal(m.pick(m.state.rows[0]).title, needle);
  const sent = new URL(calls[1][1], 'http://fixture.invalid');
  assert.equal(sent.searchParams.get('query'), needle); assert.equal(sent.searchParams.has('before'), false);
  assert.equal(calls.length, 2); assert.ok(calls.every(([method]) => method === 'GET'));
});

for (const change of ['query', 'group']) test(`${change} edits retire prior continuation, replay and late replies`, async () => {
  const gate = delayed(), calls = [];
  const m = history.model({ call: async (_, args) => {
    calls.push(args);
    if (args.query.before) return gate.promise;
    return { items: Array(20).fill(play({ title: args.query.query || 'Initial' })), next_before: '100' };
  } });
  m.search('First', 'Study@S1'); await m.refresh(); const first = m.state.rows[0];
  const continuation = m.older();
  m.search(change === 'query' ? 'Second' : 'First', change === 'group' ? 'Study@S2' : 'Study@S1');
  assert.equal(calls[1].signal.aborted, true); assert.equal(m.pick(first), null);
  assert.equal(await m.older(), false); assert.equal(calls.length, 2);
  assert.equal(await m.refresh(), true);
  assert.deepEqual(calls[2].query, { limit: 20, query: change === 'query' ? 'Second' : 'First', zone: change === 'group' ? 'Study@S2' : 'Study@S1' });
  gate.resolve({ items: [play({ title: 'Obsolete continuation' })], next_before: null });
  assert.equal(await continuation, false);
  assert.equal(m.state.rows[0].title, change === 'query' ? 'Second' : 'First');
  assert.equal(m.state.observedRoom, change === 'group' ? 'Study@S2' : 'Study@S1');
});

test('a failed new search retains the observed scope and draft without enabling stale replay', async () => {
  const calls = []; let fail = false;
  const m = history.model({ call: async (_, { query }) => {
    calls.push(query); if (fail) throw new Error('daemon unavailable');
    return { items: [play({ title: query.query })], next_before: null };
  } });
  m.search('Before', 'Study@S1'); await m.refresh(); const previous = m.state.rows;
  m.search('After', 'Study@S2'); fail = true; assert.equal(await m.refresh(), false);
  assert.equal(m.state.rows, previous); assert.equal(m.state.query, 'After'); assert.equal(m.state.room, 'Study@S2');
  assert.equal(m.state.observedQuery, 'Before'); assert.equal(m.state.observedRoom, 'Study@S1');
  assert.equal(m.pick(previous[0]), null); assert.equal(await m.older(), false);
  fail = false; assert.equal(await m.refresh(), true);
  assert.equal(m.state.observedQuery, 'After'); assert.equal(m.state.observedRoom, 'Study@S2');
  assert.equal(m.pick(m.state.rows[0]).title, 'After');
  m.search('', ''); await m.refresh(); assert.deepEqual(calls.at(-1), { limit: 20 });
});

test('archive filters respect the 200 Unicode-character limit and never guess a room from a row', async () => {
  const { m, calls } = fixture(); await m.refresh();
  assert.equal(m.search('😀'.repeat(200), 'Study@S2'), true); await m.refresh();
  assert.deepEqual(calls.at(-1)[1].query, { limit: 20, query: '😀'.repeat(200), zone: 'Study@S2' });
  const count = calls.length;
  assert.equal(m.search('😀'.repeat(201), 'Study@S1'), false); assert.match(m.state.error, /200/);
  assert.equal(m.state.query, '😀'.repeat(201)); assert.equal(m.state.room, 'Study@S1');
  assert.equal(await m.refresh(), false, 'an invalid retained draft cannot submit the previous query');
  assert.equal(m.pick(m.state.rows[0]), null); assert.equal(calls.length, count);
  m.search('  ', ''); await m.refresh(); assert.deepEqual(calls.at(-1)[1].query, { limit: 20 });
});

test('offline group reads leave archive search available and preserve an explicit selected scope', async () => {
  let offline = false;
  const m = history.model({ call: async name => {
    if (name === 'listeningGroups') { if (offline) throw new Error('no live inventory'); return groups(); }
    return { items: [play({ room: null })], next_before: null };
  } });
  assert.equal(await m.refreshGroups(), false, 'closed views are lazy');
  await m.refresh(); assert.equal(await m.refreshGroups(), true);
  m.search('old music', 'Study@S2'); await m.refresh(); offline = true;
  assert.equal(await m.refreshGroups(), false); assert.equal(m.state.room, 'Study@S2');
  assert.match(m.state.groupsError, /offline players/); assert.equal(m.state.observedRoom, 'Study@S2');
  m.search('old music', ''); assert.equal(await m.refresh(), true);
  assert.equal(m.pick(m.state.rows[0]).room, null); assert.equal(m.state.observedRoom, '');
});

for (const end of ['close', 'dispose']) test(`${end} fences group-list reads independently of archive reads`, async () => {
  const gate = delayed(), calls = [];
  const m = history.model({ call: async (name, args) => {
    calls.push([name, args]);
    return name === 'listeningGroups' ? gate.promise : { items: [], next_before: null };
  } });
  await m.refresh(); const pending = m.refreshGroups(); m[end]();
  assert.equal(calls.at(-1)[1].signal.aborted, true);
  gate.resolve(groups()); assert.equal(await pending, false);
  assert.deepEqual(m.state.groups, []); assert.equal(m.state.groupsLoading, false);
});

function historyDocument() {
  const nodes = [];
  class Element {
    constructor(tag) { this.tagName = tag.toUpperCase(); this.children = []; this.attributes = new Map();
      this.events = new Map(); this.value = ''; this.open = false; this._text = ''; nodes.push(this); }
    set textContent(value) { this._text = String(value); this.children = []; }
    get textContent() { return this._text + this.children.map(child => typeof child === 'string' ? child : child.textContent).join(''); }
    append(...children) { this.children.push(...children); }
    replaceChildren(...children) { this._text = ''; this.children = [...children]; }
    setAttribute(key, value) { this.attributes.set(key, String(value)); if (key === 'disabled') this.disabled = true; }
    getAttribute(key) { return this.attributes.get(key) ?? null; }
    addEventListener(key, fn) { const list = this.events.get(key) || []; list.push(fn); this.events.set(key, list); }
    fire(key, extra = {}) { for (const fn of this.events.get(key) || []) fn({ target: this, preventDefault() {}, ...extra }); }
    click() { if (!this.disabled) this.fire('click'); }
  }
  const doc = { hidden: false, createElement: tag => new Element(tag), addEventListener() {}, removeEventListener() {} };
  const el = (tag, attrs = {}, ...children) => {
    const node = doc.createElement(tag);
    for (const [key, value] of Object.entries(attrs)) {
      if (value === false) continue;
      if (key === 'text') node.textContent = value;
      else if (key === 'onclick') node.addEventListener('click', value);
      else node.setAttribute(key, value === true ? '' : value);
    }
    node.append(...children); return node;
  };
  return { doc, el, nodes,
    labeled: name => nodes.find(node => node.getAttribute('aria-label') === name),
    button: name => nodes.find(node => node.tagName === 'BUTTON' && node.textContent === name),
    details: () => nodes.find(node => node.tagName === 'DETAILS' && node.getAttribute('class') === 'listening-history') };
}

for (const surface of ['phone', 'dashboard']) test(`${surface} archive controls submit filters to the daemon and retain offline scope`, async () => {
  const ui = historyDocument(), calls = []; let liveGroups = groups();
  const read = async (path, options = {}) => {
    calls.push([path, options]);
    return path === '/zones' ? liveGroups : { items: [play({ title: 'Server matched title' })], next_before: null };
  };
  const panel = surface === 'dashboard' ? history.dashboard({ document: ui.doc, call: read })
    : history.panel({ document: ui.doc, el: ui.el, call: (name, options) =>
      read(history.routes[name][1] + (options.query ? '?' + new URLSearchParams(options.query) : ''), options) });
  assert.equal(calls.length, 0);
  ui.details().open = true; ui.details().fire('toggle'); await tick();
  assert.equal(calls.length, 2); assert.ok(calls.some(([path]) => path === '/zones'));
  const query = ui.labeled('Search recorded listening'), group = ui.labeled('History recorded under current group');
  assert.deepEqual(group.children.map(option => option.getAttribute('value')), ['', 'Study@S1', 'Study@S2']);
  query.value = '  Étude %_ & 夜  '; query.fire('input');
  assert.equal(calls.length, 2); assert.equal(panel.model.state.stale, true);
  query.fire('keydown', { key: 'Enter', isComposing: false }); await tick();
  let sent = new URL(calls.at(-1)[0], 'http://fixture.invalid');
  assert.equal(sent.searchParams.get('query'), 'Étude %_ & 夜'); assert.equal(sent.searchParams.has('before'), false);
  group.value = 'Study@S2'; group.fire('change'); await tick();
  sent = new URL(calls.at(-1)[0], 'http://fixture.invalid');
  assert.equal(sent.searchParams.get('zone'), 'Study@S2'); assert.equal(sent.searchParams.get('query'), 'Étude %_ & 夜');
  assert.equal(panel.model.state.observedRoom, 'Study@S2');
  liveGroups = []; ui.button('Refresh groups').click(); await tick();
  assert.equal(group.value, 'Study@S2');
  assert.match(group.children.at(-1).textContent, /Study@S2.*not in current group list/);
  const count = calls.length; query.value = 'x'.repeat(201); query.fire('input');
  ui.button('Search listening history').click(); await tick(); assert.equal(calls.length, count);
  assert.match(panel.model.state.error, /200/); assert.equal(panel.model.state.stale, true);
  panel.dispose();
});

for (const surface of ['phone', 'dashboard']) test(`${surface} navigates retained cursors in both directions and retries the exact failed page`, async () => {
  const ui = historyDocument(), calls = [];
  const middle = '9007199254740994', last = '9007199254740993';
  let fail = false;
  const read = async path => {
    const url = new URL(path, 'http://fixture.invalid');
    if (url.pathname === '/zones') return groups();
    const before = url.searchParams.get('before');
    calls.push(Object.fromEntries(url.searchParams));
    if (fail) throw new Error('House temporarily unreachable');
    return { items: Array(20).fill(play({ title: before ?? 'Newest' })),
      next_before: before === null ? middle : before === middle ? last : null };
  };
  const panel = surface === 'dashboard' ? history.dashboard({ document: ui.doc, call: read })
    : history.panel({ document: ui.doc, el: ui.el, call: (name, { query }) =>
      read(history.routes[name][1] + (query ? '?' + new URLSearchParams(query) : '')) });
  const click = async name => { ui.button(name).click(); await tick(); };
  const query = ui.labeled('Search recorded listening');
  query.value = 'Quartet';
  ui.details().open = true; ui.details().fire('toggle'); await tick();
  const room = ui.labeled('History recorded under current group');
  room.value = 'Study@S2'; room.fire('change'); await tick();
  assert.equal(ui.button('Newer plays').disabled, true);
  await click('Older plays');
  const stale = panel.model.state.rows[0];
  fail = true;
  await click('Older plays');
  assert.equal(panel.model.pick(stale), null);
  assert.equal(ui.button('Retry failed page').hidden, false);
  const failedRead = calls.at(-1);
  assert.deepEqual(failedRead, { limit: '20', query: 'Quartet', zone: 'Study@S2', before: last });
  fail = false; await click('Retry failed page');
  assert.deepEqual(calls.at(-1), failedRead);
  assert.equal(panel.model.state.rows[0].title, last);
  assert.equal(ui.button('Retry failed page').hidden, true);
  assert.equal(ui.button('Older plays').disabled, true);
  fail = true; await click('Newer plays');
  fail = false; await click('Retry failed page');
  assert.equal(panel.model.state.rows[0].title, middle);
  await click('Newer plays');
  assert.equal(panel.model.state.rows[0].title, 'Newest');
  assert.equal(ui.button('Newer plays').disabled, true);
  assert.deepEqual(calls.slice(2).map(call => call.before ?? null), [middle, last, last, middle, middle, null]);
  panel.dispose();
});

test('history edits, page-size changes and closing retire failed-page retry and the return path', async () => {
  for (const change of [m => m.search('Changed'), m => m.search('', 'Study@S2'), m => m.window(100), m => m.close()]) {
    let calls = 0, fail = false;
    const m = history.model({ call: async (_, { query }) => {
      ++calls;
      if (fail) throw new Error('read failed');
      return { items: Array(20).fill(play()), next_before: query.before ? '10' : '20' };
    } });
    await m.refresh(); await m.older();
    fail = true; await m.older();
    assert.equal(m.state.canRetry, true);
    change(m); assert.equal(await m.retry(), false); assert.equal(await m.newer(), false);
    assert.equal(m.state.canRetry, false); assert.equal(m.state.hasNewer, false);
    assert.equal(calls, 3);
    m.dispose();
  }
});
