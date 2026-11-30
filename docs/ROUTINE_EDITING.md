# Edit an existing routine

FrankenSonos can change a saved routine's time, destination and action in place.
The routine keeps its id, creator, creation time and enabled/paused state. An
edit changes future occurrences without running an action on the speakers.
This supports all existing actions: DJ starts and directions, pauses and fades,
room volumes, saved scenes, speech and chimes.

A scheduled scene checks the current saved scene and the routine together when
claiming each occurrence. Editing or deleting the scene before that claim keeps
the routine due for another readiness check within its grace period. Once
claimed, the run applies the checked scene definition under current policy.
Later scene edits take effect on future runs.

## Phone and dashboard

Open schedules in the phone remote or **Routines** in the dashboard, refresh the
stored list, and choose **Edit routine** or **Edit** on the routine to change.
The editor fills in its current time and complete action. Both views support
all five action types and let you change the type while retaining the same
routine id. The dashboard's **New routine** form also supports all five types.

DJ routines can select a saved room alias, `here`, the whole house or one
household. Review lists all currently resolved groups and members before saving
one authored target expression. When editing `here`, the displayed room set is
explicitly the current browser caller's preview; execution uses the original
creator's default, which may already differ. See [recurring DJ routines across
rooms](MULTI_ROOM_DJ_ROUTINES.md).

Changing only the time retains the saved action's details, including DJ
direction lifetimes in seconds, announcement voice and room scope, policy
default announcement volume, and existing room aliases. The review shows the
previous definition and proposed definition, the creator and paused state that
will be retained, and the effect on future runs. Choose **Save routine changes**
to send the reviewed revision once. Nothing plays immediately.

The editor refreshes the stored routine and its targets before sending. A
concurrent edit, toggle or occurrence invalidates the review. A draft remains
available after closing the panel, an unsuccessful read, or an uncertain
response. After an uncertain response, use **Refresh schedules** on the phone
or **Refresh routines** on the dashboard to inspect that same routine id. This
is a current observation, not proof of how the earlier request completed;
open a new edit and review it before submitting another change. The dashboard
uses its shared command lane to prevent overlapping writes and retains the
stored-routine recovery target even if the selected playback room changes.

Lists from older daemons remain readable. Their edit buttons are disabled when
the daemon has not supplied the required revision.

## Native iPhone, iPad and Mac remote

Open **Schedules**, refresh the list, then choose **More → Change schedule time**
on a saved routine. Edit its house-local weekly days/time or its explicit one-time
date and offset, then choose **Review time change**. The review shows the old and
new times with the unchanged action, target, creator and paused state.

Time edits retain the complete stored action for DJ, pause, volume, scene and
announcement routines. Saved aliases and whole-house targets stay exact, DJ
constraints and lifetimes retain their stored seconds, and omitted announcement
volume stays omitted so the daemon's default still applies. This native editor
changes the time only; use the CLI, HTTP/MCP or browser editors above to change
the action or destination.

The native client reads the routine again before review and before confirmation,
then sends one revision-bound `POST /schedules/update`. A concurrent edit, toggle
or claimed occurrence invalidates that revision. Pause, resume and removal also
send the observed revision when the daemon provides one. Older daemon lists stay
readable and their existing management remains available, but time editing is
disabled without a revision. The selected playback room does not change the
routine's saved target, and client-side review does not require speaker playback
reads.

The shared command session consumes each confirmation once. Lost or contradictory
receipts remain uncertain and are never retried automatically; inspect the saved
routine again before starting a new edit. Changing a routine's time keeps it
paused if it was paused, and cannot replay a missed occurrence. A changed
one-time routine must choose a future time according to the daemon.

The native regression cases cover all five retained actions, exact revisions,
occurrence races, legacy reads, paused ownership, invalid times, lost replies,
contradictory receipts and cancellation. These additions require the Apple SDK
workflow for execution; the local executor became unavailable before Swift
compilation or test execution.

## CLI

Read the routine and its current revision first:

```sh
fsonos --json schedule list
fsonos schedule edit 7 --expected-revision '<revision from the list>' \
  'weekdays 08:00' dj start 'Kitchen@S1' --genre jazz --for 2h
```

`schedule edit` accepts the same complete action syntax as `schedule add`.
Put `--expected-revision` before the action words; subsequent options belong to
the scheduled action. Examples include `pause Bedroom --fade 30s`,
`volume Kitchen 20`, `scene dinner`, `say 'Time to leave' --rooms Kitchen,Office`,
and `chime bell --rooms Office`. Global options such as `--json`, `--direct`
and `--daemon` can precede `schedule`.

The replacement is a complete definition. Include the current DJ direction,
announcement options or other action fields when retaining them. Listing with
`--json` exposes the complete stored definition. Commands use the selected
daemon when available; direct mode edits the durable data-directory store that
the daemon reads. A daemon error or lost reply never causes a second attempt
against the local store.

Pause, resume and removal can use the same observed revision:

```sh
fsonos schedule pause 7 --expected-revision '<revision from the list>'
fsonos schedule resume 7 --expected-revision '<revision from the latest list>'
fsonos schedule rm 7 --expected-revision '<revision from the latest list>'
```

Read the current revision before each change. A newer definition, enabled-state
change or claimed occurrence returns `CONFIG_CHANGED` and leaves the current
routine intact. These flags work through the selected daemon and in direct
mode. Omitting the flag preserves the existing id-only command behavior.

## HTTP and MCP

Every current `GET /schedules` row includes an opaque `revision`. Read it again
after editing, pausing/resuming, or a claimed occurrence. Older daemons may
omit this field; their lists remain readable, but an edit needs a current
revision from a daemon that supports updates.

`POST /schedules/update` accepts:

```json
{
  "id": 7,
  "expected_revision": "<revision from GET /schedules>",
  "schedule": {
    "when": "weekdays 08:00",
    "action": "dj_start",
    "zone": "Kitchen@S1",
    "mood": "bright",
    "direction": {
      "constraints": {"include_genres": ["jazz"]},
      "for_secs": 7200
    }
  }
}
```

The result is the updated `ScheduleDto`, including its revision and next
occurrence. MCP **`update_schedule`**, in the Full profile, takes the same three
fields: `id`, `expected_revision`, and the complete `schedule` object. All
action fields retain the `add_schedule` contract. Unknown fields are rejected;
a caller cannot change `creator`, `enabled`, creation time or the recorded
occurrence through this request.

MCP **`pause_schedule`**, **`resume_schedule`** and **`remove_schedule`** also
accept optional `expected_revision` alongside `id`. They pass it unchanged to
the selected daemon or the standalone store. Use the revision from
`list_schedules` to bind the command to the routine reviewed by the agent.
Conflicts and uncertain replies require another read and review; no command is
automatically repeated or retried against a different store.

## Concurrency and run behavior

The revision covers the complete semantic definition, owner, enabled state,
creation identity and recorded occurrence. The store compares the entire
originally observed row in the same transaction as the replacement. A competing
edit, pause, resume, removal or claimed occurrence prevents a stale edit from
overwriting newer state. `CONFIG_CHANGED` (HTTP 409) means read the current list
and review the replacement again. A deleted id returns `UNKNOWN_SCHEDULE`.

An identical definition is a verified no-op. It still checks the revision and
performs the atomic comparison, without moving the run cutoff. This also
permits an unchanged, completed one-shot without rescheduling it.

A changed definition advances the occurrence cutoff to at least the daemon's
current time while preserving any later recorded occurrence. Elapsed runs are
not made up. A changed one-shot must choose a time after that cutoff; relative
times such as `in 45m` resolve against the selected daemon's clock. Paused
routines stay paused until explicitly resumed. `last_fired` is an occurrence
and cutoff marker, not proof that audio played; the action log records delivery
outcomes.

Run admission compares the whole prepared definition atomically with its
occurrence claim. If an edit wins first, a run prepared from the old definition
cannot claim it. If a run wins first, the editor's revision becomes stale. An
already claimed run can finish; editing does not cancel it or undo speaker
commands. Pause, resume and removal also compare the observed row before
changing it, preventing a concurrent replacement from being overwritten.
Their HTTP and MCP requests, and CLI commands, accept an optional
`expected_revision` from the current schedule list.
Both browser remotes recheck the reviewed definition and enabled state before
sending the revision from that final read. A later edit or occurrence claim
returns HTTP 409 and leaves the newer routine intact. Older id-only callers
continue to operate on the row observed by the daemon.

Scheduled pause and volume actions retain the physical players and group
membership resolved during readiness. Changing a room alias after admission
cannot redirect the claimed occurrence. Each write, including volume fade
steps, checks the admitted group again. Immediate actions report results per
target, so an unchanged target can finish when another is refused; a changed
group interrupts a volume fade. Current permissions and volume caps are applied
at dispatch, and failed or partial occurrences are not automatically replayed.

## Permissions and action history

Editing requires `update_schedule`, in `house-config`, and the existing
owner/administrator rule for changing saved configuration. Both the editor and
the retained original creator must be allowed the new action and target,
including DJ steering when present. Every actual run continues to use the
original creator's current permissions and volume caps.

Editing sends no playback, volume, grouping or queue command. Changed
definitions are logged as non-undoable configuration changes with an explicit
action-history barrier; undo cannot reach through an edit to restore an older
routine definition. A confirmed stored change remains successful if the
separate action log cannot be written.

An uncertain response is never retried automatically. Read the selected
daemon's schedules before another reviewed change; a current observation does
not prove exactly how a previous lost request completed.

## Verification

`fsonos-core/tests/schedule_edit_store.rs` covers memory and real SQLite stores,
including two connections racing edits against each other or a prepared run,
stale removal, exact identity/occurrence checks, no-op behavior and reopening
the store. API tests cover retained creator rights, conflicts and no speaker
writes. CLI and MCP tests cover required revisions, complete action forwarding
and no local replay. The CLI daemon scenario edits a paused one-shot, refuses a
stale edit, reopens the durable store, resumes it and observes its new scheduled
occurrence.

Reviewed management regressions additionally cover stale definitions, changed
enabled states and scheduler claims, exact optional-revision forwarding,
standalone owner checks, and lost or malformed replies without replay. The CLI
scenario exercises guarded pause, resume and removal through both daemon and
direct modes.

`scripts/test-schedule-editing.cjs` exercises both browser views, shared forms,
exact action preservation, all five updates through a loopback HTTP fixture,
conflicting observations, response validation and recovery without replay.
The Linux workflow runs this alongside the existing schedule regressions.

Runtime results are reported separately from source and formatting checks;
adding a regression does not establish that it has executed successfully.
