// Create native saved music from the same reviewed selection in both remotes.
'use strict';
const { test } = require('node:test');
const assert = require('node:assert/strict');
const Phone = require('../crates/fsonos-api/src/remote/source-player.js');
const Dashboard = require('../crates/fsonos-api/src/remote/dashboard-source.js');
const Core = require('../crates/fsonos-api/src/remote/dashboard-core.js');
const copy = value => structuredClone(value);
const uri = n => 'spotify:track:' + String(n).padStart(22, '0');
const episode = 'spotify:episode:' + 'x'.repeat(22);
const deferred = () => { let resolve; const promise = new Promise(done => { resolve = done; }); return { promise, resolve }; };
async function until(check) { for (let i = 0; i < 300 && !check(); ++i) await Promise.resolve(); assert.ok(check()); }

async function fixture(kind, empty = false) {
  const zones = ['S1', 'S2'].map(household => ({ household, coordinator_room: 'Den', members: ['Den'], transport_state: 'paused' }));
  const catalogs = new Map(zones.map(zone => ['Den@' + zone.household, empty ? [] : [{ id: 'SQ:7', title: 'Selected <mix>' }]]));
  const saved = new Map(), calls = [], state = { verifies: 0, lane: 0, changed: false };
  let reader, writer, api, controller, serial = 10;
  function read(url) {
    const parsed = new URL(url, 'http://localhost'), query = Object.fromEntries(parsed.searchParams);
    if (parsed.pathname === '/zones') return copy(zones);
    if (parsed.pathname === '/schedules') return [];
    if (parsed.pathname === '/sonos/playlists') return copy(catalogs.get(query.zone));
    if (parsed.pathname.endsWith('/state')) {
      const target = decodeURIComponent(parsed.pathname.split('/')[2]);
      return { zone: copy(zones.find(zone => 'Den@' + zone.household === target)), transport_state: 'paused', volume: 20,
        mute: false, track: { uri: 'fixture:owner-playing', title: 'Current music' } };
    }
    throw new Error('Unexpected read: ' + url);
  }
  function write(url, body, count = body.tracks.length) {
    assert.equal(url, '/sonos/playlists/create', 'only a new saved playlist is written');
    assert.deepEqual(Object.keys(body).sort(), ['title', 'tracks', 'zone']);
    const playlist = { id: 'SQ:' + serial++, title: body.title };
    catalogs.get(body.zone).push(playlist); saved.set(body.zone + '/' + playlist.id, copy(body.tracks.slice(0, count)));
    return { done: 'Created selected playlist ' + playlist.id, zone: 'Den', playlist: copy(playlist), revision: 'created:' + serial,
      total: count, source_uris: body.tracks.map(track => track.source_uri), titles: body.tracks.map(track => track.title || track.source_uri), logged: true };
  }
  const call = async (url, body) => {
    calls.push({ url, body: copy(body) });
    return body === undefined ? reader ? reader(url, read) : read(url) : writer ? writer(url, body, write) : write(url, body);
  };
  const routed = async (name, args = {}) => {
    const route = Phone.routes[name] || { zones: ['GET', '/zones'], state: ['GET', '/zones/{room}/state'] }[name];
    assert.ok(route, 'known endpoint ' + name);
    const path = route[1].replace('{room}', encodeURIComponent(args.params?.room));
    return call(path + (args.query ? '?' + new URLSearchParams(args.query) : ''), route[0] === 'POST' ? args.body : undefined);
  };
  if (kind === 'phone') api = Phone.model({ call: routed, execute: async (_, work) => { ++state.lane; return work(); } });
  else {
    controller = Core.model({ call, changed: () => api?.observe() });
    api = Dashboard.model({ call, controller });
    assert.equal(await controller.refresh(), true); controller.connection(true);
  }
  const tracks = [{ source_uri: uri(2), title: 'Track <two>' }, { source_uri: episode, title: 'Episode & story' },
    { source_uri: uri(2), title: 'Track <two>' }];
  const selection = { group: Phone.groups(zones)[0], tracks, verify: async check => {
    ++state.verifies; check();
    if (state.changed) throw new Error('The selected cached page changed.');
    return copy(tracks);
  } };
  assert.equal(await api.offerTracks(selection), true);
  assert.equal(api.manager.editTitle(' Selected <mix> '), true);
  calls.length = 0; state.verifies = 0;
  return { api, controller, manager: api.manager, calls, catalogs, saved, zones, state, selection,
    read(fn) { reader = fn; }, write(fn) { writer = fn; },
    writes: () => calls.filter(call => call.body !== undefined),
    review: () => api.manager.review('create'),
  };
}

for (const kind of ['phone', 'dashboard']) {
  for (const empty of [false, true]) test(kind + ': creates exact mixed occurrences in ' + (empty ? 'an empty' : 'an existing') + ' catalog without playback', async () => {
    const f = await fixture(kind, empty), other = copy(f.catalogs.get('Den@S2'));
    assert.equal(f.manager.canCreate(), true); assert.equal(f.manager.canReview(), false, 'creation needs no existing destination');
    const reviewed = await f.review(); assert.ok(reviewed);
    assert.equal(reviewed.title, 'Selected <mix>'); assert.equal(f.state.verifies, 1);
    assert.deepEqual(reviewed.cached.tracks, f.selection.tracks);
    assert.equal(f.writes().length, 0);
    assert.equal(await f.manager.confirm(reviewed), true); assert.equal(await f.manager.confirm(reviewed), false);
    assert.equal(f.state.verifies, 2); assert.equal(f.writes().length, 1);
    const result = f.manager.state.result; assert.equal(result.status, 'accepted'); assert.equal(result.playlist.id, 'SQ:10');
    assert.deepEqual(f.saved.get('Den@S1/SQ:10'), f.selection.tracks);
    assert.deepEqual(f.catalogs.get('Den@S2'), other);
    assert.equal(f.catalogs.get('Den@S1').length, empty ? 1 : 2, 'equal titles remain distinct');
    assert.equal(f.manager.state.cached, null);
    assert.ok(f.calls.every(call => !/\/queue|\/play(?:\/|$)/.test(call.url)), 'the playing queue is not a staging area');
    if (kind === 'phone') assert.equal(f.state.lane, 1);
  });

  test(kind + ': changed source or group retires creation before dispatch', async () => {
    for (const change of ['source', 'group', 'closed']) {
      const f = await fixture(kind), reviewed = await f.review(); assert.ok(reviewed);
      if (change === 'source') f.state.changed = true;
      if (change === 'group') f.zones[0].members.push('Office');
      if (change === 'closed') f.api.close();
      assert.equal(await f.manager.confirm(reviewed), false); assert.equal(f.writes().length, 0);
    }
  });

  test(kind + ': two confirmations share one dispatched creation', async () => {
    const f = await fixture(kind), reviewed = await f.review(), wait = deferred();
    f.write(async (url, body, write) => { await wait.promise; return write(url, body); });
    const first = f.manager.confirm(reviewed); await until(() => f.writes().length === 1);
    assert.equal(await f.manager.confirm(reviewed), false); wait.resolve();
    assert.equal(await first, true); assert.equal(f.writes().length, 1);
  });

  test(kind + ': partial creation retains the selection and requires original-household observation', async () => {
    const f = await fixture(kind), reviewed = await f.review(), selected = f.manager.state.cached;
    f.write((url, body, write) => { const result = write(url, body, 1); throw new Error(result.playlist.id + ': 1 of 3 selected occurrences confirmed; lost reply.'); });
    assert.equal(await f.manager.confirm(reviewed), false);
    assert.equal(f.manager.state.result.status, 'uncertain'); assert.ok(f.manager.state.recovery);
    assert.equal(f.manager.state.cached, selected); assert.equal(f.manager.canCreate(), false);
    assert.equal(f.manager.clearCached(), false); assert.equal(await f.review(), null); assert.equal(f.writes().length, 1);
    f.api.close();
    if (kind === 'phone') await f.api.refresh(); else { f.controller.select('Den@S2'); f.api.open(); }
    f.calls.length = 0;
    assert.ok(await f.manager.recover());
    assert.equal(f.manager.state.result.status, 'observed'); assert.equal(f.manager.state.recovery, null);
    assert.equal(f.manager.state.cached, null, 'observed partial work cannot resubmit the old selection');
    assert.deepEqual(f.manager.state.result.tracks, f.selection.tracks);
    assert.match(f.manager.state.result.detail, /SQ:10/);
    assert.match(f.manager.state.result.detail, /do not prove which request created them/);
    assert.ok(f.calls.filter(call => call.url.startsWith('/sonos/')).every(call => new URL(call.url, 'http://localhost').searchParams.get('zone') === 'Den@S1'));
    assert.equal(f.writes().length, 0);
    assert.equal(await f.manager.confirm(reviewed), false, 'recovery never replays creation');
  });

  test(kind + ': incomplete or mismatched receipts stay uncertain; logging loss stays successful', async () => {
    for (const replace of [
      value => ({ ...value, playlist: { id: 'SQ:7', title: value.playlist.title } }),
      value => ({ ...value, playlist: { ...value.playlist, title: 'Different title' } }),
      value => ({ ...value, total: 2 }),
      value => ({ ...value, source_uris: [episode, uri(2), uri(2)] }),
      value => ({ ...value, revision: '' }),
    ]) {
      const f = await fixture(kind), reviewed = await f.review();
      f.write((url, body, write) => replace(write(url, body)));
      assert.equal(await f.manager.confirm(reviewed), false); assert.ok(f.manager.state.recovery);
      assert.equal(f.writes().length, 1); assert.equal(await f.manager.confirm(reviewed), false);
    }
    const f = await fixture(kind), reviewed = await f.review();
    f.write((url, body, write) => ({ ...write(url, body), logged: false }));
    assert.equal(await f.manager.confirm(reviewed), true); assert.equal(f.manager.state.recovery, null);
    assert.match(f.manager.state.result.detail, /action log could not be written/);
    assert.equal(f.writes().length, 1);
  });

  test(kind + ': invalid new title stops before source and catalog reads', async () => {
    for (const title of ['', ' \n ', 'Bad\u0000title', 'é'.repeat(512)]) {
      const f = await fixture(kind); assert.equal(f.manager.editTitle(title), true);
      assert.equal(await f.review(), null); assert.equal(f.calls.length, 0);
      assert.equal(f.writes().length, 0);
    }
  });

  test(kind + ': shared component creates a playlist from an empty catalog with an ordered text review', async () => {
    class Element {
      constructor(tag) { this.tag = tag; this.children = []; this.events = new Map(); this.attributes = {}; this.value = ''; this.textContent = ''; }
      append(...nodes) { this.children.push(...nodes); }
      replaceChildren(...nodes) { this.children = nodes; }
      setAttribute(key, value) { this.attributes[key] = value; }
      addEventListener(key, fn) { this.events.set(key, fn); }
      set innerHTML(_) { assert.fail('Selected metadata must render as text'); }
    }
    const f = await fixture(kind, true), descendants = node => [node, ...node.children.flatMap(descendants)];
    const panel = Phone.playlistManagerPanel(f.manager, { createElement: tag => new Element(tag) });
    const find = label => descendants(panel.node).find(node => node.textContent === label);
    panel.render(false);
    const title = descendants(panel.node).find(node => node.attributes['aria-label'] === 'Title for selected-track playlist');
    assert.equal(title.disabled, false); title.value = 'New <story> & songs'; title.events.get('input')(); panel.render(false);
    assert.equal(find('Review new playlist').disabled, false); assert.equal(find('Review selected additions').disabled, true);
    find('Review new playlist').events.get('click')(); await until(() => f.manager.state.pending); panel.render(false);
    const nodes = descendants(panel.node), text = nodes.map(node => node.textContent).join(' ');
    assert.match(text, /New <story> & songs.*S1/); assert.match(text, /Equal titles create separate playlists/);
    assert.match(text, /Current playback, loaded queues and the DJ continue unchanged/);
    const order = nodes.find(node => node.attributes['aria-label'] === 'Reviewed new playlist tracks in order');
    assert.deepEqual(order.children.map(node => node.textContent), f.selection.tracks.map(track => track.title + ' · ' + track.source_uri));
    const confirm = find('Create Sonos playlist'); confirm.events.get('click')(); confirm.events.get('click')();
    await until(() => f.manager.state.result?.status === 'accepted'); panel.render(false);
    assert.equal(f.writes().length, 1); assert.equal(f.manager.state.result.playlist.title, 'New <story> & songs');
  });
}
