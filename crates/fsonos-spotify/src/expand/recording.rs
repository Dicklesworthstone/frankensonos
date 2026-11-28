//! Choose one recording from an album without dropping movement sections or
//! joining alternate performances. Album positions disambiguate repeated URIs;
//! an unknown position is never evidence that two tracks are the same.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use fsonos_core::store::AlbumTrack;

use crate::classical::{ClassicalTrack, normalize, recording_title};
use crate::works::{Completeness, RecordingOrder, Work, build};

/// One immutable album observation, ordered and parsed once for every work
/// it completes. Large box sets often supply hundreds of partly-held works.
/// Borrowed slices serve a single expansion; cached and live passes own their
/// lists here without cloning the track metadata.
pub(super) struct Album<T> {
    tracks: T,
    recordings: HashMap<String, Recordings>,
}

#[derive(Default)]
struct Recordings {
    /// Original album indexes, in disc/track order for this normalized title.
    tracks: Vec<usize>,
    /// Each recording is a contiguous range in `tracks`.
    runs: Vec<Range<usize>>,
}

impl<T: AsRef<[AlbumTrack]>> Album<T> {
    pub(super) fn new(tracks: T) -> Self {
        let album = tracks.as_ref();
        #[cfg(test)]
        INDEXED_TRACKS.with(|count| count.set(count.get() + album.len()));
        let mut ordered: Vec<usize> = (0..album.len()).collect();
        ordered.sort_by_key(|&index| (album[index].disc_number, album[index].track_number));
        let mut grouped: HashMap<String, (RecordingOrder, Recordings)> = HashMap::new();
        for index in ordered {
            let (parts, section) = recording_title(&album[index].title);
            let (order, recordings) = grouped.entry(normalize(parts.work)).or_default();
            let restarts = order.push(parts, section);
            let position = recordings.tracks.len();
            if restarts || recordings.runs.is_empty() {
                recordings.runs.push(position..position);
            }
            recordings.tracks.push(index);
            recordings
                .runs
                .last_mut()
                .expect("a recording was started")
                .end = position + 1;
        }
        Self {
            tracks,
            recordings: grouped
                .into_iter()
                .map(|(title, (_, recordings))| (title, recordings))
                .collect(),
        }
    }

    /// Every held movement must identify the same recording. Other works on
    /// the album need no further sorting, title parsing or identity scans.
    fn select(&self, work: &Work) -> Option<Vec<&AlbumTrack>> {
        let recordings = self.recordings.get(&normalize(&work.title))?;
        let tracks: Vec<_> = recordings
            .tracks
            .iter()
            .map(|&index| &self.tracks.as_ref()[index])
            .collect();
        let mut selected = None;
        for held in &work.movements {
            let index = anchor(held, &tracks)?;
            let recording = recordings.runs.partition_point(|run| run.end <= index);
            if selected.is_some_and(|previous| previous != recording) {
                return None;
            }
            selected = Some(recording);
        }
        Some(
            tracks
                .get(recordings.runs.get(selected?)?.clone())?
                .to_vec(),
        )
    }

    pub(super) fn expand(&self, work: &Work, unavailable: &HashSet<String>) -> Option<Work> {
        if work.has_saved_album_observation() {
            return None;
        }
        expand(work, self.select(work)?, unavailable)
    }
}

/// Rebuild from the album's positions rather than appending the missing
/// tracks to held movements whose coordinates may be absent or stale.
fn expand(work: &Work, selected: Vec<&AlbumTrack>, unavailable: &HashSet<String>) -> Option<Work> {
    let template = work.movements.first()?;
    // A denied opening movement can still mark the start of a different
    // performance. Choose the recording before omitting unavailable slots.
    let excluded = selected
        .iter()
        .any(|track| unavailable.contains(&track.source_uri));
    let tracks: Vec<_> = selected
        .into_iter()
        .filter(|track| !unavailable.contains(&track.source_uri))
        .collect();
    let mut positions = HashSet::new();
    for track in &tracks {
        if track.disc_number == 0
            || track.track_number == 0
            || !positions.insert((track.disc_number, track.track_number))
        {
            return None;
        }
    }
    let mut originals: Vec<Option<&ClassicalTrack>> = vec![None; tracks.len()];
    for held in &work.movements {
        let index = anchor(held, &tracks)?;
        if originals[index].replace(held).is_some() {
            // Two held aliases for one slot cannot silently discard either
            // track's URI, explicit flag or preference metadata.
            return None;
        }
    }
    let movements: Vec<ClassicalTrack> = tracks
        .iter()
        .zip(originals)
        .map(|(track, original)| match original {
            Some(held) => {
                let mut restored = held.clone();
                restored.disc_number = Some(track.disc_number);
                restored.track_number = Some(track.track_number);
                restored.track.duration_secs = restored.track.duration_secs.or(track.duration_secs);
                restored.explicit |= track.explicit.unwrap_or(false);
                Some(restored)
            }
            None => super::filled_in(template, track),
        })
        .collect::<Option<_>>()?;
    let ordered: Vec<&ClassicalTrack> = movements.iter().collect();
    let mut full = build(&ordered);
    if excluded {
        // Even a missing finale leaves a known gap. A consecutive surviving
        // prefix cannot prove that this recording was observed complete.
        full.completeness = Completeness::Partial;
    } else if full.completeness == Completeness::Unknown {
        // All-liked recordings can be confirmed without inventing an album
        // save. A visible numbering gap still remains Partial.
        full.completeness = Completeness::Complete;
    }
    (full != *work).then_some(full)
}

/// Prefer a unique URI match; a relinked URI can match a known album position.
/// When a URI occurs more than once, the position must resolve that ambiguity.
fn anchor(held: &ClassicalTrack, tracks: &[&AlbumTrack]) -> Option<usize> {
    let mut matching = tracks.iter().enumerate().filter_map(|(index, track)| {
        (!held.track.source_uri.is_empty() && track.source_uri == held.track.source_uri)
            .then_some(index)
    });
    let first = matching.next();
    if first.is_some() && matching.next().is_none() {
        return first;
    }
    let disc = held.disc_number.filter(|&number| number > 0)?;
    let number = held.track_number.filter(|&number| number > 0)?;
    // A relink can change the URI. Match the movement within its act/scene;
    // a whole-piece track still needs its original full title at this position.
    let label = |title: &str| {
        let (parts, section) = recording_title(title);
        (
            normalize(section),
            normalize(parts.movement.unwrap_or(title)),
        )
    };
    let held_part = label(&held.track.title);
    let mut positioned = tracks.iter().enumerate().filter_map(|(index, track)| {
        ((track.disc_number, track.track_number) == (disc, number)
            && if first.is_some() {
                track.source_uri == held.track.source_uri
            } else {
                label(&track.title) == held_part
            })
            .then_some(index)
    });
    let first = positioned.next()?;
    positioned.next().is_none().then_some(first)
}

#[cfg(test)]
thread_local! {
    static INDEXED_TRACKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn indexed_tracks() -> usize {
    INDEXED_TRACKS.with(std::cell::Cell::get)
}

#[cfg(test)]
mod tests;
