# Announcement media delivery

The callback listener serves registered announcement clips at `/media/<name>`. The same endpoint supports ordinary downloads, header-only probes and resumable single-range reads. It never exposes arbitrary filesystem paths: the existing clip registry decides which names are available.

| Request | Response |
| --- | --- |
| `GET` without a range | `200`, complete clip |
| `HEAD` | `200`, complete length and media type, no audio body |
| `Range: bytes=4-7` | `206`, bytes 4 through 7 inclusive |
| `Range: bytes=8-` | `206`, byte 8 through the end |
| `Range: bytes=-4` | `206`, the final four bytes |
| Invalid or unsatisfiable single byte range | `416`, with the complete length in `Content-Range` |
| Unsupported units, multipart ranges or unverified `If-Range` | Complete `200` response |
| Unknown or expired registered clip | `404` |

Successful media responses advertise `Accept-Ranges: bytes`. Partial responses carry their exact `Content-Length` and `Content-Range`. HEAD ignores Range, reports the ordinary GET length and never reads the clip body. An empty file retains its complete empty response.

A partial read opens one file, obtains its length from that handle, seeks to the requested offset and reads only the selected bytes. Large decimal offsets cannot overflow. A shortened or unreadable file cannot become a successful truncated response.

Clip validation, lifetime, announcement ownership and GENA notification handling keep their existing contracts. Range support does not extend a clip's registration or make a retired clip available.

The implementation follows [HTTP Semantics, RFC 9110](https://www.rfc-editor.org/rfc/rfc9110.html), especially HEAD (§9.3.2), If-Range (§13.1.5) and ranges (§14). The socket regressions in `fsonos-proto/src/net/media_tests.rs` exercise reused-connection HEAD framing, binary ranges, unavailable paths and tiny reads from a sparse large file. Their execution status is reported separately from physical Sonos acceptance.
