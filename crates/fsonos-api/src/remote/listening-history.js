// Recorded listening is separate from the action log and from current playback.
'use strict';
const ListeningHistoryRemote = (() => {
  const routes = { listeningHistory: ['GET', '/history/page'] };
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

  function visible(rows, query, room = '') {
    const needle = String(query).trim().toLocaleLowerCase();
    return rows.filter((row) => (!room || row.room === room) && (!needle
      || [row.title, row.artist, row.room, row.source_uri].some((s) => s?.toLocaleLowerCase().includes(needle))));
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
    const state = { open: false, loading: false, loaded: false, stale: false, rows: Object.freeze([]),
      limit: 20, query: '', room: '', before: null, next: null, observedAt: null, error: '' };
    const publish = () => { if (!disposed) { try { changed(state); } catch (_) { /* View only. */ } } };
    const current = (v) => !disposed && state.open && epoch === v;
    function invalidate() { ++epoch; active?.abort(); active = null; state.loading = false; }

    async function read(before) {
      if (disposed) return false;
      invalidate(); state.open = true;
      const version = epoch, limit = state.limit, controller = new AbortController();
      active = controller;
      state.loading = true; state.stale = state.loaded; state.error = ''; publish();
      try {
        const query = before === null ? { limit } : { limit, before };
        const { rows, next } = pageOf(await call('listeningHistory', { query, signal: controller.signal }), limit, before);
        if (!current(version)) return false;
        state.before = before; state.next = next; state.rows = rows; state.loaded = true; state.stale = false; state.observedAt = now();
        return true;
      } catch (error) {
        if (current(version)) state.error = message(error);
        return false;
      } finally {
        if (current(version)) { active = null; state.loading = false; publish(); }
      }
    }
    function refresh() { return read(null); }
    async function older() {
      if (disposed || !state.open || state.loading || !state.loaded || state.next === null) return false;
      return read(state.next);
    }
    function window(limit) {
      if (disposed || !limits.includes(limit)) return false;
      invalidate(); state.limit = limit; state.rows = Object.freeze([]); state.loaded = false;
      state.before = state.next = null; state.stale = false; state.observedAt = null; state.error = ''; publish(); return true;
    }
    function search(query, room = state.room) {
      if (disposed || !text(query, 2048) || !text(room)) return false;
      state.query = query; state.room = room; publish(); return true;
    }
    function close() {
      if (disposed) return;
      invalidate(); state.open = false; state.stale = state.loaded; publish();
    }
    function dispose() { close(); disposed = true; }
    function pick(row) {
      return !disposed && state.open && state.loaded && !state.loading && !state.stale
        && visible(state.rows, state.query, state.room).includes(row) ? row : null;
    }
    return { state, refresh, older, window, search, close, dispose, pick };
  }

  function panel({ call, el, source = null, onreplay = null, document: doc = document }) {
    const search = el('input', { type: 'search', maxlength: 2048, 'aria-label': 'Find in loaded listening history',
      placeholder: 'Title, artist, room or source' });
    const room = el('select', { 'aria-label': 'Recorded room label' });
    const limit = el('select', { 'aria-label': 'Number of recent plays' },
      ...limits.map((n) => el('option', { value: n, text: `${n} plays` })));
    const refresh = el('button', { type: 'button', text: 'Refresh listening history' });
    const older = el('button', { type: 'button', text: 'Older plays' });
    const status = el('p', { role: 'status', 'aria-live': 'polite' });
    const error = el('p', { role: 'alert' });
    const list = el('ol', { class: 'listening-history-list', 'aria-label': 'Recorded listening' });
    const body = el('div', { class: 'listening-history-body' },
      el('p', { text: 'Find music the daemon recorded, separately from the action log. This recent window is not your complete listening history. Repeated plays remain separate.' }),
      el('div', { class: 'row' }, el('label', {}, 'Page size ', limit), refresh, older),
      el('div', { class: 'row' }, el('label', {}, 'Find in loaded plays ', search), el('label', {}, 'Recorded room label ', room)),
      el('p', { class: 'by', text: 'Times use this browser’s local time. A recorded room label does not identify its household or today’s group. It never chooses a playback destination.' }),
      el('p', { class: 'by', text: 'Replay uses only the recorded source: a track is not automatically expanded into its album or whole work. Choose Play now, Queue next or Queue at end in the source editor, then review the current destination. Old streams may no longer be reachable.' }),
      status, error, list);
    const details = el('details', { class: 'listening-history' }, el('summary', { text: 'Recently played · find music again' }), body);
    // The studio already categorizes music-library tools into Music & DJ.
    const node = el('section', { class: 'scenes', 'aria-label': 'Music library listening history' }, details);
    let control, rows = null;
    function render(state) {
      body.setAttribute('aria-busy', String(state.loading));
      limit.value = String(state.limit); refresh.disabled = state.loading;
      older.disabled = state.loading || state.next === null;
      refresh.textContent = state.before === null ? 'Refresh listening history' : 'Back to newest plays';
      if (rows !== state.rows) {
        rows = state.rows;
        const labels = [...new Set(rows.map((r) => r.room).filter(Boolean))];
        if (state.room && !labels.includes(state.room)) labels.push(state.room);
        room.replaceChildren(el('option', { value: '', text: 'All recorded labels' }),
          ...labels.map((label) => el('option', { value: label, text: label })));
      }
      room.value = state.room; error.textContent = state.error;
      const shown = visible(state.rows, state.query, state.room);
      status.textContent = state.loading ? 'Reading recorded listening…' : !state.loaded ? 'Open or refresh to read recorded listening.'
        : `${state.stale ? 'Stale snapshot' : 'Observed'} ${new Date(state.observedAt).toLocaleString()}. ${shown.length} shown of ${state.rows.length} on this ${state.before === null ? 'newest' : 'older'} page.`;
      list.replaceChildren();
      for (const row of shown) {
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
      if (state.loaded && !shown.length) list.append(el('li', { text: state.rows.length
        ? 'No plays on this page match the filters.'
        : 'No recorded plays returned. Playback that was not recorded will not appear here.' }));
    }
    control = model({ call, changed: render });
    search.addEventListener('input', () => control.search(search.value));
    room.addEventListener('change', () => control.search(search.value, room.value));
    limit.addEventListener('change', () => { if (control.window(Number(limit.value))) void control.refresh(); });
    refresh.addEventListener('click', () => { void control.refresh(); });
    older.addEventListener('click', () => { void control.older(); });
    details.addEventListener('toggle', (event) => {
      if (event.target !== details) return;
      if (details.open && !doc.hidden) void control.refresh(); else control.close();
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
      call: (_, { query, signal }) => call('/history/page?' + new URLSearchParams(query), undefined, { signal }),
    });
  }
  return { routes, limits, playsOf, visible, replayOf, model, panel, dashboard };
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
