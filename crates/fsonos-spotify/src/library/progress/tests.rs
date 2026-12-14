//! Durable intake uses the existing validated projection, not raw API JSON.

use super::*;
use serde_json::{Value, json};

const OWNER: &str = "test-owner";
const NOW: i64 = 1_000_000;

fn bytes(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).unwrap()
}

fn track(position: u32) -> Value {
    json!({
        "uri": format!("spotify:track:Progress{position}"),
        "name": format!("Song {position}"),
        "artists": [{ "id": "ProgressArtist", "name": "Test Artist" }],
        "album": {
            "name": "Test Album", "uri": "spotify:album:ProgressAlbum",
            "artists": [{ "name": "Test Album Artist" }], "release_date": "1982"
        },
        "duration_ms": 180_000, "disc_number": 1, "track_number": position + 1,
        "is_playable": true, "explicit": position == 1
    })
}

fn liked(position: u32, total: u32) -> Value {
    json!({
        "items": [{ "added_at": "2025-01-15T20:31:02Z", "track": track(position) }],
        "offset": position, "total": total, "next": null
    })
}

fn empty() -> Value {
    json!({ "items": [], "offset": 0, "total": 0, "next": null })
}

fn restricted_album(id: &str, position: u32, total: u32) -> Value {
    json!({
        "items": [{ "album": {
            "id": id, "uri": format!("spotify:album:{id}"),
            "name": "Unavailable album", "total_tracks": 2,
            "restrictions": { "reason": "market" }
        }}], "offset": position, "total": total, "next": null
    })
}

fn fresh() -> LibraryProgress {
    let mut progress = LibraryProgress::new(OWNER, &Endpoints::default(), NOW);
    progress.nonce = "test-progress-nonce".into();
    progress
}

fn prefix() -> LibraryProgress {
    let mut progress = fresh();
    progress.ingest(&bytes(&empty())).unwrap();
    progress.ingest(&bytes(&liked(0, 3))).unwrap();
    progress
}

fn restored(progress: &LibraryProgress) -> LibraryProgress {
    LibraryProgress::restore(
        &progress.encode().unwrap(),
        OWNER,
        &Endpoints::default(),
        NOW + 1,
    )
    .unwrap()
}

#[test]
fn a_checkpoint_resumes_the_next_offset_with_complete_track_metadata() {
    let before = prefix();
    let mut resumed = restored(&before);
    resumed.claim().unwrap();
    assert_eq!(resumed.pages(), 2);
    assert_eq!(resumed.tracks(), 1);
    assert_eq!(resumed.read.items, before.read.items);
    let next = Endpoints::default().saved_tracks(1);
    assert_eq!(resumed.next_url(), Some(next.as_str()));
    assert!(resumed.verification_required);
    resumed.ingest(&bytes(&liked(1, 3))).unwrap();
    let again = restored(&resumed);
    let item = &again.read.items[1];
    assert_eq!(item.artist_id.as_deref(), Some("ProgressArtist"));
    assert_eq!(
        item.album_uri.as_deref(),
        Some("spotify:album:ProgressAlbum")
    );
    assert_eq!((item.disc_number, item.track_number), (Some(1), Some(2)));
    assert_eq!(item.added_at, Some(1_736_973_062));
    assert_eq!(item.release_year, Some(1982));
    assert!(item.explicit);
    assert_eq!(item.origin, Origin::LikedTrack);
}

#[test]
fn proof_ignores_unused_fields_and_query_spelling_but_not_music_metadata() {
    let progress = prefix();
    let mut equivalent = liked(0, 3);
    equivalent["items"][0]["track"]["popularity"] = json!(42);
    equivalent["items"][0]["track"]["images"] = json!([{ "url": "ignored" }]);
    equivalent["next"] = json!("https://api.spotify.com/v1/me/tracks?limit=1&%6Fffset=1");
    assert!(progress.matches(1, &bytes(&equivalent)).unwrap());
    // Reformatting or object key order has no bearing on accepted evidence.
    let pretty = serde_json::to_vec_pretty(&equivalent).unwrap();
    assert!(progress.matches(1, &pretty).unwrap());
    for (field, changed) in [
        ("name", json!("Replacement song")),
        ("explicit", json!(true)),
        ("duration_ms", json!(210_000)),
        ("restrictions", json!({ "reason": "market" })),
    ] {
        let mut replacement = equivalent.clone();
        replacement["items"][0]["track"][field] = changed;
        assert!(
            !progress.matches(1, &bytes(&replacement)).unwrap(),
            "{field}"
        );
    }
    let mut restricted_album = equivalent;
    restricted_album["items"][0]["track"]["album"]["restrictions"] = json!({ "reason": "product" });
    assert!(!progress.matches(1, &bytes(&restricted_album)).unwrap());
}

#[test]
fn restricted_saved_pages_keep_raw_coverage_and_reverify_after_restart() {
    let mut progress = fresh();
    progress.ingest(&bytes(&empty())).unwrap();
    let mut restricted = liked(0, 2);
    restricted["items"][0]["track"]["restrictions"] = json!({ "reason": "product" });
    progress.ingest(&bytes(&restricted)).unwrap();
    let mut resumed = restored(&progress);
    resumed.claim().unwrap();
    assert_eq!((resumed.pages(), resumed.tracks()), (2, 0));
    assert!(resumed.matches(1, &bytes(&restricted)).unwrap());
    assert!(!resumed.matches(1, &bytes(&liked(0, 2))).unwrap());
    assert_eq!(
        resumed.next_url(),
        Some(Endpoints::default().saved_tracks(1).as_str())
    );
    resumed.ingest(&bytes(&liked(1, 2))).unwrap();
    assert_eq!(resumed.tracks(), 1);
    assert_eq!(resumed.read.items[0].source_uri, "spotify:track:Progress1");
    assert_eq!(resumed.read.unavailable, ["spotify:track:Progress0"]);
}

#[test]
fn denied_identity_changes_invalidate_a_resumed_page_even_without_playable_rows() {
    let mut progress = fresh();
    progress.ingest(&bytes(&empty())).unwrap();
    let mut denied = liked(0, 2);
    denied["items"][0]["track"]["is_playable"] = json!(false);
    progress.ingest(&bytes(&denied)).unwrap();
    let mut resumed = restored(&progress);
    resumed.claim().unwrap();
    assert!(resumed.matches(1, &bytes(&denied)).unwrap());
    denied["items"][0]["track"]["uri"] = json!("spotify:track:DifferentDeniedTrack");
    assert!(!resumed.matches(1, &bytes(&denied)).unwrap());
    assert_eq!(resumed.read.unavailable, ["spotify:track:Progress0"]);
}

#[test]
fn modified_or_unproved_denials_cannot_be_restored_from_a_checkpoint() {
    let mut progress = fresh();
    progress.ingest(&bytes(&empty())).unwrap();
    let mut denied = liked(0, 2);
    denied["items"][0]["track"]["restrictions"] = json!({"reason": "market"});
    progress.ingest(&bytes(&denied)).unwrap();
    let encoded: Value = serde_json::from_str(&progress.encode().unwrap()).unwrap();
    for changed in ["identity", "unproved", "coverage", "legacy"] {
        let mut malformed = encoded.clone();
        match changed {
            "identity" => malformed["read"]["unavailable"][0] = json!("spotify:track:ForgedDenial"),
            "unproved" => malformed["read"]["unavailable"]
                .as_array_mut()
                .unwrap()
                .push(json!("spotify:track:UnprovedDenial")),
            "coverage" => malformed["proofs"][1]["unavailable_count"] = json!(0),
            "legacy" => malformed["version"] = json!(1),
            _ => unreachable!(),
        }
        assert!(
            LibraryProgress::restore(
                &malformed.to_string(),
                OWNER,
                &Endpoints::default(),
                NOW + 1
            )
            .is_none(),
            "{changed}"
        );
    }
}

#[test]
fn a_bad_liked_page_never_retains_only_its_first_denial() {
    let mut progress = fresh();
    progress.ingest(&bytes(&empty())).unwrap();
    let mut first = track(0);
    first["is_playable"] = json!(false);
    let mut second = track(1);
    second["restrictions"] = json!("not a restriction object");
    let page = json!({"items": [{"track": first}, {"track": second}], "offset": 0, "total": 2});
    assert!(progress.ingest(&bytes(&page)).is_err());
    assert_eq!(progress.pages(), 1);
    assert!(progress.read.unavailable.is_empty());
    assert!(progress.read.items.is_empty());
    assert_eq!(
        progress.next_url(),
        Some(Endpoints::default().saved_tracks(0).as_str())
    );
}

#[test]
fn restricted_albums_keep_saved_page_offsets_and_invalidate_hydration_proofs() {
    let available = json!({
        "items": [{ "album": {
            "id": "RestrictedAlbum", "uri": "spotify:album:RestrictedAlbum",
            "name": "Unavailable album", "total_tracks": 2
        }}], "offset": 0, "total": 2, "next": null
    });
    let mut restricted = available.clone();
    restricted["items"][0]["album"]["restrictions"] = json!({ "reason": "future-reason" });
    let mut progress = fresh();
    progress.ingest(&bytes(&restricted)).unwrap();
    progress.ingest(&bytes(&empty())).unwrap();
    let mut resumed = restored(&progress);
    resumed.claim().unwrap();
    assert_eq!(resumed.tracks(), 0);
    assert_eq!(
        resumed.unavailable_albums(),
        ["spotify:album:RestrictedAlbum"]
    );
    assert_eq!(
        resumed.next_url(),
        Some(Endpoints::default().saved_albums(1).as_str())
    );
    assert!(resumed.matches(0, &bytes(&restricted)).unwrap());
    assert!(!resumed.matches(0, &bytes(&available)).unwrap());
    resumed
        .ingest(&bytes(&json!({
            "items": [{ "album": {
                "id": "AvailableAlbum", "uri": "spotify:album:AvailableAlbum",
                "name": "Available album", "total_tracks": 1,
                "tracks": { "items": [track(1)], "offset": 0, "total": 1, "next": null }
            }}], "offset": 1, "total": 2, "next": null
        })))
        .unwrap();
    assert!(
        resumed.next_url().is_none(),
        "restricted albums create no hydration requests"
    );
    assert_eq!(resumed.tracks(), 1);
    assert_eq!(resumed.read.items[0].source_uri, "spotify:track:Progress1");
    assert_eq!(restored(&resumed).tracks(), 1);

    // An older unrestricted read must also detect an album becoming restricted.
    let mut previous = fresh();
    previous.ingest(&bytes(&available)).unwrap();
    let encoded = previous.encode().unwrap();
    assert!(!encoded.contains("\"restrictions\""));
    let restored_previous = restored(&previous);
    assert!(!restored_previous.matches(0, &bytes(&restricted)).unwrap());
}

#[test]
fn restricted_album_proofs_record_every_page_and_detect_identity_changes() {
    let first = restricted_album("RestrictedAlbum", 0, 2);
    let later = restricted_album("RestrictedAlbum", 1, 2);
    let mut progress = fresh();
    progress.ingest(&bytes(&first)).unwrap();
    progress.ingest(&bytes(&empty())).unwrap();
    progress.ingest(&bytes(&later)).unwrap();
    let mut resumed = restored(&progress);
    resumed.claim().unwrap();
    assert_eq!(resumed.tracks(), 0);
    for (index, original, position) in [(0, first, 0), (2, later, 1)] {
        assert!(resumed.matches(index, &bytes(&original)).unwrap());
        let replacement = restricted_album("DifferentRestrictedAlbum", position, 2);
        assert!(!resumed.matches(index, &bytes(&replacement)).unwrap());
        assert_eq!(
            resumed.proofs[index].unavailable_albums,
            ["spotify:album:RestrictedAlbum"],
            "repeated evidence belongs to each page, not just its first appearance"
        );
    }
    assert_eq!(
        resumed.unavailable_albums(),
        ["spotify:album:RestrictedAlbum"]
    );
}

#[test]
fn malformed_restricted_albums_leave_the_entire_page_pending() {
    let valid = restricted_album("RestrictedAlbum", 0, 1);
    for (field, value) in [
        ("id", json!("MismatchedAlbum")),
        ("id", json!("")),
        ("uri", json!("spotify:track:RestrictedAlbum")),
        ("restrictions", json!({ "reason": false })),
    ] {
        let mut page = valid.clone();
        let mut malformed = page["items"][0].clone();
        malformed["album"][field] = value;
        page["items"].as_array_mut().unwrap().push(malformed);
        page["total"] = json!(2);
        let mut progress = fresh();
        let before = progress.encode().unwrap();
        assert!(progress.ingest(&bytes(&page)).is_err(), "{field}");
        assert_eq!(progress.encode().unwrap(), before);
        assert!(progress.unavailable_albums().is_empty());
        progress.ingest(&bytes(&valid)).unwrap();
        assert_eq!(restored(&progress).unavailable_albums().len(), 1);
    }
}

#[test]
fn restricted_album_denials_cannot_be_changed_or_added_without_page_evidence() {
    let mut progress = fresh();
    progress
        .ingest(&bytes(&restricted_album("RestrictedAlbum", 0, 1)))
        .unwrap();
    let snapshot = serde_json::to_value(&progress).unwrap();
    for mutation in 0..5 {
        let mut changed = snapshot.clone();
        match mutation {
            0 => changed["read"]["unavailable_albums"] = json!([]),
            1 => changed["read"]["unavailable_albums"] = json!(["spotify:album:Invented"]),
            2 => changed["proofs"][0]["unavailable_albums"] = json!([]),
            3 => {
                changed["proofs"][0]["unavailable_albums"] = json!(["spotify:album:Invented"]);
                changed["read"]["unavailable_albums"] = json!(["spotify:album:Invented"]);
            }
            _ => changed["proofs"][0]["album_unavailable"] = json!(true),
        }
        assert!(
            LibraryProgress::restore(&changed.to_string(), OWNER, &Endpoints::default(), NOW)
                .is_none(),
            "mutation {mutation}"
        );
    }
}

#[test]
fn older_checkpoints_reverify_previously_unrecorded_album_restrictions() {
    let page = restricted_album("RestrictedAlbum", 0, 1);
    let mut progress = fresh();
    progress.ingest(&bytes(&page)).unwrap();
    progress.ingest(&bytes(&empty())).unwrap();
    // Recreate the previous projection after verification already accepted
    // the restricted page: no album identity survived its absent tracks.
    progress.version = 2;
    progress.read.unavailable_albums.clear();
    let proof = &mut progress.proofs[0];
    proof.unavailable_albums.clear();
    proof.digest = fingerprint(&Endpoints::default(), 1, Some(1), &[], &[], &[], &[]).unwrap();
    progress.verification_required = true;
    progress.checked = 1;
    let mut resumed = restored(&progress);
    assert_eq!(resumed.version, VERSION);
    assert_eq!(
        resumed.pages(),
        2,
        "migration preserves the retained intake"
    );
    assert_eq!(resumed.next_check(), Some(0));
    resumed.claim().unwrap();
    assert!(!resumed.matches(0, &bytes(&page)).unwrap());
    assert!(resumed.verification_required);
}

#[test]
fn unchanged_roots_do_not_hide_a_same_total_middle_replacement() {
    let mut progress = prefix();
    progress.ingest(&bytes(&liked(1, 3))).unwrap();
    progress.ingest(&bytes(&liked(2, 3))).unwrap();
    progress.claim().unwrap();
    assert!(progress.matches(0, &bytes(&empty())).unwrap());
    assert!(progress.matches(1, &bytes(&liked(0, 3))).unwrap());
    let mut middle = liked(1, 3);
    middle["items"][0]["track"] = track(99);
    assert!(!progress.matches(2, &bytes(&middle)).unwrap());
    assert_eq!(progress.next_check(), Some(0));
    assert!(!progress.finish());
}

#[test]
fn verification_cursor_survives_a_restart_and_ready_proofs_are_rechecked() {
    let mut progress = prefix();
    progress.ingest(&bytes(&liked(1, 3))).unwrap();
    progress.ingest(&bytes(&liked(2, 3))).unwrap();
    assert!(progress.finish(), "one uninterrupted read needs no replay");
    let mut resumed = restored(&progress);
    let previous_nonce = resumed.nonce.clone();
    resumed.claim().unwrap();
    assert_ne!(resumed.nonce, previous_nonce);
    assert_eq!(resumed.next_check(), Some(0));
    assert!(!resumed.finish());
    resumed.checked();
    let mut later = restored(&resumed);
    later.claim().unwrap();
    assert_eq!(
        later.next_check(),
        Some(1),
        "verification makes durable progress"
    );
    for index in 1..4 {
        assert_eq!(later.next_check(), Some(index));
        later.checked();
    }
    assert!(later.finish());
    assert!(restored(&later).ready);
    later.claim().unwrap();
    assert_eq!(
        later.next_check(),
        Some(0),
        "unpublished completed reads age too"
    );
}

#[test]
fn owner_endpoint_version_and_age_are_part_of_checkpoint_identity() {
    let encoded = prefix().encode().unwrap();
    let endpoints = Endpoints::default();
    assert!(LibraryProgress::restore(&encoded, "other-owner", &endpoints, NOW).is_none());
    let other = Endpoints {
        api: "https://example.invalid/v1".into(),
        ..endpoints.clone()
    };
    assert!(LibraryProgress::restore(&encoded, OWNER, &other, NOW).is_none());
    assert!(LibraryProgress::restore(&encoded, OWNER, &endpoints, NOW + MAX_AGE_SECS).is_none());
    assert!(LibraryProgress::restore(&encoded, OWNER, &endpoints, NOW - 301).is_none());
    let mut value: Value = serde_json::from_str(&encoded).unwrap();
    value["version"] = json!(VERSION + 1);
    assert!(LibraryProgress::restore(&value.to_string(), OWNER, &endpoints, NOW).is_none());
}

#[test]
fn corrupt_retained_items_are_rejected_before_any_request_can_use_them() {
    let snapshot = serde_json::to_value(prefix()).unwrap();
    for field in ["title", "explicit", "artist_id", "origin"] {
        let mut changed = snapshot.clone();
        changed["read"]["items"][0][field] = match field {
            "explicit" => json!(true),
            "origin" => json!("Taste"),
            _ => json!("changed"),
        };
        assert!(
            LibraryProgress::restore(&changed.to_string(), OWNER, &Endpoints::default(), NOW)
                .is_none(),
            "{field}"
        );
    }
    let mut missing = snapshot;
    missing["read"]["items"][0]
        .as_object_mut()
        .unwrap()
        .remove("explicit");
    assert!(
        LibraryProgress::restore(&missing.to_string(), OWNER, &Endpoints::default(), NOW).is_none()
    );
}

#[test]
fn outstanding_fetches_cannot_be_redirected_skipped_or_invented() {
    let snapshot = serde_json::to_value(prefix()).unwrap();
    for url in [
        "https://example.invalid/v1/me/tracks?offset=1",
        "https://api.spotify.com/v1/me/albums?offset=1",
        "https://api.spotify.com/v1/me/tracks?offset=2",
        "https://api.spotify.com/v1/me/tracks?offset=1&offset=2",
    ] {
        let mut changed = snapshot.clone();
        changed["read"]["pending"][0]["SavedTracks"][0] = json!(url);
        assert!(
            LibraryProgress::restore(&changed.to_string(), OWNER, &Endpoints::default(), NOW)
                .is_none(),
            "{url}"
        );
    }
    let mut missing = snapshot;
    missing["read"]["pending"] = json!([]);
    assert!(
        LibraryProgress::restore(&missing.to_string(), OWNER, &Endpoints::default(), NOW).is_none()
    );
}

#[test]
fn a_rejected_page_cannot_change_the_durable_accepted_prefix() {
    let mut progress = prefix();
    let before = progress.encode().unwrap();
    for nested_album in [false, true] {
        let mut malformed = liked(1, 3);
        let track = &mut malformed["items"][0]["track"];
        if nested_album {
            track["album"]["restrictions"] = json!(false);
        } else {
            track["restrictions"] = json!(false);
        }
        assert!(progress.ingest(&bytes(&malformed)).is_err());
        assert_eq!(progress.encode().unwrap(), before);
    }
    let mut missing_flag = liked(1, 3);
    missing_flag["items"][0]["track"]
        .as_object_mut()
        .unwrap()
        .remove("explicit");
    assert!(progress.ingest(&bytes(&missing_flag)).is_err());
    assert_eq!(progress.encode().unwrap(), before);
    let mut wrong_route = liked(1, 3);
    wrong_route["next"] = json!(Endpoints::default().saved_albums(2));
    assert!(progress.ingest(&bytes(&wrong_route)).is_err());
    assert_eq!(progress.encode().unwrap(), before);
    progress.ingest(&bytes(&liked(1, 3))).unwrap();
    assert_eq!(restored(&progress).tracks(), 2);
}

#[test]
fn saved_album_hydration_retains_save_metadata_and_checked_coverage() {
    let mut progress = fresh();
    let saved = json!({
        "items": [{ "added_at": "2025-01-15T20:31:02Z", "album": {
            "id": "ProgressAlbum", "uri": "spotify:album:ProgressAlbum",
            "name": "Saved Album", "artists": [{ "name": "Album Artist" }],
            "genres": ["chamber music"], "release_date": "1982", "label": "Test Label",
            "total_tracks": 2
        }}], "offset": 0, "total": 1, "next": null
    });
    progress.ingest(&bytes(&saved)).unwrap();
    progress.ingest(&bytes(&empty())).unwrap();
    let mut resumed = restored(&progress);
    resumed.claim().unwrap();
    let first = Endpoints::default().album_tracks("ProgressAlbum", 0);
    assert_eq!(resumed.next_url(), Some(first.as_str()));
    resumed
        .ingest(&bytes(&json!({
            "items": [track(0)], "offset": 0, "total": 2, "next": null
        })))
        .unwrap();
    let mut last = restored(&resumed);
    let next = Endpoints::default().album_tracks("ProgressAlbum", 1);
    assert_eq!(last.next_url(), Some(next.as_str()));
    last.ingest(&bytes(&json!({
        "items": [track(1)], "offset": 1, "total": 2, "next": null
    })))
    .unwrap();
    assert!(last.next_url().is_none());
    let item = &last.read.items[1];
    assert_eq!(item.album.as_deref(), Some("Saved Album"));
    assert_eq!(item.album_artists, ["Album Artist"]);
    assert_eq!(item.genres, ["chamber music"]);
    assert_eq!(item.label.as_deref(), Some("Test Label"));
    assert_eq!(item.added_at, Some(1_736_973_062));
    assert_eq!(item.origin, Origin::SavedAlbum);
    assert!(item.explicit);
    assert!(restored(&last).verification_required);
}

#[test]
fn changed_hydration_totals_restart_instead_of_wedging_the_old_continuation() {
    let mut progress = fresh();
    progress
        .ingest(&bytes(&json!({
            "items": [{ "album": {
                "id": "ProgressAlbum", "uri": "spotify:album:ProgressAlbum",
                "name": "Saved Album", "total_tracks": 2
            }}], "offset": 0, "total": 1, "next": null
        })))
        .unwrap();
    progress.ingest(&bytes(&empty())).unwrap();
    let changed = bytes(&json!({
        "items": [track(0)], "offset": 0, "total": 3, "next": null
    }));
    assert!(progress.collection_changed(&changed));
    assert!(!progress.collection_changed(b"{"));
    let original = bytes(&json!({
        "items": [track(0)], "offset": 0, "total": 2, "next": null
    }));
    progress.ingest(&original).unwrap();
    assert!(progress.matches(2, &original).unwrap());
    assert!(!progress.matches(2, &changed).unwrap());
    assert!(
        progress.matches(2, b"{").is_err(),
        "malformed data remains an error"
    );
}

fn unavailable_album() -> LibraryProgress {
    let mut progress = fresh();
    progress
        .ingest(&bytes(&json!({
            "items": [{ "album": {
                "id": "ProgressAlbum", "uri": "spotify:album:ProgressAlbum",
                "name": "Saved Album", "total_tracks": 2,
                "tracks": {
                    "items": [track(0)], "offset": 0, "total": 2,
                    "next": Endpoints::default().album_tracks("ProgressAlbum", 1)
                }
            }}], "offset": 0, "total": 1, "next": null
        })))
        .unwrap();
    progress.ingest(&bytes(&liked(0, 1))).unwrap();
    assert!(progress.ingest_unavailable_album(404).unwrap());
    progress
}

#[test]
fn unavailable_album_proofs_survive_restart_and_detect_recovered_music() {
    let progress = unavailable_album();
    let mut resumed = restored(&progress);
    resumed.claim().unwrap();
    assert_eq!((resumed.pages(), resumed.tracks()), (3, 2));
    assert!(!resumed.finish(), "absence must also be revalidated");
    assert_eq!(resumed.matches_unavailable_album(0, 404), None);
    assert_eq!(resumed.matches_unavailable_album(1, 410), None);
    for status in [404, 410] {
        assert_eq!(resumed.matches_unavailable_album(2, status), Some(true));
    }
    assert_eq!(resumed.matches_unavailable_album(2, 503), None);
    let recovered = bytes(&json!({
        "items": [track(1)], "offset": 1, "total": 2, "next": null
    }));
    assert!(!resumed.matches(2, &recovered).unwrap());
    for index in 0..3 {
        assert_eq!(resumed.next_check(), Some(index));
        resumed.checked();
    }
    assert!(resumed.finish());
    let (items, unavailable) = restored(&resumed).into_observation();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].origin, Origin::LikedTrack);
    assert!(
        unavailable.is_empty(),
        "album absence never denies a track URI"
    );
}

#[test]
fn unavailable_albums_cannot_be_invented_or_detached_from_their_page_proof() {
    let snapshot = serde_json::to_value(unavailable_album()).unwrap();
    for mutation in 0..5 {
        let mut changed = snapshot.clone();
        match mutation {
            0 => changed["read"]["unavailable_albums"] = json!([]),
            1 => changed["read"]["unavailable_albums"] = json!(["spotify:album:Invented"]),
            2 => changed["proofs"][2]["album_unavailable"] = json!(false),
            3 => changed["proofs"][0]["album_unavailable"] = json!(true),
            _ => changed["proofs"][2]["raw_count"] = json!(1),
        }
        assert!(
            LibraryProgress::restore(&changed.to_string(), OWNER, &Endpoints::default(), NOW)
                .is_none(),
            "mutation {mutation}"
        );
    }
    // Additive checkpoint fields do not discard an existing large scan.
    let mut older = serde_json::to_value(prefix()).unwrap();
    older["read"]
        .as_object_mut()
        .unwrap()
        .remove("unavailable_albums");
    for proof in older["proofs"].as_array_mut().unwrap() {
        proof.as_object_mut().unwrap().remove("album_unavailable");
    }
    assert!(
        LibraryProgress::restore(&older.to_string(), OWNER, &Endpoints::default(), NOW).is_some()
    );
}

#[test]
fn a_new_catalog_rechecks_absence_even_after_partial_verification() {
    let mut progress = unavailable_album();
    progress.observe_catalog(Some(7));
    progress.claim().unwrap();
    for _ in 0..3 {
        progress.checked();
    }
    let mut resumed = restored(&progress);
    resumed.observe_catalog(Some(7));
    assert_eq!(resumed.next_check(), None);
    assert_eq!(resumed.catalog_revision(), Some(7));
    resumed.observe_catalog(Some(8));
    assert_eq!(resumed.next_check(), Some(0));
    assert_eq!(resumed.catalog_revision(), Some(8));
    assert!(!resumed.finish());
    assert_eq!(restored(&resumed).next_check(), Some(0));
}
