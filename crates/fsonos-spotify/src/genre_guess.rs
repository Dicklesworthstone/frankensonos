//! Genre tags where the Web API gives none (plan §12.1). [`crate::genres`]
//! reads each lead artist's tags, but many artists have none, and their
//! songs would be invisible to genre steering, balance and preferences. So
//! once that read is done, [`fill`] gives a song still without a tag:
//!
//! 1. the tags the owner's other songs by its lead artist carry (by Spotify
//!    identity when present; by name only among tracks without that identity);
//! 2. else the genres its album's or its own title names outright ("Original
//!    Motion Picture Soundtrack", "Jazz at Massey Hall");
//! 3. else `classical`, when it is a classical recording the DJ plays as one.
//!
//! The owner's own playlists name genres too ("Late Night Jazz"): a track
//! read from one carries the genres its name states ([`from_name`]). Only
//! whole words count, so "Rockabye" is not rock and "Blue" is not blues.

use std::collections::HashMap;

use crate::classical::is_classical;
use crate::library::LibraryItem;

/// Names that say a genre only when the owner named a playlist with them,
/// on top of [`TITLE_GENRES`]: in an album or song title they too often mean
/// something else ("Country Roads", "Soul Sister", "House of Pain").
const PLAYLIST_GENRES: &[(&str, &str)] = &[
    ("rock", "rock"),
    ("pop", "pop"),
    ("country", "country"),
    ("soul", "soul"),
    ("blues", "blues"),
    ("metal", "metal"),
    ("punk", "punk"),
    ("funk", "funk"),
    ("disco", "disco"),
    ("house", "house"),
    ("folk", "folk"),
    ("indie", "indie"),
    ("electronic", "electronic"),
    ("edm", "edm"),
    ("rap", "rap"),
    ("r&b", "r&b"),
    ("rnb", "r&b"),
    ("latin", "latin"),
    ("k-pop", "k-pop"),
    ("kpop", "k-pop"),
    ("dance", "dance"),
    ("classical", "classical"),
];

/// Names that say a genre wherever they appear, playlist or title.
const TITLE_GENRES: &[(&str, &str)] = &[
    ("original motion picture soundtrack", "soundtrack"),
    ("original soundtrack", "soundtrack"),
    ("motion picture soundtrack", "soundtrack"),
    ("soundtrack", "soundtrack"),
    ("original score", "soundtrack"),
    ("jazz", "jazz"),
    ("bossa nova", "bossa nova"),
    ("hip hop", "hip hop"),
    ("hip-hop", "hip hop"),
    ("reggae", "reggae"),
    ("techno", "techno"),
    ("ambient", "ambient"),
    ("bluegrass", "bluegrass"),
    ("gospel", "gospel"),
    ("lo-fi", "lo-fi"),
    ("lofi", "lo-fi"),
    ("christmas", "christmas"),
];

/// The genres a playlist's `name` states (none for "Road trip").
#[must_use]
pub fn from_name(name: &str) -> Vec<String> {
    named(name, &[TITLE_GENRES, PLAYLIST_GENRES])
}

/// The genres `text` names with whole words from `tables`, each once, in
/// the order found.
fn named(text: &str, tables: &[&[(&str, &str)]]) -> Vec<String> {
    let words: Vec<String> = text
        .to_lowercase()
        .split(|c: char| !(c.is_alphanumeric() || c == '&' || c == '-'))
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect();
    let mut found: Vec<String> = Vec::new();
    for (phrase, tag) in tables.iter().flat_map(|t| t.iter()) {
        let parts: Vec<&str> = phrase.split(' ').collect();
        let said = words
            .windows(parts.len())
            .any(|w| w.iter().eq(parts.iter()));
        if said && !found.iter().any(|f| f == tag) {
            found.push((*tag).to_owned());
        }
    }
    found
}

/// Give each item still without a genre the best guess there is (see the
/// module docs). Items that have tags keep them as they are.
pub fn fill(items: &mut [LibraryItem]) {
    let mut by_artist: HashMap<ArtistKey, Vec<String>> = HashMap::new();
    for item in items.iter().filter(|i| !i.genres.is_empty()) {
        let Some(artist) = artist_key(item) else {
            continue;
        };
        let tags = by_artist.entry(artist).or_default();
        for genre in &item.genres {
            if !tags.contains(genre) {
                tags.push(genre.clone());
            }
        }
    }
    for item in items.iter_mut().filter(|i| i.genres.is_empty()) {
        if let Some(tags) = artist_key(item).and_then(|artist| by_artist.get(&artist)) {
            item.genres.clone_from(tags);
            continue;
        }
        let titled = item
            .album
            .as_deref()
            .map(|album| named(album, &[TITLE_GENRES]))
            .filter(|g| !g.is_empty())
            .unwrap_or_else(|| named(&item.title, &[TITLE_GENRES]));
        if !titled.is_empty() {
            item.genres = titled;
        } else if is_classical(item) {
            item.genres = vec!["classical".to_owned()];
        }
    }
}

// Missing identity is not evidence that two same-named artists are one artist.
// Keep legacy name-only rows together without letting them bridge known IDs.
#[derive(PartialEq, Eq, Hash)]
enum ArtistKey {
    Id(String),
    Name(String),
}

fn artist_key(item: &LibraryItem) -> Option<ArtistKey> {
    if let Some(id) = item
        .artist_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        Some(ArtistKey::Id(id.to_owned()))
    } else {
        item.artists
            .first()
            .map(|name| ArtistKey::Name(name.to_lowercase()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(title: &str, artist: &str, album: &str, genres: &[&str]) -> LibraryItem {
        LibraryItem {
            source_uri: format!("spotify:track:{title}"),
            title: title.into(),
            artists: vec![artist.into()],
            album: Some(album.into()),
            genres: genres.iter().map(|g| (*g).to_owned()).collect(),
            ..LibraryItem::default()
        }
    }

    fn identified_song(
        title: &str,
        artist: &str,
        id: Option<&str>,
        genres: &[&str],
    ) -> LibraryItem {
        let mut item = song(title, artist, title, genres);
        item.artist_id = id.map(str::to_owned);
        item
    }

    #[test]
    fn a_playlist_name_states_genres_in_whole_words_only() {
        assert_eq!(from_name("Late Night Jazz"), ["jazz"]);
        assert_eq!(
            from_name("Indie Rock & Hip-Hop"),
            ["hip hop", "rock", "indie"]
        );
        assert!(from_name("Rockabye baby").is_empty(), "not rock");
        assert!(from_name("Road trip").is_empty());
        assert_eq!(from_name("Blue Monday blues"), ["blues"]);
    }

    #[test]
    fn an_untagged_song_takes_its_artists_tags_then_its_titles_then_classical() {
        let mut items = vec![
            song("Sunrise", "The Quiet Ones", "Morning", &["dream pop"]),
            song("Sunset", "the quiet ones", "Evening", &[]),
            song(
                "Main Title",
                "A. Composer",
                "The Long Road (Original Motion Picture Soundtrack)",
                &[],
            ),
            song("Theme", "Trio", "Live", &[]),
            song(
                "Symphony No. 5 in C Minor, Op. 67: I. Allegro con brio",
                "Ludwig van Beethoven",
                "Beethoven: Symphonies Nos. 5 & 7",
                &[],
            ),
            song("Tagged", "Band", "Country Roads", &["folk"]),
        ];
        items[4].album_artists = vec!["Berliner Philharmoniker".into()];
        fill(&mut items);
        let tags: Vec<Vec<String>> = items.iter().map(|i| i.genres.clone()).collect();
        assert_eq!(tags[1], ["dream pop"], "the artist's other songs");
        assert_eq!(tags[2], ["soundtrack"], "the album says so");
        assert!(tags[3].is_empty(), "nothing to go on");
        assert_eq!(tags[4], ["classical"]);
        assert_eq!(tags[5], ["folk"], "a song with tags keeps them");
    }

    #[test]
    fn genre_inheritance_follows_identity_through_renames_without_crossing_namesakes() {
        let mut items = vec![
            identified_song("One", "Synthetic Namesake", Some("first"), &["classical"]),
            identified_song("Two", "Synthetic Namesake", Some("second"), &[]),
            identified_song("Three", "Synthetic Renamed", Some("first"), &[]),
            identified_song("Four", "Synthetic Namesake", None, &["folk"]),
            identified_song("Five", "synthetic namesake", None, &[]),
            identified_song("Six", "Synthetic Namesake", Some("  "), &[]),
            identified_song("Seven", "Synthetic Namesake", Some(" first "), &[]),
        ];
        fill(&mut items);
        assert_eq!(items[0].genres, ["classical"]);
        assert!(
            items[1].genres.is_empty(),
            "another identity supplies no genre evidence"
        );
        assert_eq!(
            items[2].genres,
            ["classical"],
            "a name change retains the artist's tags"
        );
        assert_eq!(items[3].genres, ["folk"], "observed tags stay unchanged");
        assert_eq!(
            items[4].genres,
            ["folk"],
            "legacy rows still inherit by name"
        );
        assert_eq!(items[5].genres, ["folk"], "a blank ID is still unknown");
        assert_eq!(
            items[6].genres,
            ["classical"],
            "identity normalization matches song keys"
        );
    }

    #[test]
    fn missing_identity_cannot_supply_or_receive_an_identified_artists_tags() {
        let mut items = vec![
            identified_song("One", "Synthetic Namesake", None, &["folk"]),
            identified_song("Two", "Synthetic Namesake", Some("first"), &[]),
            identified_song("Three", "Synthetic Namesake", Some("second"), &["metal"]),
            identified_song("Four", "Synthetic Namesake", Some("third"), &[]),
            identified_song("Five", "Synthetic Other", Some("other"), &["jazz"]),
            identified_song("Six", "Synthetic Other", None, &[]),
        ];
        fill(&mut items);
        assert_eq!(items[0].genres, ["folk"]);
        assert!(items[1].genres.is_empty());
        assert_eq!(items[2].genres, ["metal"]);
        assert!(items[3].genres.is_empty());
        assert!(
            items[5].genres.is_empty(),
            "a shared name cannot establish an unknown ID"
        );
    }

    #[test]
    fn one_artist_unions_observed_tags_even_without_a_display_name() {
        let mut items = vec![
            identified_song("One", "Synthetic Old Name", Some("artist"), &["jazz"]),
            identified_song(
                "Two",
                "Synthetic New Name",
                Some("artist"),
                &["jazz", "bossa nova"],
            ),
            identified_song("Three", "", Some("artist"), &[]),
        ];
        items[2].artists.clear();
        fill(&mut items);
        assert_eq!(items[0].genres, ["jazz"], "observed tags are not replaced");
        assert_eq!(items[2].genres, ["jazz", "bossa nova"]);
    }

    #[test]
    fn cached_namesakes_keep_classification_strict_steering_and_avoids_independent() {
        use crate::cache::{apply_library_read, works_from_store};
        use crate::dj::{DjConfig, PickContext, Rng, pick_next};
        use crate::prefs::{Preferences, Taste};
        use crate::steer::{DjConstraints, Moods, Steer};
        use fsonos_core::store::MemStore;

        let mut items = vec![
            identified_song("First", "Synthetic Namesake", Some("first"), &["classical"]),
            identified_song("Second", "Synthetic Namesake", Some("second"), &[]),
        ];
        fill(&mut items);
        let mut store = MemStore::default();
        apply_library_read(&mut store, &items).unwrap();
        let pool = works_from_store(&store).unwrap();
        assert!(pool.work_of(&items[0].source_uri).unwrap().is_classical());
        let second = pool.work_of(&items[1].source_uri).unwrap();
        assert!(
            !second.is_classical(),
            "a namesake's genre must not regroup a song as classical"
        );
        assert_eq!(second.composer_key(), "spotify:artist:second");

        for (include, expected) in [(true, &items[0].source_uri), (false, &items[1].source_uri)] {
            let steer = Steer {
                mood: None,
                constraints: DjConstraints {
                    include_genres: if include {
                        vec!["classical".into()]
                    } else {
                        Vec::new()
                    },
                    exclude_genres: if include {
                        Vec::new()
                    } else {
                        vec!["classical".into()]
                    },
                    strict: true,
                    ..DjConstraints::default()
                },
            };
            let picked = pick_next(
                &pool,
                &PickContext {
                    steer: Some(&steer),
                    ..PickContext::default()
                },
                &DjConfig::default(),
                &mut Rng::new(7),
            )
            .unwrap();
            assert_eq!(&picked.movements[0].track.source_uri, expected);
        }

        let pool = pool.with_preferences(
            Preferences {
                strict_avoids: true,
                avoid: Taste {
                    genres: vec!["classical".into()],
                    ..Taste::default()
                },
                ..Preferences::default()
            },
            &Moods::default(),
        );
        let picked = pick_next(
            &pool,
            &PickContext::default(),
            &DjConfig::default(),
            &mut Rng::new(7),
        )
        .unwrap();
        assert_eq!(picked.movements[0].track.source_uri, items[1].source_uri);
    }
}
