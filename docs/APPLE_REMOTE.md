# Native iPhone, iPad and Mac remote

`FrankenSonosRemote` is a SwiftUI application for iOS/iPadOS 17 and macOS 14
over the existing daemon API. The iOS app and Mac executable use the same
application sources and the local `FrankenSonosKit` package, including one
command-review model and live-state connection. Its connection screen accepts
an HTTPS daemon origin, including your Tailscale Serve origin. Local HTTP
requires an explicit toggle and the same local-address validation as
`DaemonClient`. Only that origin and toggle are saved in the app's preferences.
A saved valid daemon address reconnects automatically on launch by reading
state; opening the app never starts music or replays a previous command.

## Run on an iPhone or iPad

Open the checked-in app project with Xcode 16 or later:

```sh
open apps/apple/FrankenSonosRemote.xcodeproj
```

Choose the **FrankenSonos-iOS** scheme and an iPhone or iPad simulator, then
Run. The app target links the `FrankenSonosKit` product from `apps/apple`;
there is no second copy of the networking or control code to synchronize.
No project generator or third-party package dependency is needed.

To install on your own iPhone or iPad, select it as the run destination and
choose your Apple development team under the app target's **Signing &
Capabilities**. Xcode manages the development provisioning. Keep your signing
team and provisioning files local. On your device, connect to the same tailnet
as the daemon and enter its Tailscale Serve HTTPS origin. A simulator's
`localhost` means the Mac running the simulator; on a physical phone it means
the phone itself.

For an unsigned simulator build from the repository root:

```sh
xcodebuild -project apps/apple/FrankenSonosRemote.xcodeproj \
  -scheme FrankenSonos-iOS -configuration Debug \
  -destination 'generic/platform=iOS Simulator' \
  -derivedDataPath apps/apple/.build/ios \
  CODE_SIGNING_ALLOWED=NO SWIFT_SUPPRESS_WARNINGS=NO \
  SWIFT_TREAT_WARNINGS_AS_ERRORS=YES build
```

The resulting app is
`apps/apple/.build/ios/Build/Products/Debug-iphonesimulator/FrankenSonos.app`.
It is a simulator build; device installation uses Xcode development signing.
The checked-in icon and adaptive launch background are included in the app.
The app supports portrait, landscape and iPad resizing, and uses the system's
light or dark appearance.

## Run on a Mac

With Swift 6 and macOS 14 or later, from the repository root:

```sh
swift run --package-path apps/apple FrankenSonosRemote
```

For a standalone local application bundle:

```sh
bash apps/apple/package-remote.sh
open apps/apple/.build/FrankenSonosRemote.app
```

Packaging refuses an existing destination rather than deleting it. Supply a
new bundle path as the script's first argument for another build. The bundle is
ad-hoc signed, not Developer ID signed or notarized. It declares why it accesses
the local network and permits local networking through App Transport Security;
the client still rejects public HTTP, embedded credentials and redirects. No
system-wide security setting is changed.

The **Native Apple remotes** workflow tests the full Swift package on a macOS
runner and packages the Mac product in release mode. Its independent iOS job
builds the actual app target with Apple SDKs and warnings as errors, launches
its connection screen on an available iPhone simulator, and saves a screenshot,
the simulator app and the Xcode result bundle. The connection screen needs no
daemon or speaker. These jobs run independently of the Rust release build.

### Local network access

Both app bundles declare the reason for local network access. Their App
Transport Security settings permit local names and the same loopback/private
IPv4 ranges accepted by `DaemonEndpoint`, plus IPv6 loopback. This lets the
explicit local HTTP choice work on iOS 17 and macOS 14, where numeric hosts
require [address or CIDR exceptions](https://developer.apple.com/documentation/bundleresources/information-property-list/nsapptransportsecurity/nsallowslocalnetworking).
Public HTTP remains rejected by the client; HTTPS is the tailnet connection
path. No multicast entitlement is required because discovery stays on the
daemon and the app connects to the origin you provide.

## What the screen connects

The app has four destinations: **Listen** for artwork, playback and room levels;
**Music** for favorites, saved Sonos playlists, saved-library browsing/search,
Spotify online search and the queue; **Your DJ** for the current
whole work, explanations and steering; and **House** for scenes, sleep timers,
schedules, grouping, Spotify setup and activity. A mini player remains above the
tab bar while browsing. The Mac keeps a room sidebar; the iPhone and iPad use a
searchable room chooser. Both retain household names when room names overlap.

Artwork loads through the selected daemon's art endpoint. Playback progress uses
the selected room's own observation timestamp, so an unrelated room update cannot
reset its clock. The estimate stops advancing when the connection is stale and
unknown durations remain explicit. Seek and volume sliders build a draft; the
app presents the existing command review before sending any change. Reviews
scroll independently of their persistent confirmation controls on small screens.

The full player, mini player and room list display an explicit Sonos
`ERROR_OCCURRED` report as a playback error. Missing reports remain unknown,
and the progress estimate stops advancing while the renderer reports that error.
Playback reviews also retire when the renderer status changes.

Rooms are grouped by household. Selection anchors to a household-qualified room
and follows its group if a coordinator changes. The screen shows playback,
reported track details, member levels and mute, group levels, unavailable-room
errors, and the freshness and time of the last house observation.

Playback controls include pause/resume, previous/next and absolute seeking when
a source reports a seekable duration and position. Sliders choose targets only;
they never send while dragged. Grouping menus join or separate rooms, group a
household, move playback, or request a cross-household replay with the existing
backend's semantics (not synchronized playback).

The queue is paged in groups of 25. Playing, removing or moving an entry carries
its exact URI and revision through fresh preflight and the daemon's native queue
checks. Each entry's menu can move that queued copy earlier, later, after the
current entry, to the start or to the end. Review names the original occurrence
and resulting position; a changed queue or current-entry destination requires a
new review. Native reordering preserves the playing source and does not start or
restart music. Queue moves and removals cannot be undone.
Pages are not concatenated across revisions. A missing revision leaves
the page readable but not editable. Source URIs and library results can be
played, queued next or appended; adding to the queue does not start playback.
Favorites are read from the selected household and reviewed by their stable ID.

**Music → Favorites → Save current track or station** creates a My Sonos
favorite from the selected group's actual current source. Enter a title, then
review the source title, kind and description together with its household and
group. The source revision is read again at confirmation. A track changing
while the review is open requires a new review; saving one track does not save
the entire queue. Native playback metadata stays on the daemon.

Each favorite's menu also offers **Rename favorite** and **Remove favorite**,
including saved stations and entries that cannot currently be played. Review
inspects the exact household-local `FV:2/` identity and native revision. Equal
titles remain distinct entries. Removing a favorite affects the saved catalog;
already playing or queued music continues. These catalog edits are not undoable.

Favorite authoring shares the command lane used by playback, saved playlists,
scenes, schedules and undo. A confirmed result identifies the native favorite;
a lost or malformed response stays uncertain and is never resent. Its result
remains available after closing the sheet, changing rooms or suspending the app.
**Check original household** reads the original catalog, even after that room
joins another group, before another favorite edit is allowed. A matching title
or an absent ID is a present observation, not confirmation of a lost reply.
Confirmed changes refresh the open favorites or combined library panel.

**Music → Sonos** lists the playlists saved in the selected S1 or S2 household,
independently of Spotify Web API sign-in. **Read tracks** opens ordered pages of
50 entries; continuation retains the native playlist ID and observed revision.
Repeated tracks keep their original positions, and unavailable metadata stays
unknown. Reading the catalog or its tracks does not change playback.

**Play now** replaces the group's queue with the saved playlist and starts it.
**Queue next** and **Add to end of queue** insert silently. All three use the
shared command review, rechecking the exact catalog ID/title, destination group
and queue before a single submission. A cancelled preflight sends nothing; lost
or unreadable acknowledgements remain uncertain and are not replayed. Whole
playlist actions load its current full contents: a track preview does not lock
the saved playlist against edits by another controller. **Play now** offers
bounded queue undo when the daemon can retain and verify the complete original
queue; inspect the result and action history.

The track preview also builds a selection of **one to ten saved occurrences**.
Add entries across pages, move them earlier or later, remove them, or repeat an
entry deliberately. Original playlist positions distinguish equal tracks.
**Review selected tracks** offers Play now, Queue next and Add to end of queue;
selecting one entry uses the same flow. Play now replaces the queue in the chosen
order with shuffle and repeat off. Queue additions leave playback unchanged.

Selection reviews reread every selected native page and the destination queue.
Confirmation checks them again, then sends one request containing the original
playlist positions, saved-contents revision and reviewed destination revision.
A changed catalog, selected occurrence, queue or group needs a new review.
Same-revision paging preserves the selection; refresh, a household change,
catalog failure or suspension clears it. A consumed confirmation clears the
selection before dispatch, and a lost acknowledgement is never replayed.

Native regression sources cover both households, all three actions, changed
catalogs and queues, bounded paging, cross-page ordered selections and repeats,
cancellation, uncertain acknowledgements, and delayed reads after changing
rooms or closing the preview. Local execution
of these additions was unavailable because this environment has no Swift
toolchain; the Native Apple remotes workflow builds and tests them on Apple SDKs.

**Music → Line-in** reads the physical inputs advertised in the selected
household. Each row retains the exact player UUID alongside its room and input
name, including bonded secondary inputs. Unreadable players appear separately;
capability does not imply a connected cable or an incoming signal. **Play now**
enters the shared command review, rechecking the selected input and destination
before one submission. It keeps the existing queue and applies the daemon's
playback policy, volume caps and undo behavior. Changed inputs or groups need a
new review; cancelled reads, household changes and uncertain replies cannot
revive or replay a command. See [Native line-in](LINE_IN.md).

The custom scene composer also offers **Physical line-in** for a declared group.
Choose its leading room, read that household's inputs, and select the exact jack.
**Play** starts it when the scene is recalled; **Prepare silently** selects it
without starting playback. The saved scene retains the physical player and
household, so later room or input label changes cannot redirect it. The input
and destination are rechecked during review and before the single scene save.
The same saved definition can be used in routines; recall probes input readiness
before regrouping or changing sound. Saving the definition leaves playback alone.

**Up next → Copy to rooms…** builds an ordered selection from live queue pages or
search results. Keep up to ten occurrences, including deliberate repeats, then
choose a destination room, saved alias or every group in the source household.
The review shows each destination's current playback and queue before **Play now**,
**Queue next** or **Add to end of queue**. The source is checked independently,
including when excluded from the destinations. Partial and uncertain outcomes
remain attached to the original groups. See [Copy queue selections](QUEUE_SELECTION.md)
for source revisions, destination checks and queue behavior.

Source insertions also retain a bounded destination queue observation during
review and compare it again before confirmation: revision, entry count and the
first entry's exact URI. Queue-next and artist/show queue replacement additionally
retain the playing occurrence. Appending permits normal playback advancement.
A changed or unreadable queue consumes the review without sending the command.
These reads use one queue entry, not a complete queue download; the daemon still
owns the final device checks.

**Shuffle & repeat** in Up next reads the selected group's playback order and
offers a reviewed change. Native controls distinguish shuffle, repeat-all and
repeat-one, including the daemon's DJ-aware behavior for whole works. These
settings share playback's command gate and are reread at confirmation; missing
or changed observations do not become assumed defaults.

The library browser opens saved albums, tracks and playlists without requiring
a selected or reachable speaker. Album cards open their saved track lists;
filters and pagination stay tied to one cache revision. A changed cache requires
a fresh listing before selection, so old rows cannot silently become new music.
Play, queue next and append all use the selected household/group's existing
command review. Album playback uses the full album source; the displayed track
list describes cached coverage, not a promise that every album track is saved.
**Search all** keeps the combined cached-library and household-favorites search.
**Spotify online** searches beyond saved music. Choose tracks, albums, artists,
playlists, shows or episodes, enter a query and press **Search Spotify**. The app
reads a bounded first page only when requested; searching does not need a selected
speaker. Results show their query, category and observation time. Editing the
query/category, cancelling, leaving the view or suspending the app retires the
result selection, so a delayed response cannot replace a newer draft.

Each current result offers **Play now**, **Queue next** and **Add to end of queue**.
Choosing one enters the shared command review with the exact returned source
and explicitly selected household/group. It sends no playback command until
confirmation, and confirmation never searches again to choose a different
result. Artist playback selects up to ten tracks; show playback selects up to
ten available episodes in the provider's returned order. Their review explains
queue replacement and the lack of ordinary queue undo. See
`docs/SPOTIFY_SEARCH.md` for provider bounds and account requirements.

Spotify sign-in and library synchronization are available from **House**.
When the selected daemon has no Spotify app configured, **Spotify & Library**
shows its exact registered return address and an app-settings link. Register
that address with your Spotify app, enter its public 32-character Client ID,
then choose **Save Spotify app**. The app saves the initial configuration on
that daemon; sign-in and its library worker become available without restarting
the daemon. No client secret is requested. **Begin Spotify sign-in** and
**Open Spotify in browser** remain separate, explicit actions.

The client rechecks the daemon's current setup before saving. It preserves the
public Client ID draft through validation errors, refused or uncertain saves,
panel closing and app suspension while that daemon connection remains open.
Sent writes are never automatically repeated; **Refresh status** observes the
current configuration. Existing app replacement remains a host-side operation.
Older daemons that omit the `configured` status field retain the existing
sign-in flow. Callback addresses containing one-time authorization codes are
cleared separately and are never stored with the public app draft.

Eight added Swift regression tests cover legacy and first-run status, exact
configuration requests, invalid Client IDs, configuration through sign-in on
the same model, changed preflight state, uncertain acknowledgements, retained
drafts and cancellation/serialization. These tests have been reviewed but not
executed in this development session because the environment has no Swift
toolchain; native build and test verification still requires the Apple workflow
or a Swift-capable host.

The DJ panel shows its current whole work, the upcoming works and the reason for
its choice. It connects start, stop, whole-work skip, like/dislike, timed mood
steering and clearing steering. Failure to read the mood catalog does not erase
an otherwise valid running DJ observation. Favorites, queue, DJ and library
reads have local errors; a failed panel does not prevent a fresh playback review
on a reachable room. Panels refresh on selection, explicit refresh, relevant
live-state transitions and completed commands; they are observations, not an
independent event log.

Both the DJ direction editor and rehearsal editor offer **Keep selection filters
strict**. Strict directions created on any surface can be read, edited, cleared,
saved in scenes and routines, or copied from a rehearsal without losing that
setting. A strict mood remains strict when the session's own toggle is off.
Turning strictness off restores the existing adaptive selection behavior for
that session; queued music and standing taste preferences retain their existing
behavior. Reviews detect an intervening strictness change before sending a write.

Native Sonos favorites and saved playlists follow household-scoped
`catalog.changed` events. Affected open catalogs and scene favorite choices
refresh after coalescing an event burst; closed and unrelated views stay lazy.
An open saved-playlist contents preview and its selected occurrences retire
when that household's playlist catalog changes. The app returns to the current
catalog directory; explicitly reopen the playlist to inspect its fresh contents
before selecting tracks again.

Unsent native-source, favorite-management and playlist-management reviews retire immediately, and
obsolete catalog responses cannot restore a retired selection. Already-sent
changes retain their original receipts. A later event also retires an earlier
recovery observation, so an uncertain save, rename or removal requires another
explicit read of its original household before another catalog change, including
one being prepared in a different household. Events never acknowledge or repeat
a mutation.

Regression sources cover renderer status, catalog scope, coalescing, stale reads
and reviews, retained receipts, and original-household recovery. Execution of
these additions remains unverified after the validation environment disconnected
during the native test run; no Apple SDK build or device pass is claimed here.

The Scenes panel captures the current house, creates custom definitions, reviews
replacement and deletion, and applies stored house settings with optional fades.
The guided composer offers exact household-qualified groups, searchable favorites,
music links, DJ moods, playback settings, room levels and mutes. Unsent drafts
survive cancelled reviews and navigation. Browsing and deletion work without a
selected speaker. Custom replacement starts a new definition, preserving captured
renderer metadata by avoiding an unsafe DTO-to-PUT editing round trip. Apply
results retain failed steps, skipped rooms and policy notes. See
`docs/APPLE_SCENES.md` in the repository.

The Sleep panel reads the selected group's timer and supports setting a new
one, extending its existing deadline, and cancelling it. It distinguishes daemon
fades from speaker-only timers. The displayed countdown is an estimate, not an
acknowledgement that playback paused. Timers continue on the daemon/speaker when
the remote closes; no offline command queue or local alarm is created. See
`docs/APPLE_SLEEP.md` in the repository.

The Schedules panel creates weekly or explicit-offset one-time schedules for
DJ starts, faded pauses, room volumes and saved scenes. It also lists, pauses,
resumes and removes existing definitions, including when speakers cannot be
read. Draft targets are explicit, never borrowed from a changing playback
selection. The daemon owns run times, persistence and creator permissions; the
remote adds no scheduler. See `docs/APPLE_SCHEDULES.md` in the repository.

The **Spotify & Library** panel opens daemon sign-in and cache refresh without
a selected speaker. Browser consent is opened explicitly, completion is sent
once, and credentials stay on the daemon. Cached sign-in, job acknowledgement,
completed imports and missing-data notes are shown separately. The setup panel
owns no playback commands; its pending-job observations are GET-only. See
`docs/APPLE_SPOTIFY.md` in the repository.

The **Activity** panel keeps action history and listening history available,
including filtering and observed-state freshness. A historical play can be
selected for replay or queueing into an explicitly chosen current group;
playback still goes through the ordinary command review. Historical room names
never silently choose the destination, and browsing history sends no playback
commands.

Activity also offers **Review available undo** for the daemon connection's
authenticated caller. It does not infer eligibility from log rows or use the
selected room or history filters to choose the target. Review shows the original
action, caller, time and result before any restore request. Confirmation rereads
the exact candidate and sends its full-width ID once to `/undo/checked`; the
daemon controls eligibility, affected rooms, policy and intervening-state checks.
Partial restores retain every reported failure. An uncertain response is never
retried, and a late receipt stays associated with its original action across
room changes or suspension. Undo remains usable without a selected speaker.

## Commands and lifetime

Playback, schedule and undo mutations go through `RemoteModel` and
`CommandReviewSession`: read, show a one-use review, explicitly confirm, read
again, then dispatch once. Spotify account/cache operations use an independent
single-shot setup worker and never send speaker commands.
The confirmation shows the source household, group, requested target or URI,
current playback, and the relevant favorite or DJ selection. Room and group
levels, queue entries, playback identity, DJ steering, and affected group layouts
are checked according to the command. Clock progress alone does not invalidate
a seek. These client checks are not atomic reservations against other controllers;
the daemon remains authoritative for policy and device operations.

A double confirmation cannot dispatch twice. Changing rooms or suspending the
window cancels an unsent review and fences delayed reads. A cancelled operation
keeps its slot until it drains, so a new command cannot race it. A sent command
is not undone by cancellation. Its receipt or uncertain-outcome message stays
attributed to the original target, including the actual member for a room-level
change, even when the selection changes. Refresh never turns an uncertain write
into a confirmed success and never replays it. Disconnect is disabled while a
confirmation is in progress; closing the application can still lose an in-flight
receipt, and the application does not persist or retry that command on restart.

The existing `LiveHouse` owns reconnects, event coalescing and background/foreground
state. A stale display is explicitly marked; any new action must pass fresh
command reads. Queue and other panel requests are separately cancellation-fenced.
One main-actor UI adapter observes `RemoteModel`; the controller itself has no
SwiftUI, Combine or Observation runtime dependency.

## Verification and remaining acceptance

```sh
swift test --package-path apps/apple -Xswiftc -warnings-as-errors
swift build --package-path apps/apple --product FrankenSonosRemote -Xswiftc -warnings-as-errors
xcodebuild -project apps/apple/FrankenSonosRemote.xcodeproj \
  -scheme FrankenSonos-iOS -configuration Debug \
  -destination 'generic/platform=iOS Simulator' \
  CODE_SIGNING_ALLOWED=NO SWIFT_SUPPRESS_WARNINGS=NO \
  SWIFT_TREAT_WARNINGS_AS_ERRORS=YES build
```

Nineteen command-session tests and thirteen screen-controller tests execute the
production client, session actors and screen model through controlled transports.
They include positive playback, member-volume, queue-removal, favorite and DJ
feedback commands, as well as changed identities, cancelled preflight, slow writes,
late acknowledgements (including topology events before a grouping reply),
duplicate confirms, failed panels, and suspended/stopped
sessions. The two client regressions were also reproduced against the original
source: real feedback was incorrectly decoded as an Outcome, and cancellation
inside the final topology read could still send a POST.

The scene and sleep workflows add twelve scene tests and twenty-two sleep tests
using the production codecs, command actors and screen controller with controlled
daemon responses. They also run in the full package on the native Mac workflow.

Schedules add twenty-one client/command tests and seventeen form/screen tests.
These cover all four action types, store management without speaker reads,
house-local and offset-explicit times, shared playback command locking, cancelled
reads, and uncertain acknowledgements that must not be replayed. Schedule-list
observations are not evidence that a scheduled action actually ran.

Native catalog-search regressions exercise all six source kinds and all three
play/queue actions through the production client and one-use command session.
They also cover cancelled and delayed reads, stale result selection, changed
destination groups, malformed metadata and lost write acknowledgements.
Source-queue review tests cover changed revisions/counts/entries, empty queues,
append versus queue-next playback advancement, cancellation and no replay.
These are test sources; the implementation session's Swift build was interrupted
before completion, so a completed native test or SDK build is not claimed here.

Spotify setup adds twenty-eight client/workflow tests for read-only consent,
callback binding, explicit browser opening, partial imports, read isolation,
lifecycle cancellation and uncertain requests without replay. They use synthetic
daemon replies, not a real Spotify account grant.

Local Linux execution does not validate SwiftUI rendering, Apple application
launch, Apple URLSession streaming, Tailscale reachability or physical Sonos.
The Apple workflow's app builds and iPhone connection-screen launch cover the
SDK and packaging boundaries; connected playback and visual acceptance on
physical devices remain separate checks. This remote does not yet expose every
daemon feature: announcements, EQ and lossless editing of captured scene sources
remain outside the native UI. App Store/TestFlight distribution is not configured.
