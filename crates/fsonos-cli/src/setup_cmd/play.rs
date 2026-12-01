//! Present the controller's checked audible-test result as one setup step.

pub use fsonos_api::surface::setup_play::spotify_track;
use fsonos_api::surface::setup_play::TestPlayReport;
use fsonos_core::doctor::Status;

use super::{Step, StepOutcome};

pub(super) fn outcome(result: Result<TestPlayReport, fsonos_api::Failure>) -> StepOutcome {
    match result {
        Ok(report) => {
            let mut outcome = StepOutcome::new(Step::TestPlay, report.status, report.summary);
            outcome.remedies = report.remedies;
            outcome
        }
        Err(error) => {
            let mut outcome = StepOutcome::new(Step::TestPlay, Status::Fail, error.detail);
            if !error.hint.is_empty() {
                outcome.remedies.push(error.hint);
            }
            outcome
        }
    }
}
