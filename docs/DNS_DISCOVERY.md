# DNS and mDNS discovery

FrankenSonos discovers speakers through SSDP and mDNS on each available query
link. Its mDNS path uses `franken-dns`, a reusable Rust crate with no dependencies
on the controller, an async runtime, sockets, or the host clock. Sonos UUID,
household and device-description metadata stay in `fsonos-proto`.

## What the controller does

Each query link gets an independent active discovery driver. Repeated announcements refresh
existing records without consuming additional cache slots. The collector passes
packet arrival times and wakes at the browser's next deadline, so TTL expiry and
goodbye handling also work during a quiet discovery window.

When a reply contains only a service pointer, the browser asks for its SRV and
TXT records, then the target's A and AAAA records. The transport sends these
follow-up questions through the same query socket and within the original
survey deadline. Detail questions and retries preserve QU for Sonos S1
compatibility on these ephemeral sockets. SSDP and mDNS still listen concurrently.
The driver also requests refreshes at 80% of a record's TTL and then at 5%
intervals until an answer renews it or the record expires. Early browse retries
do not move those refresh deadlines.

Record withdrawal includes the record's data in its identity. A goodbye for an
old address cannot remove a newer address on the same hostname. Goodbyes and
cache-flush replacement use the one-second grace from RFC 6762, allowing a
fresh announcement to rescue the record. Shared browse pointers never flush
other service instances, including when a speaker sets that flag incorrectly.

The Sonos adapter selects the most recently received surviving IPv4, SRV and TXT
records for the existing controller contract. The reusable browser retains all
IPv4 and IPv6 addresses, SRV priority
and weight, raw TXT records, and DNS label boundaries. A link's records never
complete or withdraw a service on another link.

## Embed the standalone browser

An external Cargo project can depend on the crate by path:

```toml
[dependencies]
franken-dns = { path = "../frankensonos/crates/franken-dns" }
```

The application supplies one monotonic time domain and an explicit scope for
each interface or network generation:

```rust
use franken_dns::{Discovery, Name};
use std::time::Duration;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut browser = Discovery::new(Name::from_dotted("_http._tcp.local")?);
    let scope = 1;
    let initial = browser.add_scope(scope, Duration::ZERO)?;
    println!("{} initial query packets", initial.queries.len());
    // Send initial.queries on each query's own scope using the application's I/O.

    // For every admitted packet:
    // let update = browser.ingest(scope, &packet, elapsed)?;
    // Consume update.events and transmit update.queries on their original scopes.

    // Wait until browser.next_deadline(), then call browser.poll(elapsed).
    // Retiring an interface calls browser.remove_scope(scope), which
    // emits removals for that scope and leaves other links intact.
    Ok(())
}
```

`Discovery` wraps the existing `Browser` and shares its single record cache.
`services()` and `Event::Added` expose complete PTR + SRV + address observations;
TXT remains optional. `records(scope)` exposes partial discoveries in positive
receipt order. The driver derives missing-record questions from those partial
records, so a PTR-only response can progress to a complete service. Existing
applications using `Browser` directly keep its passive, caller-driven API.
The caller also owns packet provenance, interface admission and transport hop
limits. Dropping the browser leaves no background tasks or open sockets.

The public tests in `crates/franken-dns/tests/browser.rs` and `tests/discovery.rs`
replay packets and time directly, asserting snapshots, event order and query
deadlines. The separate `tests/consumer` crate exercises the public API. They need
no Sonos device, network interface or async executor.

## Bounds and wire representation

The codec accepts at most 65,535 bytes, 256 questions and 4,096 resource records
per message. Labels contain at most 63 bytes; expanded names contain at most
255 wire bytes. A name follows at most 32 compression pointers. Invalid counts,
cycles, truncated fields, RDATA length mismatches and trailing bytes are errors.
An invalid datagram cannot publish a partial cache update.

The existing browser limits apply to the active driver: defaults of 4,096
retained records and 64 scopes, with separate 4 MiB limits for retained wire
payload and resolved snapshots. `BrowserLimits` supplies lower limits; scopes
can be raised to the hard maximum of 256. These charges are not a measurement
of total process memory. A packet exceeding a limit is rejected atomically,
without changing the cache or accepted time. Ordinary duplicate refreshes and
exact goodbyes add no records. The hosted transport continues to poll expiration
and query deadlines even after a packet is rejected.

DNS names and TXT strings retain their original bytes. Name equality, ordering
and hashing apply ASCII case folding on whole labels. `Name::from_labels`
represents literal dots and arbitrary bytes inside a label; `from_dotted` is a
convenience for ordinary dotted names. `Display` escapes ambiguous bytes, while
`to_dotted` returns `None` when a plain string would lose meaning.

The codec provides typed A, AAAA, NS, CNAME, DNAME, SOA, PTR, MX, TXT and SRV
records and preserves the four message sections, flags and classes. Encoding
uses deterministic uncompressed names. Unsupported RDATA stays opaque; the
encoder refuses known legacy or mDNS compressed-name types that it cannot safely
relocate. See `franken_dns::dns` for that boundary.

## Verification

Use the repository's pinned toolchain:

```sh
cargo test -p franken-dns
cargo clippy -p franken-dns --all-targets -- -D warnings
cargo test -p fsonos-proto mdns -- --test-threads=1
```

The protocol tests include the existing S1/S2 golden packets, duplicate bursts
beyond the old collection limit, quiet-window expiry, old-address withdrawal,
link/class isolation, and a localhost responder that supplies SRV, TXT and A
records only after the controller asks for them.

Protocol references: [RFC 1035](https://www.rfc-editor.org/rfc/rfc1035),
[RFC 3597](https://www.rfc-editor.org/rfc/rfc3597),
[RFC 6762](https://www.rfc-editor.org/rfc/rfc6762), and
[RFC 6763](https://www.rfc-editor.org/rfc/rfc6763).
