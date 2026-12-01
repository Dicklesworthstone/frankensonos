use super::*;
use fsonos_proto::control as soap;
use fsonos_proto::topology::get_zone_group_state;
use fsonos_sim::{SimHousehold, SimModel, SimPlayerSpec};

#[test]
fn stale_or_malformed_transport_reviews_send_no_speaker_commands() {
    let api = Api::start("", &Client::LoopbackHttp);
    for path in ["/pause", "/resume", "/next", "/previous"] {
        for (revision, expected) in [("invalid".to_string(), 422), ("0".repeat(64), 409)] {
            let (status, error) = api.post(
                path,
                &json!({ "zone": "everywhere", "expected_revision": revision }),
            );
            assert_eq!(status, expected, "{path}: {error}");
        }
    }
    assert!(api.actions().is_empty());

    let (status, rooms) = api.get("/rooms/resolve?target=everywhere");
    assert_eq!(status, 200, "{rooms}");
    let (status, paused) = api.post(
        "/pause",
        &json!({ "zone": "everywhere", "expected_revision": rooms["revision"] }),
    );
    assert_eq!(status, 200, "{paused}");
    assert_eq!(paused["changed"], true);
    assert_eq!(
        api.actions().iter().filter(|verb| *verb == "Pause").count(),
        1
    );
}

#[test]
fn reviewed_pause_skips_regrouped_speakers_and_pauses_the_unchanged_group() {
    let sim = SimHousehold::builder()
        .s2(["Kitchen", "Den", "Office"].map(|name| SimPlayerSpec::new(name, SimModel::One)))
        .spawn()
        .unwrap();
    let lan = sim.lan();
    let kitchen = sim.player("Kitchen").unwrap();
    let mut house = HouseholdState::default();
    house.apply_topology(&get_zone_group_state(&lan, kitchen.ip).unwrap());
    let surface = Arc::new(Surface::new(
        Box::new(sim.lan()),
        Box::new(move |_| Ok(vec![house.clone()])),
        Policy::default(),
        Box::new(SystemClock),
    ));
    let web = WebPolicy::for_listener("127.0.0.1:0".parse().unwrap(), &[]);
    let app = fsonos_api::app(
        &surface,
        &fsonos_api::Identity::fixed(Client::LoopbackHttp),
        &web,
    );
    let api = Api::serve(app, Arc::new(Mutex::new(Vec::new())), &web);
    let (status, started) = api.post(
        "/play",
        &json!({"zone":"everywhere", "source_uri":"x-rincon-mp3radio://stream.example.invalid/review"}),
    );
    assert_eq!(status, 200, "{started}");
    let (status, review) = api.get("/rooms/resolve?target=everywhere");
    assert_eq!(status, 200, "{review}");
    assert_eq!(review["groups"].as_array().unwrap().len(), 3);

    // The admitted inventory still matches the revision. Live speakers now
    // disagree with it: Den plays with Kitchen, while Office is unchanged.
    soap::join_group(
        &lan,
        sim.player("Den").unwrap().ip,
        &PlayerId(kitchen.uuid.clone()),
    )
    .unwrap();
    let start = sim.soap_log().len();
    let (status, result) = api.post(
        "/pause",
        &json!({"zone":"everywhere", "expected_revision":review["revision"]}),
    );
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["batch"]["complete"], false);
    assert_eq!(result["batch"]["results"].as_array().unwrap().len(), 3);
    let calls = sim.soap_log();
    let paused: Vec<_> = calls[start..]
        .iter()
        .filter(|call| call.action == "Pause")
        .map(|call| call.room.as_str())
        .collect();
    assert_eq!(paused, ["Office"]);
}
