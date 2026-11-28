//! Resolve a discovered physical input before storing a line-in scene.

use super::{SceneDefinition, SceneSourceDto, scene_room};
use crate::{Failure, Surface};
use fsonos_core::HouseholdState;
use fsonos_core::scenes::{LineInReference, SceneSource};
use fsonos_types::PlayerId;
use std::collections::BTreeMap;

pub(super) fn requested(source: &SceneSourceDto) -> Result<Option<PlayerId>, Failure> {
    if source.line_in.is_some() {
        return Err(Failure::invalid(
            "line-in identity is learned from the selected household; author a line_in source with the exact input player in name",
        ));
    }
    if source.kind != "line_in" {
        return Ok(None);
    }
    if source.uri.is_some()
        || source.mood.is_some()
        || source.direction.is_some()
        || source.queue.is_some()
        || source.playlist.is_some()
        || source.tracks.is_some()
        || source.selection.is_some()
    {
        return Err(Failure::invalid(
            "a line_in scene source accepts only its exact input player in name",
        ));
    }
    let player = PlayerId(
        source
            .name
            .as_deref()
            .map(str::trim)
            .unwrap_or_default()
            .into(),
    );
    fsonos_proto::audio_in::source_uri(&player).map_err(|_| {
        Failure::invalid("a line_in scene source needs its exact input player in name").with_hint(
            "Read /line-in or list_line_in for the group's room and select a discovered player.",
        )
    })?;
    Ok(Some(player))
}

pub(super) fn resolve(
    surface: &Surface,
    definition: &SceneDefinition,
    households: &[HouseholdState],
) -> Result<BTreeMap<usize, SceneSource>, Failure> {
    let mut selected = BTreeMap::new();
    for (index, group) in definition.groups.iter().enumerate() {
        let Some(source) = &group.source else {
            continue;
        };
        let Some(player) = requested(source)? else {
            continue;
        };
        let (_, lead) = scene_room(households, &group.coordinator)?;
        let input =
            LineInReference::capture(&*surface.transport, households, &lead.primary, &player)
                .map_err(Failure::from)?;
        selected.insert(index, SceneSource::LineIn { input });
    }
    Ok(selected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exact_input_is_required_and_private_bindings_cannot_be_authored() {
        let source = json!({"kind": "line_in", "name": "RINCON_SYNTHETIC_INPUT"});
        let read = |value| serde_json::from_value::<SceneSourceDto>(value).unwrap();
        assert_eq!(
            requested(&read(source.clone())).unwrap(),
            Some(PlayerId("RINCON_SYNTHETIC_INPUT".into()))
        );
        for name in ["", "input with spaces", "x-rincon-stream:input"] {
            let mut value = source.clone();
            value["name"] = json!(name);
            assert!(requested(&read(value)).is_err());
        }
        for field in ["uri", "mood", "tracks", "selection", "line_in"] {
            let mut value = source.clone();
            value[field] = match field {
                "tracks" => json!([]),
                "selection" => json!({"zone": "Study", "positions": [1], "expected_revision": "x"}),
                "line_in" => {
                    json!({"household": "foreign", "player": "input", "room": "Study", "name": "Vinyl"})
                }
                _ => json!("injected"),
            };
            assert!(requested(&read(value)).is_err(), "{field}");
        }
    }
}
