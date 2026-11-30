# Moving queue playback safely

A normal move within one household uses native group coordination whenever
the players support it. Cross-household transfers with **fsonos move --copy**
and the fallback for unsupported coordination must copy the source queue.
Both now stage the replacement before removing anything already queued at
the destination.

Queues may mix Spotify songs and podcast episodes, including repeated
occurrences. Within one household, a copied queue retains its complete observed
native resources and service metadata. This evidence lets already playable
music move without an unrelated Spotify favorite. The same native replay
evidence used by queue backups can recover missing Spotify queue metadata from
the observed selected track; incomplete or conflicting account evidence still
refuses the transfer before changing either room.

Across households, Spotify occurrences are rendered with the destination
household's own linked service parameters. Episodes use only that household's
service id, with no track-only account flags or descriptor. Spotify's
case-sensitive catalog ids are preserved. Artist and show entries must already
be expanded before a queue can be copied; their container does not stand in
for an exact occurrence. Direct Spotify sources retain native metadata within
their household and relearn destination linkage when crossing households.
Missing destination linkage leaves both rooms untouched.

## What a queue transfer does

1. Read the complete source queue and prepare its native replay metadata, or
   learn destination renderer parameters when crossing households. Keep
   duplicate occurrences, the selected slot,
   elapsed position, transport intent, and known shuffle/repeat mode.
2. Read the destination's complete queue and verify its current group,
   coordinator boot sequence when available, source, selected occurrence,
   transport state, position, and known mode. Refuse an unreadable or
   oversized combined queue before sending Stop.
3. Stop the reviewed destination without an audible Play/Pause cycle.
   Append incoming occurrences after the existing queue. Each acknowledged
   append is read back; an uncertain append requires the complete expected
   prefix and suffix. No append or Stop is replayed.
4. Read back the entire original prefix and incoming suffix together. Only
   then remove the original prefix once, using the player's nonzero queue
   revision. A lost removal reply is resolved by reads. A write blocked by
   an ownership check cannot be turned into success by another controller
   making a similar edit.
5. Select the committed queue and restore its mode, selected slot and time.
   Start it only if the source was playing. Each source-selection, seek and
   Play command is sent once. A lost or malformed reply can still complete
   that step when fresh reads prove its exact effect, unchanged queue and
   original destination ownership. Confirm destination playback, then recheck
   the original source before stopping it.

This retains the destination's original entries when an incoming track is
refused, an append cannot be proven, or the original prefix changes during
staging. Unsupported native range removal fails with the original prefix
still present; there is no clear-all fallback.

## Failure behavior

This is a sequence of speaker operations, not an atomic transaction. After a
failure the destination may be stopped and may contain an appended suffix.
After a confirmed prefix removal, a later playback failure cannot bring the
old entries back automatically. Read the current queue before retrying.
A final command whose effect cannot be confirmed retains its original error
and does not stop the original source. A definite speaker refusal or cancellation is
not treated as a lost acknowledgement; neither permits another playback write.

The source is not stopped unless destination playback is confirmed and the
source still matches the playback that was copied. A destination reporting
`ERROR_OCCURRED` cannot confirm a playing transfer, even when its transport
state still says `PLAYING` or `TRANSITIONING`. This check also applies to the
final playback observations, so a late renderer failure cannot release the
source. Missing or vendor-specific status values remain distinct from an
explicit renderer error; they do not prevent otherwise confirmed playback. A new destination source,
seek, mode, group, or reboot stops reconstruction when observed. The native
revision check also rejects a queue edit in the final read/write race.
Independent controller actions cannot be made atomic with these reads.

Direct streams and single-source URIs continue to use their existing loading
path. Native same-household handoff does not rebuild the queue.

When native handoff is unavailable, the copied move also waits for every
original companion room to join the destination before stopping the source.
The confirmation includes stereo-pair halves and satellites, not just visible
room names. A delayed join can complete within the move's settle window; an
ignored or unconfirmed join leaves the original source playing and reports an
incomplete transfer. The copied source, exact queue revision, ordering mode and
playback state are checked again after regrouping. A listener takeover or
renderer failure during that wait cannot stop the old source. Paused transfers
remain silent throughout.

## Regression coverage

The moving_queue_staging_sim suite exercises S1-to-S2 and S2-to-S1 transfers
through the localhost SOAP simulator: repeated tracks, silent paused-source
loading, lost and malformed acknowledgements, refused or unapplied appends,
a changed prefix of the same length, owner seeks/source/mode changes, ignored
removal, and a native revision race. Completion regressions also cover applied
and unapplied source/seek/Play commands, unavailable readbacks, definite
refusals, cancellation, and listener source/queue/mode changes after a reply is
lost. Paused moves stay silent and duplicate occurrences retain their exact
selected position. Existing moving and play-mode suites
continue to cover delegation fallback and release of the source only after
read-back.

The `moving_direct_sim::renderer_status` cases cover explicit renderer errors
with playing or transitioning state, errors appearing only at later confirmation
reads, lost Play replies, missing/vendor status values, replacement of an old
failed destination, silent paused transfers, and native-delegation fallback.
These cases cover both S1-to-S2 and S2-to-S1 directions where applicable.

Run:

    cargo test -p fsonos-core --test moving_direct_sim

    cargo test -p fsonos-core --test moving_queue_staging_sim
    cargo test -p fsonos-core --test moving_spotify_sim
    cargo test -p fsonos-core --test move_delegation_sim
    cargo test -p fsonos-core --test move_play_mode_sim --test moving_sim
    cargo test -p fsonos-core moving::replay
