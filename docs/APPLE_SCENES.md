# Scenes in the native Apple remote

**House → Scenes** captures the current house, authors custom definitions,
edits saved scenes, reviews replacements and deletion, and applies saved scenes. Browsing and deleting
stored definitions do not require a selected or reachable speaker. Saving requires
the daemon's current room inventory; applying still uses the selected group to
anchor a house-wide review. A scene is never restricted to that selected group.

## Capture and create

**Remember this moment** names a capture of every connected house group. Review
shows the affected household-qualified groups; confirmation asks the daemon to
capture their music, membership, room levels and mutes at that moment. The remote
does not manufacture a scene from its cached playback display. Saving changes
only the scene store and does not send speaker commands.

**Create custom scene** opens a guided draft with optional groups, source and
play/pause settings, room levels, and mutes. Each group has one leading room and
its exact members, all in the same household. A room cannot appear in two groups.
Room levels and mutes can be saved without defining any groups; unlisted settings
remain unchanged when applied. New music sources require an explicit Play or
Pause selection. Empty custom definitions are rejected, because the daemon
interprets an empty PUT body as a request to capture the live house.

Source choices include keeping the current source, a searchable list of playable
Sonos favorites from the chosen household, a complete music URI or Spotify track,
album, artist, playlist, show or episode link, and the DJ's listed moods or automatic
time-of-day program.
Favorite titles must be unique within that household: scenes retain the title,
so selecting an ID does not make a duplicate title safe for later application.
Source reads are bound to the draft group, leading room and source kind; a late
response cannot fill another household's picker. Neither source selection nor
moving a slider sends a write.

**Keep draft** hides the composer while preserving its unsent settings. A
cancelled review, panel switch, playback selection change or suspension also keeps
the draft. **Continue your draft** returns to it. Creating another custom scene
or choosing an explicit custom replacement starts a new definition.

## Replacement and deletion

### Edit a saved scene

Choose **Manage → Edit saved scene** to load its existing groups, room volumes,
mutes and playback settings into the composer. The name stays fixed so existing
routines keep using it. The app reads the current saved revision and resolves
each original reference to its physical room and household before opening the
edit. An unresolved or ambiguous room requires a new house read.

Each group initially uses **Keep the saved source**. This retains captured queue
bookmarks and backups, complete renderer metadata, resolved favorites, native
playlist references, frozen native selections, ordered Spotify tracks, DJ
directions, and physical inputs. Captured queue contents and private renderer
fields remain on the daemon; the app sends a reference to the original group
with the exact saved-scene revision. Keeping a source does not require its old
favorite or catalog entry to remain browsable.

Change the rooms that play together, levels, mutes and future playback settings,
or remove a group. Unchanged room references keep their bare or household-scoped
form; unchanged members keep their saved order. Original track repetitions,
full titles, DJ duration in seconds, and unspecified playback intent stay intact.
The source stays on its original leading room. To choose another leader, first
explicitly select a new source; this never silently moves a captured queue to
another speaker.

**Review changes** shows the complete resulting definition and the definition
being replaced. Confirmation rereads the saved row and physical room identities,
then sends one conditional save. A competing scene edit or replacement speaker
requires a new review. A successful receipt must contain the expected concrete
saved sources, not merely echo the temporary references. Cancel, navigation and
suspension preserve the unsent draft; a sent request retains its original scene
attribution. Lost or contradictory replies remain uncertain and are never
automatically repeated. Editing and saving do not change current playback.

### Replace or remove a definition

Entering an existing name or using a scene's **Manage** menu produces an explicit
replacement review, including the previous definition. Scene names follow the
daemon's ASCII-only case equivalence and its 64-Unicode-scalar length limit.
Case-only replacement preserves the requested new spelling; it does not confuse
distinct Unicode names. The complete previously observed row is reread before
review and confirmation. A scene added, changed or removed by another controller
requires a fresh review.

**Replace with a custom definition** deliberately starts with blank settings.
Use **Edit saved scene** to keep existing settings and sources. The stored
definition remains untouched until either operation is reviewed and confirmed.
Capturing the house again records its current music through the daemon's own
metadata handling.

**Review deletion** shows the exact stored definition and sends one DELETE only
after confirmation. It needs no room reads. Replacement and deletion are store
changes and cannot be undone from Activity. They do not change current playback;
schedules referring to the scene name will use the replacement or need another
scene after deletion.

## Saved Sonos playlist sources

Scenes authored through the web remote or CLI can use a saved native Sonos
playlist. The Apple remote lists, inspects and applies those scenes, retaining
the playlist's exact household, `SQ:` ID and catalog title. Its details show all
three. Review and confirmation compare the retained identity along with the
rest of the saved definition, even if its name and saved timestamp are unchanged.

Applying such a scene asks the daemon to load the playlist's **current contents**
from that exact household and replace the group's queue. Review does not freeze
the playlist's track list. A renamed or missing playlist requires saving the
scene again; it is never substituted by title in another household. A source
with playback disabled is shown as **Ready without playback**. Ordinary undo
cannot restore the queue contents replaced by this operation.

**Edit saved scene** can retain these playlist references while changing groups,
levels, mutes or playback intent. The native custom composer still offers its
existing source choices for explicit replacements. Use the web remote or CLI to
author a new whole-playlist source; an existing reference is never reconstructed
from its display fields.

## Apply and review guarantees

Expand a saved scene to inspect every coordinator, member, source, playback
setting, level and mute. **Review scene** reads the house and saved definition;
**Confirm once** reads them again before one `POST /scenes/{encoded-name}/apply`.
The optional **Transition** control requests a 1–60 second fade for scene levels.
The daemon remains authoritative for policy, fade support and partial outcomes.
Results preserve every failed step, skipped room and policy note.

Scene capture, custom save, deletion, playback, schedules and Undo share one
`CommandReviewSession` gate. Only one review is current, and confirmation consumes
it before awaiting more I/O. Explicit definitions check room topology, favorite
identity/content and DJ mood constraints again before PUT. A successful save
receipt must match every authored field; the daemon's additional favorite URI
is the one allowed enrichment. Capture receipts describe the daemon's actual
capture, rather than an assumed local snapshot.

The final save includes the reviewed `expected_revision`; a newer saved definition
is preserved even if it changes after the final preflight read. This condition
does not freeze speakers or reserve the house topology. Lost, cancelled or
malformed write acknowledgements remain uncertain and are never retried. Late
receipts stay attributed to the original scene across navigation and suspension.
Failed list reads remove stale actionable rows. Reviews scroll independently of
their confirmation buttons.

Run `swift test --package-path apps/apple -Xswiftc -warnings-as-errors`.
Production codec, actor, transport and screen-model tests cover authoring,
capture, exact payloads, source drift, replacements, deletion without rooms,
fade requests, cancellation, uncertain receipts and preserved drafts. Saved-playlist
regressions cover mixed source catalogs, malformed or mismatched identities,
exact Unicode titles, identity changes during review, silent loading, cancellation
and lost acknowledgements without replay. `NativeSceneEditingTests.swift` adds
retained-source edits across all supported source kinds, member ordering and room
scope, source replacement, group removal, changed private revisions, physical
identity checks, cancellation and late receipts. The editing additions passed
static Swift syntax parsing in their implementation environment; Swift compilation
and test execution remain pending because that environment has no Swift toolchain.
Linux
execution does not validate SwiftUI; Apple SDK builds and physical-device
acceptance cover the platform boundaries separately.
