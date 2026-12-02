use super::*;
use serde_json::json;

fn request() -> CreateSonosPlaylistRequest {
    CreateSonosPlaylistRequest {
        zone: " Studio@S2 ".into(),
        title: " Evening & friends ".into(),
        tracks: vec![QueueTrackInput {
            source_uri: "https://open.spotify.com/track/0000000000000000000001?si=fixture".into(),
            title: Some(" First & last ".into()),
        }],
    }
}

#[test]
fn creation_normalizes_links_and_keeps_ordered_repeated_occurrences() {
    let mut req = request();
    req.tracks.push(QueueTrackInput {
        source_uri: "spotify:episode:0000000000000000000002".into(),
        title: None,
    });
    req.tracks.push(req.tracks[0].clone());
    let req = req.normalized().unwrap();
    assert_eq!(req.zone, "Studio@S2");
    assert_eq!(req.title, "Evening & friends");
    assert_eq!(req.tracks[0], req.tracks[2]);
    assert_eq!(
        req.tracks[0].source_uri,
        "spotify:track:0000000000000000000001"
    );
    assert_eq!(req.tracks[0].title.as_deref(), Some("First & last"));
    assert_eq!(
        req.tracks[1].source_uri,
        "spotify:episode:0000000000000000000002"
    );
}

#[test]
fn creation_requires_a_bounded_title_and_complete_concrete_selection() {
    for title in ["".into(), " \t ".into(), "a\nb".into(), "é".repeat(512)] {
        assert!(
            CreateSonosPlaylistRequest { title, ..request() }
                .validate()
                .is_err()
        );
    }
    for count in 0..=11 {
        let mut req = request();
        req.tracks = vec![req.tracks[0].clone(); count];
        assert_eq!(req.validate().is_ok(), (1..=10).contains(&count));
    }
    for uri in [
        "spotify:album:0000000000000000000001",
        "spotify:artist:0000000000000000000001",
        "spotify:show:0000000000000000000001",
        "spotify:track:short",
        "https://example.invalid/music.mp3",
    ] {
        let mut req = request();
        req.tracks.push(QueueTrackInput {
            source_uri: uri.into(),
            title: None,
        });
        assert!(req.validate().is_err(), "{uri}");
    }
}

#[test]
fn creation_cannot_accept_existing_ids_revisions_or_raw_renderer_metadata() {
    let body = json!({"zone":"Studio@S2", "title":"Evening", "tracks":[
        {"source_uri":"spotify:track:0000000000000000000001"}
    ]});
    serde_json::from_value::<CreateSonosPlaylistRequest>(body.clone())
        .unwrap()
        .validate()
        .unwrap();
    for field in [
        "playlist",
        "expected_revision",
        "overwrite",
        "host",
        "metadata",
    ] {
        let mut extra = body.clone();
        extra[field] = json!("untrusted");
        assert!(serde_json::from_value::<CreateSonosPlaylistRequest>(extra).is_err());
    }
    for field in ["metadata", "uri", "sid"] {
        let mut extra = body.clone();
        extra["tracks"][0][field] = json!("untrusted");
        assert!(serde_json::from_value::<CreateSonosPlaylistRequest>(extra).is_err());
    }
}
