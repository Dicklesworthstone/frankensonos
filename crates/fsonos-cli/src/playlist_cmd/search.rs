//! Search ordered occurrences in a native saved Sonos playlist.
use super::*;
use fsonos_api::surface::sonos_playlists::{SonosPlaylistSearchDto, SonosPlaylistSearchRequest};

#[derive(Debug, Args)]
pub struct PlaylistSearchArgs {
    /// Room in the playlist's household (Room@S1 or Room@S2 disambiguates names).
    zone: String,
    /// Native SQ: id, catalog number or unambiguous saved-playlist title.
    playlist: String,
    /// Title, artist or album words. Quote a multi-word query.
    query: String,
    /// Continue at the last result's next_offset, using its SQ: id and revision.
    #[arg(long, default_value_t = 0)]
    offset: u32,
    /// Maximum matches (1-100). Check next_offset even when there are no matches.
    #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u32).range(1..=100))]
    limit: u32,
    /// The preceding search result's exact revision; required for a nonzero offset.
    #[arg(long, value_name = "REVISION")]
    expected_revision: Option<String>,
}

impl PlaylistSearchArgs {
    fn request(&self) -> Result<SonosPlaylistSearchRequest, Failure> {
        let request = SonosPlaylistSearchRequest {
            zone: self.zone.clone(),
            playlist: self.playlist.clone(),
            query: self.query.clone(),
            offset: self.offset,
            limit: self.limit,
            expected_revision: self.expected_revision.clone(),
        };
        request.validate()?;
        Ok(request)
    }
}

pub fn search_playlist(global: &GlobalArgs, args: &PlaylistSearchArgs) -> anyhow::Result<()> {
    let request = args.request()?;
    let path = request.path()?;
    let found: SonosPlaylistSearchDto = if let Some(remote) = Daemon::find(global, global.daemon)? {
        remote.get(&path)?
    } else {
        let dir = daemon::data_dir(global)?;
        let surface = daemon::surface(global, daemon::policy(&dir)?)?;
        surface.sonos_playlist_search(&Client::Cli, &request)?
    };
    emit(global.json, &found, SonosPlaylistSearchDto::text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cli, Command};
    use clap::{CommandFactory, Parser};

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(
            ["fsonos", "playlist-search"]
                .into_iter()
                .chain(args.iter().copied()),
        )
    }

    #[test]
    fn initial_search_keeps_room_title_query_and_shared_bounds() {
        let cli = parse(&["Den@S1", "Evening mix", "Björk & brass", "--direct"]).unwrap();
        assert!(cli.global.direct);
        let Command::PlaylistSearch(args) = cli.command else {
            panic!("playlist-search")
        };
        let req = args.request().unwrap();
        assert_eq!(req.zone, "Den@S1");
        assert_eq!(req.playlist, "Evening mix");
        assert_eq!(req.query, "Björk & brass");
        assert_eq!(
            (req.offset, req.limit, req.expected_revision),
            (0, 50, None)
        );
        assert!(
            crate::completions::room_commands(&Cli::command())
                .iter()
                .any(|cmd| cmd == "playlist-search")
        );
    }

    #[test]
    fn continuation_binds_playlist_id_and_revision_on_the_selected_daemon() {
        let cli = parse(&[
            "Den@S2",
            "SQ:7",
            "brass",
            "--offset",
            "17",
            "--limit",
            "100",
            "--expected-revision",
            "sp1:remote",
            "--json",
            "--daemon-url",
            "http://127.0.0.1:9999",
        ])
        .unwrap();
        assert!(cli.global.json);
        assert_eq!(
            cli.global.daemon_url.as_deref(),
            Some("http://127.0.0.1:9999")
        );
        let Command::PlaylistSearch(args) = cli.command else {
            panic!("playlist-search")
        };
        let req = args.request().unwrap();
        assert_eq!(req.playlist, "SQ:7");
        assert_eq!((req.offset, req.limit), (17, 100));
        assert_eq!(req.expected_revision.as_deref(), Some("sp1:remote"));
    }

    #[test]
    fn malformed_queries_and_unbound_continuations_fail_before_daemon_discovery() {
        for values in [
            vec!["Den", "SQ:7", " "],
            vec!["Den", "SQ:7", "song", "--offset", "1"],
            vec![
                "Den",
                "Evening",
                "song",
                "--offset",
                "1",
                "--expected-revision",
                "sp1:x",
            ],
        ] {
            let Command::PlaylistSearch(args) = parse(&values).unwrap().command else {
                panic!("playlist-search")
            };
            assert!(args.request().is_err());
        }
        for limit in ["0", "101", "-1"] {
            assert!(parse(&["Den", "SQ:7", "song", "--limit", limit]).is_err());
        }
    }
}
