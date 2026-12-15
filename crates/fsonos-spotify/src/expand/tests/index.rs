//! Cache and live completion share album preparation across unrelated works.

use super::*;

fn box_set() -> (Vec<AlbumTrack>, Vec<Work>) {
    let mut album = Vec::new();
    for piece in 1..=160 {
        for (index, movement) in ["I. Allegro", "II. Andante", "III. Presto"]
            .iter()
            .enumerate()
        {
            let number = u32::try_from(index).unwrap() + 1;
            album.push(AlbumTrack {
                artist_ids: Vec::new(),
                disc_number: piece,
                track_number: number,
                source_uri: format!("spotify:track:BoxSet{piece}Movement{number}"),
                title: format!("Symphony No. {piece} in C Major: {movement}"),
                duration_secs: Some(180),
                explicit: Some(false),
            });
        }
    }
    let items: Vec<_> = album
        .iter()
        .filter(|track| track.track_number == 2)
        .map(|track| LibraryItem {
            title: track.title.clone(),
            disc_number: Some(track.disc_number),
            track_number: Some(track.track_number),
            ..liked(&track.source_uri, ALBUM)
        })
        .collect();
    let works = works_of(&items);
    assert_eq!(works.len(), 160);
    assert!(works.iter().all(Work::needs_expansion));
    // Cache responses need not arrive in album order.
    album.reverse();
    (album, works)
}

fn check(completed: &[Work]) {
    assert_eq!(completed.len(), 160);
    for (index, work) in completed.iter().enumerate() {
        let piece = index + 1;
        let expected: Vec<_> = (1..=3)
            .map(|movement| format!("spotify:track:BoxSet{piece}Movement{movement}"))
            .collect();
        assert_eq!(
            work.movements
                .iter()
                .map(|movement| &movement.track.source_uri)
                .collect::<Vec<_>>(),
            expected.iter().collect::<Vec<_>>(),
        );
        assert_eq!(work.completeness, Completeness::Complete);
        assert_eq!(
            work.movements
                .iter()
                .filter(|m| m.origin.is_liked())
                .count(),
            1
        );
        assert_eq!(work.movements.iter().filter(|m| m.expanded).count(), 2);
    }
}

#[test]
fn cached_box_set_completion_parses_each_album_track_once() {
    let (album, works) = box_set();
    let mut store = MemStore::default();
    store.save_album_tracks(ALBUM, &album, NOW).unwrap();
    let before = recording::indexed_tracks();
    let completed = complete_from_cache(&store, works).unwrap();
    assert_eq!(recording::indexed_tracks() - before, album.len());
    check(&completed);
}

#[test]
fn live_completion_reuses_the_same_index_for_every_work_in_a_fresh_cached_album() {
    let (spotify, cache, data_dir) = authorized("expand-indexed-box-set");
    let endpoints = spotify.endpoints();
    let (album, works) = box_set();
    let (completed, report, indexed) = runtime().block_on(async move {
        let cx = Cx::current().expect("ambient Cx");
        let mut session = Session::open(config(), cache, Client::default_for_runtime(&cx))
            .unwrap()
            .with_endpoints(endpoints);
        let mut store = MemStore::default();
        store.save_album_tracks(ALBUM, &album, NOW).unwrap();
        let before = recording::indexed_tracks();
        let (completed, report) = complete_works(
            &mut session,
            &cx,
            &mut store,
            works,
            &DjConfig::default(),
            NOW,
            &mut AlbumMisses::default(),
        )
        .await;
        (completed, report, recording::indexed_tracks() - before)
    });
    assert_eq!(indexed, 480);
    assert_eq!(report.completed, 160);
    assert_eq!(report.fetched, 0);
    assert!(report.failed.is_empty());
    assert!(report.halted.is_none());
    check(&completed);
    assert_eq!(requests(&spotify.state, "/v1/"), 0);
    spotify.stop();
    std::fs::remove_dir_all(data_dir).unwrap();
}
