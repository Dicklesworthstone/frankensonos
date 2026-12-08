// A listening cockpit for FrankenSonos, not a second playback backend.
'use strict';
(() => {
  const C = DashboardCore, S = DashboardSession, $ = (id) => document.getElementById(id);
  const demo = new URLSearchParams(location.search).get('demo') === '1' || document.body.dataset.preview === 'true';
  const el = (tag, cls, text) => { const n = document.createElement(tag); if (cls) n.className = cls; if (text != null) n.textContent = text; return n; };
  function icon(name) {
    const n = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    const u = document.createElementNS(n.namespaceURI, 'use'); u.setAttribute('href', `#i-${name}`); n.append(u); n.setAttribute('aria-hidden', 'true'); return n;
  }
  const sentence = (v) => String(v).replaceAll('_', ' ').replaceAll('-', ' ');
  const title = (v) => sentence(v).replace(/^./, (c) => c.toUpperCase());
  const setting = (key, value) => { try { if (value === undefined) return localStorage.getItem(`fsonos:visual:${key}`); localStorage.setItem(`fsonos:visual:${key}`, value); } catch (_) { /* Storage is optional. */ } };
  // Explicit preview fixtures: no fallback ever substitutes these for a failed daemon read.
  const fixtureZones = [
    { household: 'S2', coordinator_room: 'Studio', members: ['Studio', 'Kitchen', 'Dining room'], transport_state: 'playing' },
    { household: 'S2', coordinator_room: 'Terrace', members: ['Terrace'], transport_state: 'paused' },
    { household: 'S1', coordinator_room: 'Reading room', members: ['Reading room'], transport_state: 'stopped' },
  ];
  const fixtureWork = { composer: 'Adrian Vale', title: 'Nocturne in Blue', album: 'Rooms of Memory', performers: ['Northlight Ensemble'],
    movements: 3, movement: 2, movement_title: 'II. Glass & Rain', minutes: 24,
    reason: { summary: 'A gentler turn. An artist you haven’t heard lately, and space for a whole work to unfold.',
      factors: [{ factor: 'composer_spacing', weight: 1600 }, { factor: 'energy_fit', weight: 1280 }, { factor: 'feedback', weight: 1150 }, { factor: 'taste', weight: 1100 }], relaxed: [] } };
  const fixtureNext = [
    { composer: 'Mira Sol', title: 'Kind of Somewhere', album: 'Side Streets', performers: [], movements: 1, minutes: 5, reason: { summary: 'A change of artist and texture.', factors: [], relaxed: [] } },
    { composer: 'Canopy', title: 'The Long Way Home', album: 'Open Windows', performers: [], movements: 1, minutes: 8, reason: { summary: 'A familiar favorite, not a recent repeat.', factors: [], relaxed: [] } },
  ];
  const fixtureScenes = [
    { name: 'Dinner', saved: 1700000000, groups: [{ coordinator: 'Studio@S2', members: ['Kitchen@S2', 'Dining room@S2'], source: { kind: 'dj', mood: 'dinner' }, playing: true }], volumes: { 'Studio@S2': 24, 'Kitchen@S2': 20, 'Dining room@S2': 22 }, mutes: {} },
    { name: 'Deep focus', saved: 1700000001, groups: [{ coordinator: 'Studio@S2', members: [], source: { kind: 'dj', mood: 'focus' }, playing: true }], volumes: { 'Studio@S2': 18 }, mutes: {} },
    { name: 'Slow Sunday', saved: 1700000002, groups: [{ coordinator: 'Reading room@S1', members: [], source: { kind: 'dj', mood: 'sunday-morning' }, playing: true }], volumes: { 'Reading room@S1': 15 }, mutes: {} },
  ];
  const fixtureHits = [
    { title: 'Nocturne in Blue', subtitle: 'Adrian Vale · Northlight Ensemble', kind: 'track', source_uri: 'spotify:track:demonocturne' },
    { title: 'Rooms of Memory', subtitle: 'Adrian Vale', kind: 'album', source_uri: 'spotify:album:demomemory' },
    { title: 'Kind of Somewhere', subtitle: 'Mira Sol', kind: 'track', source_uri: 'spotify:track:demosomewhere' },
    { title: 'Evening radio', subtitle: 'Household favorite', kind: 'favorite', favorite: 'FV:2/7' },
  ];
  const request = C.request();
  async function call(url, body, options) {
    if (!demo) return request(url, body, options);
    if (body !== undefined) throw new Error('Design preview never sends speaker commands.');
    if (url === '/zones') return structuredClone(fixtureZones);
    if (url === '/rooms') return fixtureZones.flatMap(zone => zone.members.map(name => ({ name, household: zone.household, zone: zone.coordinator_room, aliases: [] })));
    if (url === '/rooms/configuration') return { revision: 'preview-room-configuration',
      aliases: [{ name: 'Downstairs', rooms: ['Studio@S2', 'Kitchen@S2'] }], default_room: 'Studio@S2',
      client_defaults: { 'Preview listener': 'Reading room@S1' }, warnings: [] };
    if (url === '/policy/configuration') return { revision: 'preview-house-policy',
      defaults: { max_volume: 70, max_step: 20, fade_secs: 0 }, quiet_hours: { start: '22:00', end: '07:00', max_volume: 25 },
      rooms: [{ room: 'Reading room', max_volume: 35 }], clients: [] };
    if (url.startsWith('/sleep?zone=')) return [];
    if (url.endsWith('/state')) {
      const target = decodeURIComponent(url.slice('/zones/'.length, -'/state'.length));
      const zone = fixtureZones.find((z) => z.members.some((room) => room + '@' + z.household === target));
      const index = fixtureZones.indexOf(zone);
      return { zone, transport_state: zone.transport_state, volume: 22, group_volume: 24, mute: false,
        track: index === 0 ? { uri: 'demo:movement2', title: 'II. Glass & Rain', creator: 'Adrian Vale · Northlight Ensemble', album: 'Rooms of Memory', position_secs: 154, duration_secs: 486, queue_position: 2 }
          : index === 1 ? { uri: 'demo:terrace', title: 'After Hours', creator: 'Mira Sol', album: 'Side Streets', position_secs: 54, duration_secs: 273 } : null };
    }
    if (url.includes('/queue?') || url.includes('/queue/search?')) {
      const zone = fixtureZones.find((z) => url.includes(encodeURIComponent(C.key(z))));
      const params = new URLSearchParams(url.split('?')[1]), offset = Number(params.get('offset') || 0);
      const titles = ['I. Still Water', 'II. Glass & Rain', 'III. First Light', 'Kind of Somewhere', 'The Long Way Home'];
      const items = titles.map((title, index) => ({ position: index + 1, title,
        creator: index < 3 ? 'Adrian Vale · Northlight Ensemble' : index === 3 ? 'Mira Sol' : 'Canopy', uri: `demo:queued${index}` }));
      if (url.includes('/queue/search?')) {
        const query = (params.get('q') || '').trim(), terms = query.toLowerCase().split(/\s+/);
        const limit = Number(params.get('limit') || 50);
        const matches = items.filter((row) => row.position > offset
          && terms.every((term) => `${row.title} ${row.creator}`.toLowerCase().includes(term))).slice(0, limit);
        const end = matches.length === limit ? matches.at(-1).position : items.length;
        return { zone: zone.coordinator_room, query, total: items.length, revision: 'fictional-queue',
          offset, examined: end - offset, next_offset: end < items.length ? end : null, complete: end === items.length, items: matches };
      }
      return { zone: zone.coordinator_room, total: items.length, playing: zone === fixtureZones[0] ? 2 : null,
        revision: 'fictional-queue', items: items.slice(offset, offset + 40) };
    }
    if (url.endsWith('/play-mode')) {
      const zone = fixtureZones.find((z) => url.includes(encodeURIComponent(C.key(z))));
      return { zone: zone.coordinator_room, mode: 'NORMAL',
        queue_active: zone === fixtureZones[0], dj_active: zone === fixtureZones[0] };
    }
    if (url.endsWith('/dj')) {
      const zone = fixtureZones.find((z) => url.includes(encodeURIComponent(C.key(z))));
      const running = zone === fixtureZones[0];
      return { zone: zone.coordinator_room, running, now: running ? fixtureWork : null, next: running ? fixtureNext : [],
        steering: { source: running ? 'session' : 'program', mood: running ? 'focus' : 'calm', session_mood: running ? 'focus' : null, constraints: { energy_bias: -1 }, added: {}, expires_at: null, expires_in_secs: null } };
    }
    if (url === '/dj/preferences') return { energy: null, explicit: false,
      favor: { genres: ['jazz', 'ambient'], artists: ['Adrian Vale'], eras: [], moods: [] },
      avoid: { genres: [], artists: [], eras: [], moods: [] },
      pin: { artists: [], albums: [], tracks: [] }, ban: { artists: [], albums: [], tracks: [] } };
    if (url === '/dj/moods') return { moods: ['focus', 'dinner', 'calm', 'bright', 'sunday-morning'].map((name) => ({ name, constraints: { energy_bias: name === 'bright' ? 1 : -1 } })) };
    if (url === '/dj/configuration') {
      const builtin_moods = Object.fromEntries(['focus', 'dinner', 'calm', 'bright', 'sunday-morning']
        .map(name => [name, DjConfiguration.constraintsOf({ energy_bias: name === 'bright' ? 1 : -1 })]));
      const builtin_programs = [{ days: [...DjConfiguration.days], from: '00:00', to: '00:00', mood: 'calm' }];
      return { revision: 'd'.repeat(64), config: { moods: {}, programs: null }, builtin_moods, builtin_programs,
        moods: builtin_moods, programs: builtin_programs };
    }
    if (url === '/schedules') return [{ id: 7, when: 'weekdays 07:30', action: 'apply_scene', scene: 'Deep focus',
      summary: 'Apply scene Deep focus', creator: 'Preview household', enabled: true, next: '2030-06-17T07:30:00-04:00', last_fired: null }];
    if (url === '/scenes') return fixtureScenes;
    if (url.startsWith('/scenes/')) return fixtureScenes.find((s) => decodeURIComponent(url.split('/')[2]) === s.name);
    if (url.startsWith('/library/search')) {
      const q = new URLSearchParams(url.split('?')[1]).get('q').toLowerCase();
      return fixtureHits.filter((h) => `${h.title} ${h.subtitle}`.toLowerCase().includes(q));
    }
    if (url.endsWith('/eq')) return { room: decodeURIComponent(url.split('/')[2]).split('@')[0], bass: 0, treble: 0, loudness: true };
    if (url.startsWith('/history')) {
      const items = ['The Space Between', 'Soft Landing', 'Weightless', 'Another Morning'].map((name, i) => ({ title: name,
      artist: ['Canopy', 'Mira Sol', 'Northlight Ensemble', 'Adrian Vale'][i], room: ['Studio', 'Terrace', 'Reading room', 'Studio'][i], source_uri: `spotify:track:${String(i + 1).padStart(22, '0')}`, played_at: Math.floor(Date.now() / 1000) - (i + 1) * 420 }));
      return url.startsWith('/history/page?') ? { items, next_before: null } : items;
    }
    throw new Error('No preview fixture for this request.');
  }
  const reduced = matchMedia('(prefers-reduced-motion: reduce)');
  let active = !document.hidden, disposed = false, immersive = false, lastFocus = null, motionPaused = reduced.matches;
  let artKey = '', visualKey = '', roomKey = '', mapKey = '', sessionKey = '', sceneKey = '', reviewed = null, selectedKey = '';
  let workspace, controller, session, live, seek, playMode, roomGroups, sleepTimer, roomVolume, speakerSound, diagnostics, sceneCapture, routines, announcements, direction, djTargets, preferences, configuration, roomConfiguration, policyConfiguration, rehearsal, music, sourcePlayer, queueCopy, playlistSave, favorites, clockTimer = null;
  let discoveryShown = null;
  let reviewReading = false, searchTimer = null, historyVersion = 0, historyRunning = false, catalogsDirty = true;
  const renderer = DashboardVisualizer.create($('visualizer'), { reduced: reduced.matches });
  const audio = DashboardAudio.create({ changed(s) {
    $('microphone').textContent = s.status === 'live' ? 'Stop microphone' : s.status === 'requesting' ? 'Cancel microphone' : 'Use microphone';
    $('microphone').setAttribute('aria-pressed', String(s.status === 'live'));
    $('audio-status').textContent = s.message;
    $('visual-source').textContent = s.status === 'live' ? 'LIVE MICROPHONE · ANALYZED LOCALLY' : 'AMBIENT ART · NOT MEASURED AUDIO';
    renderer.audio(s.status === 'live' ? audio.sample : null);
  } });
  controller = C.model({ call, demo, changed: render });
  session = S.model({ call, controller, demo, changed: renderSession });
  seek = DashboardSeek.create({ call, controller });
  playMode = DashboardPlayMode.panel({ call, controller });
  roomGroups = DashboardGroups.panel({ call, controller });
  sleepTimer = DashboardSleep.panel({ call, controller });
  roomVolume = DashboardVolume.panel({ call, controller });
  speakerSound = DashboardEqualizer.panel({ call, controller });
  if (typeof DashboardDiagnostics !== 'undefined') diagnostics = DashboardDiagnostics.panel({ call, demo });
  sceneCapture = DashboardScenes.panel({ call, controller, session });
  routines = DashboardRoutines.panel({ call, controller });
  announcements = DashboardAnnouncements.panel({ call, controller });
  direction = DashboardDirection.panel({ call, controller, updated: () => session.load() });
  djTargets = DjTargetsPanel.dashboard({ call, controller, demo, completed: async groups => {
    const targets = groups.map(group => group.target);
    workspace?.invalidate(targets);
    if (active && targets.includes(controller.state.selected)) await session.load();
  } });
  preferences = DashboardPreferences.panel({ call, controller });
  if (typeof DjConfigurationPanel !== 'undefined') {
    configuration = DjConfigurationPanel.panel({ call, canEdit: () => !demo,
      saved: () => { void session.catalog(); } });
    $('open-preferences').parentElement.append(configuration.node);
  }
  if (typeof RoomConfigurationPanel !== 'undefined') {
    roomConfiguration = RoomConfigurationPanel.panel({ call,
      canEdit: () => !demo && controller.canManage(),
      canRead: () => controller.state.active && !controller.state.busy,
      blockedReason: () => demo ? 'Design preview is read-only.' : controller.state.uncertain
        ? controller.state.message : 'Wait for the current dashboard command to finish.',
      readConfiguration: (decode, options) => controller.refreshStored('roomConfiguration', decode, options),
      execute: operation => controller.mutate(operation, { stored: 'roomConfiguration' }) });
    $('open-groups').parentElement.append(roomConfiguration.node);
  }
  if (typeof PolicyConfigurationPanel !== 'undefined') {
    policyConfiguration = PolicyConfigurationPanel.panel({ call,
      canEdit: () => !demo && controller.canManage(),
      canRead: () => controller.state.active && !controller.state.busy,
      blockedReason: () => demo ? 'Design preview is read-only.' : controller.state.uncertain
        ? controller.state.message : 'Wait for the current dashboard command to finish.',
      readConfiguration: (decode, options) => controller.refreshStored('policyConfiguration', decode, options),
      execute: operation => controller.mutate(operation, { stored: 'policyConfiguration' }) });
    $('open-groups').parentElement.append(policyConfiguration.node);
  }
  rehearsal = DashboardRehearsal.panel({ call, controller, demo, onedit: draft => direction.importRehearsal(draft) });
  sourcePlayer = DashboardSource.panel({ call, controller, completed: async ({ target, targets = [target] }) => {
    workspace?.invalidate(targets);
    if (active && targets.includes(controller.state.selected)) await session.load();
  } });
  let listeningHistory;
  if (typeof ListeningHistoryRemote !== 'undefined') {
    listeningHistory = ListeningHistoryRemote.dashboard({ call, source: SourcePlayerRemote.source,
      replay: demo ? null : payload => active && !immersive && sourcePlayer.offer(payload),
    });
    $('history').after(listeningHistory.node);
  }
  if (typeof QueueCopyPanel !== 'undefined') {
    queueCopy = QueueCopyPanel.dashboard({ call, controller, canOpen: () => !demo && active && !immersive,
      completed: async targets => {
        workspace?.invalidate(targets);
        if (active && targets.includes(controller.state.selected)) await session.load();
      } });
    $('speaker-queue-panel').append(queueCopy.node);
  }
  favorites = FavoritesPanel.dashboard({ call, controller, demo, completed: result => {
    const change = { household: result.group.household, favorites: true, playlists: false };
    sourcePlayer?.catalogChanged(change); session.catalogChanged(change);
    favorites?.catalogChanged(change);
  } });
  workspace = DashboardWorkspace.create({ call, controller, session, el, icon, openSearch,
    native: (...args) => native(...args), immerse, offerScene: selection => {
      if (sceneCapture.state.open || sceneCapture.state.loading || sceneCapture.state.writing) return false;
      void sceneCapture.openSelection(selection);
      return sceneCapture.state.open;
    } });
  music = DashboardMusic.panel({ call, demo, browse: () => workspace.browseLibrary() });
  playlistSave = DashboardPlaylistSavePanel.panel({ call, controller, demo,
    saved: async ({ target }) => {
      sourcePlayer.observe();
      if (active && !immersive && sourcePlayer.state.open && sourcePlayer.state.target === target
          && sourcePlayer.state.sourceType === 'playlist') await sourcePlayer.loadPlaylists();
    },
    browse: async receipt => {
      if (!active || immersive || controller.state.selected !== receipt.target || !controller.canControl()) {
        return 'Select ' + receipt.target + ' and refresh its state before browsing the saved playlist.';
      }
      const draft = sourcePlayer.state;
      if (draft.writing || draft.loading || draft.pending || draft.input.trim() || draft.title.trim() || draft.playlist) {
        return 'Finish or clear the existing Link or Sonos playlist draft before opening this saved playlist.';
      }
      if (!sourcePlayer.open() || !sourcePlayer.edit('sourceType', 'playlist')) return false;
      if (await sourcePlayer.loadPlaylists()) {
        if (sourcePlayer.state.target === receipt.target && sourcePlayer.state.playlists.some(item => item.id === receipt.playlist.id)) {
          sourcePlayer.edit('playlist', receipt.playlist.id);
        }
      }
      return true;
    } });
  const resize = () => { const box = $('stage').getBoundingClientRect(); renderer.resize(box.width, box.height, devicePixelRatio || 1); };
  const observer = typeof ResizeObserver !== 'undefined' ? new ResizeObserver(resize) : null;
  observer?.observe($('stage')); window.addEventListener('resize', resize);
  function theme(value) {
    document.documentElement.dataset.theme = value;
    $('theme').setAttribute('aria-label', `Switch to ${value === 'dark' ? 'light' : 'dark'} appearance`);
    $('theme').querySelector('use').setAttribute('href', value === 'dark' ? '#i-sun' : '#i-moon');
    setting('theme', value);
  }
  theme(setting('theme') === 'light' ? 'light' : 'dark');
  $('theme').addEventListener('click', () => theme(document.documentElement.dataset.theme === 'dark' ? 'light' : 'dark'));
  function chooseMode(value) {
    if (!DashboardVisualizer.MODES.includes(value)) return;
    renderer.mode(value); setting('mode', value);
    for (const b of document.querySelectorAll('[data-mode]')) b.setAttribute('aria-pressed', String(b.dataset.mode === value));
  }
  for (const b of document.querySelectorAll('[data-mode]')) b.addEventListener('click', () => chooseMode(b.dataset.mode));
  chooseMode(setting('mode') || 'aurora');
  for (const id of ['art', 'dock-art']) {
    $(id).addEventListener('load', () => { if ($(id).getAttribute('src') === artKey) $(id).hidden = false; });
    $(id).addEventListener('error', () => { $(id).hidden = true; });
  }
  function motion() {
    renderer.pause(motionPaused); $('motion').textContent = !renderer.supported ? 'Canvas unavailable' : motionPaused ? 'Resume motion' : 'Pause motion';
    $('motion').setAttribute('aria-pressed', String(motionPaused)); $('motion').disabled = !renderer.supported;
  }
  $('motion').addEventListener('click', () => { motionPaused = !motionPaused; motion(); });
  reduced.addEventListener('change', () => { motionPaused = reduced.matches; motion(); });
  $('microphone').addEventListener('click', () => ['live', 'requesting'].includes(audio.state.status) ? audio.stop() : void audio.start());
  function immerse(value) {
    if (value === immersive) return;
    immersive = value; if (value) lastFocus = document.activeElement;
    $('stage').classList.toggle('immersive', value); document.body.classList.toggle('is-immersive', value); $('exit-immerse').hidden = !value;
    for (const n of document.querySelectorAll('.sidebar,.topbar,.greeting,.demo-banner,#summary,#error,#room-section,.intelligence-column,.lower-grid,.recent-section,.page-footer,.player-dock,.outcome,.mobile-nav')) n.inert = value;
    workspace?.immerse(value); renderer.immersive(value); resize();
    if (value) { listeningHistory?.suspend(); seek?.suspend(); playMode?.suspend(); roomGroups?.suspend(); sleepTimer?.suspend(); roomVolume?.suspend(); speakerSound?.suspend(); diagnostics?.suspend(); sceneCapture?.suspend(); routines?.suspend(); announcements?.suspend(); direction?.suspend(); djTargets?.suspend(); preferences?.suspend(); configuration?.suspend(); roomConfiguration?.suspend(); policyConfiguration?.suspend(); rehearsal?.suspend(); music?.suspend(); sourcePlayer?.suspend(); queueCopy?.suspend(); playlistSave?.suspend(); favorites?.suspend(); }
    else if (active) { seek?.resume(); playMode?.resume(); roomGroups?.resume(); sleepTimer?.resume(); roomVolume?.resume(); speakerSound?.resume(); diagnostics?.resume(); sceneCapture?.resume(); routines?.resume(); announcements?.resume(); direction?.resume(); djTargets?.resume(); preferences?.resume(); configuration?.resume(); roomConfiguration?.resume(); policyConfiguration?.resume(); rehearsal?.resume(); music?.resume(); sourcePlayer?.resume(); queueCopy?.resume(); playlistSave?.resume(); favorites?.resume(); }
    if (value) {
      $('exit-immerse').focus();
      try { Promise.resolve($('stage').requestFullscreen?.()).catch(() => {}); } catch (_) { /* Full-window view remains. */ }
    } else {
      if (document.fullscreenElement) document.exitFullscreen?.().catch(() => {});
      lastFocus?.focus();
    }
  }
  $('immerse').addEventListener('click', () => immerse(true)); $('nav-immerse').addEventListener('click', () => immerse(true));
  $('exit-immerse').addEventListener('click', () => immerse(false));
  document.addEventListener('fullscreenchange', () => { if (immersive && !document.fullscreenElement) immerse(false); });
  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape' && immersive) { e.preventDefault(); immerse(false); }
    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k' && !immersive && !document.querySelector('dialog[open]')) { e.preventDefault(); openSearch(); }
    if (immersive && e.key === 'Tab') {
      const nodes = [...$('stage').querySelectorAll('button:not(:disabled), summary')].filter((n) => !n.hidden && n.getClientRects().length);
      if (e.shiftKey && document.activeElement === nodes[0]) { e.preventDefault(); nodes.at(-1)?.focus(); }
      else if (!e.shiftKey && document.activeElement === nodes.at(-1)) { e.preventDefault(); nodes[0]?.focus(); }
    }
  });
  for (const b of document.querySelectorAll('[data-house-view]')) b.addEventListener('click', () => {
    $('rooms').hidden = b.dataset.houseView !== 'rooms'; $('topology').hidden = b.dataset.houseView !== 'map';
    for (const n of document.querySelectorAll('[data-house-view]')) n.setAttribute('aria-pressed', String(n === b));
  });
  function controls() {
    const item = controller.selected(), can = controller.canControl(), playing = item?.state?.transport_state === 'playing';
    $('find-speakers').disabled = !controller.canDiscover();
    const toggle = playing ? 'pause' : 'resume';
    for (const id of ['play', 'previous', 'next']) $(id).disabled = !can || !C.transportAvailable(item?.state, id === 'play' ? toggle : id);
    $('play-icon').firstElementChild.setAttribute('href', playing ? '#i-pause' : '#i-play');
    $('play').setAttribute('aria-label', `${playing ? 'Pause' : 'Resume'} ${item?.zone.members.join(' + ') || 'selected group'}`);
    const volume = item?.zone.members.length === 1 ? item?.state?.volume : item?.state?.group_volume;
    $('group-volume').textContent = Number.isInteger(volume) ? volume : '—';
    $('volume-down').disabled = $('volume-up').disabled = !can || !Number.isInteger(volume);
    for (const b of document.querySelectorAll('[data-command]')) {
      b.disabled = !can || !C.transportAvailable(item?.state, b.dataset.command === 'toggle' ? toggle : b.dataset.command);
      if (b.dataset.command === 'toggle') { b.querySelector('use').setAttribute('href', playing ? '#i-pause' : '#i-play'); b.setAttribute('aria-label', $('play').getAttribute('aria-label')); const label = b.querySelector('[data-transport-label]'); if (label) label.textContent = playing ? 'Pause' : 'Play'; }
    }
    const d = session?.state, sessionReady = d?.dj && d.target === controller.state.selected && !d.loading && !reviewReading && active && (demo || can);
    for (const id of ['like', 'dislike', 'skip-work']) $(id).disabled = !sessionReady || !d.dj.running || !d.dj.now;
    $('dj-start-stop').disabled = !sessionReady; $('dj-clear').disabled = !sessionReady || !d.dj.running;
    for (const b of document.querySelectorAll('.mood-chip')) b.disabled = !sessionReady;
    for (const b of document.querySelectorAll('.scene-card')) b.disabled = reviewReading || !active || (!demo && !can);
    seek?.observe(); playMode?.observe(); roomGroups?.observe(); sleepTimer?.observe(); roomVolume?.observe(); speakerSound?.observe(); diagnostics?.observe(); sceneCapture?.observe(); routines?.observe(); announcements?.observe(); direction?.observe(); djTargets?.observe(); preferences?.observe(); roomConfiguration?.observe(); policyConfiguration?.observe(); rehearsal?.observe(); sourcePlayer?.observe(); playlistSave?.observe(); favorites?.observe();
  }
  function render(state) {
    if (disposed) return;
    $('connection').textContent = demo ? 'Read-only design preview' : !state.active ? 'Suspended while hidden' : state.error ? 'Some state is unavailable' : state.connected ? 'Live from your daemon' : state.initialized ? 'Snapshot · reconnecting' : 'Connecting to your daemon';
    $('connection').dataset.connected = String(state.connected && !state.error && !demo);
    $('refresh').disabled = state.busy || state.loading;
    $('error').hidden = !state.error; $('error').textContent = state.error;
    $('outcome').textContent = state.message; $('outcome').hidden = !state.message; $('stage-outcome').textContent = state.message;
    const count = state.items.reduce((n, i) => n + i.zone.members.length, 0), playing = state.items.filter(C.clockRunning).length;
    $('nav-count').textContent = state.initialized ? count : '—';
    const facts = [[count, 'rooms discovered', 'house'], [playing, 'groups playing', 'wave'], [new Set(state.items.map((i) => i.zone.household)).size, 'households', 'speaker']];
    $('summary').replaceChildren(...facts.map(([n, label, symbol]) => { const row = el('span'); row.append(icon(symbol), el('strong', '', state.initialized ? n : '—'), label); return row; }));
    const item = controller.selected(), track = item?.state?.track;
    const selected = state.selected;
    const notice = item?.fresh ? C.playbackNotice(item.state) : '';
    $('playback-notice').hidden = !notice;
    $('playback-notice').textContent = notice ? `${item.zone.members.join(' + ')} · ${item.zone.household}: ${notice}` : '';
    $('scope').textContent = item ? `${item.zone.members.join(' + ')} · ${item.zone.household}` : 'Choose a room';
    $('scope').title = $('scope').textContent;
    $('stage-status').textContent = demo ? 'PREVIEW SESSION' : !item?.fresh ? 'WAITING FOR FRESH STATE' : C.playbackLabel(item.state).toUpperCase();
    $('target').textContent = item ? `${item.zone.coordinator_room}${item.zone.members.length > 1 ? ` + ${item.zone.members.length - 1}` : ''} · ${item.zone.household}` : 'Pick a group to begin';
    $('dock-title').textContent = track?.title || (item?.state?.track_error || ['playing', 'paused'].includes(item?.state?.transport_state) ? 'Track details unavailable' : 'Your next listen is waiting'); $('dock-target').textContent = item ? `${item.zone.members.join(' + ')} · ${item.zone.household}${item.fresh && item.state.transport_status === 'ERROR_OCCURRED' ? ' · Playback error' : ''}` : 'Choose a listening group';
    $('dock-title').title = $('dock-title').textContent; $('dock-target').title = $('dock-target').textContent;
    const art = !demo && track ? `/art?${new URLSearchParams({ zone: selected, v: C.hash(`${track.uri}|${track.title}`).toString(36) })}` : '';
    if (art !== artKey) { artKey = art; for (const id of ['art', 'dock-art']) { $(id).hidden = true; if (art) $(id).src = art; else $(id).removeAttribute('src'); } }
    const visual = `${selected}|${track?.uri}|${C.clockRunning(item)}`;
    if (visual !== visualKey) { visualKey = visual; renderer.track(C.hash(track?.uri || selected), C.clockRunning(item)); }
    renderRooms(state); renderMap(state); renderHero(); timing(); controls(); workspace?.observe(state);
    if (selected !== selectedKey) { selectedKey = selected; sessionKey = ''; queueMicrotask(() => { if (!disposed && active) void session.load(); }); }
  }
  function renderHero() {
    const item = controller.selected(), track = item?.state?.track;
    const d = session?.state, current = d?.target === controller.state.selected ? d.dj?.now : null;
    // A delayed DJ response must not relabel another controller's source.
    const whole = current && current.movements > 1 && typeof current.movement_title === 'string'
      && current.movement_title === track?.title;
    const failed = item?.fresh && item.state?.transport_status === 'ERROR_OCCURRED';
    const withoutDetails = !track && (item?.state?.track_error || ['playing', 'paused'].includes(item?.state?.transport_state));
    const reportedState = { playing: 'Music is playing.', paused: 'Playback is paused.', stopped: 'Playback is stopped.',
      transitioning: 'Playback is changing.' }[item?.state?.transport_state] || 'Track details are unavailable.';
    $('hero-kicker').textContent = whole ? `A WHOLE WORK · ${current.minutes ? `${current.minutes} MINUTES` : 'IN SEQUENCE'}` : track || withoutDetails ? 'ON YOUR SPEAKERS' : 'YOUR NEXT GREAT LISTEN';
    $('track-title').textContent = whole ? current.title : track?.title || (failed ? 'Playback needs attention.' : withoutDetails ? reportedState : controller.state.initialized ? 'A little room for music.' : 'Let the music find you.');
    $('track-title').title = $('track-title').textContent;
    $('track-by').textContent = whole ? current.composer : track?.creator || (failed ? 'The speaker reported a playback error.' : withoutDetails ? 'Track details are unavailable.' : 'Your taste. Your next discovery.');
    $('track-album').textContent = whole ? current.performers?.join(' · ') || current.album || 'The complete recording' : track?.album || (failed ? 'Choose music or check the DJ session below.' : withoutDetails ? 'Play and pause follow the speaker’s reported state.' : 'Pick from your collection to begin');
    $('whole-work').hidden = !whole;
    if (whole) {
      $('work-detail').textContent = current.movement_title || track?.title || 'Movement title not reported';
      $('work-count').textContent = `${current.movement || '—'} / ${current.movements}`;
      const pieces = Math.min(current.movements, 32);
      $('movements').replaceChildren(...Array.from({ length: pieces }, (_, i) => el('span', `movement${i + 1 < current.movement ? ' done' : i + 1 === current.movement ? ' current' : ''}`)));
      $('movements').setAttribute('aria-label', `Movement ${current.movement || 'unknown'} of ${current.movements}. Every movement plays in order.`);
    }
  }
  function renderRooms(state) {
    const scan = state.discovery, report = scan.report;
    let status = scan.error;
    if (scan.pending) status = 'Looking for speakers on the daemon’s network…';
    else if (report) {
      status = report.players.length ? `Found ${report.players.length} Sonos device${report.players.length === 1 ? '' : 's'}.`
        : 'No speakers answered. Check that the speakers and daemon are on the same network.';
      if (report.issues.length) status += ' See discovery details for the devices or discovery methods that failed.';
    }
    if ($('discovery-status').textContent !== status) $('discovery-status').textContent = status;
    const details = $('discovery-details');
    if (report !== discoveryShown) {
      discoveryShown = report;
      const lines = report ? [...report.players, ...report.issues] : [];
      const list = $('discovery-devices'); list.replaceChildren();
      for (const line of lines) list.append(el('li', '', line));
      details.hidden = !lines.length; details.open = !!report?.issues.length;
    }
    const key = JSON.stringify([state.initialized, state.error, state.selected, state.busy, state.items.map((i) => [i.zone, i.fresh, i.state?.transport_state, i.state?.transport_status, i.state?.track_error, i.state?.track?.title])]);
    if (key === roomKey) return; roomKey = key;
    const focus = document.activeElement?.dataset?.room;
    $('rooms').replaceChildren();
    for (const item of state.items) {
      const z = item.zone, b = el('button', 'room-card'); b.type = 'button'; b.dataset.room = C.key(z); b.disabled = state.busy;
      b.setAttribute('aria-pressed', String(C.key(z) === state.selected)); b.setAttribute('aria-label', `Select ${z.members.join(' + ')} in ${z.household}`);
      const top = el('div', 'room-top'), symbol = el('span', 'room-icon'); symbol.append(icon('speaker'));
      top.append(symbol, el('span', `room-state${item.fresh ? '' : ' stale'}`, item.fresh ? C.playbackLabel(item.state) : 'stale'));
      b.append(top, el('strong', '', z.coordinator_room), el('p', '', item.state?.track?.title || (item.state?.track_error || ['playing', 'paused'].includes(item.state?.transport_state) ? 'Track details unavailable' : 'Nothing playing')),
        el('p', 'room-meta', `${z.household} · ${z.members.length === 1 ? 'Independent room' : `${z.members.length} linked rooms`}${z.degraded.length ? ' · Bonded player missing' : ''}`));
      b.addEventListener('click', () => { session.cancel(); controller.select(C.key(z)); }); $('rooms').append(b);
    }
    if (!state.items.length) $('rooms').append(el('p', 'empty', state.initialized ? 'No rooms yet. Use Find speakers to search the network.' : state.error ? 'The room list is unavailable.' : 'Reading your rooms…'));
    if (focus) [...$('rooms').querySelectorAll('[data-room]')].find((b) => b.dataset.room === focus)?.focus({ preventScroll: true });
  }
  function renderMap(state) {
    const key = JSON.stringify([state.busy, state.selected, state.items.map((i) => [i.zone, i.fresh])]);
    if (key === mapKey) return; mapKey = key;
    $('topology').replaceChildren();
    for (const item of state.items) {
      const row = el('div', 'map-row'), group = el('div', 'map-group');
      for (const name of item.zone.members) {
        const n = el('span', `map-node${name === item.zone.coordinator_room ? ' leader' : ''}${!item.fresh ? ' stale' : ''}`);
        n.append(icon('speaker'), name); group.append(n);
      }
      const select = el('button', 'map-select', 'Listen here →'); select.disabled = state.busy;
      select.addEventListener('click', () => { session.cancel(); controller.select(C.key(item.zone)); }); group.append(select);
      row.append(el('span', 'home-label', item.zone.household), group); $('topology').append(row);
    }
    $('topology').append(el('p', 'section-note', state.items.length ? 'Highlighted nodes coordinate each group. Dashed outlines mean stale observations. S1 and S2 remain separate households.' : 'The map will appear after speaker discovery.'));
  }
  function renderSession(state) {
    if (disposed) return;
    const key = JSON.stringify([state.target, state.dj, state.error]);
    if (key !== sessionKey) {
      sessionKey = key;
      const d = state.dj;
      $('dj-insight').replaceChildren(); $('factor-list').replaceChildren(); $('relaxed').replaceChildren(); $('next-works').replaceChildren();
      $('dj-badge').textContent = !d ? 'STATE UNKNOWN' : d.running ? 'SESSION ACTIVE' : 'READY WHEN YOU ARE';
      $('dj-start-stop').textContent = d?.running ? 'Stop DJ' : 'Start DJ';
      if (d?.now) {
        $('dj-insight').append(el('span', 'insight-work', `${d.now.composer} · ${d.now.title}`), el('p', 'insight-quote', d.now.reason.summary));
        for (const f of (d.now.reason.factors || []).slice(0, 6)) {
          const row = el('div', 'factor'); row.dataset.direction = f.weight > 1000 ? 'up' : f.weight < 1000 ? 'down' : 'neutral';
          const label = el('div', 'factor-label'); label.append(el('span', '', title(f.factor)), el('strong', '', `×${(f.weight / 1000).toFixed(2).replace(/0$/, '')}`));
          const bar = el('div', 'factor-track'), p = el('progress'); p.max = 2000; p.value = Math.max(0, Math.min(2000, f.weight));
          p.setAttribute('aria-label', `${title(f.factor)} multiplier ${f.weight / 1000}, neutral is one. Visual scale capped at two.`); bar.append(p); row.append(label, bar); $('factor-list').append(row);
        }
        if (d.now.reason.relaxed?.length) $('relaxed').append(el('p', '', `Relaxed filters: ${d.now.reason.relaxed.join(', ')}. The pool was too small with all filters applied.`));
      } else $('dj-insight').append(el('p', 'insight-quote', state.error || (d?.running ? 'The DJ is keeping the queue fed. No current work is reported yet.' : 'A varied set from your own taste, with complete works and a reason behind every pick. Start the DJ or choose a mood below.')));
      if (d?.problem) $('dj-insight').append(el('p', 'small-note', d.problem));
      (d?.next || []).forEach((w, i) => {
        const row = el('article', 'next-work'), art = el('span', 'work-art'); art.dataset.color = C.hash(w.title) % 4; art.setAttribute('aria-hidden', 'true');
        const copy = el('div', 'next-copy'); copy.append(el('strong', '', w.title), el('span', '', `${w.composer} · ${w.movements > 1 ? `${w.movements} movements, one work` : 'One song'}`));
        row.append(el('span', 'work-number', `0${i + 1}`), art, copy, el('span', 'work-duration', w.minutes ? `${w.minutes} min` : '—')); $('next-works').append(row);
      });
      if (!d?.next?.length) $('next-works').append(el('p', 'empty', d?.running ? 'The next picks have not been reported yet.' : 'Start the DJ to see its next selections. This is the DJ’s plan, not a fabricated queue.'));
      const steering = d?.steering;
      $('steering-detail').textContent = steering ? `${steering.source === 'session' ? 'Your session' : steering.source === 'program' ? 'Time-of-day program' : 'No active steering'}${steering.mood ? ` · ${title(steering.mood)}` : ''}${steering.expires_at ? ` · until ${new Date(steering.expires_at * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })}` : ''}. Mood changes shape the next pick, not the work playing.` : 'Read the session to see its current steering.';
      renderHero();
    }
    const catalogs = JSON.stringify([state.moods, state.scenes, state.dj?.steering?.mood]);
    if (catalogs !== sceneKey) {
      sceneKey = catalogs; $('moods').replaceChildren(); $('scenes').replaceChildren();
      for (const mood of state.moods) {
        const b = el('button', 'mood-chip', title(mood.name)); b.dataset.mood = mood.name;
        b.setAttribute('aria-pressed', String(mood.name === state.dj?.steering?.mood));
        b.addEventListener('click', () => { const seconds = $('mood-duration').value; review(state.dj?.running ? 'steer' : 'start', { mood: mood.name, for_secs: seconds ? Number(seconds) : null }); });
        $('moods').append(b);
      }
      if (!state.moods.length) $('moods').append(el('p', 'small-note', 'No mood catalog available. Refresh to read your presets.'));
      for (const s of state.scenes) {
        const b = el('button', 'scene-card'); b.dataset.scene = s.name;
        const g = el('span', 'scene-glyph'); g.append(icon(s.groups.some((g) => g.source.kind === 'dj') ? 'spark' : 'scene'));
        const rooms = new Set([...s.groups.flatMap((g) => [g.coordinator, ...g.members]), ...Object.keys(s.volumes), ...Object.keys(s.mutes)]);
        b.append(g, el('strong', '', s.name), el('span', '', `${rooms.size} named rooms · Review scene`));
        b.addEventListener('click', async () => {
          if (reviewReading) return;
          reviewReading = true; controls();
          try {
            const r = await session.reviewScene(s.name, Number($('scene-fade').value));
            if (!r && active) { $('outcome').hidden = false; $('outcome').textContent = session.state.error || 'The house changed during review. Refresh and choose the scene again.'; }
          } finally { reviewReading = false; controls(); }
        }); $('scenes').append(b);
      }
      if (!state.scenes.length) $('scenes').append(el('p', 'empty', 'Use Save current house to keep this listening setup and its queues for another time.'));
    }
    $('catalog-error').textContent = state.catalogError;
    $('scene-result').replaceChildren();
    if (state.result?.kind === 'scene') {
      const r = state.result; $('scene-result').append(el('p', '', r.complete ? 'All reported scene steps completed.' : 'Some scene steps did not complete.'));
      for (const f of r.failed) $('scene-result').append(el('p', '', `Failed: ${Object.entries(f).map(([k, v]) => `${k}: ${typeof v === 'string' ? v : JSON.stringify(v)}`).join(' · ')}`));
      for (const f of r.skipped) $('scene-result').append(el('p', '', `Skipped: ${f}`));
    }
    renderSearch(); renderReview(state.pending); controls();
  }
  async function review(kind, args) {
    if (reviewReading || !active || (!demo && !controller.canControl())) return null;
    const target = controller.state.selected;
    reviewReading = true; controls();
    try {
      // A quiet live connection does not poll the DJ. Read it on demand before
      // constructing a review, rather than letting its age disable controls.
      if (kind !== 'play' && !await session.load()) return null;
      if (!active || target !== controller.state.selected) return null;
      const r = session.review(kind, args);
      if (!r) { $('outcome').hidden = false; $('outcome').textContent = 'Read a fresh group and DJ session before choosing this action. Use Refresh.'; }
      return r;
    } finally { reviewReading = false; controls(); }
  }
  function renderReview(r) {
    const dialog = $('review-dialog');
    if (!r) { reviewed = null; if (dialog.open) dialog.close(); return; }
    if (r === reviewed) return; reviewed = r;
    $('review-title').textContent = r.title; $('review-target').textContent = `${r.label} · ${r.target}`;
    $('review-description').textContent = r.detail; $('review-details').replaceChildren();
    if (r.targetGroups) {
      const groups = el('ul', 'review-target-groups');
      for (const group of r.targetGroups) groups.append(el('li', '', group));
      $('review-details').append(groups);
    }
    if (r.trackSelection) {
      const list = el('ol', 'review-track-selection');
      for (const entry of r.trackSelection) list.append(el('li', '', entry));
      $('review-details').append(list);
    }
    if (r.work) {
      const row = el('div', 'review-spec'); row.append(el('h3', '', r.work.title), el('p', '', `${r.work.composer} · ${r.work.movements} movement${r.work.movements === 1 ? '' : 's'}`)); $('review-details').append(row);
    }
    if (r.mood) {
      $('review-details').append(el('p', 'review-duration', `Mood: ${title(r.mood.name)} · ${r.body.for_secs ? `${r.body.for_secs / 60} minutes` : 'until cleared'}`));
      const row = el('details', 'review-spec'); row.append(el('summary', '', 'Exact mood constraints'), el('pre', '', JSON.stringify(r.mood.constraints, null, 2))); $('review-details').append(row);
    }
    if (r.scene) {
      $('review-details').append(el('p', 'review-duration', r.body.fade_secs
        ? `Requested volume fade: ${r.body.fade_secs} seconds (subject to house policy).` : 'Volume transition: immediate.'));
      for (const g of r.scene.groups) {
        const row = el('div', 'review-spec'); row.append(el('h3', '', [g.coordinator, ...g.members].join(' + ')),
          el('p', '', `Source: ${S.sceneSource(g.source)}`),
          el('p', '', g.source.kind === 'tv_input' ? 'Playback follows the television' : g.playing == null ? 'Keep playback state' : g.playing ? 'Playing' : 'Paused or stopped')); $('review-details').append(row);
      }
      const levels = el('div', 'review-spec'); levels.append(el('h3', '', 'Requested room levels (policy can clamp)'));
      for (const [name, value] of Object.entries(r.scene.volumes)) levels.append(el('p', '', `${name}: ${value}`));
      for (const [name, value] of Object.entries(r.scene.mutes)) levels.append(el('p', '', `${name}: ${value ? 'muted' : 'unmuted'}`));
      if (!Object.keys(r.scene.volumes).length && !Object.keys(r.scene.mutes).length) levels.append(el('p', '', 'No levels or mutes changed by this scene.'));
      $('review-details').append(levels);
    }
    const cancel = el('button', 'outline-button', 'Keep things as they are'); cancel.addEventListener('click', () => session.cancel());
    const confirm = el('button', 'primary-button', demo ? 'Preview only — no changes' : 'Confirm action'); confirm.id = 'confirm-action'; confirm.disabled = demo;
    confirm.addEventListener('click', () => { void session.confirm(r); });
    $('review-buttons').replaceChildren(cancel, confirm);
    if (!dialog.open) dialog.showModal();
  }
  $('close-review').addEventListener('click', () => session.cancel());
  $('review-dialog').addEventListener('cancel', (e) => { e.preventDefault(); session.cancel(); });
  for (const [id, kind] of [['like', 'like'], ['dislike', 'dislike'], ['skip-work', 'skip'], ['dj-clear', 'clear']]) $(id).addEventListener('click', () => review(kind));
  $('dj-start-stop').addEventListener('click', () => review(session.state.dj?.running ? 'stop' : 'start'));
  function openSearch() {
    if (!$('search-dialog').open) $('search-dialog').showModal();
    $('search-input').focus(); renderSearch();
  }
  for (const id of ['open-library', 'open-library-nav']) $(id).addEventListener('click', openSearch);
  $('close-search').addEventListener('click', () => $('search-dialog').close());
  const searchCollection = () => session.search($('search-input').value, $('search-favorites').checked);
  $('search-favorites').addEventListener('change', () => { clearTimeout(searchTimer); void searchCollection(); });
  $('search-form').addEventListener('submit', (e) => { e.preventDefault(); clearTimeout(searchTimer); void searchCollection(); });
  $('search-input').addEventListener('input', () => { clearTimeout(searchTimer); searchTimer = setTimeout(() => { searchTimer = null; if (active && $('search-dialog').open) void searchCollection(); }, 300); });
  function renderSearch() {
    if (!$('search-dialog').open) return;
    const s = session.state, available = !!controller.selected()?.fresh, favorites = $('search-favorites');
    favorites.disabled = !available;
    const zone = s.query && s.searchZone != null ? s.searchZone : (available && favorites.checked ? controller.state.selected : '');
    $('search-scope').textContent = zone ? `Cached music and favorites for ${zone}.`
      : available ? 'Searching cached music.' : 'Search cached music now. Select an available group to play it.';
    $('search-results').replaceChildren();
    if (s.searching) $('search-results').append(el('p', 'empty', 'Searching your collection…'));
    else if (s.searchError) $('search-results').append(el('p', 'empty', s.searchError));
    else if (!s.hits.length) $('search-results').append(el('p', 'empty', s.query ? 'No matches. Try an artist, title or a few different words.' : 'Your tracks, albums, playlists and household favorites, in one place.'));
    for (const h of s.hits) {
      const b = el('button', 'search-result'); b.disabled = !h.playable || !available || (!demo && !controller.canControl());
      const copy = el('div'); copy.append(el('strong', '', h.title), el('small', '', h.subtitle)); b.append(icon('library'), copy, el('span', 'hit-kind', h.kind), icon('arrow'));
      b.addEventListener('click', () => { if (!controller.selected()?.fresh || (!demo && !controller.canControl())) return; $('search-dialog').close(); review('play', { hit: h }); }); $('search-results').append(b);
    }
  }
  async function history() {
    if (!active || historyRunning) return;
    historyRunning = true; $('history-refresh').disabled = true; const v = ++historyVersion;
    try {
      const rows = await call('/history?limit=4'); if (!active || v !== historyVersion) return;
      if (!Array.isArray(rows) || rows.length > 4 || rows.some((r) => !r || typeof r.source_uri !== 'string' || !Number.isSafeInteger(r.played_at) || Math.abs(r.played_at) > 8640000000000)) throw new Error('Listening history is unreadable.');
      $('history').replaceChildren();
      for (const r of rows) {
        const row = el('article', 'history-item'), art = el('div', 'history-art'), copy = el('div', 'history-copy');
        art.dataset.color = C.hash(r.source_uri) % 4; art.setAttribute('aria-hidden', 'true');
        const date = new Date(r.played_at * 1000), stamp = el('time', '', date.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })); stamp.dateTime = date.toISOString(); stamp.title = date.toLocaleString();
        copy.append(el('strong', '', r.title || r.source_uri), el('p', '', r.artist || 'Sonos playback'), stamp); row.append(art, copy); $('history').append(row);
      }
      if (!rows.length) $('history').append(el('p', 'empty', 'No recorded plays yet. Your next chapter starts here.'));
    } catch (e) { if (active && v === historyVersion) $('history').replaceChildren(el('p', 'empty', C.problem(e))); }
    finally { historyRunning = false; $('history-refresh').disabled = false; }
  }
  function timing() {
    const item = controller.selected(), at = C.elapsed(item, performance.now()), duration = item?.state?.track?.duration_secs;
    $('elapsed').textContent = `${C.clockRunning(item) && at !== null ? '≈' : ''}${C.clock(at)}`;
    $('duration').textContent = C.clock(duration);
  }
  let selectedBeforeRead = null;
  live = DashboardLive.create({
    demo,
    connect: () => typeof RemoteEventFeed !== 'undefined' ? RemoteEventFeed.open('/events')
      : typeof EventSource !== 'undefined' ? new EventSource('/events') : null,
    reload(user, scope) {
      selectedBeforeRead = controller.selected();
      return controller.refresh(user, scope);
    },
    eventTargets: room => controller.eventTargets(room),
    failedTargets: () => controller.state.topologyFresh ? controller.state.failedTargets : null,
    reconciled: () => controller.state.topologyFresh,
    blocked: () => controller.state.busy || controller.state.loading,
    retryAfter: () => controller.state.retryAfter,
    connection: (value) => controller.connection(value),
    content(kind, change) {
      if (kind === 'queue') session.queueChanged(change?.room);
      else { sourcePlayer?.catalogChanged(change); session.catalogChanged(change); playlistSave?.control.catalogChanged(change); favorites?.catalogChanged(change); }
    },
    invalidate(hard, targets = null) {
      controller.invalidate(targets); workspace?.invalidate(targets);
      if (hard) {
        ++historyVersion; catalogsDirty = true;
        if (typeof sourcePlayer !== 'undefined') sourcePlayer?.catalogChanged(null);
        session.catalogChanged(null); playlistSave?.control.catalogChanged(null); favorites?.catalogChanged(null);
        session.suspend();
        if (active) session.resume();
        request.cancelReads();
      }
    },
    observed(scope) {
      const item = controller.selected();
      if (item?.fresh && item !== selectedBeforeRead
          && (!scope?.targets || scope.targets.includes(controller.state.selected))
          && !session.state.loading && !session.state.pending) void session.load();
      if (catalogsDirty) { catalogsDirty = false; void session.catalog(); void history(); }
    },
  });
  function kick(user = false) { if (user) catalogsDirty = true; live.refresh(user); }
  function suspend() {
    active = false; ++historyVersion; listeningHistory?.suspend();
    clearTimeout(clockTimer); clockTimer = null; clearTimeout(searchTimer); searchTimer = null;
    live.suspend(); request.cancelReads();
    audio.stop('Microphone stopped while hidden. Enable it again explicitly to resume.');
    seek?.suspend(); playMode?.suspend(); roomGroups?.suspend(); sleepTimer?.suspend(); roomVolume?.suspend(); speakerSound?.suspend(); diagnostics?.suspend(); sceneCapture?.suspend(); routines?.suspend(); announcements?.suspend(); direction?.suspend(); djTargets?.suspend(); preferences?.suspend(); configuration?.suspend(); roomConfiguration?.suspend(); policyConfiguration?.suspend(); rehearsal?.suspend(); music?.suspend(); sourcePlayer?.suspend(); queueCopy?.suspend(); playlistSave?.suspend(); favorites?.suspend(); workspace?.suspend(); session.suspend(); controller.suspend(); renderer.visible(false);
  }
  function clockLoop() { if (!active || disposed) return; timing(); controls(); clockTimer = setTimeout(clockLoop, 1000); }
  function resume() {
    if (document.hidden || disposed) return;
    active = true; catalogsDirty = true; workspace?.resume(); controller.resume(); session.resume();
    if (!immersive) { seek?.resume(); playMode?.resume(); roomGroups?.resume(); sleepTimer?.resume(); roomVolume?.resume(); speakerSound?.resume(); diagnostics?.resume(); sceneCapture?.resume(); routines?.resume(); announcements?.resume(); direction?.resume(); djTargets?.resume(); preferences?.resume(); configuration?.resume(); roomConfiguration?.resume(); policyConfiguration?.resume(); rehearsal?.resume(); music?.resume(); sourcePlayer?.resume(); queueCopy?.resume(); playlistSave?.resume(); favorites?.resume(); }
    renderer.visible(true); live.resume();
    if (clockTimer === null) clockLoop();
  }
  document.addEventListener('visibilitychange', () => document.hidden ? suspend() : resume());
  window.addEventListener('pagehide', suspend); window.addEventListener('pageshow', () => { if (!active) resume(); });
  window.addEventListener('online', () => { if (active) kick(); });
  $('find-speakers').addEventListener('click', async () => {
    if (await controller.findSpeakers()) kick();
  });
  $('refresh').addEventListener('click', () => kick(true));
  $('history-refresh').addEventListener('click', () => void history());
  const native = async (verb, args) => { await controller.command(verb, args); if (active) void session.load(); };
  $('play').addEventListener('click', () => void native(controller.selected()?.state?.transport_state === 'playing' ? 'pause' : 'resume'));
  $('next').addEventListener('click', () => void native('next')); $('previous').addEventListener('click', () => void native('previous'));
  $('volume-down').addEventListener('click', () => void native('volume', { delta: -5 })); $('volume-up').addEventListener('click', () => void native('volume', { delta: 5 }));
  for (const b of document.querySelectorAll('[data-command]')) b.addEventListener('click', () => void native(b.dataset.command === 'toggle' ? controller.selected()?.state?.transport_state === 'playing' ? 'pause' : 'resume' : b.dataset.command));
  $('demo-banner').hidden = !demo;
  motion(); render(controller.state); resize();
  if (active) resume(); else suspend();
})();
