//! A TV scene always selects the input on the named physical coordinator.

use super::{SceneSourceDto, scene_room};
use crate::{Failure, Surface};
use fsonos_core::{
    HouseholdState,
    scenes::{SceneSource, TvInputReference},
};

pub(super) fn validate(source: &SceneSourceDto, playing: Option<bool>) -> Result<(), Failure> {
    if source.name.is_some()
        || source.uri.is_some()
        || source.mood.is_some()
        || source.direction.is_some()
        || source.queue.is_some()
        || source.playlist.is_some()
        || source.line_in.is_some()
        || source.tracks.is_some()
        || source.selection.is_some()
    {
        return Err(Failure::invalid(
            "a tv_input scene source takes only its kind; the coordinator owns the input",
        ));
    }
    playback(playing)
}

pub(super) fn playback(playing: Option<bool>) -> Result<(), Failure> {
    if playing == Some(false) {
        return Err(Failure::invalid(
            "TV audio follows the connected TV signal; omit playing for a tv_input scene",
        ));
    }
    Ok(())
}

pub(super) fn resolve(
    surface: &Surface,
    households: &[HouseholdState],
    coordinator: &str,
) -> Result<SceneSource, Failure> {
    let (_, lead) = scene_room(households, coordinator)?;
    let input = TvInputReference::capture(&*surface.transport, households, &lead.primary)?;
    Ok(SceneSource::TvInput { input })
}
