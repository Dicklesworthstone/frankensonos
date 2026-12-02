//! Create a saved playlist directly from selected music without staging playback.

use clap::Args;
use fsonos_api::Failure;
use fsonos_api::surface::queue::{MAX_QUEUE_TRACKS, QueueTrackInput};
use fsonos_api::surface::sonos_playlists::{CreateSonosPlaylistRequest, CreatedSonosPlaylistDto};
use fsonos_core::policy::Client;

use crate::config::GlobalArgs;
use crate::remote::Daemon;
use crate::{daemon, emit};

#[derive(Debug, Args)]
pub struct PlaylistCreateArgs {
    /// A room in the destination household; Room@S1 / Room@S2 disambiguates names.
    pub zone: String,
    /// Title of the new saved playlist. Equal titles never overwrite existing playlists.
    pub title: String,
    /// 1-10 Spotify track or episode URIs or share links, in the desired order.
    /// Repeated sources are retained; albums and playlists are not expanded.
    #[arg(required = true, num_args = 1..=MAX_QUEUE_TRACKS, value_name = "URI")]
    pub source_uris: Vec<String>,
}

impl PlaylistCreateArgs {
    fn request(&self) -> Result<CreateSonosPlaylistRequest, Failure> {
        let request = CreateSonosPlaylistRequest {
            zone: self.zone.clone(),
            title: self.title.clone(),
            tracks: self
                .source_uris
                .iter()
                .map(|source_uri| QueueTrackInput {
                    source_uri: source_uri.clone(),
                    title: None,
                })
                .collect(),
        };
        request.validate()?;
        Ok(request)
    }
}

pub fn create(global: &GlobalArgs, args: &PlaylistCreateArgs) -> anyhow::Result<()> {
    let request = args.request()?;
    let result: CreatedSonosPlaylistDto = if let Some(remote) = Daemon::find(global, global.daemon)?
    {
        remote.post("/sonos/playlists/create", &request)?
    } else {
        let dir = daemon::data_dir(global)?;
        let surface = daemon::surface(global, daemon::policy(&dir)?)?;
        daemon::with_action_log(surface, &dir, "cli")
            .create_sonos_playlist(&Client::Cli, &request)?
    };
    emit(global.json, &result, CreatedSonosPlaylistDto::text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cli, Command};
    use clap::Parser;

    #[test]
    fn parse_creation_preserves_title_order_and_remote_routing() {
        let cli = Cli::try_parse_from([
            "fsonos",
            "--json",
            "--daemon-url",
            "https://sonos.example.ts.net",
            "playlist-create",
            "Kitchen@S2",
            "Evening & friends",
            "spotify:track:0000000000000000000001",
            "spotify:episode:0000000000000000000002",
            "spotify:track:0000000000000000000001",
        ])
        .unwrap();
        assert!(cli.global.json);
        assert_eq!(
            cli.global.daemon_url.as_deref(),
            Some("https://sonos.example.ts.net")
        );
        let Command::PlaylistCreate(args) = cli.command else {
            panic!("playlist-create")
        };
        let request = args.request().unwrap();
        assert_eq!(request.title, "Evening & friends");
        assert_eq!(request.tracks.len(), 3);
        assert_eq!(request.tracks[0], request.tracks[2]);
    }

    #[test]
    fn invalid_or_empty_selections_fail_before_io() {
        for source_uris in [
            vec![],
            vec!["spotify:album:0000000000000000000001".into()],
            vec!["spotify:track:0000000000000000000001".into(); 11],
        ] {
            assert!(
                PlaylistCreateArgs {
                    zone: "Kitchen".into(),
                    title: "Mix".into(),
                    source_uris
                }
                .request()
                .is_err()
            );
        }
    }
}
