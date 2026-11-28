# Play a speaker's native line-in

FrankenSonos can discover physical line-in inputs on your Sonos household and
play one through a room's current group or a saved set of rooms. A turntable or
other audio source can remain connected to one speaker while several independent
groups in the same household listen. The source player and the destination
coordinators are independent.

The controller reads each discovered player's own device description and
AudioIn attributes. It does not infer support from a model-name list or require
Spotify authentication. S1 and S2 households remain separate.

## CLI

```sh
# Read inputs in the household containing Study. This changes no playback.
fsonos line-in Study
fsonos --json line-in Study

# Play the input belonging to a source room on Study's current group.
fsonos play Study --line-in "Music Room"

# Use the exact player id returned by discovery to select a particular jack.
fsonos play Study --line-in RINCON_SYNTHETIC01400

# One input, every distinct group selected by a saved alias or household.
fsonos play downstairs --line-in "Music Room"
fsonos play all@S1 --line-in RINCON_SYNTHETIC01400
```

Use qualified room names such as `Study@S1` when households have duplicate
names. A room or single-room alias selects its primary player. An exact id
from discovery selects that physical player's input, including the secondary
player of a stereo pair; it is not silently replaced with the primary's id.

The destination accepts a room, a multi-room alias, `all` / `everywhere`, or
`all@S1` / `all@S2`. Grouped rooms act once. Every selected group must belong
to the input's household; a selection spanning S1 and S2 fails before any
playback or volume changes. The source remains one exact input. Room sets keep
their current grouping and do not promise synchronized starts.

The ordinary daemon selection applies: a running daemon, including one reached
through Tailscale, handles the request; `--direct` talks to the LAN through the
same shared controller. A dispatched daemon request never falls back to another
local speaker after an uncertain response.

Line-in is a live source. `--next` and `--queue` are rejected, as are a second
source, a favorite, a saved playlist or a search in the same play request.
Start the external source device yourself after selecting its input.

## Phone browser and dashboard

In either source selector, choose **Line-in** and a destination group or
**Choose rooms or a room set**. A saved alias, `all@S1` or `all@S2` can select
several existing groups within one household. Choose **Read line-in sources**,
select the physical input, and review **Play now**. The review names every
affected group, its current source, and the input that will replace it. Existing
queues and group membership remain intact.

Input discovery resolves the actual room set before reading its household's
inputs. A mixed-household selection is refused before any input or playback
read. The room set is resolved again after discovery; an alias or physical
identity change discards the catalog. The displayed dashboard listening card
does not decide which household supplies the set's inputs.

Review and confirmation reread the exact input and every destination. Room-set
playback sends one `/sources/control` request bound to the reviewed audience
revision and exact input player UUID, including a stereo secondary's jack.
There are no browser-generated per-group playback calls. Single-group selection
continues to use `/line-in/play`.

Changing the destination retires its previous input catalog. Selecting an input
never starts playback by itself. Partial results identify each confirmed,
failed or uncertain group, and a lost reply consumes the review without replay.
Line-in offers only **Play now**; it cannot be added to a queue.

## Native Apple app

Open **Music → Line-in** to read inputs in the selected S1 or S2 household.
Each source shows its name, room and exact player UUID, so same-named inputs
and both jacks of a stereo pair remain distinguishable. Players that could
not be read appear separately; they do not hide the healthy inputs.

Choose **Play now** and use the existing command review sheet. Preparation and
confirmation reread the selected input's identity and metadata before the
fresh destination observation. A changed source or group requires a new
review. Changing households, leaving the screen or cancelling a read cannot
revive an old selection, and a lost acknowledgement cannot replay a consumed
command. Line-in offers no queue action.

## HTTP and MCP

`GET /line-in?zone=Study` returns an object with two arrays:

```json
{
  "sources": [
    {
      "player": "RINCON_SYNTHETIC01400",
      "room": "Music Room",
      "name": "Turntable",
      "icon": "Phono"
    }
  ],
  "unavailable": []
}
```

Only sources in the destination's household are listed. A successfully read
player without an AudioIn service is omitted. A player whose description or
input attributes cannot be read appears separately in `unavailable`, with its
player id, room and detail; healthy inputs remain selectable. An empty
`sources` array with unavailable players is an incomplete observation, not
evidence that the household has no inputs.

`POST /line-in/play` accepts only a destination and source selector:

```json
{
  "zone": "Study",
  "source": "RINCON_SYNTHETIC01400"
}
```

The destination `zone` accepts the same room sets as the CLI. It returns the
standard `OutcomeDto`, including any volume-cap notes. A single distinct group
retains the existing response shape. Multiple groups include `batch.complete`
and one result for each original destination, including failures. An incomplete
CLI batch prints that receipt and exits nonzero; MCP marks it as an error while
retaining the receipt. Inspect partial or uncertain results before requesting
another action; the controller never replays the batch automatically.

For a reviewed room set, first read `GET /rooms/resolve?target=<selection>`,
then pass its complete audience revision to `POST /sources/control`:

```json
{
  "zone": "downstairs",
  "expected_revision": "<64-character revision from /rooms/resolve>",
  "mode": "play",
  "source": {
    "kind": "line_in",
    "source": "RINCON_SYNTHETIC01400"
  }
}
```

This variant requires the exact player UUID returned by line-in discovery;
a source room or alias is not substituted. It accepts only `play`, uses the
same whole-set preparation and per-group receipts, and rejects an obsolete
audience revision before speaker reads.

The caller supplies no renderer URI or metadata. MCP exposes the same operations
as `list_line_in(zone)` and `play_line_in(zone, source)`, including structured
results and the same error contract. Reading uses the existing `list_players`
permission; playback uses `play`.

## Saved scenes and routines

A scene can retain a discovered physical input and select it after arranging
its rooms. Author `kind = "line_in"` with the exact player id reported by
`fsonos line-in <destination>`. Both jacks of a stereo pair remain distinct;
the input does not have to be the room that leads the listening group.

For example, save this as `vinyl.toml`, replacing the synthetic player id with
the discovered input:

```toml
[[groups]]
coordinator = "Listening Room"
members = ["Dining Room"]
source = { kind = "line_in", name = "RINCON_SYNTHETIC01400" }
playing = true

[volumes]
"Listening Room" = 25
"Dining Room" = 18
```

```sh
fsonos scene save Vinyl --from vinyl.toml
fsonos scene show Vinyl
fsonos scene apply Vinyl
fsonos schedule add "daily 18:00" scene apply Vinyl
```

Saving reads the input's advertised capability and binds the exact player to
its household without changing playback. Scene capture also recognizes a live
line-in and retains that identity. An HTTP or MCP authored group uses the same
source, `{"kind":"line_in","name":"RINCON_SYNTHETIC01400"}`. Saved scene
responses include the read-only binding:

```json
{
  "kind": "line_in",
  "name": "RINCON_SYNTHETIC01400",
  "line_in": {
    "household": "SYNTHETIC_HOUSEHOLD",
    "player": "RINCON_SYNTHETIC01400",
    "room": "Music Room",
    "name": "Turntable"
  }
}
```

Author only `kind` and `name`; the daemon learns the binding. The saved room and
input names describe the selection, while the household and exact player keep
recall on the same physical jack. A renamed label cannot redirect it to another
input. Sources and destinations must remain in that household.

Recall checks every permitted line-in source before volume caps, fades or
regrouping, then prepares it against the confirmed group. The source and
audience are checked at each playback write. The scene keeps both queues and
uses the existing caller and scene-writer permissions, volume policy, action
history and undo. Set `playing = false` to pause or stop the old source and
select the input silently, ready for resume; no Play is sent. Recalling an
already-correct input performs no source or playback write.

An unavailable input keeps a scheduled scene eligible for its normal readiness
retry within the routine's grace period. After dispatch, a partial or uncertain
result is not automatically replayed. Starting the external source device and
checking that it produces audio remain the listener's steps.

## Playback and recovery

Playback selects `x-rincon-stream:<source-player>` on the destination's current
coordinator, then starts it. The destination keeps its queue entries; the action
snapshot retains its prior source, queue position and playback settings for undo.
It does not regroup rooms. A source room outside the destination group keeps
its playback and volume. Existing caps and quiet hours apply to every room
that will sound in the destination group, including the input's room when it
is a member; the CLI retains its configured policy behavior.

Every distinct destination is prepared before snapshots, fade cancellation,
volume reductions or playback changes. A failure in any preparation leaves all
destinations unchanged. The shared executor then retains each original audience,
applies its current caps, and records one action with every result. A later
speaker failure can leave earlier groups playing; the response preserves those
successes and the failure.

Preparation checks the source's current advertised capability and identity,
same-household membership, destination source and audience, and available boot
identities. Those observations are checked after action snapshots and at both
playback-write boundaries. A stale request is not redirected onto a newly
elected coordinator or a same-named replacement input.

The action is recorded with the normal playback snapshot. `fsonos undo` can
restore the prior source and queue position through the existing ownership and
policy checks. A failed source lookup causes no volume or playback writes.
When a write's reply is lost, the existing direct-source readback checks may
confirm its effect; the write itself is not repeated. An unconfirmed or
partially applied request reports uncertainty and leaves the current state
available for inspection.

These are read-before-write checks, not a transaction across independent
Sonos controllers. An external command can still arrive between a read and a
write. The result reports a selected source and accepted playback command,
not a measurement that sound reached the listener.

## Connection state and validation

AudioIn's `GetAudioInputAttributes` reports the input name and icon. It does
not report whether the cable is connected or a signal is present. The current
discovery response therefore has no invented `connected` value. This workflow
does not configure input gain, autoplay, TV input or device firmware.

Coverage includes protocol argument/parsing tests, S1/S2 simulator discovery
and playback, exact stereo-pair source identity, household isolation, retained
queues, caps, undo, changed sources, interrupted replies, CLI direct/daemon
routing, room-set deduplication, cross-household set refusal before writes,
partial group results, revision-bound HTTP validation, MCP forwarding,
phone/dashboard room-set discovery and review, stale catalog retirement, and
native Apple catalog, command and screen lifecycle contracts.
The simulator uses real localhost sockets. Physical line-in audio still needs
an opt-in check on the owner's speakers; simulator behavior does not establish
analog audio quality or hardware acceptance.

Protocol references: [AudioIn device-service contract](https://sonos.svrooij.io/services/audio-in),
[SoCo's native source selection](https://github.com/SoCo/SoCo/blob/master/soco/core.py),
and Sonos' [same-household line-in grouping contract](https://docs.sonos.com/reference/playback-loadlinein-groupid).
