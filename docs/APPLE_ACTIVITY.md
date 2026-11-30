# Activity and listening history in the native Apple remote

Choose **Activity & History** in the connected iPhone, iPad or Mac remote.
The panel reads the daemon's action log and retained listening archive without
requiring a selected speaker. Browsing changes no playback or policy and never
treats a history record as acknowledgement of an uncertain command.

## Inspect recorded actions

The action log preserves the daemon's exact Int64 identity, timestamp, client,
surface, intent, policy decision, result, and optional undo reference. Its
before-state indicator describes what was recorded; it does not promise that
a particular row remains eligible for undo. **Review available undo** uses the
daemon's current newest eligible action, independently of log filters.

Action-log filters take an exact client and an optional starting time, with
25, 50, 100 or 200 recent rows. The start-time editor and displayed timestamps
use the device's local time zone; requests carry Unix seconds. The action-log
search field filters only those loaded rows.

## Search the retained listening archive

Listening history uses the existing `GET /history/page` endpoint. Search by
title, artist or source URI across the daemon's retained records, including
matches older than the most recent 500 plays. Search is a literal,
case-insensitive substring match: percent signs and underscores are ordinary
text. Surrounding whitespace is removed, a blank query searches all retained
plays, and the trimmed text may contain at most 200 Unicode scalar values and
no control characters.

Choose **Search listening history** or submit the field. Select 20, 50, 100 or
500 plays per page. **Older plays** makes one request using the returned string
cursor and the same query and group; **Back to newest matches** starts again
without a cursor. There is no archive prefetch, idle polling or automatic retry.
A page replaces the displayed page, bounding memory even for a long archive.

**Recorded under current group** resolves a household-qualified room to its
current coordinator. It does not reconstruct historical group membership.
**All recorded groups** includes offline players and former groups, and works
without current speakers. A selected group that disappears stays selected and
visible; it is never silently replaced by an unscoped request. Changes to its
current grouping retire old continuation and replay authority until another
explicit search.

Each row retains source URI, timestamp and any available title, artist and
coordinator-room label. Missing metadata remains missing. The endpoint exposes
a recording-position cursor, not a persistent ID on each row; identical
records therefore remain separate occurrences with distinct observation tokens.
Full-width cursor strings remain exact, including values above JavaScript's
safe integer range. A record establishes an observed play, not a full listen.

Editing search text retires the old results immediately without a request.
Previous rows stay visible under their original displayed query, group and page
number while a new search is pending or fails. They cannot initiate replay.
A failed continuation retains the earlier page and offers **Retry failed page**,
which repeats only that exact read and cursor. A failed or unsupported archive
endpoint never falls back to searching the recent `/history` window.

## Lifecycle and concurrent reads

The action log and listening history have independent success times and errors.
At most two reads run in flight: the initial or refreshed action read and one
history page. Explicit history searches and page navigation do not reread the
action log. A failed action read leaves successfully loaded history available.

**Refresh activity and history** rereads the action log and the newest page of
the current history draft. Closing or backgrounding invalidates selection and
cancels reads; reopening waits for cancelled I/O to drain before another batch.
Refresh bursts coalesce to one following batch. Delayed replies from obsolete
drafts, groups or sessions cannot publish under a newer request.

## Review a recorded source for playback

Select a portable source, explicitly choose a current group and household, then
choose **Play now**, **Queue next**, or **Append to queue**. **Review in remote**
closes Activity and opens that destination's ordinary one-use command review.
Nothing is sent until its separate confirmation and fresh state checks succeed.
A changed destination invalidates the handoff instead of choosing another group.

Portable sources include canonical Spotify tracks, albums, playlists, artists,
shows and episodes, and ordinary HTTP(S) sources without embedded credentials
or fragments. Artist/show sources retain the existing bounded catalog selection
and queue review. Raw renderer URIs and old queue positions are never borrowed
from history to reconstruct playback. Unsupported sources remain inspectable.

Play can replace the destination's source and queue. Queue actions use the
existing daemon behavior without starting playback. History adds no independent
writer, speaker-command retry or new server endpoint. The daemon remains
authoritative for policy and concurrent device changes.

## Verification

Run:

`swift test --package-path apps/apple -Xswiftc -warnings-as-errors`

Existing `ActivityTests.swift` covers action/history isolation, bounded reads,
filter changes, cancellation, current-target selection and one-use playback
dispatch. It now supplies page responses to the production Activity model while
preserving the legacy `/history` client tests.

`ListeningHistoryTests.swift` adds archive request/response contracts, literal
query encoding, Unicode bounds, full-width cursors, duplicate occurrences,
explicit continuation, failed-read retry, stale draft and group rejection,
offline archive access, and the supported portable Spotify source kinds.

These new Swift tests have not been executed in the implementation environment:
the executor became unavailable before a Swift toolchain could be used.
The repository's native Apple workflow remains the package and Apple SDK gate.
Static review is not a Swift build, interactive device test, live daemon test,
physical-speaker acceptance or Tailscale test.
