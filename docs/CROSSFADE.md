# Crossfade between queue tracks

Read or change a listening group's native crossfade setting through the CLI,
HTTP API or MCP. A room that belongs to a group addresses its current coordinator.
The command changes only the setting: it does not restart a track, seek, alter
the queue, switch sources, change volume or resume paused playback.

```sh
fsonos crossfade Kitchen
fsonos crossfade Kitchen on --expected-enabled off
fsonos crossfade Kitchen off --expected-enabled on
```

The second argument is an explicit `on` or `off`; leaving it out reads the
setting. `--json`, daemon selection and `--direct` follow the other controls.
An expected setting rejects a change if another controller changed it after
the previous observation. It is a precondition, not an atomic device lock.

Crossfade applies to transitions between queued tracks. It can be configured
while another source, such as radio or TV, remains selected. The controller
does not load the queue to make the setting take effect. Shuffle/repeat and DJ
ordering are independent of crossfade; this setting does not change track order.

## HTTP and agents

`GET /zones/{room}/crossfade` returns the observed coordinator room, `enabled`
and `queue_active`. Unknown or unsupported readings return an error rather than
an assumed disabled setting. `POST /crossfade` takes:

```json
{"zone":"Kitchen","enabled":true,"expected_enabled":false}
```

The MCP tools are `get_crossfade` and `set_crossfade`, with the same fields.
Read access follows the ordinary read policy. Changes are authorized as
`set_crossfade` in the `playback` class and recorded in the action log.

The response includes `state`, `changed`, `recovered` and `logged`. A no-op sends
no setting write. A lost or malformed write response is followed by observation
on the original group and source, never by an automatic second write.
`recovered: true` means the requested setting was observed despite that response
failure; it does not prove which controller caused the observed value. An
unconfirmed result is `OUTCOME_UNCERTAIN`; read the original group before another
change. `logged: false` does not revoke a confirmed result or authorize replay.

## Live state and restoration

The coordinator's `CurrentCrossfadeMode` AVTransport event updates live state.
`GET /zones/{room}/state` includes optional `crossfade`, and `zone.state` events
include it whenever it changes, including an explicit `false`. Periodic recovery
reads repair missed events without allowing older reads to replace newer events.

Snapshots retain known crossfade values. Explicit undo is the existing
best-effort **full playback snapshot restore**, which may also restore playback,
grouping, position and levels; it is not a crossfade-only toggle. Incomplete or
uncertain changes do not claim an undo snapshot. If the setting, source or group
changes again while the action is being recorded, or a member's after-state
cannot be read, the confirmed change remains logged without claiming undo
ownership. A later crossfade change also blocks ordinary snapshot undo.
Captured queue scenes and queue backups retain their known setting, while
legacy snapshots leave it unknown.
Interrupted announcements preserve a crossfade setting they did not change.

The wire contract uses AVTransport `GetCrossfadeMode` / `SetCrossfadeMode`,
`InstanceID=0`, and `CrossfadeMode`; GENA reports `CurrentCrossfadeMode`. See the
[generated Sonos service schema](https://sonos.svrooij.io/services/av-transport.html)
and [SoCo's coordinator implementation](https://github.com/SoCo/SoCo/blob/master/soco/core.py).

Regression sources cover S1/S2 coordinator routing, on/off, paused and non-queue
sources, unchanged queue contents and position, stale preconditions, policy,
lost responses, full undo, later listener changes, incomplete after-state reads,
live events and recovery. Execution results are reported separately;
simulator control does not establish acoustic crossfade
quality or timing on physical speakers.
