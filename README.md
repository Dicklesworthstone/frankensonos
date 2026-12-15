<div align="center">

# FrankenSonos

<img src="frankensonos_illustration.webp" alt="FrankenSonos illustration" width="900">

**Your Sonos, your way. Command your speakers from anywhere in the world, as
long as you're on your Tailscale tailnet.** A memory-safe Rust controller and
daemon for the Sonos speakers you already own: one binary that runs the whole
house from the terminal, an HTTP API, or any AI agent that speaks MCP.

![status: pre-release](https://img.shields.io/badge/status-pre--release-orange)
![language: Rust 2024](https://img.shields.io/badge/Rust-2024%20(nightly)-dea584)
![license: MIT + rider](https://img.shields.io/badge/license-MIT%20%2B%20OpenAI%2FAnthropic%20rider-blue)
![interfaces: CLI · HTTP · MCP](https://img.shields.io/badge/interfaces-CLI%20%C2%B7%20HTTP%20%C2%B7%20MCP-7b4bff)
![networks: S1 + S2](https://img.shields.io/badge/Sonos-S1%20%2B%20S2-111)

</div>

> **Status: pre-release (before `0.1.0`).** Features have protocol, unit and
> end-to-end regression tests using `fsonos-sim`, a virtual
> Sonos house (an S1 and an S2 household speaking SOAP and GENA on loopback,
> checked against scrubbed captures of real players). The daemon also runs a
> real two-household house, S1 and S2, where discovery, grouping, volume,
> favorites, Spotify rendering and announcements have run on real players,
> and `fsonos selftest` checks yours without changing anything you can hear.
> There is no real-hardware CI yet, and interfaces may still change before
> `0.1.0`.

---

## Why FrankenSonos

Sonos hardware is excellent and lasts for years; the software around it is
where it falls short. The app loses speakers, grouping fights you, automation
is out of reach, the legacy S1 line is frozen while S2 moves on without it, and
the Spotify Web API cannot start playback on a Sonos at all.

FrankenSonos talks to your speakers directly, over the local protocols they
already speak (SSDP discovery, UPnP/SOAP on port 1400, GENA events), and turns
the whole house, both generations at once, into something you and your agents
can drive:

- **From anywhere on your tailnet.** `fsonos serve` serves its HTTP API on
  loopback and your Tailscale addresses for both HTTP and MCP, and `fsonos tailscale
  setup` puts HTTPS in front of both with Tailscale Serve. Your phone in another city, an agent on a cloud VM,
  a laptop at work: if it is on your tailnet, it runs your house (the CLI
  there too: `FSONOS_DAEMON_URL=https://<mac>.<tailnet>.ts.net fsonos pause
  Kitchen`). Nothing is
  exposed to the public internet, Funnel is never used, and the speakers never
  leave your LAN.
- **Built for agents, with guardrails.** Every surface (CLI, HTTP, MCP) goes
  through one control path: the house policy (per-room volume caps, quiet
  hours, per-client tool allowlists), an action log of who did what, and undo.
  The volume caps and quiet hours bind the agent surfaces; the local CLI is
  trusted and runs uncapped by default (set `[clients.cli] capped = true` to
  cap it too). The caps hold for music an agent starts as well as for the
  volumes it sets: a play, a resume, a DJ start or skip, or an unmute first
  brings a room left loud down to its cap, and one whose level can't be read
  is not started. The DJ restarting a group on its own is held to them too,
  as client `dj` (`[clients.dj]`) and as whoever started it. Hand the house to an agent without it playing volume
  80 at 2 a.m.
- **A DJ that plays what you like.** It plays from your own Spotify likes and
  saves, in whatever genres they span (pop, jazz, hip-hop, soundtracks,
  classical), puts your own steering ahead of anything it infers, follows mood
  and time of day, spreads a set across artists, explains every pick, and
  keeps learning from your likes, dislikes, early skips and full listens.
  Classical works play whole, every movement in order. Standing preferences of
  your own — favored and avoided genres, artists and eras, a default energy,
  explicit tracks, pins and bans — override what it infers, on the CLI, HTTP
  and MCP.
- **One memory-safe binary.** Pure Rust 2024 with `#![forbid(unsafe_code)]`,
  on an owned async stack (no Tokio, no reqwest). Nothing is installed on the
  speakers and nothing about them is changed.

## What it does

| Area | What you get |
|---|---|
| **Discovery & topology** | [Parallel SSDP and scoped mDNS discovery](docs/DNS_DISCOVERY.md) for every player of both S1 and S2 households, its zone group and coordinator. Rooms resolve by name, `Room@S1` / `Room@S2`, your own aliases (`fsonos rooms alias add downstairs Kitchen "Living Room"`), `here` (your default room, `[defaults] room` in `aliases.toml`), or `all` / `everywhere`. [Manage saved aliases and defaults](docs/ROOM_CONFIGURATION.md) on the selected daemon from the phone, dashboard, CLI, HTTP or MCP |
| **Play and queue across rooms** | Start a source link, favorite, saved Sonos playlist or ordered track selection in every existing group selected by an alias, `all` or `everywhere`; `all@S1` / `all@S2` selects one household. `--next` and `--queue` add it without changing playback and return each group's confirmed insertion range. Grouped rooms act once, each household supplies its own source metadata, and an artist/show selection is resolved once for the whole request. Groups remain independent. Phone and desktop source players and cached-library baskets review the complete target and every returned result. CLI, HTTP, MCP and browser requests share one action log and undo boundary; see [Multi-room playback](docs/MULTI_ROOM_PLAYBACK.md) for partial receipts and source-specific limits |
| **Control** | Play a Spotify link (a track, album, playlist, artist, episode or show), a source URI, a Sonos favorite or a library search (your tracks, saved albums and playlists), or add a Spotify link to the queue instead, next or at the end (`fsonos play Kitchen <link> --next`); seek within a track (`fsonos seek Kitchen +30`, `0` starts it over); play a track already on the queue where it is (`fsonos queue-play Kitchen 5`); set the queue's shuffle/repeat mode (`fsonos play-mode Kitchen SHUFFLE_NOREPEAT --expected-mode NORMAL`, or the web remote's Shuffle & repeat panel); [crossfade between queue tracks](docs/CROSSFADE.md) (`fsonos crossfade Kitchen on --expected-enabled off`), with live state and captured-scene restoration; pause, resume, next, previous; room or group volume (set or ±N); mute; ungroup — these on one room, an alias or `everywhere` at once (`fsonos pause everywhere`; `fsonos ungroup everywhere` breaks every group up), logged and undone as one action; fades on demand (`fsonos volume Kitchen 20 --fade 10s` ramps, `--fade auto` lets each speaker ramp itself at its own pace, `fsonos pause Den --fade 30s` fades out first); group; a room's tone, bass, treble and loudness (`fsonos eq Kitchen --bass 2`); **move** the music to another room (handing the group over, or `--copy` across households); **party** mode for a whole household. Group commands always go to the group's coordinator |
| **Live state** | GENA subscriptions keep a live model of every zone (transport, track, volume, shuffle and repeat), so reads need no polling, and `GET /events` streams the changes as server-sent events (`fsonos events` prints them as they happen); `fsonos queue Kitchen` lists what is queued and what plays; both browser queue views offer **Copy selected to rooms…** to [copy 1–10 native occurrences](docs/QUEUE_SELECTION.md), reorder or repeat them, and review a destination room or room set before playing or silently adding them; `fsonos queue-search Kitchen "artist title"` finds exact queued occurrences across pages (also HTTP/MCP, with revision-checked continuation); `fsonos history` shows what played |
| **Library** | Browse cached tracks, albums and playlists from the web remote, CLI or MCP, even with Spotify or speakers offline. Open a playlist's cached tracks in their original order, including duplicate occurrences, filter by title/artist/album, then play or queue an exact track. Both web remotes compose up to ten tracks across cached albums, playlists, filters and pages, with visible source origins and move, repeat and removal controls, then [play or queue the ordered selection](docs/QUEUE_TRACK_SELECTIONS.md). Every selected source page is rechecked before review and confirmation. **Play selected now** replaces the queue and starts the first track; next/append preserve playback. CLI `play-tracks` / `queue-tracks` and MCP `play_tracks` / `add_tracks_to_queue` share the same guarded operations and verified undo boundaries. Both ordered playback and quiet queueing accept saved aliases and `all`/`everywhere`, including **Rooms or saved room set** in both browser baskets. Each existing group receives the same sequence, with per-target results and a shared undo only when the affected changes are proved. [Playlist contents](docs/PLAYLIST_CONTENTS.md) show the cache's age and whether the bounded sync read is complete, partial or not yet available |
| **Spotify catalog search** | Find tracks, albums, artists, playlists, shows and episodes beyond the local cache with `fsonos spotify-search "artist or title" --kind track`, HTTP `GET /spotify/search`, or MCP `search_spotify`. Choose a returned source URI for the existing play or queue commands. Uses your signed-in Spotify account and leaves playback unchanged while searching. See [Catalog search](docs/SPOTIFY_SEARCH.md) |
| **TV audio** | Select **TV audio** in the web remote or dashboard, or **Select TV audio** in the Apple remote. Use `fsonos play "Living Room" --tv` to switch a home theater speaker back to its optical or HDMI input. The TV room must lead its group. Its queue is retained. A [TV scene](docs/SCENE_EDITS.md#tv-audio-scenes) can also recall grouped rooms and their volumes. To schedule the switch, use `fsonos schedule add "daily 19:00" tv-input "Living Room"` or choose **Select TV audio** in the routine editor. HTTP clients can send `POST /tv-input` with `{"zone":"Living Room"}`. The MCP tool is `tv_input`. |
| **Native line-in** | Discover a household's physical inputs with `fsonos line-in Study`, then play a connected source on another group with `fsonos play Study --line-in "Music Room"`, a saved room set with `fsonos play downstairs --line-in "Music Room"`, or every existing group in its household with `all@S1` / `all@S2`. The phone remote and dashboard also review line-in across saved room sets in one household, showing every affected group before one request. Exact player ids preserve individual stereo-pair inputs. CLI, HTTP, MCP, browser remotes and the native Apple app share household checks, playback caps, the retained queue and undo. Discovery reports input capability; cable and signal state remain unknown. See [Line-in](docs/LINE_IN.md) |
| **Saved Sonos playlists** | List, inspect, play, create, rename, edit and remove native playlists on either Sonos household without Spotify Web API sign-in. `fsonos playlists Kitchen` lists native ids; `fsonos playlist-contents Kitchen SQ:7` previews ordered tracks without interrupting music; `playlist-track Kitchen SQ:7 3 --expected-revision <revision>` plays one exact occurrence; `playlist-tracks Kitchen SQ:7 3 1 3 --revision <revision> --mode play` replaces the queue with an ordered selection of up to ten occurrences. Both offer `--mode next` or `--mode append` for silent queue additions; `fsonos playlist-save Kitchen 'Evening Mix'` saves the current group queue as a new playlist without interrupting playback. Equal titles create distinct ids. `playlist-create Kitchen 'Evening Mix' <track-or-episode>...` builds a new native playlist directly from 1–10 ordered selections, without using or changing the live queue; the cached-library basket on both web remotes offers the same reviewed creation, including an empty saved catalog. `playlist-rename` and `playlist-remove` require the exact `SQ:` id and a freshly read contents revision; they leave playback unchanged. `playlist-remove-tracks` removes an exact saved range, and `playlist-move-tracks` reorders it before an original position or at the end, preserving duplicate occurrences and current playback. `fsonos play Kitchen --playlist 'Evening Mix'` recalls one; `--next` or `--queue` inserts its saved tracks. The CLI, HTTP and MCP share the [native playlist contract](docs/SONOS_PLAYLISTS.md); the phone remote and desktop dashboard offer revision-checked track previews, individual and ordered multi-track Play now / Play next / Add to queue actions, whole-playlist recall, reviewed **Save queue as playlist** from both queue views, and **Manage saved playlist** with explicit rename/deletion and saved-track editing reviews, plus recovery in the original household. The [native Apple app](docs/NATIVE_SONOS_PLAYLIST_MANAGEMENT.md) also saves retained queues and reviews exact playlist rename/deletion, keeping uncertain results through navigation and suspension |
| **My Sonos favorites** | [Save the selected native track or station, rename a favorite, or remove an exact entry](docs/FAVORITES_MANAGEMENT.md) through CLI, HTTP, MCP, both web remotes and the native iPhone, iPad and Mac app. The native app offers **Music → Favorites → Save current track or station** and exact-entry rename/remove menus. The phone's **Music → Sonos favorites → Manage favorites** and the dashboard's source controls review the exact target, preserve pending or uncertain results, and recover through the original household. `favorite-current` previews the actual source; `favorite-save` retains its native playback metadata. `favorite-inspect`, `favorite-rename` and `favorite-remove` use the household-local `FV:2/` identity and observed revision. The current queue, playback and DJ continue unchanged |
| **Self-healing** | A player that moved to a new address, or a group whose coordinator changed under a command, is found again and the command retried once (the answer notes `HEALED`); the live model resurveys and resubscribes on its own |
| **DJ** | [Start, steer, skip or stop across rooms](docs/MULTI_ROOM_DJ.md) with a saved alias, `all` / `everywhere`, or `all@S1` / `all@S2`; each existing group acts once and keeps its own feed. The phone and dashboard’s **DJ across rooms** panel reviews every affected group, current source and exact session before one command, retains partial results, and follows the original players for recovery. `dj start` takes optional mood, artists, genres, decades or other steering constraints in one request; repeating a start on an owned playing or paused queue continues the current movement without rewinding; picks from your Spotify liked tracks and saved albums, in any genre; a song plays on its own, and a classical work plays whole, every movement in order; varied by artist (or composer), era and time-of-day energy; duplicate recordings share one work’s weighted chance, with artist balance based on distinct permitted works and explicit pins and favorites preserved; `dj steer` by mood, artists, genre, decade, keywords (which also match genres), work length or energy, and for classical music by composers and periods, any of them left out too (`--not-decade 80s`, `--not-genre pop`), for a while or until cleared; `dj prefs` sets your standing favorites, avoids, default energy and pins or bans; `dj status` and `dj why` explain the pick factor by factor; `dj rehearse` plans the set it would play from any hour, with each pick's reasons and how varied each hour is, without playing anything; `dj moods` lists presets; [`dj configuration`](docs/DJ_CONFIGURATION.md) and the phone/dashboard editor save custom moods and automatic daily programs; `dj like` / `dislike`, early skips and full listens shape later picks |
| **Scenes** | `scene save dinner` captures grouping, volumes, mutes and what each group plays, or `--from dinner.toml` writes one out (a favorite, [1–10 ordered tracks or episodes](docs/ORDERED_TRACK_SCENES.md), a [saved Sonos playlist](docs/SONOS_PLAYLIST_SCENES.md), a stream, a Spotify link or the DJ with a mood and full direction per group). Ordered selections retain exact order, repeats and optional titles, support silent loading, and can run as scheduled Apply scene routines. Native playlist scenes pin their household and SQ: id and load current saved contents. Both browser remotes also offer **Save selection as scene** for [exact native playlist occurrences](docs/NATIVE_TRACK_SCENES.md), preserving local or service tracks, order and repetitions independently of later playlist edits; choose playing or silent recall and reuse the saved selection in routines. The [Apple app](docs/NATIVE_APPLE_TRACK_SCENES.md) also imports a native selection and its chosen room set into editable scene groups, with per-group Play or Prepare silently settings. A captured DJ retains its added filters and remaining lifetime; [reusable directions](docs/DJ_DIRECTIONS.md) restart that lifetime on recall. A captured normal queue remembers its selected occurrence, position and known shuffle/repeat mode; [recall requires that original queue to remain unchanged](docs/SCENE_QUEUES.md). `scene apply dinner` sends only the steps the house needs, `--fade 20s` ramps the volumes there, and `fsonos undo` attempts to restore the prior state |
| **Sleep & schedules** | [Set, extend, cancel or read sleep timers and fade to pause across rooms](docs/MULTI_ROOM_BEDTIME.md), saved aliases, `all` / `everywhere`, or `all@S1` / `all@S2`, with one result per existing group. The phone and dashboard review every affected group's playback and timer before one command. `sleep all 45m` fades each group out over the last two minutes through the daemon, with the speaker's own timer as a backstop; `pause downstairs --fade 30s` fades the selected groups concurrently. `schedule add "weekdays 07:30" dj start all --mood bright` starts independent DJs with every group checked before the occurrence is claimed. The mood lasts until the time-of-day program changes; use DJ direction flags such as `--genre jazz --artist 'Miles Davis' --for 2h` to reapply settings on each run, or `--automatic` to clear prior steering. Also schedule a pause (including a faded pause across rooms), a volume, a scene, or a [spoken reminder or chime](docs/SCHEDULED_ANNOUNCEMENTS.md); runs with the rights of whoever added it. [Edit an existing routine](docs/ROUTINE_EDITING.md) from the phone, dashboard, CLI (`schedule edit`), HTTP or MCP, retaining its id, creator and paused state; a restarted daemon picks its sleep timers up again |
| **Announcements** | `say "Dinner is ready" --rooms Kitchen,Office` with offline Linux speech (FrankenTTS, espeak-ng or Piper) or macOS `say`; `chime bell`; `announce --file clip.wav`. Policy-capped playback restores the previous music and speaker state. Add `--background` to inspect or cancel an [announcement job](docs/ANNOUNCEMENT_JOBS.md) from the CLI, HTTP, MCP, phone remote, or dashboard. Durable recovery restores still-owned interrupted clips, including a crash during startup; if a recovery remains pending, explicitly abandon it to keep current playback and allow new announcements |
| **Safety** | `policy.toml`: per-room and per-client volume caps, a per-step limit, quiet hours, per-client tool allowlists; over-limit volumes are clamped and say so (the local CLI runs uncapped by default); edit saved rules through the browser or `fsonos policy configure`; `fsonos log` / `undo`, `fsonos policy show` / `check` |
| **Setup & diagnosis** | `fsonos setup` walks a first run (including your Spotify app and sign-in); both web remotes and the [native Apple app](docs/APPLE_REMOTE.md) can [configure the initial Spotify app and sign in](docs/WEB_SPOTIFY_SETUP.md) on the selected daemon without restarting it. `fsonos doctor` checks speakers, Spotify linkage, listeners, the daemon, the store's free disk space and the Tailscale chain, and names the fix for each problem |
| **Three surfaces** | The `fsonos` CLI (`--json` everywhere), an HTTP API with an OpenAPI document, and an MCP server (tools plus `sonos://zones` and `sonos://dj` resources) over streamable HTTP or stdio, all answering alike, with the same stable error codes ([`docs/ERRORS.md`](docs/ERRORS.md)); room alias/default edits follow the selected daemon too; `fsonos policy check` validates a local policy file |
| **A house without speakers** | `fsonos sim` starts virtual S1 and S2 households on loopback, so you can try every command, or develop an agent, with no hardware |

The phone and dashboard browsers, and the
[native iPhone, iPad and Mac remote](docs/APPLE_REMOTE.md), can build an ordered
selection of up to ten saved Sonos playlist occurrences across pages. Reorder,
remove or repeat selected entries, then review Play now, Queue next or Add to
end. Browser selections can also target another room or a saved room set in
the source household. Confirmation rechecks the saved contents and destination
queues before one request. The native playlist save, rename and removal
workflow remains available.

Both browser library baskets offer **Save selection as scene**. Keep the exact
track order, repeated occurrences and selected group's membership, choose
playing or silent recall, then review and save without changing current music.
The resulting [ordered-track scene](docs/ORDERED_TRACK_SCENES.md) can be recalled
later or selected by a scheduled Apply scene routine.

Scenes saved with `--backup-queues` can reconstruct their saved queues after
the originals change. A complete, verified recall on unchanged groups now
retains [bounded queue undo](docs/QUEUE_UNDO.md), restoring the intervening
queue's duplicate occurrences, bookmark, shuffle/repeat mode, capped room
levels, mutes and previous playback intent.

### Changes made in other Sonos controllers

The daemon subscribes to native queue, favorite and saved-playlist changes.
Editing a paused queue in another controller can refresh an open queue view
even when its length and selected track stay the same. Both browser remotes
retire obsolete queue and catalog reviews; late replies cannot restore stale
selections. Reads are coalesced by the affected group or household, with no
periodic queue polling.

The DJ also rechecks an invalidated queue before automatic maintenance,
preserving manually inserted music and relinquishing a completely replaced
queue. Its own queue additions retain listening-feedback continuity and bounded
retry backoff. HTTP, CLI and MCP event consumers receive `queue_changed`
in `zone.state` and household-scoped `catalog.changed` notifications.
See [Event delivery](docs/EVENT_DELIVERY.md) for the contract.

Hosts connected to multiple speaker networks serve events on each required
local address. Each player receives a callback URL on its own route, and a
listener failure on one network leaves the others running. Health and doctor
report partial failures while the daemon retries the unavailable listener.
Ordinary subscription renewals, new subscriptions and cleanup continue even
under sustained callback traffic, preserving accepted event order while freeing
the bounded worker slots for other rooms.
See [Callback routing and recovery](docs/CALLBACK_RECOVERY.md).

Before starting a source or queue, resuming, or silently loading music, the
controller verifies that the addressed speaker is the intended group coordinator.
An old address reassigned to another room cannot pass merely because the intended
player still appears elsewhere in the house topology. A stale initial target can
use the existing bounded recovery to the originally requested room; a later
mismatch never restarts completed playback changes. See
[Command recovery](docs/COMMAND_RECOVERY.md).

Successful speaker replies also receive these continuation checks. A source
selected by another controller between source selection and Play is left alone.
Queue starts retain the original queue revision and requested occurrence through
their mode, seek and playback stages; a replacement queue or later track
selection cannot silently become the requested music. Missing queue positions
are rejected before changing the active source.

### Playback errors and DJ recovery

`fsonos now-playing --json`, `GET /now-playing`, and the full MCP profile’s
`get_now_playing` report one row per group. Each row includes the household,
rooms, transport, and current track or station. A failed read stays with its
group, so the rest of the house remains visible. Policy allowlists for this
read use `get_now_playing`, `list_zones`, and `get_zone_state`.

`fsonos status ROOM`, API state, MCP and live events expose the speaker's
reported transport status. `ERROR_OCCURRED` is distinct from an ordinary
stop; an absent status means unknown. Phone and dashboard views display the
same playback-error state.

A copied move also checks the destination’s renderer status before stopping
the source. If the destination reports `ERROR_OCCURRED`, the original music
keeps playing even if the destination still reports `PLAYING` or `TRANSITIONING`.
Later confirmation reads keep the same check. Paused moves stay silent, and
an already failed destination can still be replaced with a healthy source.
See [Moving playback](docs/MOVE_QUEUES.md) for the transfer and failure contract.

An active DJ can move past a confirmed failed work to the first movement of
the next intact DJ work already waiting on its queue. Recovery keeps the
listener's inserted tracks intact, obeys current volume caps and quiet hours,
and is limited to three attempts in any rolling five minutes, including across
daemon restarts. A failed or ambiguous command stops automatic management;
the DJ does not replay it or clear the queue. Renderer failures do not teach
the DJ that the listener disliked the music. The action log distinguishes an
observed successful recovery from a continuation that has only been requested.

Before sending a recovery command, the daemon durably saves the attempt with
the feed's initiating callers and group identity. A failed save defers recovery
without touching the speaker. Playback, queue, group and shuffle/repeat mode
are checked again after that save. A saved attempt without a saved completion
is left unmanaged on the next startup, preserving the speaker's queue and
playback. Inspect the room and explicitly start the DJ again to resume
automatic management.

An ordinary exhausted queue also retains its pending continuation across daemon
restarts. If refilling succeeded but the speaker explicitly refused playback,
the DJ can retry from the first movement after the old end without adding the
same music twice. Every retry checks the current queue, source, selected
occurrence, group and coordinator boot; a user pause or replacement queue is
left alone. Before retrying, the daemon durably consumes the saved continuation.
A failed checkpoint postpones playback, and an unconfirmed command stops
automatic management without replaying it after another restart.

This addition includes simulator regression cases. Its Rust build and test
execution remain unverified: the restored local environment still kills the
existing `asupersync` dependency build before project code is checked. Browser
regressions run successfully under Node; that does not substitute for Rust or
physical-speaker acceptance.

### Search recorded listening

The phone and dashboard’s **Recently played** panel searches all retained
listening history by title, artist or source URI, then pages through older
matches. Group filters retain the household-qualified target and use its
current coordinator; **All recorded groups** also includes offline players
and earlier group arrangements. Choosing a result still opens the existing
playback or queue review.

The same search is available through `fsonos history --query "Brahms"`,
HTTP `GET /history/page?query=Brahms`, and MCP `listening_history_page` with
its optional `query` argument. Keep the query and group when continuing with
`next_before`. Plain `fsonos history` and `GET /history` retain their output.
See [Listening history](docs/LISTENING_HISTORY.md).

## Quick tour

```bash
fsonos discover                                   # every player on the LAN, S1 and S2
fsonos zones                                      # the groups and what each is doing
fsonos now-playing                                # current music in every group across both households
fsonos play "Living Room" --favorite "Morning"    # a Sonos favorite (or a URI, or --search "bwv 988")
fsonos play all@S2 --favorite "Morning"           # the favorite on every existing S2 group
fsonos playlists Kitchen                         # playlists saved on this Sonos household
fsonos playlist-contents Kitchen SQ:7              # inspect saved tracks without changing playback
fsonos playlist-save Kitchen 'Evening Mix'        # save the current queue as a new native playlist
fsonos playlist-rename Kitchen SQ:7 'Evening Mix' --expected-revision '<contents revision>'
fsonos playlist-remove Kitchen SQ:7 --expected-revision '<fresh contents revision>'
fsonos playlist-move-tracks Kitchen SQ:7 4 --count 2 --before 1 --expected-revision '<revision>'
fsonos playlist-remove-tracks Kitchen SQ:7 3 --expected-revision '<fresh revision>'
fsonos playlist-append-tracks Kitchen SQ:7 --positions 2,4,2 --source-revision '<queue revision>' --expected-revision '<saved revision>'
fsonos play Kitchen --playlist 'Evening Mix'     # recall one; --next or --queue adds its tracks
fsonos play Kitchen spotify:album:<id> --next     # after the track playing; --queue for the end
fsonos play-tracks Kitchen spotify:track:<id1> spotify:track:<id2>  # replace queue and start this ordered selection
fsonos queue-tracks Kitchen spotify:track:<id1> spotify:track:<id2> --next # quietly add an ordered selection
fsonos play-mode Kitchen SHUFFLE_NOREPEAT --expected-mode NORMAL  # whole mode, guarded
fsonos volume "Living Room" +5                    # set, or change by ±N; --group for the whole group
fsonos eq Kitchen --bass 2 --loudness off         # tone: bass and treble -10..10, loudness on/off
fsonos group Office Kitchen                       # Office joins Kitchen's group
fsonos move "Living Room" Bedroom                 # the music follows you
fsonos dj start "Living Room" --mood calm         # the DJ, from your own Spotify taste
fsonos dj start Kitchen --genre jazz --decade 60s --for 2h  # choose and start a set together
fsonos dj start all --mood calm                   # independent DJs across every existing group
fsonos dj why "Living Room"                       # why it chose this pick
fsonos queue-search Kitchen "dvorak prelude"       # find music already queued, with exact positions
fsonos spotify-search "Nina Simone" --kind artist  # find an uncached source, then choose one to play
fsonos line-in Kitchen                           # discover native inputs in Kitchen's household
fsonos play Kitchen --line-in Office              # listen to Office's input on Kitchen's group
fsonos play all@S1 --line-in Office               # the same input on every existing S1 group
fsonos dj browse tracks --playlist-uri 'spotify:playlist:<id>'  # inspect cached playlist order and coverage
fsonos dj rehearse "Living Room" --at 23:00       # what it would play at 23:00, and why
fsonos scene save dinner && fsonos scene apply dinner
fsonos sleep Bedroom 45m                          # fade out, then pause
fsonos sleep all 45m                              # each existing group's own bedtime timer
fsonos sleep downstairs --extend 15m              # extend every running timer in a saved alias
fsonos pause downstairs --fade 30s                # fade selected groups concurrently, then pause
fsonos schedule add "weekdays 07:30" dj start Kitchen --mood bright
fsonos schedule add "weekdays 08:15" say "Time to leave" --rooms Kitchen,Office --volume 25
fsonos schedule add "daily 12:00" chime bell --rooms Office
fsonos --json schedule list
fsonos schedule edit 7 --expected-revision '<revision>' "weekdays 08:00" dj start Kitchen --mood bright
fsonos say "Dinner is ready" --rooms Kitchen,Office
fsonos announce --file clip.wav --rooms Kitchen   # an existing 16-bit PCM WAV
fsonos stream Kitchen --input alsa_output.example.monitor  # Linux desktop audio (Ctrl-C stops)
fsonos undo                                       # put the newest action back
fsonos serve                                      # the daemon: HTTP API and MCP on loopback + tailnet
fsonos tailscale setup                            # HTTPS for the tailnet via Tailscale Serve (never Funnel)
fsonos service install --tailscale-serve --load   # serve as a login service that survives restarts
fsonos doctor                                     # what is wrong, and how to fix it
fsonos selftest                                   # live checks on your players; nothing you can hear changes
fsonos selftest --audible --room Kitchen --room Office  # with you listening: play, fade, group, hand over; all put back
```

No speakers handy? Run `fsonos sim` in one terminal; it prints the `--seeds` and
`--routes` flags that point every other command (and `fsonos mcp`) at the
virtual house. For a TV setup, use `fsonos sim --scenario home-theater`.
It includes a Living Room Beam and prints the command to select its TV input.

### Reusable DJ moods and daily programs

Open **Moods & daily programs** in the phone remote’s **Music** workspace
or on the dashboard to create reusable selection rules and choose their automatic weekday/time windows.
Edit a built-in mood, restore its factory definition, or create a custom name;
preview the program at a day and time before saving. Settings apply to future
DJ picks across the daemon's groups and keep queued music and temporary
steering intact.

`fsonos dj configuration show` returns the editable document, its exact
revision, and the effective/factory definitions. Apply an edited JSON document
with `fsonos dj configuration apply moods.json --expected-revision <revision>`.
HTTP `GET`/`POST /dj/configuration` and MCP `dj_configuration`/`dj_configure`
share the same contract. Stale saves are rejected, and removing a mood checks
standing preferences, active steering, saved scenes, and schedules first.
See [DJ configuration](docs/DJ_CONFIGURATION.md) for examples, program ordering,
concurrent edits, and defaults.

Standing preference edits from separate CLI processes and the daemon preserve
one another's accepted changes. A field edit reads the latest file while holding
the shared writer lock and publishes a complete replacement atomically. No-op
edits preserve comments and formatting; invalid existing content is reported
without replacing it. If publication succeeds but durability cannot be confirmed,
the caller receives an uncertain outcome and must read the preferences before
another edit.

### Live computer audio (experimental)

On the computer connected to the speaker LAN, install FFmpeg with the
`libmp3lame` encoder and a PipeWire/PulseAudio-compatible audio server.
Use `pactl list short sources` to find your output device's **monitor**
source, then:

```bash
fsonos stream Kitchen --input <output-source>.monitor
# The default is --format pulse --input @DEFAULT_MONITOR@.
# Use a dedicated PipeWire/PulseAudio virtual sink to stream only selected apps.
# Ctrl-C ends the capture and restores the previous music if the room still plays this stream.
```

Every live stream prints a session id. Use `fsonos streams` from another
terminal to list sessions, `fsonos streams status <id>` to inspect one, and
`fsonos streams stop <id>` to request the same ownership-aware cleanup as
Ctrl-C. Retained outcomes distinguish successful restoration, preserved newer
playback, cleanup errors and an unavailable process. See
[Streaming sessions](docs/STREAM_SESSIONS.md).

For macOS with a configured loopback/virtual audio device, choose
`--format avfoundation --input :<device-index>` (check
`ffmpeg -f avfoundation -list_devices true -i ""`). The encoder starts locally;
the Sonos player fetches MP3 from a randomly named, read-only endpoint bound
only on the LAN interface used to reach that player. There is no public
audio service or cloud relay. `--daemon-url` is not supported for live capture:
the computer running `stream` must reach the players and be reachable by them.

**Video lip-sync is experimental:** Sonos buffers HTTP-radio playback by
seconds, and the delay drifts. `--latency-wav` measures the delay from a
time-aligned reference/microphone recording, and
`--sync-mpv <socket> --sync-input <source>` keeps an existing mpv player's
`audio-delay` corrected while streaming. On Linux, launch mpv into a temporary
output and use a room microphone for startup calibration and continuing
correction in one command:

```bash
fsonos stream Kitchen --virtual-output movie --sync-launched-mpv \
  --sync-microphone room_mic --sync-probe movie -- mpv movie.mkv
```

Replace `room_mic` with your Pulse microphone source. `--sync-probe movie`
opts into audible calibration noise on that output. One capture can set the
initial delay when three separate excerpts confirm the same lag. Omit the probe
to measure from the movie's own audio. Managed launch supplies a private IPC socket and Pulse
routing, waits for that exact child to become ready, and uses the existing
ownership-checked delay correction and cleanup. User configuration and automatically loaded user
scripts are disabled. See [Application streaming](docs/STREAM_APPLICATION.md)
for the launch contract and [Acoustic calibration](docs/AUDIO_CALIBRATION.md)
for the capture setup. Physical Sonos routing and video timing still require
installation-specific acceptance; simulator and process tests do not establish
audible synchronization.

On macOS, an existing program loopback and a clock-aligned aggregate calibration
input can use the same managed launch. Choose the exact CoreAudio UID from
`mpv --audio-device=help` and the actual AVFoundation device names:

```bash
fsonos stream Kitchen --format avfoundation --input ':Program Loopback' \
  --sync-launched-mpv --mpv-output 'coreaudio/DEVICE_UID' \
  --sync-input ':Room Calibration' --sync-channels 1,3 -- mpv movie.mkv
```

The selected UID must feed the program-only loopback; the separate aggregate
contains the dry reference and room microphone. This mode creates no devices,
changes no system output default and emits no probe. It uses program audio to
measure before correcting the owned player. See the
[macOS setup](docs/STREAM_APPLICATION.md#macos-coreaudio) for channel selection
and routing requirements.

### Offline speech and WAV announcements

Linux discovers [FrankenTTS](https://github.com/Dicklesworthstone/franken_tts)
(`ftts`) first, then `espeak-ng`. Install the engine and its local models before
announcing; FrankenTTS's `ftts pull` prepares its models. An explicit Piper
model takes priority in automatic Linux selection: set `piper_model` or
`FSONOS_PIPER_MODEL` to a local `.onnx` file with its `.onnx.json` sidecar, or
pass that model as `--voice`. macOS keeps using `/usr/bin/say` by default.
`fsonos say "Dinner is ready" --voice <voice>` selects the backend's voice,
and `fsonos doctor --only speech` identifies the executable.

Configure the data directory's `speech.toml` on the machine generating speech:
the daemon host with `--daemon`, or the CLI host with `--direct`. For native
FrankenTTS:

```toml
backend = "frankentts"
timeout_secs = 180
```

Alternatively, this custom adapter runs espeak-ng with a default voice:

```toml
backend = "command"
command = ["espeak-ng", "--stdin", "-w", "{output}", "-v", "{voice}"]
voice = "en"
```

The adapter sends text on stdin and substitutes exactly one `{output}` and
optional `{voice}` inside individual arguments, without shell interpolation.
`FSONOS_TTS_BACKEND`, `FSONOS_TTS_VOICE`, `FSONOS_PIPER_MODEL`, and
`FSONOS_TTS_TIMEOUT_SECS` override their file settings. `FSONOS_TTS_COMMAND`
is a JSON argument array (the same shape as `command` above) and selects the
command adapter even when another backend is configured. A request's `--voice`
overrides the configured voice. Synthesis defaults to 180 seconds; allowed
`timeout_secs` values are 1–600.

`announce --file` uploads the client's WAV bytes to the daemon. `POST /announce`
and the daemon's MCP `announce` tool accept exactly one of `text`, `chime`, or
`wav_base64` (standard padded base64), plus `rooms` and `volume`. Uploaded WAVs
must be 16-bit PCM, at most 16 MiB and five minutes; all clips use the same
validated media listener, volume caps and restoration. Announcement playback
over MCP requires `fsonos serve`; standalone `fsonos mcp` has no media listener.

Announcements across separate speaker networks use the media address reachable
from each household's actual announcement leader. The daemon shares its routed
event listeners; direct CLI announcements open and retain their own listeners
on the required interfaces. If one household has no media route, its music and
levels remain untouched while other households can complete. Synchronous,
background and scheduled announcements share this behavior. See
[Callback and media routing](docs/CALLBACK_RECOVERY.md).

Add `--background` to return a daemon job ID immediately after admission:
`fsonos say "Dinner is ready" --rooms Kitchen --background`. Use
`fsonos announcements`, `fsonos announcements status <job-id>`, and
`fsonos announcements cancel <job-id>` to follow or cancel it. The phone remote
and dashboard use the same job controls. Queued cancellation avoids speaker
writes; cancellation during local speech synthesis stops the engine and discards
unpublished audio. Active cancellation checks ownership and finishes restoration before
publishing its final receipt. Jobs retain per-household progress and partial
restoration details. See [Announcement jobs](docs/ANNOUNCEMENT_JOBS.md) for the
HTTP/MCP contract, permissions, and process-local retention.

## From anywhere on your tailnet

The daemon is the only thing that leaves your LAN, and only onto your tailnet:

```bash
fsonos serve            # HTTP API + MCP on loopback and every tailnet address; prints the URLs
fsonos tailscale setup  # Serve: https://<mac>.<tailnet>.ts.net/ (API), :8443/mcp (MCP)
FSONOS_DAEMON_URL=https://<mac>.<tailnet>.ts.net fsonos --json events  # live changes anywhere on the tailnet
FSONOS_DAEMON_URL=https://<mac>.<tailnet>.ts.net fsonos doctor --only lan  # diagnose the daemon's LAN
fsonos doctor --only tailscale   # Tailscale up, the MagicDNS name, the daemon answering, Serve in front
```

`fsonos doctor --daemon` and `fsonos --daemon-url <url> doctor` run the checks
on the selected daemon, including its LAN, Spotify account, store and listener
settings. `--only <prefix>` filters the report and its exit status: 0 for passes,
6 for warnings, 7 for failures. Text and `--json` have the same shape as local
diagnosis. An unavailable or refusing daemon returns an error; an ordinary
`fsonos doctor` or an explicit `--direct` diagnoses the local host.

`fsonos events` follows a daemon URL over HTTP or certificate-validated HTTPS,
using the same bounded event-journal reader as the local follower. `--since <id>` resumes after
a previously printed event; `--count N` stops after N lines. Temporary read
failures retry three times with backoff and retain the cursor. When the daemon
reports lost journal history, an `events.reset` line comes before the available
events, so consumers know to reread current state. Local followers also recover
from brief disconnects and reload the daemon address and caller token after a
restart, retaining simulator route confinement. Both paths validate the cursor,
preserve `--count`, and stop promptly on Ctrl-C, including during a waiting read
or retry backoff.

- `fsonos tailscale setup` maps HTTPS on 443 (API) and 8443 (MCP) to the
  daemon's loopback ports, refuses to run while Funnel is on for either port,
  and never touches Serve config it didn't make (`status`, `teardown`,
  `--dry-run`).
- Run the daemon with `--tailscale-serve` (or `FSONOS_TAILSCALE_SERVE=1`)
  behind Serve: it sets Serve up at startup and trusts the login Serve passes
  along, so each HTTP and MCP caller is named by their Tailscale login, a
  `[clients."alice@example.com"]` table in `policy.toml` sets what that
  person's devices may do, and the action log records who did what. Without the
  flag, HTTP and MCP callers arriving through Serve get the daemon's own
  loopback rights (`loopback-http`), and `fsonos doctor --only tailscale` warns
  about it. Direct tailnet listeners identify the actual socket peer with
  Tailscale WhoIs. Each MCP request, session and resource subscription retains
  its admitted caller, so concurrent agents have their own policy, action
  history and undo ownership. Multiple MCP listeners share the same live
  house. Native MCP never accepts the HTTP API's local CLI token as an
  uncapped CLI or stdio identity.
- Both default listeners follow Tailscale after startup: HTTP on port 8099 and
  MCP at `/mcp` on port 8098. A late login, reconnect, address change or logout
  adds or retires the corresponding listeners without a daemon restart.
  Loopback remains available, and a failed automatic MCP bind retries without
  interrupting HTTP. Explicit `--http` / `--mcp-http` binds stay fixed;
  `--tailscale off` keeps the unconfigured listeners on loopback.
- The daemon follows its host's owner login after startup too. A late Tailscale
  login gains owner rights without a restart; logout, account changes and
  tagged nodes retire the old owner. This works with explicit loopback binds
  behind Serve and with IPv6-only hosts. Brief lookup failures retain the last
  verified identity for at most four checks, while policy edits remain in force.
- Point an agent at it from any tailnet machine:

```bash
claude mcp add --transport http fsonos https://<mac>.<tailnet>.ts.net:8443/mcp
curl https://<mac>.<tailnet>.ts.net/zones
```

The full walkthrough (launchd, the firewall, tailnet policy grants, the
Spotify sign-in) is in [`docs/DEPLOY.md`](docs/DEPLOY.md).

## For agents

`fsonos serve` exposes the house as MCP tools (also `fsonos mcp` over stdio for
a local agent, which hands the DJ, scenes, sleep timers and announcements to a
running `serve`):

```text
reads      list_zones · list_rooms · list_players · refresh_discovery · resolve_rooms · get_zone · get_zone_state · list_favorites
           list_sonos_playlists · search_library · search_spotify · browse_library · playlist_contents · get_queue · search_queue
           get_play_mode · recent_plays · recent_actions · get_policy · doctor
           dj_status · dj_moods · dj_rehearse · events · echo
           list_scenes · get_scene · list_sleep_timers · list_schedules · get_eq
           list_announcements · get_announcement
control    play · play_favorite · play_sonos_playlist · control_source · add_to_queue · play_queue · remove_from_queue · move_in_queue
           set_play_mode · pause · resume · next · previous
           seek · set_volume · mute · group · ungroup · move_playback · group_all · set_eq
           announce · announce_start · cancel_announcement
           abandon_announcement_recovery
           undo_last · undo_checked · preview_undo · search_and_play
           fade_volume · fade_and_pause
dj         dj_start · dj_skip · dj_stop · dj_steer · dj_feedback · dj_preferences · dj_prefer
           dj_sync · dj_sync_status
house      room_configuration · configure_rooms
           save_sonos_playlist · rename_sonos_playlist · remove_sonos_playlist
           remove_sonos_playlist_tracks · move_sonos_playlist_tracks
           save_scene · apply_scene · delete_scene
           set_sleep_timer · add_schedule · update_schedule · pause_schedule · resume_schedule · remove_schedule
resources  sonos://zones · sonos://zones/{room} · sonos://dj
```

Use `list_players` to read the current inventory. When a speaker is missing or
newly connected, `refresh_discovery` runs a fresh survey on the selected daemon,
or on the local network when running standalone. `fsonos discover --json` and
`POST /discovery/refresh` with an empty JSON object return the same report.
It includes the players found, each unreachable address and its reason, and
any SSDP error.

For reviewed source playback, call `resolve_rooms` with a room or alias, inspect
its complete affected groups, then pass its `target` as `zone` and its exact
`revision` as `expected_revision` to `control_source`. Choose `mode: "play"`,
`"next"` or `"append"` and exactly one of `source_uri`, `favorite` or `playlist`.
This retains the reviewed physical audience through source lookup and speaker
commands. Changed groups require a new review; incomplete results retain each
group's receipt and must not be replayed. Both MCP protocol eras expose the
revision and partial receipts. See [Multi-room playback](docs/MULTI_ROOM_PLAYBACK.md).

An agent that needs only the everyday tools can ask for fewer:
`fsonos mcp --profile essentials` (or `FSONOS_MCP_PROFILE=essentials`) offers the
15 most tasks use (`list_zones`, `get_zone_state`, `list_favorites`, `play`,
`play_favorite`, `search_library`, `pause`, `resume`, `next`, `set_volume`,
`dj_start`, `dj_steer`, `dj_skip`, `undo_last`, `events`). The full profile adds
the rest of the tools listed above, including native Sonos playlists. The
house policy applies the same either way.

Over `fsonos serve`, give an agent the short list per caller with
`[clients."<login-or-tag>"] mcp_profile = "essentials"` in `policy.toml`; its
`tools/list` is then trimmed to the essentials while every other caller still
sees all the tools. The profile shapes only what is listed, never what the
policy allows.

`events` is how an agent keeps up with the house: call it once for the newest
event id, then again with `since` and `wait_secs` to hear what changes (a
track, a volume, a regroup, a player going offline, a logged action, the
DJ's picks) as it happens.

Every HTTP route that an MCP tool mirrors has that tool's name as its operation
id, so an agent gets the same answer, and the same error code, either way. The API
documents itself at `GET /openapi.json`.

## Safety for a house run by agents

Undoing a volume, mute or volume fade restores the affected room settings while
music continues from its current track and position. Group-volume undo restores
each targeted room's earlier level. Later source changes, pauses, and settings
in other rooms remain intact; changed or unreadable settings in the actual undo
scope require another review. Current volume caps still apply. Actions recorded
by older versions keep their original full-zone undo behavior.

Tone undo also keeps its original scope: undoing a bass adjustment restores
only bass, preserving later treble, loudness and playback changes. Normal undo
requires the touched settings to remain as the action left them. Even a forced
undo restores only fields the action reached; a refused or unsent later setting
is left alone. See [Reviewed undo](docs/REVIEWED_UNDO.md).

Open **House limits & permissions** in the phone remote or dashboard to edit
default caps, quiet hours, room limits and client rules. The editor shows the
saved values and a review before saving. The CLI exposes the same settings:

```bash
fsonos policy configuration --json
fsonos policy configure defaults --max-volume 60 --max-step 10 --fade-secs 2
fsonos --daemon policy configure quiet-hours set --start 22:00 --end 07:00 --max-volume 20
fsonos policy configure room set "Living Room" --max-volume 40
fsonos policy configure room set "Living Room" --inherit-max-step
fsonos policy configure client set guest --allow read,playback --deny volume --capped true
fsonos policy configure client volume guest --max-volume 22
fsonos policy configure client volume guest --inherit-max-volume
fsonos policy configure quiet-hours clear
fsonos policy configure room rm "Living Room"
```

Unspecified CLI fields retain their current values, including a client's grants,
administration permission and MCP profile. `--allow-none` saves an explicit empty
allow list; `--inherit-allow` removes that list. Client edits also support
`--clear-deny`, `--clear-grant`, `--inherit-capped`, `--manage-others true|false`,
`--mcp-profile essentials|full` and `--inherit-mcp-profile`; `client rm` removes
the complete client rule. An empty allow list permits only separately granted
tools, and deny rules still take precedence.

Every edit compares the saved revision. Add `--expected-revision REVISION` to
require a version you already reviewed; otherwise the CLI reads the current
configuration and preserves its unmentioned fields. HTTP clients use
`GET /policy/configuration` followed by `POST /policy/configuration` with
`{"expected_revision":"…","change":{"kind":"set_defaults","max_volume":60,"max_step":10,"fade_secs":2}}`.
MCP exposes `policy_configuration` and `configure_policy` with the same request.
HTTP and MCP `set_*` operations replace the complete named rule, so include every
field that should remain. A changed revision or uncertain response requires
another read and review; the selected daemon is never replaced by a fallback
local write. The owner or a client with `manage_others = true` can administer
these settings when its tool permissions allow. Saved rules apply to future
calls, preserving unrelated file entries and comments.

```toml
# policy.toml in the data directory. A missing file falls back to the
# [defaults] below only (no quiet hours, room caps or client tables until you
# add them); the other sections here are examples.
[defaults]
max_volume = 70        # per room
max_step = 20          # largest single increase

[quiet_hours]          # local time; may wrap midnight
start = "22:00"
end = "07:00"
max_volume = 25

[rooms."Bedroom"]
max_volume = 40

[clients."alice@example.com"]   # a person behind Tailscale Serve
allow = ["list_zones", "get_zone_state", "play", "set_volume"]

[clients."tag:agent"]          # an agent that may do anything but change volume
deny = ["volume"]
```

- One choke point: every mutating call on every surface is authorized,
  snapshotted, carried out under the policy, and logged with who asked, the
  verdict (allow, clamp or deny) and what happened. That includes the DJ's
  own top-ups (client `dj`), a sleep timer's fade-out (client `sleep`), each
  audible self-test run (client `selftest`), `fsonos setup --test-play`'s
  short test play, the restore at the end of `fsonos stream`, and each step
  of a Spotify sign-in (never its code); none of these is undoable.
- Starting a Spotify sign-in is the owner's: the CLI on the daemon's host
  (`fsonos setup`) and the owner's own devices (the tailnet login the
  daemon's host is logged in as, as the Apple and web remotes are through
  Tailscale) may; anyone else only when `policy.toml` grants it
  (`grant = ["auth"]` under the caller's `[clients."<login>"]`), since whoever
  signs in chooses whose library and taste the DJ follows. With
  `FSONOS_TAILSCALE_SERVE` set the login can come from Serve's header, which
  any process on the daemon's host could also send, so there this guard is
  only as strong as local access (see [`docs/DEPLOY.md`](docs/DEPLOY.md)).
- `allow`, `deny` and `grant` name tools or whole classes of them: `volume`,
  `playback`, `grouping`, `queue`, `sound`, `house-config`, `announce`, `dj`,
  `auth`, `undo`, and `read` for every read; a `grant` adds to what an `allow`
  list names, and a `deny` beats both. Composite calls are held to each
  step they would take: a client denied `set_volume` cannot fade a volume,
  applies a scene with its volumes left as they are (and told so), and its
  scheduled volume changes are refused when they fire. `fsonos policy check`
  names a denial another tool of the same class still gets around.
- A scene or a schedule is its saver's: saving over, deleting, pausing,
  resuming or removing one another client saved needs the owner (the CLI, or
  the owner's own tailnet login) or `manage_others = true` under the caller's
  `[clients."<key>"]`, so an agent cannot drop your wake-up alarm. One saved
  before fsonos kept who saved it is the owner's.
- Edit `policy.toml` while the daemon runs and its next call obeys the new
  rules, no restart needed. An edit that does not parse is logged and the last
  good policy stays in force (`fsonos policy check` says what is wrong).
- `fsonos undo` restores the volumes, grouping and what was playing in the
  zones the newest action changed (`--mine`: your own newest), and says what it
  could not. A scene deleted or saved over, and a schedule paused, resumed or
  removed, come back the same way (a schedule runs next at its next time). The `undo_last` tool and `POST /undo` undo the caller's own newest.
  Undo goes back at most an hour: past that, the house has moved on. It also
  refuses an action whose speakers someone changed since (in the Sonos app,
  say), naming what changed and putting nothing back; `fsonos undo --force`
  puts it back anyway. And it stops at a newer change it cannot put back (a
  queue edit, a sleep timer, a fade-out) rather than reach past it and roll
  back an older action instead.
  Eligible native queue removals, moves and successful playback replacements
  retain complete queue contents for recovery. Playing an album, playlist,
  resolved artist/show selection or container favorite can therefore be undone
  after a daemon restart, restoring duplicate occurrences, the selected track,
  elapsed time, shuffle/repeat mode and quiet playback intent. Queue ownership
  checks still apply with `--force`, and undo preserves policy volume reductions.
  Completed scenes can retain this recovery for playing and silent replacements
  on unchanged groups, including native saved playlists. Their undo rebuilds the
  original queue silently, restores the scene's volume and mute fields under
  current caps, then resumes only the original playback intent. Regrouping,
  DJ changes, queue-backup recalls, failed steps and superseded fades remain
  barriers to queue recovery.
  See [Queue undo](docs/QUEUE_UNDO.md) for the bounds and eligibility rules.
- Callers the daemon cannot identify get read-only tools; the API and MCP
  listeners refuse wildcard and public binds (unless you pass
  `--allow-unsafe-bind`); the HTTP API checks Host and Origin and accepts POST
  bodies only as JSON.

## Design

- **Pure where it can be.** SSDP, SOAP, GENA and DIDL encoding, planning, the
  policy, scene diffs, schedules and the DJ's picks are pure functions, unit
  tested without a network; I/O sits behind narrow traits.
- **Events, not polling.** The live model follows GENA, renews subscriptions,
  and resurveys when the house changes; group-wide commands are addressed to
  the coordinator automatically.
- **S1 and S2 together.** Each player's generation is recorded, and the code
  branches only where the protocols differ; S1 and S2 rooms never share a
  group, and the commands say so instead of failing quietly.
- **End to end against a simulator.** `fsonos-sim` serves the real protocols
  on loopback (queues, favorites, GENA, sleep timers, media fetches, a clock
  tests can move), and the e2e suite drives the real `fsonos` binary against
  it, logging every step as JSON lines.
- **No site data.** Your rooms, addresses and tokens are learned at runtime and
  stored locally; the repository holds none of them.

## Architecture

```
            SSDP / UPnP-SOAP / GENA (your LAN, port 1400)
                              │
          ┌───────────────────▼───────────────────┐
          │  fsonos-proto   discovery · SOAP ·     │
          │                 events · DIDL/URIs     │
          └───────────────────┬───────────────────┘
                              │
          ┌───────────────────▼───────────────────┐   ┌────────────────┐
          │  fsonos-core    inventory · live model │   │ fsonos-spotify │
          │   policy · scenes · schedules · store  │◄──┤ library + DJ   │
          └───────────────────┬───────────────────┘   └───────┬────────┘
                              │                               │
   ┌──────────────┬───────────┼───────────────┐       Spotify Web API
   ▼              ▼           ▼               ▼       (read-only, your account)
fsonos-api     fsonos-mcp   fsonos-cli    fsonos-tailscale
(HTTP API)    (MCP tools)   (`fsonos`)    (tailnet presence)
```

| Crate | Responsibility |
|---|---|
| `fsonos-types` | Shared domain vocabulary (players, groups, tracks) |
| `fsonos-proto` | SSDP, UPnP/SOAP, GENA events, DIDL-Lite and URIs |
| `fsonos-core` | Inventory, the live model, grouping, moving, policy, snapshots and undo, scenes, schedules, sleep timers, announcements, the doctor, the local store |
| `fsonos-spotify` | Read-only Spotify library sync and the DJ: works, picks, steering, feedback |
| `fsonos-api` | The shared surface (requests, planning, policy, logging) and the HTTP API (`fastapi_rust`) |
| `fsonos-mcp` | The MCP server and its tools and resources (`fastmcp_rust`) |
| `fsonos-cli` | The `fsonos` binary: the CLI, `serve`, `setup`, `doctor`, `sim` |
| `fsonos-tailscale` | Is this host on a tailnet, at which addresses and name; connect URLs; who a tailnet caller is |
| `fsonos-sim` | The virtual Sonos house the tests (and `fsonos sim`) run against |

Built on the author's Rust stack: [`asupersync`](https://github.com/Dicklesworthstone/asupersync)
(async runtime), [`fsqlite`](https://github.com/Dicklesworthstone/frankensqlite)
(local store), [`fastmcp_rust`](https://github.com/Dicklesworthstone/fastmcp_rust),
and [`fastapi_rust`](https://github.com/Dicklesworthstone/fastapi_rust). The full
design is in [`COMPREHENSIVE_PLAN_FOR_FRANKENSONOS.md`](COMPREHENSIVE_PLAN_FOR_FRANKENSONOS.md).

## Installation

No published release binaries yet (pre-release). CI builds Apple Silicon and
x86_64 Linux binaries for every push to `main`, but those artifacts expire with
the run; a release download starts with `0.1.0`. Until then, build from source
(the toolchain is pinned):

```bash
git clone https://github.com/Dicklesworthstone/frankensonos
cd frankensonos
cargo build --release      # the toolchain is pinned in rust-toolchain.toml
cargo test --workspace     # unit, golden and end-to-end tests (no speakers needed)
```

The binary is `target/release/fsonos`. Run it on a machine on the same LAN as
your speakers; for access from anywhere, that machine also joins your tailnet.
`fsonos setup` takes it from there. To check Spotify rendering on either
generation, run the following on the speaker LAN with a track from your account.

```sh
fsonos setup --skip-spotify --test-play "Kitchen" --test-track "spotify:track:<track-id>"
```

A Spotify track share link also works. Setup checks the room's household for
render parameters, sets and verifies volume 10 across the group, starts the
track, then checks its identity and transport state after five seconds. It
preserves queue contents and attempts to restore the preceding playback and
levels. Listen at the speakers to confirm that audio reached the room.
`--skip-spotify` skips the Web API sign-in step. The player still needs its
own linked Spotify service.

To run the daemon at boot, see
[`docs/DEPLOY.md`](docs/DEPLOY.md) (launchd plus Tailscale).

## Roadmap

Shipped: discovery and topology across S1 and S2, coordinator-addressed control
and grouping, the GENA live model and self-healing, the DJ (drawing on
everything you save or like on Spotify, plus your top tracks, recent plays and
own playlists, in any genre) with your standing preferences, steering,
explanations and feedback, scenes, sleep timers and schedules, announcements,
the house policy with quiet hours, the action log and undo, `doctor` and
`setup`, the simulator, and the CLI, HTTP API and MCP server, on loopback and
your tailnet. The CLI goes through a running daemon when there is one, with
room-name completions for zsh, bash and fish, and the daemon serves a web
remote (rooms, now playing with album art, volume and mute, pause everywhere,
the DJ and scenes) to any
device on your tailnet. The daemon keeps the DJ's library fresh on its own,
and `fsonos dj sync` refreshes it on demand.

Captured scenes can be edited in the phone remote while keeping their exact
saved music. **Keep the saved source** retains queue bookmarks and backups, native
track metadata, radio sources and favorites inside the daemon while you change
room levels, grouping or future playback intent. Each save checks the reviewed
scene revision and the original source room; captured queues keep their player
and household binding. CLI and MCP authored scene edits support the same
operation. Editing does not change current playback. See
[Scene edits](docs/SCENE_EDITS.md).

The graphical [Listening Studio](docs/DASHBOARD.md) at `/dashboard` also offers
**Standing taste** for persistent DJ preferences across every group, including
favored and avoided music, default energy, explicit content, pins and bans.
Choose **Keep avoids and wait**, or run `fsonos dj prefs set strict_avoids true`,
to keep avoided genres, artists, eras and moods excluded when no permitted
candidate remains. The DJ explains the empty pool; queued music keeps playing.
Pins and explicitly named steering retain their precedence. The option defaults
to false and can be unset independently of the avoided lists. See
[standing DJ preferences](docs/DJ_PREFERENCES.md).
**Rehearse a set** uses the real planner to preview whole works, reasons and
hourly energy and variety for a chosen group and start time. Its temporary mood
and filters affect only that preview; rehearsing never starts music, edits a
queue, saves steering or records hypothetical listening history.

The phone remote’s **Queue → Save queue as playlist** reviews the retained
queue and creates a native playlist without interrupting playback. **Music & DJ
→ Save queues as Sonos playlists** keeps the last save result available after a
room disappears or changes groups. If a reply is lost, it offers an explicit
catalog check for the original household before another save; nothing is
resubmitted automatically. **Browse saved playlists** opens the native catalog
without starting music or replacing an existing source draft. See
[Web queue controls](docs/WEB_QUEUE.md).

Both web remotes also edit saved Sonos playlists directly. **Edit saved track**
selects an occurrence, and **Manage saved playlist → Edit saved tracks** reviews
a contiguous range for removal or a move. Review shows every affected track
and the original destination. The native operation checks the complete saved
order and its revision, retains duplicate occurrences, and leaves current
playback untouched. The same operations are available through CLI, HTTP and
MCP; see [Saved playlist editing](docs/SONOS_PLAYLISTS.md#remove-or-reorder-saved-tracks).

**Add tracks to this playlist** composes an existing saved playlist from selected
occurrences in the group queue or another native playlist. Enter up to ten track
numbers in the order to add them, then review their titles and destination.
Repeated selections are retained, and the existing playlist identity and live
playback stay in place. CLI `playlist-append-tracks`, HTTP and MCP expose the
same operation with separate source and destination revisions. A partially
completed batch reports its confirmed count and is never automatically retried;
the remotes can inspect the original destination after a lost reply. See
[Adding selected tracks](docs/SONOS_PLAYLISTS.md#add-selected-tracks-to-an-existing-playlist).

The cached-library baskets also offer **Add selection to Sonos playlist**.
Choose up to ten tracks across albums, playlists or library pages, arrange their
order, and review the additions beside the destination's complete saved
contents. Confirmation rechecks source pages and the native playlist revision.
CLI `playlist-add-tracks`, HTTP and MCP support explicit Spotify tracks and
episodes through the same guarded operation, without first loading the live
queue. See [direct saved-playlist additions](docs/SONOS_PLAYLISTS.md#add-spotify-selections-directly).

Saved albums, liked tracks, and missing album-track pages now resume from
private checkpoints after an interrupted read or Spotify cooldown. Each pass
uses at most 512 page requests; the daemon continues unfinished work at its
next check. The last complete library remains playable while the scan is
incomplete. Resumed pages are checked again before publication, and an account
switch or a competing refresh cannot publish an older prepared result.

The DJ also checks the accepted account and catalog revision before selecting
new music. An account switch or a library update from another process retires
its stale selection pool, including when a refresh fails after changing the
store. A failed or inconsistent rebuild cannot select from that old pool;
already queued music stays in place. An unchanged catalog reuses the cached
pool, so listening-history updates do not trigger a full library scan.

New Spotify reads also exclude tracks the provider marks restricted, even
when its optional playback flag is absent or says playable. Restrictions on
returned album metadata apply to that album's tracks too. This applies to saved
music, taste reads, catalog search, artist selections and whole-work expansion
wherever the response supplies that restriction. A failed or malformed refresh
retains the last accepted library; changing your explicit content preference
does not override a provider restriction.

The sync panel and CLI/HTTP/MCP status distinguish reading, verification, and
prepared music waiting for publication. Retained page and track counts, retry
deadlines, and actual failures survive daemon restart, including before the
first completed library. A normal bounded pause returns pending status, and
the web panel keeps observing it. `fsonos setup` shares the daemon's refresh
worker when available and explains unfinished intake without asking you to
repeat a successful Spotify sign-in.

The daemon also checks [recent Spotify listening](docs/RECENT_LISTENING.md)
before its normal background pass. The next DJ selection can avoid music you
just heard on another device, and complete playable tracks can join the pool
without waiting for the daily library sync.
Each check reads only the latest 50 plays, shares Spotify cooldowns, and merges
history, candidates and explicit availability denials atomically under the
account and catalog receipts. Saved metadata and stronger taste weights remain
intact; repeated windows do not compound weights. New candidates wake the usual
bounded album and genre enrichment, and delayed full refreshes cannot retire
them with an older snapshot. The sync panel and CLI/HTTP/MCP show this
observation's freshness separately from the last full-library refresh.

Whole-work album completion also retains private page proofs across interruptions.
Each pass still uses at most eight catalog requests, including root checks and
verification. A resumed album is published only after its retained pages are
rechecked; changed metadata or coverage discards the partial scan and gives later
albums a turn. Verification progress survives restarts and unrelated library,
playlist and genre updates. A newer observation of the same album, including a
repeated unavailable result, invalidates that album's earlier verification.
Checkpoints older than seven days start again. Small albums read in one
uninterrupted pass do not need an extra scan.

Large libraries continue artist genre enrichment in background passes of up to
50 artists. Progress survives restarts, failed artists yield to later ones,
and newly learned tags reach the DJ's next selection without rereading saved
music. `fsonos dj sync --status`, the HTTP and MCP status tools, and the web
sync panel show current progress and Spotify cooldowns separately from the last
full refresh. New genre evidence that reveals a classical work also feeds the
existing whole-work album completion queue.
Catalog cache reads are batched, so rebuilding a large DJ pool avoids one
database call per artist. Failed metadata rows preserve the tracks' stored
tags while healthy entries remain usable.

Playlist background passes add proved snapshot music in one transaction while
preserving current saved-track metadata and stronger taste weights. Overlapping
full and background refreshes cannot replace newer accepted candidates or
playlist observations. A full refresh that loses this race keeps its prepared
saved-library read for retry and does not advance the last successful refresh.

Followed-artist directories also continue past the first 1,000 artists. Each
pass reads at most 20 directory pages, including verification; private cursor
and artist evidence survives restart. Resumed scans recheck their boundaries
and retained pages before a full refresh reconciles membership and taste
weights. Background passes retain directory progress and genre evidence without
rewriting playable music. The sync panel and CLI/HTTP/MCP distinguish reading,
verification, and a verified directory awaiting full reconciliation. This reader
takes turns with playlist, album, and genre completion and shares Spotify's
cooldown. Private evidence is bounded to 100,000 artists, 16 MiB, and seven days;
a reached cache bound is reported as incomplete and stops automatic intake.

Followed and top artists without music in the fresh library get a fair turn
through [background artist sampling](docs/ARTIST_SAMPLING.md). A full refresh
samples at most 50 artists and up to three tracks each, then saves a finite
backlog for the daemon to finish in similarly bounded passes. Progress survives
restarts and shares cooldowns and fair scheduling with playlist, album, genre
and followed-directory work. Once the cohort is complete, its background reads
stop until a new full refresh establishes another cohort.

Artist IDs distinguish namesakes, and captured artist signals preserve taste
weights without rereading saved music or the artist directories. Publication
adds playable samples while preserving current saved-track metadata and stronger
weights; the account generation, exact prior progress and new music commit
together. Failed or superseded passes cannot skip a batch or overwrite a newer
account. Failed or deferred artist reads preserve cached music. Fresh explicit
track denials retire affected candidates through account-bound exclusions.
CLI, HTTP, MCP and the web sync panel show artist-sampling progress separately
from the last full refresh. This remains a bounded sample of each artist's
catalog, with the existing catalog fallback when top tracks are unavailable.

DJ starts, live steering and rehearsals accept `--strict` to keep all requested
steering filters, including exclusions, even when matching music is scarce.
A small matching set stays playable; if no permitted work matches, new
selections wait with an explanation instead of relaxing the filters. Existing
queued music stays in place. The web remote, HTTP API and MCP tools expose the
same option, and saved scenes, routines and moods retain it. Existing saved
directions keep their adaptive behavior unless strictness is requested.

For example, `fsonos dj steer Kitchen --not-genre opera --strict --for 2h` keeps
that exclusion for new selections during the two-hour session. Clearing the
steer returns to the time-of-day program. A missing mood or unreadable active
session now defers refills visibly instead of losing its constraints; an
expired override no longer blocks the normal program.

Scheduled DJ starts and DJ scenes check their prospective direction, playable
music, required household Spotify rendering, and current queue prerequisites
before the occurrence is marked as run. Queue checks cover ownership, readable
contents and capacity; a scene's future coordinator is checked after regrouping.
Temporary readiness failures retry after 30 seconds within the existing
grace period. Once dispatch begins, failures are not replayed. Direct scene
application checks every permitted DJ before regrouping, volume cap changes,
fades, queues, or stored steering change. These checks preserve the current
feed and selection state; a complete retained DJ queue can resume without new
library picks.

Scenes also check their Sonos favorites and Spotify renderer prerequisites
before changing any group or volume. A deleted or ambiguous favorite, an
unplayable shortcut, or missing Spotify linkage leaves the current music
untouched. Scheduled scenes retry temporary catalog failures within the same
ten-minute grace period, then skip the missed occurrence. Each source is read
again when executed; a later playback failure is reported without replaying
the scene. Album and playlist sources can use their household's own container
favorite without requiring an unrelated track favorite.

A favorite or URI scene with `playing = false` loads its selected music without
starting it, including when different music was playing or the earlier
playback snapshot was unavailable. Both the caller's and the saved author's
pause permissions apply to that silent load, along with permission to play
the selected source.

A paused DJ scene also prepares its queue without sending Play. An existing
owned queue keeps its selected occurrence and elapsed position; a new set
loads its first work silently. The daemon saves that suspended intent before
changing an existing feed, so queued playback events and a restart cannot
restart the music automatically. Resume the room or explicitly start the DJ
when you want to listen. Both the applying caller and the saved author need
`dj_start` and `pause` permission. Readiness is checked before scene changes,
and scheduled recalls use the same silent path.

For a scene that keeps its current source, only a known paused or stopped
snapshot can skip an explicitly requested Pause. Buffering, unknown, or failed
snapshots no longer make a quiet scene a no-op.

When a scene changes the DJ's group, steering and playback use the newly
confirmed membership. An existing DJ can continue its selected music after
rooms join or leave the group, for both audible and silent recall.

Next:

- Real-hardware CI (a nightly `fsonos selftest` against a real house), then
  `0.1.0` with prebuilt binaries; CI already builds them for Apple Silicon and
  x86_64 Linux on every push to `main`.

## Scope & privacy

FrankenSonos controls hardware you own, on your own network, and reads your own
Spotify library with your own credentials (read-only, PKCE). It never writes
to device firmware or changes anything on the speakers, and it handles no
secrets beyond your own local OAuth cache. This repository is public and
contains no site data (addresses, serials, tokens, room lists); all of that is
learned at runtime and kept locally. The full boundary is in
[`docs/SCOPE.md`](docs/SCOPE.md).

## Limitations

- It is pre-release: simulator-verified end to end and run on one real
  two-household house, with a live self-test (`fsonos selftest`) but no
  real-hardware CI yet. Expect interfaces to change until `0.1.0`.
- Sonos plays Spotify through its own music-service integration; the Spotify
  Web API is only used to read your library. Spotify must be linked once in
  each household's Sonos app, and the per-household render parameters are
  learned from your own Sonos favorites. Rendering was verified on real S1 and
  S2 players ([`docs/PROTOCOL.md`](docs/PROTOCOL.md) §4).
- The DJ reads your library through a Spotify app of your own (create one at
  developer.spotify.com/dashboard); `fsonos setup` asks for its client id and
  keeps it in the data directory for the daemon.
- The DJ's taste comes from your liked tracks and saved albums, plus your top
  tracks, recent plays and own playlists, leaning toward the artists you follow
  and play most (read-only scopes you grant at sign-in; without them it uses
  your library alone, and `doctor` says so). `dj steer`, standing preferences
  and `moods.toml` are your overrides. Spotify gives new apps no audio
  features, so a song's energy comes from its artists' genre tags, and a
  classical movement's from its tempo marking. New saves and likes reach the
  DJ at the daemon's next daily read of your library, or at once with
  `fsonos dj sync`.
- You run the daemon on a machine on your speaker LAN (a Mac mini, a Pi, a
  NAS). The deploy docs describe macOS launchd; Linux speech uses a locally
  installed engine and models.
- A sleep timer fades only through the daemon: the CLI's when one is running,
  HTTP and MCP. `fsonos sleep --direct`, or `fsonos sleep` with no daemon,
  sets the speaker's own timer, which pauses without a fade.
- Spotify artist links resolve to up to ten actual tracks through the owner's
  Spotify sign-in: top tracks, or a bounded album sample when that endpoint is
  unavailable or returns a valid ranking with no usable tracks. Malformed
  responses, authorization failures and rate limits remain errors.
  `fsonos play Kitchen <artist-link>` replaces the queue and plays
  in order; `--next` and `--queue` add the selection without starting music.
  The phone, dashboard, HTTP and MCP use the same path. The sample is not artist
  radio or a complete discography. Show links use the same actions with up to
  ten available episodes in Spotify's returned order, continuing through up to
  four pages when earlier entries are unavailable or repeated. Episodes also
  play directly. See
  [Artist and show playback](docs/ARTIST_PLAYBACK.md).
  Artist/show containers are expanded into concrete tracks or episodes before
  playback; the speakers use their own linked Spotify account. Authored scenes
  and scheduled scene recalls also accept these links. Each recall prepares its
  selections before changing rooms or volumes, and paused scenes load silently.
- The API and MCP server take their remote caller identity from Tailscale:
  WhoIs on a direct tailnet listener, or the login header behind Serve when
  the daemon runs with `FSONOS_TAILSCALE_SERVE`. Both apply the house policy's
  `[clients]` tables to that caller. A peer Tailscale cannot name uses
  `unknown` and is read-only by default. MCP resource subscriptions require
  `events` plus the permissions needed to read the selected document; resource
  reads apply the caller's current policy.

## FAQ

**Does this replace the Sonos app?** For day-to-day control, grouping, the DJ,
scenes, schedules and announcements, yes. You still link Spotify once in the
official app so Sonos can render it.

**Does it modify my speakers or their firmware?** No. It sends them the same
local control requests a controller always has. Nothing is flashed or changed
on the devices.

**Why can't it just use the Spotify API to play music?** The Spotify Web API
cannot target a Sonos renderer. Sonos plays Spotify through its own
integration, so FrankenSonos builds the right `x-sonos-spotify:` request for
*your* household, from parameters learned from your own favorites.

**S1 and S2 at once?** Yes. Both households appear together, every command
addresses the right one, and `Room@S1` / `Room@S2` picks between rooms with the
same name.

**Can my AI agent control it from another city?** Yes, over your Tailscale
tailnet: the agent reaches the daemon, and the daemon reaches the speakers on
the LAN. The house policy bounds what it may do, and `undo` puts it back.

**Can I try it without Sonos speakers?** Yes: `fsonos sim` runs a virtual S1
and S2 house on loopback, and every command and the MCP server work against it.

**What streaming services work?** Spotify first, plus anything you have saved
as a Sonos favorite (stations, playlists, other services). The control layer
is source-agnostic.

## About Contributions

Please don't take this the wrong way, but I do not accept outside contributions
for any of my projects. I simply don't have the mental bandwidth to review
anything, and it's my name on the thing, so I'm responsible for any problems it
causes; thus, the risk-reward is highly asymmetric from my perspective. I'd also
have to worry about other "stakeholders," which seems unwise for tools I mostly
make for myself for free. Feel free to submit issues, and even PRs if you want to
illustrate a proposed fix, but know I won't merge them directly. Instead, I'll
have Claude or Codex review submissions via `gh` and independently decide whether
and how to address them. Bug reports in particular are welcome. Sorry if this
offends, but I want to avoid wasted time and hurt feelings. I understand this
isn't in sync with the prevailing open-source ethos that seeks community
contributions, but it's the only way I can move at this velocity and keep my
sanity.

## License

MIT License with an OpenAI/Anthropic rider; see [`LICENSE`](LICENSE).
(`LicenseRef-MIT-OpenAI-Anthropic-Rider`; not plain MIT.)
