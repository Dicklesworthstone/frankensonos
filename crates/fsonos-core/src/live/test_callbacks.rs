//! Real callback traffic for bounded-intake regressions.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(5);

/// Valid callback envelopes for an unknown subscription occupy intake but
/// cannot alter the playback baseline. A real seek waits behind this burst.
pub(super) fn queue_unrouted_event(address: SocketAddr, sequence: u32) {
    let body = "<e:propertyset xmlns:e=\"urn:schemas-upnp-org:event-1-0\">\
                <e:property><Unused>ignored</Unused></e:property></e:propertyset>";
    let mut stream = TcpStream::connect_timeout(&address, WAIT).unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    stream.set_write_timeout(Some(WAIT)).unwrap();
    write!(
        stream,
        "NOTIFY /AVTransport HTTP/1.1\r\nHost: {address}\r\n\
         NT: upnp:event\r\nNTS: upnp:propchange\r\n\
         SID: uuid:discarded-for-backlog-test\r\nSEQ: {sequence}\r\n\
         Content-Type: text/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len(),
    )
    .unwrap();
    let mut status = String::new();
    BufReader::new(stream).read_line(&mut status).unwrap();
    assert!(
        status.contains(" 200 "),
        "callback refused test event: {status}"
    );
}
