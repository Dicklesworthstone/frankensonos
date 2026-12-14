# Recent Spotify listening, DJ candidates and repeat avoidance

The daemon checks what you recently heard on Spotify independently of its full
saved-library refresh. Listening on a phone or another Spotify device supplies
repeat-avoidance evidence and can add playable tracks to the DJ pool without
waiting for the daily library refresh.

The read uses the existing optional `user-read-recently-played` grant. It reads
your own account; it does not control Spotify playback, change your library, or
change what is already queued on Sonos.

## When it runs

The existing background worker checks approximately every 15 minutes after the
previous check finishes. A due recent-listening read runs before its normal
library or enrichment pass, including while a large saved-library intake is
unfinished. It does not consume an enrichment turn. The next selection reads
current listening evidence and refreshes its cached candidate pool when the
catalog changes. An effective candidate update also wakes an idle album or
genre continuation on its next normal turn, retaining its bounded budgets,
progress and retry deadlines.

One pass makes at most three logical requests: account identity, one window of
recent plays, then account identity again. The existing HTTP client's bounded
retries still apply. The worker shares Spotify cooldowns and authentication
backoff with library reads. Admission and retry deadlines survive restart.
Long-running work or a cooldown can delay a check; this is not a real-time feed.

All library and enrichment refreshes share a nonblocking operating-system lock
for their data directory, including a direct CLI sync beside a running daemon.
The lock covers rereading progress, admission, network work and checkpoint
publication. A competing direct sync reports that another refresh is busy;
the background watcher waits for its next check without changing saved progress.
After admission becomes available, the next reader uses the latest persisted
cooldown. Checkpoints use private, synced staging files and atomic replacement;
status reads remain available without waiting for the writer.

## Coverage and retention

Each pass reads **at most the latest 50 history rows**. It never follows a
response's continuation URL. Plays that fall outside that window between checks
can be missed; the feature does not import complete listening history.

Repeated occurrences retain each track's latest observed timestamp. Unavailable
items, local files, and non-track entries are counted separately. A malformed
window or a timestamp more than five minutes ahead of the observation clock
rejects the entire observation. A failed read never becomes an empty history.

Accepted plays merge monotonically under the exact account adoption. A delayed
read cannot move a track's timestamp backward, remove another track's evidence,
or publish observations after an intervening account switch, including switching
away and back to the same account. Full library publication uses the same merge
semantics. At most the latest **10,000 distinct track identities** are retained.
Account adoption still clears the previous account's personal listening cache;
local Sonos play history and manual preferences remain separate.

This evidence participates in the DJ's existing repeat-avoidance rules. Those
rules still depend on the available music and current selection constraints.
Previously queued works are not removed or reordered when a new window arrives.

## Playable music discovered from recent listening

The same bounded response can contribute complete, playable track metadata to
the library as additive taste candidates. No extra Spotify request or grant is
needed. A valid history identity alone is insufficient: incomplete or malformed
optional metadata remains history-only, and sparse availability denials can
exclude a named track without inventing titles, album data or explicit flags.
Ambiguous duplicate-key metadata cannot authorize candidate publication.

Active saved-library rows retain their metadata and provenance. The merge keeps
the stronger existing taste weight; repeatedly observing the same window does
not compound its weight. New candidates reuse cached genre information and the
usual work/candidate conversion. Positive recent metadata cannot clear a
previously accepted availability exclusion. Unrelated library entries remain
eligible, while an explicit denial retires only its named track.

History, candidates and denials commit together under the account generation
and the catalog revision captured before the HTTP read. If another accepted
catalog change wins the race, the recent window publishes nothing and the
worker records a retryable failure. The inverse race is also checked: a full
refresh prepared before an effective recent candidate update cannot publish
its older snapshot over that update. Its saved-library progress remains
available for the retry.

A dedicated recent-publication revision survives database reopen. It advances
only when candidates, weights or retained denials actually change, so an
unchanged repeated window does not invalidate an otherwise useful full refresh.
History-only merges still retain their newest accepted listening timestamps.
The full-refresh timestamp remains unchanged by a recent-listening pass.

Before each new selection, the DJ merges this evidence with local plays from
its current and earlier coordinator identities. A Spotify observation within
one hour of a matching recorded track counts as the same play, including the
boundary. Timestamp lookup is indexed by track, so a retained 10,000-track
window no longer scans every local history row for each observation. Existing
history rows, unknown timestamps, accepted-observation order and the final
chronological ordering retain their previous meaning.

## Full-library refreshes

The optional history read during a full saved-library refresh now uses the same
whole-window validation as the independent reader: at most 50 rows and 2 MiB of
response data, canonical track identities, and valid nonnegative timestamps no
more than five minutes ahead of the observation clock. The clock includes time
spent on earlier optional reads. An invalid window keeps the previously accepted
listening evidence while allowing the useful saved-library refresh to finish.
A valid play remains listening evidence even when that track is currently
restricted; it does not become a playable DJ candidate.

When an optional taste source fails, the refresh retains previously accepted
taste tracks it could not recheck. An explicit availability denial from another
successfully decoded source prevents that fallback from reviving the denied
track. This applies to top tracks, recent plays, artist samples and accepted,
version-checked playlist windows. Malformed denial data and changed playlist
versions cannot retire cached music, and newly accepted saved-library music keeps
precedence over optional taste evidence. If a pass exceeds the 10,000-identity
bound for availability denials, it rejects library publication and leaves the
previous library snapshot available.

## Inspect freshness

Use the phone/dashboard sync panel, `fsonos dj sync --status`, HTTP
`GET /dj/sync`, or MCP `dj_sync_status`. The optional `recent_listening` object
is independent of `last`, which remains the last completed full-library refresh.

| Field | Meaning |
|---|---|
| `checked_at` | Observation time of the last accepted window, when available |
| `received` | History rows in that window, including duplicates and unavailable rows |
| `accepted` | Distinct valid track identities accepted; not a count of new database rows |
| `skipped` | Unavailable, local-file, or non-track rows |
| `more_available` | An older window was advertised or the 50-row bound was reached; false does not prove complete history |
| `missing_scope` | Sign in again with the recent-listening grant to enable the reader |
| `requires_refresh` | The adopted library account must be refreshed before this reader can publish |
| `retry_at`, `not_before` | Persisted retry and shared cooldown deadlines |
| `error` | The latest failed attempt; a prior matching-account observation retains its original timestamp |

Status contains no account ID, track list, or credentials. Reading status
performs no Spotify request or database read. Workers check retained status
against local account ownership even when a read fails or a full intake remains
unfinished, so another account's old counts cannot claim current freshness.

## Validation

The source includes account-switch, concurrent-publication, malformed-window,
cooldown, actual-next-pick, and browser-status regression tests. Full-refresh
regressions also cover retained history across SQLite reopen, rejected future
timestamps, optional-source failures, explicit availability denials, malformed
denial data and the bounded-evidence publication guard. Check the matching CI
results for executed Rust validation; the local full-workspace build was killed
while compiling the existing asupersync dependency before these regressions
could execute.
