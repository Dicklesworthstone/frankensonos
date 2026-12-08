'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const Scenes = require('../crates/fsonos-api/src/remote/scenes.js');
const SceneQueue = require('../crates/fsonos-api/src/remote/scene-queue.js');
const DjDirection = require('../crates/fsonos-api/src/remote/dj-direction.js');
const DashboardSession = require('../crates/fsonos-api/src/remote/dashboard-session.js');
const Schedules = require('../crates/fsonos-api/src/remote/schedules.js');

const row = (extra = {}) => ({
  name: 'Evening',
  saved: 1_900_000_000,
  revision: 'scene-v1:fixture-evening',
  groups: [{ coordinator: 'Living Room@S2', members: ['Kitchen@S2'],
    source: { kind: 'favorite', name: 'Dinner Mix' }, playing: true }],
  volumes: { 'Living Room@S2': 28, 'Kitchen@S2': 24 },
  mutes: { 'Living Room@S2': false, 'Kitchen@S2': false },
  ...extra,
});
const deferred = () => {
  let resolve, reject;
  const promise = new Promise((ok, no) => { resolve = ok; reject = no; });
  return { promise, resolve, reject };
};
const queueReference = () => ({ coordinator: 'RINCON_SYNTHETIC', household: 'Sonos_fixture',
  update_id: 17, track: 3, position_secs: 70, play_mode: 'SHUFFLE_NOREPEAT', boot_seq: 9 });
const queueRow = () => row({ groups: [{ ...row().groups[0], source: { kind: 'queue', queue: queueReference() } }] });
const backupRow = () => row({ groups: [{ ...row().groups[0], source: { kind: 'queue_backup', queue: { ...queueReference(), total: 4 } } }] });

function fixture(initial = [row()]) {
  let rows = structuredClone(initial);
  const writes = [];
  let reads = 0;
  const call = async (name, options = {}) => {
    if (name === 'scenes') { reads += 1; return structuredClone(rows); }
    if (name === 'scene') {
      const found = rows.find((r) => r.name === options.params.name);
      if (!found) throw new Error('missing');
      return structuredClone(found);
    }
    writes.push({ name, ...structuredClone(options) });
    if (name === 'sceneSave') {
      const previous = rows.find(r => r.name.toLowerCase() === options.params.name.toLowerCase());
      assert.equal(options.body.expected_revision, previous?.revision || 'absent');
      const saved = row({ name: options.params.name, saved: row().saved + 1, revision: 'scene-v1:fixture-saved' });
      rows = rows.filter((r) => r.name !== saved.name).concat(saved);
      return structuredClone(saved);
    }
    if (name === 'sceneDelete') {
      assert.equal(options.body.expected_revision, rows.find(r => r.name === options.params.name).revision);
      rows = rows.filter((r) => r.name !== options.params.name);
      return { deleted: options.params.name, done: 'deleted' };
    }
    if (name === 'sceneApplyReviewed') {
      return { scene: options.params.name, done: 'applied', changed: true, complete: true,
        steps: ['Living Room plays'], failed: [], skipped: [], notes: [] };
    }
    throw new Error(name);
  };
  return { control: Scenes.model({ call }), writes, reads: () => reads,
    set: (value) => { rows = structuredClone(value); } };
}

test('TV scenes can be reviewed and selected for routines across browser surfaces', () => {
  const group = { coordinator: 'Den@S2', members: ['Hall@S2'], source: { kind: 'tv_input' } };
  const scene = row({ groups: [group] });
  assert.match(Scenes.detail(Scenes.sceneOf(scene)), /TV audio from the leading room/);
  assert.match(DashboardSession.sceneSource(DashboardSession.scene(scene).groups[0].source), /TV audio/);
  assert.equal(Schedules.scenesOf([scene])[0].name, scene.name);
  for (const read of [Scenes.sceneOf, DashboardSession.scene, scene => Schedules.scenesOf([scene])]) {
    assert.throws(() => read(row({ groups: [{ ...group, playing: false }] })));
    assert.throws(() => read(row({ groups: [{ ...group, source: { ...group.source, uri: 'other' } }] })));
  }
});

test('scene decoding freezes a complete definition and rejects malformed house state', () => {
  const scene = Scenes.sceneOf(row());
  assert.equal(Object.isFrozen(scene), true);
  assert.equal(Object.isFrozen(scene.groups), true);
  assert.equal(scene.revision, row().revision);
  assert.equal(scene.groups[0].source.name, 'Dinner Mix');
  for (const bad of [
    row({ name: '' }),
    row({ saved: 1.5 }),
    row({ revision: 42 }),
    row({ revision: '' }),
    row({ revision: 'absent' }),
    row({ revision: 'bad\nrevision' }),
    row({ groups: [{ coordinator: '', members: [], source: { kind: 'keep' } }] }),
    row({ groups: [{ coordinator: 'A', members: ['A'], source: { kind: 'keep' } }] }),
    row({ groups: [{ coordinator: 'A', members: [], source: { kind: 'bogus' } }] }),
    row({ volumes: { A: 101 } }),
    row({ mutes: { A: 'false' } }),
  ]) assert.throws(() => Scenes.sceneOf(bad));
  assert.throws(() => Scenes.scenesOf([row(), row()]), /duplicate/);
});

test('signature ignores save time but binds every operational field', () => {
  const a = Scenes.sceneOf(row());
  assert.equal(Scenes.signature(a), Scenes.signature(Scenes.sceneOf(row({ saved: a.saved + 10 }))));
  assert.notEqual(Scenes.signature(a), Scenes.signature(Scenes.sceneOf(row({
    volumes: { ...row().volumes, 'Kitchen@S2': 25 },
  }))));
  assert.notEqual(Scenes.signature(a), Scenes.signature(Scenes.sceneOf(row({ revision: 'scene-v1:private-change' }))));
});

const directedRow = (direction = { constraints: { include_genres: ['jazz'], include_artists: ['Earth, Wind & Fire'] }, for_secs: 7200 }) =>
  row({ groups: [{ ...row().groups[0], source: { kind: 'dj', direction } }] });

test('saved DJ directions preserve all filters and exact remaining seconds', () => {
  const constraints = {
    include_composers: ['Composer A'], exclude_composers: ['Composer B'],
    include_artists: ['Earth, Wind & Fire'], exclude_artists: ['Artist B'],
    include_genres: ['jazz'], exclude_genres: ['pop'], periods: ['baroque'], exclude_periods: ['romantic'],
    decades: [1960], exclude_decades: [1980], include_keywords: ['piano'], exclude_keywords: ['vocal'],
    min_work_minutes: 3, max_work_minutes: 40, energy_bias: -1, allow_long_works: true, strict: true,
  };
  const value = { constraints, for_secs: 17 };
  const decoded = Scenes.sceneOf(directedRow(value));
  assert.deepEqual(decoded.groups[0].source.direction, value);
  assert.equal(Object.isFrozen(decoded.groups[0].source.direction.constraints.include_artists), true);
  assert.match(Scenes.detail(decoded), /Earth, Wind & Fire/);
  assert.match(Scenes.detail(decoded), /17 seconds on each start/);
  const original = Scenes.signature(decoded);
  for (const [field, current] of Object.entries(constraints)) {
    const changed = structuredClone(value);
    changed.constraints[field] = Array.isArray(current) ? [] : typeof current === 'boolean' ? false : null;
    if (field === 'energy_bias') changed.constraints[field] = 0;
    assert.notEqual(Scenes.signature(Scenes.sceneOf(directedRow(changed))), original, field);
  }
  assert.notEqual(Scenes.signature(Scenes.sceneOf(directedRow({ ...value, for_secs: 18 }))), original);
});

test('explicit automatic directions stay distinct from absent legacy steering', () => {
  const automatic = Scenes.sceneOf(directedRow({}));
  const absent = directedRow({}); delete absent.groups[0].source.direction;
  assert.notEqual(Scenes.signature(automatic), Scenes.signature(Scenes.sceneOf(absent)));
  assert.match(Scenes.detail(automatic), /automatic program \(clears current steering\)/);
  assert.equal(DjDirection.signature(undefined), null);
  assert.equal(DjDirection.signature(null), null);
  assert.equal(DjDirection.signature({}), DjDirection.signature({ constraints: {}, for_secs: null }));
});

test('malformed and misplaced reusable directions never enter the scene catalog', () => {
  for (const direction of [[], 'jazz', { expires_at: 12 }, { for_secs: 60 },
    { constraints: null }, { constraints: { unknown_filter: true } },
    { constraints: { energy_bias: 3 } }, { constraints: { periods: ['future'] } },
    { constraints: { include_artists: [17] } }, { constraints: { include_genres: ['jazz'] }, for_secs: 0 },
    { constraints: { include_genres: ['jazz'] }, for_secs: 604801 }]) {
    assert.throws(() => Scenes.sceneOf(directedRow(direction)));
  }
  const hidden = directedRow({}); hidden.groups[0].source.kind = 'keep';
  assert.throws(() => Scenes.sceneOf(hidden));
});

test('a changed saved DJ direction blocks an already reviewed scene apply', async () => {
  for (const direction of [{ constraints: { include_genres: ['classical'] }, for_secs: 7200 },
    { constraints: { include_genres: ['jazz'], include_artists: ['Earth, Wind & Fire'] }, for_secs: 60 }, {}]) {
    const f = fixture([directedRow()]); await f.control.refresh();
    assert.equal(f.control.review('apply', 'Evening'), true);
    const pending = f.control.state.pending;
    f.set([directedRow(direction)]);
    assert.equal(await f.control.confirm(pending), false);
    assert.deepEqual(f.writes, []);
  }
});

test('queue scene decoding retains the selected occurrence and explains the unchanged-queue requirement', () => {
  const scene = Scenes.sceneOf(queueRow());
  assert.deepEqual(scene.groups[0].source.queue, queueReference());
  assert.equal(Object.isFrozen(scene.groups[0].source.queue), true);
  assert.match(Scenes.detail(scene), /track #3 at 1:10/);
  assert.match(Scenes.detail(scene), /original player and unchanged queue/);
  assert.match(Scenes.detail(scene), /Queue contents are not saved/);
  const unknown = SceneQueue.read({ ...queueReference(), play_mode: undefined, boot_seq: undefined, household: undefined });
  assert.equal(unknown.play_mode, null);
  assert.equal(unknown.boot_seq, null);
  assert.doesNotMatch(SceneQueue.describe(unknown), /NORMAL/);
});

test('malformed queue references cannot enter the scene list', () => {
  for (const change of [q => { q.coordinator = ''; }, q => { q.household = 1; },
    q => { q.track = 0; }, q => { q.track = 2.5; }, q => { q.position_secs = -1; },
    q => { q.update_id = 2 ** 32; }, q => { q.play_mode = 'unsupported'; }, q => { q.boot_seq = -1; }]) {
    const scene = queueRow(); change(scene.groups[0].source.queue);
    assert.throws(() => Scenes.scenesOf([scene]), /queue reference/);
  }
  const missing = queueRow(); delete missing.groups[0].source.queue;
  assert.throws(() => Scenes.sceneOf(missing));
  const hidden = queueRow(); hidden.groups[0].source.kind = 'keep';
  assert.throws(() => Scenes.sceneOf(hidden));
});

test('queue backups retain their count and expose replacement and undo limits', () => {
  const scene = Scenes.sceneOf(backupRow());
  assert.equal(scene.groups[0].source.queue.total, 4);
  assert.match(Scenes.detail(scene), /Saved queue backup, 4 entries, track #3 at 1:10/);
  assert.match(Scenes.detail(scene), /replaces the original player’s current queue/);
  assert.match(Scenes.detail(scene), /Bounded queue undo is available only after a complete verified scene on unchanged groups/);
  for (const total of [undefined, null, 0, 2, 1001, 3.5, '4']) {
    const bad = backupRow(); bad.groups[0].source.queue.total = total;
    assert.throws(() => Scenes.sceneOf(bad));
  }
  const mislabeled = backupRow(); mislabeled.groups[0].source.kind = 'queue';
  assert.throws(() => Scenes.sceneOf(mislabeled));
  const changed = backupRow(); changed.groups[0].source.queue.total = 5;
  assert.notEqual(Scenes.signature(scene), Scenes.signature(Scenes.sceneOf(changed)));
});

test('the scene signature binds every queue identity, position and mode field', () => {
  const original = Scenes.signature(Scenes.sceneOf(queueRow()));
  for (const [field, value] of Object.entries({ coordinator: 'RINCON_OTHER', household: 'Sonos_other',
    update_id: 18, track: 4, position_secs: 0, play_mode: 'REPEAT_ONE', boot_seq: 10 })) {
    const changed = queueRow(); changed.groups[0].source.queue[field] = value;
    assert.notEqual(Scenes.signature(Scenes.sceneOf(changed)), original, field);
  }
});

test('queue scene apply sends once and changed recall references retire the review', async () => {
  const f = fixture([queueRow()]); await f.control.refresh();
  assert.equal(f.control.review('apply', 'Evening'), true);
  const reviewed = f.control.state.pending;
  assert.equal(await f.control.confirm(reviewed), true);
  assert.equal(await f.control.confirm(reviewed), false);
  assert.equal(f.writes.length, 1);
  assert.deepEqual(f.writes[0].body, { expected_revision: queueRow().revision });

  const g = fixture([queueRow()]); await g.control.refresh();
  g.control.review('apply', 'Evening'); const stale = g.control.state.pending;
  const changed = queueRow(); changed.groups[0].source.queue.track = 4; g.set([changed]);
  assert.equal(await g.control.confirm(stale), false);
  assert.equal(g.writes.length, 0);
});

test('both embedded clients load the shared queue contract before their scene consumers', () => {
  const fs = require('node:fs'), path = require('node:path'), vm = require('node:vm');
  const root = path.join(__dirname, '../crates/fsonos-api/src');
  const remote = fs.readFileSync(path.join(root, 'http/remote.rs'), 'utf8');
  const dashboard = fs.readFileSync(path.join(root, 'http/remote/dashboard.rs'), 'utf8');
  assert.match(remote, /\{SCENE_QUEUE_SCRIPT\}\\n\{SCENES_SCRIPT\}/);
  assert.match(dashboard, /\{SCENE_QUEUE\}[\s\S]*\{SESSION\}/);
  assert.match(remote, /\{DIRECTION_SCRIPT\}[\s\S]*\{SCHEDULES_SCRIPT\}[\s\S]*\{STEERING_SCRIPT\}/);
  assert.match(dashboard, /\{DJ_DIRECTION\}[\s\S]*\{SESSION\}/);
  const context = vm.createContext({ input: JSON.stringify(queueRow()), ROUTES: {},
    document: { getElementById: () => null } });
  vm.runInContext(fs.readFileSync(path.join(root, 'remote/scene-queue.js'), 'utf8') + '\n'
    + fs.readFileSync(path.join(root, 'remote/dj-direction.js'), 'utf8') + '\n'
    + fs.readFileSync(path.join(root, 'remote/scenes.js'), 'utf8')
    + '\nglobalThis.result = ScenesRemote.detail(ScenesRemote.sceneOf(JSON.parse(input)));', context);
  assert.match(context.result, /track #3 at 1:10/);
  context.input = JSON.stringify(directedRow());
  vm.runInContext('globalThis.result = ScenesRemote.detail(ScenesRemote.sceneOf(JSON.parse(input)));', context);
  assert.match(context.result, /Earth, Wind & Fire/);
  assert.match(context.result, /2 hours on each start/);
});

test('opening, reviewing and cancelling are read-only', async () => {
  const f = fixture();
  assert.equal(await f.control.refresh(), true);
  assert.equal(f.control.review('apply', 'Evening'), true);
  f.control.cancel();
  assert.equal(await f.control.confirm(null), false);
  assert.deepEqual(f.writes, []);
});

test('apply rechecks list and exact scene, then sends one reviewed fade', async () => {
  const f = fixture();
  await f.control.refresh();
  f.control.editFade('12');
  assert.equal(f.control.review('apply', 'Evening'), true);
  const p = f.control.state.pending;
  assert.equal(await f.control.confirm(p), true);
  assert.deepEqual(f.writes, [{
    name: 'sceneApplyReviewed',
    params: { name: 'Evening' },
    body: { fade_secs: 12, expected_revision: row().revision },
  }]);
  assert.equal(f.reads(), 2);
  assert.equal(f.control.state.loaded, false);
});

test('immediate recall sends the revision without a fade', async () => {
  const f = fixture();
  await f.control.refresh();
  f.control.editFade('0');
  f.control.review('apply', 'Evening');
  assert.equal(await f.control.confirm(f.control.state.pending), true);
  assert.deepEqual(f.writes[0].body, { expected_revision: row().revision });
});

test('legacy unversioned scenes can still be recalled after both rereads', async () => {
  const f = fixture([row({ revision: null })]);
  await f.control.refresh();
  assert.equal(f.control.review('apply', 'Evening'), true);
  assert.equal(await f.control.confirm(f.control.state.pending), true);
  assert.deepEqual(f.writes[0].body, {});
});

test('invalid fades never reach the daemon', async () => {
  for (const value of ['-1', '61', '1.5', 'x']) {
    const f = fixture();
    await f.control.refresh();
    f.control.editFade(value);
    assert.equal(f.control.review('apply', 'Evening'), false);
    assert.deepEqual(f.writes, []);
  }
});

test('capture creates a new scene and overwrites only the reviewed existing definition', async () => {
  let f = fixture([]);
  await f.control.refresh();
  f.control.editName('Morning');
  assert.equal(f.control.review('capture'), true);
  assert.equal(await f.control.confirm(f.control.state.pending), true);
  assert.deepEqual(f.writes[0], { name: 'sceneSave', params: { name: 'Morning' }, body: { expected_revision: 'absent' } });

  f = fixture();
  await f.control.refresh();
  f.control.editName('Evening');
  assert.equal(f.control.review('capture'), true);
  assert.equal(await f.control.confirm(f.control.state.pending), true);
  assert.equal(f.writes.length, 1);
});

test('queue backup capture sends the reviewed option once and changing it cancels review', async () => {
  const writes = [];
  const control = Scenes.model({ call: async (name, options = {}) => {
    if (name === 'scenes') return [];
    assert.equal(name, 'sceneSave');
    writes.push(structuredClone(options));
    return backupRow();
  } });
  await control.refresh(); control.editName('Evening'); control.editBackupQueues(true);
  assert.equal(control.review('capture'), true);
  const old = control.state.pending;
  control.editBackupQueues(false);
  assert.equal(control.state.pending, null);
  assert.equal(await control.confirm(old), false);
  assert.deepEqual(writes, []);
  control.editBackupQueues(true); control.review('capture');
  const reviewed = control.state.pending;
  assert.equal(await control.confirm(reviewed), true);
  assert.equal(await control.confirm(reviewed), false);
  assert.deepEqual(writes, [{ params: { name: 'Evening' }, body: { backup_queues: true, expected_revision: 'absent' } }]);
});

test('a bookmark reply cannot confirm requested queue backup capture and is never replayed', async () => {
  let writes = 0;
  const control = Scenes.model({ call: async (name) => {
    if (name === 'scenes') return [];
    writes += 1; return queueRow();
  } });
  await control.refresh(); control.editName('Evening'); control.editBackupQueues(true);
  control.review('capture'); const reviewed = control.state.pending;
  assert.equal(await control.confirm(reviewed), false);
  assert.match(control.state.message, /did not confirm the reviewed queue capture option/);
  assert.equal(await control.confirm(reviewed), false);
  assert.equal(writes, 1);
});

test('capture aborts when existence or the overwritten definition changes', async () => {
  const newOne = fixture([]);
  await newOne.control.refresh();
  newOne.control.editName('Evening');
  newOne.control.review('capture');
  const pending = newOne.control.state.pending;
  newOne.set([row()]);
  assert.equal(await newOne.control.confirm(pending), false);
  assert.deepEqual(newOne.writes, []);

  const oldOne = fixture();
  await oldOne.control.refresh();
  oldOne.control.editName('Evening');
  oldOne.control.review('capture');
  const old = oldOne.control.state.pending;
  oldOne.set([row({ volumes: { 'Living Room@S2': 99 } })]);
  assert.equal(await oldOne.control.confirm(old), false);
  assert.deepEqual(oldOne.writes, []);
});

test('delete rechecks the exact definition and sends once', async () => {
  const f = fixture();
  await f.control.refresh();
  f.control.review('delete', 'Evening');
  assert.equal(await f.control.confirm(f.control.state.pending), true);
  assert.deepEqual(f.writes, [{ name: 'sceneDelete', params: { name: 'Evening' },
    body: { expected_revision: row().revision } }]);
});

test('changed or removed scenes abort apply and delete before any write', async () => {
  for (const action of ['apply', 'delete']) {
    const f = fixture();
    await f.control.refresh();
    f.control.review(action, 'Evening');
    const pending = f.control.state.pending;
    f.set(action === 'apply' ? [row({ groups: [] })] : []);
    assert.equal(await f.control.confirm(pending), false);
    assert.deepEqual(f.writes, []);
    assert.match(f.control.state.message, /changed or was removed/);
  }
});

test('refresh and close invalidate old reviews', async () => {
  const f = fixture();
  await f.control.refresh();
  f.control.review('apply', 'Evening');
  const old = f.control.state.pending;
  await f.control.refresh();
  assert.equal(await f.control.confirm(old), false);
  f.control.review('delete', 'Evening');
  const next = f.control.state.pending;
  f.control.close();
  assert.equal(await f.control.confirm(next), false);
  assert.deepEqual(f.writes, []);
});

test('closing during preflight prevents an unsent mutation', async () => {
  const wait = deferred();
  let sceneReads = 0, writes = 0;
  const control = Scenes.model({ call: async (name) => {
    if (name === 'scenes') return ++sceneReads === 1 ? [row()] : wait.promise;
    if (name === 'scene') return row();
    writes += 1;
    return {};
  } });
  await control.refresh();
  control.review('apply', 'Evening');
  const work = control.confirm(control.state.pending);
  control.close();
  wait.resolve([row()]);
  assert.equal(await work, false);
  assert.equal(writes, 0);
});

test('uncertain mutation replies never replay and require a new refresh', async () => {
  let writes = 0;
  const control = Scenes.model({ call: async (name) => {
    if (name === 'scenes') return [row()];
    if (name === 'scene') return row();
    writes += 1;
    throw new Error('connection closed');
  } });
  await control.refresh();
  control.review('apply', 'Evening');
  const pending = control.state.pending;
  assert.equal(await control.confirm(pending), false);
  assert.equal(await control.confirm(pending), false);
  assert.equal(writes, 1);
  assert.equal(control.review('apply', 'Evening'), false);
  assert.match(control.state.message, /not repeated/);
});

test('partial apply is surfaced as incomplete rather than reported as success', async () => {
  const f = fixture();
  const control = Scenes.model({ call: async (name, options) => {
    if (name === 'scenes') return [row()];
    if (name === 'scene') return row();
    if (name === 'sceneApplyReviewed') {
      f.writes.push({ name, ...options });
      return { scene: 'Evening', done: 'partial', changed: true, complete: false,
        steps: ['one'], failed: [{ step: 'two', error: 'offline' }], skipped: [], notes: [] };
    }
    throw new Error(name);
  } });
  await control.refresh();
  control.review('apply', 'Evening');
  assert.equal(await control.confirm(control.state.pending), false);
  assert.match(control.state.message, /in part/);
  assert.equal(f.writes.length, 1);
});

test('late list reads cannot resurrect a closed panel', async () => {
  const wait = deferred();
  const control = Scenes.model({ call: () => wait.promise });
  const work = control.refresh();
  control.close();
  wait.resolve([row()]);
  assert.equal(await work, false);
  assert.equal(control.state.loaded, false);
});

// This is the actual successful SceneApplyDto wire shape: serde omits empty
// failed/skipped/notes, rather than sending the arrays in the old fixtures.
const applied = (extra = {}) => ({ scene: 'Evening', done: 'applied scene Evening (1 step(s))',
  changed: true, complete: true, steps: ['Living Room plays'], ...extra });
function responder(reply) {
  const writes = [];
  const control = Scenes.model({ call: async (name, options) => {
    if (name === 'scenes') return [row()];
    if (name === 'scene') return row();
    writes.push({ name, ...options });
    return structuredClone(reply);
  } });
  return { control, writes };
}
async function applyReply(reply) {
  const f = responder(reply);
  await f.control.refresh();
  f.control.review('apply', 'Evening');
  const ok = await f.control.confirm(f.control.state.pending);
  return { ...f, ok };
}

test('production success and no-op payloads with omitted empty lists are acknowledged', async () => {
  for (const reply of [applied(), applied({ changed: false, steps: [], done: 'Already matches' })]) {
    const f = await applyReply(reply);
    assert.equal(f.ok, true);
    assert.equal(f.writes.length, 1);
    assert.equal(f.control.state.result.done, reply.done);
    assert.deepEqual(f.control.state.result.failed, []);
    assert.deepEqual(f.control.state.result.skipped, []);
    assert.deepEqual(f.control.state.result.notes, []);
  }
});

test('partial results retain failed steps, skipped rooms and policy notes verbatim', async () => {
  const reply = applied({ complete: false, failed: [{ step: '<room> joins', error: 'Speaker offline' }],
    skipped: ['Missing room left alone'], notes: [{ code: 'VOLUME_CLAMPED', detail: 'Volume capped at 30' }] });
  const f = await applyReply(reply);
  assert.equal(f.ok, false);
  assert.equal(f.writes.length, 1);
  assert.deepEqual(f.control.state.result, reply);
  assert.match(f.control.state.message, /in part/);
  assert.equal(Object.isFrozen(f.control.state.result.failed[0]), true);
});

test('malformed and contradictory apply acknowledgements remain uncertain, never replayed', async () => {
  for (const patch of [{ scene: 'Elsewhere' }, { done: '' }, { steps: [42] }, { failed: null },
    { failed: {} }, { skipped: [null] }, { notes: [{ code: 'X' }] },
    { complete: false }, { complete: true, failed: [{ step: 'Join', error: 'Offline' }] },
    { failed: [{ step: 'Join', error: {} }] }, { changed: false }]) {
    const f = await applyReply(applied(patch));
    assert.equal(f.ok, false, JSON.stringify(patch));
    assert.equal(f.control.state.result, null);
    assert.match(f.control.state.message, /uncertain/i);
    assert.equal(f.control.review('apply', 'Evening'), false);
    assert.equal(f.writes.length, 1);
  }
});

test('closing or disposing during the exact-scene read prevents both apply and deletion', async () => {
  for (const action of ['apply', 'delete']) for (const end of ['close', 'dispose']) {
    const entered = deferred(), wait = deferred();
    let writes = 0;
    const control = Scenes.model({ call: async (name) => {
      if (name === 'scenes') return [row()];
      if (name === 'scene') { entered.resolve(); return wait.promise; }
      writes++;
      return action === 'apply' ? applied() : { deleted: 'Evening', done: 'deleted' };
    } });
    await control.refresh();
    control.review(action, 'Evening');
    const work = control.confirm(control.state.pending);
    await entered.promise;
    control[end]();
    wait.resolve(row());
    assert.equal(await work, false, `${action}/${end}`);
    assert.equal(writes, 0, `${action}/${end}`);
    assert.equal(control.state.writing, false);
  }
});

test('closing after dispatch retains the result and cannot overlap a second write', async () => {
  const entered = deferred(), wait = deferred();
  let writes = 0;
  const control = Scenes.model({ call: async (name) => {
    if (name === 'scenes') return [row()];
    if (name === 'scene') return row();
    writes++;
    entered.resolve();
    return wait.promise;
  } });
  await control.refresh();
  control.review('apply', 'Evening');
  const pending = control.state.pending;
  const work = control.confirm(pending);
  await entered.promise;
  control.close();
  assert.equal(await control.refresh(), false);
  assert.equal(await control.confirm(pending), false);
  wait.resolve(applied());
  assert.equal(await work, true);
  assert.equal(control.state.result.done, applied().done);
  assert.equal(writes, 1);
  await control.refresh();
  assert.equal(control.state.result.done, applied().done, 'refresh does not erase the last outcome');
});

test('blank fade and numeric coercion syntax do not silently authorize an immediate apply', async () => {
  const f = fixture();
  await f.control.refresh();
  for (const value of ['', ' ', '0x10', '1e1', '+2', '00']) {
    f.control.editFade(value);
    assert.equal(f.control.review('apply', 'Evening'), false, value);
  }
  assert.deepEqual(f.writes, []);
});

test('draft edits and cancellation cannot strand an active scene-list read', async () => {
  const wait = deferred();
  const control = Scenes.model({ call: () => wait.promise });
  const work = control.refresh();
  control.editName('New name');
  control.editFade('5');
  control.cancel();
  wait.resolve([row()]);
  assert.equal(await work, true);
  assert.equal(control.state.loading, false);
  assert.equal(control.state.loaded, true);
});

test('map key order alone does not change a reviewed scene definition', () => {
  const a = Scenes.sceneOf(row());
  const b = Scenes.sceneOf(row({ volumes: { 'Kitchen@S2': 24, 'Living Room@S2': 28 },
    mutes: { 'Kitchen@S2': false, 'Living Room@S2': false } }));
  assert.equal(Scenes.signature(a), Scenes.signature(b));
});

const topology = () => [
  { household: 'S1', coordinator_room: 'Den', members: ['Den', 'Hall'] },
  { household: 'S2', coordinator_room: 'Den', members: ['Den', 'Studio'] },
];
const SPOTIFY_ID = '0123456789ABCDEFabcdef';
const sceneTracks = () => [
  { source_uri: `spotify:track:${SPOTIFY_ID}`, title: 'Opening <img src=x>' },
  { source_uri: `spotify:episode:${'E'.repeat(22)}` },
  { source_uri: `spotify:track:${SPOTIFY_ID}`, title: 'Opening again' },
];
const tracksRow = (tracks = sceneTracks()) => row({ groups: [{ ...row().groups[0], source: { kind: 'tracks', tracks } }] });
const tracksInput = () => sceneTracks().map(track => track.source_uri + (track.title ? ` | ${track.title}` : '')).join('\n');

test('all browser scene readers preserve ordered occurrences and expose every track identity', () => {
  const raw = tracksRow(), phone = Scenes.sceneOf(raw), dashboard = DashboardSession.scene(raw);
  assert.deepEqual(phone.groups[0].source.tracks, sceneTracks());
  assert.deepEqual(dashboard.groups[0].source.tracks, sceneTracks());
  assert.equal(Object.isFrozen(phone.groups[0].source.tracks[0]), true);
  assert.equal(Object.isFrozen(dashboard.groups[0].source.tracks), true);
  assert.deepEqual(JSON.parse(Schedules.scenesOf([raw])[0].details).groups[0].source.tracks, sceneTracks());
  for (const description of [Scenes.detail(phone), DashboardSession.sceneSource(dashboard.groups[0].source)]) {
    assert.match(description, /3 entries; replaces the queue on recall/);
    assert.match(description, /1\. Opening <img src=x>/);
    assert.match(description, /2\. spotify:episode:/);
    assert.match(description, /3\. Opening again/);
  }
  const ten = Array.from({ length: 10 }, () => sceneTracks()[0]);
  assert.equal(Scenes.sceneOf(tracksRow(ten)).groups[0].source.tracks.length, 10);
  assert.equal(Scenes.sceneOf(row()).groups[0].source.tracks, undefined);
  assert.equal(SceneQueue.readTracks([{ ...sceneTracks()[0], title: '🎵'.repeat(256) }])[0].title.length, 512);
});

test('all browser readers reject malformed, oversized and misplaced concrete selections', () => {
  const good = sceneTracks()[0];
  const badTracks = [undefined, null, [], Array(11).fill(good), [null],
    [{ ...good, source_uri: 'spotify:track:short' }], [{ ...good, source_uri: `spotify:album:${SPOTIFY_ID}` }],
    [{ ...good, source_uri: `https://open.spotify.com/track/${SPOTIFY_ID}` }],
    [{ ...good, source_uri: `Spotify:track:${SPOTIFY_ID}` }], [{ ...good, title: '' }],
    [{ ...good, title: ' ' }], [{ ...good, title: 7 }], [{ ...good, title: '🎵'.repeat(257) }],
    [{ ...good, title: 'bad\u0001title' }], [{ ...good, account: 'unexpected' }]];
  const readers = [Scenes.sceneOf, DashboardSession.scene, value => Schedules.scenesOf([value])];
  for (const read of readers) {
    for (const tracks of badTracks) {
      const value = tracksRow(); value.groups[0].source.tracks = tracks;
      assert.throws(() => read(value), JSON.stringify(tracks));
    }
    for (const extra of [{ name: 'Other source' }, { uri: 'x-file:other' }, { mood: 'other' },
      { direction: {} }, { playlist: {} }, { queue: {} }, { kind: 'keep' }]) {
      const value = tracksRow(); Object.assign(value.groups[0].source, extra);
      assert.throws(() => read(value), JSON.stringify(extra));
    }
  }
});

test('ordered scene entry accepts full Spotify links and optional titles without sorting or dropping repeats', () => {
  const input = `\n https://open.spotify.com/intl-fr/embed/track/${SPOTIFY_ID}?si=fixture | First | extra\n`
    + `spotify:episode:${'E'.repeat(22)}\nspotify:track:${SPOTIFY_ID} | Repeated\n`;
  assert.deepEqual(Scenes.trackSelection(input), [
    { source_uri: `spotify:track:${SPOTIFY_ID}`, title: 'First | extra' }, sceneTracks()[1],
    { source_uri: `spotify:track:${SPOTIFY_ID}`, title: 'Repeated' },
  ]);
  for (const raw of ['', `spotify:album:${SPOTIFY_ID}`, 'https://spotify.link/unresolved',
    'x-file:unsupported', Array(11).fill(`spotify:track:${SPOTIFY_ID}`).join('\n'),
    `spotify:track:${SPOTIFY_ID} | ${'a'.repeat(257)}`]) assert.throws(() => Scenes.trackSelection(raw));
});

test('every ordered selection field is bound to the reviewed scene identity', async () => {
  const original = Scenes.signature(Scenes.sceneOf(tracksRow()));
  for (const editTracks of [tracks => tracks.reverse(), tracks => tracks.pop(),
    tracks => { tracks[0].title = 'Different title'; }, tracks => { tracks[0].source_uri = `spotify:track:${'B'.repeat(22)}`; }]) {
    const changed = sceneTracks(); editTracks(changed);
    assert.notEqual(Scenes.signature(Scenes.sceneOf(tracksRow(changed))), original);
    const f = fixture([tracksRow()]); await f.control.refresh();
    assert.equal(f.control.review('apply', 'Evening'), true);
    const pending = f.control.state.pending;
    f.set([tracksRow(changed)]);
    assert.equal(await f.control.confirm(pending), false);
    assert.deepEqual(f.writes, []);
  }
});

test('custom ordered scenes save once with explicit playback and never dispatch music', async () => {
  for (const playing of ['play', 'pause']) {
    const f = await editor();
    group(f, 'Den@S1', 'tracks', tracksInput(), ['Hall@S1']);
    f.control.editGroup(f.control.state.draft.groups[0], 'playing', playing);
    assert.equal(await f.control.reviewDefinition(), true, f.control.state.message);
    const pending = f.control.state.pending;
    assert.deepEqual(f.writes, []);
    assert.deepEqual(pending.prepared.body.groups[0], { coordinator: 'Den@S1', members: ['Hall@S1'],
      source: { kind: 'tracks', tracks: sceneTracks() }, playing: playing === 'play' });
    if (playing === 'pause') assert.match(Scenes.detail(pending.prepared.preview), /without starting playback/);
    assert.equal(await f.control.confirm(pending), true, f.control.state.message);
    assert.equal(await f.control.confirm(pending), false);
    assert.deepEqual(f.writes.map(write => write.name), ['sceneSave']);
    assert.match(f.control.state.message, /No playback was changed/);
    assert.ok(f.reads.every(read => ['scenes', 'zones', 'sceneSave'].includes(read.name)), 'concrete selections need no current music or DJ reads');
  }
});

test('ordered scene edits, regrouping and closed preflight invalidate the unsent custom definition', async () => {
  for (const change of ['edit', 'group', 'close']) {
    const f = await editor(); group(f, 'Den@S1', 'tracks', tracksInput(), ['Hall@S1']);
    assert.equal(await f.control.reviewDefinition(), true);
    const pending = f.control.state.pending;
    if (change === 'edit') f.control.editGroup(f.control.state.draft.groups[0], 'value', sceneTracks()[1].source_uri);
    if (change === 'group') f.zones[0].members.pop();
    if (change === 'close') {
      const wait = deferred(); f.hook = async name => name === 'zones' ? wait.promise : undefined;
      const saving = f.control.confirm(pending);
      await new Promise(setImmediate); f.control.close(); wait.resolve(structuredClone(f.zones));
      assert.equal(await saving, false);
    } else assert.equal(await f.control.confirm(pending), false);
    assert.deepEqual(f.writes, []);
  }
});

test('changed or lost ordered-scene acknowledgements remain uncertain and are never replayed', async () => {
  for (const change of ['order', 'title', 'repeat', 'lost']) {
    const f = await editor(); group(f, 'Den@S1', 'tracks', tracksInput());
    assert.equal(await f.control.reviewDefinition(), true);
    let attempts = 0;
    f.hook = async (name, args) => {
      if (name !== 'sceneSave') return undefined;
      attempts++;
      if (change === 'lost') throw new Error('The storage acknowledgement was lost');
      const saved = { name: args.params.name, saved: 1, ...structuredClone(args.body) }, tracks = saved.groups[0].source.tracks;
      if (change === 'order') tracks.reverse();
      if (change === 'title') tracks[0].title = 'Unexpected metadata';
      if (change === 'repeat') tracks.pop();
      return saved;
    };
    const pending = f.control.state.pending;
    assert.equal(await f.control.confirm(pending), false, change);
    assert.equal(await f.control.confirm(pending), false, change);
    assert.equal(await f.control.reviewDefinition(), false, change);
    assert.equal(attempts, 1, change);
    assert.equal(f.control.state.saved, null);
    assert.match(f.control.state.message, /uncertain/);
  }
});

function sceneDocument() {
  const listeners = new Map();
  const document = { activeElement: null,
    addEventListener(name, handler) { listeners.set(name, [...(listeners.get(name) || []), handler]); },
    removeEventListener(name, handler) { listeners.set(name, (listeners.get(name) || []).filter(item => item !== handler)); },
    dispatchEvent(event) { for (const handler of listeners.get(event.type) || []) handler(event); return !event.defaultPrevented; } };
  class Element {
    constructor(tag) {
      this.tagName = tag.toUpperCase(); this.children = []; this.attributes = new Map(); this.events = new Map();
      this.disabled = false; this.open = false; this.type = tag === 'input' ? 'text' : tag;
      this.value = ''; this.checked = false; this.selectionStart = 0; this.selectionEnd = 0;
    }
    append(...children) { this.children.push(...children); }
    replaceChildren(...children) { this.children = children; }
    set textContent(value) { this.children = [String(value)]; }
    get textContent() { return this.children.map(child => typeof child === 'string' ? child : child.textContent).join(''); }
    set innerHTML(_) { throw new Error('Scene labels must remain text'); }
    setAttribute(name, value) {
      this.attributes.set(name, String(value));
      if (['disabled', 'open', 'checked'].includes(name)) this[name] = true;
      else if (['type', 'id'].includes(name) || name === 'value' && this.tagName !== 'TEXTAREA') this[name] = String(value);
    }
    getAttribute(name) { return this.attributes.get(name) ?? null; }
    contains(other) { return this === other || this.children.some(child => child instanceof Element && child.contains(other)); }
    descendants() { return this.children.flatMap(child => child instanceof Element ? [child, ...child.descendants()] : []); }
    querySelectorAll(selector) {
      const match = /^\[([^=\]]+)(?:="([^"]*)")?\]$/.exec(selector);
      return this.descendants().filter(child => match && child.attributes.has(match[1])
        && (match[2] === undefined || child.getAttribute(match[1]) === match[2]));
    }
    querySelector(selector) { return this.querySelectorAll(selector)[0] || null; }
    addEventListener(name, handler) { this.events.set(name, [...(this.events.get(name) || []), handler]); }
    async dispatch(name) { if (!this.disabled) for (const handler of this.events.get(name) || []) await handler({ target: this }); }
    focus() { document.activeElement = this; }
    setSelectionRange(start, end) { this.selectionStart = start; this.selectionEnd = end; }
  }
  document.createElement = tag => new Element(tag);
  const source = require('node:fs').readFileSync(require('node:path').join(__dirname, '../crates/fsonos-api/src/remote/remote.js'), 'utf8');
  const helper = source.slice(source.indexOf('function el('), source.indexOf('\nlet toastTimer'));
  return { document, el: require('node:vm').runInNewContext(`${helper}\nel`, { document }) };
}

test('actual custom-scene panel keeps multiline input, reviews order and silently saves through its buttons', async t => {
  const prior = global.document, dom = sceneDocument(); global.document = dom.document;
  t.after(() => { if (prior === undefined) delete global.document; else global.document = prior; });
  const f = editorFixture(), panel = Scenes.panel({ call: f.call, el: dom.el });
  t.after(() => panel.dispose());
  const control = key => {
    const found = panel.node.querySelector(`[data-scene-focus="${key}"]`);
    assert.ok(found, `missing ${key}`); return found;
  };
  const set = async (key, value, event = 'change') => { control(key).value = value; await control(key).dispatch(event); };
  panel.node.open = true; await panel.node.dispatch('toggle'); await new Promise(setImmediate);
  await control('new-definition').dispatch('click');
  await set('name', 'Ordered evening', 'input'); await control('add-group').dispatch('click');
  await set('leader-1', 'Den@S1'); await set('source-1', 'tracks');
  const input = control('tracks-1'); assert.equal(input.tagName, 'TEXTAREA');
  assert.equal(input.getAttribute('aria-label'), 'Group 1 tracks in playback order');
  input.value = tracksInput(); input.focus(); input.selectionStart = 8; input.selectionEnd = 13;
  await input.dispatch('input');
  assert.equal(control('tracks-1').value, tracksInput());
  assert.equal(dom.document.activeElement, control('tracks-1'));
  assert.equal(control('tracks-1').selectionStart, 8); assert.equal(control('tracks-1').selectionEnd, 13);
  await set('playing-1', 'pause');
  await control('review-definition').dispatch('click');
  assert.match(panel.node.textContent, /1\. Opening <img src=x>[\s\S]*2\. spotify:episode:[\s\S]*3\. Opening again/);
  assert.match(panel.node.textContent, /without starting playback/);
  assert.match(panel.node.textContent, /Saving does not play or regroup anything/);
  assert.equal(control('tracks-1').disabled, true);
  assert.deepEqual(f.writes, []);
  const oldConfirm = control('confirm');
  await control('cancel').dispatch('click');
  await set('tracks-1', `spotify:album:${SPOTIFY_ID}`, 'input');
  await oldConfirm.dispatch('click'); assert.deepEqual(f.writes, []);
  await control('review-definition').dispatch('click');
  assert.match(panel.node.textContent, /complete Spotify track or episode URI/);
  assert.equal(panel.node.querySelector('[data-scene-focus="confirm"]'), null);
  await set('tracks-1', tracksInput(), 'input'); await control('review-definition').dispatch('click');
  await control('confirm').dispatch('click');
  assert.deepEqual(f.writes.map(write => write.name), ['sceneSave']);
  assert.deepEqual(f.writes[0].body.groups[0].source, { kind: 'tracks', tracks: sceneTracks() });
  assert.equal(f.writes[0].body.groups[0].playing, false);
  assert.match(panel.node.textContent, /Saved custom scene “Ordered evening”. No playback was changed/);
  assert.equal(panel.node.descendants().some(node => node.tagName === 'IMG'), false);
});

const librarySelection = () => ({ kind: 'tracks', tracks: sceneTracks(),
  group: { target: 'Den@S1', members: ['Den@S1', 'Hall@S1'] } });

test('phone library handoff checks the current group and creates an editable storage-only scene draft', async () => {
  const f = editorFixture();
  assert.equal(f.control.offerSelection(librarySelection()), true);
  await new Promise(setImmediate);
  assert.equal(f.control.state.name, ''); assert.equal(f.control.state.draft.groups.length, 1);
  const draft = f.control.state.draft.groups[0];
  assert.equal(draft.coordinator, 'Den@S1'); assert.deepEqual(draft.members, ['Hall@S1']);
  assert.deepEqual(Scenes.trackSelection(draft.value), sceneTracks());
  assert.equal(await f.control.reviewDefinition(), false, 'import never invents a scene name');
  f.control.editName('Library choice'); f.control.editGroup(f.control.state.draft.groups[0], 'playing', 'pause');
  assert.equal(await f.control.reviewDefinition(), true); assert.deepEqual(f.writes, []);
  const pending = f.control.state.pending;
  assert.equal(await f.control.confirm(pending), true);
  assert.equal(f.writes.length, 1); assert.equal(f.writes[0].name, 'sceneSave');
  assert.deepEqual(f.writes[0].body.groups[0].source.tracks, sceneTracks());
  assert.equal(f.writes[0].body.groups[0].playing, false);
});

test('phone library handoff does not overwrite drafts or survive changed grouping and closed reads', async () => {
  const existing = await editor(); group(existing, 'Den@S1', 'tracks', tracksInput());
  const oldDraft = existing.control.state.draft;
  assert.equal(existing.control.offerSelection(librarySelection()), false);
  assert.equal(existing.control.state.draft, oldDraft);
  for (const change of ['members', 'coordinator', 'closed']) {
    const f = editorFixture(), wait = deferred();
    if (change === 'members') f.zones[0].members.pop();
    if (change === 'coordinator') f.zones[0].coordinator_room = 'Hall';
    if (change === 'closed') f.hook = async name => name === 'zones' ? wait.promise : undefined;
    assert.equal(f.control.offerSelection(librarySelection()), true);
    if (change === 'closed') { f.control.close(); wait.resolve(f.zones); }
    await new Promise(setImmediate);
    assert.equal(f.control.state.draft, null); assert.equal(f.control.state.loaded, false);
    assert.deepEqual(f.writes, []);
  }
});

test('imported library titles retain newlines, tabs and pipes until their lines are explicitly edited', async () => {
  const f = editorFixture(), selection = librarySelection();
  selection.tracks[0].title = 'First\nSecond\r\nThird\t| remix';
  assert.equal(f.control.offerSelection(selection), true); await new Promise(setImmediate);
  f.control.editName('Full metadata'); f.control.editGroup(f.control.state.draft.groups[0], 'playing', 'pause');
  assert.equal(await f.control.reviewDefinition(), true);
  assert.deepEqual(f.control.state.pending.prepared.body.groups[0].source.tracks, selection.tracks);
  f.control.cancel();
  const draft = f.control.state.draft.groups[0];
  assert.equal(f.control.editGroup(draft, 'value', draft.value.replace('First Second Third', 'Edited title')), true);
  assert.equal(await f.control.reviewDefinition(), true);
  assert.equal(f.control.state.pending.prepared.body.groups[0].source.tracks[0].title, 'Edited title\t| remix');
  assert.equal(f.control.state.draft.groups[0].importedTracks, undefined);
  assert.equal(await f.control.confirm(f.control.state.pending), true); assert.equal(f.writes.length, 1);
});

test('actual phone scene listener accepts a basket, opens its editor and retires the listener on dispose', async t => {
  const prior = global.document, dom = sceneDocument(); global.document = dom.document;
  t.after(() => { if (prior === undefined) delete global.document; else global.document = prior; });
  const f = editorFixture(), panel = Scenes.panel({ call: f.call, el: dom.el });
  const event = () => ({ type: 'fsonos:scene-selection', detail: librarySelection(), defaultPrevented: false,
    preventDefault() { this.defaultPrevented = true; } });
  assert.equal(dom.document.dispatchEvent(event()), false);
  assert.equal(panel.node.open, true);
  await panel.node.dispatch('toggle'); await new Promise(setImmediate);
  const control = key => panel.node.querySelector(`[data-scene-focus="${key}"]`);
  assert.equal(control('tracks-1').value, tracksInput());
  assert.equal(control('leader-1').value, 'Den@S1');
  assert.equal(control('member-1-Hall@S1').checked, true);
  assert.equal(dom.document.dispatchEvent(event()), true, 'a second handoff cannot replace an unfinished draft');
  control('name').value = 'Basket scene'; await control('name').dispatch('input');
  await control('review-definition').dispatch('click'); assert.deepEqual(f.writes, []);
  await control('confirm').dispatch('click');
  assert.equal(f.writes.length, 1); assert.equal(f.writes[0].params.name, 'Basket scene');
  panel.dispose(); assert.equal(dom.document.dispatchEvent(event()), true);
});
const nativeRow = () => row({ groups: [{ coordinator: 'Den@SIM_HOUSEHOLD_S1', members: [], playing: true,
  source: { kind: 'sonos_playlist', name: 'SQ:7',
    playlist: { household: 'SIM_HOUSEHOLD_S1', id: 'SQ:7', title: 'Evening & friends' } } }] });

test('native playlist scene summaries bind the household, exact native id and saved title', () => {
  const saved = Scenes.sceneOf(nativeRow());
  assert.match(Scenes.detail(saved), /Evening & friends.*SQ:7.*SIM_HOUSEHOLD_S1.*replaces the queue/);
  for (const field of ['id', 'household', 'title']) {
    const changed = nativeRow();
    changed.groups[0].source.playlist[field] = field === 'id' ? 'SQ:8' : 'Changed';
    if (field === 'id') changed.groups[0].source.name = 'SQ:8';
    assert.notEqual(Scenes.signature(saved), Scenes.signature(Scenes.sceneOf(changed)));
    const missing = nativeRow(); delete missing.groups[0].source.playlist[field];
    assert.throws(() => Scenes.sceneOf(missing));
  }
  for (const source of [
    { kind: 'sonos_playlist', name: 'SQ:7' },
    { ...nativeRow().groups[0].source, uri: 'file:///untrusted.rsq' },
    { ...nativeRow().groups[0].source, name: 'SQ:8' },
    { kind: 'keep', playlist: nativeRow().groups[0].source.playlist },
  ]) assert.throws(() => Scenes.sceneOf(row({ groups: [{ coordinator: 'Den', members: [], source }] })));
});

test('native catalog choices preserve duplicate titles while requiring unique native ids', () => {
  const list = [{ id: 'SQ:7', title: 'Same title' }, { id: 'SQ:8', title: 'Same title' }];
  const choices = Scenes.sourceChoicesOf('sonos_playlist', list);
  assert.deepEqual(choices.items.map((p) => p.id), ['SQ:7', 'SQ:8']);
  assert.equal(choices.ambiguous, 0);
  for (const bad of [[list[0], list[0]], [{ id: '7', title: 'Missing prefix' }],
    [{ id: 'SQ:7/1', title: 'Track' }], [{ id: 'SQ:7', title: '' }]]) {
    assert.throws(() => Scenes.sourceChoicesOf('sonos_playlist', bad));
  }
});

test('the native playlist chooser saves the reviewed household source without starting playback', async () => {
  for (const target of ['Den@S1', 'Den@S2']) {
    const f = await editor();
    group(f, target, 'sonos_playlist');
    let g = f.control.state.draft.groups[0];
    assert.equal(await f.control.loadSources(g), true);
    assert.deepEqual(f.writes, []);
    const choice = f.control.choicesFor(g).items[1];
    assert.equal(f.control.chooseSource(g, choice), true);
    g = f.control.state.draft.groups[0];
    f.control.editGroup(g, 'playing', 'pause');
    const body = await saveDefinition(f);
    assert.deepEqual(body.groups[0], { coordinator: target, members: [],
      source: { kind: 'sonos_playlist', name: 'SQ:8' }, playing: false });
    assert.equal(f.writes.length, 1);
    assert.equal(f.control.state.saved.groups[0].source.playlist.household, `SIM_HOUSEHOLD_${target.split('@')[1]}`);
    assert.match(f.control.state.message, /No playback was changed/);
  }
});

test('native catalog and destination changes invalidate the scene review before saving', async () => {
  for (const change of ['title', 'removed', 'player']) {
    const f = await editor();
    group(f, 'Den@S1', 'sonos_playlist', 'SQ:7');
    assert.equal(await f.control.reviewDefinition(), true, f.control.state.message);
    const pending = f.control.state.pending;
    if (change === 'title') f.playlists[0].title = 'Renamed';
    else if (change === 'removed') f.playlists.shift();
    else f.identityVersion = '_REPLACED';
    assert.equal(await f.control.confirm(pending), false, change);
    assert.deepEqual(f.writes, []);
  }
});

test('a native scene receipt with another pinned household remains uncertain and is never repeated', async () => {
  const f = await editor();
  group(f, 'Den@S1', 'sonos_playlist', 'SQ:7');
  assert.equal(await f.control.reviewDefinition(), true);
  const pending = f.control.state.pending;
  f.savedHousehold = 'SIM_HOUSEHOLD_S2';
  assert.equal(await f.control.confirm(pending), false);
  assert.equal(await f.control.confirm(pending), false);
  assert.equal(f.writes.length, 1);
  assert.match(f.control.state.message, /pinned household.*uncertain/);
});

test('server-canonical household room names still confirm the same reviewed custom scene', async () => {
  const f = await editor();
  f.canonical = true;
  group(f, 'Den@S1', 'uri', 'https://example.invalid/radio.mp3', ['Hall@S1']);
  f.control.editRoom('Den@S1', 'volumes', '20');
  f.control.editRoom('Studio@S2', 'mutes', 'muted');
  await saveDefinition(f);
  assert.equal(f.control.state.saved.groups[0].coordinator, 'Den@SIM_HOUSEHOLD_S1');
  assert.equal(f.control.state.saved.volumes['Den@SIM_HOUSEHOLD_S1'], 20);
  assert.equal(f.control.state.saved.mutes['Studio@SIM_HOUSEHOLD_S2'], true);
});

function editorFixture(initial = []) {
  const f = { rows: structuredClone(initial), zones: topology(), writes: [], reads: [],
    favorites: [{ id: 'FV:2/1', title: 'Dinner', kind: 'container', description: 'Owner mix' }],
    moods: { moods: [{ name: 'focus' }] }, hook: null,
    playlists: [{ id: 'SQ:7', title: 'Evening & friends' }, { id: 'SQ:8', title: 'Evening & friends' }],
    identityVersion: '', savedHousehold: null, canonical: false };
  f.call = async (name, options = {}) => {
    if (f.hook) {
      const result = await f.hook(name, options);
      if (result !== undefined) return result;
    }
    f.reads.push({ name, ...structuredClone(options) });
    if (name === 'scenes') return structuredClone(f.rows);
    if (name === 'zones') return structuredClone(f.zones);
    if (name === 'favorites') return structuredClone(f.favorites);
    if (name === 'moods') return structuredClone(f.moods);
    if (name === 'sonosPlaylists') return structuredClone(f.playlists);
    if (name === 'sceneTargets') {
      const target = options.query.target;
      const parsed = /^(.*)@(S[12]|SIM_HOUSEHOLD_S[12])$/.exec(target);
      if (!parsed) throw new Error('unknown target');
      const household = parsed[2].replace('SIM_HOUSEHOLD_', '');
      return { target, matched: 'room', rooms: [{ room: parsed[1], household,
        player: `PLAYER_${household}_${parsed[1]}${f.identityVersion}`, coordinator: `COORDINATOR_${household}` }], groups: [] };
    }
    assert.equal(name, 'sceneSave', 'custom scene creation must never send a speaker command');
    f.writes.push({ name, ...structuredClone(options) });
    const saved = { name: options.params.name, saved: 1_900_000_001, revision: 'scene-v1:fixture-saved', ...structuredClone(options.body) };
    for (const g of saved.groups) if (g.source.kind === 'favorite') {
      const favorite = f.favorites.find((v) => v.id === g.source.name);
      g.source.name = favorite.title;
      g.source.uri = 'x-file:server-learned-favorite';
    }
    for (const g of saved.groups) if (g.source.kind === 'sonos_playlist') {
      const chosen = f.playlists.find((p) => p.id === g.source.name);
      const household = g.coordinator.split('@').at(-1);
      g.source.playlist = { id: chosen.id, title: chosen.title, household: f.savedHousehold || `SIM_HOUSEHOLD_${household}` };
      f.canonical = true;
    }
    if (f.canonical) {
      const canonical = (target) => target.replace(/@(S[12])$/, '@SIM_HOUSEHOLD_$1');
      for (const g of saved.groups) { g.coordinator = canonical(g.coordinator); g.members = g.members.map(canonical); }
      for (const key of ['volumes', 'mutes']) saved[key] = Object.fromEntries(Object.entries(saved[key]).map(([target, value]) => [canonical(target), value]));
    }
    f.rows = [...f.rows.filter((r) => r.name.toLowerCase() !== saved.name.toLowerCase()), saved];
    return saved;
  };
  f.control = Scenes.model({ call: f.call });
  return f;
}
async function editor(f = editorFixture()) {
  await f.control.refresh();
  assert.equal(await f.control.beginDefinition(), true);
  f.control.editName('Morning');
  return f;
}
function group(f, coordinator, kind = 'keep', value = '', members = []) {
  const c = f.control;
  c.addGroup();
  const index = c.state.draft.groups.length - 1;
  const set = (field, value) => c.editGroup(c.state.draft.groups[index], field, value);
  set('coordinator', coordinator);
  set('kind', kind);
  set('value', value);
  set('members', members);
  return index;
}
async function saveDefinition(f) {
  assert.equal(await f.control.reviewDefinition(), true, f.control.state.message);
  assert.equal(await f.control.confirm(f.control.state.pending), true, f.control.state.message);
  return f.writes[0].body;
}

test('custom editor is lazy, reads household-qualified choices, and does not preselect groups', async () => {
  const f = editorFixture();
  assert.deepEqual(f.reads, []);
  assert.equal(await f.control.beginDefinition(), false);
  await editor(f);
  assert.deepEqual(f.control.state.draft.groups, []);
  assert.deepEqual(f.control.state.rooms.map((r) => r.target), ['Den@S1', 'Hall@S1', 'Den@S2', 'Studio@S2']);
  assert.deepEqual(f.writes, []);
});

test('volume and mute only scenes preserve zero and false and never become a capture', async () => {
  const f = await editor();
  f.control.editRoom('Den@S1', 'volumes', '0');
  f.control.editRoom('Den@S2', 'volumes', '100');
  f.control.editRoom('Hall@S1', 'mutes', 'unmuted');
  f.control.editRoom('Studio@S2', 'mutes', 'muted');
  const body = await saveDefinition(f);
  assert.deepEqual(body, { expected_revision: 'absent', groups: [], volumes: { 'Den@S1': 0, 'Den@S2': 100 },
    mutes: { 'Hall@S1': false, 'Studio@S2': true } });
  assert.equal(f.writes.length, 1);
  assert.match(f.control.state.message, /No playback was changed/);
  assert.equal(f.control.state.saved.name, 'Morning');
});

test('one scene can define independent S1 and S2 groups with different sources', async () => {
  const f = await editor();
  group(f, 'Den@S1', 'uri', `spotify:playlist:${SPOTIFY_ID}`, ['Hall@S1']);
  group(f, 'Studio@S2', 'dj', '', ['Den@S2']);
  f.control.editRoom('Studio@S2', 'volumes', '25');
  const body = await saveDefinition(f);
  assert.deepEqual(body.groups, [
    { coordinator: 'Den@S1', members: ['Hall@S1'], source: { kind: 'uri', uri: `spotify:playlist:${SPOTIFY_ID}` }, playing: true },
    { coordinator: 'Studio@S2', members: ['Den@S2'], source: { kind: 'dj', direction: { constraints: {} } }, playing: true },
  ]);
  assert.equal(f.writes.length, 1);
});

test('favorite scenes resolve exact household favorites and accept server-learned URI metadata', async () => {
  for (const value of ['Dinner', 'FV:2/1']) {
    const f = await editor();
    group(f, 'Hall@S1', 'favorite', value);
    const body = await saveDefinition(f);
    assert.deepEqual(body.groups[0].source, { kind: 'favorite', name: 'FV:2/1' });
    assert.equal(f.control.state.saved.groups[0].source.name, 'Dinner');
    assert.equal(f.reads.filter((r) => r.name === 'favorites').length, 2);
    assert.ok(f.reads.filter((r) => r.name === 'favorites').every((r) => r.query.zone === 'Hall@S1'));
  }
});

test('named DJ moods are resolved through the destination rather than guessed or silently defaulted', async () => {
  const f = await editor();
  group(f, 'Studio@S2', 'dj', 'FOCUS');
  const body = await saveDefinition(f);
  assert.deepEqual(body.groups[0].source, { kind: 'dj', mood: 'focus', direction: { constraints: {} } });
  assert.ok(f.reads.filter((r) => r.name === 'moods').every((r) => r.query.zone === 'Studio@S2'));
});

test('Spotify share links and legacy URIs normalize to the same saved source without link fetches', () => {
  for (const [raw, kind] of [[`Spotify:Album:${SPOTIFY_ID}`, 'album'],
    [`https://open.spotify.com/intl-fr/embed/track/${SPOTIFY_ID}?si=abc#fragment`, 'track'],
    [`https://play.spotify.com/user/me/playlist/${SPOTIFY_ID}`, 'playlist'],
    [`spotify:user:me:playlist:${SPOTIFY_ID}`, 'playlist']]) {
    assert.equal(Scenes.sourceUri(raw), `spotify:${kind}:${SPOTIFY_ID}`);
  }
  assert.equal(Scenes.sourceUri('x-file-cifs:owner/music.flac'), 'x-file-cifs:owner/music.flac');
  for (const value of ['Spotify:genre:' + SPOTIFY_ID, 'spotify:track:short',
    'https://spotify.link/short', 'not a URI', 'x-file:a b', 'x-file:\u0000', 'x-file:' + 'é'.repeat(1100)]) {
    assert.throws(() => Scenes.sourceUri(value), value);
  }
});

for (const kind of ['track', 'album', 'playlist', 'artist', 'episode', 'show']) test(`custom ${kind} scene requires chosen rooms and only saves after review`, async () => {
  const f = await editor();
  assert.deepEqual(f.control.state.draft.groups, []); assert.deepEqual(f.writes, []);
  const uri = `https://open.spotify.com/intl-fr/embed/${kind}/${SPOTIFY_ID}?si=share`;
  assert.equal(Scenes.sourceUri(`Spotify:${kind.toUpperCase()}:${SPOTIFY_ID}`), `spotify:${kind}:${SPOTIFY_ID}`);
  group(f, 'Den@S1', 'uri', uri, ['Hall@S1']);
  assert.equal(await f.control.reviewDefinition(), true, f.control.state.message);
  assert.deepEqual(f.writes, []);
  const pending = f.control.state.pending;
  assert.equal(await f.control.confirm(pending), true, f.control.state.message);
  assert.equal(await f.control.confirm(pending), false);
  assert.deepEqual(f.writes.map(write => write.name), ['sceneSave']);
  assert.deepEqual(f.writes[0].body.groups, [{
    coordinator: 'Den@S1', members: ['Hall@S1'], source: { kind: 'uri', uri: `spotify:${kind}:${SPOTIFY_ID}` }, playing: true,
  }]);
  assert.match(f.control.state.message, /No playback was changed/);
});

test('empty custom definitions cannot trigger the PUT endpoint implicit capture behavior', async () => {
  const f = await editor();
  assert.equal(await f.control.reviewDefinition(), false);
  assert.match(f.control.state.message, /at least one/);
  assert.deepEqual(f.writes, []);
  assert.equal(f.control.review('capture'), false, 'capture is a different explicit workflow');
});

test('cross-household and overlapping group definitions fail before saving', async () => {
  for (const [leader, members] of [['Den@S1', ['Den@S2']], ['Den@S1', ['Den@S1']]]) {
    const f = await editor();
    group(f, leader, 'keep', '', members);
    assert.equal(await f.control.reviewDefinition(), false);
    assert.deepEqual(f.writes, []);
  }
  const f = await editor();
  group(f, 'Den@S1', 'keep', '', ['Hall@S1']);
  group(f, 'Hall@S1');
  assert.equal(await f.control.reviewDefinition(), false);
  assert.match(f.control.state.message, /only one group/);
});

test('unknown targets, bad volumes and bad mute choices never become inferred settings', async () => {
  const f = await editor();
  assert.equal(f.control.editRoom('Not in the house', 'volumes', '20'), false);
  for (const [field, value] of [['volumes', '101'], ['volumes', '-1'], ['volumes', '0x20'],
    ['volumes', '1.5'], ['mutes', 'false']]) {
    await f.control.beginDefinition();
    f.control.editRoom('Den@S1', field, value);
    assert.equal(await f.control.reviewDefinition(), false, `${field}/${value}`);
  }
  assert.deepEqual(f.writes, []);
});

test('new source modes clear obsolete fields and require intentional playback semantics', async () => {
  const f = await editor();
  group(f, 'Den@S1', 'uri', `spotify:album:${SPOTIFY_ID}`);
  let g = f.control.state.draft.groups[0];
  f.control.editGroup(g, 'kind', 'keep');
  g = f.control.state.draft.groups[0];
  assert.equal(g.value, '');
  assert.equal(g.playing, 'keep');
  f.control.editGroup(g, 'playing', 'pause');
  const body = await saveDefinition(f);
  assert.deepEqual(body.groups[0], { coordinator: 'Den@S1', members: [], source: { kind: 'keep' }, playing: false });
});

test('case variants of a saved scene are reviewed as replacements instead of new names', async () => {
  const f = await editor(editorFixture([row()]));
  f.control.editName('EVENING');
  f.control.editRoom('Den@S1', 'volumes', '20');
  assert.equal(await f.control.reviewDefinition(), true);
  assert.equal(f.control.state.pending.row.name, 'Evening');
  f.rows[0].volumes['Living Room@S2'] = 80;
  assert.equal(await f.control.confirm(f.control.state.pending), false);
  assert.deepEqual(f.writes, []);
  const capture = fixture();
  await capture.control.refresh();
  capture.control.editName('EVENING');
  capture.control.review('capture');
  assert.equal(capture.control.state.pending.row.name, 'Evening');
});

test('favorite changes after review invalidate the prepared source without saving it', async () => {
  for (const patch of [{ title: 'Different favorite' }, { kind: 'track' }, { description: 'Changed contents' }]) {
    const f = await editor();
    group(f, 'Den@S1', 'favorite', 'FV:2/1');
    assert.equal(await f.control.reviewDefinition(), true);
    Object.assign(f.favorites[0], patch);
    assert.equal(await f.control.confirm(f.control.state.pending), false);
    assert.deepEqual(f.writes, []);
  }
});

test('shortcuts, ambiguous favorite titles and unknown moods are not saved as playable sources', async () => {
  for (const source of ['favorite', 'dj']) {
    const f = await editor();
    group(f, 'Den@S1', source, source === 'favorite' ? 'FV:2/1' : 'unknown mood');
    if (source === 'favorite') f.favorites[0].kind = 'unplayable';
    assert.equal(await f.control.reviewDefinition(), false);
    assert.deepEqual(f.writes, []);
  }
  const f = await editor();
  f.favorites.push({ id: 'FV:2/2', title: 'Dinner', kind: 'track' });
  group(f, 'Den@S1', 'favorite', 'FV:2/1');
  assert.equal(await f.control.reviewDefinition(), false);
  assert.match(f.control.state.message, /ambiguous/);
});

test('group changes after review are refused while harmless topology ordering is allowed', async () => {
  const f = await editor();
  group(f, 'Den@S1');
  await f.control.reviewDefinition();
  f.zones[0].members.push('New room');
  assert.equal(await f.control.confirm(f.control.state.pending), false);
  assert.deepEqual(f.writes, []);
  const unchanged = await editor();
  group(unchanged, 'Den@S1');
  await unchanged.control.reviewDefinition();
  unchanged.zones.reverse();
  unchanged.zones[1].members.reverse();
  assert.equal(await unchanged.control.confirm(unchanged.control.state.pending), true);
});

test('editing a draft invalidates the old review and detached group handlers cannot change replacements', async () => {
  const f = await editor();
  group(f, 'Den@S1');
  await f.control.reviewDefinition();
  const old = f.control.state.pending, g = f.control.state.draft.groups[0];
  f.control.editGroup(g, 'playing', 'play');
  assert.equal(await f.control.confirm(old), false);
  assert.equal(f.control.editGroup(g, 'playing', 'pause'), false, 'obsolete group object');
  f.control.removeGroup(f.control.state.draft.groups[0]);
  group(f, 'Den@S2');
  assert.equal(f.control.editGroup(g, 'coordinator', 'Hall@S1'), false);
  assert.deepEqual(f.writes, []);
});

test('closing during favorite preflight cancels custom creation before the storage write', async () => {
  const f = await editor();
  group(f, 'Den@S1', 'favorite', 'Dinner');
  await f.control.reviewDefinition();
  const entered = deferred(), wait = deferred();
  f.hook = async (name) => { if (name === 'favorites') { entered.resolve(); return wait.promise; } };
  const work = f.control.confirm(f.control.state.pending);
  await entered.promise;
  f.control.close();
  wait.resolve(f.favorites);
  assert.equal(await work, false);
  assert.deepEqual(f.writes, []);
});

test('lost custom-save responses keep the draft read-only and never resubmit the storage mutation', async () => {
  const f = await editor();
  f.control.editRoom('Den@S1', 'volumes', '10');
  await f.control.reviewDefinition();
  let attempts = 0;
  f.hook = async (name) => { if (name === 'sceneSave') { attempts++; throw new Error('Connection lost'); } };
  const pending = f.control.state.pending;
  assert.equal(await f.control.confirm(pending), false);
  assert.equal(await f.control.confirm(pending), false);
  assert.equal(await f.control.reviewDefinition(), false);
  assert.equal(attempts, 1);
  assert.match(f.control.state.message, /uncertain/);
});

test('saved custom-scene acknowledgement must match all authored fields', async () => {
  const f = await editor();
  f.control.editRoom('Den@S1', 'volumes', '10');
  await f.control.reviewDefinition();
  f.hook = async (name) => name === 'sceneSave'
    ? { name: 'Morning', saved: 1900000001, groups: [], volumes: { 'Den@S1': 99 }, mutes: {} } : undefined;
  assert.equal(await f.control.confirm(f.control.state.pending), false);
  assert.match(f.control.state.message, /did not confirm/);
  assert.equal(f.control.state.saved, null);
});

test('scene names count Unicode characters just like the daemon and are bounded to 64', async () => {
  const f = await editor();
  f.control.editRoom('Den@S1', 'mutes', 'muted');
  f.control.editName('🎵'.repeat(65));
  assert.equal(await f.control.reviewDefinition(), false);
  f.control.editName('🎵'.repeat(64));
  assert.equal(await f.control.reviewDefinition(), true);
});

test('malformed topology and late editor reads cannot invent rooms or resurrect a closed draft', async () => {
  for (const zones of [{}, [{ household: 'S1', coordinator_room: 'A', members: [] }],
    [{ household: 'S1', coordinator_room: 'A', members: ['A', 'A'] }]]) {
    assert.throws(() => Scenes.roomsOf(zones));
  }
  const f = editorFixture();
  await f.control.refresh();
  const wait = deferred();
  f.hook = async (name) => name === 'zones' ? wait.promise : undefined;
  const work = f.control.beginDefinition();
  f.control.close();
  wait.resolve(topology());
  assert.equal(await work, false);
  assert.equal(f.control.state.draft, null);
});

test('custom definitions cross a real localhost JSON endpoint with exact encoded names and no playback route', async (t) => {
  const http = require('node:http');
  const { once } = require('node:events');
  const requests = [];
  const favorites = [{ id: 'FV:2/1', title: 'Dinner mix', kind: 'container', description: 'Fixture playlist' }];
  const server = http.createServer(async (req, res) => {
    let input = '';
    for await (const chunk of req) input += chunk;
    requests.push({ method: req.method, path: req.url, body: input ? JSON.parse(input) : null });
    const reply = req.url === '/scenes' ? [] : req.url === '/zones' ? topology()
      : req.url.startsWith('/favorites?') ? favorites
      : { name: decodeURIComponent(req.url.slice('/scenes/'.length)), saved: 1900000001, ...JSON.parse(input) };
    if (req.method === 'PUT') for (const g of reply.groups) if (g.source.kind === 'favorite') {
      g.source.name = favorites.find((f) => f.id === g.source.name).title;
      g.source.uri = 'x-file:fixture-server-metadata';
    }
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end(JSON.stringify(reply));
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  t.after(() => new Promise((resolve) => { server.close(resolve); server.closeAllConnections(); }));
  const routes = { scenes: ['GET', '/scenes'], zones: ['GET', '/zones'], favorites: ['GET', '/favorites'], ...Scenes.routes };
  const call = async (name, { params = {}, query = {}, body } = {}) => {
    const [method, template] = routes[name];
    const path = template.replace(/\{(\w+)\}/g, (_, key) => encodeURIComponent(params[key]))
      + (Object.keys(query).length ? `?${new URLSearchParams(query)}` : '');
    const response = await fetch(`http://127.0.0.1:${server.address().port}${path}`, {
      method, headers: { 'content-type': 'application/json' },
      ...(method === 'GET' ? {} : { body: JSON.stringify(body) }),
    });
    assert.equal(response.status, 200);
    return response.json();
  };
  const control = Scenes.model({ call });
  await control.refresh();
  await control.beginDefinition();
  const name = 'Dinner / ? # % & 二';
  control.editName(name);
  group({ control }, 'Hall@S1', 'favorite');
  assert.equal(await control.loadSources(control.state.draft.groups[0]), true);
  assert.equal(control.chooseSource(control.state.draft.groups[0], control.choicesFor(control.state.draft.groups[0]).items[0]), true);
  control.editRoom('Den@S1', 'volumes', '0');
  control.editRoom('Den@S2', 'mutes', 'unmuted');
  await control.reviewDefinition();
  const pending = control.state.pending;
  const first = control.confirm(pending);
  assert.equal(await control.confirm(pending), false);
  assert.equal(await first, true, control.state.message);
  assert.deepEqual(requests.filter((r) => r.method !== 'GET'), [{ method: 'PUT',
    path: `/scenes/${encodeURIComponent(name)}`,
    body: { expected_revision: 'absent', groups: [{ coordinator: 'Hall@S1', members: [], source: { kind: 'favorite', name: 'FV:2/1' }, playing: true }],
      volumes: { 'Den@S1': 0 }, mutes: { 'Den@S2': false } } }]);
  assert.equal(requests.filter((r) => r.path === '/favorites?zone=Hall%40S1').length, 3,
    'browse, review and confirmation all read the exact household-qualified source');
});

test('native playlist scene choices and identity checks use registered routes through a real HTTP endpoint', async (t) => {
  const http = require('node:http');
  const { once } = require('node:events');
  const f = editorFixture();
  const requests = [];
  const server = http.createServer(async (req, res) => {
    try {
      let input = '';
      for await (const chunk of req) input += chunk;
      const url = new URL(req.url, 'http://localhost');
      const query = Object.fromEntries(url.searchParams);
      requests.push({ method: req.method, path: req.url });
      const read = { '/scenes': 'scenes', '/zones': 'zones',
        '/sonos/playlists': 'sonosPlaylists', '/rooms/resolve': 'sceneTargets' }[url.pathname];
      const save = req.method === 'PUT' && url.pathname.startsWith('/scenes/');
      assert.ok((req.method === 'GET' && read) || save, 'only catalog, identity and scene storage endpoints are allowed');
      const result = await f.call(save ? 'sceneSave' : read, save
        ? { params: { name: decodeURIComponent(url.pathname.slice('/scenes/'.length)) }, body: JSON.parse(input) }
        : { query });
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(JSON.stringify(result));
    } catch (error) {
      res.writeHead(500, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ error: error.message }));
    }
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  t.after(() => new Promise((resolve) => { server.close(resolve); server.closeAllConnections(); }));
  const routes = { scenes: ['GET', '/scenes'], zones: ['GET', '/zones'], ...Scenes.routes };
  const call = async (operation, { params = {}, query = {}, body } = {}) => {
    assert.ok(routes[operation], `scene operation ${operation} must be registered`);
    const [method, template] = routes[operation];
    const path = template.replace(/\{(\w+)\}/g, (_, key) => encodeURIComponent(params[key]))
      + (Object.keys(query).length ? `?${new URLSearchParams(query)}` : '');
    const response = await fetch(`http://127.0.0.1:${server.address().port}${path}`, {
      method, headers: { 'content-type': 'application/json' },
      ...(method === 'GET' ? {} : { body: JSON.stringify(body) }),
    });
    assert.equal(response.status, 200);
    return response.json();
  };
  const control = Scenes.model({ call });
  assert.equal(await control.refresh(), true);
  assert.equal(await control.beginDefinition(), true);
  control.editName('Morning / & 二');
  group({ control }, 'Den@S1', 'sonos_playlist');
  assert.equal(await control.loadSources(control.state.draft.groups[0]), true, control.state.message);
  assert.equal(control.chooseSource(control.state.draft.groups[0], control.choicesFor(control.state.draft.groups[0]).items[1]), true);
  control.editGroup(control.state.draft.groups[0], 'playing', 'pause');
  assert.equal(await control.reviewDefinition(), true, control.state.message);
  assert.deepEqual(f.writes, []);
  assert.equal(await control.confirm(control.state.pending), true, control.state.message);
  assert.equal(f.writes.length, 1);
  assert.deepEqual(f.writes[0].body.groups[0], { coordinator: 'Den@S1', members: [],
    source: { kind: 'sonos_playlist', name: 'SQ:8' }, playing: false });
  assert.equal(control.state.saved.groups[0].source.playlist.household, 'SIM_HOUSEHOLD_S1');
  assert.equal(requests.filter((r) => r.path === '/sonos/playlists?zone=Den%40S1').length, 3);
  assert.ok(requests.some((r) => r.path === '/rooms/resolve?target=Den%40SIM_HOUSEHOLD_S1'));
  assert.deepEqual(requests.filter((r) => r.method !== 'GET'), [
    { method: 'PUT', path: `/scenes/${encodeURIComponent('Morning / & 二')}` },
  ]);
});

test('scene music choices offer playable unique-title favorites and preserve useful descriptions', () => {
  const choices = Scenes.sourceChoicesOf('favorite', [
    { id: 'FV:2/1', title: 'Dinner', kind: 'container', description: 'Owner playlist' },
    { id: 'FV:2/2', title: 'Radio', kind: 'stream' },
    { id: 'FV:2/3', title: 'Recording', kind: 'track' },
    { id: 'FV:2/4', title: 'Shortcut', kind: 'unplayable' },
    { id: 'FV:2/5', title: 'Duplicate', kind: 'track' },
    { id: 'FV:2/6', title: 'DUPLICATE', kind: 'container' },
  ]);
  assert.deepEqual(choices.items.map((f) => f.id), ['FV:2/1', 'FV:2/2', 'FV:2/3']);
  assert.equal(choices.items[0].description, 'Owner playlist');
  assert.equal(choices.ambiguous, 2);
  assert.ok(Object.isFrozen(choices.items[0]));
  const conflict = Scenes.sourceChoicesOf('favorite', [
    { id: 'FV:2/1', title: 'Radio', kind: 'stream' },
    { id: 'FV:2/2', title: 'radio', kind: 'unplayable' },
  ]);
  assert.deepEqual(conflict.items, [], 'a nonplayable duplicate still makes the saved title ambiguous');
});

test('unreadable and ambiguous catalogs never become selectable music', () => {
  for (const value of [null, {}, [{ id: 'FV:2/1', title: 'A' }],
    [{ id: 'FV:2/1', title: 'A', kind: 'track', description: {} }],
    [{ id: 'FV:2/1', title: 'A', kind: 'track' }, { id: 'FV:2/1', title: 'B', kind: 'track' }]]) {
    assert.throws(() => Scenes.sourceChoicesOf('favorite', value));
  }
  for (const value of [null, {}, { moods: [{ name: '' }] }, { moods: [{ name: 'focus' }, { name: 'FOCUS' }] }]) {
    assert.throws(() => Scenes.sourceChoicesOf('dj', value));
  }
  assert.deepEqual(Scenes.sourceChoicesOf('favorite', []).items, []);
  assert.deepEqual(Scenes.sourceChoicesOf('dj', { moods: [] }).items, []);
});

test('favorite browsing and selecting is read-only until the existing custom-scene confirmation', async () => {
  const f = await editor();
  group(f, 'Den@S1', 'favorite');
  let g = f.control.state.draft.groups[0];
  assert.equal(await f.control.loadSources(g), true);
  const choice = f.control.choicesFor(g).items[0];
  assert.equal(f.control.chooseSource(g, choice), true);
  g = f.control.state.draft.groups[0];
  assert.equal(g.value, choice.id);
  assert.equal(g.choice.title, 'Dinner');
  assert.deepEqual(f.writes, []);
  assert.equal(await f.control.reviewDefinition(), true);
  assert.equal(f.control.state.pending.prepared.preview.groups[0].source.name, 'Dinner');
  assert.deepEqual(f.writes, []);
  assert.equal(await f.control.confirm(f.control.state.pending), true);
  assert.equal(f.writes.length, 1);
  assert.deepEqual(f.writes[0].body.groups[0].source, { kind: 'favorite', name: 'FV:2/1' });
});

test('favorite search, paging and no-result filters retain the chosen music without another request', async () => {
  const f = await editor();
  f.favorites = Array.from({ length: 15 }, (_, i) => ({ id: `FV:2/${i + 1}`, title: `Favorite ${i + 1}`,
    kind: 'track', description: i === 12 ? 'Evening cello recording' : 'Piano' }));
  group(f, 'Den@S1', 'favorite');
  let g = f.control.state.draft.groups[0];
  await f.control.loadSources(g);
  f.control.chooseSource(g, f.control.choicesFor(g).items[0]);
  g = f.control.state.draft.groups[0];
  const reads = f.reads.length;
  assert.equal(f.control.pageSources(g, 1), true);
  assert.equal(Scenes.sourcePage(f.control.choicesFor(g)).items[0].title, 'Favorite 7');
  assert.equal(f.control.pageSources(g, 1), true);
  assert.equal(Scenes.sourcePage(f.control.choicesFor(g)).items.length, 3);
  assert.equal(f.control.pageSources(g, 1), false);
  assert.equal(f.control.filterSources(g, 'CELLO'), true);
  assert.deepEqual(Scenes.sourcePage(f.control.choicesFor(g)).items.map((item) => item.title), ['Favorite 13']);
  assert.equal(f.control.filterSources(g, 'No match'), true);
  assert.equal(Scenes.sourcePage(f.control.choicesFor(g)).total, 0);
  assert.equal(g.choice.title, 'Favorite 1');
  assert.equal(f.reads.length, reads);
  assert.deepEqual(f.writes, []);
});

test('each group browses its own household and cannot select another group catalog item', async () => {
  const f = await editor();
  group(f, 'Den@S1', 'favorite');
  group(f, 'Den@S2', 'favorite');
  f.hook = async (route, options) => route === 'favorites'
    ? [{ id: 'FV:2/1', title: `${options.query.zone} collection`, kind: 'container' }] : undefined;
  const [a, b] = f.control.state.draft.groups;
  await Promise.all([f.control.loadSources(a), f.control.loadSources(b)]);
  const choiceA = f.control.choicesFor(a).items[0], choiceB = f.control.choicesFor(b).items[0];
  assert.equal(choiceA.title, 'Den@S1 collection');
  assert.equal(choiceB.title, 'Den@S2 collection');
  assert.equal(f.control.chooseSource(b, choiceA), false);
  assert.equal(f.control.chooseSource(b, choiceB), true);
  assert.equal(f.control.state.draft.groups[1].choice.title, 'Den@S2 collection');
  assert.equal(f.control.state.draft.groups[0].value, '');
});

test('source reads cannot repopulate a changed destination, source kind, removed group or discarded draft', async () => {
  for (const change of ['coordinator', 'kind', 'remove', 'discard', 'close', 'new draft', 'dispose']) {
    const f = await editor();
    group(f, 'Den@S1', 'favorite');
    const g = f.control.state.draft.groups[0], wait = deferred();
    f.hook = async (name) => name === 'favorites' ? wait.promise : undefined;
    const loading = f.control.loadSources(g);
    if (change === 'coordinator') f.control.editGroup(g, 'coordinator', 'Den@S2');
    if (change === 'kind') f.control.editGroup(g, 'kind', 'dj');
    if (change === 'remove') f.control.removeGroup(g);
    if (change === 'discard') f.control.discardDefinition();
    if (change === 'close') f.control.close();
    if (change === 'new draft') await f.control.beginDefinition();
    if (change === 'dispose') f.control.dispose();
    wait.resolve(f.favorites);
    assert.equal(await loading, false, change);
    assert.notEqual(f.control.choicesFor(g)?.phase, 'ready', change);
    assert.deepEqual(f.writes, []);
  }
});

test('an earlier request cannot replace a new catalog even after returning to the same coordinator and kind', async () => {
  const f = await editor();
  group(f, 'Den@S1', 'favorite');
  let g = f.control.state.draft.groups[0];
  const old = deferred();
  f.hook = async (name) => name === 'favorites' ? old.promise : undefined;
  const first = f.control.loadSources(g);
  assert.equal(await f.control.loadSources(g), false, 'same read does not overlap itself');
  f.control.editGroup(g, 'kind', 'keep');
  g = f.control.state.draft.groups[0];
  f.control.editGroup(g, 'kind', 'favorite');
  g = f.control.state.draft.groups[0];
  f.hook = null;
  f.favorites[0].title = 'Current collection';
  assert.equal(await f.control.loadSources(g), true);
  old.resolve([{ id: 'FV:2/1', title: 'Old collection', kind: 'container' }]);
  assert.equal(await first, false);
  assert.equal(f.control.choicesFor(g).items[0].title, 'Current collection');
});

test('editing room settings during a read retains its correct source catalog', async () => {
  const f = await editor();
  group(f, 'Den@S1', 'favorite');
  const g = f.control.state.draft.groups[0], wait = deferred();
  f.hook = async (name) => name === 'favorites' ? wait.promise : undefined;
  const loading = f.control.loadSources(g);
  f.control.editName('Different scene name');
  f.control.editRoom('Hall@S1', 'volumes', '0');
  f.control.editGroup(g, 'members', ['Hall@S1']);
  wait.resolve(f.favorites);
  assert.equal(await loading, true);
  assert.equal(f.control.choicesFor(f.control.state.draft.groups[0]).items[0].title, 'Dinner');
  assert.equal(f.control.state.draft.volumes['Hall@S1'], '0');
});

test('retrying a failed catalog read keeps selected music and authored settings', async () => {
  const f = await editor();
  group(f, 'Den@S1', 'favorite');
  let g = f.control.state.draft.groups[0];
  await f.control.loadSources(g);
  f.control.chooseSource(g, f.control.choicesFor(g).items[0]);
  g = f.control.state.draft.groups[0];
  f.control.editRoom('Hall@S1', 'mutes', 'unmuted');
  f.hook = async (name) => { if (name === 'favorites') throw new Error('Fixture temporarily unavailable'); };
  assert.equal(await f.control.loadSources(g), false);
  assert.equal(f.control.choicesFor(g).phase, 'error');
  assert.match(f.control.choicesFor(g).error, /temporarily unavailable/);
  assert.equal(g.choice.title, 'Dinner');
  f.hook = null;
  assert.equal(await f.control.loadSources(g), true);
  assert.equal(f.control.choicesFor(g).phase, 'ready');
  assert.equal(f.control.state.draft.mutes['Hall@S1'], 'unmuted');
  assert.deepEqual(f.writes, []);
});

test('a browsed favorite changed before review must be chosen again instead of silently adopting new content', async () => {
  const f = await editor();
  group(f, 'Den@S1', 'favorite');
  let g = f.control.state.draft.groups[0];
  await f.control.loadSources(g);
  const oldChoice = f.control.choicesFor(g).items[0];
  f.control.chooseSource(g, oldChoice);
  f.favorites[0].title = 'Changed collection';
  assert.equal(await f.control.reviewDefinition(), false);
  assert.match(f.control.state.message, /selected favorite changed/);
  assert.deepEqual(f.writes, []);
  g = f.control.state.draft.groups[0];
  await f.control.loadSources(g);
  assert.equal(f.control.chooseSource(g, oldChoice), false, 'detached catalog item cannot be selected after refresh');
  assert.equal(f.control.chooseSource(g, f.control.choicesFor(g).items[0]), true);
  assert.equal(await f.control.reviewDefinition(), true);
  assert.equal(f.control.state.pending.prepared.preview.groups[0].source.name, 'Changed collection');
});

test('named and automatic DJ choices use the same reviewed scene source contract', async () => {
  for (const automatic of [false, true]) {
    const f = await editor();
    group(f, 'Studio@S2', 'dj');
    let g = f.control.state.draft.groups[0];
    await f.control.loadSources(g);
    assert.equal(f.control.chooseSource(g, f.control.choicesFor(g).items[0]), true);
    if (automatic) {
      g = f.control.state.draft.groups[0];
      assert.equal(f.control.chooseSource(g, null), true);
    }
    const body = await saveDefinition(f);
    assert.deepEqual(body.groups[0].source, automatic
      ? { kind: 'dj', direction: { constraints: {} } }
      : { kind: 'dj', mood: 'focus', direction: { constraints: {} } });
    assert.ok(f.reads.filter((r) => r.name === 'moods').every((r) => r.query.zone === 'Studio@S2'));
  }
});

test('automatic DJ remains available when named moods cannot be read', async () => {
  const f = await editor();
  group(f, 'Studio@S2', 'dj');
  f.hook = async (name) => { if (name === 'moods') throw new Error('Fixture mood service unavailable'); };
  const g = f.control.state.draft.groups[0];
  assert.equal(await f.control.loadSources(g), false);
  assert.equal(f.control.chooseSource(g, null), true);
  const body = await saveDefinition(f);
  assert.deepEqual(body.groups[0].source, { kind: 'dj', direction: { constraints: {} } });
});

const fullDirectionDraft = () => ({
  include_composers: 'Bach', exclude_composers: 'Wagner',
  include_artists: 'Earth, Wind & Fire\nNina Simone', exclude_artists: 'Other artist',
  include_genres: 'jazz', exclude_genres: 'metal', periods: 'baroque', exclude_periods: 'late romantic',
  decades: '1960\n1970', exclude_decades: '1980', include_keywords: 'piano', exclude_keywords: 'opera',
  min_work_minutes: '2', max_work_minutes: '45', energy_bias: '-1', allow_long_works: true, strict: true, minutes: '90',
});
const fullDirection = () => ({ constraints: {
  include_composers: ['Bach'], exclude_composers: ['Wagner'],
  include_artists: ['Earth, Wind & Fire', 'Nina Simone'], exclude_artists: ['Other artist'],
  include_genres: ['jazz'], exclude_genres: ['metal'], periods: ['baroque'], exclude_periods: ['late_romantic'],
  decades: [1960, 1970], exclude_decades: [1980], include_keywords: ['piano'], exclude_keywords: ['opera'],
  min_work_minutes: 2, max_work_minutes: 45, energy_bias: -1, allow_long_works: true, strict: true,
}, for_secs: 5400 });
function editDirection(f, index = 0, fields = fullDirectionDraft()) {
  for (const [key, value] of Object.entries(fields)) {
    assert.equal(f.control.editDirection(f.control.state.draft.groups[index], key, value), true, key);
  }
}

test('custom DJ groups retain all filters through review, exact save and acknowledgement', async () => {
  const f = await editor();
  group(f, 'Den@S1', 'dj', 'focus');
  editDirection(f);
  group(f, 'Den@S2', 'dj');
  editDirection(f, 1, { include_genres: 'rock', minutes: '20' });
  assert.deepEqual(f.control.state.draft.groups[0].direction, fullDirectionDraft());
  assert.equal(Object.isFrozen(f.control.state.draft.groups[0].direction), true);
  assert.equal(await f.control.reviewDefinition(), true, f.control.state.message);
  const prepared = f.control.state.pending.prepared;
  assert.deepEqual(prepared.body.groups[0].source, { kind: 'dj', mood: 'focus', direction: fullDirection() });
  assert.deepEqual(prepared.body.groups[1].source, { kind: 'dj', direction: { constraints: { include_genres: ['rock'] }, for_secs: 1200 } });
  assert.match(Scenes.detail(prepared.preview), /Earth, Wind & Fire, Nina Simone/);
  assert.match(Scenes.detail(prepared.preview), /90 minutes on each start/);
  assert.deepEqual(f.writes, [], 'review still performs no mutation');
  assert.equal(await f.control.confirm(f.control.state.pending), true, f.control.state.message);
  assert.deepEqual(f.writes[0].body, { ...JSON.parse(JSON.stringify(prepared.body)), expected_revision: 'absent' });
  assert.deepEqual(f.control.state.saved.groups[0].source.direction, fullDirection());
  assert.equal(f.writes.length, 1);
});

test('mood, playback, member and room edits retain their group direction while automatic remains explicit', async () => {
  const f = await editor();
  group(f, 'Den@S1', 'dj');
  editDirection(f);
  let g = f.control.state.draft.groups[0];
  await f.control.loadSources(g);
  assert.equal(f.control.chooseSource(g, f.control.choicesFor(g).items[0]), true);
  assert.equal(f.control.chooseSource(f.control.state.draft.groups[0], null), true);
  f.control.editGroup(f.control.state.draft.groups[0], 'members', ['Hall@S1']);
  f.control.editGroup(f.control.state.draft.groups[0], 'playing', 'pause');
  f.control.editRoom('Den@S2', 'volumes', '20');
  f.control.editName('Directed house');
  assert.deepEqual(f.control.state.draft.groups[0].direction, fullDirectionDraft());
  const body = await saveDefinition(f);
  assert.deepEqual(body.groups[0], { coordinator: 'Den@S1', members: ['Hall@S1'],
    source: { kind: 'dj', direction: fullDirection() }, playing: false });
});

test('directions reset with a new source or coordinator and detached callbacks cannot restore them', async () => {
  const f = await editor();
  group(f, 'Den@S1', 'dj');
  editDirection(f);
  const first = f.control.state.draft.groups[0];
  f.control.editGroup(first, 'kind', 'uri');
  assert.equal(f.control.state.draft.groups[0].direction, undefined);
  assert.equal(f.control.editDirection(first, 'include_artists', 'stale'), false);
  f.control.editGroup(f.control.state.draft.groups[0], 'value', 'x-file:fixture');
  assert.deepEqual(Scenes.definition(f.control.state.draft, f.control.state.rooms, 'Morning').body.groups[0].source,
    { kind: 'uri', uri: 'x-file:fixture' });
  f.control.editGroup(f.control.state.draft.groups[0], 'kind', 'dj');
  assert.deepEqual(f.control.state.draft.groups[0].direction, DjDirection.draft());
  editDirection(f);
  const previous = f.control.state.draft.groups[0];
  f.control.editGroup(previous, 'coordinator', 'Den@S2');
  assert.equal(f.control.state.draft.groups[0].kind, 'keep');
  assert.equal(f.control.state.draft.groups[0].direction, undefined);
  assert.equal(f.control.editDirection(previous, 'minutes', '5'), false);
  f.control.editGroup(f.control.state.draft.groups[0], 'kind', 'dj');
  const removed = f.control.state.draft.groups[0];
  f.control.removeGroup(removed);
  group(f, 'Den@S1', 'dj');
  assert.equal(f.control.editDirection(removed, 'include_genres', 'stale'), false);
  assert.notEqual(f.control.state.draft.groups[0].id, removed.id);
  assert.deepEqual(f.control.state.draft.groups[0].direction, DjDirection.draft());
  assert.deepEqual(f.writes, []);
});

test('semantic direction errors prevent review and malformed edits leave no hidden settings', async () => {
  for (const fields of [
    { periods: 'not a period' }, { min_work_minutes: '50', max_work_minutes: '2' },
    { energy_bias: '3' }, { minutes: '0' }, { minutes: '10081' }, { minutes: '1.5' },
    { include_artists: Array.from({ length: 33 }, (_, i) => `Artist ${i}`).join('\n') },
  ]) {
    const f = await editor();
    group(f, 'Den@S1', 'dj', 'focus');
    editDirection(f, 0, fields);
    assert.equal(await f.control.reviewDefinition(), false, JSON.stringify(fields));
    assert.equal(f.reads.some((read) => read.name === 'moods'), false, 'invalid direction fails before catalog reads');
    assert.deepEqual(f.writes, []);
  }
  const f = await editor();
  group(f, 'Den@S1', 'dj', 'focus');
  editDirection(f, 0, { minutes: '20' });
  f.control.chooseSource(f.control.state.draft.groups[0], null);
  assert.equal(await f.control.reviewDefinition(), false, 'duration with no mood or filters must not become automatic');
  const g = f.control.state.draft.groups[0];
  for (const [key, value] of [['expires_at', '1'], ['include_genres', ['jazz']], ['allow_long_works', 'true']]) {
    assert.equal(f.control.editDirection(g, key, value), false);
    assert.equal(f.control.state.draft.groups[0], g);
  }
  assert.equal(f.control.editDirection(g, 'minutes', ''), true);
  assert.equal(await f.control.reviewDefinition(), true);
  assert.match(Scenes.detail(f.control.state.pending.prepared.preview), /clears current steering/);
});

test('direction edits invalidate old reviews and cannot mutate an obsolete group or closed editor', async () => {
  const f = await editor();
  group(f, 'Den@S1', 'dj', 'focus');
  editDirection(f);
  assert.equal(await f.control.reviewDefinition(), true);
  const pending = f.control.state.pending, previous = f.control.state.draft.groups[0];
  assert.equal(f.control.editDirection(previous, 'minutes', '30'), true);
  assert.equal(f.control.state.pending, null);
  assert.equal(await f.control.confirm(pending), false);
  assert.equal(f.control.editDirection(previous, 'include_genres', 'stale'), false);
  const current = f.control.state.draft.groups[0];
  f.control.close();
  assert.equal(f.control.editDirection(current, 'minutes', '60'), false);
  assert.deepEqual(f.writes, []);
});

test('editing a direction during a mood read preserves both new settings and the current catalog', async () => {
  const f = await editor();
  group(f, 'Den@S1', 'dj');
  const wait = deferred();
  f.hook = async (name) => name === 'moods' ? wait.promise : undefined;
  const reading = f.control.loadSources(f.control.state.draft.groups[0]);
  editDirection(f, 0, { include_artists: 'Earth, Wind & Fire', minutes: '90' });
  wait.resolve(f.moods);
  assert.equal(await reading, true);
  const g = f.control.state.draft.groups[0];
  assert.equal(f.control.choicesFor(g).items[0].title, 'focus');
  assert.equal(g.direction.include_artists, 'Earth, Wind & Fire');
  assert.equal(g.direction.minutes, '90');
  assert.deepEqual(f.writes, []);
});

test('a custom-save acknowledgement must retain every direction field, duration and explicit presence', async () => {
  for (const field of [...Object.keys(fullDirection().constraints), 'for_secs', 'direction']) {
    const f = await editor();
    group(f, 'Den@S1', 'dj', 'focus');
    editDirection(f);
    await f.control.reviewDefinition();
    let attempts = 0;
    f.hook = async (route, args) => {
      if (route !== 'sceneSave') return undefined;
      attempts++;
      const saved = { name: args.params.name, saved: 1900000001, ...structuredClone(args.body) };
      const source = saved.groups[0].source;
      if (field === 'direction') delete source.direction;
      else if (field === 'for_secs') delete source.direction.for_secs;
      else delete source.direction.constraints[field];
      return saved;
    };
    const pending = f.control.state.pending;
    assert.equal(await f.control.confirm(pending), false, field);
    assert.equal(await f.control.confirm(pending), false, field);
    assert.equal(attempts, 1, field);
    assert.equal(f.control.state.saved, null, field);
    assert.match(f.control.state.message, /did not confirm.*uncertain/, field);
  }
});

test('private-only revision changes retire capture and delete reviews', async () => {
  for (const action of ['capture', 'delete']) {
    const f = fixture(); await f.control.refresh(); f.control.editName('Evening');
    assert.equal(f.control.review(action, 'Evening'), true);
    const pending = f.control.state.pending;
    assert.equal(pending.expectedRevision, row().revision);
    f.set([row({ revision: 'scene-v1:private-metadata-changed' })]);
    assert.equal(await f.control.confirm(pending), false);
    assert.deepEqual(f.writes, []);
    assert.equal(f.control.state.pending, null);
  }
});

test('missing stored revisions never authorize capture, delete or authored replacement', async () => {
  for (const action of ['capture', 'delete']) {
    const f = fixture([row({ revision: undefined })]);
    assert.equal(await f.control.refresh(), true);
    f.control.editName('Evening');
    assert.equal(f.control.review(action, 'Evening'), false);
    assert.equal(f.control.state.pending, null);
    assert.match(f.control.state.message, /revision/);
    assert.deepEqual(f.writes, []);
  }
  const f = editorFixture(); f.rows = [row({ name: 'Morning', revision: undefined })];
  await editor(f); f.control.editRoom('Den@S1', 'volumes', '20');
  assert.equal(await f.control.reviewDefinition(), false);
  assert.match(f.control.state.message, /revision/);
  assert.deepEqual(f.writes, []);
});

test('changes after the final scene read reach the daemon with the frozen proof and never retry', async () => {
  for (const [action, existed] of [['capture', false], ['capture', true], ['delete', true]]) {
    let current = existed ? row() : null;
    const writes = [];
    const control = Scenes.model({ call: async (name, options = {}) => {
      if (name === 'scenes') return current ? [structuredClone(current)] : [];
      if (name === 'scene') return structuredClone(current);
      writes.push({ name, ...structuredClone(options) });
      current = row({ revision: 'scene-v1:concurrent-winner', volumes: { 'Living Room@S2': 12 } });
      assert.equal(options.body.expected_revision, existed ? row().revision : 'absent');
      throw Object.assign(new Error('The saved scene changed after it was read.'), { code: 'CONFIG_CHANGED' });
    } });
    assert.equal(await control.refresh(), true); control.editName('Evening');
    assert.equal(control.review(action, 'Evening'), true);
    const pending = control.state.pending;
    assert.equal(await control.confirm(pending), false);
    assert.equal(await control.confirm(pending), false);
    assert.equal(writes.length, 1);
    assert.equal(control.state.pending, null); assert.equal(control.state.loaded, false);
    assert.equal(current.revision, 'scene-v1:concurrent-winner');
    assert.match(control.state.message, /not repeated/);
    assert.doesNotMatch(control.state.message, /uncertain/);
  }
});

test('authored replacements retain the reviewed proof across source preparation and server conflicts', async () => {
  const f = editorFixture(); f.rows = [row({ name: 'Morning' })];
  await editor(f); f.control.editRoom('Den@S1', 'volumes', '20');
  assert.equal(await f.control.reviewDefinition(), true);
  const pending = f.control.state.pending;
  let attempts = 0;
  f.hook = async (name, options) => {
    if (name !== 'sceneSave') return undefined;
    attempts++;
    assert.equal(options.body.expected_revision, row().revision);
    assert.deepEqual(options.body.volumes, { 'Den@S1': 20 });
    f.rows = [row({ name: 'Morning', revision: 'scene-v1:changed-after-preflight' })];
    throw Object.assign(new Error('The saved scene changed after it was read.'), { code: 'CONFIG_CHANGED' });
  };
  assert.equal(await f.control.confirm(pending), false);
  assert.equal(await f.control.confirm(pending), false);
  assert.equal(attempts, 1); assert.equal(f.control.state.pending, null);
  assert.equal(f.control.state.saved, null); assert.equal(f.control.state.loaded, false);
});

const frozenNativeSource = () => ({
  kind: 'sonos_playlist_tracks', name: 'SQ:7',
  playlist: { household: 'TEST-HOUSEHOLD', id: 'SQ:7', title: 'Original native playlist' },
  tracks: [
    { source_uri: 'x-file-cifs://example.invalid/opening.flac', title: 'Local opening' },
    { source_uri: 'x-sonos-http:catalog.mp3?sid=7&flags=8224&sn=4', title: 'Native service' },
    { source_uri: 'x-file-cifs://example.invalid/opening.flac', title: 'Local opening' },
  ],
});
const frozenNativeRow = () => row({ groups: [{ ...row().groups[0], source: frozenNativeSource(), playing: false }] });

test('phone, dashboard and routines retain frozen native source provenance and exact ordered resources', () => {
  const raw = frozenNativeRow();
  const phone = Scenes.sceneOf(raw), dashboard = DashboardSession.scene(raw);
  assert.deepEqual(phone.groups[0].source.tracks, raw.groups[0].source.tracks);
  assert.deepEqual(dashboard.groups[0].source, raw.groups[0].source);
  assert.deepEqual(JSON.parse(Schedules.scenesOf([raw])[0].details).groups[0].source, raw.groups[0].source);
  for (const text of [Scenes.detail(phone), DashboardSession.sceneSource(dashboard.groups[0].source)]) {
    assert.match(text, /Original native playlist.*SQ:7.*TEST-HOUSEHOLD/);
    assert.match(text, /1\. Local opening[\s\S]*2\. Native service[\s\S]*3\. Local opening/);
    assert.match(text, /Later playlist edits or removal do not change/);
    assert.match(text, /x-sonos-http:catalog\.mp3\?sid=7&flags=8224&sn=4/);
  }
  assert.match(Scenes.detail(phone), /loads the queue without starting playback/);
  const long = frozenNativeRow();
  long.groups[0].source.tracks[0].title = 'é'.repeat(4096);
  assert.equal(Scenes.sceneOf(long).groups[0].source.tracks[0].title.length, 4096);
  assert.equal(Object.isFrozen(phone.groups[0].source.tracks[0]), true);
});

test('native source readers refuse forged admission, missing provenance and non-track resources', () => {
  const mutations = [
    source => { source.playlist = null; },
    source => { source.name = 'SQ:8'; },
    source => { source.selection = { zone: 'Den', positions: [1], expected_revision: 'old' }; },
    source => { source.tracks = []; },
    source => { source.tracks = Array(11).fill(source.tracks[0]); },
    source => { source.tracks[0].source_uri = 'x-rincon:Other'; },
    source => { source.tracks[0].source_uri = 'spotify:track:' + 'A'.repeat(22); },
    source => { source.tracks[0].source_uri = 'file:///saved.rsq'; },
    source => { source.tracks[0].source_uri = 'x-file-cifs://' + 'é'.repeat(32768); },
    source => { source.tracks[0].title = 'a'.repeat(4097); },
    source => { source.tracks[0].metadata = 'caller-owned DIDL'; },
    source => { source.kind = 'keep'; },
  ];
  for (const mutate of mutations) {
    const value = frozenNativeRow(); mutate(value.groups[0].source);
    for (const read of [Scenes.sceneOf, DashboardSession.scene, value => Schedules.scenesOf([value])]) {
      assert.throws(() => read(value));
    }
  }
});

test('native selection changes retire phone recall and routine reviews before any write', async () => {
  const original = frozenNativeRow(), initialRoutine = Schedules.scenesOf([original])[0].signature;
  for (const mutate of [
    source => { [source.tracks[0], source.tracks[1]] = [source.tracks[1], source.tracks[0]]; },
    source => { source.tracks.pop(); },
    source => { source.tracks[0].title = 'A new title'; },
    source => { source.tracks[0].source_uri += '?new=identity'; },
    source => { source.playlist.household = 'ANOTHER-HOUSEHOLD'; },
  ]) {
    const changed = frozenNativeRow(); mutate(changed.groups[0].source);
    assert.notEqual(Scenes.signature(Scenes.sceneOf(original)), Scenes.signature(Scenes.sceneOf(changed)));
    assert.notEqual(initialRoutine, Schedules.scenesOf([changed])[0].signature);
    const f = fixture([original]); await f.control.refresh();
    assert.equal(f.control.review('apply', 'Evening'), true);
    const pending = f.control.state.pending;
    f.set([changed]);
    assert.equal(await f.control.confirm(pending), false);
    assert.deepEqual(f.writes, []);
  }
});

test('both scene surfaces decode and explain exact physical input scenes, including unnamed inputs', () => {
  for (const name of ['Turntable', '']) {
    const input = { household: 'S2', player: 'RINCON_SYNTHETIC_JACK', room: 'Stereo room', name };
    const saved = row({ groups: [{ coordinator: 'Living Room@S2', members: [],
      source: { kind: 'line_in', name: input.player, line_in: input }, playing: false }] });
    const decoded = Scenes.sceneOf(saved);
    assert.deepEqual(decoded.groups[0].source.line_in, input);
    assert.equal(Object.isFrozen(decoded.groups[0].source.line_in), true);
    assert.match(Scenes.detail(decoded), /physical input/);
    assert.match(Schedules.scenesOf([saved])[0].details, /RINCON_SYNTHETIC_JACK/);
    assert.match(DashboardSession.sceneSource(DashboardSession.scene(saved).groups[0].source), /Stereo room.*S2/);
    for (const field of ['household', 'player', 'room', 'name']) {
      const changed = structuredClone(saved); changed.groups[0].source.line_in[field] += '_changed';
      if (field === 'player') changed.groups[0].source.name = changed.groups[0].source.line_in.player;
      assert.notEqual(Scenes.signature(decoded), Scenes.signature(Scenes.sceneOf(changed)));
    }
    for (const edit of [
      source => { delete source.line_in; }, source => { delete source.line_in.name; },
      source => { source.name = 'RINCON_ANOTHER'; }, source => { source.line_in.household = ''; },
      source => { source.line_in.player = 'invalid player'; }, source => { source.line_in.room = '\nroom'; },
      source => { source.uri = 'x-rincon-stream:injected'; }, source => { source.kind = 'keep'; },
      source => { source.line_in.name = 17; }, source => { source.line_in.extra = 'unknown'; },
    ]) {
      const invalid = structuredClone(saved); edit(invalid.groups[0].source);
      assert.throws(() => Scenes.sceneOf(invalid));
      assert.throws(() => DashboardSession.scene(invalid));
      assert.throws(() => Schedules.scenesOf([invalid]));
    }
  }
});
