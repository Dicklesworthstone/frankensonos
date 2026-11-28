//! Keep private source evidence when editing an exact observed scene.

use super::{SceneDefinition, SceneSourceDto, scene_failure, scene_room};
use crate::Failure;
use fsonos_core::HouseholdState;
use fsonos_core::scenes::{self, SceneGroup, SceneSource};
use fsonos_core::store::StoredScene;
use std::collections::{BTreeMap, HashSet};

pub(super) fn requested(source: &SceneSourceDto) -> Result<Option<&str>, Failure> {
    if source.kind != "saved" {
        return Ok(None);
    }
    if source.uri.is_some()
        || source.mood.is_some()
        || source.direction.is_some()
        || source.queue.is_some()
        || source.playlist.is_some()
        || source.line_in.is_some()
        || source.tracks.is_some()
        || source.selection.is_some()
    {
        return Err(Failure::invalid(
            "a saved scene source accepts only its original group's exact coordinator in name",
        ));
    }
    let name = source.name.as_deref().filter(|name| {
        !name.trim().is_empty() && name.len() <= 1024 && !name.chars().any(char::is_control)
    });
    name.map(Some).ok_or_else(|| {
        Failure::invalid(
            "a saved scene source needs its original group's exact coordinator in name",
        )
    })
}

pub(super) fn require_revision(
    definition: &SceneDefinition,
    expected: Option<&str>,
) -> Result<(), Failure> {
    if definition.groups.iter().any(|group| {
        group
            .source
            .as_ref()
            .is_some_and(|source| source.kind == "saved")
    }) && expected.is_none_or(|revision| revision == "absent")
    {
        return Err(Failure::invalid(
            "retaining a saved source requires the exact observed scene expected_revision",
        ));
    }
    Ok(())
}

pub(super) fn resolve(
    definition: &SceneDefinition,
    observed: Option<&StoredScene>,
    households: &[HouseholdState],
) -> Result<BTreeMap<usize, SceneGroup>, Failure> {
    let mut selected = BTreeMap::new();
    let mut original = None;
    let mut used = HashSet::new();
    for (index, group) in definition.groups.iter().enumerate() {
        let Some(source) = &group.source else {
            continue;
        };
        let Some(name) = requested(source)? else {
            continue;
        };
        if original.is_none() {
            let row = observed.ok_or_else(|| {
                Failure::invalid("a saved source must refer to an existing scene being replaced")
            })?;
            original = Some(scenes::from_stored(row).map_err(scene_failure)?);
        }
        let mut matching = original
            .as_ref()
            .into_iter()
            .flat_map(|scene| &scene.groups)
            .filter(|saved| saved.coordinator == name);
        let saved = matching.next().ok_or_else(|| {
            Failure::invalid("the retained source does not name an original group in this scene")
        })?;
        if matching.next().is_some() || !used.insert(name) {
            return Err(Failure::invalid(
                "a saved source must identify one original group only once",
            ));
        }
        let (house, old) = scene_room(households, &saved.coordinator)?;
        let (destination_house, destination) = scene_room(households, &group.coordinator)?;
        if house != destination_house || old.primary != destination.primary {
            return Err(Failure::invalid(
                "a retained source must stay on its original physical scene coordinator; choose a new source to move it",
            ));
        }
        let queue = match &saved.source {
            SceneSource::Queue { queue } => Some(queue),
            SceneSource::QueueBackup { backup } => Some(&backup.reference),
            _ => None,
        };
        if let Some(queue) = queue
            && (queue.coordinator != destination.primary
                || queue
                    .household
                    .as_ref()
                    .is_some_and(|id| households[house].id.as_ref() != Some(id)))
        {
            return Err(Failure::invalid(
                "the captured queue no longer belongs to this scene coordinator and household",
            ));
        }
        selected.insert(index, saved.clone());
    }
    Ok(selected)
}

#[cfg(test)]
mod tests;
