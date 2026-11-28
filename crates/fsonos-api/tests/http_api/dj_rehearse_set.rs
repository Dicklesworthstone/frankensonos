//! Read-only room-set planning keeps every physical group and partial result.
use super::*;
use fsonos_api::dj::{DjEngine, DjMoodsDto, DjSpeakers, DjStatusDto, DjSteer};
use fsonos_api::plan::DjAction;
use fsonos_api::surface::dj_rehearse::{DjRehearsal, DjRehearsalDto, DjRehearsalSummaryDto};
use fsonos_api::surface::dj_rehearse_set::DjRehearsalResult;
use fsonos_api::{ErrorCode, Failure, OutcomeDto};
use fsonos_core::clock::Clock;
use fsonos_core::playback::PlayerPlayback;
use fsonos_core::store::{MemStore, Store};

struct Preview;
impl DjEngine for Preview {
    fn act(
        &self,
        _: DjSpeakers<'_>,
        _: &mut dyn Store,
        _: DjAction,
        _: &dyn Clock,
    ) -> Result<OutcomeDto, Failure> {
        panic!("read-only preview")
    }
    fn steer(
        &self,
        _: DjSpeakers<'_>,
        _: &mut dyn Store,
        _: &DjSteer,
        _: &dyn Clock,
    ) -> Result<OutcomeDto, Failure> {
        panic!("read-only preview")
    }
    fn status(
        &self,
        _: DjSpeakers<'_>,
        _: &dyn Store,
        _: Option<u32>,
        _: &dyn Clock,
    ) -> Result<DjStatusDto, Failure> {
        panic!("read-only preview")
    }
    fn moods(
        &self,
        _: Option<DjSpeakers<'_>>,
        _: &dyn Store,
        _: &dyn Clock,
    ) -> Result<DjMoodsDto, Failure> {
        panic!("read-only preview")
    }
    fn feeds(&self, _: &PlayerId) -> bool {
        false
    }
    fn on_playback(&self, _: DjSpeakers<'_>, _: &mut dyn Store, _: &PlayerPlayback, _: &dyn Clock) {
        panic!("read-only preview")
    }
    fn rehearse_set(
        &self,
        groups: &[DjSpeakers<'_>],
        _: &dyn Store,
        request: &DjRehearsal,
        _: &dyn Clock,
    ) -> Vec<DjRehearsalResult> {
        assert_eq!(groups.len(), 2, "the two grouped rooms appear only once");
        assert!(
            matches!(&request.steer, fsonos_api::surface::dj_rehearse::RehearsalSteering::Fixed(_, c) if c.strict)
        );
        groups
            .iter()
            .map(|at| {
                if at.coordinator.0 == "RINCON_STUDY" {
                    DjRehearsalResult::failed(Failure::new(
                        ErrorCode::DjPoolEmpty,
                        "Study's strict direction has no matching music",
                    ))
                } else {
                    DjRehearsalResult {
                        error: None,
                        rehearsal: Some(DjRehearsalDto {
                            zone: "Living Room".into(),
                            from: request.start.to_rfc3339(),
                            seed: request.seed,
                            works: Vec::new(),
                            summary: DjRehearsalSummaryDto {
                                works: 0,
                                minutes: 0,
                                distinct_artists: 0,
                                explicit: 0,
                                hours: Vec::new(),
                            },
                        }),
                    }
                }
            })
            .collect()
    }
}

#[test]
fn http_room_set_rehearsal_retains_deduplicated_group_success_and_failure_without_io() {
    let dir = tempfile::tempdir().unwrap();
    let aliases = dir.path().join("aliases.toml");
    std::fs::write(
        &aliases,
        "[aliases]\nset = ['Living Room', 'Kitchen', 'Study']\n",
    )
    .unwrap();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let surface = Surface::new(
        Box::new(Canned {
            out_args: "",
            sent: sent.clone(),
        }),
        Box::new(|_| {
            let mut houses = house();
            let id = PlayerId("RINCON_STUDY".into());
            houses[0].players.push(Player {
                id: id.clone(),
                room_name: "Study".into(),
                ip: "192.0.2.12".parse().unwrap(),
                model: String::new(),
                generation: Generation::S2,
            });
            houses[0].rooms.push(Room {
                name: "Study".into(),
                primary: id.clone(),
                players: vec![id.clone()],
                missing: vec![],
                coordinator: id.clone(),
            });
            houses[0].groups.push(ZoneGroup {
                coordinator: id.clone(),
                members: vec![id],
            });
            Ok(houses)
        }),
        Policy::default(),
        Box::new(SystemClock),
    )
    .with_aliases_file(aliases)
    .with_action_log(Box::new(MemStore::default()), "http")
    .with_dj(Box::new(Preview));
    let web = WebPolicy::for_listener("127.0.0.1:0".parse().unwrap(), &[]);
    let api = Api::serve(
        fsonos_api::app(
            &Arc::new(surface),
            &fsonos_api::Identity::fixed(Client::Cli),
            &web,
        ),
        sent,
        &web,
    );
    let (status, receipt) = api.post(
        "/dj/rehearse-set",
        &json!({"zone":"set", "works":4, "constraints":{"strict":true}}),
    );
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["complete"], false);
    assert_eq!(receipt["target"], "set");
    assert_eq!(receipt["groups"].as_array().unwrap().len(), 2);
    let groups = receipt["groups"].as_array().unwrap();
    let living = groups
        .iter()
        .find(|g| g["group"]["coordinator_room"] == "Living Room")
        .unwrap();
    assert_eq!(living["group"]["members"].as_array().unwrap().len(), 2);
    assert_eq!(living["rehearsal"]["zone"], "Living Room");
    let study = groups
        .iter()
        .find(|g| g["group"]["coordinator_room"] == "Study")
        .unwrap();
    assert_eq!(study["error"]["code"], "DJ_POOL_EMPTY");
    assert_eq!(
        api.get("/rooms/resolve?target=set").1["revision"],
        receipt["revision"]
    );
    assert!(api.actions().is_empty(), "preview sends no speaker request");
    let (status, invalid) = api.post("/dj/rehearse-set", &json!({"zone":"set", "works":0}));
    assert_eq!(status, 400, "{invalid}");
    let (status, schema) = api.get("/openapi.json");
    assert_eq!(status, 200);
    assert!(schema["paths"]["/dj/rehearse-set"]["post"].is_object());
}
