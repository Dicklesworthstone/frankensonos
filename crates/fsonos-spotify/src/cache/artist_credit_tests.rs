//! Failed optional artist reads retain only the matching observed credits.

use super::credited_to_unread;
use fsonos_core::store::LibraryEntry;
use fsonos_types::Track;

fn credited() -> LibraryEntry {
    LibraryEntry {
        track: Track {
            artist: Some("Lead; Guest".into()),
            ..LibraryEntry::default().track
        },
        artist_id: Some("ObservedLead".into()),
        artist_ids: vec![Some("ObservedLead".into()), Some("ObservedGuest".into())],
        ..LibraryEntry::default()
    }
}

#[test]
fn unread_guest_ids_retain_cached_music_even_when_display_names_differ() {
    let entry = credited();
    assert!(credited_to_unread(
        &entry,
        &["ObservedGuest"].into(),
        &["updated guest name"].into(),
    ));
    assert!(!credited_to_unread(
        &entry,
        &["NamesakeGuest"].into(),
        &["guest"].into(),
    ));
    assert!(!credited_to_unread(
        &entry,
        &["NamesakeLead"].into(),
        &["lead"].into(),
    ));
}

#[test]
fn unknown_credit_slots_and_legacy_guests_keep_name_fallback_without_overriding_known_ids() {
    for artist_ids in [vec![Some("ObservedLead".into()), None], Vec::new()] {
        let entry = LibraryEntry {
            artist_ids,
            ..credited()
        };
        assert!(credited_to_unread(
            &entry,
            &Default::default(),
            &["guest"].into()
        ));
        assert!(credited_to_unread(
            &entry,
            &["ObservedLead"].into(),
            &Default::default()
        ));
        assert!(!credited_to_unread(
            &entry,
            &["NamesakeLead"].into(),
            &["lead"].into()
        ));
    }
    let unknown_lead = LibraryEntry {
        artist_id: None,
        artist_ids: vec![None, Some("ObservedGuest".into())],
        ..credited()
    };
    assert!(credited_to_unread(
        &unknown_lead,
        &Default::default(),
        &["lead"].into()
    ));
    assert!(!credited_to_unread(
        &unknown_lead,
        &Default::default(),
        &["guest"].into()
    ));
}

#[test]
fn unaligned_credit_names_cannot_authorize_name_fallback_but_known_ids_still_match() {
    let entry = LibraryEntry {
        artist_ids: vec![None, Some("ObservedGuest".into()), None],
        ..credited()
    };
    assert!(!credited_to_unread(
        &entry,
        &Default::default(),
        &["lead"].into()
    ));
    assert!(credited_to_unread(
        &entry,
        &["ObservedGuest"].into(),
        &Default::default()
    ));
}
