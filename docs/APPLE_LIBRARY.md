# Native collection browsing

Open **Music → Library** in the iPhone, iPad or Mac app. The collection browser
reads the daemon's existing `GET /library/browse` cache. Albums use an adaptive
native grid; playlists and tracks use lists. Filters are debounced. The separate
search mode keeps the fuzzy library and household-favorites search available.

Browsing requires a reachable daemon and cache, not a selected speaker or an
active Spotify connection. It does not start playback, discover speakers or
initiate a sync. Manage sign-in and explicit imports in **House → Spotify &
library**. An unavailable cache is an error, not an empty collection.

## Albums and whole recordings

Opening an album clears the title filter and shows its cached tracks in the
server's disc/track order. Back to albums restores the previous listing and
filter. Counts are labelled **cached tracks**: a liked movement is not proof
that the cache contains the complete recording. Cached rows can also include
retired or taste-derived music, not just current account saves.

**Play album** and **Queue album** use the full album URI, never an invented
batch assembled from its partial cached tracks. An individual track action uses
that exact track URI. Playlist membership is not inferred from the track cache.
Category symbols are placeholders, not claimed album artwork. Accessibility
text sizes use one album column without truncating album names or performers.

## Reviewed playback, not another command implementation

Play now, Queue next and Add to end produce existing native commands and enter
`RemoteModel.prepare(_:in:)`. The command review still owns fresh preflight,
explicit confirmation, policy-authoritative execution and uncertain outcomes.
Queue commands do not send an additional Play or Resume command.

Each row or menu captures its displayed household-qualified destination. If the
selected group changes before a retained menu is used, the action is refused
instead of silently following the new room. The catalog selection also expires
when its accepted page changes. This is client coordination, not an atomic
reservation against another controller.

Each page holds at most 50 items. Pages from different opaque cache revisions
are never combined; a revision change requires an explicit first-page refresh.
Only one read runs, and rapid changes coalesce to the latest navigation intent.
Suspension cancels unsent work and rejects old replies. Failed reads retain an
explicitly stale observation, with its original time and no actionable rows.

## An ordered selection for one or more listening groups

In **Music → Library**, use the add-to-selection button beside a cached track, or
**Add to selected tracks** inside a cached playlist. Browse another album,
filter or page to add music from a different listing. The list follows the
order you choose. Each row’s menu can move it earlier or later, repeat it or
remove that occurrence. The draft holds up to ten occurrences, including repeats.

Keep **Selected group** to use the group chosen above. For several groups,
choose **Rooms or saved room set** and enter a saved alias, `everywhere`,
`all@S1`, or `all@S2`. Open **Play or queue selected tracks**. **Play now**
replaces each destination's queue and starts the first selection. **Queue next**
inserts after its current queue track (or appends when another source is
active). **Add to end of queue** appends in order. Both queue actions keep
playback in its current state.

The review lists every track with its source and original collection. Preparing
and confirming each reread the retained cache pages, group and destination
queue. Repeats share the source read. A confirmed single-group request carries the
ordered occurrences and the queue revision. Changed source pages or queues
require a new review. A lost or inconsistent reply leaves the outcome
uncertain. For a room set, review each resolved group, current source and queue. Confirmation
rereads all of them and sends one request carrying the audience revision.
Each group keeps its members and uses its own household's Spotify link. A
partial result identifies the affected groups. Closing the browser or
backgrounding the app clears the local draft.

## Create a saved Sonos playlist from selected tracks

Build the same ordered selection, choose a room in the destination household,
then choose **Create Sonos playlist**. Name the playlist and review the complete
track order before confirming. Repeated selections remain repeated saved
occurrences. This also works when the household has no saved playlists yet.
The selected room determines the household for this catalog change; the
room-set field above it only controls the playback actions.

The app creates the playlist directly from these cached sources. It does not
stage them in a playing queue, require queue reads, or start playback. Playback,
loaded queues, volume and the DJ continue as they are. Equal playlist titles
create separate native IDs. To save the current retained queue instead, use
**Up next → Save queue as playlist**.

Preparing and confirming each reread the retained source pages, the original
group and its saved catalog. A changed source or destination requires another
review. The confirmation uses the same one-use command lane as other native
actions. The successful result names the new native ID and confirms every
selected occurrence in order. A log-write warning does not undo a confirmed
creation or invite another request.

Creation can stop after saving only part of the selection. The app preserves
the daemon's reported native ID and confirmed count in the outcome, along with
the full requested order. A lost or inconsistent reply remains uncertain. It
does not retry creation, continue the remaining tracks, or delete a possible
partial playlist. Choose **Check original household's saved playlists** before
another catalog change. That read can show newly observed native IDs, but it
does not prove which request created them or whether the whole selection was
saved. Inspect the exact ID reported in the outcome; a matching title is not
proof of ownership.

Submitted results and their requested order remain attached to the original
household after closing the sheet, choosing another room or backgrounding the
app. The local basket is cleared after confirmed creation or successful
explicit catalog recovery. Its connection-owned outcome remains available
through **Inspect playlist result** until dismissed.

## Validation

Run `swift test --package-path apps/apple --filter LibraryCatalog
-Xswiftc -warnings-as-errors` as one command. The catalog tests exercise the
production page decoder, read lifecycle, album navigation and stale selections.
`LibraryCatalogClientTests` exercises the real daemon client using a controlled
transport, exact GET query escaping, whole-album commands, household-qualified
payloads and recovery after an invalid album filter. No live account or speaker
is used. The existing Apple workflow builds both native products and launches
the iPhone connection screen; that launch does not validate a connected library
screen, VoiceOver interactions or physical Sonos playback.

The selected-track creation and existing playlist/selection regressions run
with:

```sh
swift test --package-path apps/apple --filter 'NativePlaylistCreation|NativePlaylistManagement|CachedTrackSelection' -Xswiftc -warnings-as-errors
```

These use the real command-review actor and HTTP client with a controlled
transport. They cover empty and equal-title catalogs, ordered repeats, metadata
normalization, exact creation payloads, source/catalog/group changes, shared
write ownership, uncertain and partial replies, original-household read-back,
and late results across native view lifecycle changes.
