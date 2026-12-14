# COMPREHENSIVE PLAN FOR FRANKENSONOS

> A memory-safe Rust end-run around Sonos's own software. Control the Sonos
> gear **you already own**, on **your own LAN**, reliably, from a CLI, an HTTP
> API, and an MCP server — so AI agents can act as a tasteful DJ for you and so
> the system stops being frustrating.

**Status (2026-10-22):** every workflow in §1 is implemented and runs end to
end against `fsonos-sim`; on the owner's real house discovery, control,
favorites, Spotify rendering and the inaudible self-test have run, while the
DJ awaits the owner's first Spotify sign-in and the daemon a boot-time
service the macOS Local Network permission allows (§9 has each milestone's
code and house status). This document is the self-contained source of truth. A fresh contributor (human or agent) should be able to read
this and start implementing without asking for clarification.

**Date:** 2026-10-06. **Toolchain:** Rust `nightly-2026-08-31`, edition 2024.
**Repo:** <https://github.com/Dicklesworthstone/frankensonos>.

---

## 0. Why this exists (the "why", at length)

The owner has spent a great deal of money on Sonos hardware across two
households and finds the official software unreliable and frustrating. The
legacy **S1** household (Play:5 Gen 1 units plus two Bridge ZB100s) is on the
final, now-unsupported S1 firmware line; the **S2** household (Play:1, Sonos
One Gen 1) is current. Streaming is almost entirely **Spotify Premium**. The
owner wants three things:

1. **Reliability and control** — a system that reliably discovers every
   speaker, shows true group topology, and plays what it is told, instead of
   phone apps that lose devices or refuse to start playback.
2. **A real "DJ"** — an agent that plays a pleasant, varied stream of whatever
   music the owner likes, learned from the owner's *own* Spotify account
   (liked tracks, saved albums, followed artists, playlists, top artists and
   tracks, recent listening) and overridden by preferences the owner sets by
   hand (genres, artists, eras or moods to favor or avoid, energy, explicit
   content), with sensible variety and anti-repeat, controllable by voice/agent
   with no phone in hand. The DJ is not tied to a genre: it spans whatever the
   owner's library spans. Classical music is one case it handles with care
   (multi-movement works play whole and in order, §12.1), not its premise.
3. **Agent-native** — first-class control surfaces so personal AI agents (Meta
   Muse on this Mac, Grok, OpenAI "dots", Claude) can manage the house audio
   through a stable, documented API and MCP tools — including from off-LAN over
   Tailscale.

The official stack does all of this badly or not at all (notably, the Spotify
Web API *cannot* start playback on a Sonos; see §6). The mature open-source
controllers — **SoCo** (Python), **node-sonos** / **node-sonos-ts** (JS), and
**Home Assistant's Sonos integration** — prove that a local controller talking
the devices' own UPnP/SOAP protocols is reliable and complete. FrankenSonos is
that controller, rebuilt in memory-safe Rust on the owner's "franken" library
stack, with an agent-native surface and a DJ brain on top.

### Non-goals / explicit scope boundary (read `docs/SCOPE.md`)

This project is **interoperability with hardware the owner possesses**, the
same category as SoCo and Home Assistant. It is **not**:

- a tool to defeat authentication, DRM, or access controls on anything;
- a tool to extract, exfiltrate, or crack credentials or secrets;
- a tool that targets devices or accounts the owner does not control;
- (for the autonomous swarm) firmware reflashing or binary reverse-engineering.

Custom/alternative **firmware** for the owner's own devices is a *possible,
much-later, human-led research track* only. It is **out of scope for the
autonomous agent swarm** and is not required for any of the three goals above —
external UPnP control already achieves them. Reflashing risks bricking devices;
treat the externally-controlled daemon as the product. See `docs/SCOPE.md` for
the authoritative in-scope / out-of-scope list every contributor must follow.

---

## 1. What success looks like (user-visible workflows)

1. **Discover & inspect.** `fsonos discover` lists every player across both
   households with room, IP, model, generation, and group membership — every
   time, deterministically. `fsonos zones` prints the live topology.
2. **Direct control.** `fsonos play "Living Room" spotify:track:...`,
   `fsonos pause "Kitchen"`, volume/group/ungroup — all fast and correct,
   addressing the **coordinator** of the target group automatically.
3. **The DJ.** `fsonos dj start "Living Room"` begins a varied set of the
   music the owner likes on Spotify, shaped by the owner's own preference
   overrides; `dj skip` advances; the daemon keeps the queue fed and avoids
   recent repeats. An agent can do the same via MCP:
   `dj_start`, `dj_skip`, `play`, `set_volume`, `list_zones`.
4. **Always-on daemon.** `fsonos serve` runs a long-lived process that holds
   live state via GENA event subscriptions (no polling storms), exposes the
   HTTP API and the MCP server, and keeps the DJ running. Managed by launchd on
   the Mac mini that sits on the speaker LAN.
5. **Off-LAN via Tailscale.** An agent on any tailnet device reaches the daemon
   over Tailscale; the daemon is the only thing fronted — the speakers never
   leave the LAN.
6. **Diagnose and set up.** `fsonos doctor` says what is broken and how to fix
   it; `fsonos setup` takes a fresh install to first playback (§12.2).
7. **Agents read before they act.** Zone state, favorites, library search, and
   recent plays are tools too, and every error carries a code and a fix
   (§12.3).
8. **Guardrails.** Volume caps, quiet hours, an action log, and undo apply to
   every agent action on every surface (§12.5).

---

## 2. Environment (ground truth for this deployment)

- **Build/runtime host:** a Mac mini (macOS, arm64) that sits directly on the
  speaker LAN and is also on the tailnet, so the daemon reaches every player
  locally and is reachable by off-LAN agents over Tailscale. This is the
  machine the daemon runs on.
- **Builds** offload to the `rch` fleet (remote cargo). `cargo` is the gate;
  `rch` is just where it runs. The pinned nightly builds cleanly there.
- Household/device specifics (IPs, MACs, serials) are **site data** and live in
  a local, git-ignored inventory file — never in the repo. The daemon learns
  them at runtime via discovery; a direct-seed fallback list may be kept
  locally (`local/seeds.toml`) for networks where SSDP is flaky.

---

## 3. Architecture

A single Cargo workspace, one binary (`fsonos`) that is both CLI and daemon,
and a library split so the four implementation lanes own disjoint crates:

```
crates/
  franken-dns    Product-neutral DNS codec and scoped, clock-injected mDNS browser.
  fsonos-types    Pure domain vocabulary (Player, ZoneGroup, Track, ...). No I/O.
  fsonos-proto    LANE A: SSDP discovery, UPnP/SOAP control, GENA eventing, DIDL.
  fsonos-core     LANE B: inventory, topology, grouping, control orchestration,
                          durable store (fsqlite). The daemon's brain.
  fsonos-spotify  LANE C: Spotify Web API (library reads) + the DJ engine.
  fsonos-api      LANE D: HTTP control API (fastapi_rust), Tailscale-fronted.
  fsonos-mcp      LANE D: MCP server (fastmcp_rust) — agent tools.
  fsonos-cli      LANE D: `fsonos` binary — CLI + `serve` daemon wiring.
```

**Design principles** (mirrored in `AGENTS.md`):

- **Pure core, I/O at the edges.** Protocol encoding/decoding (SOAP envelopes,
  DIDL, SSDP messages, GENA headers) and DJ selection are pure functions,
  unit-tested without a network. I/O sits behind traits (`Transport`, `Store`)
  so the franken async stack is wired in one place.
- **Coordinator-addressed control.** Group-wide commands (play/pause/volume for
  a group) target the group's coordinator; the core resolves it.
- **Event-driven state, not polling.** The daemon SUBSCRIBEs to GENA events for
  topology/transport/volume and renews before timeout. Polling is a fallback.
- **Two households, cleanly.** S1 and S2 differ (music-service account
  linkage, Queue service, SonosNet vs WiFi). The model carries a `Generation`
  and the control paths branch where the protocols genuinely differ.
- **`#![forbid(unsafe_code)]`** at every crate root. This workload has no reason
  for unsafe.

---

## 4. The franken stack & the dependency recipe (highest integration risk)

FrankenSonos is built on the owner's Rust libraries. Bead `FND-DEPS` wired
them and proved each with a real test; the exact lines live in the workspace
`Cargo.toml`:

| Library | Role in FrankenSonos | Source (wired + proven) |
|---|---|---|
| **asupersync** `0.5` | async runtime: TCP/UDP(+multicast), HTTP/1.1 client+server, TLS, timers, structured concurrency, cancellation (`Cx`) | crates.io `"0.5"` → `0.5.0`, feature `tls-webpki-roots` |
| **fsqlite** (frankensqlite) `0.4.9` | durable local store (device/library caches, play history, DJ + render params) | crates.io `=0.4.9`, feature `async-api` |
| **fastmcp** (fastmcp_rust) `0.10` | MCP server (stdio + streamable HTTP) | git `fastmcp_rust@03b5274…` (`fastmcp-rust` + `fastmcp-server`) |
| **fastapi** (fastapi_rust) `0.4` | HTTP control API | git `fastapi_rust@cb9d729…`, `default-features = false` |
| **rano** | *human-operated* LAN diagnostic only; NOT a build dep | n/a |

**Integration hazards (each found and resolved empirically in `FND-DEPS`):**

1. **One asupersync.** fastmcp pins `=0.5.0`; fastapi and fsqlite 0.4.9 require
   `0.5.0`; `asupersync = "0.5"` resolves the whole graph to that single
   version, so `Cx` is one type everywhere. Never path/git-dep asupersync (the
   local checkout is `0.6.0` and would fork the type universe).
2. **fsqlite comes from crates.io `0.4.9`, not git `2633b38`.** That rev is
   fsqlite `0.3.18` on asupersync `0.4.10` — am_baseline patches it in only for
   its embedded beads engine; its mailbox DB runs registry `0.4.9`, which shares
   asupersync `0.5.0`. No `bundled` feature exists (from-scratch engine).
3. **fsqlite engine futures overflow a default thread stack** (stack overflow
   in the first round-trip run). Either `Box::pin` the raw `!Send`
   `Connection` futures and drive them on a 32 MiB thread, or use
   `AsyncConnection` (`async-api`): a `Send` handle over fsqlite's own 32 MiB
   worker thread whose `*_sync` methods fit the synchronous `Store` trait.
4. **fastmcp `#[tool]` needs `fastmcp-server` as a direct dependency**: its
   expansion names `::fastmcp_server::promote_legacy_tool_content` by absolute
   path at this rev.
5. **fastapi `#[get]`/`#[post]` macros cannot be used**: they emit
   `#[allow(unsafe_code)]` for a Linux `link_section` route registry, which is
   incompatible with the workspace `forbid(unsafe_code)`. Register handlers with
   `App::builder().get(path, handler)`.
6. **asupersync's h1 server rejects every request by default**
   (`HostPolicy::RejectUnknown` → 421 Misdirected Request). Each listener — the
   GENA sink above all — must set `Http1Config::host_policy` to the Host values
   it serves (the address the players are given in the SUBSCRIBE callback).
7. **No `bundled`, no Tokio, no reqwest.** All networking is asupersync (tokio
   is in `Cargo.lock` only via asupersync's wasm32 target).

**Real API shapes** (verified against the local library sources — use these,
don't reinvent):

- Runtime: `asupersync::runtime::RuntimeBuilder::current_thread().with_reactor(asupersync::runtime::reactor::create_reactor()?).blocking_threads(0,16).build()?` then `rt.block_on(async { … })`. Inside, get the context with `asupersync::Cx::current()`.
- UDP multicast (SSDP): `asupersync::net::UdpSocket::bind(addr).await`, then `sock.join_multicast_v4(Ipv4Addr::new(239,255,255,250), Ipv4Addr::UNSPECIFIED)?`, `send_to`, `recv_from`.
- HTTP client (SOAP/Spotify): `asupersync::http::Client::default_for_runtime(cx)`, `.post(url).header(..).body(..).send(cx).await` → `resp.status: u16`, `resp.body: Vec<u8>`.
- HTTP server (GENA callback sink): `Http1Listener::bind_with_config(addr, handler, Http1ListenerConfig::default().http_config(Http1Config::default().host_policy(HostPolicy::allow_list(hosts)))).await?` (`HostPolicy` is `asupersync::http::h1::server::HostPolicy`), then `.run(&rt.handle()).await`; stop with `listener.shutdown_signal()`. Proof: `crates/fsonos-proto/tests/asupersync_http.rs`.
- fsqlite: `fsqlite::Connection::open(path).await?`, `.execute_with_params(sql, &[SqliteValue::…]).await?`, `.query(sql).await?` → `Vec<Row>`, `row.get(i) -> Option<&SqliteValue>`, `.close().await`; placeholders `?1,?2`. `Connection` is `!Send` — box its futures, run on a 32 MiB thread. Or `fsqlite::AsyncConnection::open_sync(path)?` with `execute_sync` / `execute_with_params_sync` / `query_sync` / `close_sync`. Proof: `crates/fsonos-core/tests/fsqlite_roundtrip.rs`.
- fastmcp: `#[tool(description="…")] async fn play(ctx:&McpContext, args…) -> McpResult<String>` (with `use fastmcp::prelude::*`); build with `fastmcp::auto::server_builder(name, ver).tool(Play).build()`; run `.run_stdio_with_cx(&cx).await` (never returns). Proof: `crates/fsonos-cli/tests/mcp_stdio.rs` (`fsonos mcp`, initialize → tools/list → tools/call `echo`).
- fastapi: `fn health(_: &RequestContext, _: &mut Request) -> Ready<Response>` returning `Response::json(&dto)`; `App::builder().get("/health", health).build()`; serve with `TcpServer::new(ServerConfig::new(addr)).serve_on_app(&cx, listener, Arc::new(app))` (or `fastapi::serve(app, addr)`). Proof: `crates/fsonos-api/tests/health.rs`.

---

## 5. Lane specifications

Each lane owns disjoint crates (no file contention). `FND-DEPS` is the shared
prerequisite that wires the franken deps; until it lands, lanes build their
pure logic (encoding, selection, DTOs) which needs no franken deps.

### LANE A — `fsonos-proto` (interoperability protocol layer)

Owner goal: talk to the owner's players exactly as SoCo/node-sonos do.

The standalone `franken-dns` crate supplies bounded, lossless DNS messages and
a deterministic mDNS browser with caller-owned packets, time and interface
scopes. The live Sonos transport uses that browser for duplicate refresh,
TTL expiry, exact goodbyes, cache-flush replacement and missing-record queries
within the survey deadline. Sonos metadata interpretation remains in this lane.
See [DNS and mDNS discovery](docs/DNS_DISCOVERY.md) for the public API and tests
supporting upstream bead `frankensonos-fos-ucr-24-glf` (GitHub issue #11).

- **SSDP discovery.** `M-SEARCH` for `urn:schemas-upnp-org:device:ZonePlayer:1`
  on `239.255.255.250:1900`; collect `LOCATION` URLs; fetch and parse each
  `…/xml/device_description.xml`. SSDP returns one household per scan — iterate
  and also support a local direct-seed list. (Message build + parse are done;
  wire the multicast socket.)
- **UPnP/SOAP control** against `:1400`: AVTransport (play/pause/next/seek,
  `SetAVTransportURI`, queue ops), RenderingControl (volume/mute/bass/treble),
  GroupRenderingControl (group volume), ZoneGroupTopology (group structure),
  ContentDirectory (browse favorites/queue), MusicServices + SystemProperties
  (service accounts), DeviceProperties, and (S2) Queue. Envelope + SOAPACTION
  builders are done; wire dispatch via `Transport` over the asupersync client,
  and write per-action request/response (un)marshaling. *As built:*
  AVTransport, RenderingControl, GroupRenderingControl, ZoneGroupTopology and
  ContentDirectory cover every goal (Spotify linkage is learned from the
  household's favorites, §6), so MusicServices, SystemProperties,
  DeviceProperties and the S2 Queue service are not wired.
- **GENA eventing.** SUBSCRIBE with a callback URL to an asupersync HTTP sink;
  parse NOTIFY `LastChange` docs into typed state deltas; renew before timeout;
  UNSUBSCRIBE on shutdown. (Header build + timeout parse are done.)
- **DIDL + URIs.** DIDL-Lite metadata and the `x-sonos-spotify:` URI. Critically
  the `sid`/`flags`/`sn` and the `SA_RINCON<type>…` descriptor and item-id
  prefix are **per-household** and are discovered from the household's own
  favorites via ContentDirectory — never hard-coded. (Builder takes them as
  params; add the "learn params from favorites" routine.) *As built:* a
  track's parameters are always learned; an album or playlist uses its own
  household's container favorite when there is one, and otherwise fixed
  container flags and item-id prefixes (`fsonos-proto/src/didl.rs`), which
  the audible self-test is to prove or replace on real players (bead sbj9.6).

Reference ground truth: svrooij **sonos-api-docs**, SoCo, node-sonos(-ts),
Home Assistant `sonos`. Port behavior, not code wholesale (respect licenses).

### LANE B — `fsonos-core` (the brain)

- **Inventory & classification.** Fetch/parse device descriptions, classify
  S1/S2, reconcile into `HouseholdState` (players + groups). (Model + a model
  classifier exist.)
- **Topology & grouping.** Maintain live group structure from ZoneGroupTopology
  events; implement group/ungroup/join/leave and stereo-pair awareness via
  AVTransport `SetAVTransportURI` to `x-rincon:<coordinator-uuid>`.
- **Control orchestration.** High-level intents → coordinator resolution →
  `fsonos-proto` calls. One place that knows "play X on room Y" means "find Y's
  coordinator, set its URI, Play".
- **Durable store (fsqlite).** `Store` trait exists with a `MemStore`; add
  `SqliteStore`: device cache, Spotify library cache, play history (for DJ
  anti-repeat), and the learned per-household Spotify render params. Schema +
  migrations; short WAL transactions; never hold a txn across network I/O.
- **Reconciliation loop.** Periodic + event-driven refresh of inventory/topology
  with backoff; health of each player.

Topology events now admit a coherent candidate before replacing a known
household. Missing senders, conflicting identities or addresses, and incoherent
groups preserve the last live inventory and trigger bounded subscription and
discovery recovery. Valid regrouping, bonded speakers, IP changes and real peer
departures still apply. Eight admission cases and two S1/S2 event-stream
regressions have been added; Rust execution remains pending after executor
failures. See [Callback recovery](docs/CALLBACK_RECOVERY.md).

### LANE C — `fsonos-spotify` (library + DJ)

- **Spotify Web API client**, read-only on the owner's **own** account:
  Authorization Code + **PKCE** (helper shape exists). Scope
  `user-library-read` (saved albums, liked/saved tracks, album track lists,
  track metadata) plus the owner-authorized taste scopes the DJ now reads:
  followed artists (`user-follow-read`), the owner's playlists
  (`playlist-read-private`), top artists and tracks (`user-top-read`), recently
  played tracks (`user-read-recently-played`), and artist genre tags where the
  Web API returns them (§12.1). Tokens cached in the local git-ignored auth cache.
  HTTPS over the asupersync client. **The Web API never starts playback** (that
  is Sonos via SMAPI; see §6) — it only *reads taste*.
- **DJ engine** (pure, testable; anti-repeat selector exists). Build a
  candidate pool from the owner's own taste signals, whatever genres they span,
  apply the owner's manual preference overrides and any active steering, then
  pick for pleasant variety: spread across artists, albums and genres (and
  across composers, periods and works when the music is classical), respect
  energy/time-of-day, avoid recent repeats (via `Store` history). Feed the
  coordinator's queue ahead of track end (driven by GENA transport events from
  Lane B). *Current state:* the pool is the owner's whole library in any
  genre (explicit tracks left out by default), with classical works kept
  whole; standing preferences and genre and decade steering have shipped on
  every surface (§12.1).
- **The "enqueue a Spotify track on Sonos" path** is the crux the prior attempt
  got stuck on: it requires the correct `x-sonos-spotify:` URI **and** the
  byte-right DIDL `desc`/item-id for *that household*, learned from its own
  favorites (Lane A/B). Lane C provides the track ids; Lane A/B render them.

### LANE D — `fsonos-api` + `fsonos-mcp` + `fsonos-cli` (surfaces)

- **HTTP API (fastapi_rust).** `GET /zones`, `GET /zones/{room}`,
  `POST /play`, `POST /pause|resume|next|previous`, `POST /volume`,
  `POST /group`, `POST /ungroup`, `POST /dj/{start|skip|stop}`,
  `GET /health`, `GET /openapi.json`. DTOs exist. Bind loopback + the Tailscale
  interface. Clear JSON errors (`{"detail":…}`).
- **MCP server (fastmcp_rust).** Tools: `list_zones`, `play`, `pause`,
  `resume`, `next`, `set_volume`, `group`, `ungroup`, `dj_start`, `dj_skip`,
  `dj_stop`. Served over stdio (for a local agent) and streamable HTTP (for
  tailnet agents). Room-name matching normalizes curly apostrophes (helper
  exists) and is case-insensitive. Like HTTP, an unconfigured MCP listener
  binds loopback and the host's validated tailnet addresses. The shared watcher
  adds and retires both surfaces after login, reconnect, name/address changes
  and logout; failed automatic binds retry independently. Explicit binds stay
  fixed, and `--tailscale off` keeps defaults on loopback. Every MCP request
  retains its own admitted caller and policy; the shared backend grants no
  fallback caller rights. See `docs/DEPLOY.md`.
- **CLI + `serve` daemon.** `fsonos` subcommands are shipped; the
  `serve` command wires: discovery → GENA sink → store → HTTP API → MCP server
  → DJ, under one asupersync runtime, with graceful shutdown. `fsonos service
  install` writes a LaunchAgent in the login session (a systemd user unit on
  Linux) that starts it at login and restarts it on a crash. On macOS 26 a
  launchd-started binary needs the Local Network permission granted once, and
  `GET /health`'s live verdict (and `fsonos doctor`) say when a running
  daemon cannot see the speakers (docs/DEPLOY.md).
- **Tailscale.** Document the deployment: the daemon binds the tailnet
  interface (or uses Tailscale Serve) so tailnet agents reach it; speakers stay
  on the LAN. ACLs restrict who can reach the daemon. No Tailscale on speakers.

The published OpenAPI schemas retain the exact lowercase or snake-case values
accepted and returned by playback, DJ, playlist editing, favorite management,
announcement jobs and library intake. Reviewed source alternatives use the same
`kind` discriminator as their JSON requests, including ordered track selections.
Schema/serde parity and real HTTP request regressions cover these contracts;
the new Rust tests await execution after the build environment became unavailable.

---

## 6. Spotify on Sonos — the hard truth (so no one re-learns it painfully)

- **Spotify Web API cannot start playback on a Sonos.** Spotify Connect targets
  Spotify-certified endpoints; the Web API's "transfer playback" won't drive a
  Sonos renderer. The Web API reads the owner's library and catalog metadata;
  explicit artist requests resolve to actual tracks before local Sonos control.
- **Sonos renders Spotify itself via SMAPI** (the Sonos Music API integration).
  To enqueue a track you hand AVTransport an `x-sonos-spotify:` URI plus
  DIDL-Lite metadata whose `desc` names the Spotify service account
  (`SA_RINCON<service_type>_X_#Svc<service_type>-0-Token`) and whose item id has
  the household's expected prefix. These values are **per-household** (the prior
  attempt confirmed one household used `sid=12&flags=8224&sn=1`, service type
  3079). **Learn them from the household's own favorites**, don't hard-code.
- Track recovery ranks complete observed household templates and, after a
  definite initial SOAP 800 refusal, prefers an alternative to the rejected
  track payload within the existing single retry. Direct playback, silent loads
  and native queue insertion share this selection. Equivalent queue payloads
  cannot consume that retry; ambiguous or completed writes retain no-replay
  behavior. See [Native playback recovery](docs/NATIVE_PLAYBACK_RECOVERY.md).
- **S1 vs S2 differ** in music-service account plumbing. Spotify Premium must be
  linked in the respective app once; the daemon then reuses that linkage. Treat
  S1 and S2 render-param discovery independently.
- **Fallback sources** (if a given track resists SMAPI enqueuing): the owner's
  saved content via ContentDirectory favorites/playlists, or TuneIn/local — but
  the primary path is Spotify-via-SMAPI as above.

---

## 7. Data model & store schema (initial)

`fsqlite` tables (SQL, created by the append-only migration list in
`fsonos-core/src/store/sqlite.rs`; applied versions are recorded in
`schema_migrations(version INTEGER PK, name TEXT, applied_at INT)`):

- `players(id TEXT PK, household TEXT, room TEXT, ip TEXT, model TEXT, generation TEXT, last_seen INT)`
- `zone_groups(id INTEGER PK, household TEXT, coordinator TEXT, member TEXT, updated INT)` (edge list; `id` keeps group order; not `groups`, an SQL keyword)
- `spotify_library(source_uri TEXT PK, title TEXT, artist TEXT, album TEXT, duration_secs INT, is_classical INT, added INT)` — `is_classical` is the DJ-candidacy flag: despite its name it marks a playable track in any genre (in the library, not explicit), and whether a track is classical is judged again when the pool is built (§12.1)
- `play_history(id INTEGER PK, zone TEXT, source_uri TEXT, played_at INT)`
- `render_params(household TEXT PK, sid INT, flags INT, sn INT, cdudn TEXT, item_id_prefix TEXT, learned_at INT)`
- `auth(service TEXT PK, refresh_token TEXT, expires INT)` — local only; the DB
  file lives under the git-ignored data dir.

Added by §12 (each table is created by the migration of the bead that needs it):

- `spotify_library` gains `album_uri TEXT, album_artists TEXT, origin TEXT, disc_number INT, track_number INT` (migration 2) and `work_key TEXT` (migration 3) (whole-work DJ, §12.1).
- `dj_sessions(coordinator TEXT PK, mood TEXT, constraints TEXT, expires INT)` (migration 3; steering survives restarts; keyed by coordinator UUID because zone names change with grouping; `mood`/`constraints` nullable, expired rows kept until deleted).
- `album_tracks(album_uri TEXT, disc_number INT, track_number INT, source_uri TEXT, title TEXT, duration_secs INT, fetched_at INT, PK(album_uri, disc_number, track_number))` (migration 3; completes liked movements into whole works; not part of the library; replaced per album).
- `album_tracks.explicit` (migration 18) retains Spotify's explicit-content flag for expanded movements. Legacy rows remain unknown until refreshed; missing flags never authorize additional movements. Resumable album reads preserve the same metadata, and album browsing distinguishes known flags from unknown ones.
- `feedback(id INTEGER PK, at INT, work_key TEXT, composer_key TEXT, performer TEXT, signal INT)` (migration 3; indexed by each key with `at`, queried by key over a time window; §12.9).
- `actions(id INTEGER PK, at INT, client TEXT, surface TEXT, intent TEXT, decision TEXT, result TEXT, before_state TEXT)` (§12.5; denied requests are logged too).
- `scenes(name TEXT PK, spec TEXT, updated INT)` (§12.7).
- `schedules(id INTEGER PK, spec TEXT, action TEXT, enabled INT, last_fired INT)` (§12.10).
- `spotify_playlist_contents(playlist_uri TEXT PK, observation TEXT NOT NULL)`
  (migration 14; ordered cached occurrences, original source positions,
  timestamp, raw coverage and a local revision; independent of deduplicated
  library rows).
- `spotify_library_progress(incoming_id TEXT PK, base_owner_id TEXT,`
  `base_generation INT, progress TEXT NOT NULL)` (migration 21; private saved
  music checkpoints fenced to the public account receipt, retained through
  adoption, and consumed atomically with complete personal projections).
- `spotify_playlist_directories(owner_id TEXT PK, generation INT, progress TEXT)`
  (migration 19; bounded directory scans resume across restarts, retain raw
  positions, and publish/prune only after completion under the same account
  adoption). A completed background scan carries one full-reconciliation
  receipt; successful, complete library publication consumes it.
- `spotify_followed_directories(owner_id TEXT PK, generation INT, progress TEXT)`
  (migration 22; private followed-artist pages and cursor positions). Exact
  checkpoint comparisons and account-adoption receipts fence competing readers;
  completed evidence is acknowledged only after full library reconciliation.

The genre-agnostic DJ (§12.1, migrations 7-8): `spotify_library` gained a
`candidate` flag (superseding `is_classical` as the candidacy test), the
track's genre tags, release year, explicit flag and taste weight (migration 7),
and an artist-genres cache (migration 8); `feedback` gained `artist_key` and
`album_key` beside the classical keys. The other taste reads (followed artists,
playlists, top items, recent plays) join the pool through the same sync.

Policy (`policy.toml`), aliases (`aliases.toml`), and DJ moods (`moods.toml`)
are hand-edited TOML in the data dir, not tables. The DJ's persistent
preference overrides (§12.1) are too (`preferences.toml`).

Keep raw tokens and site data out of git; the store file is in the OS data dir.

---

## 8. Testing strategy

- **Pure unit tests** (today, no network): SSDP build/parse, SOAP envelope +
  SOAPACTION, GENA headers/timeout, DIDL/URI build, model classification,
  coordinator resolution, DJ anti-repeat, room normalization. Keep these green.
- **Protocol fixtures:** capture *real* response bodies from the owner's own
  players (device descriptions, ZoneGroupTopology, favorites, LastChange) into
  `crates/*/tests/fixtures/` **with site-specific identifiers scrubbed**, and
  assert the parsers against them (golden tests).
- **Integration (opt-in, local):** a `--features live-tests` lane that runs
  against the real LAN, gated behind an env flag so CI never needs the network.
- **DJ behavior:** seeded-RNG determinism; variety metrics over a long run,
  on a mixed-genre library (say pop, jazz, hip-hop and classical) as well as
  an all-classical one: the pool spans every genre the taste signals cover,
  manual overrides beat learned weights, and multi-movement works stay whole.
- **Virtual household (§12.4):** `fsonos-sim` serves S1 and S2 players over
  real localhost sockets, built from the scrubbed fixtures. The e2e suite in
  `tests/e2e/` runs the §1 workflows (all but the real-tailnet path) through the CLI, HTTP API, and MCP
  against it, logging each command, response, and sim-side SOAP exchange with
  timestamps. This is how the swarm verifies M2–M5 without the speaker LAN; the
  live-LAN lane stays the owner's final check.
- **No mocks for the franken stack** where a real localhost socket/db will do:
  bind a real asupersync HTTP server for GENA tests; open a real fsqlite
  `:memory:`/tempfile for store tests.

Gates after substantive Rust changes: `cargo fmt --check`,
`cargo check --workspace --all-targets`, `cargo clippy --workspace -- -D warnings`,
`cargo test --workspace` (via `rch`).

---

## 9. Milestones

- **M0 — Foundation (done):** green workspace skeleton, pure-logic stubs +
  tests, docs, beads graph, GitHub repo.
- **M1 — `FND-DEPS`:** franken deps wired; `cargo check` green with asupersync
  unified; fsqlite round-trip proven; a trivial asupersync HTTP GET + an MCP
  stdio echo tool run.
- **M2 — See & control:** discovery + topology + direct play/pause/volume work
  against the real LAN from the CLI (Lanes A+B).
- **M3 — Spotify render:** learn per-household render params from favorites and
  reliably enqueue a Spotify track on both S1 and S2 (the prior blocker).
- **M4 — DJ:** library read + DJ engine + queue feeding; `fsonos dj start`
  delivers a varied set drawn from the owner's own taste (Spotify likes and
  saves, plus the owner's manual preferences) that keeps going.
- **M5 — Surfaces & daemon:** HTTP API + MCP server + `serve` + launchd +
  Tailscale deployment; agents control the house end-to-end.
- **M6 — Reliability polish:** event resubscription robustness, reconnection,
  backoff, health, golden fixtures for both households.

Where each stands (2026-10-22; code means implemented and tested end to end
against `fsonos-sim`):

| Milestone | Code | The owner's real house |
|---|---|---|
| M0, M1 | done | n/a |
| M2 See & control | done | done: discovery by seeds (SSDP does not cross its routed subnets), the inaudible `fsonos selftest` passes |
| M3 Spotify render | done | tracks rendered by hand on S1 and S2 (docs/PROTOCOL.md §4); no repeatable audible probe yet (bead sbj9.6) |
| M4 DJ | done | not yet: awaits the owner's first Spotify sign-in and set (bead sp4f.1) |
| M5 Surfaces & daemon | done | the daemon serves the house and the tailnet (Tailscale Serve); a boot-time service awaits the Local Network permission (bead vg3s.6) |
| M6 Reliability | done for the simulated faults | measured on the house by its own log; nightly hardware checks not yet scheduled (bead sbj9.4) |

---

## 10. Beads mapping & the swarm

The work decomposes into a beads graph (see `br ready`): a root doctrine bead,
`FND-DEPS` (blocks franken-dependent work), and the four lanes with per-lane
sub-beads whose pure-logic parts are unblocked immediately. A multi-agent swarm
(four Opus-class Claude Code agents, one per lane) implements under the
code-first / batch-verify doctrine in `AGENTS.md`: real code + real tests,
syntax/format gate, commit; the orchestrator runs the verifying `cargo` pass and
closes beads with cited evidence. Agents never take on out-of-scope work
(`docs/SCOPE.md`); the firmware/RE track is not in the swarm's backlog.

---

## 11. Review loop (how this plan improves)

Per the planning-workflow method: paste this plan into a strong reasoning model
("Carefully review this entire plan … git-diff style changes …"), integrate the
revisions here, and repeat ~4–5 rounds to steady-state before/during
implementation. Keep the plan the living source of truth; when code and plan
disagree, reconcile at the boundary and update this file.

---

## 12. User-value expansion (idea-wizard round, 2026-10-06)

§5 delivers the original contract. This round asked what would make
FrankenSonos clearly better to live with every day, for the owner and for the
agents acting for them, without leaving `docs/SCOPE.md`. About thirty candidates
were weighed; the fifteen below survived, ranked by expected user value. Each is
tracked as beads labeled `idea-wizard`; bead slugs are in brackets. The beads
carry the full design, risks, and acceptance criteria.

### 12.1 A DJ built on the owner's own taste: whole works, reasons, steering

[`c-dj-taste`, `c-dj-works`, `c-dj-work-select`, `c-dj-work-expand`,
`c-dj-steer`, `d-dj-explain`]

The DJ plays what the owner likes, whatever that is. Its taste comes from the
owner's own Spotify account and from preferences the owner states by hand, not
from a genre the DJ was built around.

- **Taste signals (read-only, the owner's own account).** Liked tracks and
  saved albums (`user-library-read`); followed artists (`user-follow-read`);
  the owner's playlists (`playlist-read-private`); top artists and tracks
  (`user-top-read`); recently played tracks (`user-read-recently-played`).
  Each source has a weight (a liked track counts for more than a track on a
  followed playlist; heavy recent rotation counts toward taste but also toward
  "heard lately"). Genre tags come from the artists where the Web API returns
  them, and from metadata heuristics where it does not. The pool spans every
  genre these signals cover. The extra scopes are requested at sign-in, and
  `docs/SCOPE.md` lists them when they land.
- **Playlist contents survive taste extraction.** The existing bounded reads
  also retain ordered occurrences, including repeated track URIs and gaps left
  by unavailable entries. `GET /library/playlist` browses and filters that
  local observation with revision-checked continuation. Complete, partial and
  never-read contents stay distinct; failed refreshes retain the previous
  observation rather than replace it with an empty playlist. See
  [`docs/PLAYLIST_CONTENTS.md`](docs/PLAYLIST_CONTENTS.md) for coverage and bounds.
  The playlist directory itself also continues beyond its 20-page request
  budget, so later playlists can enter the pool. Accepted playlist versions
  accompany the completed directory into one full reconciliation; subsequent
  explicit or daily refreshes start a new directory scan.
  Background publication now merges only proved playlist additions against the
  current store, preserving active metadata and stronger weights. Exact owner,
  directory and per-playlist receipts protect both full and incremental writes;
  public rows and private acknowledgements commit together. Publication changes
  the directory receipt even for a different bounded subset of an unchanged
  snapshot. A full refresh that loses this race retains its saved-library proof
  for retry, without advancing freshness or retiring newer additions.
- **Manual preference overrides win.** Persistent, owner-wide preferences in
  `preferences.toml` (data dir, beside `moods.toml`), with matching CLI, HTTP
  and MCP verbs: genres, artists, eras and moods to favor or avoid; a default
  energy; whether explicit tracks are allowed; specific artists, albums or
  tracks to pin or ban. Precedence, strongest first: an active `dj steer` on
  the group (until it expires or is cleared), then the persistent preferences,
  then learned feedback (§12.9), then the raw account signals. A hard "avoid"
  is never outweighed by a learned or account weight. By default, when avoids
  alone would leave nothing to play, the DJ relaxes them and explains why.
  Owners can now choose `strict_avoids = true` through `dj prefs`, HTTP, MCP
  and both browser preference editors to retain those avoids and explain the
  empty pool instead. Pins and explicitly named steering keep their precedence;
  already queued music and current playback remain intact. Existing files and
  unset use false. This makes the exhausted-avoid choice from bead sp4f.15 an
  explicit standing preference while preserving the established default. See
  [standing DJ preferences](docs/DJ_PREFERENCES.md). The soft rungs are
  bounded so each outweighs every rung below it together: the account's
  signals at most ×1.25 (a liked track ×1.1 times its taste weight), learned
  feedback ×0.25 – ×1.6 (one fresh dislike, ×0.71 or less, cancels a like and
  the most taste), a favor ×2 and a pin ×3; a steer's filters decide what may
  play at all.
- **Selection is genre-agnostic.** Variety and anti-repeat are keyed by artist,
  album, track and genre tag (and by composer, period and work when the music
  is classical). Time-of-day energy, `PickReason`s, steering and feedback use
  the same keys; energy comes from metadata that applies across genres, with
  tempo markings as one more input for classical movements.
  Work cooldown first determines the fresh candidate set, or the oldest
  rotation window when too few fresh works remain. Artist spacing then filters
  only within that set, so an uneven shelf cannot bypass this work-level
  ordering merely to alternate artists. Recent or queued works from other
  rooms retain their cooldown and rotation priority.
  Songs with cached Spotify lead-artist IDs now use those identities for
  artist spacing, work cooldowns, lottery entries and new feedback, keeping
  namesake artists separate. Existing name-keyed feedback, mixed old/new
  dislike exclusions and saved feed attribution remain compatible; exact
  ordered track identities bind resumed listening to its recording. Manual
  name-based preferences and steering, classical composer grouping and songs
  without IDs retain their existing meaning. See [standing DJ preferences](docs/DJ_PREFERENCES.md).
  Genre inheritance now follows those same Spotify artist identities, retaining
  tags across display-name changes without assigning them to unrelated namesakes.
  Legacy rows share name-based evidence only with other rows lacking an ID.
  Added regression cases cover cached classification, strict genre steering and
  standing avoids; their Rust execution remains pending after the executor failed.
- **Start with a direction in one operation.** `dj start` accepts the same
  structured constraints as `dj steer`, with an optional mood and expiry.
  HTTP `POST /dj/start` takes `constraints` and `for_secs`; MCP `dj_start`
  exposes the steering fields and `for_minutes`. The remote's DJ direction
  editor can review and start a stopped group with its edited settings.
  Steering is saved before new music is selected: a fresh session's first
  pick uses it. An existing feed retains its already queued works. Repeating a
  start while its owned queue is playing or paused continues the live movement
  at its current position, including after a daemon restart or missed playback
  events. New direction affects subsequent selections. Fresh sessions, stopped
  queues and other sources retain the ordinary start behavior. Changed or
  unreadable ownership evidence stops the request without falling back to a
  source reset or seek. Uncertain continuation writes and failures after an
  acknowledged mode change report an uncertain outcome without replaying the
  mode or Play request. A duration requires a mood or a nonempty constraint; a plain start preserves existing
  steering. These use the same preference and filter-relaxation rules as a
  separate steer, rather than inventing another selection policy.
- **Optional strict steering.** CLI starts, steers and rehearsals accept
  `--strict`; HTTP direction constraints and MCP tools expose the same boolean.
  Every requested filter family, including exclusions and length bounds,
  remains in force. A small matching pool still rotates; an empty match
  produces an explained `DjPoolEmpty` without admitting excluded music.
  Queued works retain their existing behavior. Strictness merges from either
  the mood or session and persists in scenes, routines and saved sessions.
  Missing fields retain adaptive defaults, leaving the owner-open default
  preference policy above unchanged. Failed reads of active steering defer
  automatic refills with bounded retries and an unavailable status instead of
  selecting unsteered music. Expired sessions are ignored before decoding,
  and a future steering failure rejects a rehearsal without publishing a
  misleading preview. Browser editors and reviewed direction signatures carry
  the same option.
  The native Apple steering and rehearsal editors also preserve and expose
  strictness. Existing strict sessions, mood inheritance, reusable scene/routine
  directions and rehearsal handoffs share the same typed validation and reviewed
  command path; unknown constraint fields remain errors rather than being lost.
- **Multi-movement works stay whole.** Classical tracks on Spotify are
  movements. A DJ that picks tracks independently plays a scherzo, then an
  aria, then the finale of a different symphony, which is the most common way
  algorithmic classical radio goes wrong. When the owner's library includes
  classical music, the DJ's unit for it is the work: every movement of one
  recording (same album, same `work_key`), in disc and track order. `Track`
  gains `disc_number`, `track_number`, and `album_uri`; `LibraryItem` gains the
  two numbers, which the Web API client already parses. Other music is picked
  track by track. With album positions present, saved-library grouping and
  liked-track completion share the same recording boundaries: a repeated full
  movement label or decreasing movement number starts another performance.
  Unnumbered alternate takes and repeated single-movement pieces stay separate;
  distinct sections with the same numeral and works spanning discs stay whole.
  Version notes and composer prefixes cannot hide a repeated whole-piece
  performance. Standalone act and scene labels still distinguish parts of a work.
- A liked single movement is completed into its whole work by reading the
  album's track list (`GET /v1/albums/{id}/tracks`, read-only) and caching it.
  Unfinished album reads have their own bounded background continuation:
  validated pages and retry deadlines survive daemon restarts, malformed
  albums yield to other pending albums, and accepted complete lists refresh
  the DJ's next selections. Album enrichment leaves the last full library-sync
  timestamp intact and shares Spotify's server-requested cooldown with other
  background reads.
  Completed album lists now revalidate after seven days through the same
  eight-request continuation budget. A retained deadline wakes an otherwise
  idle reader after cache expiry or a known-miss retry, including after restart.
  Migration 27 adds a monotonic observation receipt per album. Retained page
  verification survives unrelated library, playlist and genre publications;
  newer observations of that album invalidate it, including identical absences.
  Final publication still compares the global catalog and account receipts.
  The last complete list remains usable while a refresh is partial or fails.
  A validated empty or unavailable list, or a definite 404/410 disappearance,
  retires its former expansion cache before recording the retry deadline;
  new DJ picks cannot revive those old movements from disk. Personal saved
  music and the last full-refresh timestamp remain intact. New timestamp,
  HTTP/SQLite and scheduler regressions await execution because the build
  runtime became unavailable. Account-bound track exclusions from accepted
  full reads and background artist and playlist observations also prevent
  older album caches from restoring known unavailable movements; see
  [Spotify read recovery](docs/SPOTIFY_READ_RECOVERY.md#availability-survives-restarts).
- Works longer than `max_work_minutes` (default 75: most complete operas
  and Passions) are left out unless the mood allows them. A parsed work is never
  split; titles that don't parse fall back to single-track units.
- Each pick carries a `PickReason` (artist or composer not heard in N days,
  genre or period balance, time-of-day energy, mood match, preference match,
  feedback weight). `fsonos dj status` shows what is playing, why, and what
  comes next.
- Steering is structured constraints, not free text: include/exclude
  artists, genres and eras, and for classical music composers, periods, and
  form or instrumentation keywords (piano, organ, choral, opera), maximum
  length, and energy bias, with an optional expiry (`--for 2h`). Named moods
  (`focus`, `dinner`, `sunday-morning`, `bright`, `calm`) are presets in
  `moods.toml`. Steering applies to one group's session; the preferences above
  apply to every session. Agents turn language into these arguments through
  MCP `dj_steer`; the daemon never parses natural language.

Standing preference field edits serialize across the daemon and direct CLI
processes using a stable sibling file lock. The entire read/change/validate/write
operation holds that lock, so concurrent edits retain unrelated bans, favors and
energy settings. Unique private staging files are synced and atomically renamed;
no-op edits preserve the original document. A failed publication is distinct from
a completed rename whose directory sync failed. The latter reports an uncertain
outcome and invalidates the daemon's cached planning inputs for a fresh read.

Reusable moods and automatic daily programs are also editable through
`dj configuration`, HTTP `GET`/`POST /dj/configuration`, MCP
`dj_configuration`/`dj_configure`, and the shared phone/dashboard editor.
Reads separate owner overrides, factory definitions, and effective definitions.
Atomic, revision-checked saves preserve every stored constraint field, retain
file comments on no-op saves, and protect active sessions and reusable routines
from removed or incompatible moods. The editor supports ordered overnight
windows, default restoration, disabled programs, day/time previews, and retained
drafts after conflicts or uncertain replies. Existing host-side `moods.toml`
files continue to work; changes affect future picks without replacing queued
music. See [DJ configuration](docs/DJ_CONFIGURATION.md).

**Current state (2026-10-08): the genre-agnostic DJ has shipped.** It plays the
owner's whole library in any genre, learns from their taste signals, and takes
their standing preferences on every surface and in the daemon. What is on
`main`:

- The pool is every saved or liked track, in any genre
  (`classical::CandidatePool::build`). A track whose metadata (composer
  credits, catalogue numbers, form and tempo words, key signatures, genres,
  label) clears a classical score, or most of whose album does, is analysed
  into composer, period, work and movement and plays as a whole work; any
  other track is a song, a work of its own credited to its lead artist. A
  library with no classical music gets a working DJ.
- Explicit tracks stay out by default (`preferences.toml` `explicit = false`);
  the owner changes that with the `dj prefs` verbs, and `explicit = true` now
  admits explicit tracks.
- Spotify's track and album content restrictions are independent of that local
  preference and of its optional relinking `is_playable` flag. Saved-library,
  taste, catalog search, artist-playback and whole-work reads exclude restricted
  tracks, including unknown restriction reasons and restrictions on returned
  album metadata. Known-restricted artist albums are skipped before catalog track
  requests. Raw playlist positions and saved-library page coverage remain
  intact; resumed reads detect availability changes, and a malformed
  restriction response cannot replace the last accepted library. Album-track
  responses without album metadata use only the availability evidence returned.
  Fully observed saved albums also remain authoritative during whole-work
  completion: stale album caches cannot restore movements omitted as unavailable.
  Accepted full saved-library and taste reads now persist account-bound negative
  track evidence with their public library projection (migration 25). Liked-only
  and taste-only completion cannot restore those movements from an older album
  cache after restart. Explicit fresh playable observations can clear earlier
  exclusions; cached fallback, reused playlist proofs and additive background
  publication cannot. Recording boundaries are selected before unavailable
  movements are removed, and a known missing movement keeps a work partial.
  Changed evidence invalidates the warmed DJ pool through its catalog receipt;
  account changes retire the prior account's exclusions. Background artist and
  playlist continuation now publish fresh explicit denials in the same
  transaction as their music, checked against the account and exact receipt.
  Negative-only changes also invalidate the warmed DJ pool. Every newly appended
  movement now rechecks the accepted account/catalog receipt after speaker
  preflight, including the bounded renderer retry. Stale or unreadable evidence
  stops before that append is sent. Confirmed partial prefixes remain owned and
  can continue at their selected position; a fresh plan retires an unavailable
  unadded suffix instead of admitting it under the new receipt. The check uses
  existing store metadata without a full catalog scan or another connection.
  Added S1/S2 admission and continuation regressions await execution after
  workspace checking exited 137 and the executor disconnected. Pinned rustfmt
  checks subsequently passed across all 1,148 workspace Rust source files.
  Playlist checkpoints
  retain pending denials until their exact window is acknowledged. Their original
  catalog revision prevents old unpublished evidence from overriding a newer
  accepted positive observation; a stale proof starts a fresh private scan while
  retaining the public playlist. Background positives still cannot clear an
  exclusion; that requires a fresh playable observation accepted by a full
  refresh. See
  [Spotify read recovery](docs/SPOTIFY_READ_RECOVERY.md#availability-survives-restarts).
- The library cache records, per track, whether it is a DJ candidate, its
  genres, release year, explicit flag and taste weight (migration 7), and
  caches each artist's genres (migration 8). `is_classical` again means "judged
  classical" and is only a legacy row's candidacy fallback. A running daemon
  keeps the cache fresh: it re-reads the library at start when the last read
  is more than a day old (as after an upgrade), then a day after each success,
  continuing unfinished bounded reads at the next 15-minute check and backing
  off failures while honoring Spotify cooldowns, on a thread of its own.
  `fsonos dj sync` (`POST /dj/sync`, MCP `dj_sync`) asks for a read now, and
  `GET /dj/sync` (`dj_sync_status`) says where it stands.
- Reauthorizing Spotify wakes an already signed-in daemon. An opaque sign-in
  receipt changes on consent and survives ordinary token rotation. Each new
  grant requires a bounded full refresh; admission survives restart, retains
  Spotify's application-wide cooldown, and retires previous account-dependent
  scheduling proofs. Late results cannot acknowledge a newer sign-in. Until
  the full refresh completes, warmed and cold DJ plans and the final queue
  append reject old authorization evidence; queued music and explicit stop
  retain their normal behavior. Regression cases cover repeated PKCE consent,
  the live watch loop, cooldown/restart recovery, stale full-read completion,
  credential removal, and changes during pool construction or speaker preflight.
  Rust execution remains pending after dependency-build SIGKILL and loss of
  the local execution environment. See
  [Spotify read recovery](docs/SPOTIFY_READ_RECOVERY.md#account-changes-while-reading).
- Essential saved-library reads resume across restarts and long rate limits.
  Migration 21 stores private, account-bound progress for saved albums, liked
  tracks, and album hydration. A pass spends at most 512 page requests,
  including verification. Checkpoints retain validated metadata for seven
  days, bounded to 64 MiB, and compare exact ownership and read receipts before
  adoption or publication. A resumed scan rechecks its root pages and verifies
  every retained page before publishing; changed collections restart private
  intake. These checks detect changes but do not claim an atomic Spotify
  snapshot. Partial scans never replace the public library or advance its
  success timestamp. A completed proof survives failed publication.
- Before new DJ selections, the cached pool rechecks the store's accepted
  Spotify account and public catalog revision. Changes made by another refresh
  or process invalidate it even when no in-process success notification arrives.
  An unreadable or changed receipt retires the old pool before a rebuild; a
  rebuild verifies the receipt again before publishing its result. Failed
  account adoption/publication sequences therefore cannot supply new picks
  from the retired account. Existing queued works remain intact. Unchanged
  receipts reuse the pool without rereading the full library, and ordinary
  listening and feedback do not invalidate that receipt.
  Explicit starts and read-only readiness now reuse that current live pool too,
  while rereading feedback and retaining per-group history and queue checks.
  Direction-only validation reads configuration without scanning the library.
  Catalog checks and configuration fingerprints bracket reused or rebuilt plans,
  so observed account changes, edits during construction and unreadable files
  cannot publish a mismatched candidate. Cold readiness without a live plan
  still builds independently; the optimization targets the warmed daemon.
  Successful preference edits also invalidate the cached proof before the next
  start or readiness check, including no-op edits that adopt an external change.
- A full-read attempt also returns a compact account-bound progress report:
  retained pages and track rows, rechecked pages, and reading/verifying/ready
  phase. The daemon persists this report with admission, retry deadlines and
  actual failures; status reads need no access to the large private payload.
  Healthy bounded pauses are successful pending responses across CLI, HTTP,
  MCP and web, including before the first published library. Ready rows still
  await full publication. Setup uses the same daemon worker and distinguishes
  unfinished intake from authentication failure.
- Artist genre enrichment has its own durable continuation. Migration 20
  retains lead artist IDs with cached library rows. Background passes read up
  to 50 artists, rotate past failed artists, retain accepted tags, and share
  Spotify cooldowns with playlist and album completion. The three readers
  take turns without moving the last full-refresh timestamp. Cached genre
  evidence reaches new DJ picks without rewriting personal library rows;
  newly recognized classical works enter album completion. HTTP, MCP, CLI and
  the web sync panel expose current pending work, progress and retry deadlines.
  Artist cache reads deduplicate and batch up to 400 IDs per SQL query, retaining
  healthy results alongside individual failures. A genre pass takes fresh
  candidate snapshots before and after network reads and shares the latter
  across progress, summary and album discovery. The API store wrapper forwards
  artist and album batches to preserve these bounds.
- Followed-artist directories resume beyond the first 20 pages. Each full or
  dedicated background pass spends at most 20 directory-page reads, including
  root/boundary checks and verification. Private checkpoints retain validated
  artist IDs, names, genre metadata and canonical cursor positions for seven
  days, bounded to 100,000 artists and 16 MiB. Resumed scans verify all retained
  pages before membership becomes authoritative; changed evidence restarts
  private intake, and cursor loops, duplicate artists, changed totals and
  foreign continuation URLs cannot authorize retirement. These checks detect
  changes without claiming an atomic Spotify snapshot. A fresh reader claim
  and the account-adoption receipt fence checkpoint replacement and final
  acknowledgement. Background work changes no public candidate rows or taste
  weights; genre evidence can still reach new DJ picks. A ready directory
  schedules full reconciliation, retaining that intent across restart and
  backing off repeated unsuccessful reconciliations. The fourth background
  reader shares cooldowns and rotates with playlist, album and genre work.
  HTTP, MCP, CLI and web expose reading/verifying/ready states, counts, cache
  limits and deadlines independently of the last completed full refresh.
- Followed/top-artist track discovery starts with an accepted full refresh and
  finishes its finite backlog in bounded background passes. Each pass attempts
  at most 50 artists and samples three tracks per artist with the existing
  top-tracks/catalog fallback. Valid empty or wholly unusable rankings also
  sample that artist's catalog without disabling rankings for later artists.
  Missing or malformed rankings and failed requests retain their error behavior.
  Validated sparse unavailable-track rows retain their negative identity even
  without playable display/content metadata. Other usable rows remain eligible,
  and all-unavailable rankings can reach the bounded catalog fallback. Raw page
  coverage is preserved. Explicit artist playback and full-refresh top/recent
  taste reads share this decoding; account-bound denials and valid listening
  history survive publication. Conflicting identities, malformed availability
  and duplicate JSON fields still fail decoding, including nested duplicates.
  Stable IDs distinguish namesakes; captured taste
  signals retain their weights and guest-credit behavior without rereading saved
  music or the followed/top directories. Failed or deferred artist reads yield
  to later ones and preserve cached music; fresh explicit track denials retire
  the affected candidates. Completed cohorts go idle.
  Migration 23's existing account-bound opaque progress now retains the finite
  cohort as well as its fair cursor; legacy cursors remain readable and receive
  a cohort at the next full refresh. Additive publication atomically compares
  account generation and the exact prior progress, preserves current saved
  metadata and stronger weights, and advances the receipt with the samples.
  Delayed full or background reads cannot overwrite newer accepted artist work.
  The fifth continuation reader shares durable admission, cooldown and fair
  scheduling with playlist, album, genre and followed-directory work, without
  advancing the last successful full-refresh timestamp. CLI, HTTP, MCP and the
  web sync panel expose pending/completed samples and retry deadlines. Private
  evidence has explicit count, byte and age limits. See
  [`docs/ARTIST_SAMPLING.md`](docs/ARTIST_SAMPLING.md).
- Recent listening also has a lightweight reader independent of full-library
  publication. Before each due background library/enrichment check, it reads at
  most the latest 50 Spotify plays between account identity checks. It shares
  the worker slot and server cooldowns, retains admission/backoff across restart,
  and updates next-pick repeat avoidance without rebuilding the pool or changing
  already queued music. This is a bounded observation, not complete history or
  backfill. Account-adoption fences and a monotonic, 10,000-track retention bound
  protect its publication; delayed full reads cannot erase newer evidence.
  CLI/HTTP/MCP and the shared web sync panel show accepted-window freshness and
  failures separately from the last full refresh. See
  [`docs/RECENT_LISTENING.md`](docs/RECENT_LISTENING.md) for coverage and validation.
- Taste beyond the library is read with the owner's grant
  (`user-follow-read`, `user-top-read`, `user-read-recently-played`,
  `playlist-read-private`: owner-authorized, requested at sign-in, listed in
  `docs/SCOPE.md`). Top tracks, the last 50 plays and the owner's own or
  collaborative playlists add their tracks to the pool; those, and the tracks
  of followed and top artists, weigh more (×1.03 to ×1.08 a signal, at most
  ×1.136, and ×1.25 with a like: `Factor::Taste`, the lowest precedence
  rung). A grant without the
  extra scopes falls back to library-only taste, and `fsonos doctor` warns
  that it did (never a failure). Background reads halt on a long rate limit
  and resume on the next sync.
- Variety keys on the lead artist for a song (the composer for classical
  music): no artist within two works, a genre run damped and an absent genre
  favored, album spacing for both, period balance for classical works. Energy
  comes from tempo markings for classical movements and from the track's genre
  tags (read once per artist, cached) for songs.
  Alternate recordings and remasters with the same recognized work key share
  repeat avoidance, including recent or queued music in another room. A small
  shelf rotates by distinct works while retaining each permitted recording as
  an intact selection; multiple editions cannot force an early repeat.
  Selection also gives each distinct work one weighted share, then chooses
  among its eligible recordings using their original scores. The work share
  averages its strongest admitted manual tier (pinned, favored, or neutral),
  so additional neutral editions cannot dilute an explicit preference or its
  feedback protection. Artist/composer balance counts distinct works after
  availability, hard preferences, steering, length and feedback admission;
  excluded catalogue entries no longer distort the playable shelf. Unknown
  energy uses the average of distinct works rather than individual editions.
  These rules use the existing metadata identity, not acoustic matching.
- Steering: include and exclude artists, genres and decades on the CLI, HTTP
  and MCP (`--genre`/`--not-genre`/`--decade`, and the dj_steer args), with
  keywords, length and energy bias, and for classical music composers and
  periods. Keywords also match a work's genre tags, and the genre and decade
  constraints (`include_genres`, `exclude_genres`, `decades`) apply in the
  engine and in `moods.toml` presets too. Because keywords see genres,
  `dinner` and `focus` pick fitting songs on a song library (the classical
  presets unchanged). `sunday-morning` keeps its Renaissance and Baroque
  periods for classical works, and for songs takes gospel, soul, folk,
  acoustic, singer-songwriter and choral music instead (`song_keywords`,
  which stand in for the periods on a song and relax with them).
- Feedback rows are keyed by `work_key`, `composer_key` (a song's lead
  artist), `performer`, and now `artist_key` and `album_key`.
- Standing preferences ship on every surface: the `preferences.toml` model
  (favor or avoid genres, artists, eras and moods; a default energy; whether
  explicit tracks are allowed; pin or ban an artist, album or track), with
  `dj prefs` on the CLI, `GET`/`POST /dj/preferences` on the HTTP API, and the
  `dj_preferences`/`dj_prefer` MCP tools. The daemon loads the file on each
  start, skip and change. Precedence, strongest first: an active `dj steer`,
  then the preferences, then learned feedback, then the account signals; a hard
  "avoid" is never outweighed.
- A liked single movement is completed into its whole work from the album
  track lists a sync caches (`works_from_store`), in the daemon as well as at
  setup. Whole works in order, the long-work policy, `PickReason`s and feedback
  learning are unchanged for classical music.

Whole-work completion prepares each immutable album observation once per
completion pass. Cached pool rebuilding and live completion share its ordered
work and recording index, so a large box set no longer sorts and parses every
album track again for each partially held work. Recording boundaries, duplicate
URIs, relinked tracks, saved-album authority and availability rules retain the
same selection behavior. The added regression cases compare the index with the
previous scanning algorithm and cover both completion paths; no measured
speedup or executed workspace-test result is claimed.

**DJ control across groups:** start, steer, skip and stop now use the shared
set executor on CLI, HTTP and MCP. Saved aliases, `all` / `everywhere`, and
`all@S1` / `all@S2` deduplicate grouped members while retaining independent
feeds. Start and steering validate every selected group before batch writes;
execution retains the original membership through engine admission and
speaker-write checks. Per-group caps, starter identity and cross-group repeat
avoidance remain in force. Partial outcomes keep every group result in one
receipt and action log, block whole-batch undo, exit nonzero on the CLI and
set MCP's `isError`. Successful steering retains each prior session for undo.
Scheduled DJ starts now accept the same aliases and whole-house targets. They
validate every selected group before the durable occurrence claim and retain
the original command list and physical audience through execution, including
single-group runs. Later alias edits or discovery growth cannot enlarge the
run; partial completion is logged once and never replayed after a restart.
`POST /dj/control` also binds a reviewed request to the revision returned by
`GET /rooms/resolve`, including physical members and addresses, before any
readiness or mutation. Scene DJ entries retain their existing group contracts.
The phone and dashboard now expose **DJ across rooms** through one shared
review controller: complete groups, current sources, running feeds and exact
steering sessions are shown before one revision-bound request. Start can keep
individual directions or apply one full direction to all groups; steer, clear,
whole-work skip and stop share the same controls. Existing command/volume lanes
cover the whole selection. Partial and lost replies retain every receipt and
require explicit observation of the original players, including after regrouping,
before another reviewed action. Focused browser controller, DOM and bundle
regressions pass.
Both browser routine editors also author and edit scheduled DJ aliases and
whole-house targets. They resolve only the selected target during review,
display each complete affected group and compare its physical revision before
saving, while preserving routine revision checks and uncertain-save recovery.
The form explains that the saved selector is resolved afresh on each future
run, and retains offline saved targets explicitly.
Simulator and cross-surface regression cases are included. The changed Rust
paths have passed the pinned formatter; compilation and execution remain
pending under shared build-host resource pressure.
See [Multi-room DJ](docs/MULTI_ROOM_DJ.md).

Independent groups can now be rehearsed together through
`dj rehearse TARGET --across-rooms`, `POST /dj/rehearse-set` and
`dj_rehearse_set`. A shared virtual
clock makes projected whole works count toward other groups' repeat avoidance;
each group retains its own history, renderer exclusions, saved direction
deadlines and automatic programs. Every group receives a preview or typed
failure, including a proposed prefix when a later direction fails. Existing
single-group rehearsal contracts remain intact. The browser room-set panel
also previews current saved directions, explicitly excluding unsaved edits.
These previews leave speakers, live feeds/RNGs, sessions, listening history,
feedback and pending library-sync notices untouched. The focused Node controller
and DOM suites pass 41 cases; Rust simulator, planner, HTTP and MCP regressions
are included, with execution tracked separately from the pinned formatter.

### 12.2 `fsonos doctor` and `fsonos setup`

[`b-doctor-engine`, `b-doctor-lan-checks`, `b-doctor-render-checks`,
`d-doctor-surface`, `d-setup-wizard`]

The prerequisites that make Sonos control fail are invisible: macOS Local
Network permission (multicast fails silently under launchd), multicast filtered
by mesh Wi-Fi, a firewall that stops players reaching the GENA callback,
Spotify not linked in one household's app, no Spotify favorite in a household
(so render params can't be learned), an expired token, a bind address the guard
refuses. Today each of these shows up as "nothing happens".

- A check registry in `fsonos-core`: each check has an id and prerequisites and
  returns pass, warn, fail, or skip with detail, evidence, and a concrete
  remedy. Checks whose prerequisite failed are skipped, not failed.
- The checks: data dir and store; SSDP responders per household; seeds; each
  player's `:1400` description fetch and latency; S1/S2 classification; a GENA
  round-trip (subscribe to one player's RenderingControl, expect the initial
  NOTIFY within 5 s, unsubscribe); Spotify linkage and learned render params per
  household; token refresh; bind-guard verdicts; daemon health. Tailnet checks
  (installed, running, logged in, tailnet IP, MagicDNS, daemon reachable over
  the tailnet) come from `ts-doctor` in the Tailscale epic, registered in the
  same engine as `tailscale.*`.
- Doctor is read-only and never changes playback. Output is a table with
  remedies or `--json`, with exit codes 0/6/7 for pass/warnings/fail (1-5 are the CLI's error codes). It is also MCP
  `doctor` and `GET /doctor`.
- `fsonos setup` runs the same checks in order on first run and stops at each
  failure with the fix ("In the S1 app, add any Spotify track to My Sonos, then
  press Enter"), runs the PKCE login, and offers to write `seeds.toml` when
  multicast fails but players answer directly.

First-run Spotify configuration now activates the existing daemon without a
restart. The auth engine and supervised library worker are installed at startup
and resolve newly saved app settings for subsequent operations. The owner-only
`POST /auth/spotify/configure` accepts an initial public Client ID; same-ID
retries preserve the file, and replacing an existing app is refused. Pending
consent retains its original app and callback. Both browser remotes and the native
Apple app expose the workflow, and selected-daemon `fsonos setup` saves on that daemon without a local
fallback after failed requests. Real-account sign-in and audible house playback
remain the owner's unverified milestones; simulator evidence does not close them.

### 12.3 State and read tools for agents, and errors that say what to do

[`a-soap-reads`, `b-now-playing`, `b-favorites-search`, `d-agent-read-tools`,
`d-error-codes`]

The §5 MCP tool list is nearly all writes. "Turn it down a bit in the kitchen",
"what's playing?", and "play that Brahms from yesterday" all need a read first.

- proto: `GetPositionInfo`, `GetTransportInfo`, `GetMediaInfo`, `GetVolume`,
  `GetMute`, `GetGroupVolume`, with the current track's DIDL parsed into title,
  composer, album, art URL, and duration.
- core: per-zone playback state in `HouseholdState`, updated from GENA deltas,
  with position interpolated from a timestamp.
- Tools and routes: `get_zone_state`, `list_favorites`, `play_favorite`,
  `search_library`, `recent_plays`, and `set_volume` with a relative `delta`.
  MCP resources `sonos://zones`, `sonos://zones/{room}`, and `sonos://dj` with
  subscriptions (fastmcp's `ServerBuilder` has `resource`, `resource_template`,
  and `resource_subscriptions`).
- Queue search is shared by CLI (`queue-search`), HTTP
  (`GET /zones/{room}/queue/search`) and MCP (`search_queue`). Bounded scans
  match title, artist and album, preserve duplicate occurrences and exact
  positions, and carry a coordinator-bound revision into explicit continuation
  and guarded playback. A group or queue change invalidates the results;
  search never changes playback. See `docs/QUEUE_SEARCH.md`.
- Errors gain a stable `code` (`UNKNOWN_ROOM`, `AMBIGUOUS_ROOM`,
  `PLAYER_UNREACHABLE`, `SPOTIFY_NOT_LINKED`, `RENDER_PARAMS_MISSING`,
  `POLICY_DENIED`, …), a `hint`, and `suggestions` such as the closest room
  names. The same codes appear in HTTP, MCP, and CLI exit codes.

Stored listening history now supports archive-wide literal search by title,
artist or source URI through `GET /history/page?query=...`, CLI
`history --query`, MCP `listening_history_page`, and both browser remotes.
Filtering precedes the page limit, retaining repeated listens and stable
recording-id continuation through later insertions and pruning. Matching
metadata is retained with the result; bounded archive and name batches avoid
one metadata query per play. Group filters resolve the selected current
coordinator; an unscoped search keeps offline and former groups available.
Browser draft changes retire stale results and replay selection, while failed
reads preserve the draft and visibly identify the previous observation.
See [Listening history](docs/LISTENING_HISTORY.md).

The native Apple Activity panel now searches that same retained archive, with
explicit older/newest navigation and exact failed-page read retry. Decimal
cursor strings remain exact, repeated listens remain distinct, and query or
group changes retire stale continuation and playback selection. Previous pages
keep their original filter labels after a failed search. Unscoped history works
without online speakers; replay still requires an explicitly chosen current
group and the existing one-use command review. The new Swift regressions await
execution because the implementation executor became unavailable. See
[Apple activity and history](docs/APPLE_ACTIVITY.md).

Native playback reads distinguish explicitly empty source URIs from omitted
`CurrentURI` or `TrackURI` arguments. Missing identity or malformed supplied
track counters fail the observation instead of becoming an empty source or
zero counter. Play Next therefore cannot silently become append after an
incomplete reply, and snapshots cannot save that reply as empty undo state.
Explicit empty values and omitted legacy counters remain compatible. Added
protocol and S1/S2 simulator regressions await execution after dependency-build
resource failures; pinned formatting passed.

### 12.4 A virtual household for hardware-free testing and demos

[`a-sim-core`, `a-sim-gena`, `a-sim-discovery`, `d-e2e-sim`,
`d-e2e-core-scenarios`, `d-sim-subcommand`]

The swarm builds on `rch` workers that are not on the speaker LAN, so every
M2–M5 criterion that says "against a real player" can only be checked by the
owner by hand. `crates/fsonos-sim` serves virtual S1 and S2 players over real
localhost sockets, which is what AGENTS.md asks for in place of mocks.

- Each virtual player has its own localhost port, a device description from the
  scrubbed fixtures, and state machines for AVTransport (URI, queue, transport
  state, position clock), RenderingControl, ZoneGroupTopology (including
  `x-rincon:` joins), and ContentDirectory favorites with synthetic Spotify
  items.
- GENA: SUBSCRIBE, renew, and UNSUBSCRIBE, and a NOTIFY with `LastChange` on
  every state change.
- Discovery goes through a generated seeds file, plus a unicast SSDP responder
  where loopback allows it. Nothing relies on multicast over loopback.
- Fault injection: latency, dropped NOTIFYs, UPnP faults, reboots (lost
  subscriptions), port changes (standing in for DHCP IP changes), coordinator
  re-election.
- `fsonos sim --scenario two-households` lets a new user or an agent developer
  try every command before pointing it at a real house.
- Live checks against the owner's real players are opt-in, `#[ignore]`d and
  never part of CI: `cargo test -p fsonos-proto --test live_lan -- --ignored`
  reads discovery, topology, levels, transport state and a GENA round trip;
  `FSONOS_LIVE_WRITE=1` adds one write that is inaudible by construction
  (SetVolume to the level the player already has); the Tailscale Serve round
  trip (`e2e_tailnet_serve`, `FSONOS_LIVE_SERVE=1`) is the owner's to run.
  Their output names real rooms and addresses, so it stays on the terminal.
- The sim implements only the community-documented control surface, from our
  own scrubbed fixtures. It is a test double for our own client.

### 12.5 Safe agent control: limits, fades, quiet hours, an action log, undo

[`b-snapshot`, `b-policy`, `b-volume-ramps`, `b-action-log-undo`,
`d-safety-surfaces`]

With several agents able to drive the house from anywhere, the likely failure is
an agent doing something careless at 2 a.m. at volume 80. People will only hand
the house to agents they can bound and reverse. The guardrails live in
`fsonos-core` orchestration so every surface gets them.

- `policy.toml`: per-room `max_volume`, a `max_step` per call, quiet hours with
  a lower cap, fade durations, and per-client tool allowlists. Over-limit volume
  is clamped and the response says so; a disallowed tool returns
  `POLICY_DENIED`.
- Owners and permitted administrators can now edit that persisted policy from
  the phone/dashboard's **House limits & permissions** editor, CLI
  `policy configuration` / `policy configure`, HTTP
  `GET` / `POST /policy/configuration`, and MCP `policy_configuration` /
  `configure_policy`. Edits cover defaults, quiet hours, room caps, and complete
  client allow/deny/grant/capped/administration/MCP-profile rules. Every write
  compares a reviewed revision and rechecks current authority while holding
  the configuration lock. CLI partial flags preserve unspecified fields at
  that same revision; the browser reviews a complete draft before saving.
  Explicit empty allow lists remain distinct from inheritance, and room/client
  identities match core normalization. Unrelated TOML entries and comments are
  retained; identical edits are verified no-ops. Changed or uncertain results
  require a new read and review, and a failed selected-daemon write is never
  replayed locally. Policy edits are recorded as configuration changes outside
  playback undo; new limits govern subsequent operations.
- Client identity is a surface plus a principal: `cli` (a person at the
  terminal), `mcp-stdio` (a local agent), `loopback-http` (a local process), or
  a tailnet principal. The daemon binds the tailnet directly by default
  (`ts-autobind`), so a tailnet peer is identified by Tailscale WhoIs on its
  address (`ts-identity`), which can't be forged. The HTTP API's handlers get
  the peer address from a vendored fastapi-http patch (`vendor/README.md`); a
  process on the daemon host calling the host's own tailnet address is
  `loopback-http`, never the owner WhoIs would name. Direct tailnet MCP
  listeners use the same WhoIs rules, while local MCP requests use
  `loopback-http`. With Serve-header trust explicitly enabled, the
  `Tailscale-User-Login` header names a user caller, while a header-less
  request (such as a tagged agent device) on the loopback listener is
  `loopback-http` (full control, subject to safety caps, as `docs/DEPLOY.md`
  and `README.md` document). An unresolved identity never fails a
  request. Caps apply to every identity except `cli`; `unknown` gets read-only
  tools. Policy keys are logins, tags, or node names.
- The host's owner identity follows live Tailscale status even with fixed
  listener binds. A late login gains owner rights without a daemon restart;
  logout, an account change or a tagged node retires the prior owner. Positive
  WhoIs evidence is confirmed against fresh local status, including on IPv6-only
  hosts. Failed observations expire after four checks, and a stopped watcher
  revokes its proof. Owner updates and policy-file reloads preserve each other's
  latest values under one write lock.
- Fades with a duration use stepped `SetVolume`. RenderingControl
  `RampToVolume` takes no duration and only its SLEEP_TIMER type fades from the
  current volume, so it serves only "fade at device speed".
- A zone snapshot (group membership, volumes, mute, transport URI and metadata,
  track and position, play state) is taken before every mutating intent, and
  each action is logged with client, surface, intent, result, and before-state.
  `fsonos log`, `fsonos undo`, MCP `recent_actions` and `undo_last`. Undo says
  what it could not restore (for example, a queue that was replaced since).

Snapshot capture and restoration compare native DIDL metadata by its XML
meaning, so prefix, attribute-order and entity spelling changes do not lose a
valid source. Resource URLs, account descriptors and vendor values still have
to agree. Restoring a paused or stopped source separately authorizes and
confirms inactivity before source selection; it never relies on source
selection to stop playback. Unknown or resumed playback blocks dependent seeks
and level restoration. New S1/S2 regressions cover these paths and uncertain
replies; Rust execution remains pending after dependency builds exhausted
storage and the executor restarted.

Queue-add undo retains bounded before/after queue observations and the original
coordinator address, physical group, source and known boot identity. Each native
add must advance the revision by exactly one to issue a receipt. Undo checks the
complete saved result and sends one revision-guarded removal; matching track URIs
at the old positions cannot authorize deleting a later replacement. Fully
verified one-step undo transitions can advance earlier receipts for successive
undos after restart. Missing proof, counter gaps or wrap, legacy unproved rows,
and changed ownership remain barriers even under force. See
[`docs/QUEUE_UNDO.md`](docs/QUEUE_UNDO.md#queue-additions).

Manual volume writes, native ramp starts and stepped fades serialize through
the same per-room intent lock. A device-speed ramp that receives a definite
unsupported-action response keeps its original intent through fallback reads;
a newer listener volume supersedes it before any old fallback writes. An
ambiguous native reply never authorizes a second ramp. This also keeps a slow
older manual SetVolume from landing after a newer manual or native-ramp start.
Every Fader admission, timed volume step and restoration also verifies the
retained physical player before writing, so an address reused by another speaker
cannot silently receive the old fade. If a listener interrupts a fade-to-pause,
rooms still owned by that fade return to their original levels, the listener's
new level is preserved, and playback stays running.

Shared command proofs also tolerate an advertised address that lags a verified
DHCP move. Only the requested renderer's fresh, unambiguous description can
repair its Location, with unchanged topology before and after that read. A
reused address, conflicting member, changed group/boot or further address move
remains a refusal. SOAP, GENA and description HTTP cannot redirect to another
endpoint; artwork retains its redirect behavior. Source/queue confirmations and
own-player cleanup keep the same verified binding. See
`docs/COMMAND_RECOVERY.md` for the bounded proof and regression coverage.

New volume, mute, group-volume and volume-fade actions retain the exact room
players and level fields they changed. Their undo restores those fields while
preserving the current source, queue occurrence, playback state, grouping and
unrelated room settings. Unmute also retains any volume lowered by its cap;
current caps still apply on restoration. A room manually overridden during a
fade leaves that fade's undo scope. Field-specific observations require no
media or queue read; unreadable or subsequently changed levels require a new
read before normal undo. Existing action rows retain their previous full-zone
restoration behavior.

New tone actions likewise retain their original room player and only fields
whose writes were accepted or may have taken effect. Normal undo verifies the
observed post-action values without reading playback or unrelated tone fields.
A later bass change blocks bass undo, while later treble or loudness changes
remain intact. Partial writes exclude definitely refused and unsent fields;
forced undo keeps that scope. Older tone rows keep their whole-tone behavior.
Simulator regressions cover scope, later changes, partial writes and failed
reads; execution remains blocked at the unchanged asupersync dependency.

Eligible direct queue-replacing playback now retains a durable content backup,
using the same restoration machinery as native removal and reordering. Spotify
albums/playlists, resolved artist/show selections, native Sonos playlists and
container favorites bind the original selected queue to the completed staged
replacement's exact receipt. Undo reconstructs its full ordered contents,
duplicate occurrence, elapsed time, mode and quiet intent after a daemon
restart. Both the original backup and recorded result are bounded; unavailable,
changed or uncertain proof leaves an explicit action-history barrier. Exact
policy reductions made before Play are retained, and mixed command sets require
complete proof for every attempted replacement. Eligible scene replacements
now retain the same bounded recovery for playing and silent loads on unchanged
groups, plus the volume and mute fields the scene changed. Undo reconstructs
and verifies the original queue silently before restoring those levels and
resuming its original play intent. Failed steps, superseded fades, regrouping,
DJ changes and queue-backup recalls remain whole-action barriers. See
[`docs/QUEUE_UNDO.md`](docs/QUEUE_UNDO.md).

### 12.6 Favorites, saved Sonos playlists and library search as play sources

Explicit Spotify artist links now resolve through the owner's read-only catalog
session to at most ten tracks. The top-tracks endpoint is preferred; a 403/404
or a validated ranking with no usable tracks uses a bounded album sample,
with no full-discography or radio claim. CLI,
HTTP, MCP, phone and dashboard share play/next/append behavior. Play stages and
verifies the entire ordered selection before removing the old queue, then
starts in NORMAL mode. Next and append remain silent and support exact-range
undo. The pre-lookup source, group, boot and queue are retained across the slow
catalog read; current policy and rendering availability are checked before
speaker changes. Missing authorization or an invalid selection leaves playback
and levels intact. See [`docs/ARTIST_PLAYBACK.md`](docs/ARTIST_PLAYBACK.md) for
scope, partial-failure behavior and validation status.

The artist fallback can now continue through later track pages when an album's
opening entries are unavailable, uncredited or repeated. Four total track pages
(200 raw rows) are shared across at most three credited albums, retaining one
page for each later eligible album. Same-album canonical requests, raw offsets
and stable totals preserve order and reject inconsistent continuation; a later
API error fails the entire selection. An explicitly empty ranking or a ranking
whose tracks are all unavailable, restricted, local or uncredited now uses the
same bounded fallback. Missing or malformed ranking data, authorization failures
and rate limits remain errors. Localhost regressions cover these boundaries,
positive continuation, the fair album budget and later-page failures.

Show links now use the same guarded play/next/append path. A read-only show
document supplies its identity and first episode page; the resolver selects
up to ten distinct playable episodes in provider order. It can read up to three
more pages of the same show when earlier pages do not fill the selection,
using validated raw offsets and stable totals rather than returned page links.
The four-page, 200-entry bound shares the existing catalog deadline and
cooldown. Malformed or failed continuation reads cannot publish a partial
selection. No latest/unplayed ordering is claimed. Episodes use Sonos' existing
sid-only renderer metadata. Artist and show lookups share the bounded worker,
fresh credentials and retained Spotify cooldown; podcast metadata stays
outside the music library and DJ selection pool.

Explicit ordered selections now share `POST /queue/tracks`, CLI `queue-tracks`
and MCP `add_tracks_to_queue`. One request inserts 1–10 concrete Spotify tracks
or episodes next or at the end, retaining intentional duplicates and current
playback. The phone and dashboard retain exact entries across cached albums,
playlists, filters and their pages, with explicit move, repeat and removal
controls and visible source origins. Every distinct selected page is rechecked
against its own listing revision before review and again at confirmation;
the final command retains the chosen order and intentional duplicates.
Changed selected-source evidence blocks submission. Explicit refreshes, clearing
or closing the chooser retire the selection; browsing another collection retains it.
Group, playback and queue are also checked before submission. Quiet ordered
queue additions accept saved aliases and all/everywhere through CLI, HTTP and
MCP, deduplicating groups and retaining every destination before renderer
reads. Each group receives the same sequence. Complete and partial receipts
retain each insertion range and failure; incomplete CLI/MCP results signal an
error while preserving those receipts. The optional direct destination queue
revision is separate from the library revision and applies to one group only.
A confirmed batch can share one inserted-range undo; any uncertain insertion
leaves a whole-action barrier. The existing `add_to_queue` policy and bounded
insertion engine apply throughout.
See [`docs/QUEUE_TRACK_SELECTIONS.md`](docs/QUEUE_TRACK_SELECTIONS.md).

Explicit selections also support **Play selected now** in both cached-library
selectors, `POST /play/tracks`, CLI `play-tracks` and MCP `play_tracks`. The
request retains 1–10 concrete track/episode occurrences, including duplicates
and mixed kinds, without a Web API catalog lookup. It captures the destination
before renderer reads, honors its optional queue revision and ordinary play
permission/caps, then reuses staged queue replacement to start the first item
in NORMAL order. Full replacement undo is available only with the existing
complete original queue proof; other starts retain the action-history barrier.
Browser review makes replacement explicit and rechecks the selected cached
occurrences, playback and destination queues before one command. Ordered
playback accepts aliases and all/everywhere through CLI, HTTP and MCP,
deduplicating existing groups and retaining every original destination before
renderer learning. Each group receives the same order and intentional
duplicates; a scalar destination queue revision remains valid only for a
one-group selection. Multi-group results retain individual receipts and offer
one undo only with complete replacement proof for every affected group.

Both cached-library baskets expose **Rooms or saved room set** for ordered
playback and quiet queueing. Destination edits retain the basket's order and
repeats while retiring its review. The review shows every affected group and
its source/queue effect. Confirmation rechecks each selected source page and
destination, reserves the existing command lanes, and sends one
`POST /sources/control` with `source.kind = "tracks"` and the resolver's
whole-audience revision. Partial and uncertain results remain visible without
replay. A failed dashboard review leaves the chooser and basket editable;
closing it during a pending read cancels the review.

[`b-favorites-search`] A Sonos favorite carries a working URI and DIDL for its
own household, so playing one needs no render-param learning. That makes it the
earliest real playback on both S1 and S2, and the fallback §6 calls for when a
Spotify track won't enqueue. Library search is token-scored fuzzy matching over
the cached library and favorites (title, composer, performer, album). The
surfaces are in 12.3.

My Sonos favorites also support native authoring through CLI, HTTP, MCP and
both web remotes. The phone and dashboard review the exact source or saved
entry, retain pending and uncertain results through navigation, and recover
against the original household even if its room has joined another group.
Confirmed local changes invalidate the existing favorite pickers immediately.
An observed-current-source preview selects the actual queue occurrence or the
direct track/station; saving retains the speaker's resource and service
metadata. Rename and removal require an exact household-local `FV:2/<n>` ID
and its observed revision. Source, queue, catalog, household, group and boot
checks precede one native mutation and catalog confirmation. Playback, queue,
levels and DJ ownership continue. All writes use `house-config` permission;
an uncertain acknowledgement is not replayed. See
[Favorite management](docs/FAVORITES_MANAGEMENT.md) for interfaces and the
current Rust execution limitation.

Staged container replacement also treats every post-commit start failure as
an uncertain overall operation. A late URI/Seek/Play refusal, including SOAP
800, cannot replay the append and prefix removal through renderer-account
recovery. The initial enqueue can still use bounded account refresh after a
definite rejection. Once committed, a failed start leaves the observed queue
and any intervening source change for explicit inspection; it does not claim
rollback or a completed replacement receipt. See
[`docs/NATIVE_PLAYBACK_RECOVERY.md`](docs/NATIVE_PLAYBACK_RECOVERY.md).

Direct source starts and silent loads retain the same completed-stage boundary.
After source selection succeeds or is confirmed, a failed Play or silent-load
read-back cannot trigger renderer-account or coordinator/address replay, even
for SOAP 800. Initial source-selection refusals keep bounded recovery, while
later errors preserve their original cause and require explicit inspection.
S1/S2 regressions cover listener takeovers and every silent-load read-back stage.

Native saved Sonos playlists are also readable and playable directly from the
household's `SQ:` catalog, independent of favorites or Spotify's cached library.
`fsonos playlists <room>` lists them; `play <room> --playlist <name-or-id>`
replaces the current queue, while `--next` / `--queue` use confirmed native
container insertion and exact-range undo. The phone remote and desktop dashboard
offer the same saved catalog with play/next/append controls. HTTP and MCP share
the catalog, permissions, volume caps and action log. Both Sonos DIDL element forms are
preserved, playlist ids stay household-local, and an uncertain enqueue is not
automatically replayed. Native saved-playlist favorites also expand as
containers, including file-backed resources. See
[`docs/SONOS_PLAYLISTS.md`](docs/SONOS_PLAYLISTS.md) for the interface and failure
contract; simulator coverage is separate from physical-speaker acceptance.

The native iPhone, iPad and Mac remote also selects one to ten saved playlist
occurrences in **Music → Sonos → Read tracks**. Ordered selections can span
same-revision pages and include deliberate repeats, with move/remove controls.
Play replaces the destination queue in normal order; Next and Append insert
silently. The existing one-use command review rereads every selected source page
and the destination queue at preparation and confirmation, then submits both
revisions with one native batch request. Catalog, group or lifecycle changes
retire stale selections. Lost or contradictory receipts remain uncertain and
are never replayed; native save/rename/removal continues through the same writer.

The native Apple remote also provides reviewed queue saving and exact saved-
playlist rename/deletion. It shares the existing command lane, retains the
original household and revision, and keeps uncertain results across navigation
and suspension until an explicit original-household catalog read. No Swift
toolchain was available for local execution; see
[Native playlist management](docs/NATIVE_SONOS_PLAYLIST_MANAGEMENT.md).

The native Apple app now also authors My Sonos favorites in **Music → Favorites**:
save the current native track or station, inspect and rename an exact saved
entry, or remove it. Source and catalog revisions are reread at confirmation;
all changes share the playback command session and retain original-household
results through navigation and suspension. Uncertain outcomes require an
explicit original-household catalog read before another favorite edit, with no
automatic replay. Swift fixture coverage is included; local Swift execution
requires an unavailable toolchain, so the Apple SDK workflow remains the runtime
gate. See [favorite management](docs/FAVORITES_MANAGEMENT.md).

Native queue creation is available through `fsonos playlist-save <room> <title>`,
`POST /sonos/playlists/save`, MCP `save_sonos_playlist`, the phone's
**Queue → Save queue as playlist**, and the dashboard's **Speaker queue →
Save queue as playlist** review. It saves a nonempty
queue on the selected Sonos household without changing playback, queue contents,
volume or the DJ, including a retained queue while radio plays. Titles are
trimmed, nonblank, free of control characters and at most 1023 UTF-8 bytes.
Each save creates a new id, even for an existing title; it never overwrites an
existing playlist. Fresh topology resolves the room's coordinator,
one native save is sent, and a catalog read confirms its new id and title.
SaveQueue has no queue-revision compare-and-set, so the saved contents are those
Sonos handles at dispatch, not a locked preview. The `save_sonos_playlist`
permission belongs to `house-config`; the action log records the catalog change
without taking over playback undo. A confirmed native save remains successful
when local logging fails (`logged: false`). Lost replies and failed
confirmation remain uncertain and are never automatically retried; callers
reread that household's saved catalog before another save. The new Rust save
regressions still require execution; local compilation stopped at
`asupersync` with SIGKILL before tests ran.

New native playlists can also be composed directly from 1–10 ordered Spotify
track or episode occurrences through CLI playlist-create, HTTP
POST /sonos/playlists/create, MCP create_sonos_playlist and the shared
phone/dashboard cached-library selection panel. The entire input is prepared
before CreateSavedQueue seeds the first occurrence. A new exact SQ: id,
title, first item and native revision are proved before revision-checked
suffix appends. Duplicate occurrences and equal-title distinct playlists are
retained; current queue, source, levels and DJ ownership remain untouched.
The existing save_sonos_playlist house-config authority applies without
playback authority. Empty native catalogs remain valid destinations. A partial
creation reports its assigned id and confirmed count, retains the browser
draft and requires original-household catalog inspection; it never retries,
rolls back or infers ownership from a title. Protocol, simulator, surface and
browser regressions cover the complete workflow. See
[Saved Sonos playlists](docs/SONOS_PLAYLISTS.md#create-a-playlist-from-selected-tracks).

The native catalog lifecycle now includes rename and removal through CLI
`playlist-rename` / `playlist-remove`, HTTP `/sonos/playlists/rename` /
`/sonos/playlists/remove`, and MCP `rename_sonos_playlist` /
`remove_sonos_playlist`. These require the exact household-local `SQ:` identity
and an opaque revision from a fresh contents read. The core rechecks metadata,
saved contents, coordinator, group and boot identity before one native
`UpdateObject` or `DestroyObject`, and confirms the result with a complete
catalog read afterward. A same-title rename is a validated no-op. Both are
`house-config` operations that leave playback, current queues, volume and DJ
ownership alone; neither creates a playback undo record. Failed confirmations
remain uncertain with no automatic replay. These checks detect changes but
cannot lock Sonos against another controller between the last read and write.
Renaming does not rewrite scene definitions: existing captured scene titles
must be re-saved, and removing a referenced playlist causes those scene sources
to refuse playback. Simulator coverage is separate from physical-device
acceptance.

Native saved occurrences now support contiguous removal and block reordering
through CLI `playlist-remove-tracks` / `playlist-move-tracks`, HTTP and MCP,
and the shared phone/dashboard playlist editor. Exact native ids and current
contents revisions bind the request to a complete bounded observation (1,000
entries / 4 MiB). One native revision-guarded operation is confirmed against
the complete resulting order; duplicate occurrences and block order survive.
Positions and move insertion slots refer to the original playlist. Empty
playlists retain their identity; no-op moves still validate freshness. The
saved title and id, loaded queues, playback, volume and DJ ownership remain
intact. Future scene recalls use edited contents. Lost or unconfirmed replies
are never replayed. Browser review names the exact occurrences and destination,
rechecks them before dispatch, and retains uncertain results in their original
household. See [Saved Sonos playlists](docs/SONOS_PLAYLISTS.md).

Existing native playlists can now receive 1–10 selected occurrences from a
retained group queue or another saved playlist through `playlist-append-tracks`,
HTTP `/sonos/playlists/append-tracks`, MCP `append_sonos_playlist_tracks`, and
the shared phone/dashboard editor. Separate source and destination revisions
bind the selection; deliberate repeats and supplied order survive. Native
`AddURIToSavedQueue` preserves the destination identity and playing queue.
Every append must confirm the full saved prefix and retained track metadata
before the next write. Confirmation accepts Sonos-enriched fields only when the
incoming track did not supply them, including duration, protocol, album art and
optional creator/album labels. Supplied metadata, source URI, renderer-account
descriptor, original prefix and occurrence order still have to match. A batch that stops after partial progress reports its
confirmed count without replay or automatic rollback. Original-household
recovery reads the destination contents, including the append boundary.
Browser model regressions and pinned nightly workspace formatting pass locally.
The new protocol/core/API/simulator Rust regressions still require execution;
earlier dependency builds were killed before project tests ran. Physical S1/S2
acceptance remains separate.

Explicit Spotify selections can also add 1–10 track or episode occurrences
directly to an existing native saved playlist, without staging them in the
playing queue. CLI `playlist-add-tracks`, HTTP `/sonos/playlists/add-tracks`
and MCP `add_tracks_to_sonos_playlist` retain the reviewed destination revision,
order and repeats. The destination household supplies renderer metadata;
house-config permission and the existing complete-prefix append confirmation
apply. No Web API lookup, playback permission or queue mutation is needed.
Partial additions remain visible and are never replayed automatically. See
[direct saved-playlist selections](docs/SONOS_PLAYLISTS.md#add-spotify-selections-directly).

Both browser library baskets hand their ordered selection to that group's
native playlist editor through **Add selection to Sonos playlist**. Review
shows every addition and the complete saved destination, then rechecks all
selected source pages and the destination revision before one command. Original
household recovery retains the append boundary after an uncertain result,
including navigation away from the selected group. Existing queues and music
remain untouched. Both browser models and the shared production review
component have executable Node coverage in `test-sonos-playlist-cached-add.cjs`.

The phone and Listening room source editors expose these catalog edits through
a shared **Manage saved playlist** review. Both read the exact saved contents
before review and again inside their existing command lane before dispatch.
Deletion names the original household/id and requires a separate permanent
removal confirmation. The review explains captured scene-title consequences.
Receipts survive closing the editor or switching households. Lost or malformed
replies require an explicit read of the original household's catalog before
another managed edit; catalog events retire stale recovery evidence, and the
read reports current presence without inventing the earlier request's outcome.
Browser regressions cover both models, no-op receipts, stale consent, late
replies and scoped catalog recovery.

Both browser views capture a bounded queue observation and recheck the selected
group, revision and entry count before their single save request. Their shared
command lanes associate uncertain saves with the original qualified room.
Only an explicit, valid catalog read for that target releases the uncertainty;
playback refreshes, other households and obsolete reads do not. A relevant
catalog event retires an in-flight recovery read before it can release that
uncertainty. Confirmed receipts retain the native id and offer a separate
catalog-browsing handoff.

The phone keeps its save controller and result outside disposable room cards.
Its Music & DJ recovery entry remains available when the original card is
replaced or every speaker goes offline. Queue events, changed groups and
workspace or visibility changes retire pending reviews. A submitted save keeps
the phone's command lane until its reply settles, including across card
replacement. Browsing an accepted receipt rechecks the original group and
native id; it preserves existing source drafts and sends no playback command.
Unopened controls issue no reads and introduce no background polling. See
[`docs/WEB_QUEUE.md`](docs/WEB_QUEUE.md) for usage and focused regressions.

Native saved-playlist contents are inspectable before playback through
`fsonos playlist-contents`, `GET /sonos/playlists/contents`, MCP
`sonos_playlist_contents`, and **Read tracks** in the phone and dashboard
source selectors. Pages retain original ordered occurrences, including repeated
tracks and missing resource metadata. Bounded native metadata/children reads
and an opaque revision bind continuations to the household, coordinator, boot,
group and saved contents. Changed observations require a fresh first page;
browsing never changes the active queue, playback, volume or DJ. These are
consistency checks, not a lock on the speaker's saved playlist. See
`docs/SONOS_PLAYLISTS.md` for continuation and validation status.

An exact observed track can now be played or queued independently through
`fsonos playlist-track`, `POST /sonos/playlists/track`, MCP
`sonos_playlist_track`, and each browser preview row. The request carries its
native playlist id, one-based occurrence, expected revision and explicit mode
(`play`, `next`, or `append`); no client renderer URI or metadata is accepted.
The server preserves the native track's DIDL, including service descriptors,
and refuses unavailable entries, containers and stale observations. Play
retains the existing queue, applies caps and rechecks the group and selection
around snapshot/policy reads without redirecting or replaying on another
coordinator. Queue modes insert one confirmed occurrence without starting or
resuming playback, with the existing exact-range undo. The browser reviews
and rechecks both the selected track and destination, consumes each submission
once, and retains uncertain outcomes. Browser regressions execute under Node;
the added Rust/simulator cases still await a successful dependency build.

Native saved-playlist selections also support 1–10 ordered occurrences through
`fsonos playlist-tracks`, `POST /sonos/playlists/tracks`, MCP
`sonos_playlist_tracks`, and the phone/dashboard track selectors. Repeated
positions and native service/local-file metadata survive unchanged. Batch play
stages the complete selection before removing the original queue, starts in
NORMAL order, and retains bounded replacement undo; next/append stay silent
and record one exact-range undo. Native contents and optional destination queue
revisions are separate, with the original source/group/boot/queue retained
through preparation. Each browser reviews and rechecks both observations before
one submission, retaining uncertain outcomes without replay. The focused browser
regressions pass (422 tests); added Rust simulation coverage remains unexecuted
after dependency-build failures. See `docs/SONOS_PLAYLISTS.md`.

Those ordered native selections now accept a separate destination `target`
through CLI, HTTP and MCP: one room, a saved alias or `all@S1` / `all@S2`.
The original `zone` retains source catalog authority while each distinct group
keeps its own queue and audience proof. Destinations must stay within the
source household. All groups are prepared before execution; ordered repeats,
playback caps, silent queue modes and individual partial receipts use the
existing shared engines. Source and target revisions are independent; a single
queue revision is valid only for one destination. Phone and dashboard selections
also expose the separate destination with room and alias suggestions, source
group authority, per-group review and partial receipts. Native Apple selection
controls resolve the same room-set audiences. Added S1/S2 and
surface regressions await execution after the workspace build was killed and
the executor disconnected.

Phone and dashboard saved-playlist selections now span pages while retaining
up to ten exact occurrences. Users can reorder, remove or repeat entries in the
selected list, including tracks outside the displayed page. Review and
confirmation reread bounded ranges around those positions from the original
catalog group, validate its revision and each occurrence, and preserve the
requested order through the existing single-group or room-set submission.
Explicit refresh and changed catalog or group observations retire the basket;
transient page-read failures retain it for deliberate retry. Focused Node
regressions cover both shipped controllers, shared verification and DOM panels.

Both browser remotes can save those exact native occurrences as reusable scenes
through **Save selection as scene**. The scene retains order, repeated tracks,
local or native-service resources and the original household, independently of
later playlist changes. Authoring checks the original source ranges and group
again before review and save, submits only the observed positions and revision,
and supports explicit playing or silent recall. The full remote can choose a
different scene group in that household while retaining the original playlist
reader. Scene replacements retain the existing revision check. The focused
browser suites pass 326 tests, including 33 new authoring regressions; see
`docs/NATIVE_TRACK_SCENES.md`.

The Apple playlist basket also offers **Create scene from selection**. It
resolves the chosen room or room set into explicit groups in the existing
scene composer, retains source evidence independently of the destination and
supports per-group playing or silent preparation. Import, review and final
confirmation reread the retained source pages; conditional saves verify the
returned frozen scene and preserve uncertain outcomes without retrying. Added
Swift production-model and transport regressions remain unexecuted in this
session because the Swift toolchain is unavailable. See
`docs/NATIVE_APPLE_TRACK_SCENES.md`.

Live queue occurrences now reach the existing `/queue/selection` executor from
both browser queue views through **Copy selected to rooms…**. Users can copy
1–10 exact native occurrences, reorder or repeat them in the draft, and choose
one room or a room set within the original household. Review shows every
destination's current queue and playback; Play now replaces those queues while
Play next and Append preserve playback. Source observations, physical audience
identity and destination state are reread inside the shared command lane before
one request. The source group is also reserved when it is not a destination.
Per-group partial results and uncertain acknowledgements survive navigation
without retrying the write. Model, loopback HTTP and actual DOM-control
regressions cover the complete browser handoff; see `docs/QUEUE_SELECTION.md`.

Explicit online Spotify catalog search now complements cached library search.
The CLI `spotify-search`, HTTP `GET /spotify/search`, and MCP
`search_spotify` read one page for an explicit track, album, artist, playlist,
show or episode kind. Query validation, canonical source identities, bounded
metadata, permission checks and the existing sign-in/cooldown contract are
shared. Search does not discover speakers, update the library or change the DJ.
Results can feed the existing play and queue commands; choosing a result never
starts playback by itself. Explicit `offset` and `next_offset` continuations
now expose later results through CLI, HTTP and MCP. The phone, dashboard and
shared native iPhone/Mac search panel offer Next/Previous results, then source
choice and the usual room/action review. Continuation advances by raw provider
rows before unavailable or duplicate results are filtered. Query/category edits
and cancellation retire old selection authority; previous navigation rereads
the requested page. Older first-page daemon responses remain readable without
guessing another offset. See `docs/SPOTIFY_SEARCH.md` for the request contract
and validation coverage.

Both browser source selectors also compose ordered selections of up to ten
live Spotify track or episode results across pages and searches. Their lists
retain exact source identities, titles and query provenance, with reorder,
repeat and removal controls. Review and confirmation reread every distinct
selected source page, then inspect the selected group or room-set audience
before one shared source-control request. Destination changes retain the chosen
music while retiring the review; changed source evidence, audiences or queues
block dispatch. Partial results and uncertain replies retain the existing
no-replay behavior. Node coverage exercises both controllers and DOM panels,
including successful slow provider reads and exact original-group checks.

Native physical inputs are also available as explicit sources. `fsonos line-in
<room>`, HTTP `GET /line-in`, MCP `list_line_in`, both browser source selectors,
and the native Apple app's Music → Line-in panel read the destination household's
advertised AudioIn services. Playback
uses `play --line-in`, `POST /line-in/play` and `play_line_in` through the shared
policy, action-log and undo boundary. The exact input player is independent of
the destination coordinator, including a stereo pair's secondary input. Current
device identity, household, group, source and available boot evidence are
retained across preparation and rechecked before both playback writes. Queue
entries remain intact; no regrouping or Spotify grant is needed. A missing
capability is distinct from a failed read, and name/icon attributes never imply
that a cable is connected or audio is arriving. See [`docs/LINE_IN.md`](docs/LINE_IN.md)
for the control and validation contract.

Native line-in playback now accepts saved room sets and household-qualified
all/everywhere targets through CLI, HTTP and MCP. One exact physical input
serves each distinct existing group in its own household, preserving native
queues and grouping. Every destination is prepared and rechecked before caps
or playback changes. Batch receipts retain partial failures and one shared
action/undo boundary; CLI and MCP surface incomplete delivery as an error.
Both browser input selectors now support those room sets through the reviewed
`/sources/control` endpoint. Discovery resolves one household before reading
inputs and rechecks the audience afterward; review and confirmation bind the
exact input UUID and all destination observations to the resolver revision.
Partial results retain each group's outcome without replay. The native Apple
input selector retains its one-group review. The 144 Node source-control
regressions passed; new Rust unit, HTTP and S1/S2 simulator coverage is included
but has not been executed in this environment.

### 12.7 Scenes

[`b-scenes`, `d-scenes-surface`] Named, declarative house states: group layout,
per-room volume, and a source (a favorite, a Spotify URI, or the DJ with a
mood). `scene apply` diffs current state against the scene and issues only the
operations needed. One call replaces five to ten, and it matches how people
describe what they want ("dinner", "work").

Stored scene reads now carry an opaque revision of the exact saved name,
specification and timestamp, including private queue metadata and ownership.
Save and delete requests can bind to that revision; `absent` requires a new
name. Both web remotes retain the proof shown in their review and send it once.
Legacy callers remain compatible, while every write still compares the exact
row authorized before capture or catalog work. A competing edit returns a
conflict without replacing the newer scene or issuing a successful receipt.
The store performs comparison and replacement or deletion atomically across
connections, rejects ambiguous case variants and renames case in one update.
Scene undo also compares its original result; forced undo first observes the
current row and still refuses an edit that arrives during restoration.

CLI saves and removals also accept `--expected-revision`, including `absent`
for create-only saves. MCP `save_scene` and `delete_scene` accept the same
proof from `get_scene` or `list_scenes`; capture, queue backups and authored
definitions share the conditional store boundary. Stdio forwarding preserves
DELETE request bodies so the selected daemon receives the proof. Conflicts
leave newer definitions intact and require a fresh review; failed remote writes
never fall back to the local store. See [Scene edits](docs/SCENE_EDITS.md).
The focused phone/dashboard suite passes all 140 tests, including final-write
conflicts and retained review proofs. New Rust storage, HTTP and public undo
regressions remain unexecuted after local dependency compilation was terminated.

The phone remote now edits complete supported saved definitions in place.
Existing groups, playback choices, volumes, mutes, DJ direction, ordered tracks
and native playlist references populate the editor, while the saved name stays
fixed for routines. Unchanged fields retain exact room reference scope, DJ
expiry seconds, legacy direction absence, track order and repeated occurrences.
Review and confirmation recheck the saved revision, room identities and source
dependencies before one conditional save, without changing music. Captured
queue bookmarks/backups, URI metadata, resolved favorites and native selections
can retain their complete stored source through a revision-bound `saved`
reference. The daemon copies private fields from the authorized original scene,
preserves omitted playback intent and applies the existing conditional store
and undo boundary. The destination must resolve to the original group's current
room; captured queues also retain their physical coordinator and household.
The phone editor exposes this as **Keep the saved source**; CLI and MCP authored
replacements share the same contract. See [Scene edits](docs/SCENE_EDITS.md).

Authored `kind: tracks` sources now retain 1–10 concrete Spotify track or
episode identities with exact order, repeated occurrences and optional titles.
CLI, HTTP and MCP author and expose the full sequence; the web custom scene
editor accepts ordered links and titles and its scene and routine reviews
recheck every occurrence. Recall and scheduled ApplyScene share the existing
bound ordered writer, all-destination readiness, caller/writer permissions,
prospective audience caps and actual replacement receipts. Silent loads never
start the requested queue. Full audience checks bracket destination capture
after intentional regrouping, including for existing artist/show sources.
Complete recalls on unchanged groups can retain queue-content and scoped-level
undo; partial or unproved outcomes remain barriers. MCP marks an incomplete
apply as a tool error while preserving its full receipt. See
`docs/ORDERED_TRACK_SCENES.md`. Focused browser regressions pass; the newly
authored Rust regressions still await execution because local dependency
compilation is terminated before project code is reached.

Both browser library baskets now hand their exact ordered selection to reviewed
scene authoring. The phone opens its custom editor with the complete selected
group; the dashboard reuses its scene-save dialog with a name and explicit
playing/silent intent. Saving performs no queue or playback mutation, retains
order and repeats, and rechecks the saved name and physical grouping before
storage. These reusable scenes can then be selected by ordinary routines.

Authored Spotify artist and show sources are resolved on each recall, including
scheduled scenes. Saving retains the canonical URI without a catalog lookup.
A readiness phase resolves every permitted source, deduplicates repeated URIs,
checks the destination households' renderer linkage, and retains group, source,
boot and queue observations before any scene mutation. Permissions and caps
are refreshed after catalog reads. Intentional regrouping uses the confirmed
final audience and each household's own account; paused scenes silently load
the selected queue. Completed catalog replacements on unchanged groups can
retain complete queue and scoped-level undo; missing restoration proof leaves
an action-history barrier.
Scheduled readiness failures remain unclaimed for a later attempt. The new
S1/S2 simulator regressions are recorded but await execution in CI.

Capturing a non-DJ queue now records its original coordinator, household,
queue revision, selected occurrence, elapsed position and known play mode.
Applying that scene can return from a radio source to the saved queue while
the queue remains unchanged. Recall checks the original player and, when
available, its boot sequence before playback writes. A changed reference
fails that source step and blocks dependent playback. Default bookmark recall
does not edit queue entries. Opt-in `scene save --backup-queues` (also HTTP,
MCP and web capture) retains complete ordered contents with a 1,000-entry and
4 MiB per-queue bound. Backup recall stages and verifies the saved suffix
before removing the old prefix with the speaker's revision guard, then
restores occurrence, time, mode and playback intent on the original player.
It tolerates prior queue edits and reboots, but fences concurrent changes and
never replays uncertain writes. Paused recall stays silent. A complete backup
recall on unchanged groups now retains its actual reconstruction receipt and a
bounded backup of each replaced original queue. Reviewed undo restores the
original duplicate occurrences, selected track, elapsed position, known mode
and scene-scoped levels in silence before restoring the original play intent.
Partial scenes, missing proof, changed groups and unproved content no-ops remain
whole-action barriers. Existing `keep` scenes retain their original behavior.
See `docs/SCENE_QUEUES.md` for the capture and apply contract.

Bonded-room scene sources and joins now address their actual coordinator,
including a hidden member, while fades and playback caps retain the complete
logical-room audience. Captured queue bookmarks and backups can be edited
and recalled on that original hidden owner. Saved player and household
identity remain binding; changed leadership never substitutes another
speaker's queue. S1/S2 simulator regressions cover capture, retained editing,
recall, silence, policy and undo; their execution still awaits a successful
build of the existing runtime dependency.

Authored scenes also accept native saved Sonos playlists through
`{kind: "sonos_playlist", name: "SQ:7"}`. Saving resolves and pins the actual
household, exact native id and catalog title. Each recall stages the saved
playlist's current contents; renamed, missing or cross-household references
require an explicit new save. A paused load never starts the queue. Permitted
sources are checked before caps or grouping writes and again at source
execution, including the final coordinator and group membership. Caller and
saved-writer playback permissions and caps both apply. Schedules use the
existing ApplyScene action and check catalog readiness before claiming a run;
partial or uncertain writes are not replayed. Completed replacements on
unchanged groups can retain complete queue and scoped-level undo for both
playing and silent loads. CLI, HTTP, MCP and the browser scene editor share
this source; see `docs/SONOS_PLAYLIST_SCENES.md`. Browser regressions pass;
the new S1/S2 simulator cases remain unexecuted behind the local dependency
build failure.

DJ scenes check every permitted prospective start after caller/writer policy
filtering and before any volume cap lowering, fade supersession, grouping,
queue, or steering writes. Readiness uses the future coordinator's inventory
identity and does not modify the current feed, selection RNG or sessions.

Favorite and canonical Spotify scene sources now share that admission boundary.
Every permitted favorite must still resolve uniquely to playable content, and
Spotify tracks, episodes, albums and playlists must have the appropriate
renderer template in their target household. Album and playlist checks reuse
playback's container learning, including a household with only a matching
container favorite. A failed source check leaves all groups and levels intact;
scheduled scenes retain their occurrence and retry within the existing grace
period. Sources are resolved again at execution, so these reads do not promise
an atomic speaker snapshot or replay a failed mutation. Arbitrary stream URLs
are not fetched during admission.

For Favorite and URI sources, explicit `playing: false` always selects the
silent loader, even if the prior source was playing or its snapshot is
missing. The loader confirms inactive transport before selecting the new
source; it never starts the requested music just to pause it afterward.
The whole silent source operation requires both its playback permission and
`pause` for the caller and saved writer. Denied source operations are omitted
before readiness reads, while independently permitted room changes remain.

DJ sources now use the same explicit silent intent. `SceneOp::Dj.start` is
false exactly when `playing` is false; the executor calls a separate silent
hook instead of starting and then pausing. Readiness, caller/writer pause
authorization, scheduled retries and scene receipts carry that intent.
A silent DJ load does not invoke playback cap lowering or a fade-in; explicit
scene volume changes retain their normal policy checks.

The feeder prepares whole works without Play, preserves the selected occurrence
and elapsed position of a still-owned queue, and saves a suspended feed.
Existing feeds checkpoint suspension and caller provenance before speaker I/O.
Stopped/error callbacks and stale Playing callbacks cannot release suspension;
normal feeding resumes only after fresh owned playback confirmation or an
explicit successful DJ start/skip. Suspension survives daemon restart, and
legacy saved feeds default to the prior active behavior. Unsupported DJ hooks
refuse at readiness rather than emulating a silent load with audible playback.

DJ scene execution now passes the confirmed post-regrouping household layout
to both steering and playback preparation. An existing feed therefore checks
ownership against the group the scene actually established, instead of the
earlier planning inventory. Audible and silent recalls retain their selected
queue occurrence and elapsed position when the coordinator remains the same;
the scene hook also receives a newly promoted coordinator's confirmed group.

Retained-source scenes also require a known Paused or Stopped observation to
omit an explicit pause. A Transitioning/Unknown state or failed snapshot still
plans Pause. Added regressions cover planning, S1/S2 simulator execution, daemon
persistence, caller/writer policy, scheduled readiness and actual DJ-engine
continuation after regrouping. Targeted formatting passes. Workspace compilation
was terminated with exit 137 during dependencies before project checking; the
new Rust tests remain unexecuted, and static review is not a runtime pass.

### 12.8 An instant CLI through the daemon

[`d-cli-daemon-client`] The CLI uses a running daemon's warm state when one
answers (`zones` in under 100 ms) and otherwise falls back to direct LAN mode
with the cached inventory only when no matching local daemon owns the data directory.
A failed short health probe or unavailable startup metadata while the daemon
lock is held returns `NOT_READY` to CLI and forwarded stdio MCP calls. A later
explicit retry can reach the recovered daemon without starting an independent
controller during its startup or shutdown drain. Every command takes `--json`;
shell completions complete room names; `--daemon` and `--direct` force a mode.
Existing simulator-route confinement remains in force.

Local daemon replies are decoded incrementally. CLI and forwarded stdio MCP
calls finish when a complete length-delimited or chunked response arrives,
without waiting for socket closure. Header/trailer metadata is bounded to
64 KiB and decoded response bodies to 16 MiB; chunk framing is discarded as it
is consumed. Unframed replies still require EOF. Truncated, oversized or
ambiguous replies retain the existing uncertain-mutation result and never
authorize a retry. The total request deadline remains in force throughout.

### 12.9 A DJ that learns

[`c-dj-feedback`, `d-dj-feedback-surface`] `dj like` and `dj dislike`, early
skips (under 30 s) as a negative signal, and full listens as a weak positive,
keyed by track or work, artist and album (and by composer and performer for
classical works), nudging the genres they carry, and decaying over weeks.
Learned feedback ranks below the owner's manual preferences and above the raw
account signals (§12.1). Today the `feedback` rows carry `work_key`,
`composer_key` (a song's lead artist, a classical work's composer) and
`performer`; separate artist and album keys come with the library migration
of `c-dj-taste`. Time-of-day programs set the
default mood when none is given.

An unreadable feedback history is distinct from an empty history: new starts,
skips and rehearsals report the failure, while automatic selection retains
queued music and waits for a successful read with a 30-second retry backoff.
The last accepted model stays intact, including whole-work exclusions. DJ stop
remains available. Confirmed explicit and implicit feedback writes stay saved
when only model readback fails, preventing duplicate signals during recovery.
New S1/S2 regressions cover failures, recovery and duplicate prevention; their
Rust execution is still blocked by the dependency-build resource failure.

`dj stop` now checks the current source, selected queue occurrence, retained
work contents and group incarnation before sending Stop. A source handed to
radio, Connect, an announcement or a replaced queue releases the DJ without
interrupting the listener's new playback. Failed prerequisite reads and definite
speaker refusals remain explicit errors; an attempted Stop with an uncertain
outcome retires automatic feeding, including any saved exhausted-queue retry.
The daemon checkpoints retirement before any Stop can reach the speaker; an
unwritable checkpoint returns an error before speaker I/O. A successful or
uncertain Stop stays retired across restart even if storage fails immediately
afterward. These are bounded observations, not an atomic lock on another
controller's changes.

The DJ feed records anti-repeat play history only after observing `Playing`
for its exact owned queue occurrence. Selecting a track while stopped, paused
or buffering does not count as listening, including a refused initial `Play`.
A later successful start at the same position records once; duplicate events
and pause/resume do not add another play. Simulator regressions cover these
transitions; their Rust execution remains blocked by the dependency-build
resource failure documented for this session.

Renderer status now survives GENA and complete readbacks independently of
transport state. `transport_status` is available in zone state, CLI/MCP
status, the legacy bridge, and SSE; an explicit SSE null clears the old status
to unknown. Missing status never becomes an invented `OK`.

The DJ handles a freshly confirmed stopped `ERROR_OCCURRED` by selecting
the first movement of the next intact, already queued DJ work. It checks the
current occurrence, both complete works, the queue revision, source, group
membership and coordinator boot around the attempt and between its stages.
It never skips over an owner's intervening items or enqueues during recovery.
Each Seek/Play is sent once through the existing volume-cap transport; an
unconfirmed mutation ends automatic management without clearing or undoing
the queue. At most three attempts are admitted in any rolling five-minute
period, with the budget retained in saved feeds; an explicit DJ start or skip
starts a new budget. Recovery notices distinguish confirmed Playing+OK from
an accepted continuation whose playback is still unconfirmed. Speaker errors
interrupt implicit taste feedback, so they cannot become dislikes or completed
listens, and cannot enter ordinary dry-queue restart logic.

The daemon now checkpoints each admitted renderer recovery before its first
mutation. The reserved budget and an in-flight marker share the saved revision
with the feed's initiating clients and group evidence. Failed persistence
defers recovery without consuming an in-memory attempt. Queue ownership,
selected occurrence, group and exact play mode are rechecked after the disk
write. An interrupted marker restores an inactive feed, so a process exit or
failed completion save cannot replay a possibly completed command; the queue
and playback remain untouched until an explicit DJ start. Older saved budgets
remain readable without a marker.

Ordinary exhaustion retains the original queue end in saved feeds until the DJ
has refilled and confirmed playback of its successor. A daemon restart can
therefore finish a refill whose final Play was explicitly refused, after fresh
source, occurrence, complete queue, audience and boot checks. The daemon consumes
both the pending end and its old playing-position evidence on disk before a
retry; a crash or failed subsequent save cannot replay an uncertain mutation.
Failed checkpoint writes defer the attempt with bounded backoff. A definite
speaker refusal can rearm the cursor, while an unconfirmed start ends automatic
management and leaves the queue intact. Older saved files remain readable.

These renderer-error changes include protocol, simulator, live-state, surface
and DJ regression cases. Rust compilation and test execution for the additions
remain unverified after dependency-build memory failures and the execution
environment becoming unavailable.

### 12.10 Schedules and a sleep timer

[`b-scheduler`, `d-schedule-surface`] Daemon-side and persisted:
`fsonos sleep Bedroom 45m` fades out and pauses;
`schedule add "weekdays 07:30" dj start Kitchen --mood bright` or a scene.
Device alarms can't start the DJ or a scene and differ between S1 and S2, so the
daemon owns scheduling. A run missed by more than 10 minutes is skipped.

Sleep set, extend, cancel and read operations now accept saved room aliases,
`all` / `everywhere`, and `all@S1` / `all@S2`. Each distinct existing group
retains its own timer and returns its confirmed result or failure; grouped
rooms act once and cross-household targets do not regroup speakers. Immediate
and scheduled faded pauses use the same resolved audiences, with bounded
concurrent fades, unchanged inactive groups, per-group receipts and one
non-undoable action-history boundary. A scheduled fade retains its admitted
physical audience through the durable occurrence claim. CLI, HTTP and MCP
preserve partial results without replay, and the phone and dashboard expose
reviewed bedtime actions through their shared room-set panel. Reviews include
each group's current timer and playback, tolerate ordinary countdown progress,
and invalidate after changed targets or timer edits. See
[Multi-room bedtime](docs/MULTI_ROOM_BEDTIME.md).

The phone and dashboard routine forms also create and edit pause routines for
saved aliases and household targets, including fades up to 600 seconds. They
review complete physical groups and recheck the resolver revision before
saving, preserve an edited routine's target expression and creator, and send no
immediate playback command. Future occurrences resolve the saved target anew.

Run and skip admission atomically compare the stored schedule definition,
enabled state and prior occurrence while recording the new occurrence. A pause,
removal, replacement or competing claim committed by another process before
this boundary prevents the stale prepared action from running. Later edits do
not cancel an already claimed run, and delivery errors never replay it.

Saved routines now support in-place definition updates through CLI
`schedule edit`, HTTP `POST /schedules/update` and MCP `update_schedule`.
Every current schedule read supplies an opaque revision; replacement compares
the complete observed row atomically, including its last occurrence. The
routine retains its id, creator, creation identity and paused state. Both the
editor and original creator must be allowed the new action, target and DJ
direction. A changed definition applies only to future occurrences, while a
matching definition is a validated no-op. Changed one-shots require a future
time. A competing claim invalidates the editor's revision; a committed edit
fences an old prepared action. Pause, resume and removal use the same guarded
store boundary. Edits send no immediate speaker commands and are explicitly
non-undoable configuration changes with an action-history barrier. See
[`docs/ROUTINE_EDITING.md`](docs/ROUTINE_EDITING.md).

CLI `schedule pause|resume|rm --expected-revision` and MCP
`pause_schedule`, `resume_schedule`, and `remove_schedule` now carry that same
optional observed revision. Daemon and standalone paths reject a later edit,
enabled-state change or claimed occurrence without changing the newer routine.
Legacy id-only commands remain available. Conflicts and uncertain replies
require a fresh read and review rather than an automatic retry.

The phone and dashboard expose the same all-action routine editor. They retain
the complete original action when changing its time, review the old and new
definition, and send the observed id and revision only once. Saved aliases,
exact DJ lifetimes and announcement defaults survive editing. Pending drafts
and results remain tied to the original routine across closing, stale reads
and lost replies; explicit schedule refresh observes recovery before a new
review. The dashboard also creates all five routine types through this shared
form and uses its existing stored-command coordination for updates.

The native iPhone, iPad and Mac remote can change a routine's time in place
through **Schedules → More → Change schedule time**. Its complete saved action
remains intact for all five types, including room aliases, exact DJ lifetimes,
announcement defaults, creator and paused state. A shared one-use review reads
the stored definition twice and sends its exact revision with one update.
Pause, resume and removal also carry revisions when available; legacy lists
remain readable, but time editing requires a revision. Lost replies and
contradictory receipts remain uncertain without automatic retries. Ten native
regression cases are included; Apple SDK execution remains pending after the
local executor disconnected. See [routine editing](docs/ROUTINE_EDITING.md).

The native remote also creates scheduled spoken reminders and generated chimes.
Its announcement composer keeps explicit household-qualified recipients separate
from the playback selection, supports optional speech voices and default or
explicit volume, and retains drafts across refreshes. Review and confirmation
both reread the named rooms, then the existing one-use schedule flow stores the
complete recipe with one request. Creation does not synthesize or play audio;
uncertain replies do not replay the write. DTO, command-session and screen
regressions cover both source kinds, multi-household recipients, regrouping,
missing recipients, cancellation and uncertain acknowledgements. See
[Scheduled speech and chimes](docs/SCHEDULED_ANNOUNCEMENTS.md).

Scheduled DJ starts and scenes now check the exact prospective steering,
selectable music and required Spotify renderer before claiming an occurrence.
For a player that already leads its group, admission also checks current owner,
source, coherent queue identity and capacity for the exact planned movements.
A scene's future coordinator establishes that proof after regrouping, and
execution always reacquires it before sending any enqueue mutation.
Temporary failures remain due, with a 30-second readiness retry interval and
the existing grace deadline. A retained complete queue can resume without new
library picks. The worker rechecks the definition and deadline before claiming;
after dispatch, even an error is not replayed because speakers may have acted.

### 12.11 Move playback and whole-house mode

[`b-move-party`, `d-house-verbs`] `fsonos move Kitchen Bedroom` joins the
target to the source's group, confirms the join from the topology (read every
100 ms, up to 5 s), then removes the source, handing coordination over first
with `DelegateGroupCoordinationTo` when the source leads, so the track and
position carry over and the DJ session follows.
`party` groups every room in a household. S1 and S2 players cannot be grouped
together, and the command says so instead of failing quietly.

Same-household copied moves and unsupported-delegation fallback now reuse
complete native Spotify queue and direct-source metadata. Queue backups and
relocation share the same replay-identity checks, including selected-track
evidence for incomplete queue item identities. Existing music can therefore
move without a Spotify favorite when its observed native evidence is sufficient.
Cross-household copies still learn the destination household's service linkage.
Queue occurrences, account metadata and source ownership remain checked before
destination writes and before releasing the original playback. See
[Moving queue playback](docs/MOVE_QUEUES.md).

Copied playback and the fallback for unsupported native handoff retain the
source until destination playback is confirmed without an explicit renderer
error. `ERROR_OCCURRED` defeats a `PLAYING` or `TRANSITIONING` observation,
including later confirmation reads, so a failed destination cannot stop the
working source. Missing or other transport-status values preserve their prior
behavior. An error on the old destination source does not block replacing it,
and paused transfers remain silent. Commands are never repeated to clear a
renderer error; inspect the destination before requesting another move.

An acknowledged join now requires the same complete-room topology proof as a
lost acknowledgement: the original bonded room and every retained destination
member must appear under the intended coordinator. The controller observes
coherent household witnesses without replaying the join. Unconfirmed dispatched
joins report an uncertain outcome, including network or malformed-response
failures whose effects cannot be established. Ordinary joins use a three-second
observation budget; moves supply their existing five-second budget to the same
proof, replacing their separate weaker membership wait. Network request timeouts
still bound in-flight reads.

A group departure now confirms the complete original bonded room before
reporting success. Acknowledged and lost coordinator-handoff replies share the
same bounded topology proof, retaining the remaining rooms on the chosen heir.
If a hidden stereo half remains behind, each rejoin is sent once and the final
whole-room membership is verified. Failed or unobserved reunification reports
an uncertain partial handoff, preventing automatic replay. New S1/S2 simulator
cases cover these transitions; execution is pending after the build runtime
became unavailable. See [Command recovery](docs/COMMAND_RECOVERY.md).

### 12.12 Announcements

[`b-announce`, `d-announce-surface`] Snapshot, set a policy-capped announcement
volume, play a clip, wait for STOPPED via GENA, restore. Offline Linux speech
prefers FrankenTTS (`ftts`), with espeak-ng discovery and explicit local Piper
models; macOS keeps `/usr/bin/say`. Owner-controlled `speech.toml` or environment
settings can select a backend, voice, deadline, or an executable argument array.
Text goes on stdin and arguments are never shell-interpolated. Generation runs
in private staging, with bounded output, deadline cleanup, and complete PCM WAV
validation before playback. `doctor` identifies the selected executable without
claiming that models or synthesis were tested. Chimes are generated, not copied;
`announce --file` and HTTP/MCP `wav_base64` reuse the same validated clip path.
Clips are served from the GENA sink listener, which the speakers can already
reach on the LAN; control endpoints never move onto that listener. Regression
and simulator checks remain separate from opt-in real speech and physical-Sonos
acceptance.

Announcements also expose bounded jobs through CLI `--background`
and `announcements`, HTTP `/announcements`, and MCP start/list/get/cancel tools.
The phone remote and dashboard share job observation and cancellation, release
their creation flow after admission, and show each household's final restoration
receipt. Synchronous, scheduled, and background delivery share capacity; queued
cancellation sends no speaker writes. Local speech synthesis also observes
cancellation during its process poll, reaps the engine and its Unix process
group, and discards unpublished audio. Active cancellation preserves newer
manual playback or group ownership. A cancellation request is distinct from
completed restoration. Exact admitted room identities survive alias edits;
ordinary callers see their own jobs and the configured owner can inspect all.
See [Announcement jobs](docs/ANNOUNCEMENT_JOBS.md).

The native Apple composer now admits those same background jobs after its
existing speech, chime or WAV review, releasing the remote's controls once the
daemon accepts the request. Connection-owned receipts preserve the original
recipients across room changes and panel closure. A house-level jobs view works
without online speakers, observes active delivery with bounded foreground
polling, and separately reviews exact-job cancellation or pending-recovery
abandonment. Uncertain submissions and control replies are retained without
replay and require an explicit job-list observation before another announcement
change. New Swift client and lifecycle regressions await execution because the
implementation executor became unavailable.

Retained pending recovery now has an explicit abandonment action on CLI,
HTTP, MCP and both browser job panels. The original caller or configured owner
can keep current playback and retire all remaining unclaimed household records
for that job in one durable transaction. This sends no speaker commands and
unblocks only those retired records; an active cleanup claim refuses the whole
request. Existing household receipts survive, and abandoned recovery remains
failed/incomplete with an explanation of the state left unrestored. Browser
confirmation is separate from ordinary cancellation; uncertain replies consume
the confirmation without replay. All 98 Node announcement regressions passed;
new Rust ownership, transaction-race, restart and storage-boundary coverage
requires a Rust toolchain before its results can be claimed.

An orderly daemon stop closes announcement admission and cancels all accepted
delivery before draining workers. Queued clips and speech generation stop;
active clips restore through the same ownership checks as explicit cancellation.
Earlier scheduler reservations and requests still resolving rooms cannot bypass
shutdown. The bounded drain does not wait for a five-minute clip to finish.
The daemon now journals per-household snapshots, physical identities, temporary
group ownership and attempted effects before speaker writes. On restart, a
supervised worker can restore a still-owned announcement without replaying its
clip, including a start whose SetAVTransportURI or Play applied before the
established marker was saved. Complete pre-dispatch evidence admits the existing
fresh ownership proof; it never authorizes cleanup by itself. The original
persisted record remains the exact claim/current/complete authority. Fresh source, pause, group, endpoint and boot checks preserve
newer listener intent; restored levels use the initiating caller's current caps.
A durable claim precedes cleanup, so a second crash never replays uncertain
restoration. Incomplete preparation and previously claimed cleanup retain
explicit incomplete receipts instead of inventing recovery authority. Recovery
expires after 24 hours, keeps unavailable households pending, and retains bounded
receipts under the original job and caller identities. Interrupted sleep fades
are retired by their exact old coordinator and deadline; a newer timer survives.
Direct clients without the daemon journal retain process-local recovery.
Startup regressions cover applied source selection and Play on S1/S2,
including queue and level restoration, partial-group survivor handback, and a
checkpoint written before any clip dispatch. The broader recovery suite covers
original groups, queues, levels and mutes, newer listener intent, unreadable
devices and one-time cleanup claims.
The new Rust integration tests still require an executable workspace build;
no Rust toolchain is installed in the current environment, and storage checks
alone do not establish Sonos or complete daemon acceptance.

Announcement cleanup rechecks each room's current volume cap immediately before
restoring an owned level. Quiet hours and policy edits during the clip can lower
the restored volume; a later higher cap never raises it above the captured
level. Newer listener volume changes remain untouched. Preparation and cleanup
use separate callbacks so restoring levels does not suspend a sleep timer or
fade again. S1/S2 regression cases cover these boundaries; Rust execution remains
pending after the local build filesystem filled and the executor became unavailable.

An owned announcement's explicit renderer error now fails delivery and starts
normal restoration without waiting for its clip deadline. The error takes
precedence over playing, transitioning and stopped transport states. Fresh
source checks and intervening GENA events still preserve newer manual sources,
pauses and group ownership; status-only callbacks also wake the watcher. The
clip is never replayed, and completed restoration cannot turn failed delivery
into a successful background job. Direct S1/S2, GENA and job-receipt regressions
are included; their Rust execution remains blocked by the existing dependency
compiler's SIGKILL.

Announcements use a media URL selected for each household's actual temporary
leader after fresh topology is read. The same generated clip is served through
the listener on that player's local route; missing routes fail only their own
household before fade/sleep suspension, level changes or speaker writes. Routed
URLs remain consistent through DIDL, playback observation and restoration.
Daemon-backed synchronous, background and scheduled calls share this path;
direct CLI calls retain one media listener per distinct required local address
through restoration. Seven new API/simulator and direct-listener regressions
cover independent household delivery, fresh leader selection, missing routes,
media fetches and scheduled occurrence handling. They await Rust execution
behind the same dependency-build SIGKILL; focused browser announcement/event
regressions pass all 99 tests.

### 12.13 Live events and a web remote

[`d-events-sse`, `d-web-remote`, `d-http-hardening`] `GET /events` streams zone-state deltas, DJ
picks, and action-log entries as server-sent events (fastapi_rust has SSE
support). The API is unauthenticated, so before any browser page uses it
(`d-http-hardening`) every listener checks Host and Origin and accepts writes
only as JSON. A single static page served by the daemon
(rooms, now playing, volume, play/pause/skip, DJ mood, scenes) is a phone remote
over the tailnet, with no app store and no account. *As built:* the daemon
serves two pages, the remote at `/` and the listening room at `/dashboard`,
which cover the queue, the library, scenes, schedules, sleep, announcements
and the DJ too. The dashboard's **Standing taste** editor manages persistent
preferences for every group through `GET`/`POST /dj/preferences`, including
when no speakers are online. Its **Rehearse a set** view calls the existing
read-only `POST /dj/rehearse` planner for a selected group, start time, work/hour
limit, seed and optional temporary mood or filters. It shows whole works,
selection reasons, house-time dates and offsets, and hourly energy and variety
without changing playback, queues, steering or listening history. Results are
explicit snapshots; ordinary playback updates retain them, and changed groups
or membership retire them. Neither workflow adds background polling. See
[`docs/DASHBOARD.md`](docs/DASHBOARD.md) for usage and validation commands.
Native iOS and macOS remotes (`apps/apple`) speak the same
HTTP API over the tailnet; whether they are a first-class surface of this
plan is the owner's open decision (bead 8hhv.13).

Both browser remotes search the playing queue through the shared native
`/zones/{room}/queue/search` endpoint. The phone submits one bounded request
per explicit section instead of fetching every queue page over the tailnet.
Results retain exact occurrences, duplicate tracks and raw examined coverage;
continuation requires the same queue revision. The phone's search deadline
allows the server's scan budget and final consistency checks to finish, while
its existing lifecycle and command lane prevent late results or repeated
mutations. See [Queue search](docs/QUEUE_SEARCH.md).

The dashboard queue editor also selects up to 100 consecutive entries across
pages, matching the native edit limit. An explicit range read retains exact
occurrences, revision, length and original group; page navigation keeps an
unchanged selection while retiring its previous review. The shared command
lane rereads the complete selected range before one move or removal, preserving
duplicate tracks and original destination coordinates. The five focused Node
queue suites pass 168 tests. See [Dashboard queue](docs/DASHBOARD_QUEUE.md).

Native queue and catalog changes also arrive through coordinator
ContentDirectory subscriptions. A paused reorder or replacement with the same
queue length emits `zone.state` with `queue_changed: true`; favorites and saved
Sonos playlists emit a household-scoped `catalog.changed`. Bounded counter
parsing and per-lease deduplication reuse renewal, sequence-gap and reboot
recovery. Initial or replaced leases and missed events retire prior observations.
These are invalidations, never queue revisions that can authorize a write.

The live daemon also serves callbacks on each local address required by its
routes to the players. Separate speaker networks receive their own callback
URLs, while players on the same route share a specifically bound listener.
One listener's failure or route change leaves the other listeners available;
bounded callback intake gives each network a turn. An unavailable route has no
substitute URL on another interface, and partial listener failures remain
visible in health and doctor. See [Callback routing and recovery](docs/CALLBACK_RECOVERY.md).
Completed same-SID renewals, new subscriptions and cleanup are also processed
after every bounded callback burst, so continuous notifications cannot retain
all lease-worker slots. Renewals preserve their live sequence cursor and new
subscriptions replay their retained initial events. A viable replacement of an
existing stream still waits for buffered old-SID evidence to drain; superseded
or cancelled replacements are retired without that wait.
The new Rust socket and simulator regressions await execution because the
existing `asupersync` dependency compilation is still killed in this environment.

The phone and dashboard coalesce affected reads, retire stale reviews and fence
late catalog replies without issuing playback commands. Closed views stay lazy.
The DJ invalidates its queue evidence before its next applicable reconciliation,
including for a same-length external edit. Its own append notifications retain
full-listen attribution, refill backoff and the exhausted-queue retry cursor;
fresh queue and ownership checks still gate automatic mutations. MCP consumers
receive the same journal events. See [Event delivery](docs/EVENT_DELIVERY.md)
and [Live queues](docs/WEB_QUEUE_LIVE.md). Added Rust/simulator regressions await
execution because the existing asupersync dependency build was killed before
project checks completed; focused browser regressions ran successfully.

### 12.14 Self-healing identity

[`b-self-healing`] Everything is keyed by player UUID, never by IP. An
unreachable player is re-resolved through SSDP or seeds and the call retried
once; a command that fails with UPnP 800 refreshes topology and retries once,
but only if the coordinator actually moved (800 also means a wrong Spotify
DIDL); a reboot (lost subscription SID)
triggers resubscription. Each path is tested with sim faults.

Startup and direct commands first probe explicit seeds and remembered player
addresses. If that fast pass is incomplete, its discovery fallback keeps every
already-loaded address as a seed. One offline remembered endpoint therefore
cannot hide a different reachable household when multicast replies cover only
part of the house. A fully successful known-player pass still avoids the
discovery wait. Regression cases cover partial multicast, failed multicast and
a rediscovered address alongside a reachable remembered household. The changed
files pass pinned rustfmt; Rust execution remains blocked because the
asupersync dependency compiler was killed before project code was checked.

Group-command recovery retains the originally requested room's UUID separately
from its initial coordinator, so a former leader joining an unrelated group
does not redirect the retry there. A recovered playback start rechecks caps
for its actual audience and records history against that destination. If the
room or physical-player membership changed, its obsolete before-state becomes
an undo boundary; a coordinator-only handover remains undoable. Coordinator
and address recovery still share one retry budget, and partially completed
operations are not restarted. See [`docs/COMMAND_RECOVERY.md`](docs/COMMAND_RECOVERY.md).

Coordinator-retry topology reads retain verified endpoints when Location lags.
When another group member witnesses a handover, a mismatched leader address gets
its own bounded proof: the complete household view must agree except for that
leader's Location. Failed destination proof preserves the original inventory
and command failure. S1/S2 regressions cover persistent lag, Location catch-up,
requests naming another member, real address moves and conflicting evidence.

Reviewed source playback and ordered queue additions share the same endpoint
repair at their already admitted coordinator address. An unchanged physical
audience can execute while Location lags; the review still cannot adopt a new
group or address. S1/S2 surface regressions cover successful play/next/append,
retained repeats and paused playback, identity failures and post-write drift.

Native saved-playlist and My Sonos favorite operations also use the shared
verified endpoint repair when discovery finds a new address before topology
updates its Location. Catalog reads, saves, selections and edits retain the
original coordinator, physical group, boot identity and catalog revision;
repair itself leaves current playback, queues and levels untouched. S1/S2
simulator regressions cover complete playlist/favorite lifecycles, matching
revisions after recovery, and refusal before writes when identity evidence
is missing, ambiguous or changed.

Snapshot capture and its completion check now retain the same verified
endpoint repair rather than reapplying a lagging Location to the live view.
Scene capture/regrouping and native-playlist source readiness, queue replacement
undo, and announcement admission, handoff and durable restoration share that
proof. S1/S2 workflow regressions cover complete capture/restore, grouped scene
application, original queue/position/order restoration and checkpointed
announcements, with mismatched endpoint identities refused before writes.

Playback source/queue starts and resume verify that the addressed endpoint
belongs to the retained coordinator before the first write. Silent loading and
its prerequisite pause share the same coherent-topology check. The coordinator's
presence elsewhere in a household is insufficient, including during lost-reply
confirmation. A stale initial target reports `NOT_COORDINATOR` without a fabricated
SOAP code and enters the existing one-budget, original-room recovery path. A late
ownership mismatch cannot replay a partially completed operation. S1/S2 simulator
regressions cover wrong-endpoint rejection and successful intended-room recovery.

Acknowledged starts now recheck their completed stages too. Direct sources
must still match their requested URI and supplied metadata before Play. Queue
starts retain the original requested occurrence and revision before source
selection, then check that proof and the preceding stage before each dependent
write. Ordered starts retain NORMAL through the final Play admission. An absent
occurrence fails before source interruption; a later takeover or unreadable
proof leaves an uncertain partial result without restarting completed writes.
These observations do not lock another controller out between reads and writes.

After queue source selection succeeds, later mode, seek, Play and silent-load
confirmation failures retain an uncertain partial result. Core coordinator or
address recovery cannot restart those completed writes. Initial source refusals
keep their existing bounded recovery, and a confirmed ambiguous acknowledgement
can still advance without replay.

The daemon supervises its live inventory/event worker, DJ queue follower,
listening-history follower and configured Spotify refresh watcher alongside
required HTTP/MCP listeners and the scheduler. An unexpected worker return or
panic triggers the normal shutdown drain and a nonzero exit for the installed
service manager to recover. Worker-creation errors fail startup. Shutdown stops
event consumers promptly and bounds waits for outstanding network work; it does
not replay a failed playback command. Ordinary player outages and Spotify read
failures retain their existing retry/backoff behavior. A dead live model
withdraws readiness and callback URLs, disconnects subscribers and retains its
last observations with an explicit diagnostic.

Shutdown also closes admission to the shared HTTP/MCP call workers before
cleanup. Already accepted calls remain tracked through client disconnects,
dropped responses and panics, and share a 60-second deadline with announcement
recovery, measured from admission closing. Listeners and the live model remain
available while this work drains. The daemon
keeps its discovery file until that drain ends, so automatic CLI calls receive
the stopping daemon's refusal instead of falling back to direct speaker writes.
Work still pending at the deadline makes shutdown fail visibly; an uncertain
command is never replayed. This is the request/recovery drain budget, not a
new bound on every preceding scheduler or network cleanup step.

### 12.15 Room aliases and smart targets

[`b-room-aliases`, `d-house-verbs`] `aliases.toml` (`kitchen` → "Kitchen",
`downstairs` → Kitchen + Living Room), "did you mean" suggestions on near misses (a unique prefix of three or more letters names its room; anything else
only suggests, so a typo never acts on a room), reserved
`all`/`everywhere` per household, and a per-client default room.

Source playback also accepts these room sets through CLI, HTTP and MCP.
Explicit source links, Sonos favorites and saved playlists produce one command
per distinct existing coordinator, without regrouping or promising synchronized
starts. Every household resolves its own native catalog and Spotify renderer
before playback changes; artist/show requests capture all destinations before
one shared catalog lookup and revalidate them afterward. The existing set
executor applies per-group caps, reports partial speaker failures and retains
one action/undo boundary. Queue source additions also accept room sets, retaining
every destination before source reads and through the existing insertion
engines. Single-group responses keep their shape; multi-group receipts report
each confirmed range and failure, completion, logging and verified undo
availability. Definite refusals can leave confirmed additions undoable together;
any uncertain insertion leaves a whole-action barrier. CLI prints the complete
receipt and exits nonzero on incomplete batches. Ordered track playback also
uses the set executor, with the same sequence in each group and per-group
replacement proof. Ordered queue additions use the same retained-target
insertion path, preserving next/append behavior and per-group receipts. Both
browser baskets use the reviewed source endpoint for all three ordered-track
modes, binding the exact selection to the resolver's whole-audience revision.
Search picks keep their single-group contract. Native line-in playback accepts
room sets within its exact input's household, with all destinations prepared
before changes, one result per group and one action/undo boundary. A target
spanning S1 and S2 is rejected before writes.
See [Multi-room playback](docs/MULTI_ROOM_PLAYBACK.md)
for the interface, restoration limits and validation status.

Both browser source players expose those same room sets. They resolve actual
player identities, show every affected group and its current source/queue,
review native titles against each household's own catalog, then recheck before
one daemon mutation. Queue receipts account for every reviewed coordinator and
retain partial failures and undo limitations. Existing browser command lanes
cover the entire selection; no browser loop sends separate playback writes.

Saved aliases and global/per-client defaults are now editable on the selected
daemon through the phone remote, dashboard, CLI, HTTP and MCP. `rooms configuration` / `GET
/rooms/configuration` / `room_configuration` return the complete authored
configuration and exact revision, including offline targets. A single typed
change uses that revision under a shared file lock, preserves unrelated entries
and comments, and updates subsequent target resolution without speaker I/O.
Writes require both house-config permission and owner/administrator authority.
CLI alias/default commands reach the selected daemon and never replay failed
remote edits locally; direct mode remains available offline. Both browser
surfaces provide the same create/edit/remove alias and set/clear default form,
retain offline targets and exact client keys, and review each change against
its original revision. Lost acknowledgements retain the draft and require an
explicit configuration observation before another submission. See
[Room configuration](docs/ROOM_CONFIGURATION.md).

### Milestone placement

- **M2:** 12.3 reads and now-playing state, 12.4 sim and e2e harness, 12.6
  favorites (first real playback), 12.15, and the doctor engine with LAN checks.
- **M3:** doctor render checks and `fsonos setup`.
- **M4:** 12.1 and 12.9.
- **M5:** 12.3 surfaces, 12.5, 12.7, 12.8, 12.13.
- **M6:** 12.10, 12.11, 12.12, 12.14.

### Considered and dropped

- An MQTT / Home Assistant bridge: Home Assistant already integrates Sonos.
- Driving the players' own AlarmClock service: it can't start the DJ or a
  scene, and S1 and S2 differ.
- An always-on record-and-scrub mode in the daemon for generating fixtures:
  fixtures come from deliberate requests reviewed by hand (§8), and a recorder
  running in the background is too likely to commit site data.
- Natural-language parsing in the daemon: agents do this better. The daemon
  takes structured arguments.
