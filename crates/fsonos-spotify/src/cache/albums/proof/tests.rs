//! Catalog drift, checkpoint integrity and bounded verification state.

use super::*;
use serde_json::{Value, json};

const NOW: i64 = 1_790_035_200;
const ALBUM: &str = "spotify:album:ProofAlbum";

fn track(number: u32) -> Value {
    json!({
        "uri": format!("spotify:track:Proof{number}"),
        "name": format!("Sonata: Movement {number}"),
        "disc_number": 1, "track_number": number,
        "duration_ms": 180_000, "explicit": false, "is_playable": true
    })
}

fn page(offset: u32, total: u32) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "items": [track(offset + 1)], "offset": offset, "total": total
    }))
    .unwrap()
}

fn read(count: u32, total: u32) -> PartialAlbum {
    let mut part = PartialAlbum::new(ALBUM.into(), NOW);
    for offset in 0..count {
        part.ingest(&page(offset, total), &Endpoints::default())
            .unwrap();
    }
    part
}

fn reopened(part: &PartialAlbum, at: i64) -> PartialAlbum {
    let mut loaded: PartialAlbum =
        serde_json::from_slice(&serde_json::to_vec(part).unwrap()).unwrap();
    assert!(loaded.resume(at));
    loaded
}

#[test]
fn uninterrupted_reads_complete_without_a_second_catalog_scan() {
    let part = read(3, 3);
    assert!(part.ready());
    assert_eq!(part.verification_index(), None);
    assert_eq!(part.album_tracks().len(), 3);
    assert!(part.valid(NOW));
}

#[test]
fn retained_pages_require_verification_before_becoming_complete() {
    let mut part = reopened(&read(2, 3), NOW + 10);
    let endpoints = Endpoints::default();
    assert!(!part.ready());
    assert!(part.verify(0, &page(0, 3), &endpoints).unwrap());
    part.ingest(&page(2, 3), &endpoints).unwrap();
    assert!(!part.ready());
    assert_eq!(part.verification_index(), Some(1));
    assert!(part.verify(1, &page(1, 3), &endpoints).unwrap());
    assert!(!part.ready());
    assert!(part.verify(2, &page(2, 3), &endpoints).unwrap());
    assert!(part.ready());
    assert_eq!(part.verified_positions(), 3);
}

#[test]
fn verification_keeps_its_cursor_across_another_restart() {
    let endpoints = Endpoints::default();
    let mut part = reopened(&read(10, 10), NOW + 10);
    for index in 0..6 {
        assert!(
            part.verify(index, &page(u32::try_from(index).unwrap(), 10), &endpoints)
                .unwrap()
        );
    }
    let mut part = reopened(&part, NOW + 20);
    assert_eq!(part.verification_index(), Some(6));
    assert!(part.verify(0, &page(0, 10), &endpoints).unwrap());
    assert_eq!(
        part.verification_index(),
        Some(6),
        "root checks do not reset progress"
    );
    for index in 6..10 {
        assert!(
            part.verify(index, &page(u32::try_from(index).unwrap(), 10), &endpoints)
                .unwrap()
        );
    }
    assert!(part.ready());
    let again = reopened(&part, NOW + 30);
    assert_eq!(again.verification_index(), Some(0));
    assert!(
        !again.ready(),
        "a failed publication must recheck completed evidence"
    );
}

#[test]
fn same_total_root_or_middle_metadata_changes_are_not_accepted() {
    for index in [0, 2] {
        for field in [
            "explicit",
            "name",
            "uri",
            "duration_ms",
            "track_number",
            "restrictions",
        ] {
            let mut part = reopened(&read(4, 4), NOW + 1);
            let mut body: Value = serde_json::from_slice(&page(index, 4)).unwrap();
            body["items"][0][field] = match field {
                "explicit" => json!(true),
                "name" => json!("Another movement"),
                "uri" => json!("spotify:track:Replacement"),
                "duration_ms" => json!(300_000),
                "restrictions" => json!({ "reason": "market" }),
                _ => json!(99),
            };
            let before = part.clone();
            assert!(
                !part
                    .verify(
                        index as usize,
                        &serde_json::to_vec(&body).unwrap(),
                        &Endpoints::default(),
                    )
                    .unwrap(),
                "accepted a changed {field} at page {index}"
            );
            assert_eq!(
                part, before,
                "rejected evidence does not advance verification"
            );
        }
    }
}

#[test]
fn changed_total_is_detected_even_when_the_old_offset_no_longer_exists() {
    let mut part = reopened(&read(3, 3), NOW + 1);
    let body = serde_json::to_vec(&json!({
        "items": [], "offset": 2, "total": 1, "next": null
    }))
    .unwrap();
    assert!(!part.verify(2, &body, &Endpoints::default()).unwrap());
    assert!(!part.ready());
}

#[test]
fn unused_json_metadata_and_key_order_do_not_restart_catalog_reads() {
    let mut part = reopened(&read(1, 1), NOW + 1);
    let body = br#"{
        "total":1,"href":"ignored","offset":0,"items":[{
            "explicit":false,"is_playable":true,"duration_ms":180000,
            "track_number":1,"disc_number":1,"name":"Sonata: Movement 1",
            "uri":"spotify:track:Proof1","popularity":98,
            "external_urls":{"spotify":"https://example.invalid/unused"}
        }],"next":null
    }"#;
    assert!(part.verify(0, body, &Endpoints::default()).unwrap());
    assert!(part.ready());
}

fn credited_page(guest: Option<&str>) -> Vec<u8> {
    let mut item = track(1);
    item["artists"] = json!([
        {"name": "Lead without an ID"},
        {"name": "Guest", "id": guest}
    ]);
    serde_json::to_vec(&json!({"items": [item], "offset": 0, "total": 1})).unwrap()
}

#[test]
fn every_observed_credit_survives_checkpoint_reload_and_verification() {
    let endpoints = Endpoints::default();
    let body = credited_page(Some("ObservedGuest"));
    let mut part = PartialAlbum::new(ALBUM.into(), NOW);
    part.ingest(&body, &endpoints).unwrap();
    let mut loaded = reopened(&part, NOW + 1);
    assert!(!loaded.ready());
    assert!(loaded.verify(0, &body, &endpoints).unwrap());
    assert!(loaded.ready());
    assert_eq!(loaded.album_tracks(), part.album_tracks());
    assert_eq!(
        loaded.album_tracks()[0].artist_ids,
        [None, Some("ObservedGuest".into())]
    );

    let mut corrupted = serde_json::to_value(&part).unwrap();
    corrupted["tracks"][0]["artist_ids"][1] = json!("AnotherGuest");
    let mut corrupted: PartialAlbum = serde_json::from_value(corrupted).unwrap();
    assert!(!corrupted.resume(NOW + 1));
}

#[test]
fn changed_or_reordered_artist_ids_cannot_complete_retained_album_pages() {
    let endpoints = Endpoints::default();
    let original = credited_page(Some("ObservedGuest"));
    let mut part = PartialAlbum::new(ALBUM.into(), NOW);
    part.ingest(&original, &endpoints).unwrap();
    for changed in [Some("AnotherGuest"), None] {
        let mut loaded = reopened(&part, NOW + 1);
        let before = loaded.clone();
        assert!(
            !loaded
                .verify(0, &credited_page(changed), &endpoints)
                .unwrap()
        );
        assert_eq!(loaded, before);
    }
    let mut reordered: Value = serde_json::from_slice(&original).unwrap();
    reordered["items"][0]["artists"]
        .as_array_mut()
        .unwrap()
        .reverse();
    let mut loaded = reopened(&part, NOW + 1);
    assert!(
        !loaded
            .verify(0, &serde_json::to_vec(&reordered).unwrap(), &endpoints)
            .unwrap()
    );
    assert!(!loaded.ready());
}

#[test]
fn legacy_album_proofs_remain_readable_but_new_credit_evidence_requires_a_fresh_read() {
    let mut legacy = reopened(&read(1, 1), NOW + 1);
    assert!(legacy.album_tracks()[0].artist_ids.is_empty());
    assert!(
        !legacy
            .verify(
                0,
                &credited_page(Some("ObservedGuest")),
                &Endpoints::default()
            )
            .unwrap()
    );
    assert!(!legacy.ready());
    assert!(
        legacy
            .verify(0, &page(0, 1), &Endpoints::default())
            .unwrap()
    );
    assert!(legacy.ready());
}

#[test]
fn raw_coverage_includes_unavailable_entries_and_detects_new_playability() {
    let endpoints = Endpoints::default();
    let mut unavailable = track(1);
    unavailable["is_playable"] = json!(false);
    let mut body = json!({
        "items": [unavailable, track(2)], "offset": 0, "total": 3
    });
    let mut part = PartialAlbum::new(ALBUM.into(), NOW);
    part.ingest(&serde_json::to_vec(&body).unwrap(), &endpoints)
        .unwrap();
    assert_eq!(part.offset, 2);
    assert_eq!(part.album_tracks().len(), 1);
    let mut part = reopened(&part, NOW + 1);
    assert!(
        part.verify(0, &serde_json::to_vec(&body).unwrap(), &endpoints)
            .unwrap()
    );
    body["items"][0]["is_playable"] = json!(true);
    assert!(
        !part
            .verify(0, &serde_json::to_vec(&body).unwrap(), &endpoints)
            .unwrap()
    );
}

#[test]
fn omitted_later_totals_keep_the_original_coverage_proof() {
    let endpoints = Endpoints::default();
    let mut part = read(1, 2);
    let tail = serde_json::to_vec(&json!({
        "items": [track(2)], "offset": 1
    }))
    .unwrap();
    part.ingest(&tail, &endpoints).unwrap();
    let mut part = reopened(&part, NOW + 1);
    assert!(part.verify(0, &page(0, 2), &endpoints).unwrap());
    assert!(part.verify(1, &tail, &endpoints).unwrap());
    assert!(part.ready());
}

#[test]
fn malformed_pages_never_advance_retained_metadata_or_verification() {
    let endpoints = Endpoints::default();
    let part = read(1, 2);
    for bad in [
        json!({ "items": [], "offset": 1, "total": 2 }),
        json!({ "items": [track(2)], "offset": 0, "total": 2 }),
        json!({ "items": [track(2)], "offset": 1, "total": 3 }),
        json!({
            "items": [track(2)], "offset": 1, "total": 2,
            "next": "https://example.invalid/track"
        }),
    ] {
        let mut attempt = part.clone();
        assert!(
            attempt
                .ingest(&serde_json::to_vec(&bad).unwrap(), &endpoints)
                .is_err()
        );
        assert_eq!(attempt, part);
    }
    let mut resumed = reopened(&part, NOW + 1);
    let before = resumed.clone();
    let missing_explicit = br#"{
        "items":[{"uri":"spotify:track:Proof1","name":"Sonata: Movement 1"}],
        "offset":0,"total":2
    }"#;
    assert!(resumed.verify(0, missing_explicit, &endpoints).is_err());
    assert_eq!(resumed, before);
}

#[test]
fn old_expired_future_or_corrupted_checkpoints_restart_instead_of_publishing() {
    let part = read(2, 3);
    assert!(part.clone().resume(NOW + MAX_AGE));
    assert!(!part.clone().resume(NOW + MAX_AGE + 1));
    assert!(!part.clone().resume(NOW - 1));
    let valid = serde_json::to_value(&part).unwrap();
    let mut changes = Vec::new();
    for field in ["version", "started_at", "proofs", "retained_bytes"] {
        let mut old = valid.clone();
        old.as_object_mut().unwrap().remove(field);
        changes.push(old);
    }
    let mut track_changed = valid.clone();
    track_changed["tracks"][0]["explicit"] = json!(true);
    changes.push(track_changed);
    let mut unknown_flag = valid.clone();
    unknown_flag["tracks"][0]
        .as_object_mut()
        .unwrap()
        .remove("explicit");
    changes.push(unknown_flag);
    for (field, value) in [
        ("offset", json!(100)),
        ("complete", json!(true)),
        ("checked", json!(200)),
        ("pages", json!(200)),
        ("retained_bytes", json!(MAX_BYTES + 1)),
    ] {
        let mut changed = valid.clone();
        changed[field] = value;
        changes.push(changed);
    }
    let mut proof_changed = valid.clone();
    proof_changed["proofs"][1]["item_start"] = json!(0);
    changes.push(proof_changed);
    for changed in changes {
        let mut part: PartialAlbum = serde_json::from_value(changed).unwrap();
        assert!(!part.resume(NOW + 1));
    }
}

#[test]
fn oversize_pages_are_rejected_without_discarding_the_previous_prefix() {
    let mut part = read(1, 2);
    let before = part.clone();
    let mut huge = track(2);
    huge["name"] = json!("x".repeat(MAX_BYTES));
    let body = serde_json::to_vec(&json!({
        "items": [huge], "offset": 1, "total": 2
    }))
    .unwrap();
    assert!(part.ingest(&body, &Endpoints::default()).is_err());
    assert_eq!(part, before);
}

#[test]
fn a_retained_empty_attempt_can_still_finish_in_one_fresh_pass() {
    let endpoints = Endpoints::default();
    let mut part = reopened(&PartialAlbum::new(ALBUM.into(), NOW), NOW + 1);
    assert!(!part.has_pages());
    part.ingest(&page(0, 1), &endpoints).unwrap();
    assert!(part.ready());
}

#[test]
fn a_new_album_observation_invalidates_verified_middle_pages_across_passes() {
    let endpoints = Endpoints::default();
    let mut part = reopened(&read(10, 10), NOW + 10);
    part.observe_album(7);
    for index in 0..6 {
        assert!(
            part.verify(index, &page(u32::try_from(index).unwrap(), 10), &endpoints)
                .unwrap()
        );
    }
    let mut stable = reopened(&part, NOW + 20);
    stable.observe_album(7);
    assert_eq!(stable.verification_index(), Some(6));
    let mut changed = reopened(&stable, NOW + 30);
    changed.observe_album(8);
    assert_eq!(changed.verification_index(), Some(0));
    assert!(!changed.ready());
    assert!(changed.verify(0, &page(0, 10), &endpoints).unwrap());
    let mut replacement: Value = serde_json::from_slice(&page(2, 10)).unwrap();
    replacement["items"][0]["name"] = json!("Newly observed recording");
    assert!(
        !changed
            .verify(2, &serde_json::to_vec(&replacement).unwrap(), &endpoints)
            .unwrap()
    );
}

#[test]
fn legacy_global_receipts_reverify_once_before_adopting_an_album_receipt() {
    let endpoints = Endpoints::default();
    let mut part = reopened(&read(10, 10), NOW + 10);
    part.observe_album(7);
    for index in 0..6 {
        assert!(
            part.verify(index, &page(u32::try_from(index).unwrap(), 10), &endpoints)
                .unwrap()
        );
    }
    let mut document = serde_json::to_value(&part).unwrap();
    document
        .as_object_mut()
        .unwrap()
        .remove("album_observation_revision");
    document["catalog_revision"] = json!(7);
    let mut legacy: PartialAlbum = serde_json::from_value(document).unwrap();
    assert!(legacy.resume(NOW + 20));
    assert_eq!(legacy.verification_index(), Some(6));
    legacy.observe_album(7);
    assert_eq!(
        legacy.verification_index(),
        Some(0),
        "equal numeric values do not make an old global receipt album evidence"
    );
    assert_eq!(legacy.album_tracks(), part.album_tracks());
    assert!(legacy.verify(0, &page(0, 10), &endpoints).unwrap());
    let mut resumed = reopened(&legacy, NOW + 30);
    resumed.observe_album(7);
    assert_eq!(resumed.verification_index(), Some(1));
}

#[test]
fn unrelated_publication_deferral_retains_only_an_established_verified_prefix() {
    let endpoints = Endpoints::default();
    for verified in [6, 10] {
        let mut part = reopened(&read(10, 10), NOW + 10);
        for index in 0..verified {
            assert!(
                part.verify(index, &page(u32::try_from(index).unwrap(), 10), &endpoints)
                    .unwrap()
            );
        }
        let retained = if verified == 10 { 9 } else { verified };
        part.defer_verified_publication();
        assert_eq!(part.verification_index(), Some(retained));
        let mut resumed = reopened(&part, NOW + 20);
        assert_eq!(resumed.verification_index(), Some(retained));
        assert!(resumed.verify(0, &page(0, 10), &endpoints).unwrap());
        assert_eq!(resumed.verification_index(), Some(retained));
        for index in retained..10 {
            assert!(
                resumed
                    .verify(index, &page(u32::try_from(index).unwrap(), 10), &endpoints)
                    .unwrap()
            );
        }
        assert!(resumed.ready());
    }

    let mut fresh = read(10, 10);
    fresh.defer_verified_publication();
    assert!(fresh.ready());
    assert_eq!(
        reopened(&fresh, NOW + 10).verification_index(),
        Some(0),
        "a fresh complete read has no retained verification pass to reuse"
    );
    let mut unfinished = reopened(&read(8, 10), NOW + 10);
    assert!(unfinished.verify(0, &page(0, 10), &endpoints).unwrap());
    let before = unfinished.clone();
    unfinished.defer_verified_publication();
    assert_eq!(unfinished, before);
}
