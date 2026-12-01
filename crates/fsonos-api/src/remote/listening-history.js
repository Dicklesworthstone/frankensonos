// Recorded listening is separate from the action log and from current playback.
'use strict';
const ListeningHistoryRemote = (() => {
  const routes = { listeningHistory: ['GET', '/history/page'], listeningGroups: ['GET', '/zones'] };
  const limits = Object.freeze([20, 100, 500]);
  const text = (v, max = 65536) => typeof v === 'string' && v.length <= max;
  const object = (v) => v !== null && typeof v === 'object' && !Array.isArray(v);
  const message = (e) => e && text(e.message) ? [e.message, text(e.hint) ? e.hint : ''].filter(Boolean).join(' ') : 'The listening history could not be read.';

  function playsOf(value, limit) {
    if (!limits.includes(limit) || !Array.isArray(value) || value.length > limit) {
      throw new Error('The listening history is unreadable or exceeds the requested window.');
    }
    return Object.freeze(value.map((row) => {
      if (!object(row) || !text(row.source_uri) || !row.source_uri.trim()
          || !Number.isSafeInteger(row.played_at) || Math.abs(row.played_at) > 8640000000000
          || ['title', 'artist', 'room'].some((key) => row[key] != null && !text(row[key]))) {
        throw new Error('A recorded play is incomplete. Refresh listening history.');
      }
      return Object.freeze({ source_uri: row.source_uri, played_at: row.played_at,
        title: row.title ?? null, artist: row.artist ?? null, room: row.room ?? null });
    })); // Keep repeated listens and the daemon's order, including clock changes.
  }

  function pageOf(value, limit, before) {
    if (!object(value)) throw new Error('The listening history page is unreadable.');
    const rows = playsOf(value.items, limit), next = value.next_before;
    if (next !== null && (typeof next !== 'string' || !/^[1-9][0-9]{0,18}$/.test(next)
        || BigInt(next) > 9223372036854775807n || rows.length !== limit
        || (before !== null && BigInt(next) >= BigInt(before)))) {
      throw new Error('The listening history continuation is unreadable. Refresh the newest plays.');
    }
    return { rows, next };
  }

  function groupsOf(value) {
    if (!Array.isArray(value)) throw new Error('The current group list is unreadable. Search all recorded groups or refresh groups.');
    const seen = new Set();
    return Object.freeze(value.map((group) => {
      if (!object(group) || !text(group.household, 2048) || !group.household.trim()
          || !text(group.coordinator_room, 2048) || !group.coordinator_room.trim()
          || !Array.isArray(group.members) || !group.members.length
          || !group.members.every(member => text(member, 2048) && member.trim())
          || !group.members.includes(group.coordinator_room)) {
        throw new Error('The current group list is incomplete. Search all recorded groups or refresh groups.');
      }
      const target = `${group.coordinator_room}@${group.household}`;
      if (seen.has(target)) throw new Error('The current group list is ambiguous. Refresh groups.');
      seen.add(target);
      return Object.freeze({ target, label: `${group.members.join(' + ')} (${group.household})` });
    }));
  }

  function replayOf(row, parseSource) {
    if (typeof parseSource !== 'function') throw new Error('Source replay is unavailable in this client.');
    const item = parseSource(row.source_uri);
    const payload = { source_uri: item.uri };
    // Metadata is optional; never rewrite the actual source to fit a title.
    if (row.title && [...row.title].length <= 256 && !/[\p{Cc}]/u.test(row.title)) payload.title = row.title;
    return Object.freeze(payload);
  }

  function model({ call, changed = () => {}, now = Date.now }) {
    let epoch = 0, disposed = false, active = null;
    let groupEpoch = 0, activeGroups = null;
    const previousPages = [];
    let failedPage = null;
    const state = { open: false, loading: false, loaded: false, stale: false, rows: Object.freeze([]),
      limit: 20, query: '', room: '', observedQuery: '', observedRoom: '', before: null, next: null,
      observedAt: null, error: '', hasNewer: false, canRetry: false, groups: Object.freeze([]), groupsLoading: false, groupsError: '' };
    const publish = () => { if (!disposed) { try { changed(state); } catch (_) { /* View only. */ } } };
    const current = (v) => !disposed && state.open && epoch === v;
    function invalidate() { ++epoch; active?.abort(); active = null; state.loading = false; }

    function resetNavigation() {
      previousPages.length = 0;
      failedPage = null;
      state.hasNewer = false; state.canRetry = false;
    }

    async function read(before, direction) {
      if (disposed) return false;
      invalidate(); state.open = true;
      failedPage = null; state.canRetry = false;
      if ([...state.query.trim()].length > 200) {
        state.stale = state.loaded;
        state.error = 'Use at most 200 characters to search recorded listening.'; publish(); return false;
      }
      const version = epoch, limit = state.limit, filter = state.query.trim(), room = state.room,
        controller = new AbortController();
      active = controller;
      state.loading = true; state.stale = state.loaded; state.error = ''; publish();
      try {
        if (!current(version)) return false;
        const query = before === null ? { limit } : { limit, before };
        if (filter) query.query = filter;
        if (room) query.zone = room;
        const { rows, next } = pageOf(await call('listeningHistory', { query, signal: controller.signal }), limit, before);
        if (!current(version)) return false;
        // Change the return path only after a complete page arrives. Keep cursors, not rows.
        if (direction === 'older') previousPages.push(state.before);
        else if (direction === 'newer') previousPages.pop();
        else previousPages.length = 0;
        state.hasNewer = previousPages.length > 0;
        state.before = before; state.next = next; state.rows = rows; state.loaded = true; state.stale = false; state.observedAt = now();
        state.observedQuery = filter; state.observedRoom = room;
        return true;
      } catch (error) {
        if (current(version)) {
          failedPage = { before, direction }; state.canRetry = true;
          state.error = message(error);
        }
        return false;
      } finally {
        if (current(version)) { active = null; state.loading = false; publish(); }
      }
    }
    function refresh() { return read(null, 'newest'); }
    async function older() {
      if (disposed || !state.open || state.loading || !state.loaded || state.stale || state.next === null) return false;
      return read(state.next, 'older');
    }
    async function newer() {
      if (disposed || !state.open || state.loading || state.stale || !state.hasNewer) return false;
      return read(previousPages.at(-1), 'newer');
    }
    async function retry() {
      if (disposed || !state.open || state.loading || !failedPage) return false;
      return read(failedPage.before, failedPage.direction);
    }
    async function refreshGroups() {
      if (disposed || !state.open) return false;
      const version = ++groupEpoch, controller = new AbortController();
      activeGroups?.abort(); activeGroups = controller;
      const currentGroups = () => !disposed && state.open && groupEpoch === version;
      state.groupsLoading = true; state.groupsError = ''; publish();
      try {
        if (!currentGroups()) return false;
        const groups = groupsOf(await call('listeningGroups', { signal: controller.signal }));
        if (!currentGroups()) return false;
        state.groups = groups;
        return true;
      } catch (error) {
        if (currentGroups()) state.groupsError = `${message(error)} Search all recorded groups to include offline players.`;
        return false;
      } finally {
        if (currentGroups()) { activeGroups = null; state.groupsLoading = false; publish(); }
      }
    }
    function window(limit) {
      if (disposed || !limits.includes(limit)) return false;
      invalidate(); resetNavigation(); state.limit = limit; state.rows = Object.freeze([]); state.loaded = false;
      state.before = state.next = null; state.stale = false; state.observedAt = null; state.error = ''; publish(); return true;
    }
    function search(query, room = state.room) {
      if (disposed || !text(query, 2048) || !text(room, 4096)) return false;
      if (query !== state.query || room !== state.room) {
        invalidate(); resetNavigation(); state.stale = state.loaded; state.error = '';
      }
      state.query = query; state.room = room;
      const valid = [...query.trim()].length <= 200;
      if (!valid) state.error = 'Use at most 200 characters to search recorded listening.';
      publish(); return valid;
    }
    function close() {
      if (disposed) return;
      ++groupEpoch; activeGroups?.abort(); activeGroups = null; state.groupsLoading = false;
      invalidate(); resetNavigation(); state.open = false; state.stale = state.loaded; publish();
    }
    function dispose() { close(); disposed = true; }
    function pick(row) {
      return !disposed && state.open && state.loaded && !state.loading && !state.stale
        && state.rows.includes(row) ? row : null;
    }
    return { state, refresh, refreshGroups, older, newer, retry, window, search, close, dispose, pick };
  }

  function panel({ call, el, source = null, onreplay = null, document: doc = document }) {
    const search = el('input', { type: 'search', maxlength: 400, 'aria-label': 'Search recorded listening',
      placeholder: 'Title, artist or source · up to 200 characters' });
    const room = el('select', { 'aria-label': 'History recorded under current group' });
    const groupsRefresh = el('button', { type: 'button', text: 'Refresh groups' });
    const groupsStatus = el('p', { class: 'by', role: 'status' });
    const limit = el('select', { 'aria-label': 'Recorded plays per page' },
      ...limits.map((n) => el('option', { value: n, text: `${n} plays` })));
    const refresh = el('button', { type: 'button', text: 'Search listening history' });
    const newer = el('button', { type: 'button', text: 'Newer plays' });
    const retry = el('button', { type: 'button', text: 'Retry failed page' });
    const older = el('button', { type: 'button', text: 'Older plays' });
    const status = el('p', { role: 'status', 'aria-live': 'polite' });
    const error = el('p', { role: 'alert' });
    const list = el('ol', { class: 'listening-history-list', 'aria-label': 'Recorded listening' });
    const body = el('div', { class: 'listening-history-body' },
      el('p', { text: 'Search all listening retained by the daemon, separately from the action log. Titles, artists and source links match literal text without case sensitivity. Older plays continues through matching records; repeated listens remain separate.' }),
      el('div', { class: 'row' }, el('label', {}, 'Find recorded music ', search), refresh),
      el('div', { class: 'row' }, el('label', {}, 'Recorded under current group ', room), groupsRefresh), groupsStatus,
      el('div', { class: 'row' }, el('label', {}, 'Page size ', limit), newer, older),
      el('p', { class: 'by', text: 'A group filter finds records under its current coordinator. All recorded groups includes offline players and older group arrangements. Times use this browser’s local time. This filter never chooses a playback destination.' }),
      el('p', { class: 'by', text: 'Replay uses only the recorded source: a track is not automatically expanded into its album or whole work. Choose Play now, Queue next or Queue at end in the source editor, then review the current destination. Old streams may no longer be reachable.' }),
      status, error, retry, list);
    const details = el('details', { class: 'listening-history' }, el('summary', { text: 'Listening history · find music again' }), body);
    // The studio already categorizes music-library tools into Music & DJ.
    const node = el('section', { class: 'scenes', 'aria-label': 'Music library listening history' }, details);
    let control;
    function render(state) {
      body.setAttribute('aria-busy', String(state.loading));
      limit.value = String(state.limit); refresh.disabled = state.loading;
      newer.disabled = state.loading || state.stale || !state.hasNewer;
      retry.hidden = !state.canRetry; retry.disabled = !state.canRetry || state.loading;
      older.disabled = state.loading || state.stale || state.next === null;
      refresh.textContent = state.before === null || state.stale ? 'Search listening history' : 'Back to newest matches';
      room.replaceChildren(el('option', { value: '', text: 'All recorded groups' }),
        ...state.groups.map(group => el('option', { value: group.target, text: group.label })),
        ...(state.room && !state.groups.some(group => group.target === state.room)
          ? [el('option', { value: state.room, text: `${state.room} · not in current group list` })] : []));
      groupsRefresh.disabled = state.groupsLoading;
      groupsStatus.textContent = state.groupsError || (state.groupsLoading ? 'Reading current groups…' : '');
      room.value = state.room; error.textContent = state.error;
      const scope = state.observedRoom || 'all recorded groups';
      const filter = state.observedQuery ? `matching “${state.observedQuery}”` : 'with no text filter';
      status.textContent = state.loading ? 'Reading recorded listening…' : !state.loaded ? 'Open or refresh to read recorded listening.'
        : `${state.stale ? 'Previous snapshot' : 'Observed'} ${new Date(state.observedAt).toLocaleString()}. ${state.rows.length} records from ${scope}, ${filter}, on this ${state.before === null ? 'newest' : 'older'} page.${state.stale ? ' Refresh or retry a failed page before choosing music.' : ''}`;
      list.replaceChildren();
      for (const row of state.rows) {
        const when = new Date(row.played_at * 1000);
        const entry = el('li', {}, el('strong', { text: row.title || '(Title unavailable)' }),
          el('p', { class: 'by', text: [row.artist, row.room || 'Room no longer identified'].filter(Boolean).join(' · ')}),
          el('time', { datetime: when.toISOString(), text: when.toLocaleString() }),
          el('details', {}, el('summary', { text: 'Recorded source' }), el('code', { text: row.source_uri })));
        if (onreplay) {
          let payload, reason = '';
          try { payload = replayOf(row, source); } catch (e) { reason = message(e); }
          const review = el('button', { type: 'button', text: 'Review replay or queue',
            disabled: !payload || state.loading || state.stale, onclick: () => {
              if (!control.pick(row) || !payload) return;
              if (onreplay(payload) === false) error.textContent = 'The recorded source could not be imported. Finish or clear the current source draft, then try again.';
            } });
          entry.append(review);
          if (reason) entry.append(el('p', { class: 'by', text: `Replay unavailable here: ${reason}` }));
        }
        list.append(entry);
      }
      if (state.loaded && !state.rows.length) list.append(el('li', { text: state.observedQuery || state.observedRoom
        ? 'No matching recorded plays returned. Broaden the search or choose all recorded groups.'
        : 'No recorded plays returned. Playback that was not recorded will not appear here.' }));
    }
    control = model({ call, changed: render });
    search.addEventListener('input', () => control.search(search.value));
    const submit = () => { if (control.search(search.value, room.value)) void control.refresh(); };
    search.addEventListener('keydown', event => {
      if (event.key === 'Enter' && !event.isComposing) { event.preventDefault(); submit(); }
    });
    room.addEventListener('change', submit);
    groupsRefresh.addEventListener('click', () => { void control.refreshGroups(); });
    limit.addEventListener('change', () => { if (control.window(Number(limit.value))) submit(); });
    refresh.addEventListener('click', submit);
    newer.addEventListener('click', () => { void control.newer(); });
    retry.addEventListener('click', () => { void control.retry(); });
    older.addEventListener('click', () => { void control.older(); });
    details.addEventListener('toggle', (event) => {
      if (event.target !== details) return;
      if (details.open && !doc.hidden) { submit(); void control.refreshGroups(); } else control.close();
    });
    function suspend() { details.open = false; control.close(); }
    const closeWhenHidden = () => { if (doc.hidden) suspend(); };
    doc.addEventListener('visibilitychange', closeWhenHidden);
    render(control.state);
    return { node, model: control, suspend, dispose: () => { doc.removeEventListener('visibilitychange', closeWhenHidden); control.dispose(); } };
  }
  function dashboard({ call, replay, source, document: doc = document }) {
    function element(tag, attrs = {}, ...children) {
      const node = doc.createElement(tag);
      for (const [key, value] of Object.entries(attrs)) {
        if (value === false) continue;
        if (key === 'text') node.textContent = value;
        else if (key === 'onclick') node.addEventListener('click', value);
        else node.setAttribute(key, value === true ? '' : String(value));
      }
      node.append(...children);
      return node;
    }
    return panel({ document: doc, el: element, source, onreplay: replay,
      call: (name, { query, signal }) => call(routes[name][1] + (query ? '?' + new URLSearchParams(query) : ''), undefined, { signal }),
    });
  }
  return { routes, limits, playsOf, groupsOf, replayOf, model, panel, dashboard };
})();
if (typeof module !== 'undefined' && module.exports) module.exports = ListeningHistoryRemote;
else if (typeof ROUTES !== 'undefined') {
  Object.assign(ROUTES, ListeningHistoryRemote.routes);
  const listeningPanel = ListeningHistoryRemote.panel({ call, el,
    source: SourcePlayerRemote.source,
    onreplay: (payload) => !document.dispatchEvent(new CustomEvent('fsonos:source-review', {
      detail: payload, cancelable: true,
    })),
  });
  document.getElementById('households')?.before(listeningPanel.node);
}
