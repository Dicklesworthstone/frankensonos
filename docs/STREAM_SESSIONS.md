# Local streaming sessions

A live computer-audio stream belongs to the computer running capture. Each
`fsonos stream ROOM` invocation registers a randomly identified local session
before discovery and prints its id. Another terminal, script or local agent can
inspect it and request a clean stop:

```bash
fsonos stream Kitchen --input alsa_output.example.monitor

# From another terminal on the same computer and with the same data directory:
fsonos streams
fsonos --json streams status
fsonos streams status SESSION_ID
fsonos streams stop SESSION_ID
fsonos streams status SESSION_ID
```

Use the complete 32-character id printed by the stream. `streams` and
`streams status` list retained sessions, newest first. An exact id selects one
session, including its final outcome after the capture process exits. A changed
room name cannot redirect a stop request to another session.

The plural command leaves existing capture syntax intact: `stream status`
still streams to a room named “status”, and `stream stop` to a room named
“stop”. Trailing application arguments keep their existing meaning.

## What status means

| Phase | Meaning |
|---|---|
| `preparing` | The local owner is discovering the room, capturing its prior state or preparing audio. |
| `streaming` | Capture and playback startup completed; the owner is running the stream. This does not prove audible playback or lip sync. |
| `stopping` | Cleanup is underway, or cancellation was requested. Restoration is not yet confirmed. |
| `completed` | The owner saved a final outcome without a reported operation or cleanup error. Inspect the restoration fields too. |
| `failed` | A final outcome contains an operation or cleanup error. |
| `unavailable` | The control endpoint could not be observed and no final receipt exists. Process exit and playback restoration are unknown. |

A stop acknowledgement is a cooperative cancellation request. A command already
in flight may finish before the owner reaches cleanup. Read status again for
the final outcome; the stop request itself never claims that playback was
restored. Repeating a stop against a completed session returns its retained
outcome.

The final `outcome` separates whether playback dispatch was attempted,
`playback_restored`, any `restoration_detail`, and operation/cleanup
`errors`. An ownership check may intentionally preserve a newer source,
group, pause or changed queue. That is reported as incomplete restoration with
a reason, even when the session otherwise completed normally.

## Cleanup and local scope

Cancellation uses the same path as Ctrl-C. The owner ends synchronization,
stops its launched application, checks ownership and restores prior playback,
then stops capture and removes its owned temporary output. Audio remains
available while playback restoration is being checked. A failed or uncertain
Play request still enters restoration because the source may already have
changed.

The control listener binds only IPv4 loopback, separately from the read-only
MP3 listener on the speaker-facing LAN address. Private session files retain
the endpoint and an independent random token; public status never returns
either. A session id, port or saved process id alone cannot authorize stopping
a different process. There is no PID signalling or automatic playback replay
when an old process disappears.

Use the same `--data-dir` as the capture process. Session control does not
perform discovery or contact speakers. An explicit `--daemon` or
`--daemon-url` is rejected because these are controls for capture on this
computer. Offline `--latency-wav` measurement remains a finite local operation
and does not register a live session.
