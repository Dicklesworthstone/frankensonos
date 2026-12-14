use super::*;
use std::io::{Read as _, Write as _};
use std::net::TcpStream;
use std::time::Instant;

fn fixture(dir: &Path, number: u32) -> (Session, Arc<AtomicBool>, String) {
    let id = format!("{number:032x}");
    let cancel = Arc::new(AtomicBool::new(false));
    let session = Session::start(
        dir,
        id.clone(),
        format!("{:032x}", number + 100),
        format!("Room {number}"),
        Arc::clone(&cancel),
    )
    .unwrap();
    (session, cancel, id)
}

fn raw_request(record: &Record, bytes: &[u8]) -> Vec<u8> {
    let mut peer = TcpStream::connect(record.endpoint).unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    peer.set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let _ = peer.write_all(bytes);
    let _ = peer.shutdown(std::net::Shutdown::Write);
    let mut response = Vec::new();
    let _ = peer.read_to_end(&mut response);
    response
}

#[test]
fn startup_stop_is_an_acknowledgement_not_a_restoration_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let (mut session, cancel, id) = fixture(dir.path(), 1);
    assert_eq!(status(dir.path(), &id).unwrap().phase, Phase::Preparing);

    let requested = stop(dir.path(), &id).unwrap();
    assert_eq!(requested.phase, Phase::Stopping);
    assert!(requested.stop_requested);
    assert!(requested.outcome.is_none());
    assert!(cancel.load(Ordering::Acquire));

    session.streaming().unwrap();
    assert_eq!(status(dir.path(), &id).unwrap().phase, Phase::Stopping);
    assert_eq!(stop(dir.path(), &id).unwrap(), requested);
    let complete = session.finish(Outcome::default()).unwrap();
    assert_eq!(complete.phase, Phase::Completed);
    assert!(!complete.outcome.as_ref().unwrap().playback_attempted);
    assert_eq!(stop(dir.path(), &id).unwrap(), complete);
}

#[test]
fn active_stop_isolated_by_exact_session_and_external_signal_is_observable() {
    let dir = tempfile::tempdir().unwrap();
    let (a, cancelled_a, id_a) = fixture(dir.path(), 1);
    let (b, cancelled_b, id_b) = fixture(dir.path(), 2);
    a.streaming().unwrap();
    b.streaming().unwrap();
    stop(dir.path(), &id_a).unwrap();
    assert!(cancelled_a.load(Ordering::Acquire));
    assert!(!cancelled_b.load(Ordering::Acquire));
    assert_eq!(status(dir.path(), &id_b).unwrap().phase, Phase::Streaming);

    cancelled_b.store(true, Ordering::Release);
    let observed = status(dir.path(), &id_b).unwrap();
    assert!(observed.stop_requested);
    assert_eq!(observed.phase, Phase::Stopping);
    assert!(observed.outcome.is_none());
}

#[test]
fn concurrent_stop_requests_share_one_cooperative_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let (session, cancel, id) = fixture(dir.path(), 1);
    session.streaming().unwrap();
    let workers: Vec<_> = (0..4)
        .map(|_| {
            let dir = dir.path().to_owned();
            let id = id.clone();
            thread::spawn(move || stop(&dir, &id).unwrap())
        })
        .collect();
    for worker in workers {
        let receipt = worker.join().unwrap();
        assert_eq!(receipt.phase, Phase::Stopping);
        assert!(receipt.outcome.is_none());
    }
    assert!(cancel.load(Ordering::Acquire));
}

#[test]
fn completed_receipt_survives_process_control_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let (mut session, _, id) = fixture(dir.path(), 1);
    session.streaming().unwrap();
    session.stopping().unwrap();
    let outcome = Outcome {
        playback_attempted: true,
        playback_restored: Some(true),
        restoration_detail: Some("restored the prior source and position".into()),
        errors: Vec::new(),
    };
    let receipt = session.finish(outcome.clone()).unwrap();
    assert_eq!(receipt.phase, Phase::Completed);
    assert_eq!(receipt.outcome, Some(outcome));
    drop(session);
    assert_eq!(status(dir.path(), &id).unwrap(), receipt);
    assert_eq!(stop(dir.path(), &id).unwrap(), receipt);
    assert_eq!(list(dir.path()).unwrap(), vec![receipt]);
}

#[test]
fn preserved_manual_playback_is_distinct_from_cleanup_failure() {
    let dir = tempfile::tempdir().unwrap();
    let (mut session, _, id) = fixture(dir.path(), 1);
    let preserved = Outcome {
        playback_attempted: true,
        playback_restored: Some(false),
        restoration_detail: Some("newer playback was left alone".into()),
        errors: Vec::new(),
    };
    session.finish(preserved.clone()).unwrap();
    let receipt = status(dir.path(), &id).unwrap();
    assert_eq!(receipt.phase, Phase::Completed);
    assert_eq!(receipt.outcome, Some(preserved));

    let (mut failed, _, failed_id) = fixture(dir.path(), 2);
    let failure = Outcome {
        playback_attempted: true,
        playback_restored: None,
        restoration_detail: Some("speaker could not be reached".into()),
        errors: vec![
            "restoration was not confirmed".into(),
            "encoder failed".into(),
        ],
    };
    failed.finish(failure.clone()).unwrap();
    let receipt = status(dir.path(), &failed_id).unwrap();
    assert_eq!(receipt.phase, Phase::Failed);
    assert_eq!(receipt.outcome, Some(failure));
}

#[test]
fn unplanned_drop_keeps_dispatch_and_restoration_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let (session, _, id) = fixture(dir.path(), 1);
    session.streaming().unwrap();
    drop(session);
    let observed = status(dir.path(), &id).unwrap();
    assert_eq!(observed.phase, Phase::Unavailable);
    assert!(observed.outcome.is_none());
    assert!(stop(dir.path(), &id).is_err());
    let (_, retained) = storage::read(dir.path(), &id).unwrap();
    assert_eq!(retained.status.phase, Phase::Streaming);
    assert!(retained.status.outcome.is_none());
}

#[test]
fn wrong_credentials_malformed_requests_and_http_cannot_cancel_capture() {
    let dir = tempfile::tempdir().unwrap();
    let (_session, cancel, id) = fixture(dir.path(), 1);
    let (_, record) = storage::read(dir.path(), &id).unwrap();
    for (supplied_id, supplied_token) in [
        (id.clone(), "f".repeat(32)),
        ("e".repeat(32), record.token.clone()),
    ] {
        let mut request = serde_json::to_vec(&serde_json::json!({
            "version": VERSION, "id": supplied_id, "token": supplied_token, "action": "stop",
        }))
        .unwrap();
        request.push(b'\n');
        assert!(raw_request(&record, &request).is_empty());
    }
    for request in [
        b"POST /stop HTTP/1.1\r\nHost: localhost\r\n\r\n".as_slice(),
        b"{}\n".as_slice(),
        b"not-json\n".as_slice(),
    ] {
        assert!(raw_request(&record, request).is_empty());
    }
    assert!(!cancel.load(Ordering::Acquire));
    assert_eq!(status(dir.path(), &id).unwrap().phase, Phase::Preparing);
}

#[test]
fn stale_descriptor_cannot_cancel_the_new_owner_of_an_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    let (_first, first_cancel, first_id) = fixture(dir.path(), 1);
    let (second, second_cancel, second_id) = fixture(dir.path(), 2);
    second.streaming().unwrap();
    let (path, mut stale) = storage::read(dir.path(), &first_id).unwrap();
    let (_, current) = storage::read(dir.path(), &second_id).unwrap();
    stale.endpoint = current.endpoint;
    std::fs::write(path, serde_json::to_vec(&stale).unwrap()).unwrap();

    assert_eq!(
        status(dir.path(), &first_id).unwrap().phase,
        Phase::Unavailable
    );
    assert!(stop(dir.path(), &first_id).is_err());
    assert!(!first_cancel.load(Ordering::Acquire));
    assert!(!second_cancel.load(Ordering::Acquire));
    assert_eq!(
        status(dir.path(), &second_id).unwrap().phase,
        Phase::Streaming
    );
}

#[test]
fn public_receipts_never_include_control_credentials_or_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    let (_session, _, id) = fixture(dir.path(), 1);
    let (_, record) = storage::read(dir.path(), &id).unwrap();
    let json = serde_json::to_string(&status(dir.path(), &id).unwrap()).unwrap();
    assert!(!json.contains(&record.token));
    assert!(!json.contains(&record.endpoint.to_string()));
    assert!(!json.contains("\"token\""));
    assert!(!json.contains("\"endpoint\""));
}

#[test]
fn existing_session_ids_and_path_traversal_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (_session, cancel, id) = fixture(dir.path(), 1);
    let error = Session::start(
        dir.path(),
        id.clone(),
        "d".repeat(32),
        "Another room".into(),
        cancel,
    )
    .err()
    .unwrap();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(status(dir.path(), &id).unwrap().room, "Room 1");
    for id in [
        "../elsewhere",
        "",
        "1",
        "F1234567890123456789012345678901ab",
    ] {
        assert!(status(dir.path(), id).is_err());
        assert!(stop(dir.path(), id).is_err());
    }
}

#[test]
fn missing_directory_is_an_empty_list_and_long_error_receipts_are_bounded() {
    let dir = tempfile::tempdir().unwrap();
    assert!(list(dir.path()).unwrap().is_empty());
    let (mut session, _, id) = fixture(dir.path(), 1);
    let outcome = Outcome {
        restoration_detail: Some("\0".repeat(8_000)),
        errors: vec!["\0".repeat(4_000); 20],
        ..Outcome::default()
    };
    let receipt = session.finish(outcome).unwrap();
    assert_eq!(receipt.phase, Phase::Failed);
    assert_eq!(receipt.outcome.as_ref().unwrap().errors.len(), 16);
    assert_eq!(status(dir.path(), &id).unwrap(), receipt);
}

#[test]
fn oversized_control_request_does_not_block_later_status() {
    let dir = tempfile::tempdir().unwrap();
    let (_session, cancel, id) = fixture(dir.path(), 1);
    let (_, record) = storage::read(dir.path(), &id).unwrap();
    assert!(raw_request(&record, &vec![b'x'; 129 * 1_024]).is_empty());
    assert!(!cancel.load(Ordering::Acquire));
    assert_eq!(status(dir.path(), &id).unwrap().phase, Phase::Preparing);
}

#[test]
fn unfinished_client_cannot_hold_the_session_open_during_drop() {
    let dir = tempfile::tempdir().unwrap();
    let (session, _, id) = fixture(dir.path(), 1);
    let (_, record) = storage::read(dir.path(), &id).unwrap();
    let mut peer = TcpStream::connect(record.endpoint).unwrap();
    peer.write_all(b"{").unwrap();
    thread::sleep(POLL * 2);
    let start = Instant::now();
    drop(session);
    assert!(start.elapsed() < Duration::from_secs(1));
    assert_eq!(status(dir.path(), &id).unwrap().phase, Phase::Unavailable);
}

#[cfg(unix)]
#[test]
fn session_files_are_private_and_symlink_or_public_records_are_rejected() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    let dir = tempfile::tempdir().unwrap();
    let (session, _, id) = fixture(dir.path(), 1);
    let (path, _) = storage::read(dir.path(), &id).unwrap();
    assert_eq!(
        std::fs::metadata(dir.path().join("streams"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    drop(session);

    let retained = path.with_extension("retained");
    std::fs::rename(&path, &retained).unwrap();
    symlink(&retained, &path).unwrap();
    assert_eq!(
        status(dir.path(), &id).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert!(stop(dir.path(), &id).is_err());

    let (other, _, other_id) = fixture(dir.path(), 2);
    let (other_path, _) = storage::read(dir.path(), &other_id).unwrap();
    std::fs::set_permissions(&other_path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        status(dir.path(), &other_id).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    drop(other);
}

#[cfg(unix)]
#[test]
fn session_directory_must_be_private_and_cannot_be_a_symlink() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    let dir = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    symlink(target.path(), dir.path().join("streams")).unwrap();
    assert!(list(dir.path()).is_err());
    assert!(
        Session::start(
            dir.path(),
            "a".repeat(32),
            "b".repeat(32),
            "Room".into(),
            Arc::default()
        )
        .is_err()
    );
    assert!(std::fs::read_dir(target.path()).unwrap().next().is_none());

    let exposed = tempfile::tempdir().unwrap();
    let path = exposed.path().join("streams");
    std::fs::create_dir(&path).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(list(exposed.path()).is_err());
}

#[test]
fn oversized_or_redirected_records_are_rejected_before_network_access() {
    let dir = tempfile::tempdir().unwrap();
    let (session, _, id) = fixture(dir.path(), 1);
    let (path, mut record) = storage::read(dir.path(), &id).unwrap();
    record.endpoint = "192.0.2.1:1234".parse().unwrap();
    std::fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    assert!(status(dir.path(), &id).is_err());
    assert!(stop(dir.path(), &id).is_err());
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_len(129 * 1_024)
        .unwrap();
    assert!(status(dir.path(), &id).is_err());
    drop(session);
}
