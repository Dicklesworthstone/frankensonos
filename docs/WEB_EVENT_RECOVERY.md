# Web remote event continuity

The full remote at `/` and the Listening Room at `/dashboard` consume the
daemon's `/events` journal through `RemoteEventFeed`. A connection cannot remain
apparently live forever merely because the browser has not reported an error.
The server's existing fifteen-second heartbeat comments count as activity.

Connection establishment has a fifteen-second deadline. Once headers arrive,
forty-five seconds without a complete SSE block closes the reader and reports
a connection error to the existing live-state reconciler. Merely receiving
fragments cannot postpone that deadline indefinitely. Browser suspension or
operating-system scheduling can delay timers; these are client budgets, not a
real-time guarantee. A quiet healthy stream does not trigger state polling.

Reconnection retains the last completely received decimal u64 cursor as a
string, without JavaScript numeric rounding. An incomplete block at EOF is
not dispatched and cannot advance the cursor. A journal reset clears the old
cursor even when the new daemon has not published a numbered event yet. Invalid
cursors and oversized incomplete blocks discard resume state; reopening then
requires a fresh snapshot. Frame memory is limited to 1 Mi UTF-16 code units.
The parser handles incremental UTF-8, CR/LF/CRLF, BOM, multiline data, comments,
empty IDs and server retry instructions.

Retries use an exponential base from one to sixty seconds plus jitter, subject
to the server's longer minimum delay. `Retry-After` survives closing/replacing
a feed in the same loaded page; extremely large hints do not overflow into a
rapid retry loop. A full document reload is not persistent rate-limit storage.
The remotes prefer the streamed feed.
If two consecutive connection attempts time out before receiving a complete
frame, the remote switches to the daemon's JSON event batches. This lets the remote keep showing changes through a proxy that
buffers streaming responses. A quiet stream delivering heartbeats stays on SSE.

A fresh batch reader first obtains the current journal cursor. A reader with a
cursor resumes from that exact event. Subsequent reads wait up to 15 seconds on
the server. Empty batches keep the connection live, and a journal reset asks
the view to refresh its snapshot. A complete batch must contain valid UTF-8 and
consecutive journal IDs before any events are delivered. Missed or malformed
replies retain the last accepted cursor. Browsers with an older JSON parser
can resume from any safe-integer batch cursor. When a larger cursor arrives,
these browsers recover through the text event stream, which preserves all 64 bits. All requests are same-origin GETs and share the stream's cancellation and
retry rules. Redirects are refused. Two unreadable batches return the reader to
SSE at its last good cursor. A resumed page also tries streaming again.

## Observation versus command lifetime

Connection loss, resubscription, journal reset and page suspension invalidate
older topology, card and member-level read generations and cancel outstanding
JSON reads through the existing request adapter. A late reply cannot repaint
a pre-disconnect observation as fresh. Queued members of an obsolete batch do
not start. Reconnection earns the Live label only after its new full snapshot
completes; partial failure retains the existing bounded recovery behavior.

Already sent POST/PUT commands are neither cancelled nor replayed. A pending
read-only command preflight is cancelled before its dependent write can start.
This is not a server-side transaction or a cross-tab command lock. Native
EventSource remains the fallback for standalone embeds or browsers without
fetch streaming; without either, the pre-existing read fallback remains.
The Listening Room dashboard shares the same transport and maintains its own
snapshot and command state.

## Reproduce the software checks

```sh
node --test scripts/test-remote-event-feed.cjs \
  scripts/test-remote-event-integration.cjs scripts/test-remote-live.cjs \
  scripts/test-remote-invalidation.cjs
python3 scripts/test-remote-event-browser.py --chromium /path/to/chromium
```

The Node suites exercise the transport, integration and live-state reconciliation. Four transport tests use real loopback HTTP sockets for reconnect and cursor
delivery, stalled-body cancellation, redirect refusal and recovery through JSON batches.
Deadlines are advanced deterministically rather than spending forty-five real
seconds per failure. Integration tests execute the actual request broker,
request adapter, live reconciler and page lifecycle with controlled transport.

The six Chromium component cases run the shipped bootstrap, native browser
Streams, decoding and DOM. HTTP responses and time are fixtures; they do not
establish browser-to-daemon or Tailscale acceptance. Rust changes only embed the
helper ahead of the existing remote and include it in the privacy checks.
Workspace compilation, full-page asset delivery, physical Sonos and live-tailnet
behavior remain separate checks; no new claim about those is made here.
