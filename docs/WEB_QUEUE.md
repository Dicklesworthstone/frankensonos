# Queue management from the web remote

Open the daemon's existing web remote on loopback or through Tailscale Serve.
Every room card has a **Queue** section. The browser uses the same public JSON
API, caller identity, house policy and action log as the other control surfaces;
it never talks directly to a speaker or to Spotify.

## Browse and play

Opening **Queue** puts the entries first, with the visible position range,
current-entry shortcut, and refresh control above the list. **Find in queue**
and **Add music** expand when needed. **Position & range tools**, below the
list, contains numeric navigation, range selection, and precise move placement.
The controls retain their drafts and expanded state through a queue redraw.

Search results remain separate from queue order. Choosing **Show position**
opens the exact occurrence and collapses the search controls so the entry gets
focus; the collapsed search still reports its match count. Selections, including
entries on other pages, stay visible above the list. Error messages and move or
removal confirmations always appear outside the collapsible tools.

Opening a queue reads at most 25 entries. Previous/Next page and Refresh queue
read another snapshot; closed sections do not poll. The current queue position
is marked, and every entry shows its title and available artist/album metadata.
Pages are replaced rather than appended, so items from different revisions are
never combined into a single selection.

**Play** selects an existing entry without re-enqueueing it. The browser sends
both its exact renderer URI and the opaque revision returned with that page to
`POST /queue/play`. The server retains coordinator resolution, volume caps,
quiet hours and its playback undo behavior. A changed selection is refused,
not silently redirected to a different track at the same position.

The controller keeps that exact entry, queue revision and size, and original
group through its staged start. It checks them before selecting the source,
seeking and playing, including after volume preparation or a sleep-fade wait.
A room joining the group cannot become a newly accepted audience halfway
through the command. If the proof changes after source selection, the command
reports an uncertain partial result and stops the remaining writes; read the
current playback before choosing another action. Existing shuffle and repeat
settings are preserved.

Queue reads, searches, playback and range edits retain independently verified
speaker addresses when discovery is ahead of the topology's advertised
Locations. Selecting a grouped member also verifies its current coordinator;
the member's response cannot replace a discovered working address with an old
one. Address disagreements are resolved with bounded reads of the affected
group. Later checks retain those admitted endpoints and stop if a required
identity is unavailable or the group changes.

An accepted queue selection cancels an older sleep fade or announcement
continuation, so the older operation cannot pause or resume over the track you
just chose. If an older pause is already in progress, playback waits for it and
checks the queue and group again before starting. A selection already stale or
denied by house policy leaves the sleep timer alone. An ordinary future sleep
timer also remains armed after you choose another track.

## Add music

Expand **Add music** and paste a Spotify track, album, playlist, artist, episode
or show URI/link.
**Add to end** and **Queue next** call `POST /queue`; Spotify URI normalization and
validation remain in the shared server action. These buttons add entries, not
start playback. If the group is on a radio or another source, use an entry's
Play button to activate the queue. The server's result explains where the
addition went and whether the group is playing its queue.

For an ordered selection of cached tracks, open **Find music**, browse an album,
playlist or track page, and check up to ten entries. **Queue selected next** and
**Add selected to end** review and submit them together, preserving repeated
occurrences and current playback with one undo record. The same capability is
available in the Listening Room, CLI and MCP. See
[Ordered track selections](QUEUE_TRACK_SELECTIONS.md).

## Save a queue for later

Inside a room card's **Queue** section, choose **Save queue as playlist**. The
dialog reads that exact listening group's retained queue and shows its household,
entry count, and name before you choose **Create Sonos playlist**. This creates
a new native Sonos playlist; an existing playlist with the same name is never
replaced. You can save a retained queue while radio or another source plays.
Saving leaves playback, queue order, and the DJ unchanged.

The phone remote uses the same reviewed save model as the Listening Room.
Changing the group, replacing a room card, or receiving a queue invalidation
retires a pending review. **Read current queue** explicitly refreshes the original
group and queue when an observation expires; unopened controls do not poll.
The save shares the room's transport lane with other phone controls until its
request settles, even if you close the dialog or the cards are rebuilt.

After a confirmed save, **Browse saved playlists** opens that exact native
playlist in the source editor without starting playback. The handoff waits for
the original group and catalog to be checked again, and preserves an existing
source draft. Choose and review playback separately.

If a response is missing or unreadable, the request is never retried
automatically. **Check saved playlists** reads the original household's catalog
before another native save is allowed. A matching title is only an observation,
not proof that this request created it. The receipt and recovery remain
available under **Music & DJ → Save queues as Sonos playlists**, including after
selecting another household or losing the original room card. An ordinary
playback refresh does not clear this uncertainty.

## Remove a range

Select one entry, or up to 100 consecutive entries across pages, then
choose **Review removal**. The review lists the exact titles and first position.
**Cancel removal** sends nothing. **Remove permanently** calls
`POST /queue/remove` once with every selected renderer URI, in order, and that
page's revision. Repeated URIs remain repeated entries; titles are display-only.

**Removal cannot be undone.** Removing the current entry may advance or stop
playback. Removing an entry does not ban it from future DJ picks or stop the DJ.
Under **Position & range tools**, use **Read and select range** to capture a
longer block by its first and last positions, or keep selecting while browsing
adjacent pages of the same queue revision. A refresh, page change, edited
selection or rebuilt room card
invalidates the prior confirmation.

## Reorder without calculating positions

An entry's **Move…** menu offers earlier, later, after the current entry, start,
and end destinations. It always identifies that one occurrence, even if you
have other entries selected. The selection toolbar offers the same actions
for moving a contiguous block together. Touch and keyboard use the same
controls; Escape closes a row's menu and cancellation returns focus.

Every choice opens the existing move review. Only **Move entries** changes
queue order, with the exact renderer URIs and revision. Moving does not start
playback. Unavailable destinations are disabled; arbitrary numeric placement
remains available. See [queue movement](QUEUE_MOVES.md) for destination and
conflict behavior.

## Conflicts and uncertainty

The browser does not parse or manufacture queue revisions. A daemon which omits
them remains browsable but is read-only in this panel. These revisions are
observations, not locks or persistent device identities across a reboot.

While a write is pending, the panel cannot send another write. Failure or an
unreadable acknowledgement discards the selection and requires an explicit
Refresh queue before another attempt. There is no automatic write retry or
fallback to an unguarded endpoint. After an acknowledged success, only a read
refresh runs automatically. Deleting the last entries on a page returns to a
remaining page. Metadata is inserted as text, never as markup or a link.

## Checks

`node --test scripts/test-remote-queue.cjs` executes the shipped controller code
using Node's built-in test runner, without installing JavaScript packages. The
suite covers paging, exact identities/revisions, stale asynchronous reads,
disposal, single-dispatch writes, malformed responses, review/cancel behavior,
contiguous removal, duplicate URIs, and Spotify queue additions. The Linux
workspace workflow runs it before the Rust gates.

`node --test scripts/test-playlist-save-remote.cjs` covers the phone save adapter
and mounted shared dialog: exact household destinations, single-dispatch writes,
shared transport ownership, invalidated reviews, retained uncertain receipts,
original-catalog recovery, explicit freshness renewal, and read-only source
handoff with draft preservation. The shared native-save model, panel, and store
suites also run in the Linux workspace workflow.

Chromium DOM checks with mocked API responses cover phone/desktop rendering,
keyboard focus, read-play-conflict, review/cancel/remove, and Spotify queueing.
These checks do not prove Rust HTTP integration or physical-Sonos behavior;
the workspace/simulator and hardware checks remain separate gates.

The optional `scripts/test-remote-queue-reorder-browser.cjs` check covers the
shipped queue UI at 320, 390, 768, and 1440 pixels in both themes, including
search, paging, off-page selections, disclosure state, retained drafts, keyboard
focus, review and visible error states. Set `FSONOS_QUEUE_CHROMIUM` to a Chromium
executable and make Playwright available to run it. Ordinary Node test runs skip
this browser-only check when the executable is not supplied.
