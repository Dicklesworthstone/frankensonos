# Listening history

`fsonos history`, HTTP `GET /history`, and MCP `recent_plays` read the same
stored listening history. The daemon records music it observes playing,
including playback started from another controller. The DJ uses those records
for its listening history and repeat avoidance.

Each record identifies the group coordinator, the source URI, and when the
play was observed. Spotify renderer URIs are normalized to their `spotify:`
form. Available titles and artist credits are retained so streams and music
outside the cached library can still be named. A record is evidence of an
observed play, not proof that the complete track was heard.

## Search and browse older recorded plays

The **Listening history** panel in both browser remotes searches all listening
retained by the daemon. Enter a title, artist or source URI and choose **Search
listening history**, or press Enter. A match can be older than the most recent
500 plays; the browser sends the query to the daemon instead of downloading
every intervening page.

Search matches a literal substring without case sensitivity, including Unicode
letters. Percent signs and underscores are ordinary text, not wildcards.
Surrounding whitespace is removed, and a blank query removes the text filter.
The trimmed query may contain at most 200 characters and no control characters.
Matching uses the names displayed in history, including available library
metadata and retained names for sources outside that library. An unnamed
source can still be found by its URI. Metadata can change between reads.

Choose 20, 100 or 500 plays per page. **Older plays** requests the next page
of matches with the same query and group. **Back to newest matches** starts
again at the newest matching record. Each action requests one API page; the
browser does not silently scan or prefetch the full archive.

The **Recorded under current group** selector uses current groups from
`GET /zones`, with a household-qualified room such as `Kitchen@S2`.
It finds records under that group's **current coordinator**, including when
the selected room is a group member. It does not reconstruct past membership.
**All recorded groups** includes offline players and earlier group arrangements.
If group discovery fails, archive-wide searching remains available. A selected
group that disappears stays visible instead of silently changing the scope.

Editing text marks previous results as stale until the next search. Selecting
another group starts a new first-page search. Failed reads retain the draft and
identify the previous results' original query and group; stale rows cannot
initiate replay. A fresh result opens the existing playback or queue review.
The history filter never chooses the playback destination or starts music.

### HTTP, CLI and MCP

HTTP clients can read `GET /history/page?query=Quartet&limit=20` and pass the
response's `next_before` string as `before` for the next request. Keep the
same `query` and optional `zone` selector throughout:

```text
GET /history/page?zone=Kitchen%40S2&query=Quartet&limit=20
GET /history/page?zone=Kitchen%40S2&query=Quartet&limit=20&before=<next_before>
```

Each response contains `items` and `next_before`; a null cursor marks the end
of the matches. The limit is 1–500, default 20. Restart without `before` when
changing filters. Keep cursors as strings to preserve integer precision.

Recording order distinguishes repeated listens and equal timestamps. New plays
inserted between reads stay ahead of the cursor. Pruned records disappear from
later pages. Use cursors with the same daemon database; a cursor is a recording
position, not a retained snapshot. The original `GET /history` still returns
its recent-play JSON array and does not acquire search or pagination semantics.

For a command-line page, use `--page`. Supplying `--query` also selects paged
output automatically; it can be combined with `--page` for clarity:

```sh
fsonos history --page --limit 100
fsonos history 'Kitchen@S2' --page --query 'Quartet' --limit 100
fsonos history 'Kitchen@S2' --page --query 'Quartet' --before <cursor> --limit 100
```

Keep the same room and query on continuation. With `--json`, paged requests
return `items` and `next_before`. Plain `fsonos history` keeps its existing
output.

MCP clients can call `listening_history_page` with optional `query`, `zone`
and `limit`, then pass `next_before` back as the string argument `before`.
Keep the same filters until the cursor is null. `recent_plays` retains its
existing recent-window contract. Search and pagination are reads. They do not
start music or change playback, queues, the library or listening history.

## Startup and event recovery

The history follower subscribes before reading the current live snapshot. It
records music already playing when the daemon starts even if the speakers send
no further change. When that coordinator's latest stored play has the same
source, it is treated as the continuing play from the previous daemon run.

A lost-event notification causes every current coordinator to be reconciled
from one snapshot. Topology changes and recovered players also trigger
reconciliation. A delayed event from a former coordinator cannot record its
stale playback as a new listen.

Recovery records the current observation. It cannot reconstruct tracks that
started and finished entirely during downtime or an event gap. Likewise, a
restart cannot prove whether the same source was restarted while the daemon
was away; matching the latest stored source preserves continuity.

## Renderer failures

A reported `ERROR_OCCURRED` prevents a listening record even when a separate
state notification still leaves the live model at `PLAYING`. Failed playback
does not acknowledge a new queue occurrence or consume group-handover
evidence. Once a healthy observation arrives, the follower can record the
first real play; a renderer error and retry of an already recorded occurrence
do not invent another listen.

Commands that start playback use one playback read-back before adding to
history. A renderer error, buffering state, or failed read leaves history
unchanged without changing the already acknowledged command result or
replaying the command. The live follower can record playback when it actually
starts. Missing, empty, and unrecognized status values retain the existing
observed-`PLAYING` behavior; they are not presented as an explicit `OK`.

## Repeats and groups

A known queue-position change distinguishes consecutive occurrences of the
same source URI. Each observed occurrence can be recorded even if the previous
one played within the short window used to deduplicate concurrent command and
DJ writes. Learning a previously unknown queue position, pausing and resuming,
or receiving new metadata for the same occurrence does not add another play.

Independent groups each get their own record, including when groups in S1 and
S2 play the same source. A matching URI alone is insufficient evidence that
music moved. Handover deduplication requires a newly acquired coordinator role
and overlap with the members of a previously observed group. Prior membership
is retained for two minutes so a topology-first group split can be matched
when the new coordinator's playback arrives. The exception is consumed by
that first observation; later repeats are separate plays.

Queue positions are the identity available in the live model, not permanent
queue-entry identifiers. A queue edit that renumbers the currently playing
entry can therefore look like a new occurrence. History does not poll or edit
the queue to infer a stronger identity.

## Store recovery

An observation is acknowledged only after its store operation succeeds. A
temporary store failure leaves the current play eligible for another attempt.
The follower revisits cached state every 30 seconds as well as responding to
events, so recovery does not require a new speaker notification. These passes
perform no discovery or playback reads against the speakers.

## Regression checks

The focused unit tests in
`crates/fsonos-api/src/surface/heard/tests.rs` cover snapshot recovery, lost
events, repeats, independent groups, coordinator lineage, and retry after
failed store access. Its `tests/status.rs` module covers renderer errors,
status-only recovery, repeated tracks, and coordinator handover.
`crates/fsonos-api/tests/history_heard_sim.rs` exercises
the follower with virtual players over real localhost sockets, including
startup with music already playing, duplicate queue occurrences, Spotify
Connect tracks, pause/resume, restart continuity, and group handover.
`crates/fsonos-api/tests/history_playback_status_sim.rs` checks acknowledged
direct and favorite playback on both generations, including renderer errors,
unknown status, buffering, and failed observations without replaying commands.

```sh
cargo test -p fsonos-api --lib surface::heard::tests
cargo test -p fsonos-api --test history_heard_sim
cargo test -p fsonos-api --test history_playback_status_sim
```

The renderer-status regressions were not executed in the implementation
environment: compilation of the unchanged `asupersync` dependency was
terminated by `SIGKILL`, then the executor became unavailable.

Archive search and replay are covered by
`scripts/test-remote-listening-history.cjs` and
`scripts/test-dashboard-source.cjs`. Their 77 and 78 tests passed before the
executor outage, including localhost HTTP search beyond the initial 500 plays,
query/group changes, late replies, offline groups, Unicode limits, both browser
control panels and reviewed source playback. The additional HTTP API regressions
in `crates/fsonos-api/tests/http_api.rs` cover deep matches, coordinator filtering,
duplicate cursors, Unicode and literal wildcard characters, unnamed sources,
invalid input and compatibility of the recent-history endpoint. Those Rust
tests have not executed: dependency fetching was blocked, followed by the
executor becoming unavailable.

```sh
node scripts/test-remote-listening-history.cjs
node scripts/test-dashboard-source.cjs
cargo test -p fsonos-api --test http_api history_search
```

These are software regressions; they do not substitute for live checks on the
owner's physical speakers.
