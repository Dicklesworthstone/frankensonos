//! `fsonos scene save|apply|list|show|rm`: the house's named states, through
//! the same surface calls as `/scenes` and the scene tools, as the house
//! policy's `cli` client. Every one goes through the daemon when one answers
//! (found as every command finds it, see `crate::remote`), so its scenes are
//! the ones listed, shown and removed, from another machine too: a scene
//! records the DJ where the daemon's DJ plays, and a DJ the scene starts is
//! the daemon's, which keeps the group's queue going. Without a daemon they
//! use the store in the data directory and survey and act right here; no DJ
//! plays to be saved, and one the scene starts plays the works it queues and
//! no more.

use anyhow::Context as _;
use clap::{Args, Subcommand};
use fsonos_api::Failure;
use fsonos_api::surface::Surface;
use fsonos_api::surface::scenes::{
    SceneApplyDto, SceneDefinition, SceneDeleteRequest, SceneDeletedDto, SceneDto, SceneGroupDto,
    SceneRecallRequest, SceneSaveRequest,
};
use fsonos_core::policy::Client;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::config::GlobalArgs;
use crate::remote::{Daemon, pct};

#[derive(Args)]
pub struct SceneArgs {
    #[command(subcommand)]
    action: SceneAction,
}

#[derive(Subcommand)]
enum SceneAction {
    /// Save the house as it is now as a scene: grouping, volumes and mutes,
    /// what each group plays (replaces a scene of that name). With --from, the
    /// scene a TOML file writes out instead. Ordinary queues save a position
    /// bookmark by default. --backup-queues retains their contents so a
    /// scene can rebuild them after edits or a speaker restart.
    Save {
        name: String,
        /// A TOML file writing the scene out: `[[groups]]` with `coordinator`,
        /// `members`, `source = { kind = "favorite", name = "…" }` (or `dj`
        /// with a `mood` and full `direction`, `sonos_playlist` with `name = "SQ:7"`,
        /// or `sonos_playlist_tracks` with that id and a revision-bound native selection,
        /// `line_in` with the discovered exact input player in `name`,
        /// `tv_input` to select TV audio on the coordinator (omit `playing`),
        /// `tracks` with an ordered 1-10 `tracks = [{ source_uri = "spotify:track:…", title = "…" }]`,
        /// a `uri`, or `keep`) and `playing`; `[volumes]` and
        /// `[mutes]` by room. To edit a captured scene without losing its
        /// source metadata or queue backup, use `kind = "saved"` with
        /// `name` equal to that saved group's coordinator and supply its
        /// exact --expected-revision. The source stays on its original room.
        #[arg(long, value_name = "FILE")]
        from: Option<PathBuf>,
        /// Back up complete ordinary queues. Recall replaces the original
        /// players' queues with these saved entries; undo cannot recover the
        /// replaced contents. Incompatible with --from.
        #[arg(long, conflicts_with = "from")]
        backup_queues: bool,
        /// Save only if this revision from scene show/list still matches.
        /// Use `absent` to create only when the name is unused.
        #[arg(long, value_name = "REVISION")]
        expected_revision: Option<String>,
    },
    /// Put the house in a scene: only the steps it needs are sent;
    /// queue bookmarks require the original unchanged queue. A queue backup
    /// rebuilds the original player's queue with its saved contents.
    /// `fsonos undo` attempts to restore prior speaker state, but cannot
    /// recover replaced queue contents. Exits 1 if a step failed.
    Apply {
        name: String,
        /// Ramp the volumes to the scene's over this long instead of at once
        /// (`10`, `10s` or `1m`; at most 60 s).
        #[arg(long, value_parser = crate::parse_fade)]
        fade: Option<u32>,
        /// Recall only this exact revision from scene show/list.
        #[arg(long, value_name = "REVISION")]
        expected_revision: Option<String>,
    },
    /// Every saved scene.
    List,
    /// A scene's groups, what each plays, and each room's volume.
    Show { name: String },
    /// Forget a scene.
    #[command(visible_alias = "remove")]
    Rm {
        name: String,
        /// Delete only this revision from scene show/list; a newer edit stays.
        #[arg(long, value_name = "REVISION")]
        expected_revision: Option<String>,
    },
}

/// The surface over the LAN and the data directory's store; it surveys only
/// when a call needs the speakers.
fn surface(global: &GlobalArgs) -> Result<Surface, Failure> {
    let dir = crate::daemon::data_dir(global)?;
    let policy = crate::daemon::policy(&dir)?;
    let surface = crate::daemon::surface(global, policy)?;
    Ok(crate::daemon::with_action_log(surface, &dir, "cli"))
}

pub fn run(global: &GlobalArgs, args: &SceneArgs) -> anyhow::Result<()> {
    let s = || surface(global);
    let cli = Client::Cli;
    match &args.action {
        SceneAction::Save {
            name,
            from,
            backup_queues,
            expected_revision,
        } => {
            let request = save_request(
                from.as_deref(),
                *backup_queues,
                expected_revision.as_deref(),
            )?;
            // Only the daemon can capture its own running DJ sessions.
            let plain_capture = from.is_none() && !*backup_queues && expected_revision.is_none();
            let scene: SceneDto = match Daemon::find(global, global.daemon)? {
                Some(daemon) if plain_capture => daemon.put(&format!("/scenes/{}", pct(name)))?,
                Some(daemon) => daemon.put_json(&format!("/scenes/{}", pct(name)), &request)?,
                None => s()?.save_scene_with(&cli, name, &request)?,
            };
            crate::emit(global.json, &scene, |scene| {
                format!("saved scene {}", show_text(scene))
            })
        }
        SceneAction::Apply {
            name,
            fade,
            expected_revision,
        } => {
            let req = SceneRecallRequest {
                fade_secs: *fade,
                expected_revision: expected_revision.clone(),
            };
            // A DJ the scene starts keeps the group's queue going only in
            // the daemon.
            let applied: SceneApplyDto = match Daemon::find(global, global.daemon)? {
                Some(daemon) => daemon.post(&format!("/scenes/{}/apply", pct(name)), &req)?,
                None => s()?.apply_scene_reviewed(&cli, name, &req)?,
            };
            crate::emit(global.json, &applied, apply_text)?;
            if applied.complete {
                Ok(())
            } else {
                anyhow::bail!(
                    "{} step(s) of scene {} failed",
                    applied.failed.len(),
                    applied.scene
                )
            }
        }
        SceneAction::List => {
            let scenes: Vec<SceneDto> = match Daemon::find(global, global.daemon)? {
                Some(daemon) => daemon.get("/scenes")?,
                None => s()?.scenes(&cli)?,
            };
            crate::emit(global.json, &scenes, |scenes| list_text(scenes))
        }
        SceneAction::Show { name } => {
            let scene: SceneDto = match Daemon::find(global, global.daemon)? {
                Some(daemon) => daemon.get(&format!("/scenes/{}", pct(name)))?,
                None => s()?.scene(&cli, name)?,
            };
            crate::emit(global.json, &scene, show_text)
        }
        SceneAction::Rm {
            name,
            expected_revision,
        } => {
            let request = SceneDeleteRequest {
                expected_revision: expected_revision.clone(),
            };
            let deleted: SceneDeletedDto = match Daemon::find(global, global.daemon)? {
                Some(daemon) if expected_revision.is_some() => {
                    daemon.delete_json(&format!("/scenes/{}", pct(name)), &request)?
                }
                Some(daemon) => daemon.delete(&format!("/scenes/{}", pct(name)))?,
                None => s()?.delete_scene_with(&cli, name, &request)?,
            };
            crate::emit(global.json, &deleted, |d| format!("{}\n", d.done))
        }
    }
}

/// Validate authored input before selecting a daemon or reading the house.
fn save_request(
    from: Option<&Path>,
    backup_queues: bool,
    expected_revision: Option<&str>,
) -> anyhow::Result<SceneSaveRequest> {
    let mut request = SceneSaveRequest {
        expected_revision: expected_revision.map(str::to_owned),
        backup_queues,
        ..SceneSaveRequest::default()
    };
    if let Some(file) = from {
        let text =
            std::fs::read_to_string(file).with_context(|| format!("read {}", file.display()))?;
        let def: SceneDefinition = toml::from_str(&text).map_err(|e| {
            Failure::invalid(format!("{}: {e}", file.display())).with_hint(
                "Write [[groups]] with a coordinator, and [volumes] and [mutes] by room.",
            )
        })?;
        // An empty body asks the daemon to capture the house instead.
        if def == SceneDefinition::default() {
            return Err(Failure::invalid(format!(
                "{} names no group, volume or mute",
                file.display()
            ))
            .with_hint("Write at least one, or drop --from to save the house as it is.")
            .into());
        }
        def.validate_sources()?;
        request.groups = def.groups;
        request.volumes = def.volumes;
        request.mutes = def.mutes;
    }
    Ok(request)
}

/// A group's rooms, what it plays, and whether it plays.
fn group_text(g: &SceneGroupDto) -> String {
    let rooms = std::iter::once(g.coordinator.as_str())
        .chain(g.members.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" + ");
    let source = &g.source;
    if source.kind == "tv_input" {
        return format!("{rooms}: TV audio");
    }
    let what = match source.kind.as_str() {
        "favorite" => format!("favorite {}", source.name.as_deref().unwrap_or("?")),
        "sonos_playlist" => source.playlist.as_ref().map_or_else(
            || "saved Sonos playlist identity unavailable; save the scene again".into(),
            fsonos_api::surface::scenes::ScenePlaylistDto::text,
        ),
        "line_in" => source.line_in.as_ref().map_or_else(
            || "saved line-in identity unavailable; save the scene again".into(),
            fsonos_api::surface::scenes::SceneLineInDto::text,
        ),
        "uri" => source.uri.clone().unwrap_or_default(),
        "tracks" | "sonos_playlist_tracks" => source
            .tracks_text()
            .unwrap_or_else(|| "ordered track selection unavailable; save the scene again".into()),
        "dj" if source.direction.is_some() => {
            let direction = source.direction.as_ref().expect("matched direction");
            if source.mood.is_none() && direction.constraints.is_empty() {
                "the DJ (automatic program; clears current steering)".into()
            } else {
                format!("the DJ ({})", direction.summary(source.mood.as_deref()))
            }
        }
        "dj" => source
            .mood
            .as_ref()
            .map_or_else(|| "the DJ".to_string(), |m| format!("the DJ ({m})")),
        "queue" | "queue_backup" => source.queue.as_ref().map_or_else(
            || "queue reference unavailable; capture the scene again".into(),
            fsonos_api::surface::scenes::SceneQueueDto::text,
        ),
        _ => "what it has".to_string(),
    };
    let state = match g.playing {
        Some(true) => "playing",
        Some(false)
            if matches!(
                source.kind.as_str(),
                "queue"
                    | "queue_backup"
                    | "sonos_playlist"
                    | "sonos_playlist_tracks"
                    | "tracks"
                    | "line_in"
            ) =>
        {
            "ready without playback"
        }
        Some(false) => "paused",
        None => "playing or not as it is",
    };
    format!("{rooms}: {what}, {state}")
}

/// `fsonos scene list`: a scene a line.
#[must_use]
pub fn list_text(scenes: &[SceneDto]) -> String {
    if scenes.is_empty() {
        return "no scenes saved yet (fsonos scene save <name>)\n".to_string();
    }
    scenes.iter().fold(String::new(), |mut out, scene| {
        let groups: Vec<String> = scene.groups.iter().map(group_text).collect();
        let _ = writeln!(out, "{}: {}", scene.name, groups.join("; "));
        out
    })
}

/// `fsonos scene show`: its groups, then its rooms' levels.
#[must_use]
pub fn show_text(scene: &SceneDto) -> String {
    let mut out = format!("{}\n", scene.name);
    if !scene.revision.is_empty() {
        let _ = writeln!(out, "  revision: {}", scene.revision);
    }
    for g in &scene.groups {
        let _ = writeln!(out, "  {}", group_text(g));
    }
    if !scene.volumes.is_empty() {
        let levels: Vec<String> = scene
            .volumes
            .iter()
            .map(|(room, level)| {
                let muted = scene.mutes.get(room).copied().unwrap_or(false);
                format!("{room} {level}{}", if muted { " (muted)" } else { "" })
            })
            .collect();
        let _ = writeln!(out, "  volumes: {}", levels.join(", "));
    }
    out
}

/// `fsonos scene apply`: what was done, each step, what failed.
#[must_use]
pub fn apply_text(applied: &SceneApplyDto) -> String {
    let mut out = format!("{}\n", applied.done);
    for step in &applied.steps {
        let _ = writeln!(out, "  {step}");
    }
    for f in &applied.failed {
        let _ = writeln!(out, "  failed: {}: {}", f.step, f.error);
    }
    for n in &applied.notes {
        let _ = writeln!(out, "  note: {}", n.detail);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cli, Command};
    use clap::{Parser, error::ErrorKind};
    use fsonos_api::surface::scenes::SceneSourceDto;
    use std::collections::BTreeMap;

    #[test]
    fn queue_backups_are_explicit_and_default_capture_remains_a_bookmark() {
        for backup in [false, true] {
            let mut args = vec!["fsonos", "scene", "save", "Evening"];
            if backup {
                args.push("--backup-queues");
            }
            let cli = Cli::try_parse_from(args).unwrap();
            let Command::Scene(SceneArgs {
                action:
                    SceneAction::Save {
                        name,
                        from,
                        backup_queues,
                        expected_revision,
                    },
            }) = cli.command
            else {
                panic!("expected a scene capture")
            };
            assert_eq!(name, "Evening");
            assert!(from.is_none());
            assert_eq!(backup_queues, backup);
            assert!(expected_revision.is_none());
        }
    }

    #[test]
    fn a_queue_backup_cannot_be_combined_with_an_authored_scene_file() {
        for flags in [
            ["--backup-queues", "--from", "evening.toml"],
            ["--from", "evening.toml", "--backup-queues"],
        ] {
            let error = Cli::try_parse_from(
                ["fsonos", "scene", "save", "Evening"]
                    .into_iter()
                    .chain(flags),
            )
            .err()
            .expect("backup capture conflicts with a scene file");
            assert_eq!(error.kind(), ErrorKind::ArgumentConflict);
        }
    }

    #[test]
    fn scene_save_and_remove_accept_a_reviewed_revision() {
        for flags in [
            vec![],
            vec!["--backup-queues"],
            vec!["--from", "evening.toml"],
        ] {
            let cli = Cli::try_parse_from(
                [
                    "fsonos",
                    "scene",
                    "save",
                    "Evening",
                    "--expected-revision",
                    "absent",
                ]
                .into_iter()
                .chain(flags),
            )
            .unwrap();
            let Command::Scene(SceneArgs {
                action:
                    SceneAction::Save {
                        expected_revision, ..
                    },
            }) = cli.command
            else {
                panic!("expected scene save");
            };
            assert_eq!(expected_revision.as_deref(), Some("absent"));
        }
        for command in ["rm", "remove"] {
            let cli = Cli::try_parse_from([
                "fsonos",
                "scene",
                command,
                "Evening",
                "--expected-revision",
                "scene-v1:reviewed",
            ])
            .unwrap();
            let Command::Scene(SceneArgs {
                action:
                    SceneAction::Rm {
                        expected_revision, ..
                    },
            }) = cli.command
            else {
                panic!("expected scene removal");
            };
            assert_eq!(expected_revision.as_deref(), Some("scene-v1:reviewed"));
        }
    }

    #[test]
    fn scene_show_exposes_the_proof_needed_for_conditional_changes() {
        let mut scene = evening();
        scene.revision = "scene-v1:reviewed".into();
        assert!(show_text(&scene).contains("revision: scene-v1:reviewed"));
    }

    fn evening() -> SceneDto {
        let source = |kind: &str| SceneSourceDto {
            kind: kind.into(),
            name: None,
            uri: None,
            mood: None,
            queue: None,
            playlist: None,
            line_in: None,
            direction: None,
            tracks: None,
            selection: None,
        };
        SceneDto {
            name: "Evening".into(),
            saved: 0,
            revision: String::new(),
            groups: vec![
                SceneGroupDto {
                    coordinator: "Kitchen".into(),
                    members: vec!["Office".into()],
                    source: SceneSourceDto {
                        mood: Some("calm".into()),
                        ..source("dj")
                    },
                    playing: Some(true),
                },
                SceneGroupDto {
                    coordinator: "Bedroom".into(),
                    members: Vec::new(),
                    source: source("keep"),
                    playing: Some(false),
                },
            ],
            volumes: BTreeMap::from([("Kitchen".into(), 30), ("Office".into(), 25)]),
            mutes: BTreeMap::from([("Office".into(), true)]),
        }
    }

    #[test]
    fn scene_text_explains_saved_dj_filters_and_relative_duration() {
        let mut scene = evening();
        scene.groups[0].source.direction = Some(fsonos_api::dj::DjDirectionDto {
            constraints: fsonos_api::dj::SteerConstraints {
                include_artists: vec!["Earth, Wind & Fire".into()],
                ..Default::default()
            },
            for_secs: Some(17),
        });
        let text = group_text(&scene.groups[0]);
        assert!(text.contains("Earth, Wind & Fire"), "{text}");
        assert!(text.contains("17 seconds on each start"), "{text}");
        scene.groups[0].source.mood = None;
        scene.groups[0].source.direction = Some(fsonos_api::dj::DjDirectionDto::default());
        assert!(group_text(&scene.groups[0]).contains("clears current steering"));
    }

    #[test]
    fn scenes_read_as_text() {
        assert_eq!(
            list_text(&[evening()]),
            "Evening: Kitchen + Office: the DJ (calm), playing; Bedroom: what it has, paused\n"
        );
        assert_eq!(
            show_text(&evening()),
            "Evening\n  Kitchen + Office: the DJ (calm), playing\n  Bedroom: what it has, \
             paused\n  volumes: Kitchen 30, Office 25 (muted)\n"
        );
        assert!(list_text(&[]).starts_with("no scenes saved yet"));
    }

    #[test]
    fn captured_queue_text_explains_occurrence_and_recall_limits() {
        let mut scene = evening();
        scene.groups[0].source = SceneSourceDto {
            kind: "queue".into(),
            name: None,
            uri: None,
            mood: None,
            direction: None,
            playlist: None,
            line_in: None,
            tracks: None,
            selection: None,
            queue: Some(fsonos_api::surface::scenes::SceneQueueDto {
                total: None,
                coordinator: "RINCON_SYNTHETIC".into(),
                household: Some("TEST-HOUSE".into()),
                update_id: 42,
                track: 3,
                position_secs: 83,
                play_mode: Some("SHUFFLE_NOREPEAT".into()),
                crossfade: None,
                boot_seq: Some(7),
            }),
        };
        scene.groups[0].playing = Some(false);
        let text = show_text(&scene);
        assert!(text.contains("original unchanged queue, track 3 at 1:23, SHUFFLE_NOREPEAT"));
        assert!(text.contains("queue contents are not saved"));
        assert!(text.contains("ready without playback"));
        assert!(!text.contains("Kitchen + Office: what it has"));
    }

    #[test]
    fn backed_up_queue_text_explains_saved_contents_and_replacement() {
        let mut scene = evening();
        scene.groups[0].source = serde_json::from_value(serde_json::json!({
            "kind": "queue_backup", "queue": {
                "coordinator": "RINCON_SYNTHETIC", "update_id": 42,
                "track": 2, "position_secs": 93, "play_mode": "NORMAL", "total": 4
            }
        }))
        .unwrap();
        scene.groups[0].playing = Some(false);
        for text in [show_text(&scene), list_text(&[scene])] {
            assert!(text.contains("saved queue backup, 4 entries, track 2 at 1:33, NORMAL"));
            assert!(text.contains("replaces the original player's current queue on recall"));
            assert!(text.contains("ready without playback"));
            assert!(!text.contains("queue contents are not saved"));
        }
    }

    #[test]
    fn ordered_track_scenes_show_duplicate_occurrences_and_silent_load_intent() {
        let mut scene = evening();
        scene.groups[0].source = serde_json::from_value(serde_json::json!({
            "kind": "tracks", "tracks": [
                {"source_uri": "spotify:track:1000000000000000000001", "title": "Opening"},
                {"source_uri": "spotify:episode:1000000000000000000002", "title": "Interlude"},
                {"source_uri": "spotify:track:1000000000000000000001", "title": "Reprise"}
            ]
        }))
        .unwrap();
        scene.groups[0].playing = Some(false);
        for text in [show_text(&scene), list_text(&[scene])] {
            assert!(text.contains("3 selected tracks in order"), "{text}");
            assert!(text.find("1. Opening").unwrap() < text.find("2. Interlude").unwrap());
            assert!(text.find("2. Interlude").unwrap() < text.find("3. Reprise").unwrap());
            assert_eq!(
                text.matches("spotify:track:1000000000000000000001").count(),
                2
            );
            assert!(text.contains("replaces the queue"));
            assert!(text.contains("ready without playback"));
        }
    }

    #[test]
    fn a_scene_file_keeps_the_exact_ordered_selection_before_discovery() {
        let file = r#"
            [[groups]]
            coordinator = "Kitchen@S1"
            playing = false
            source = { kind = "tracks", tracks = [
                { source_uri = "https://open.spotify.com/track/1000000000000000000001?si=fixture", title = "Opening" },
                { source_uri = "spotify:episode:1000000000000000000002" },
                { source_uri = "spotify:track:1000000000000000000001", title = "Reprise" }
            ] }
            [volumes]
            "Kitchen@S1" = 20
        "#;
        let definition: SceneDefinition = toml::from_str(file).unwrap();
        definition.validate_sources().unwrap();
        let source = definition.groups[0].source.as_ref().unwrap();
        let tracks = source.tracks.as_ref().unwrap();
        assert_eq!(tracks.len(), 3);
        assert_eq!(tracks[0].title.as_deref(), Some("Opening"));
        assert_eq!(tracks[2].title.as_deref(), Some("Reprise"));
        assert_eq!(definition.groups[0].playing, Some(false));
        assert_eq!(definition.volumes["Kitchen@S1"], 20);
    }

    #[test]
    fn a_scene_file_retains_a_saved_source_without_reconstructing_its_metadata() {
        let definition: SceneDefinition = toml::from_str(
            r#"
            [[groups]]
            coordinator = "Kitchen@S1"
            source = { kind = "saved", name = "Kitchen@S1" }
            [volumes]
            "Kitchen@S1" = 18
            "#,
        )
        .unwrap();
        definition.validate_sources().unwrap();
        let source = definition.groups[0].source.as_ref().unwrap();
        assert_eq!(source.kind, "saved");
        assert_eq!(source.name.as_deref(), Some("Kitchen@S1"));
        assert!(source.uri.is_none());
        assert!(source.queue.is_none());
        assert_eq!(definition.groups[0].playing, None);
        assert_eq!(definition.volumes["Kitchen@S1"], 18);
    }
}
