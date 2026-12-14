# franken-dns

A DNS wire codec and a caller-driven mDNS service browser. The crate has no
dependencies, sockets, background tasks, or ambient clock. Applications supply
packets, link identities, and elapsed time; Sonos-specific interpretation lives
in `fsonos-proto`.

## Driving discovery

Create a browser for a service type, send its query using your own transport,
and pass each received datagram to `ingest`. Assign a distinct `scope` to each
network link so equal names on different interfaces cannot be joined.

```rust
use franken_dns::{Browser, BrowserError, Event, Name};
use std::time::Duration;

fn receive(
    browser: &mut Browser,
    scope: u64,
    packet: &[u8],
    elapsed: Duration,
) -> Result<Vec<Event>, BrowserError> {
    browser.ingest(scope, packet, elapsed)
}

fn start() -> Result<(Browser, Vec<u8>), BrowserError> {
    let browser = Browser::new(Name::from_dotted("_example._tcp.local")?);
    let query = browser.query(true)?; // Request a unicast reply.
    Ok((browser, query))
}
```

Time must be nondecreasing across **all calls and scopes of one browser**;
equal timestamps are accepted. Call `advance(elapsed)` when the network is
quiet too. `next_expiry()` reports the earliest useful deadline in the same
time coordinate. Disconnecting a link can call `remove_scope(scope)` to forget
its observations immediately.

## Observations and expiration

- `services()` returns complete PTR + SRV + A/AAAA observations. TXT is optional;
  SRV records targeting the DNS root do not resolve. Every live endpoint and
  address is retained; the caller chooses endpoints using SRV priority and weight.
- `ingest` and `advance` return `Added`, `Changed`, and `Removed` events, ordered
  by scope and instance. A change contains the new complete snapshot; a removal
  contains the last complete snapshot. Event times are the supplied observation
  time, including when an expiry is noticed after its deadline.
- `records(scope)` also exposes incomplete discoveries for adapters that need
  PTR-only identity or partial metadata. Records are ordered by positive receipt,
  oldest first, so an adapter can select the most recently announced value even
  during cache-flush grace. Equal caller timestamps still preserve receipt order.
  This differs from complete snapshots, whose contents and ordering are
  deterministic by value. Returned TTLs are remaining lifetimes rounded up to
  whole seconds at the last accepted time; the cache-flush flag is cleared.
- Duplicate positive records refresh their TTL. An exact TTL-zero goodbye gets
  one second of grace and can be rescued by a positive announcement. Cache flush
  expires absent members of the same name/class/type one second after the last
  packet in an announcement burst, preserving other members in the same packet
  and records received within the preceding second. A later burst packet grants
  a fresh rescue interval, as required by [RFC 6762 section 10.2](https://www.rfc-editor.org/rfc/rfc6762#section-10.2).
  Different links never flush or withdraw each other's records.

Only IN-class PTR, SRV, TXT, A, and AAAA records in successful, untruncated
standard responses enter discovery. Query known answers and unsupported record
types cannot announce services. Such valid packets can still advance expiration.

## Active query driver

`Discovery` adds query scheduling around the same `Browser` cache. Register
each link with `add_scope(scope, elapsed)`, transmit the returned `queries` on
their original scope, and pass admitted packets to `ingest(scope, packet,
elapsed)`. Call `poll(elapsed)` at `next_deadline()` even when no packet arrives.
Both methods return `DiscoveryUpdate`, containing queries and the existing
complete-service events. `records(scope)` still exposes partial observations
in receipt order; `services()` keeps its complete-only contract.

The driver asks for a service's missing SRV and TXT records and then its target's
A and AAAA records. Unanswered questions retry with increasing intervals.
Accepted positive records get exact 80%-of-TTL refresh deadlines, followed by
5%-of-TTL intervals; an early browse retry does not move that deadline. Questions
use QU initially and QM on retries. A transport with a compatibility requirement,
such as Sonos S1 on an ephemeral socket, can retain QU in every returned query.

`remove_scope(scope)` retires both the cache observations and pending questions,
including a link that never received an answer. Registration and cache usage
respect `BrowserLimits`. Rejected packets leave the accepted cache/time intact;
keep calling `poll` to service deadlines after a rejection. Shared browse PTRs
for the configured service ignore an incorrectly set cache-flush flag, so a
second service instance cannot withdraw the first.

See the [hosted discovery guide](../../docs/DNS_DISCOVERY.md) for a standalone
example and the Sonos transport's same-interface, finite-window integration.

## Wire data and limits

`decode` and `encode` retain message flags, section boundaries,
question classes, record classes, SRV priority/weight, and binary TXT strings.
The mDNS unicast-response and cache-flush flags are separate booleans, not bits
inside the public class fields. Typed RDATA supports A, AAAA, NS, CNAME, DNAME,
PTR, MX, SRV, SOA, and TXT; unknown types
retain their opaque bytes. Encoding is deterministic and uncompressed.

OPT, TKEY, TSIG, and SIG retain all 16 CLASS bits and do not carry an mDNS
cache-flush flag. Encoding rejects an explicit cache-flush request on those
pseudo-records. Opaque SIG data still cannot be safely relocated by the encoder.

`Name` preserves label boundaries and arbitrary bytes, with ASCII-only DNS case
folding for equality. Its display/parser pair uses reversible escapes.
`Name::from_dotted` accepts ordinary dotted UTF-8 names; `to_dotted` returns
`None` when a name needs escapes. Keep the original name for cache identity.

Wire entry points return `Error`; browser operations return `BrowserError`,
which distinguishes wire failures from cache limits and backward caller time.

The codec bounds message size, counts, expanded names, labels, and compression
pointer traversal. Browser defaults allow 64 scopes, 4,096 retained records, and
4 MiB of retained wire payload, with a separate 4 MiB budget for resolved
snapshots. `BrowserLimits` can lower these limits; scope count can be raised to
the hard maximum of 256. Malformed packets, backward time, overflow, and limit
failures leave the cache, published snapshots, and accepted time unchanged.

The independent crate in `tests/consumer` demonstrates use outside the Sonos
workspace without pulling in a runtime or storage dependency.

From the repository root:

```sh
cargo test --locked -p franken-dns
cargo clippy --locked -p franken-dns --all-targets -- -D warnings
cargo test --locked --manifest-path crates/franken-dns/tests/consumer/Cargo.toml
```

## Sonos transport integration

Each Sonos query socket owns its active discovery driver. A receive failure
withdraws that socket's mDNS sightings; a normal timeout retains observations
still live at the common survey completion time. Other query sockets continue
independently. The transport pins multicast egress but does not inspect ingress
interface metadata, so query-socket scopes rely on the caller's transport
admission rather than kernel-verified receiving-interface identity.

The Sonos compatibility record model uses reversible escaped DNS names for
matching, duplicate suppression and goodbye handling. Readable UTF-8 instance
labels are projected separately; literal dots, backslashes and binary labels
cannot silently collapse distinct record identities.
