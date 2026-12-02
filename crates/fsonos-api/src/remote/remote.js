// FrankenSonos web remote: a small reference client of the public HTTP API.
//
// Every call goes through ROUTES (a test checks that each one exists), and
// every value from the house is shown with textContent, never as markup.
'use strict';

const ROUTES = {
  zones: ['GET', '/zones'],
  discover: ['POST', '/discovery/refresh'],
  state: ['GET', '/zones/{room}/state'],
  djStatus: ['GET', '/zones/{room}/dj'],
  moods: ['GET', '/dj/moods'],
  scenes: ['GET', '/scenes'],
  doctor: ['GET', '/doctor'],
  events: ['GET', '/events'],
  art: ['GET', '/art'],
  favorites: ['GET', '/favorites'],
  queue: ['GET', '/zones/{room}/queue'],
  queueSearch: ['GET', '/zones/{room}/queue/search'],
  queuePlay: ['POST', '/queue/play'],
  queueRemove: ['POST', '/queue/remove'],
  queueMove: ['POST', '/queue/move'],
  queueAdd: ['POST', '/queue'],
  pause: ['POST', '/pause'],
  resume: ['POST', '/resume'],
  next: ['POST', '/next'],
  previous: ['POST', '/previous'],
  seek: ['POST', '/seek'],
  volume: ['POST', '/volume'],
  mute: ['POST', '/mute'],
  playFavorite: ['POST', '/play/favorite'],
  djStart: ['POST', '/dj/start'],
  djStop: ['POST', '/dj/stop'],
  djSkip: ['POST', '/dj/skip'],
  djSteer: ['POST', '/dj/steer'],
  djFeedback: ['POST', '/dj/feedback'],
  applyScene: ['POST', '/scenes/{name}/apply'],
};

const $ = (id) => document.getElementById(id);

/** The path of route `name` with `params` filled in and `query` added. */
function path(name, params = {}, query = null) {
  const [, template] = ROUTES[name];
  const filled = template.replace(/\{(\w+)\}/g, (_, key) => encodeURIComponent(params[key]));
  const search = query ? new URLSearchParams(query).toString() : '';
  return search ? `${filled}?${search}` : filled;
}

// One deadline covers connection, response body and read-only backoff. A
// browser abort is not proof that a command stopped executing on the daemon.
const RequestRemote = (() => {
  const READ_TIMEOUT = 15000;
  const WRITE_TIMEOUT = 120000;
  const LONG_WRITE_TIMEOUT = 600000;
  const ANNOUNCE_TIMEOUT = 1200000;
  const RETRIES = 2;
  const TRANSIENT = new Set([408, 429, 502, 503, 504]);
  const UNCERTAIN_HINT = 'It may have taken effect or may still finish. Check the current state before sending another command. This request was not repeated.';

  function timeoutFor(method, where) {
    const pathname = where.split('?')[0];
    // Spotify uses a 45-second lookup budget. Native queue searches also need
    // their 15-second scan budget plus in-flight reads and final consistency checks.
    if (method === 'GET') return pathname === '/spotify/search' || pathname === '/sonos/playlists/search'
      || /^\/zones\/[^/]+\/queue\/search$/.test(pathname) ? 60000 : READ_TIMEOUT;
    // Queue expansion, scene fades and spoken announcements can legitimately
    // outlast ordinary controls. Do not interrupt them at a read's deadline.
    if (pathname === '/discovery/refresh') return 45000;
    if (pathname === '/announce') return ANNOUNCE_TIMEOUT;
    if (pathname === '/queue' || pathname === '/queue/tracks' || pathname === '/queue/selection' || pathname === '/play/tracks' || pathname === '/sources/control' || pathname === '/sleep' || pathname === '/pause/fade' || pathname === '/sonos/playlists/play' || pathname === '/sonos/playlists/tracks'
        || /^\/sonos\/playlists\/(?:create|remove-tracks|move-tracks|append-tracks|add-tracks)$/.test(pathname) || pathname.startsWith('/dj/')
        || /^\/scenes\/[^/]+\/apply$/.test(pathname)) return LONG_WRITE_TIMEOUT;
    return WRITE_TIMEOUT;
  }

  function retryAfter(value, now) {
    if (typeof value !== 'string' || !value.trim()) return null;
    const text = value.trim();
    if (/^[0-9]+$/.test(text)) return Number(text) * 1000;
    // Negative and fractional numbers are not HTTP dates or delta-seconds.
    if (/^[+-]?[0-9.]+$/.test(text)) return null;
    const date = Date.parse(text);
    return Number.isFinite(date) ? Math.max(0, date - now) : null;
  }

  function create({ fetcher = (where, init) => fetch(where, init),
    schedule = setTimeout, cancel = clearTimeout, now = Date.now, random = Math.random } = {}) {
    const readers = new Set();
    const send = async function request(where, init) {
      const read = init.method === 'GET';
      // A fresh speaker survey uses POST but cannot change playback. It runs
      // only on an explicit request, including after timeouts and lost replies.
      const scan = init.method === 'POST' && where === '/discovery/refresh';
      const observation = read || scan;
      const timeout = timeoutFor(init.method, where);
      const ends = now() + timeout;
      const controller = new AbortController();
      let finished = false, backoff = null, deadline = null, wakeBackoff = null;
      let stoppedWith = null, rejectStopped = null;
      const failure = (code, detail, uncertain = false) => {
        const error = new Error(detail);
        error.code = code;
        error.uncertain = uncertain;
        if (uncertain) error.hint = UNCERTAIN_HINT;
        return error;
      };
      if (init.signal?.aborted) throw failure('REMOTE_CANCELLED', 'The request was cancelled before sending.');
      const timedOut = failure(observation ? 'REMOTE_READ_TIMEOUT' : 'REMOTE_OUTCOME_UNKNOWN',
        scan ? 'The speaker scan timed out. You can run Find speakers again.' : read ? 'The state request timed out. Refresh to read it again.'
          : 'The action did not return a confirmation in time.', !observation);
      const cancelled = failure(observation ? 'REMOTE_READ_CANCELLED' : 'REMOTE_OUTCOME_UNKNOWN',
        observation ? 'The state request was cancelled.' : 'The action was cancelled before its result was confirmed.', !observation);
      const expired = new Promise((_, reject) => { rejectStopped = reject; });
      const stop = (error) => {
        if (finished) return;
        finished = true;
        stoppedWith = error;
        // Release callers even when a response body ignores abort. A sent
        // command is still uncertain; cancellation never authorizes a replay.
        rejectStopped(error);
        controller.abort();
        wakeBackoff?.();
      };
      const onAbort = () => stop(cancelled);
      init.signal?.addEventListener('abort', onAbort, { once: true });
      if (observation) readers.add(onAbort);
      deadline = schedule(() => stop(timedOut), timeout);
      const run = async () => {
        for (let attempt = 0; ; attempt++) {
          if (finished) throw stoppedWith;
          try {
            let answer, text;
            try {
              answer = await fetcher(where, { ...init, signal: controller.signal,
                credentials: 'same-origin', redirect: 'error' });
              if (finished) throw stoppedWith;
              text = await answer.text();
            } catch (cause) {
              if (finished) throw stoppedWith;
              const error = failure(observation ? 'REMOTE_NETWORK_ERROR' : 'REMOTE_OUTCOME_UNKNOWN',
                observation ? 'Could not read the current state. Check the connection to FrankenSonos.'
                  : 'The connection ended before this action was confirmed.', !observation);
              error.cause = cause;
              throw error;
            }
            if (finished) throw stoppedWith;
            let data = null, decoded = false;
            try { data = JSON.parse(text); decoded = true; } catch (_) { /* Checked below. */ }
            if (!answer.ok) {
              const detail = data && typeof data.detail === 'string' && data.detail
                ? data.detail : `${init.method} ${where}: ${answer.status}`;
              const error = failure(data && typeof data.code === 'string' ? data.code : 'HTTP_ERROR',
                detail, !observation && (answer.status >= 500 || answer.status === 408));
              error.status = answer.status;
              // Preserve per-target failures for the reviewed source controller.
              // It validates every returned identity against its original review.
              if (data && Object.hasOwn(data, 'batch')) error.batch = data.batch;
              const hint = data && typeof data.hint === 'string' ? data.hint : '';
              error.hint = [hint, error.hint].filter(Boolean).join(' ');
              error.retryAfter = retryAfter(answer.headers?.get('retry-after'), now());
              throw error;
            }
            // Empty/malformed successes cannot acknowledge a write. JSON null
            // and a genuine 204 remain valid for endpoints with no result.
            if (!decoded && answer.status !== 204) {
              throw failure(observation ? 'REMOTE_INVALID_RESPONSE' : 'REMOTE_OUTCOME_UNKNOWN',
                'The daemon returned an unreadable response.', !observation);
            }
            return data;
          } catch (error) {
            if (finished) throw stoppedWith;
            // Only reads can repeat. Never retry a POST, including 429/503,
            // lost replies, malformed acknowledgements or timed-out bodies.
            if (!read || attempt >= RETRIES
                || !((error.status === undefined && error.code === 'REMOTE_NETWORK_ERROR') || TRANSIENT.has(error.status))) throw error;
            const base = 250 * (2 ** attempt);
            const delay = Math.max(base + Math.floor(random() * base), error.retryAfter ?? 0);
            // Honor Retry-After in full or stop; never cap it into an early retry.
            if (delay >= ends - now()) throw error;
            await new Promise((resolve) => {
              wakeBackoff = resolve;
              backoff = schedule(resolve, delay);
            });
            if (backoff !== null) cancel(backoff);
            backoff = wakeBackoff = null;
          }
        }
      };
      try {
        return await Promise.race([run(), expired]);
      } finally {
        finished = true;
        cancel(deadline);
        if (backoff !== null) cancel(backoff);
        wakeBackoff?.();
        init.signal?.removeEventListener('abort', onAbort);
        readers.delete(onAbort);
      }
    };
    // The served bundle installs the broker first. Standalone embeds can use
    // the same deadline/cancellation adapter without optional read sharing.
    const request = typeof ReadRequests === 'undefined' ? send : ReadRequests.create(send);
    const cancelShared = request.cancelReads;
    request.cancelReads = () => {
      cancelShared?.();
      for (const stopRead of [...readers]) stopRead();
    };
    return request;
  }

  return { create, timeoutFor, retryAfter, READ_TIMEOUT, WRITE_TIMEOUT,
    LONG_WRITE_TIMEOUT, ANNOUNCE_TIMEOUT, RETRIES };
})();

const requestJson = RequestRemote.create();

/** Call route `name`; its JSON answer, or an Error carrying the API's. */
async function call(name, { params, query, body, signal } = {}) {
  const [method] = ROUTES[name];
  const init = { method, headers: { Accept: 'application/json' }, cache: 'no-store' };
  if (signal) init.signal = signal;
  if (method !== 'GET') {
    init.headers['Content-Type'] = 'application/json';
    init.body = JSON.stringify(body || {});
  }
  return requestJson(path(name, params, query), init);
}

/** An element: `attrs` (text, class, on<event>, attributes) and children. */
function el(tag, attrs = {}, ...children) {
  const node = document.createElement(tag);
  for (const [key, value] of Object.entries(attrs)) {
    if (value === null || value === undefined || value === false) continue;
    if (key === 'text') node.textContent = value;
    else if (key === 'class') node.className = value;
    else if (key.startsWith('on')) node.addEventListener(key.slice(2), value);
    else node.setAttribute(key, value === true ? '' : String(value));
  }
  for (const child of children) if (child !== null && child !== undefined) node.append(child);
  return node;
}

let toastTimer = 0;
function toast(message) {
  const box = $('toast');
  box.textContent = message;
  box.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { box.hidden = true; }, 4000);
}

function failed(error) {
  toast(error.hint ? `${error.message} ${error.hint}` : error.message);
}

/** Tell the outcome's notes (a clamped volume, say), if any. */
function noted(outcome) {
  const notes = (outcome && outcome.notes) || [];
  if (notes.length) toast(notes.map((n) => n.detail).join(' '));
  return outcome;
}

/** A short tag that changes with the track, for the art's URL. */
function tag(text) {
  let h = 0;
  for (let i = 0; i < text.length; i += 1) h = (h * 31 + text.charCodeAt(i)) >>> 0;
  return h.toString(36);
}

// A room keeps its write lane even when topology replaces its card.
const volumeFlights = new Map();
const muteFlights = new Set();
// A regrouped card must not overtake a transport command still addressing its rooms.
const transportFlights = new Map();
const validVolume = (value) => Number.isInteger(value) && value >= 0 && value <= 100;

// The house as last read.
const house = {
  zones: [],
  cards: new Map(),
  readVersion: 0,
  layout: null,
  moods: null,
  dj: true,
  // Household -> its playable Sonos favorites, as last read.
  favorites: new Map(),
  catalogStatus: new Map(),
};

// Embedded card panels share the card's lifetime and ordered state reads.
const cardPanels = [];
function addCardPanel(parts, factory) {
  const panel = factory(parts);
  parts.panels.push(panel);
  parts.panelHost.append(panel.node);
  if (parts.lastState) panel.observe(parts.lastState);
}
function registerCardPanel(factory) {
  cardPanels.push(factory);
  for (const parts of house.cards.values()) addCardPanel(parts, factory);
}
function notifyCard(parts, method, ...args) {
  if (method === 'stale') {
    parts.lastState = null;
    for (const entry of parts.sliders.values()) {
      ++entry.readVersion;
      if (!entry.mutedPending) setMute(entry, null);
    }
  }
  if (method === 'stale' || method === 'observe') playbackControls(parts, parts.writing || transportBusy(parts));
  parts.queue?.[method]?.(...args);
  for (const panel of parts.panels || []) panel[method]?.(...args);
}

/** How to name `room` of `household` to the API. */
function roomName(room, household) {
  return `${room}@${household}`;
}

function zoneKey(zone) {
  return JSON.stringify([zone.household, zone.coordinator_room]);
}

/** Membership, not transport state, determines a card's lifetime. */
function groupShape(zone) {
  return JSON.stringify([zone.household, zone.coordinator_room, [...zone.members].sort()]);
}

function checkedZones(value) {
  const text = (v) => typeof v === 'string' && v.trim() !== '';
  if (!Array.isArray(value)) throw new Error('The room list is unreadable.');
  const seen = new Set();
  for (const zone of value) {
    if (!zone || !text(zone.household) || !text(zone.coordinator_room)
        || !Array.isArray(zone.members) || !zone.members.length
        || !zone.members.every(text) || !zone.members.includes(zone.coordinator_room)) {
      throw new Error('The room list is incomplete.');
    }
    for (const room of zone.members) {
      const key = JSON.stringify([zone.household, room]);
      if (seen.has(key)) throw new Error('The room list assigns a room more than once.');
      seen.add(key);
    }
  }
  return value;
}

/** Settle all reads with bounded fan-out, including when one room fails. */
async function readEach(items, read, current = () => true) {
  let index = 0, failure = null;
  await Promise.all(Array.from({ length: Math.min(4, items.length) }, async () => {
    while (current() && index < items.length) {
      const item = items[index++];
      try { await read(item); } catch (error) { failure = error; }
    }
  }));
  if (failure && current()) throw failure;
}

async function readZones(zones, current = () => true, knownTargets = null) {
  const roomReads = { observed: [], failed: [], known: knownTargets };
  let topologyChanged = false, retryAfter = 0;
  try {
    await readEach(zones, async (zone) => {
      const target = groupShape(zone);
      try { await refreshZone(zone); roomReads.observed.push(target); }
      catch (error) {
        roomReads.failed.push(target);
        topologyChanged ||= error?.topologyChanged === true;
        if (typeof error?.retryAfter === 'number' && error.retryAfter > 0) retryAfter = Math.max(retryAfter, error.retryAfter);
        throw error;
      }
    }, current);
  } catch (error) {
    // The topology was accepted. A failed player/queue/DJ observation can be
    // repaired independently; an observed regrouping still needs a new map.
    throw Object.assign(new Error(error?.message || 'Room state unavailable'), {
      ...(topologyChanged ? {} : { roomReads }), retryAfter,
    });
  }
  return roomReads;
}

async function loadZones(skipTargets = []) {
  const version = ++house.readVersion;
  let zones;
  try { zones = checkedZones(await call('zones')); }
  catch (error) {
    if (version === house.readVersion) {
      for (const parts of house.cards.values()) notifyCard(parts, 'stale');
      if (!house.zones.length) {
        const message = error.code === 'NOT_READY' ? 'No speakers found yet. Use Find speakers to search again.'
          : [error.message, error.hint].filter(Boolean).join(' ');
        $('households').replaceChildren(el('p', { class: 'empty', text: message }));
        house.layout = null;
      }
    }
    throw error;
  }
  if (version !== house.readVersion) return;
  house.zones = zones;
  render();
  catalogs.reconcile(zones);
  return readZones(zones.filter(zone => !skipTargets.includes(groupShape(zone))),
    () => version === house.readVersion, zones.map(groupShape));
}

function ownsCard(parts) {
  return !parts.disposed && house.cards.get(zoneKey(parts.zone)) === parts;
}

function disposeCard(parts) {
  parts.disposed = true;
  ++parts.readVersion;
  notifyCard(parts, 'dispose');
  for (const entry of parts.sliders.values()) {
    clearTimeout(entry.timer);
    entry.timer = entry.pendingVolume = null;
    ++entry.version;
  }
}

function render() {
  const layout = JSON.stringify(house.zones.map(groupShape));
  // Do not detach nodes when only playback changed: focus, drafts, queue
  // selections, reviews and scroll belong to the person using this card.
  if (layout === house.layout) {
    for (const zone of house.zones) house.cards.get(zoneKey(zone)).zone = zone;
    return;
  }
  const old = house.cards;
  const keep = new Map();
  for (const zone of house.zones) {
    const parts = old.get(zoneKey(zone));
    if (parts && groupShape(parts.zone) === groupShape(zone)) {
      parts.zone = zone;
      keep.set(zoneKey(zone), parts);
    }
  }
  for (const [key, parts] of old) if (!keep.has(key)) disposeCard(parts);
  house.cards = keep;
  house.layout = layout;
  const main = $('households');
  const focused = document.activeElement;
  main.replaceChildren();
  if (!house.zones.length) {
    main.append(el('p', { class: 'empty', text: 'No speakers found yet.' }));
    return;
  }
  const byHome = new Map();
  for (const zone of house.zones) {
    if (!byHome.has(zone.household)) byHome.set(zone.household, []);
    byHome.get(zone.household).push(zone);
  }
  for (const [household, zones] of byHome) {
    const id = `home-${tag(household)}`;
    const grid = el('div', { class: 'zones' });
    for (const zone of zones) grid.append(keep.get(zoneKey(zone))?.node || card(zone));
    main.append(el('section', { 'aria-labelledby': id },
      el('h2', { id, text: byHome.size > 1 ? `Household ${household}` : 'Rooms' }),
      grid));
  }
  if (focused && main.contains(focused)) focused.focus({ preventScroll: true });
}

/** One zone's card; its parts are kept to update in place. */
function card(zone) {
  const name = roomName(zone.coordinator_room, zone.household);
  const label = zone.members.join(' + ');
  const parts = {
    zone,
    name,
    disposed: false,
    readVersion: 0,
    writing: false,
    panels: [],
    panelHost: el('div'),
    lastState: null,
    art: el('img', { alt: '', hidden: true, width: 64, height: 64 }),
    title: el('div', { class: 'title', text: 'Nothing playing' }),
    by: el('div', { class: 'by' }),
    state: el('div', { class: 'state', text: zone.transport_state, role: 'status' }),
    previous: el('button', { type: 'button', text: 'Prev', 'aria-label': `Previous track in ${label}` }),
    play: el('button', { class: 'primary', type: 'button', text: 'Play', 'aria-label': `Play ${label}` }),
    next: el('button', { type: 'button', text: 'Next', 'aria-label': `Next track in ${label}` }),
    favorite: el('select', { 'aria-label': `Play a favorite in ${label}`, hidden: true }),
    sliders: new Map(),
    mood: el('select', { 'aria-label': `DJ mood for ${label}` }),
    dj: el('button', { type: 'button', text: 'Start DJ', 'aria-label': `Start the DJ in ${label}` }),
    skip: el('button', { type: 'button', text: 'Skip', 'aria-label': `Skip to the DJ's next pick in ${label}` }),
    like: el('button', { type: 'button', text: 'Like', 'aria-label': `Like what the DJ plays in ${label}` }),
    dislike: el('button', { type: 'button', text: 'Dislike', 'aria-label': `Dislike what the DJ plays in ${label}` }),
    djRow: null,
    djPlaying: null,
    djRunning: false,
    djMood: null,
    tag: '',
  };
  parts.art.addEventListener('load', () => { parts.art.hidden = false; });
  parts.art.addEventListener('error', () => { parts.art.hidden = true; });
  parts.play.addEventListener('click', () => transportAction(parts,
    parts.lastState?.transport_state === 'playing' ? 'pause' : 'resume'));
  parts.next.addEventListener('click', () => transportAction(parts, 'next'));
  parts.previous.addEventListener('click', () => transportAction(parts, 'previous'));
  parts.favorite.addEventListener('change', () => {
    const favorite = parts.favorite.value;
    parts.favorite.value = '';
    if (favorite) act(parts, () => call('playFavorite', { body: { zone: name, favorite } }));
  });
  parts.skip.addEventListener('click', () => act(parts, () => call('djSkip', { body: { zone: name } })));
  // A running DJ takes a new mood from its next pick; a stopped one starts in it.
  parts.mood.addEventListener('change', () => {
    if (!parts.djRunning) return;
    const body = parts.mood.value ? { zone: name, mood: parts.mood.value } : { zone: name, clear: true };
    act(parts, () => call('djSteer', { body }), true);
  });
  for (const [button, signal] of [[parts.like, 'like'], [parts.dislike, 'dislike']]) {
    button.addEventListener('click', () => {
      act(parts, () => call('djFeedback', { body: { zone: name, signal } }), true);
    });
  }
  parts.dj.addEventListener('click', () => {
    if (parts.djRunning) {
      act(parts, () => call('djStop', { body: { zone: name } }));
    } else {
      const body = { zone: name };
      if (parts.mood.value) body.mood = parts.mood.value;
      act(parts, () => call('djStart', { body }));
    }
  });
  const volumes = el('div', { class: 'volumes' });
  for (const room of zone.members) volumes.append(slider(parts, room, zone.household));
  parts.djRow = el('div', { class: 'row', hidden: !house.dj }, parts.mood, parts.dj);
  parts.djPlaying = el('div', { class: 'row', hidden: true }, parts.skip, parts.like, parts.dislike);
  fillMoods(parts.mood);
  fillFavorites(parts);
  parts.queue = QueueRemote.panel({
    zone: name, call, el, current: () => ownsCard(parts),
    blocked: () => parts.writing || transportBusy(parts),
    execute: async (work) => {
      if (!beginAction(parts)) return;
      try { return await work(); } finally { endAction(parts); }
    },
  });
  house.cards.set(zoneKey(zone), parts);
  parts.node = el('article', { class: 'zone', 'aria-label': label },
    el('h3', { text: label }),
    el('div', { class: 'now' }, parts.art, el('div', { class: 'track' }, parts.title, parts.by, parts.state)),
    el('div', { class: 'row' }, parts.previous, parts.play, parts.next),
    parts.panelHost,
    parts.favorite,
    volumes,
    parts.djRow,
    parts.djPlaying,
    parts.queue.node);
  for (const factory of cardPanels) addCardPanel(parts, factory);
  actionControls(parts, transportBusy(parts));
  return parts.node;
}

/** A room's volume slider, sent once the hand rests (debounced). */
function slider(parts, room, household) {
  const id = `vol-${tag(`${household}/${room}`)}`;
  const input = el('input', { id, type: 'range', min: 0, max: 100, step: 1, value: 0, disabled: true });
  const shown = el('output', { for: id, text: '–' });
  const mute = el('button', { type: 'button', class: 'mute', disabled: true });
  const target = roomName(room, household);
  const entry = { input, shown, mute, room: target, muted: null, mutedPending: muteFlights.has(target),
    timer: null, pendingVolume: null, volumeWriting: false, version: 0, readVersion: 0, volumeVersion: 0 };
  setMute(entry, null);
  mute.addEventListener('click', () => { void toggleMute(entry, parts); });
  input.addEventListener('input', () => {
    const volume = Number(input.value);
    if (!ownsCard(parts) || input.disabled || !validVolume(volume)) return;
    ++entry.version;
    ++entry.volumeVersion;
    entry.pendingVolume = volume;
    shown.textContent = `${volume}…`;
    input.setAttribute('aria-busy', 'true');
    input.title = 'Applying volume; further adjustments replace the queued level.';
    clearTimeout(entry.timer);
    entry.timer = setTimeout(() => {
      entry.timer = null;
      void writeVolume(entry, parts);
    }, 250);
  });
  parts.sliders.set(room, entry);
  return el('div', { class: 'volume' }, el('label', { for: id, text: room }), input, shown, mute);
}

/** One request per room at a time, with at most one unsent absolute level. */
async function writeVolume(entry, parts) {
  if (!ownsCard(parts) || volumeFlights.has(entry.room)
      || entry.timer !== null || entry.pendingVolume === null) return;
  const volume = entry.pendingVolume;
  entry.pendingVolume = null;
  entry.volumeWriting = true;
  volumeFlights.set(entry.room, entry);
  let outcome, error;
  try {
    outcome = await call('volume', { body: { zone: entry.room, volume } });
    if (!outcome || !validVolume(outcome.volume)) throw new Error('The volume reply is incomplete.');
    if (ownsCard(parts)) noted(outcome);
  } catch (failure) { error = failure; }
  volumeFlights.delete(entry.room);
  entry.volumeWriting = false;
  // Fence reads that began while the old command could still change the level.
  ++entry.version;
  if (!ownsCard(parts)) {
    for (const card of house.cards.values()) {
      for (const replacement of card.sliders.values()) {
        if (replacement.room === entry.room) void refreshVolume(replacement, card).catch(() => {});
      }
    }
    return;
  }
  if (error) {
    // A lost reply is not proof of no effect. Never replay it or drain drafts
    // after it; require a new user adjustment following an authoritative read.
    clearTimeout(entry.timer);
    entry.timer = entry.pendingVolume = null;
    ++entry.volumeVersion;
    entry.input.disabled = true;
    entry.input.setAttribute('aria-busy', 'false');
    entry.input.title = 'Volume result uncertain. Reading the current level; queued changes were discarded.';
    entry.shown.textContent = '?';
    failed(error);
    void refreshVolume(entry, parts).catch(() => {});
    return;
  }
  // Repeating the same draft must not repeatedly step around a policy clamp.
  if (entry.pendingVolume === volume) {
    clearTimeout(entry.timer);
    entry.timer = entry.pendingVolume = null;
  }
  if (entry.pendingVolume === null) setVolume(entry, outcome.volume);
  else if (entry.timer === null) void writeVolume(entry, parts);
}

async function toggleMute(entry, parts) {
  if (document.hidden || !ownsCard(parts) || entry.mute.disabled || entry.mutedPending
      || muteFlights.has(entry.room) || typeof entry.muted !== 'boolean') return;
  const want = !entry.muted;
  muteFlights.add(entry.room);
  entry.mutedPending = true;
  ++entry.readVersion;
  setMute(entry, null);
  entry.mute.textContent = want ? 'Muting…' : 'Unmuting…';
  entry.mute.setAttribute('aria-label', entry.mute.textContent + ' · ' + entry.room);
  try {
    const outcome = await call('mute', { body: { zone: entry.room, mute: want } });
    if (!outcome || typeof outcome.done !== 'string' || !outcome.done.trim() || typeof outcome.changed !== 'boolean') {
      throw new Error('The mute change was not confirmed. Reading the current room state.');
    }
    noted(outcome);
  } catch (error) { failed(error); }
  finally {
    muteFlights.delete(entry.room);
    // Read the affected room even if it changed group while the write was in flight.
    for (const card of house.cards.values()) {
      for (const current of card.sliders.values()) if (current.room === entry.room) {
        current.mutedPending = false;
        ++current.readVersion;
        setMute(current, null);
        if (!document.hidden) void refreshVolume(current, card).catch(() => {});
      }
    }
  }
}

/** A toggle needs a reported boolean; a missing observation cannot choose the next write. */
function setMute(entry, value) {
  const known = typeof value === 'boolean';
  entry.muted = known ? value : null;
  entry.mute.disabled = !known || entry.mutedPending;
  entry.mute.textContent = known ? (value ? 'Unmute' : 'Mute') : 'Mute unavailable';
  entry.mute.setAttribute('aria-label', entry.mute.textContent + ' · ' + entry.room);
  if (known) entry.mute.setAttribute('aria-pressed', String(value));
  else entry.mute.removeAttribute('aria-pressed');
}

/** Show an observed level only when no local adjustment can still change it. */
function setVolume(entry, volume) {
  if (!validVolume(volume) || volumeFlights.has(entry.room)
      || entry.pendingVolume !== null || entry.timer !== null) return;
  entry.input.disabled = false;
  entry.input.setAttribute('aria-busy', 'false');
  entry.input.title = '';
  entry.input.value = String(volume);
  entry.shown.textContent = String(volume);
}

function transportRooms(parts) {
  return parts.zone.members.map((room) => roomName(room, parts.zone.household));
}

function transportBusy(parts) {
  return transportRooms(parts).some((room) => transportFlights.has(room));
}

// Pausing and resuming can work while a player has no track metadata.
// Stepping must still address the occurrence that was on the card.
function transportAvailable(state, verb) {
  if (!['playing', 'paused', 'stopped'].includes(state?.transport_state)) return false;
  if (verb === 'pause') return state.transport_state === 'playing';
  if (verb === 'resume' && state.transport_state === 'playing') return false;
  if (verb === 'resume' && state.transport_state === 'paused') return true;
  const track = state.track;
  return typeof track?.uri === 'string' && !!track.uri.trim() && track.uri !== 'NOT_IMPLEMENTED'
    && (track.queue_position == null || Number.isSafeInteger(track.queue_position) && track.queue_position > 0);
}

function playbackControls(parts, busy) {
  const state = parts.lastState;
  parts.play.disabled = busy || !transportAvailable(state, state?.transport_state === 'playing' ? 'pause' : 'resume');
  parts.next.disabled = parts.previous.disabled = busy || !transportAvailable(state, 'next');
}

function transportAction(parts, verb) {
  const shown = parts.lastState;
  if (document.hidden || !ownsCard(parts) || !transportAvailable(shown, verb)) return;
  return act(parts, async () => {
    const version = parts.readVersion;
    const fresh = await call('state', { params: { room: parts.name } });
    if (document.hidden || !ownsCard(parts) || !parts.lastState || parts.readVersion !== version) {
      throw new Error('The room changed while checking playback. Check the current room before trying again.');
    }
    checkedZones([fresh?.zone]);
    if (!transportAvailable(fresh, verb) || groupShape(fresh.zone) !== groupShape(parts.zone)
        || fresh.transport_state !== shown.transport_state || fresh.track?.uri !== shown.track?.uri
        || (fresh.track?.queue_position ?? null) !== (shown.track?.queue_position ?? null)) {
      throw new Error('Playback or group membership changed. Check the current music before trying again.');
    }
    return call(verb, { body: { zone: parts.name } });
  });
}

function actionControls(parts, busy) {
  playbackControls(parts, busy);
  for (const control of [parts.favorite,
    parts.dj, parts.skip, parts.mood, parts.like, parts.dislike]) control.disabled = busy;
  parts.favorite.disabled = busy || !(house.favorites.get(parts.zone.household) || []).length;
  notifyCard(parts, 'block', busy);
}

function beginAction(parts) {
  if (!ownsCard(parts) || parts.writing || transportBusy(parts)) return false;
  parts.writing = true;
  for (const room of transportRooms(parts)) transportFlights.set(room, parts);
  ++parts.readVersion;
  actionControls(parts, true);
  return true;
}

function endAction(parts) {
  parts.writing = false;
  const affected = new Set();
  for (const [room, owner] of transportFlights) {
    if (owner === parts) { affected.add(room); transportFlights.delete(room); }
  }
  ++parts.readVersion;
  // A split/merged group inherits the pending command's exclusion until it
  // settles. Then invalidate old reads and reconcile each affected live card.
  for (const current of house.cards.values()) {
    if (!ownsCard(current) || !transportRooms(current).some((room) => affected.has(room))) continue;
    ++current.readVersion;
    const busy = current.writing || transportBusy(current);
    actionControls(current, busy);
    if (!busy && !document.hidden) void refreshZone(current.zone).catch(() => {});
  }
}

async function act(parts, request, announce = false) {
  if (!beginAction(parts)) return;
  try {
    const outcome = noted(await request());
    if (announce && outcome && typeof outcome.done === 'string') toast(outcome.done);
  } catch (error) { failed(error); }
  finally { endAction(parts); }
}

async function refreshZone(zone) {
  const parts = house.cards.get(zoneKey(zone));
  if (!parts || !ownsCard(parts)) return;
  const version = ++parts.readVersion;
  const current = () => ownsCard(parts) && version === parts.readVersion;
  const primary = parts.sliders.get(zone.coordinator_room);
  const levelVersion = primary?.version;
  const levelRead = primary && ++primary.readVersion;
  let state;
  try {
    state = await call('state', { params: { room: parts.name } });
    if (!current()) return;
    if (!state || !['playing', 'paused', 'stopped', 'transitioning', 'unknown'].includes(state.transport_state)
        || (state.transport_status != null && (typeof state.transport_status !== 'string' || !state.transport_status.trim() || state.transport_status.length > 4096))
        || (state.track != null && (typeof state.track !== 'object' || typeof state.track.uri !== 'string'))) {
      throw new Error('The playback state is unreadable.');
    }
    checkedZones([state.zone]);
    if (groupShape(state.zone) !== groupShape(parts.zone)) {
      throw Object.assign(new Error('The group changed; refreshing topology.'), { topologyChanged: true });
    }
  } catch (error) {
    if (!current()) return;
    parts.state.textContent = 'State unavailable; last observation shown';
    notifyCard(parts, 'stale');
    throw error;
  }
  parts.lastState = state;
  notifyCard(parts, 'observe', state);
  parts.zone.transport_state = state.transport_state;
  const playing = state.transport_state === 'playing';
  parts.play.textContent = playing ? 'Pause' : 'Play';
  parts.play.setAttribute('aria-label', `${playing ? 'Pause' : 'Play'} ${zone.members.join(' + ')}`);
  parts.state.textContent = state.transport_status === 'ERROR_OCCURRED'
    ? `Playback error reported by the speaker · ${state.transport_state}`
    : state.transport_status && state.transport_status !== 'OK'
      ? `${state.transport_state} · renderer status: ${state.transport_status}` : state.transport_state;
  const track = state.track;
  parts.title.textContent = track ? track.title || track.uri : state.track_error ? 'Track details unavailable' : 'Nothing playing';
  parts.by.textContent = track ? [track.creator, track.album].filter(Boolean).join(' · ') : state.track_error || '';
  const next = track ? tag(`${track.uri}|${track.title || ''}`) : '';
  if (next !== parts.tag) {
    parts.tag = next;
    if (track) {
      parts.art.src = path('art', {}, { zone: parts.name, v: next });
    } else {
      parts.art.hidden = true;
      parts.art.removeAttribute('src');
    }
  }
  const coordinator = primary && primary.readVersion === levelRead ? primary : null;
  if (coordinator && coordinator.version === levelVersion && typeof state.volume === 'number') setVolume(coordinator, state.volume);
  if (coordinator && !coordinator.mutedPending) setMute(coordinator, state.mute);
  // Member reads are sequential inside each of at most four group workers.
  let failure = null;
  for (const room of zone.members.filter((room) => room !== zone.coordinator_room)) {
    if (!current()) return;
    try { await refreshVolume(parts.sliders.get(room), parts); } catch (error) { failure = error; }
  }
  if (!current()) return;
  try { await parts.queue?.reconcile?.(); } catch (error) { failure = error; }
  if (!current()) return;
  try { await refreshDj(parts, current); } catch (error) { failure = error; }
  if (failure && current()) throw failure;
}

async function refreshVolume(entry, parts) {
  const version = entry.version;
  const readVersion = ++entry.readVersion;
  const current = () => ownsCard(parts) && readVersion === entry.readVersion;
  try {
    const state = await call('state', { params: { room: entry.room } });
    if (!current()) return;
    if (!state || typeof state !== 'object') throw new Error('The room level is unreadable.');
    if (version === entry.version && typeof state.volume === 'number') setVolume(entry, state.volume);
    if (!entry.mutedPending) setMute(entry, state.mute);
  } catch (error) {
    if (current() && !entry.mutedPending) setMute(entry, null);
    throw error;
  }
}

async function refreshDj(parts, current = () => ownsCard(parts)) {
  if (!house.dj) return;
  try {
    const status = await call('djStatus', { params: { room: parts.name } });
    if (!current()) return;
    if (!status || typeof status.running !== 'boolean') throw new Error('The DJ state is unreadable.');
    parts.djRunning = status.running;
    // A rebuilt card shows the mood the running DJ plays, not "Any mood".
    parts.djMood = (status.steering && status.steering.mood) || '';
    if (parts.djRunning) parts.mood.value = parts.djMood;
  } catch (error) {
    if (!current()) return;
    if (error.code === 'NOT_IMPLEMENTED') {
      house.dj = false;
      for (const each of house.cards.values()) {
        each.djRow.hidden = true;
        each.djPlaying.hidden = true;
      }
      return;
    }
    throw error;
  }
  const label = parts.zone.members.join(' + ');
  parts.dj.textContent = parts.djRunning ? 'Stop DJ' : 'Start DJ';
  parts.dj.setAttribute('aria-label', `${parts.djRunning ? 'Stop' : 'Start'} the DJ in ${label}`);
  parts.djPlaying.hidden = !parts.djRunning;
}

/** A zone's favorites picker, retaining last-known choices during an outage. */
function fillFavorites(parts) {
  const favorites = house.favorites.get(parts.zone.household) || [];
  const phase = house.catalogStatus.get(CatalogRemote.keyOf('favorites', parts.zone.household)) || 'loading';
  const selected = parts.favorite.value;
  const caption = phase === 'ready' ? 'Play a favorite…'
    : phase === 'loading' ? 'Loading favorites…'
      : phase === 'retry' ? 'Favorites unavailable; retrying…' : 'Favorites unavailable';
  parts.favorite.replaceChildren(el('option', { value: '', text: caption }));
  for (const favorite of favorites) {
    parts.favorite.append(el('option', { value: favorite.id, text: favorite.title }));
  }
  if (favorites.some((favorite) => favorite.id === selected)) parts.favorite.value = selected;
  parts.favorite.hidden = favorites.length === 0 && phase === 'ready';
  parts.favorite.disabled = parts.writing || transportBusy(parts) || favorites.length === 0;
  parts.favorite.title = phase !== 'ready' && favorites.length
    ? 'Last-known favorites are shown while their list is refreshed.' : '';
}

/** Read one household; a failure is not an empty favorites collection. */
async function loadFavorites(zone) {
  const favorites = await call('favorites', { query: { zone } });
  const text = (value) => typeof value === 'string' && value.trim() !== '';
  if (!Array.isArray(favorites) || favorites.some((f) => !f || !text(f.id)
      || typeof f.title !== 'string' || !text(f.kind))
      || new Set(favorites.map((f) => f.id)).size !== favorites.length) {
    throw new Error('The favorites list is unreadable.');
  }
  return favorites.filter((f) => f.kind !== 'unplayable');
}

function fillMoods(select, selected = select.value) {
  const phase = house.catalogStatus.get(CatalogRemote.keyOf('moods')) || 'loading';
  const caption = phase === 'ready' ? 'Any mood'
    : phase === 'loading' ? 'Any mood — loading choices…'
      : phase === 'retry' ? 'Any mood — other moods unavailable; retrying…' : 'Any mood — other moods unavailable';
  select.replaceChildren(el('option', { value: '', text: caption }));
  for (const mood of house.moods || []) select.append(el('option', { value: mood, text: mood }));
  if ((house.moods || []).includes(selected)) select.value = selected;
}

async function loadMoods(zone) {
  const moods = await call('moods', { query: { zone } });
  if (!moods || !Array.isArray(moods.moods) || moods.moods.some((m) => !m
      || typeof m.name !== 'string' || !m.name.trim())) throw new Error('The DJ mood list is unreadable.');
  const names = moods.moods.map((m) => m.name);
  if (new Set(names).size !== names.length) throw new Error('The DJ mood list is ambiguous.');
  return names;
}

async function loadScenes() {
  let scenes = [];
  try {
    scenes = await call('scenes');
  } catch (_) {
    scenes = [];
  }
  const box = $('scenes');
  box.replaceChildren();
  for (const scene of scenes) {
    box.append(el('button', {
      type: 'button',
      text: scene.name,
      'aria-label': `Apply the scene ${scene.name}`,
      onclick: () => call('applyScene', { params: { name: scene.name }, body: {} })
        .then((applied) => {
          const failures = applied.failed || [];
          toast(failures.length ? `${scene.name}: ${failures.length} step(s) failed.` : applied.done);
          return loadZones();
        })
        .catch(failed),
    }));
  }
  $('scenes-section').hidden = scenes.length === 0;
}

async function loadDoctor() {
  let report;
  try {
    report = await call('doctor');
  } catch (_) {
    return;
  }
  const failing = (report.checks || []).filter((c) => c.status === 'fail');
  const banner = $('doctor');
  banner.replaceChildren();
  if (!failing.length) {
    banner.hidden = true;
    return;
  }
  const list = el('ul');
  for (const check of failing) {
    list.append(el('li', { text: check.remedy ? `${check.title}: ${check.summary}. ${check.remedy}` : `${check.title}: ${check.summary}` }));
  }
  banner.append(el('strong', { text: `${failing.length} setup check(s) failed` }), list);
  banner.hidden = false;
}

// Read-only event reconciliation. A burst has one fixed flush deadline, so
// continuous notifications cannot postpone refresh forever. Only one batch
// runs at a time; changes during it cause a later read, never another write.
const LiveRemote = (() => {
  const COALESCE = 300;
  const FALLBACK = 10000;
  const MAX_BACKOFF = 60000;
  const MAX_PENDING = 64;
  const ROOM_CONCURRENCY = 4;

  function model({ connect, reload, refresh, status = () => {}, invalidate = () => {}, catalog = () => {},
    eventTargets = room => [room],
    schedule = setTimeout, cancel = clearTimeout, now = () => globalThis.performance?.now() ?? Date.now() }) {
    let active = false, disposed = false, connected = false, busy = false;
    let full = false, synced = false, failedRead = false, generation = 0;
    let stream = null, flush = null, retry = null, backoff = FALLBACK, cooldown = null, notBefore = 0;
    const rooms = new Set(), recovering = new Map();
    function forgetRoom(room) {
      const entry = recovering.get(room);
      if (entry && entry.timer !== null) cancel(entry.timer);
      recovering.delete(room);
    }
    const cooling = room => recovering.get(room)?.timer != null;
    function observed(result) {
      if (!result || !Array.isArray(result.observed) || !Array.isArray(result.failed)
          || result.failed.length > MAX_PENDING || (result.known !== null && !Array.isArray(result.known))) return false;
      const retained = [...recovering.keys()].filter(room => !result.observed.includes(room)
        && (result.known === null || result.known.includes(room)));
      if (new Set([...retained, ...result.failed]).size > MAX_PENDING) return false;
      if (result.known !== null) {
        const known = new Set(result.known);
        for (const room of recovering.keys()) if (!known.has(room)) forgetRoom(room);
      }
      for (const room of result.observed) forgetRoom(room);
      for (const room of result.failed) {
        const previous = recovering.get(room);
        const entry = { wait: Math.min(MAX_BACKOFF, (previous?.wait || FALLBACK) * 2), timer: null };
        forgetRoom(room);
        recovering.set(room, entry);
        entry.timer = schedule(() => {
          entry.timer = null;
          if (!active || recovering.get(room) !== entry) return;
          // Retry only this original group. A topology change retires its key.
          if (rooms.size >= MAX_PENDING) { full = true; rooms.clear(); invalidate(null); }
          else { rooms.add(room); invalidate(room); }
          queueFlush();
        }, entry.wait);
      }
      return true;
    }
    const clear = () => {
      if (flush !== null) cancel(flush);
      if (retry !== null) cancel(retry);
      if (cooldown !== null) cancel(cooldown);
      flush = retry = cooldown = null;
    };
    const report = () => status(!active ? 'Live updates paused'
      : failedRead || recovering.size ? 'State refresh failed; retrying…'
        : connected ? (synced ? 'Live' : 'Synchronizing…')
          : 'Refreshing without live events');

    function armRetry() {
      if (!active || busy || retry !== null || (connected && !failedRead)) return;
      if (now() < notBefore) { armCooldown(); return; }
      retry = schedule(() => {
        retry = null;
        openFeed();
        request();
      }, backoff);
    }

    function armCooldown() {
      if (!active || busy || cooldown !== null || !Number.isFinite(notBefore)) return;
      cooldown = schedule(() => {
        cooldown = null;
        if (now() < notBefore) armCooldown();
        else { queueFlush(); armRetry(); }
      }, Math.min(MAX_BACKOFF, Math.max(0, notBefore - now())));
    }

    function serverDelay(error) {
      if (typeof error?.retryAfter === 'number' && error.retryAfter > 0) {
        notBefore = Math.max(notBefore, now() + error.retryAfter);
      }
    }

    function queueFlush() {
      if (active && now() < notBefore) { armCooldown(); return; }
      if (!active || busy || flush !== null || (failedRead && retry !== null)
          || (!full && ![...rooms].some(room => !cooling(room)))) return;
      flush = schedule(() => { flush = null; void run(); }, COALESCE);
    }

    function request(room = null) {
      if (!active) return;
      let targets = null;
      if (typeof room === 'string' && room.trim() && room.length <= 512) {
        try { targets = eventTargets(room); } catch (_) { /* Unknown identity requires a topology read. */ }
      }
      if (!Array.isArray(targets) || !targets.length || targets.length + rooms.size > MAX_PENDING) {
        invalidate(null);
        full = true;
        rooms.clear();
      } else for (const target of targets) {
        invalidate(target);
        if (!full) rooms.add(target);
      }
      queueFlush();
    }

    async function run() {
      if (!active || busy) return;
      if (now() < notBefore) { armCooldown(); return; }
      const version = generation;
      const all = full;
      const batch = [...rooms].filter(room => !cooling(room));
      full = false;
      rooms.clear();
      busy = true;
      if (retry !== null) cancel(retry);
      retry = null;
      try {
        if (all) {
          const result = await reload([...recovering.keys()].filter(cooling));
          if (active && version === generation) observed(result);
        }
        else {
          let index = 0, failure = null;
          await Promise.all(Array.from({ length: Math.min(ROOM_CONCURRENCY, batch.length) }, async () => {
            while (active && version === generation && now() >= notBefore && index < batch.length) {
              const room = batch[index++];
              try {
                const result = await refresh(room);
                if (active && version === generation) {
                  if (!observed(result)) forgetRoom(room);
                }
              } catch (error) {
                serverDelay(error);
                if (active && version === generation && observed(error?.roomReads)) continue;
                failure ??= error;
              }
            }
          }));
          if (active && version === generation && !full) for (const room of batch.slice(index)) rooms.add(room);
          if (failure && active && version === generation) throw failure;
        }
        if (active && version === generation) {
          if (all) { synced = true; failedRead = false; }
          backoff = FALLBACK;
        }
      } catch (error) {
        serverDelay(error);
        if (active && version === generation) {
          if (observed(error?.roomReads)) {
            if (all) synced = true;
            failedRead = false; backoff = FALLBACK;
          } else {
            failedRead = true;
            backoff = Math.min(MAX_BACKOFF, backoff * 2);
          }
        }
      } finally {
        busy = false;
        if (active) {
          report();
          armRetry();
          queueFlush();
        }
      }
    }

    function loseContinuity() {
      synced = false;
      ++generation;
      for (const room of recovering.keys()) forgetRoom(room);
      // Fence observations started on the previous connection, not commands.
      invalidate(null, true);
      catalog(null);
    }

    function openFeed() {
      if (!active || stream || !connect) return;
      let feed;
      try { feed = connect(); } catch (_) { return; }
      if (!feed) return;
      stream = feed;
      const current = () => active && stream === feed;
      feed.addEventListener('open', () => {
        if (!current()) return;
        connected = true;
        loseContinuity();
        backoff = FALLBACK;
        if (retry !== null) cancel(retry);
        retry = null;
        // Includes initial subscription and reconnect: close the snapshot gap.
        request();
        report();
      });
      feed.addEventListener('error', () => {
        if (!current()) return;
        if (connected) loseContinuity(); else invalidate();
        connected = false;
        // A CONNECTING feed owns its resume cursor and reconnect budget. A
        // CLOSED feed needs replacement, only at the fallback retry pace.
        if (feed.readyState === 2) { feed.close(); stream = null; }
        report();
        armRetry();
      });
      for (const [kind, field] of [['zone.state', 'room'], ['dj.status', 'zone']]) {
        feed.addEventListener(kind, (event) => {
          if (!current()) return;
          let change;
          try { change = JSON.parse(event.data); } catch (_) { request(); return; }
          request(change && !Array.isArray(change) ? change[field] : null);
        });
      }
      feed.addEventListener('catalog.changed', (event) => {
        if (!current()) return;
        let change = null;
        try {
          const value = JSON.parse(event.data);
          if (value && !Array.isArray(value) && typeof value === 'object'
              && typeof value.favorites === 'boolean' && typeof value.playlists === 'boolean'
              && (value.household == null || typeof value.household === 'string' && value.household.trim() && value.household.length <= 512)) change = value;
        } catch (_) { /* An unreadable scope invalidates all native catalogs. */ }
        catalog(change);
      });
      feed.addEventListener('events.reset', () => {
        if (!current()) return;
        loseContinuity();
        request();
        report();
      });
      for (const kind of ['topology.changed', 'player.health', 'action.logged']) {
        feed.addEventListener(kind, () => { if (current()) request(); });
      }
    }

    function suspend() {
      active = false;
      loseContinuity();
      connected = false;
      full = false;
      rooms.clear();
      clear();
      if (stream) stream.close();
      stream = null;
      report();
    }

    function resume() {
      if (disposed || active) return;
      active = true;
      ++generation;
      failedRead = false;
      backoff = FALLBACK;
      openFeed();
      request();
      report();
    }

    return { resume, suspend,
      refresh() { if (active) { openFeed(); request(); } },
      dispose() { disposed = true; suspend(); },
    };
  }

  // Event room names are not household identities. Refresh every matching
  // group using its qualified address; never paint an unqualified delta.
  function affected(zones, room) {
    return zones.filter((zone) => zone.members.includes(room));
  }

  return { model, affected, COALESCE, FALLBACK, MAX_BACKOFF, MAX_PENDING, ROOM_CONCURRENCY };
})();

// Catalog reads have their own recovery lane: a failed favorites/moods read
// must not hide controls until a page reload or force whole-house polling.
const CatalogRemote = (() => {
  const FIRST = 5000, MAX = 60000, CONCURRENCY = 4, COALESCE = 300;
  const keyOf = (kind, household = '') => JSON.stringify([kind, household]);

  function sources(zones) {
    const firsts = new Map();
    for (const zone of zones) {
      const source = { kind: 'favorites', household: zone.household,
        zone: roomName(zone.coordinator_room, zone.household) };
      const prior = firsts.get(source.household);
      if (!prior || source.zone < prior.zone) firsts.set(source.household, source);
    }
    const found = [...firsts.values()].sort((a, b) => a.zone < b.zone ? -1 : a.zone > b.zone ? 1 : 0);
    return [...found.map((source) => ({ ...source, key: keyOf('favorites', source.household) })),
      ...(found.length ? [{ ...found[0], kind: 'moods', key: keyOf('moods') }] : [])];
  }

  function model({ read, publish, status = () => {}, removed = () => {},
    schedule = setTimeout, cancel = clearTimeout, now = Date.now }) {
    const slots = new Map();
    let active = false, disposed = false, running = 0, timer = null;
    const clear = () => { if (timer !== null) cancel(timer); timer = null; };
    const reset = (slot) => { ++slot.epoch; slot.signaled = false; slot.done = false; slot.due = Math.max(now(), slot.notBefore); slot.delay = FIRST; };

    async function run(slot) {
      const source = slot.source, epoch = slot.epoch;
      const current = () => active && slots.get(source.key) === slot && slot.epoch === epoch;
      slot.signaled = false;
      slot.busy = true;
      ++running;
      try {
        // Do not reenter the dispatcher if an injected read throws synchronously.
        await Promise.resolve();
        if (!current()) return;
        status(source, 'loading');
        const value = await read(source);
        if (!current()) return;
        publish(source, value);
        slot.done = true;
        slot.notBefore = 0;
        slot.delay = FIRST;
        status(source, 'ready');
      } catch (error) {
        if (!current()) return;
        // Missing optional capabilities and explicit permission denials wait
        // for a new source, reconnect or user refresh, not automatic hammering.
        slot.done = [401, 403].includes(error?.status)
          || ['NOT_IMPLEMENTED', 'POLICY_DENIED'].includes(error?.code);
        // Preserve the server's minimum across page visibility and reconnects.
        slot.notBefore = now() + Math.max(0, error?.retryAfter ?? 0);
        slot.done ||= !Number.isFinite(slot.notBefore);
        slot.due = Math.max(now() + slot.delay, slot.notBefore);
        slot.delay = Math.min(MAX, slot.delay * 2);
        status(source, slot.done ? 'unavailable' : 'retry');
      } finally {
        slot.busy = false;
        --running;
        pump();
      }
    }

    function pump() {
      clear();
      if (!active) return;
      for (const slot of slots.values()) {
        if (running >= CONCURRENCY) break;
        if (!slot.busy && !slot.done && slot.due <= now()) void run(slot);
      }
      if (running >= CONCURRENCY) return;
      const due = [...slots.values()].filter((slot) => !slot.busy && !slot.done && Number.isFinite(slot.due)).map((slot) => slot.due);
      // Chunk a long wait without ever dispatching before its actual due time.
      if (due.length) timer = schedule(() => { timer = null; pump(); }, Math.min(MAX, Math.max(0, Math.min(...due) - now())));
    }

    function reconcile(zones) {
      if (disposed) return;
      const wanted = new Map(sources(zones).map((source) => [source.key, source]));
      for (const [key, slot] of slots) {
        if (!wanted.has(key)) { slots.delete(key); removed(slot.source); }
      }
      for (const [key, source] of wanted) {
        let slot = slots.get(key);
        if (!slot) {
          slot = { source, epoch: 0, busy: false, notBefore: 0 };
          reset(slot);
          slots.set(key, slot);
        } else if (slot.source.zone !== source.zone) {
          slot.source = source;
          reset(slot);
        }
      }
      pump();
    }

    function suspend() {
      active = false;
      clear();
      for (const slot of slots.values()) reset(slot);
    }

    function resume() {
      if (disposed || active) return;
      active = true;
      pump();
    }

    return { reconcile, resume, suspend,
      invalidate(change = null) {
        if (disposed || change?.favorites === false) return;
        for (const slot of slots.values()) {
          if (slot.source.kind !== 'favorites' || change?.household && slot.source.household !== change.household) continue;
          ++slot.epoch; slot.done = false;
          // Keep the first deadline through a burst, including edits arriving
          // during a read. The older response cannot republish stale choices.
          if (!slot.signaled) slot.due = Math.max(now() + COALESCE, slot.notBefore);
          slot.signaled = true;
          status(slot.source, 'stale');
        }
        pump();
      },
      refresh() { if (active) { for (const slot of slots.values()) reset(slot); pump(); } },
      dispose() { disposed = true; suspend(); slots.clear(); },
    };
  }

  return { model, sources, keyOf, FIRST, MAX, CONCURRENCY, COALESCE };
})();

const catalogs = CatalogRemote.model({
  read: (source) => source.kind === 'favorites' ? loadFavorites(source.zone) : loadMoods(source.zone),
  publish(source, value) {
    if (source.kind === 'favorites') house.favorites.set(source.household, value);
    else house.moods = value;
  },
  status(source, phase) {
    if (phase === 'stale' && source.kind === 'favorites') house.favorites.delete(source.household);
    house.catalogStatus.set(source.key, phase);
    for (const parts of house.cards.values()) {
      if (source.kind === 'favorites' && parts.zone.household === source.household) fillFavorites(parts);
      if (source.kind === 'moods') fillMoods(parts.mood,
        !parts.writing && parts.djRunning ? (parts.djMood ?? parts.mood.value) : parts.mood.value);
    }
  },
  removed(source) {
    house.catalogStatus.delete(source.key);
    if (source.kind === 'favorites') house.favorites.delete(source.household);
    else house.moods = null;
  },
});

function connectEvents() {
  if (typeof RemoteEventFeed !== 'undefined' && typeof ReadableStream === 'function'
      && typeof TextDecoder === 'function' && typeof fetch === 'function') {
    return RemoteEventFeed.open(path('events'));
  }
  // Standalone/older embeds keep native events or the existing read fallback.
  return 'EventSource' in window ? new EventSource(path('events')) : null;
}

function listen() {
  const controller = LiveRemote.model({
    connect: connectEvents,
    reload: loadZones,
    refresh: async (room) => {
      const zones = house.zones.filter(zone => groupShape(zone) === room);
      if (!zones.length) return loadZones();
      return readZones(zones);
    },
    eventTargets: room => LiveRemote.affected(house.zones, room).map(groupShape),
    status: (text) => { $('live').textContent = text; },
    catalog(change) {
      catalogs.invalidate(change);
      if (typeof CustomEvent === 'function' && typeof document.dispatchEvent === 'function') {
        document.dispatchEvent(new CustomEvent('fsonos:catalog-changed', { detail: change }));
      }
    },
    invalidate: (room, lost = false) => {
      if (lost) { ++house.readVersion; requestJson.cancelReads(); }
      for (const parts of house.cards.values()) {
        if (room == null || groupShape(parts.zone) === room) {
          if (lost) {
            ++parts.readVersion;
          }
          notifyCard(parts, 'stale');
        }
      }
    },
  });
  const suspend = () => { controller.suspend(); catalogs.suspend(); requestJson.cancelReads(); };
  const resume = () => { if (!document.hidden) { catalogs.resume(); controller.resume(); } };
  document.addEventListener('visibilitychange', () => {
    if (document.hidden) suspend(); else resume();
  });
  window.addEventListener('online', () => { controller.refresh(); catalogs.refresh(); });
  window.addEventListener('pagehide', suspend);
  window.addEventListener('pageshow', resume);
  resume();
  return controller;
}

/** The header's "Pause everywhere": every group of every household at once. */
function pauseEverywhere() {
  const button = $('pause-all');
  button.disabled = true;
  call('pause', { body: { zone: 'everywhere' } })
    .then(noted)
    .then((outcome) => { if (outcome && !(outcome.notes || []).length) toast(outcome.done); })
    .catch(failed)
    .finally(() => {
      button.disabled = false;
      loadZones().catch(() => {});
    });
}

/** A scan reports what the selected daemon found. Only GET /zones can supply
 * the coordinators and memberships that enable the transport controls. */
const SpeakerDiscovery = (() => {
  function discoveryReport(value) {
    const text = entry => typeof entry === 'string' && entry.trim() !== '';
    if (!Array.isArray(value?.players) || !Array.isArray(value.unreachable)
        || (value.ssdp_error !== null && !text(value.ssdp_error))
        || !value.players.every(p => p && text(p.household) && text(p.room || p.model || p.ip))
        || !value.unreachable.every(pair => Array.isArray(pair) && pair.length === 2 && text(pair[0]) && text(pair[1]))) {
      throw new Error('The discovery results could not be read. Find speakers again.');
    }
    const players = value.players.map(p => `${p.room || p.model || p.ip} · ${p.household}`);
    const issues = value.unreachable.map(([address, reason]) => `${address}: ${reason}`);
    if (value.ssdp_error) issues.push(`LAN discovery: ${value.ssdp_error}`);
    return { players, issues };
  }
  function mount({ button, status, scan, reload, now = Date.now,
    schedule = setTimeout, cancel = clearTimeout }) {
    let busy = false, retryAt = 0, timer = null, generation = 0, active = true;
    function show(message) {
      status.textContent = message;
      status.hidden = !message;
    }
    function update() {
      if (timer !== null) cancel(timer);
      timer = null;
      const wait = retryAt - now();
      button.disabled = busy || !active || wait > 0;
      if (active && wait > 0 && Number.isFinite(wait)) {
        timer = schedule(update, Math.min(wait, 2147483647));
      }
    }
    async function find() {
      if (!active || busy || now() < retryAt) return;
      const token = generation;
      busy = true;
      update();
      show('Looking for speakers on the daemon’s network…');
      try {
        const result = discoveryReport(await scan());
        if (!active || token !== generation) return;
        let found = result.players.length ? 'Found ' + result.players.join(', ') + '.' : 'No speakers answered the scan.';
        if (result.issues.length) found += ' ' + result.issues.join(' · ');
        show(found);
        try { await reload(); } catch (error) {
          if (active && token === generation && !(error.code === 'NOT_READY' && !result.players.length)) {
            show(found + ' Room controls could not be refreshed. ' + error.message);
          }
        }
      } catch (error) {
        if (!active || token !== generation) return;
        const wait = Math.max(0, error.retryAfter || 0);
        retryAt = now() + wait;
        const retry = wait && Number.isFinite(wait) ? 'Try again in ' + Math.ceil(wait / 1000) + ' seconds.' : '';
        show([error.code, error.message, error.hint, retry].filter(Boolean).join(' · '));
      } finally {
        if (token === generation) { busy = false; update(); }
      }
    }
    button.addEventListener('click', find);
    update();
    return {
      suspend() {
        active = false;
        ++generation;
        if (busy) show('The scan was interrupted. Find speakers again to refresh the room list.');
        busy = false;
        update();
      },
      resume() { active = true; update(); },
    };
  }
  return { mount };
})();

function start() {
  $('pause-all').addEventListener('click', pauseEverywhere);
  const button = $('find-speakers');
  if (button) {
    const discovery = SpeakerDiscovery.mount({
      button, status: $('speaker-scan-status'),
      scan: () => call('discover', { body: {} }), reload: () => loadZones(),
    });
    document.addEventListener('visibilitychange', () => {
      if (document.hidden) discovery.suspend(); else discovery.resume();
    });
    window.addEventListener('pagehide', () => discovery.suspend());
    window.addEventListener('pageshow', () => { if (!document.hidden) discovery.resume(); });
  }
  listen();
  void loadScenes();
  void loadDoctor();
}

start();
