//! The previous per-work scan is an independent selection oracle. Indexing
//! must preserve ambiguity, recording boundaries and stable album ordering.

use super::*;
use crate::classical::CandidatePool;
use crate::library::{LibraryItem, Origin};
use crate::works::group_works;

fn scanned_anchor<'a>(held: &ClassicalTrack, tracks: &[&'a AlbumTrack]) -> Option<&'a AlbumTrack> {
    let mut matching = tracks.iter().copied().filter(|track| {
        !held.track.source_uri.is_empty() && track.source_uri == held.track.source_uri
    });
    let first = matching.next();
    if first.is_some() && matching.next().is_none() {
        return first;
    }
    let disc = held.disc_number.filter(|&number| number > 0)?;
    let number = held.track_number.filter(|&number| number > 0)?;
    let label = |title: &str| {
        let (parts, section) = recording_title(title);
        (
            normalize(section),
            normalize(parts.movement.unwrap_or(title)),
        )
    };
    let held_part = label(&held.track.title);
    let mut positioned = tracks.iter().copied().filter(|track| {
        (track.disc_number, track.track_number) == (disc, number)
            && if first.is_some() {
                track.source_uri == held.track.source_uri
            } else {
                label(&track.title) == held_part
            }
    });
    let first = positioned.next()?;
    positioned.next().is_none().then_some(first)
}

fn scanned_selection<'a>(work: &Work, album: &'a [AlbumTrack]) -> Option<Vec<&'a AlbumTrack>> {
    let title = normalize(&work.title);
    let mut ordered: Vec<&AlbumTrack> = album.iter().collect();
    ordered.sort_by_key(|track| (track.disc_number, track.track_number));
    let mut runs: Vec<Vec<&AlbumTrack>> = Vec::new();
    let mut order = RecordingOrder::default();
    for track in ordered {
        let (parts, section) = recording_title(&track.title);
        if normalize(parts.work) != title {
            continue;
        }
        let restarts = order.push(parts, section);
        if runs.is_empty() || restarts {
            runs.push(Vec::new());
        }
        runs.last_mut()?.push(track);
    }
    let tracks: Vec<_> = runs.iter().flatten().copied().collect();
    let mut selected = None;
    for held in &work.movements {
        let anchor = scanned_anchor(held, &tracks)?;
        let index = runs
            .iter()
            .position(|run| run.iter().any(|track| std::ptr::eq(*track, anchor)))?;
        if selected.is_some_and(|previous| previous != index) {
            return None;
        }
        selected = Some(index);
    }
    runs.into_iter().nth(selected?)
}

fn work(track: &AlbumTrack) -> Work {
    group_works(
        CandidatePool::build(&[LibraryItem {
            source_uri: track.source_uri.clone(),
            title: track.title.clone(),
            artists: vec!["Wolfgang Amadeus Mozart".into()],
            album: Some("Test Complete Recordings".into()),
            album_uri: Some("spotify:album:TestRecordings".into()),
            disc_number: Some(track.disc_number),
            track_number: Some(track.track_number),
            duration_secs: track.duration_secs,
            origin: Origin::LikedTrack,
            ..LibraryItem::default()
        }])
        .tracks(),
    )
    .pop()
    .unwrap()
}

fn album(works: u32) -> Vec<AlbumTrack> {
    let mut tracks = Vec::new();
    for disc in 1..=2 {
        for piece in 1..=works {
            for (index, movement) in [
                "I. Allegro",
                "II. Andante",
                "III. Menuetto: No. 1, Allegretto",
                "III. Menuetto: No. 2, Trio",
                "IV. Presto",
            ]
            .iter()
            .enumerate()
            {
                let index = u32::try_from(index).unwrap();
                tracks.push(AlbumTrack {
                    artist_ids: Vec::new(),
                    disc_number: disc,
                    track_number: (piece - 1) * 5 + index + 1,
                    source_uri: format!("spotify:track:Piece{piece}Take{disc}Movement{index}"),
                    title: format!("Symphony No. {piece} in C Major: {movement}"),
                    duration_secs: Some(180),
                    explicit: Some(false),
                });
            }
        }
    }
    tracks
}

#[test]
fn indexed_selection_matches_the_per_work_scan_across_catalogue_variations() {
    let original = album(12);
    for variant in 0..6 {
        let mut tracks = original.clone();
        match variant {
            1 => tracks.reverse(),
            2 => {
                // The same stream occurs in both performances. Coordinates
                // must continue to disambiguate it rather than pick a take.
                for index in 0..60 {
                    tracks[index + 60].source_uri = tracks[index].source_uri.clone();
                }
            }
            3 => {
                for track in tracks.iter_mut().skip(60) {
                    track.title = format!("Mozart: {} - Remastered 2020", track.title);
                }
            }
            4 => {
                // Invalid equal coordinates retain stable incoming order.
                for track in &mut tracks {
                    track.track_number = 1;
                }
            }
            5 => tracks.rotate_left(37),
            _ => {}
        }
        let indexed = Album::new(tracks.as_slice());
        for held in &original {
            let original_work = work(held);
            for mutation in 0..5 {
                let mut candidate = original_work.clone();
                let movement = &mut candidate.movements[0];
                match mutation {
                    1 => {
                        movement.disc_number = None;
                        movement.track_number = None;
                    }
                    2 => movement.track.source_uri = "spotify:track:Relinked".into(),
                    3 => {
                        movement.track.source_uri = "spotify:track:Missing".into();
                        movement.track.title = "Different movement".into();
                    }
                    4 => {
                        let mut other = movement.clone();
                        other.disc_number = Some(3 - held.disc_number);
                        other.track.source_uri = other.track.source_uri.replace(
                            &format!("Take{}", held.disc_number),
                            &format!("Take{}", 3 - held.disc_number),
                        );
                        candidate.movements.push(other);
                    }
                    _ => {}
                }
                assert_eq!(
                    indexed.select(&candidate),
                    scanned_selection(&candidate, &tracks),
                    "catalogue variant {variant}, movement mutation {mutation}, {}",
                    held.source_uri,
                );
            }
        }
    }
}

#[test]
fn a_large_box_set_has_identical_selections_with_one_album_preparation() {
    use std::time::Instant;
    let tracks = album(200);
    let works: Vec<_> = tracks.iter().skip(1).step_by(5).map(work).collect();
    let started = Instant::now();
    let expected: Vec<_> = works
        .iter()
        .map(|work| scanned_selection(work, &tracks))
        .collect();
    let scan_elapsed = started.elapsed();
    let before = indexed_tracks();
    let started = Instant::now();
    let indexed = Album::new(tracks.as_slice());
    let selected: Vec<_> = works.iter().map(|work| indexed.select(work)).collect();
    let index_elapsed = started.elapsed();
    assert_eq!(selected, expected);
    assert_eq!(indexed_tracks() - before, tracks.len());
    assert!(
        selected
            .iter()
            .all(|run| run.as_ref().is_some_and(|r| r.len() == 5))
    );
    eprintln!(
        "box set: {} works / {} tracks; per-work scan {scan_elapsed:?}, shared index {index_elapsed:?}",
        works.len(),
        tracks.len(),
    );
}
