# Conditional scene edits

Saved-scene reads return an opaque `revision` for the complete stored
definition, including metadata omitted from the public display. A client can
carry that revision into a save or deletion so another controller's newer
definition is preserved.

## CLI

Read the scene with `fsonos scene show Evening`; the text output includes its
revision, and `--json` returns it as the `revision` field. Then use that
exact value:

```bash
fsonos scene save Evening --from evening.toml --expected-revision <revision>
fsonos scene save Evening --expected-revision <revision>
fsonos scene save Evening --backup-queues --expected-revision <revision>
fsonos scene apply Evening --fade 15s --expected-revision <revision>
fsonos scene rm Evening --expected-revision <revision>
```

The three save forms author a replacement, capture the current house, and
capture complete queue backups respectively. The revision protects the saved
definition; it does not freeze the speakers while a capture is prepared.

Use `--expected-revision absent` to create only when that name is unused.
Names retain the daemon's case-equivalence rules. Conditional writes work both
through the selected daemon and with `--direct`. A failed remote request
never writes a fallback copy in the CLI's local store.

## TV audio scenes

Choose the room connected to the TV as the group coordinator and **TV audio**
as its source. Add any rooms that should share the sound, then set their
volumes or mute settings. Saving the scene records the TV speaker's identity.
Recalling it selects that input and leaves the music queue in place. Playback
follows the television, including when it is silent.

A scene definition for a Living Room home theater and a grouped Kitchen can
be saved as `movie-night.toml`.

```toml
[[groups]]
coordinator = "Living Room"
members = ["Kitchen"]
source = { kind = "tv_input" }

[volumes]
"Living Room" = 25
Kitchen = 15
```

```sh
fsonos scene save "Movie night" --from movie-night.toml
fsonos scene apply "Movie night"
fsonos schedule add "daily 19:00" scene "Movie night"
```

A capture made with `fsonos scene save` also recognizes the active TV input.
If the speaker is replaced, choose the new TV speaker and save the scene again.

## Phone remote

Open **Scenes**, refresh the saved definitions, and choose **Edit saved scene**.
The editor restores the existing groups, playback choices, room volumes and
mutes. It supports DJ sources and directions, ordered tracks or episodes,
native saved playlists, and groups that keep their current source. Captured
queue bookmarks, queue backups, URI sources, favorites and native selections
can retain their exact saved source while other settings change. Change the
desired fields, choose **Review changes**, then confirm the replacement.
Editing and saving do not change current playback.

The saved name stays fixed so existing routines continue using the scene.
Unchanged fields retain their original values, including room reference scope,
repeated tracks and full titles, exact DJ expiry in seconds, and the difference
between legacy retained steering and an explicit automatic program reset.
For a legacy scene without a direction, choosing **Automatic DJ** explicitly
replaces retained steering with automatic program behavior. Native
playlist references retain their household, ID and title; a changed playlist
requires an explicit replacement selection.

Review and confirmation recheck the saved scene, room identities and source
dependencies. The single save carries the original `expected_revision`; a
competing edit requires a new review. Cancel leaves the stored scene unchanged,
and a lost or incomplete acknowledgement remains uncertain without replay.

For a captured source, **Keep the saved source** copies the original source inside
the daemon. Queue contents, duplicate occurrences, the selected position,
playback metadata and source identity remain intact without passing private
fields through the browser. The destination must resolve to the same current
room and household as the original saved group; choose a new source to move it.
Captured queues also retain their saved physical player identity, including a
hidden member that coordinates a bonded room. Changing the saved
playing setting changes future recall intent, not current playback. An omitted
setting retains the original intent, including an unspecified one.

The editor still rechecks the exact saved revision at confirmation. A different
destination room, a missing original group, or a changed captured queue player
or household cannot silently retarget the captured source. This editing
operation preserves the saved evidence; it does not refresh a queue bookmark
or promise that its original queue is still available for recall. The dashboard
retains its separate capture and recall workflow.

## Native Apple remote

The iPhone, iPad and Mac remote retains the saved scene's revision through its
review and final confirmation. Capturing a replacement, saving an authored
replacement and deleting a scene all send that original revision, including
when only private stored metadata changed. Creating a scene sends `absent`,
so another controller's newly saved, case-equivalent name cannot be replaced.

A conflict displays **Scene changed — review again** and retains the original
draft. Refresh the saved scene and review the change again; the client never
retries with a revision the user has not reviewed. Lost replies and malformed
save acknowledgements remain uncertain. Successful saves must return a valid
new revision before the app reports completion.

Older daemon responses without revisions remain readable and can still be
used for playback. Replacing or deleting those scenes requires a daemon that
supplies a valid revision.

## MCP and HTTP

MCP `get_scene` and `list_scenes` expose each scene's revision in structured
content. Supply it as `expected_revision` to `save_scene` or `delete_scene`.
The option works with capture, `backup_queues`, and authored `scene`
definitions; it belongs beside `name`, not inside the authored definition.
Use the literal `absent` for a create-only save.

For HTTP, `PUT /scenes/{name}` and `DELETE /scenes/{name}` take
`expected_revision` in their JSON request body. A forwarded stdio MCP call
retains that body all the way to the daemon, including for DELETE.

### Retain an existing group's captured source

An authored replacement can refer to the original stored source with
`{"kind":"saved","name":"<original group coordinator>"}`. Read the saved
scene first and use that group's exact `coordinator` string for `name`. Supply
the same scene's `revision` as the request's `expected_revision`; an omitted
revision or `absent` cannot retain a source. The server copies the complete
stored source only after authorizing the replacement and checking its revision.

For example, a replacement that keeps one captured source while lowering its
saved volume is:

```json
{
  "expected_revision": "<revision from GET /scenes/Evening>",
  "groups": [{
    "coordinator": "Kitchen@S1",
    "members": [],
    "source": {"kind": "saved", "name": "Kitchen@S1"}
  }],
  "volumes": {"Kitchen@S1": 18},
  "mutes": {}
}
```

This is a complete replacement definition: include all groups, volume settings
and mute settings that should remain. The reference copies the source and, when
`playing` is omitted, its saved playback intent; it does not copy omitted groups
or room settings. A source can be retained only once and must remain on its
currently resolved coordinator room in the same household. It cannot import a source
from another scene or accept client-provided private metadata. Queue bookmarks
and backups retain their original player and household constraints. Favorites
retain their saved identity without a new catalog lookup.

The CLI's `--from` TOML accepts the same reference:

```toml
[[groups]]
coordinator = "Kitchen@S1"
source = { kind = "saved", name = "Kitchen@S1" }

[volumes]
"Kitchen@S1" = 18
```

Run `fsonos scene save Evening --from evening.toml --expected-revision <revision>`.
For MCP, put the authored definition in `scene` and supply `expected_revision`
beside `name`. Successful saves return the actual stored source kind, not the
temporary `saved` reference. Existing configuration undo can restore the entire
previous scene, including its private source evidence.

A mismatch returns `CONFIG_CHANGED` without overwriting or deleting the
newer definition. Read the current scene and review a new change. Do not
automatically retry with its newer revision, because that would accept an edit
the caller has not reviewed. An uncertain reply still requires observation
before another mutation.

## Reviewed recall

CLI `scene apply` and MCP `apply_scene` accept the same revision as HTTP.
Read `scene show` or `get_scene` to obtain it. MCP includes it in the text
reply for clients using the older protocol era, as well as in structured
content. Both direct and daemon-backed invocations use the admitted scene.
A scheduled Apply scene routine continues to resolve its saved name at run time.

Both browser remotes carry the saved scene's revision through confirmation to
`POST /scenes/{name}/apply`. A changed or removed scene returns
`CONFIG_CHANGED` before speaker I/O. Once accepted, a recall executes the
admitted definition even if a later edit reuses the name. Source readiness,
live topology and house policy still apply to that execution.

On the dashboard, choose **Volume transition** before selecting a scene.
The review shows the requested duration. Immediate recall omits the fade.
A timed recall sends `fade_secs` alongside `expected_revision`. For example,
a client can submit `{"fade_secs":15,"expected_revision":"<revision from GET>"}`.
Older scene responses without revisions retain the existing definition and
topology checks. Callers can still submit an empty apply body.

Omitting the option preserves existing caller behavior. Even those calls
compare the row observed at admission before the final store mutation, but an
explicit revision also protects the interval between the caller's review and
the start of the request.

## Regression coverage

Phone editor coverage runs with:

```bash
node --test scripts/test-scene-editing.cjs scripts/test-remote-scenes.cjs \
  scripts/test-dashboard-scenes.cjs scripts/test-schedule-editing.cjs
```

The editor tests exercise the actual panel's edit, review and save flow, exact
typed-definition round trips, room scopes, DJ fields and expiry, repeated
tracks, source replacement, concurrent edits, cancellation and uncertain saves.
Retained-source cases also cover queue bookmarks and backups, URI metadata,
favorites, frozen native occurrences, implicit playback, removal of an earlier
group and exact source confirmation after saving.

The server's retained-source regressions cover complete private source
preservation, exact configuration undo, revision and author checks, physical
queue identity and a competing private-source edit during preparation:

```bash
cargo test -p fsonos-api --lib surface::scenes::retained
```

The focused scene, native-selection and routine JavaScript run passed 270 tests.
The changed Rust files pass the pinned formatter. The new Rust tests still
require execution: the workspace check was killed while compiling the unchanged
`asupersync` dependency, before project code was checked.

The CLI/MCP regression cases exercise create-only authoring, matching
replacement, stale captures and queue backups, stale deletion, successful
conditional removal, and preservation of the selected daemon's authority.
The real daemon/simulator cases use the committed e2e harness and SQLite store.
A localhost transport regression checks that stdio DELETE forwarding retains
the exact revision body, while tool tests check advertised schemas and
no-fallback behavior after refused, lost or malformed replies.

Targeted commands:

```bash
cargo test -p fsonos-cli --test e2e_mcp_daemon_config
cargo test -p fsonos-cli --bin fsonos scene_cmd::tests
cargo test -p fsonos-cli --bin fsonos stdio_deletion_retains
cargo test -p fsonos-mcp --lib tools::scenes
```

Native regressions in `NativeSceneManagementTests.swift` cover conflicts after
the final confirmation read, create-only name collisions, hidden metadata
changes, exact revision bytes, retained drafts and uncertain acknowledgements.
Run them with `swift test --package-path apps/apple -Xswiftc -warnings-as-errors`.
