use super::*;
use fsonos_core::store::{LibraryEntry, MemStore, PlayName, Store};

fn name(store: &mut MemStore, uri: &str, title: &str, artist: Option<&str>) {
    store
        .name_play(
            &PlayName {
                source_uri: uri.into(),
                title: title.into(),
                artist: artist.map(str::to_owned),
            },
            0,
        )
        .unwrap();
}

fn ids(result: &HistorySearch) -> Vec<i64> {
    result.rows.iter().map(|(id, _)| *id).collect()
}

#[test]
fn archive_query_trims_blank_filters_and_counts_unicode_characters() {
    assert_eq!(history_search_query(None).unwrap(), None);
    assert_eq!(history_search_query(Some(" \n\t ")).unwrap(), None);
    assert_eq!(
        history_search_query(Some("  Björk %_  ")).unwrap(),
        Some("Björk %_")
    );
    assert!(history_search_query(Some(&"é".repeat(200))).is_ok());
    for invalid in [
        "é".repeat(201),
        "x".repeat(201),
        "two\nlines".into(),
        "with\ttab".into(),
    ] {
        assert!(history_search_query(Some(&invalid)).is_err());
    }
}

#[test]
fn sparse_archive_matches_cross_batches_and_continue_past_newer_insertions() {
    let mut store = MemStore::default();
    for id in 1..=1200 {
        let source = if [9, 333, 1001].contains(&id) {
            "fixture:match"
        } else {
            "fixture:other"
        };
        // Wall-clock order deliberately disagrees with recording order.
        store.record_play("room", source, 1200 - id).unwrap();
    }
    name(
        &mut store,
        "fixture:match",
        "Repeated matching recording",
        Some("Artist"),
    );
    let first = search_play_history(&store, Some("room"), "MATCHING", None, 2).unwrap();
    assert_eq!(ids(&first), [1001, 333]);
    assert_eq!(
        first.names.len(),
        1,
        "two occurrences share their observed metadata"
    );
    assert_eq!(
        first.names["fixture:match"].0.as_deref(),
        Some("Repeated matching recording")
    );

    store.record_play("room", "fixture:match", -100).unwrap();
    let continuation = search_play_history(&store, Some("room"), "matching", Some(333), 2).unwrap();
    assert_eq!(
        ids(&continuation),
        [9],
        "a newer insertion cannot shift the continuation"
    );
    assert_eq!(
        ids(&search_play_history(&store, Some("room"), "matching", None, 1).unwrap()),
        [1201]
    );
    assert!(
        search_play_history(&store, None, "no recorded match", None, 2)
            .unwrap()
            .rows
            .is_empty()
    );
    assert!(
        search_play_history(&store, Some("another room"), "matching", None, 2)
            .unwrap()
            .rows
            .is_empty()
    );
}

#[test]
fn archive_search_matches_unicode_title_artist_and_literal_source_text() {
    let mut store = MemStore::default();
    for uri in [
        "fixture:title",
        "fixture:artist",
        "fixture:100%_literal",
        "fixture:100XXliteral",
    ] {
        store.record_play("room", uri, 0).unwrap();
    }
    name(&mut store, "fixture:title", "Björk performs", None);
    name(&mut store, "fixture:artist", "A recording", Some("Björk"));
    assert_eq!(
        ids(&search_play_history(&store, None, "BJÖRK", None, 10).unwrap()),
        [2, 1]
    );
    let literal = search_play_history(&store, None, "%_", None, 10).unwrap();
    assert_eq!(
        ids(&literal),
        [3],
        "percent and underscore are literal characters"
    );
    assert!(
        literal.names.is_empty(),
        "an unknown URI still matches without invented metadata"
    );
    assert!(
        search_play_history(&store, None, ".*", None, 10)
            .unwrap()
            .rows
            .is_empty()
    );
}

#[test]
fn archive_search_preserves_catalog_precedence_over_heard_names() {
    let mut store = MemStore::default();
    let mut entry = LibraryEntry::default();
    entry.track.source_uri = "spotify:track:shared".into();
    entry.track.title = "Catalog title".into();
    entry.track.artist = Some("Library Artist".into());
    entry.track.album = Some("Catalog album".into());
    entry.album_uri = Some("spotify:album:shared".into());
    entry.album_artists = Some("Album Artist".into());
    store.upsert_library(&[entry]).unwrap();
    store
        .save_playlists(&[
            ("spotify:album:shared".into(), "Playlist collision".into()),
            ("spotify:playlist:shared".into(), "Collection name".into()),
        ])
        .unwrap();
    for uri in [
        "spotify:track:shared",
        "spotify:album:shared",
        "spotify:playlist:shared",
    ] {
        store.record_play("room", uri, 0).unwrap();
        name(
            &mut store,
            uri,
            "Outdated heard title",
            Some("Outdated artist"),
        );
    }
    assert!(
        search_play_history(&store, None, "outdated", None, 10)
            .unwrap()
            .rows
            .is_empty()
    );
    assert!(
        search_play_history(&store, None, "collision", None, 10)
            .unwrap()
            .rows
            .is_empty()
    );
    let found = search_play_history(&store, None, "catalog", None, 10).unwrap();
    assert_eq!(ids(&found), [2, 1]);
    let plays: Vec<_> = found.rows.iter().map(|(_, play)| play.clone()).collect();
    assert_eq!(found.names, play_names(&store, &plays).unwrap());
    let playlist = search_play_history(&store, None, "collection", None, 10).unwrap();
    assert_eq!(ids(&playlist), [3]);
    assert_eq!(
        playlist.names["spotify:playlist:shared"],
        (Some("Collection name".into()), None)
    );
}

#[test]
fn matching_names_are_retained_when_later_metadata_changes() {
    let mut store = MemStore::default();
    store.record_play("room", "fixture:radio", 0).unwrap();
    name(
        &mut store,
        "fixture:radio",
        "Original match",
        Some("Original artist"),
    );
    let found = search_play_history(&store, None, "original", None, 1).unwrap();
    name(
        &mut store,
        "fixture:radio",
        "Later unrelated title",
        Some("Later artist"),
    );
    assert_eq!(
        found.names["fixture:radio"],
        (
            Some("Original match".into()),
            Some("Original artist".into())
        )
    );
    assert!(
        search_play_history(&store, None, "original", None, 1)
            .unwrap()
            .rows
            .is_empty()
    );
}
