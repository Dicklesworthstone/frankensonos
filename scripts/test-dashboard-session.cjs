'use strict';
const { test } = require('node:test');
const assert = require('node:assert/strict');
const http = require('node:http');
const C = require('../crates/fsonos-api/src/remote/dashboard-core.js');
const S = require('../crates/fsonos-api/src/remote/dashboard-session.js');
const clone = (v) => structuredClone(v);
const zone = (h = 'S2') => ({ household: h, coordinator_room: 'Studio', members: ['Studio', 'Kitchen'], transport_state: 'playing' });
const track = () => ({ uri: 'synthetic:movement', title: 'II. Andante', queue_position: 2, position_secs: 70, duration_secs: 400 });
const work = () => ({ composer: 'Synthetic composer', title: 'Three rooms', movements: 3, movement: 2,
  performers: ['Synthetic quartet'], album: 'Study', minutes: 21, movement_title: 'II. Andante',
  reason: { summary: 'Artist spacing and preferences.', factors: [{ factor: 'artist_spacing', weight: 1400 }, { factor: 'feedback', weight: 800 }], relaxed: [] } });
const dj = () => ({ zone: 'Studio', running: true, now: work(), next: [{ ...work(), movement: undefined }],
  steering: { source: 'session', mood: 'focus', constraints: { energy_bias: -1 }, added: {}, expires_at: 1800000000, expires_in_secs: 3600 } });
const scene = () => ({ name: 'Dinner', saved: 1700000000, groups: [{ coordinator: 'Studio@S2', members: ['Kitchen@S2'], source: { kind: 'dj', mood: 'dinner' }, playing: true }],
  volumes: { 'Studio@S2': 22, 'Kitchen@S2': 18 }, mutes: { 'Kitchen@S2': false } });
const queueScene = () => ({ ...scene(), groups: [{ ...scene().groups[0], source: { kind: 'queue', queue: {
  coordinator: 'RINCON_SYNTHETIC', household: 'Sonos_fixture', update_id: 17, track: 3,
  position_secs: 70, play_mode: 'REPEAT_ALL', boot_seq: 9 } } }] });
const hit = () => ({ kind: 'track', title: 'A song', subtitle: 'An artist', source_uri: 'spotify:track:synthetic', score: 1 });
const deferred = () => { let resolve, reject; const promise = new Promise((a,b) => { resolve=a;reject=b; });return {resolve,reject,promise}; };
const tick = () => new Promise((r) => setImmediate(r));
function fixture({demo=false}={}) {
  let time = 1000, hook=null;
  const data = { zones:[zone(), zone('S1')], states: new Map(), dj:dj(), scene:scene(), moods:{moods:[{name:'focus',constraints:{energy_bias:-1}},{name:'dinner',constraints:{energy_bias:0}}]}, hits:[hit()] };
  for(const z of data.zones) data.states.set(C.key(z),{zone:z,transport_state:'playing',volume:20,group_volume:22,track:track()});
  const calls=[];
  const call=async(url,body)=>{
    calls.push({url,body:clone(body)});
    if(hook) { const v=hook(url,body); if(v!==undefined) return v; }
    if(url==='/zones') return clone(data.zones);
    if(url==='/dj/moods') return clone(data.moods);
    if(url==='/scenes') return [clone(data.scene)];
    if(url==='/scenes/Dinner') return clone(data.scene);
    if(url.endsWith('/state')) return clone(data.states.get(decodeURIComponent(url.split('/')[2])));
    if(url.endsWith('/dj')) return clone(data.dj);
    if(url.startsWith('/library/search')) return clone(data.hits);
    if(body!==undefined){
      if(url==='/dj/feedback') return {zone:'Studio',signal:body.signal,work:'Synthetic composer: Three rooms',composer:data.dj.now.composer,done:'Feedback recorded'};
      if(url==='/scenes/Dinner/apply') return {scene:'Dinner',done:'Scene applied',changed:true,complete:true,steps:['Group','Set volumes']};
      return {done:'Accepted',changed:true};
    }
    throw new Error(`Unexpected request ${url}`);
  };
  const controller=C.model({call,demo,now:()=>time});
  const session=S.model({call,controller,demo,now:()=>time});
  return {data,calls,call,controller,session,setHook(f){hook=f;},time(v){time=v;},writes:()=>calls.filter((c)=>c.body!==undefined),
    async ready(){await controller.refresh();await session.load();await session.catalog();return this;} };
}
test('strict decoding preserves whole movements and actual per-mille factors, without invented scores',()=>{
  const v=S.dj(dj(),zone());assert.equal(v.now.movements,3);assert.equal(v.now.reason.factors[0].weight,1400);
  assert.throws(()=>v.next.push(work()));assert.equal(S.djIdentity(v),S.djIdentity({...dj(),steering:{...dj().steering,expires_in_secs:5}}));
});
test('malformed current works, factor values, wrong rooms and invalid movement numbers are rejected',()=>{
  for(const value of [null,{...dj(),zone:'Elsewhere'},{...dj(),steering:null},{...dj(),now:{...work(),movement:4}},
    {...dj(),now:{...work(),reason:{summary:'x',factors:[{factor:'feedback',weight:1.5}]}}}])assert.throws(()=>S.dj(value,zone()));
});
test('scene and mood catalogs reject incomplete shapes and duplicated names',()=>{
  assert.equal(S.scenes([scene()])[0].volumes['Kitchen@S2'],18);
  for(const v of [null,[{...scene(),volumes:{bad:101}}],[scene(),scene()]])assert.throws(()=>S.scenes(v));
  assert.throws(()=>S.moods({moods:[{name:'focus',constraints:{}},{name:'focus',constraints:{}}]}));
});
const nativePlaylistSource = () => ({ kind: 'sonos_playlist', name: 'SQ:9',
  playlist: { household: 'SIM_HOUSEHOLD_S1', id: 'SQ:9', title: 'Saved evening playlist' } });
const selectedTracksSource = () => ({ kind: 'tracks', tracks: [
  { source_uri: `spotify:track:${'A'.repeat(22)}`, title: 'First and third' },
  { source_uri: `spotify:episode:${'B'.repeat(22)}`, title: 'Second' },
  { source_uri: `spotify:track:${'A'.repeat(22)}`, title: 'First and third' },
] });
test('dashboard loads and reviews concrete ordered scenes for playing and silent staging', async () => {
  for (const playing of [true, false]) {
    const f = fixture(); f.data.scene.groups[0].source = selectedTracksSource(); f.data.scene.groups[0].playing = playing;
    await f.ready(); assert.equal(f.session.state.catalogError, '');
    const pending = await f.session.reviewScene('Dinner'); assert.ok(pending);
    assert.deepEqual(pending.scene.groups[0].source, selectedTracksSource());
    assert.equal(pending.scene.groups[0].playing, playing);
    assert.match(S.sceneSource(pending.scene.groups[0].source), /1\. First and third[\s\S]*2\. Second[\s\S]*3\. First and third/);
    assert.deepEqual(f.writes(), []);
    assert.equal(await f.session.confirm(pending), true);
    assert.equal(await f.session.confirm(pending), false);
    assert.deepEqual(f.writes(), [{ url: '/scenes/Dinner/apply', body: {} }]);
  }
});
test('dashboard rejects reordered, edited or shortened track scenes before recalling them', async () => {
  for (const change of ['order', 'title', 'repeat']) {
    const f = fixture(); f.data.scene.groups[0].source = selectedTracksSource(); await f.ready();
    const pending = await f.session.reviewScene('Dinner'); assert.ok(pending);
    const tracks = f.data.scene.groups[0].source.tracks;
    if (change === 'order') [tracks[0], tracks[1]] = [tracks[1], tracks[0]];
    if (change === 'title') tracks[0].title = 'Changed';
    if (change === 'repeat') tracks.pop();
    assert.equal(await f.session.confirm(pending), false); assert.deepEqual(f.writes(), []);
  }
});
test('a native playlist scene remains selectable alongside the rest of the dashboard catalog', async () => {
  for (const playing of [true, false]) {
    const f = fixture(); f.data.scene.groups[0].source = nativePlaylistSource(); f.data.scene.groups[0].playing = playing;
    f.setHook(url => url === '/scenes' ? [clone(f.data.scene), { ...scene(), name: 'Other music' }] : undefined);
    await f.ready(); assert.equal(f.session.state.catalogError, '');
    assert.deepEqual(f.session.state.scenes.map(value => value.name), ['Dinner', 'Other music']);
    const review = await f.session.reviewScene('Dinner'); assert.ok(review);
    assert.equal(review.scene.groups[0].playing, playing);
    assert.match(S.sceneSource(review.scene.groups[0].source), /Saved evening playlist/);
    assert.match(S.sceneSource(review.scene.groups[0].source), /SQ:9.*SIM_HOUSEHOLD_S1/);
    assert.equal(await f.session.confirm(review), true);
    assert.deepEqual(f.writes(), [{ url: '/scenes/Dinner/apply', body: {} }]);
  }
});
test('native playlist scene parsing rejects incomplete, conflicting or hidden identities', () => {
  const good = nativePlaylistSource();
  for (const source of [{ ...good, playlist: null }, { ...good, name: 'SQ:10' },
    { ...good, playlist: { ...good.playlist, household: '' } }, { ...good, playlist: { ...good.playlist, title: '' } },
    { ...good, playlist: { ...good.playlist, id: 'FV:2/9' } }, { ...good, uri: 'spotify:playlist:ignored' },
    { ...good, mood: 'ignored' }, { ...good, direction: {} }, { ...good, queue: {} }, { ...good, kind: 'keep' }]) {
    const value = scene(); value.groups[0].source = source; assert.throws(() => S.scene(value));
  }
});
test('changed saved playlist binding or title cancels a previously reviewed dashboard scene', async () => {
  for (const field of ['household', 'id', 'title']) {
    const f = fixture(); f.data.scene.groups[0].source = nativePlaylistSource(); await f.ready();
    const review = await f.session.reviewScene('Dinner'); assert.ok(review);
    f.data.scene.groups[0].source.playlist[field] = field === 'id' ? 'SQ:10' : 'Changed identity';
    if (field === 'id') f.data.scene.groups[0].source.name = 'SQ:10';
    assert.equal(await f.session.confirm(review), false); assert.equal(f.writes().length, 0);
  }
});
test('dashboard queue backups retain count and make queue replacement explicit',()=>{
  const value=queueScene();value.groups[0].source.kind='queue_backup';value.groups[0].source.queue.total=4;
  const decoded=S.scene(value);
  assert.equal(decoded.groups[0].source.queue.total,4);
  assert.match(S.sceneSource(decoded.groups[0].source),/Saved queue backup, 4 entries/);
  assert.match(S.sceneSource(decoded.groups[0].source),/replaces the original player’s current queue/);
  const missing=clone(value);delete missing.groups[0].source.queue.total;assert.throws(()=>S.scene(missing));
  const wrong=clone(value);wrong.groups[0].source.kind='queue';assert.throws(()=>S.scene(wrong));
  const invalid=clone(value);invalid.groups[0].source.queue.total=1001;assert.throws(()=>S.scene(invalid));
});
test('dashboard scenes preserve and display reusable DJ direction without hiding invalid fields',()=>{
  const value=scene();value.groups[0].source.direction={constraints:{include_artists:['Earth, Wind & Fire']},for_secs:17};
  const decoded=S.scene(value);
  assert.deepEqual(decoded.groups[0].source.direction,value.groups[0].source.direction);
  assert.equal(Object.isFrozen(decoded.groups[0].source.direction.constraints.include_artists),true);
  assert.match(S.sceneSource(decoded.groups[0].source),/Earth, Wind & Fire/);
  assert.match(S.sceneSource(decoded.groups[0].source),/17 seconds on each start/);
  for(const direction of [{constraints:{unsupported:true}},{constraints:{energy_bias:3}},{for_secs:0}]){
    const bad=clone(value);bad.groups[0].source.direction=direction;assert.throws(()=>S.scene(bad));
  }
  const hidden=clone(value);hidden.groups[0].source.kind='keep';assert.throws(()=>S.scene(hidden));
});
test('every saved DJ direction change prevents a previously reviewed dashboard scene write',async()=>{
  const direction={constraints:{include_genres:['jazz']},for_secs:7200};
  for(const changed of [undefined,{}, {...direction,for_secs:60},{constraints:{include_genres:['classical']},for_secs:7200}]){
    const f=fixture();f.data.scene.groups[0].source.direction=clone(direction);await f.ready();
    const pending=await f.session.reviewScene('Dinner');assert.ok(pending);
    f.data.scene.groups[0].source.direction=clone(changed);
    assert.equal(await f.session.confirm(pending),false);assert.equal(f.writes().length,0);
  }
});
test('dashboard queue scenes retain a frozen exact recall reference and explain its limit',()=>{
  const v = S.scene(queueScene());
  assert.deepEqual(v.groups[0].source.queue, queueScene().groups[0].source.queue);
  assert.equal(Object.isFrozen(v.groups[0].source.queue), true);
  assert.match(S.sceneSource(v.groups[0].source), /track #3 at 1:10/);
  assert.match(S.sceneSource(v.groups[0].source), /original player and unchanged queue/);
  for (const bad of [null, {}, { ...v.groups[0].source.queue, track: 0 },
    { ...v.groups[0].source.queue, play_mode: 'unknown' }]) {
    const value = queueScene(); value.groups[0].source.queue = bad;
    assert.throws(() => S.scene(value));
  }
  const hidden = queueScene(); hidden.groups[0].source.kind = 'keep';
  assert.throws(() => S.scene(hidden));
});
test('dashboard queue recall rechecks the entire saved reference before writing',async()=>{
  for (const changed of [false, true]) {
    const f = fixture(); f.data.scene = queueScene(); await f.ready();
    const reviewed = await f.session.reviewScene('Dinner');
    assert.equal(reviewed.scene.groups[0].source.queue.track, 3);
    if (changed) f.data.scene.groups[0].source.queue.boot_seq += 1;
    assert.equal(await f.session.confirm(reviewed), !changed);
    assert.equal(f.writes().length, changed ? 0 : 1);
    if (!changed) assert.deepEqual(f.writes()[0], { url: '/scenes/Dinner/apply', body: {} });
  }
});
test('session catalog and status are read-only, and movement count is not a track queue length',async()=>{
  const f=await fixture().ready();assert.equal(f.session.state.dj.now.movements,3);assert.equal(f.session.state.moods.length,2);assert.equal(f.writes().length,0);
});
test('steering review freezes exact scope, native mood and duration; chooses without writing',async()=>{
  const f=await fixture().ready();const r=f.session.review('steer',{mood:'dinner',for_secs:3600});
  assert.equal(r.label,'Studio + Kitchen');assert.deepEqual(r.body,{zone:'Studio@S2',mood:'dinner',for_secs:3600});
  assert.throws(()=>r.body.zone='Elsewhere');assert.equal(f.writes().length,0);assert.match(r.detail,/next pick/);
  assert.equal(await f.session.confirm(r),true);assert.deepEqual(f.writes(),[{url:'/dj/steer',body:r.body}]);
});
test('a catalog-defined mood is mandatory, durations are bounded and unrelated fields never enter a write',async()=>{
  const f=await fixture().ready();for(const args of [{mood:'fake'},{mood:'dinner',for_secs:0},{mood:'dinner',for_secs:NaN}])assert.equal(f.session.review('steer',args),null);
  const r=f.session.review('steer',{mood:'dinner',for_secs:1800,volume:100,source_uri:'evil'});
  assert.deepEqual(Object.keys(r.body),['zone','mood','for_secs']);
});
test('start uses the native start contract, while already-running sessions cannot start twice',async()=>{
  const f=await fixture().ready();assert.equal(f.session.review('start'),null);
  f.data.dj.running=false;await f.session.load();const r=f.session.review('start',{mood:'focus',for_secs:7200});
  assert.equal(await f.session.confirm(r),true);assert.deepEqual(f.writes()[0],{url:'/dj/start',body:{zone:'Studio@S2',mood:'focus',for_secs:7200}});
});
test('whole-work skip, stop, and program reset have distinct native contracts',async()=>{
  for(const [kind,url,body] of [['skip','/dj/skip',{zone:'Studio@S2'}],['stop','/dj/stop',{zone:'Studio@S2'}],['clear','/dj/steer',{zone:'Studio@S2',clear:true}]]){
    const f=await fixture().ready();const r=f.session.review(kind);assert.equal(await f.session.confirm(r),true);assert.deepEqual(f.writes()[0],{url,body});
  }
});
test('likes/dislikes record feedback about a checked work without a transport skip',async()=>{
  for(const kind of ['like','dislike']){
    const f=await fixture().ready();const r=f.session.review(kind);assert.equal(await f.session.confirm(r),true);
    assert.deepEqual(f.writes()[0],{url:'/dj/feedback',body:{zone:'Studio@S2',signal:kind}});
  }
});
test('a work or movement changing during review stops feedback and skip before dispatch',async()=>{
  for(const kind of ['like','skip']){
    const f=await fixture().ready();const r=f.session.review(kind);f.data.dj.now.movement=3;
    assert.equal(await f.session.confirm(r),false);assert.equal(f.writes().length,0);assert.match(f.controller.state.message,/session or current work changed/);
  }
});
test('transport and duplicate-track queue slots are verified in addition to work metadata',async()=>{
  const f=await fixture().ready();const r=f.session.review('skip');f.data.states.get('Studio@S2').track.queue_position=3;
  assert.equal(await f.session.confirm(r),false);assert.equal(f.writes().length,0);
});
test('the passage of steering countdown seconds is not treated as a new session',async()=>{
  const f=await fixture().ready();const r=f.session.review('skip');f.data.dj.steering.expires_in_secs=3500;
  assert.equal(await f.session.confirm(r),true);
});
test('a changed mood definition is detected before it silently steers something different',async()=>{
  const f=await fixture().ready();const r=f.session.review('steer',{mood:'dinner'});f.data.moods.moods[1].constraints.energy_bias=2;
  assert.equal(await f.session.confirm(r),false);assert.equal(f.writes().length,0);assert.match(f.controller.state.message,/mood definition changed/);
});
test('scene review reads the complete saved spec and whole-house topology without applying it',async()=>{
  const f=await fixture().ready();const r=await f.session.reviewScene('Dinner');assert.deepEqual(r.scene.volumes,scene().volumes);assert.equal(f.writes().length,0);
  assert.equal(await f.session.confirm(r),true);assert.deepEqual(f.writes()[0],{url:'/scenes/Dinner/apply',body:{}});
});
test('a reviewed scene binds the fade and exact saved revision at dispatch', async () => {
  const f = fixture(); f.data.scene.revision = 'scene-v1:original';
  await f.ready();
  const r = await f.session.reviewScene('Dinner', 30);
  assert.ok(r); assert.equal(f.writes().length, 0);
  assert.deepEqual(r.body, { fade_secs: 30, expected_revision: 'scene-v1:original' });
  assert.equal(await f.session.confirm(r), true);
  assert.deepEqual(f.writes(), [{ url: '/scenes/Dinner/apply', body: r.body }]);
  assert.equal(await f.session.confirm(r), false);
});
test('malformed scene transitions never reach playback', async () => {
  const f = await fixture().ready();
  for (const duration of [61, -1, 1.5, NaN, '15']) {
    assert.equal(await f.session.reviewScene('Dinner', duration), null);
    assert.equal(f.session.state.pending, null);
  }
  for (const revision of ['absent', '', 12, 'bad\nrevision']) {
    f.data.scene.revision = revision;
    assert.equal(await f.session.reviewScene('Dinner'), null);
  }
  assert.deepEqual(f.writes(), []);
});
test('scene edits and changed grouping invalidate the review before the first scene command',async()=>{
  for(const change of ['scene','groups']){
    const f=await fixture().ready();const r=await f.session.reviewScene('Dinner');
    if(change==='scene')f.data.scene.volumes['Kitchen@S2']=50;else f.data.zones[0].members=['Studio'];
    assert.equal(await f.session.confirm(r),false);assert.equal(f.writes().length,0);
  }
});
test('partial scene results preserve failed and skipped steps without claiming a complete restoration',async()=>{
  const f=await fixture().ready();const r=await f.session.reviewScene('Dinner');
  f.setHook((url)=>url==='/scenes/Dinner/apply'?{scene:'Dinner',done:'Partly applied',changed:true,complete:false,steps:['Set volume'],failed:[{step:'Join',detail:'Offline'}],skipped:['Kitchen']}:undefined);
  assert.equal(await f.session.confirm(r),true);assert.equal(f.session.state.result.complete,false);assert.equal(f.session.state.result.failed.length,1);
  assert.match(f.controller.state.message,/Partial result/);assert.equal(f.writes().length,1);
});
test('search keeps unsupported sources read-only and plays a specific reviewed identity, not a rank',async()=>{
  const f=await fixture().ready();f.data.hits.push({title:'Unknown',kind:'future',source_uri:'javascript:bad'});await f.session.search('A song');
  assert.equal(f.session.review('play',{hit:f.session.state.hits[1]}),null);
  const r=f.session.review('play',{hit:f.session.state.hits[0]});assert.equal(await f.session.confirm(r),true);
  assert.deepEqual(f.writes()[0],{url:'/play',body:{zone:'Studio@S2',source_uri:'spotify:track:synthetic',title:'A song'}});
});
for (const kind of ['track', 'album', 'playlist', 'artist', 'episode', 'show']) test(`dashboard search preserves reviewed ${kind} identity and waits for confirmation`,async()=>{
  const f=await fixture().ready();
  const source_uri=`spotify:${kind}:0123456789ABCDEFabcdef`;
  f.data.hits=[{kind,title:`A ${kind}`,source_uri}];await f.session.search(kind);
  assert.equal(f.session.state.hits[0].playable,true);assert.equal(f.writes().length,0);
  const review=f.session.review('play',{hit:f.session.state.hits[0]});
  assert.ok(review);assert.equal(f.writes().length,0);
  assert.match(review.detail,['album','playlist','artist'].includes(kind)?/Replaces this group’s queue/:/Replaces the current source/);
  assert.equal(await f.session.confirm(review),true);assert.equal(await f.session.confirm(review),false);
  assert.deepEqual(f.writes(),[{url:'/play',body:{zone:'Studio@S2',source_uri,title:`A ${kind}`}}]);
});
test('household favorites use the favorite endpoint, not a fabricated Spotify URI',async()=>{
  const f=await fixture().ready();f.data.hits=[{title:'Radio',kind:'favorite',favorite:'FV:2/7'}];await f.session.search('Radio');
  const r=f.session.review('play',{hit:f.session.state.hits[0]});assert.equal(await f.session.confirm(r),true);
  assert.deepEqual(f.writes()[0],{url:'/play/favorite',body:{zone:'Studio@S2',favorite:'FV:2/7'}});
});
test('a search result that no longer exists is not replaced with the new top result',async()=>{
  const f=await fixture().ready();await f.session.search('A song');const r=f.session.review('play',{hit:f.session.state.hits[0]});f.data.hits=[{...hit(),source_uri:'spotify:track:another'}];
  assert.equal(await f.session.confirm(r),false);assert.equal(f.writes().length,0);
});
test('the latest search wins over an old query response',async()=>{
  const f=await fixture().ready(),d=deferred();f.setHook(url=>url.includes('q=old')?d.promise:undefined);
  const first=f.session.search('old');await f.session.search('new');d.resolve([{...hit(),title:'Old'}]);await first;
  assert.equal(f.session.state.query,'new');assert.equal(f.session.state.hits[0].title,'A song');
});
test('switching targets refuses old reviews, including identical room names in another household',async()=>{
  const f=await fixture().ready();const r=f.session.review('skip');f.controller.select('Studio@S1');await f.session.load();
  assert.equal(await f.session.confirm(r),false);assert.equal(f.writes().length,0);const next=f.session.review('skip');await f.session.confirm(next);
  assert.equal(f.writes()[0].body.zone,'Studio@S1');
});
test('native transport and session controls share one mutation lane and cannot interleave',async()=>{
  const f=await fixture().ready(),d=deferred();const r=f.session.review('skip');f.setHook((url,body)=>body?d.promise:undefined);
  const first=f.session.confirm(r);await tick();assert.equal(f.controller.state.busy,true);assert.equal(await f.controller.command('next'),false);
  assert.equal(await f.session.confirm(r),false);assert.equal(f.controller.select('Studio@S1'),false);assert.equal(f.writes().length,1);
  d.resolve({done:'Skipped',changed:true});await first;
});
test('cancel during preflight and hide during preflight prevent dispatch',async()=>{
  for(const cancel of ['cancel','suspend']){
    const f=await fixture().ready(),d=deferred();const r=f.session.review('skip');f.setHook(url=>url.endsWith('/dj')?d.promise:undefined);
    const first=f.session.confirm(r);await tick();f.session[cancel]();d.resolve(dj());assert.equal(await first,false);assert.equal(f.writes().length,0);
  }
});
test('late replies after a hidden sent command retain uncertainty and do not enable replay',async()=>{
  const f=await fixture().ready(),d=deferred();const r=f.session.review('skip');f.setHook((url,body)=>body?d.promise:undefined);
  const first=f.session.confirm(r);await tick();f.controller.suspend();f.session.suspend();d.reject(new Error('Lost'));
  await first;assert.equal(f.controller.state.uncertain,true);assert.equal(f.writes().length,1);f.controller.resume();f.session.resume();f.setHook(null);
  await f.controller.refresh();assert.equal(f.controller.canControl(),false);await f.controller.refresh(true);assert.equal(f.controller.canControl(),true);
});
test('malformed feedback acknowledgement is not a successful learning event',async()=>{
  const f=await fixture().ready();const r=f.session.review('like');f.setHook((url)=>url==='/dj/feedback'?{done:'ok',signal:'dislike',zone:'Studio'}:undefined);
  assert.equal(await f.session.confirm(r),false);assert.equal(f.controller.state.uncertain,true);assert.equal(f.writes().length,1);
});
test('preview can explore real UI reviews but can never submit',async()=>{
  const f=await fixture({demo:true}).ready();for(const r of [f.session.review('skip'),await f.session.reviewScene('Dinner')]){
    assert.ok(r);assert.equal(await f.session.confirm(r),false);
  }assert.equal(f.writes().length,0);
});
test('expired DJ observations cannot generate fresh action reviews',async()=>{
  const f=await fixture().ready();f.time(50000);assert.equal(f.session.review('skip'),null);assert.equal(f.writes().length,0);
});
test('stored mutation callbacks cannot dispatch after the operation returned',async()=>{
  const f=await fixture().ready();let send;
  await f.controller.mutate(async(lease)=>{send=lease.send;return{done:'No action',changed:false};});
  await assert.rejects(send('/next',{zone:'Studio@S2'}),/view changed/);assert.equal(f.writes().length,0);
});
test('failed refresh preserves the previous timestamp instead of making an old position look recent',async()=>{
  const f=await fixture().ready();f.time(20000);f.setHook(url=>{if(url.endsWith('/state'))throw new Error('offline');});
  await f.controller.refresh();assert.equal(f.controller.selected().at,1000);assert.equal(f.controller.selected().fresh,false);
});
test('real loopback HTTP: reviewed scene application sends the exact native body once',async(t)=>{
  const f=await fixture().ready();const server=http.createServer(async(req,res)=>{let b='';for await(const chunk of req)b+=chunk;
    try{const value=await f.call(req.url,b?JSON.parse(b):undefined);res.setHeader('content-type','application/json');res.end(JSON.stringify(value));}
    catch(e){res.statusCode=500;res.end(JSON.stringify({detail:e.message}));}});
  await new Promise(r=>server.listen(0,'127.0.0.1',r));t.after(()=>new Promise(r=>{server.closeAllConnections();server.close(r);}));
  const base=`http://127.0.0.1:${server.address().port}`,call=C.request({fetcher:(u,i)=>fetch(base+u,i)});
  const controller=C.model({call}),session=S.model({call,controller});await controller.refresh();await session.catalog();
  const r=await session.reviewScene('Dinner');assert.equal(await session.confirm(r),true);assert.equal(f.writes().length,1);
  assert.deepEqual(f.writes()[0].body,{});
});
test('a feedback reply for another work by the same composer stays uncertain',async()=>{
  const f=await fixture().ready();const r=f.session.review('like');
  f.setHook(url=>url==='/dj/feedback'?{zone:'Studio',composer:'Synthetic composer',work:'Synthetic composer: Another work',signal:'like',done:'Recorded'}:undefined);
  assert.equal(await f.session.confirm(r),false);assert.equal(f.controller.state.uncertain,true);
});
test('incomplete scene sources and excessive room-level maps cannot be previewed as valid',()=>{
  for(const source of [{kind:'favorite'},{kind:'uri'},{kind:'dj',mood:17}])assert.throws(()=>S.scene({...scene(),groups:[{...scene().groups[0],source}]}));
  assert.throws(()=>S.scene({...scene(),volumes:Object.fromEntries(Array.from({length:257},(_,i)=>[String(i),5]))}));
});


test('a stale DJ movement cannot authorize feedback on a different observed source',async()=>{
  const f=await fixture().ready();f.data.states.get('Studio@S2').track.title='Different source';
  await f.controller.refresh();
  for(const kind of ['like','dislike','skip'])assert.equal(f.session.review(kind),null);
  assert.equal(f.writes().length,0);
});

test('newly mismatched movement metadata is checked again before feedback dispatch',async()=>{
  const f=await fixture().ready();const r=f.session.review('like');
  f.data.states.get('Studio@S2').track.title='Different source';
  assert.equal(await f.session.confirm(r),false);assert.equal(f.writes().length,0);
  assert.match(f.controller.state.message,/does not match playback/);
});

test('native favorite changes fence an already running favorite preflight without affecting other households', async () => {
  for (const [change, allowed] of [
    [{ household: 'S2', favorites: true, playlists: false }, false],
    [{ household: 'S1', favorites: true, playlists: false }, true],
    [{ household: 'S2', favorites: false, playlists: true }, true],
  ]) {
    const f = await fixture().ready();
    f.data.hits = [{ title: 'Radio', kind: 'favorite', favorite: 'FV:2/7' }];
    await f.session.search('Radio');
    const reviewed = f.session.review('play', { hit: f.session.state.hits[0] }), held = deferred();
    let waiting = false;
    f.setHook(url => {
      if (url.startsWith('/library/search')) { waiting = true; return held.promise; }
    });
    const action = f.session.confirm(reviewed); await tick();
    assert.equal(waiting, true); assert.equal(f.session.state.pending, null);
    f.session.catalogChanged(change); held.resolve(clone(f.data.hits));
    assert.equal(await action, allowed); assert.equal(f.writes().length, allowed ? 1 : 0);
    if (!allowed) assert.equal(f.controller.state.uncertain, false);
  }
});

test('native favorite changes preserve the single outcome of an already submitted favorite command', async () => {
  const f = await fixture().ready();
  f.data.hits = [{ title: 'Radio', kind: 'favorite', favorite: 'FV:2/7' }];
  await f.session.search('Radio');
  const reviewed = f.session.review('play', { hit: f.session.state.hits[0] }), held = deferred();
  f.setHook((url, body) => body === undefined ? undefined : held.promise);
  const action = f.session.confirm(reviewed); await tick(); assert.equal(f.writes().length, 1);
  f.session.catalogChanged({ household: 'S2', favorites: true, playlists: false });
  held.resolve({ done: 'Favorite accepted once', changed: true });
  assert.equal(await action, true); assert.equal(f.controller.state.uncertain, false);
  assert.equal(await f.session.confirm(reviewed), false); assert.equal(f.writes().length, 1);
  assert.equal(f.controller.state.message, 'Favorite accepted once');
});

test('dashboard recalls a frozen native selection once and rejects later selection changes', async () => {
  const source = () => ({ ...nativePlaylistSource(), kind: 'sonos_playlist_tracks', tracks: [
    { source_uri: 'x-file-cifs://example.invalid/local.flac', title: 'Local occurrence' },
    { source_uri: 'x-sonos-http:catalog.mp3?sid=7&sn=4', title: 'Service occurrence' },
    { source_uri: 'x-file-cifs://example.invalid/local.flac', title: 'Local occurrence' },
  ] });
  for (const changed of [false, true]) {
    const f = fixture(); f.data.scene.groups[0].source = source(); f.data.scene.groups[0].playing = false;
    await f.ready(); assert.equal(f.session.state.catalogError, '');
    const pending = await f.session.reviewScene('Dinner'); assert.ok(pending);
    assert.deepEqual(pending.scene.groups[0].source, source());
    assert.match(S.sceneSource(pending.scene.groups[0].source), /1\. Local occurrence[\s\S]*2\. Service occurrence[\s\S]*3\. Local occurrence/);
    if (changed) f.data.scene.groups[0].source.tracks.pop();
    assert.equal(await f.session.confirm(pending), !changed);
    assert.equal(await f.session.confirm(pending), false);
    assert.deepEqual(f.writes(), changed ? [] : [{ url: '/scenes/Dinner/apply', body: {} }]);
  }
});

test('a cache search started without speakers survives discovery and rechecks only its original scope', async () => {
  const f = fixture();
  f.data.zones = [];
  await f.controller.refresh();
  f.data.hits.push({ title: 'Wrong household', kind: 'favorite', favorite: 'FV:2/4' });
  assert.equal(await f.session.search('A song'), true);
  const found = f.session.state.hits[0];
  assert.equal(f.session.state.hits.length, 1);
  assert.equal(f.session.review('play', { hit: found }), null);
  f.session.catalogChanged({ favorites: true });
  f.data.zones = [zone()];
  await f.controller.refresh(); f.controller.select('Studio@S2'); await f.session.load();
  assert.equal(f.session.state.hits[0], found);
  const review = f.session.review('play', { hit: found });
  assert.ok(review);
  assert.equal(await f.session.confirm(review), true);
  assert.deepEqual(f.writes(), [{ url: '/play', body: { zone: 'Studio@S2', source_uri: found.source_uri, title: found.title } }]);
  const searches = f.calls.filter(row => row.url.startsWith('/library/search'));
  assert.equal(searches.length, 2);
  assert.ok(searches.every(row => !new URL(row.url, 'http://fixture').searchParams.has('zone')));
});

test('cache-only search supersedes a late household result and refuses a changed cached song', async () => {
  const f = await fixture().ready(), gate = deferred();
  f.setHook(url => url.startsWith('/library/search?') && url.includes('zone=') ? gate.promise : undefined);
  const first = f.session.search('station');
  await f.session.search('A song', false);
  const hit = f.session.state.hits[0], review = f.session.review('play', { hit });
  gate.resolve([{ kind: 'favorite', title: 'Old station', favorite: 'FV:2/4' }]);
  assert.equal(await first, false); assert.equal(f.session.state.hits[0], hit);
  f.data.hits = [];
  assert.equal(await f.session.confirm(review), false); assert.deepEqual(f.writes(), []);
});

test('an unreachable selected group falls back to a cache-only search', async () => {
  const f = await fixture().ready();
  f.controller.invalidate(['Studio@S2']);
  assert.equal(await f.session.search('A song'), true);
  assert.equal(f.session.state.searchZone, '');
  assert.equal(f.session.review('play', { hit: f.session.state.hits[0] }), null);
  assert.deepEqual(f.writes(), []);
});

test('an artist search reviews queue replacement and retains the chosen Spotify identity', async () => {
  const f = await fixture().ready();
  const artist = id => ({ kind: 'artist', title: 'Ensemble', subtitle: 'Overture',
    source_uri: `spotify:artist:${id.padStart(22, '0')}` });
  f.data.hits = [artist('1'), artist('2')];
  await f.session.search('Ensemble', false);
  const review = f.session.review('play', { hit: f.session.state.hits[1] });
  assert.match(review.detail, /[Rr]eplaces.*queue.*up to 10 tracks/);
  assert.equal(await f.session.confirm(review), true);
  assert.deepEqual(f.writes(), [{ url: '/play', body: {
    zone: 'Studio@S2', source_uri: artist('2').source_uri, title: 'Ensemble' } }]);
});
