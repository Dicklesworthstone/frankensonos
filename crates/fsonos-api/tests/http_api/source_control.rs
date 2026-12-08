//! The browser's reviewed source contract is enforced by the actual HTTP route.

use super::*;
use fsonos_proto::control as soap;
use fsonos_proto::topology::get_zone_group_state;
use fsonos_sim::{SimHousehold, SimModel, SimPlayerSpec};
use fsonos_types::TransportState;

#[test]
fn reviewed_source_http_rejects_stale_audiences_before_speaker_io() {
    const SOURCE: &str = "x-rincon-mp3radio://stream.example.invalid/reviewed.mp3";
    for s2 in [false, true] {
        let builder = SimHousehold::builder();
        let sim = if s2 {
            builder
                .s2(["Living Room", "Kitchen"].map(|name| SimPlayerSpec::new(name, SimModel::One)))
        } else {
            builder.s1(["Living Room", "Kitchen"]
                .map(|name| SimPlayerSpec::new(name, SimModel::Play5Gen1)))
        }
        .spawn()
        .unwrap();
        let lan = sim.lan();
        let lead = sim.player("Living Room").unwrap();
        soap::join_group(
            &lan,
            sim.player("Kitchen").unwrap().ip,
            &PlayerId(lead.uuid.clone()),
        )
        .unwrap();
        let mut house = HouseholdState::default();
        house.apply_topology(&get_zone_group_state(&lan, lead.ip).unwrap());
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
        let (status, resolved) = api.get("/rooms/resolve?target=Kitchen");
        assert_eq!(status, 200, "{resolved}");
        let start = sim.soap_log().len();
        let request = json!({
            "zone": "Kitchen",
            "expected_revision": "0".repeat(64),
            "mode": "play",
            "source": {"kind": "uri", "source_uri": SOURCE},
        });
        let (status, failure) = api.post("/sources/control", &request);
        assert_eq!(status, 409, "{failure}");
        assert_eq!(failure["code"], "NOT_COORDINATOR");
        assert_eq!(sim.soap_log().len(), start);

        let mut request = request;
        request["expected_revision"] = resolved["revision"].clone();
        let (status, played) = api.post("/sources/control", &request);
        assert_eq!(status, 200, "{played}");
        assert_eq!(played["changed"], true);
        let calls = sim.soap_log();
        for action in ["SetAVTransportURI", "Play"] {
            let writes: Vec<_> = calls[start..]
                .iter()
                .filter(|call| call.action == action)
                .collect();
            assert_eq!(writes.len(), 1, "{action}: {writes:?}");
            assert_eq!(writes[0].room, "Living Room");
        }
        assert_eq!(soap::get_media_info(&lan, lead.ip).unwrap().uri, SOURCE);
        assert_eq!(
            soap::get_transport_info(&lan, lead.ip).unwrap().state,
            TransportState::Playing
        );
    }
}

#[test]
fn reviewed_source_http_requires_a_revision_and_a_typed_exclusive_source() {
    let api = Api::start("", &Client::LoopbackHttp);
    for source in [
        json!({"kind":"favorite","favorite":"Morning","source_uri":"untrusted"}),
        json!({"kind":"playlist","playlist":"Evening","metadata":"untrusted"}),
        json!({"kind":"line_in","source":"RINCON_INPUT","source_uri":"untrusted"}),
        json!({"kind":"tv_input","source_uri":"untrusted"}),
    ] {
        let (status, failure) = api.post(
            "/sources/control",
            &json!({
                "zone":"Kitchen","expected_revision":"a".repeat(64),"mode":"play","source":source,
            }),
        );
        assert_eq!(status, 422, "{failure}");
        assert_eq!(failure["code"], "INVALID_ARGUMENT");
    }
    let (status, failure) = api.post(
        "/sources/control",
        &json!({
            "zone":"Kitchen","mode":"play","source":{"kind":"favorite","favorite":"Morning"},
        }),
    );
    assert_eq!(status, 422, "{failure}");
    assert!(api.actions().is_empty());
}

#[test]
fn reviewed_source_openapi_documents_modes_target_revision_and_both_receipts() {
    let api = Api::start("", &Client::LoopbackHttp);
    let (_, doc) = api.get("/openapi.json");
    let op = &doc["paths"]["/sources/control"]["post"];
    assert_eq!(op["operationId"], "control_source");
    let schema = &op["requestBody"]["content"]["application/json"]["schema"];
    let schema = schema["$ref"]
        .as_str()
        .and_then(|reference| reference.rsplit('/').next())
        .map_or(schema, |name| &doc["components"]["schemas"][name]);
    for field in ["zone", "expected_revision", "mode", "source"] {
        assert!(
            schema["required"]
                .as_array()
                .unwrap()
                .contains(&json!(field))
        );
    }
    let sources = &schema["properties"]["source"];
    let sources = sources["$ref"]
        .as_str()
        .and_then(|reference| reference.rsplit('/').next())
        .map_or(sources, |name| &doc["components"]["schemas"][name]);
    let line_in = sources["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .find(|variant| variant["properties"]["kind"]["enum"] == json!(["line_in"]))
        .unwrap();
    assert_eq!(line_in["required"], json!(["kind", "source"]));
    assert_eq!(line_in["additionalProperties"], false);
    assert_eq!(line_in["properties"]["source"]["type"], "string");
    let response = &op["responses"]["200"]["content"]["application/json"]["schema"];
    let response = response["$ref"]
        .as_str()
        .and_then(|reference| reference.rsplit('/').next())
        .map_or(response, |name| &doc["components"]["schemas"][name]);
    assert_eq!(response["oneOf"].as_array().unwrap().len(), 2);
}

#[test]
fn reviewed_line_in_http_delivers_to_each_group_and_fences_stale_reviews() {
    for s2 in [false, true] {
        let model = if s2 {
            SimModel::Play5Gen2
        } else {
            SimModel::Play5Gen1
        };
        let players = ["Living Room", "Kitchen"].map(|name| SimPlayerSpec::new(name, model));
        let builder = SimHousehold::builder();
        let sim = if s2 {
            builder.s2(players)
        } else {
            builder.s1(players)
        }
        .spawn()
        .unwrap();
        let houses = fsonos_core::inventory::survey(&sim.lan(), &[], Duration::from_millis(500))
            .unwrap()
            .households;
        let surface = Arc::new(Surface::new(
            Box::new(sim.lan()),
            Box::new(move |_| Ok(houses.clone())),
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
        let (status, resolved) = api.get("/rooms/resolve?target=all");
        assert_eq!(status, 200, "{resolved}");
        let source = &sim.player("Living Room").unwrap().uuid;
        let mut request = json!({
            "zone": "all",
            "expected_revision": resolved["revision"],
            "mode": "play",
            "source": {"kind": "line_in", "source": source}
        });
        for mode in ["next", "append"] {
            request["mode"] = json!(mode);
            let start = sim.soap_log().len();
            let (status, failure) = api.post("/sources/control", &request);
            assert_eq!(status, 422, "{failure}");
            assert_eq!(failure["code"], "INVALID_ARGUMENT");
            assert_eq!(sim.soap_log().len(), start);
        }
        request["mode"] = json!("play");
        request["expected_revision"] = json!("0".repeat(64));
        let start = sim.soap_log().len();
        let (status, failure) = api.post("/sources/control", &request);
        assert_eq!(status, 409, "{failure}");
        assert_eq!(failure["code"], "NOT_COORDINATOR");
        assert_eq!(sim.soap_log().len(), start);
        request["expected_revision"] = resolved["revision"].clone();
        let (status, played) = api.post("/sources/control", &request);
        assert_eq!(status, 200, "{played}");
        assert_eq!(played["changed"], true);
        assert_eq!(played["batch"]["complete"], true);
        assert_eq!(played["batch"]["results"].as_array().unwrap().len(), 2);
        let calls = sim.soap_log();
        for action in ["SetAVTransportURI", "Play"] {
            assert_eq!(
                calls[start..]
                    .iter()
                    .filter(|call| call.action == action)
                    .count(),
                2
            );
        }
        for room in ["Living Room", "Kitchen"] {
            let player = sim.player(room).unwrap();
            assert_eq!(
                soap::get_media_info(&sim.lan(), player.ip).unwrap().uri,
                format!("x-rincon-stream:{source}")
            );
            assert_eq!(
                soap::get_transport_info(&sim.lan(), player.ip)
                    .unwrap()
                    .state,
                TransportState::Playing
            );
        }
    }
}

#[test]
fn tv_input_selects_only_the_home_theater_player_without_play_or_queue_edits() {
    let sim = SimHousehold::builder()
        .s2([
            SimPlayerSpec::new("Theater", SimModel::Beam),
            SimPlayerSpec::new("Office", SimModel::One),
            SimPlayerSpec::new("Guest", SimModel::Beam),
        ])
        .spawn()
        .unwrap();
    let lan = sim.lan();
    let theater = sim.player("Theater").unwrap();
    let office = sim.player("Office").unwrap();
    soap::join_group(
        &lan,
        sim.player("Guest").unwrap().ip,
        &PlayerId(office.uuid.clone()),
    )
    .unwrap();
    const STREAM: &str = "x-rincon-mp3radio://example.invalid/music";
    soap::add_uri_to_queue(&lan, theater.ip, STREAM, "", false).unwrap();
    let mut house = HouseholdState::default();
    house.apply_topology(&get_zone_group_state(&lan, theater.ip).unwrap());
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
    let receipt = |room| api.post("/tv-input", &json!({"zone":room}));
    let start = sim.soap_log().len();
    assert_eq!(receipt("Guest").1["code"], "NOT_COORDINATOR");
    assert_eq!(receipt("Office").1["code"], "NOT_READY");
    let (status, audience) = api.get("/rooms/resolve?target=Theater");
    assert_eq!(status, 200);
    let mut request = json!({
        "zone":"Theater", "mode":"append", "expected_revision":audience["revision"],
        "source":{"kind":"tv_input"}
    });
    assert_eq!(api.post("/sources/control", &request).0, 422);
    request["mode"] = json!("play");
    request["expected_revision"] = json!("0".repeat(64));
    assert_eq!(api.post("/sources/control", &request).0, 409);
    request["expected_revision"] = audience["revision"].clone();
    let (status, result) = api.post("/sources/control", &request);
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["changed"], true);

    let calls = sim.soap_log();
    let writes: Vec<_> = calls[start..]
        .iter()
        .filter(|call| !call.action.starts_with("Get") && call.action != "Browse")
        .collect();
    assert_eq!(writes.len(), 1, "{writes:?}");
    let write = writes[0];
    assert_eq!(write.room, "Theater");
    assert_eq!(write.action, "SetAVTransportURI");
    let uri = format!("x-sonos-htastream:{}:spdif", theater.uuid);
    assert_eq!(
        write.args,
        vec![
            ("InstanceID".to_string(), "0".to_string()),
            ("CurrentURI".into(), uri.clone()),
            ("CurrentURIMetaData".into(), String::new()),
        ]
    );
    assert_eq!(soap::get_media_info(&lan, theater.ip).unwrap().uri, uri);
    let queue =
        fsonos_proto::content::browse_all(&lan, theater.ip, fsonos_proto::content::QUEUE).unwrap();
    assert_eq!(queue.len(), 1);
    assert_eq!(queue[0].res.as_ref().unwrap().uri, STREAM);
    assert_eq!(receipt("Theater").0, 200);
}
