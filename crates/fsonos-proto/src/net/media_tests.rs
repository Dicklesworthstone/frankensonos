//! Exercise the actual media listener, including framing on a reused socket.

use super::*;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const WAIT: Duration = Duration::from_secs(5);
const CLIP: &[u8] = b"RIFF\x00\xff\x80\x01WAVE0123456789";

struct Media {
    path: PathBuf,
    file: File,
}

impl Media {
    fn new(contents: &[u8]) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "fsonos-media-{}-{stamp}-{}.wav",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        file.write_all(contents).unwrap();
        Self { path, file }
    }

    fn sink(&self) -> EventSink {
        let path = self.path.clone();
        let files: MediaFiles = Arc::new(move |name| (name == "clip.wav").then(|| path.clone()));
        EventSink::start_serving("127.0.0.1:0".parse().unwrap(), Some(files)).unwrap()
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[derive(Debug)]
struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Answer {
    fn header(&self, name: &str) -> Option<&str> {
        let mut values = self
            .headers
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case(name));
        let value = values.next().map(|(_, value)| value.as_str());
        assert!(values.next().is_none(), "duplicate response header {name}");
        value
    }
}

fn connection(sink: &EventSink) -> BufReader<TcpStream> {
    let stream = TcpStream::connect_timeout(&sink.local_addr(), WAIT).unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    stream.set_write_timeout(Some(WAIT)).unwrap();
    BufReader::new(stream)
}

fn exchange(
    stream: &mut BufReader<TcpStream>,
    sink: &EventSink,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
) -> Answer {
    write!(
        stream.get_mut(),
        "{method} {path} HTTP/1.1\r\nHost: {}\r\n",
        sink.local_addr()
    )
    .unwrap();
    for (name, value) in headers {
        write!(stream.get_mut(), "{name}: {value}\r\n").unwrap();
    }
    stream.get_mut().write_all(b"\r\n").unwrap();
    let mut status = String::new();
    stream.read_line(&mut status).unwrap();
    assert!(status.starts_with("HTTP/1.1 "), "{status:?}");
    let status = status.split_whitespace().nth(1).unwrap().parse().unwrap();
    let mut response = Answer {
        status,
        headers: Vec::new(),
        body: Vec::new(),
    };
    loop {
        let mut line = String::new();
        stream.read_line(&mut line).unwrap();
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.split_once(':').expect("response header");
        response
            .headers
            .push((name.to_string(), value.trim().to_string()));
    }
    assert!(response.header("Transfer-Encoding").is_none());
    if method != "HEAD" {
        let count: usize = response.header("Content-Length").unwrap().parse().unwrap();
        assert!(count <= 1024, "a partial read returned a whole large file");
        response.body.resize(count, 0);
        stream.read_exact(&mut response.body).unwrap();
    }
    response
}

fn request(sink: &EventSink, method: &str, path: &str, headers: &[(&str, &str)]) -> Answer {
    exchange(&mut connection(sink), sink, method, path, headers)
}

#[test]
fn media_head_reports_get_length_without_leaking_body_into_next_response() {
    let media = Media::new(CLIP);
    let sink = media.sink();
    let mut stream = connection(&sink);
    let head = exchange(&mut stream, &sink, "HEAD", "/media/clip.wav", &[]);
    assert_eq!(head.status, 200);
    assert_eq!(head.header("Content-Type"), Some("audio/wav"));
    assert_eq!(
        head.header("Content-Length"),
        Some(CLIP.len().to_string().as_str())
    );
    assert_eq!(head.header("Accept-Ranges"), Some("bytes"));
    assert!(head.body.is_empty());
    assert!(head.header("Content-Range").is_none());

    // HEAD ignores Range, including one that would fail on GET. A second
    // response on this connection proves no audio bytes followed its headers.
    let head = exchange(
        &mut stream,
        &sink,
        "HEAD",
        "/media/clip.wav",
        &[("Range", "bytes=999-")],
    );
    assert_eq!(head.status, 200);
    assert_eq!(
        head.header("Content-Length"),
        Some(CLIP.len().to_string().as_str())
    );
    assert!(head.header("Content-Range").is_none());
    let get = exchange(&mut stream, &sink, "GET", "/media/clip.wav?download=1", &[]);
    assert_eq!(get.status, 200);
    assert_eq!(get.body, CLIP);
}

#[test]
fn media_ranges_deliver_exact_binary_closed_open_and_suffix_slices() {
    let media = Media::new(CLIP);
    let sink = media.sink();
    for (range, expected) in [
        ("bytes=0-0", 0..1),
        ("bytes=4-7", 4..8),
        ("bytes=8-", 8..CLIP.len()),
        ("bytes=-4", CLIP.len() - 4..CLIP.len()),
        ("BYTES= 1-3 ", 1..4),
        ("bytes=1-999", 1..CLIP.len()),
        ("bytes=-999", 0..CLIP.len()),
        ("bytes=1-9999999999999999999999999999999", 1..CLIP.len()),
        ("bytes=-9999999999999999999999999999999", 0..CLIP.len()),
    ] {
        let answer = request(&sink, "GET", "/media/clip.wav", &[("rAnGe", range)]);
        assert_eq!(answer.status, 206, "{range}: {answer:?}");
        assert_eq!(answer.body, &CLIP[expected.clone()], "{range}");
        let content_range = format!(
            "bytes {}-{}/{}",
            expected.start,
            expected.end - 1,
            CLIP.len()
        );
        assert_eq!(answer.header("Content-Range"), Some(content_range.as_str()));
        assert_eq!(
            answer.header("Content-Length"),
            Some(expected.len().to_string().as_str())
        );
        assert_eq!(answer.header("Accept-Ranges"), Some("bytes"));
        assert_eq!(answer.header("Content-Type"), Some("audio/wav"));
    }
}

#[test]
fn invalid_or_unsatisfiable_byte_ranges_report_the_complete_length() {
    let media = Media::new(CLIP);
    let sink = media.sink();
    for range in [
        "bytes=999-",
        "bytes=9999999999999999999999999999999-",
        "bytes=7-4",
        "bytes=-0",
        "bytes=",
        "bytes=-",
        "bytes=a-3",
        "bytes=1-+3",
        "bytes=1--3",
        "bytes=1-3-4",
    ] {
        let answer = request(&sink, "GET", "/media/clip.wav", &[("Range", range)]);
        assert_eq!(answer.status, 416, "{range}: {answer:?}");
        assert!(answer.body.is_empty());
        let expected = format!("bytes */{}", CLIP.len());
        assert_eq!(answer.header("Content-Range"), Some(expected.as_str()));
    }
}

#[test]
fn unsupported_ranges_and_unverified_if_range_fall_back_to_complete_media() {
    let media = Media::new(CLIP);
    let sink = media.sink();
    for headers in [
        vec![("Range", "frames=0-1")],
        vec![("Range", "bytes=0-1,4-5")],
        vec![("Range", "bytes=0-1"), ("range", "bytes=4-5")],
        vec![("Range", "bytes=0-1"), ("If-Range", "\"old-copy\"")],
        vec![
            ("Range", "bytes=999-"),
            ("If-Range", "Wed, 21 Oct 2015 07:28:00 GMT"),
        ],
    ] {
        let answer = request(&sink, "GET", "/media/clip.wav", &headers);
        assert_eq!(answer.status, 200, "{headers:?}: {answer:?}");
        assert_eq!(answer.body, CLIP);
        assert!(answer.header("Content-Range").is_none());
    }
}

#[test]
fn sparse_media_head_and_tail_ranges_do_not_load_the_full_file() {
    let mut media = Media::new(CLIP);
    // A sparse file is cheap to create and lets the response-size assertion
    // catch accidental full-file reads without large fixture data in the repo.
    let length = 64 * 1024 * 1024_u64 + 19;
    let tail = b"last-four-bytes\x00\xff";
    media.file.set_len(length).unwrap();
    media
        .file
        .seek(SeekFrom::Start(length - tail.len() as u64))
        .unwrap();
    media.file.write_all(tail).unwrap();
    let sink = media.sink();
    let head = request(&sink, "HEAD", "/media/clip.wav", &[]);
    assert_eq!(head.status, 200);
    assert_eq!(
        head.header("Content-Length"),
        Some(length.to_string().as_str())
    );
    let range = format!("bytes={}-", length - tail.len() as u64);
    let answer = request(&sink, "GET", "/media/clip.wav", &[("Range", &range)]);
    assert_eq!(answer.status, 206);
    assert_eq!(answer.body, tail);
    let suffix = format!("bytes=-{}", tail.len());
    assert_eq!(
        request(&sink, "GET", "/media/clip.wav", &[("Range", &suffix)]).body,
        tail
    );
}

#[test]
fn media_registration_and_empty_files_keep_their_existing_boundary() {
    let media = Media::new(&[]);
    let sink = media.sink();
    for method in ["GET", "HEAD"] {
        for path in ["/media/missing.wav", "/media/../clip.wav", "/media/", "/"] {
            assert_eq!(
                request(&sink, method, path, &[("Range", "bytes=0-1")]).status,
                404
            );
        }
        let answer = request(&sink, method, "/media/clip.wav", &[("Range", "bytes=-1")]);
        assert_eq!(answer.status, 200);
        assert_eq!(answer.header("Content-Length"), Some("0"));
        assert!(answer.body.is_empty());
    }
    assert!(sink.recv_timeout(Duration::ZERO).is_none());
}
