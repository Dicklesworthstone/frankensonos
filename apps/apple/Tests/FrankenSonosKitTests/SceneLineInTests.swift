import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
import Testing
@testable import FrankenSonosKit

private func inputSceneZone(_ household: String) -> Zone {
    Zone(household: household, coordinatorRoom: "Listening room", members: ["Listening room", "Hall"], transportState: "paused")
}
private let inputSceneSource = LineInSource(player: "RINCON_SYNTHETIC_BONDED_INPUT", room: "Stereo pair", name: "Turntable", icon: "4")
private func inputSceneDraft(_ household: String, playing: Bool = true) throws -> SceneDraft {
    var draft = SceneDraft(); draft.name = "Vinyl evening"
    var group = SceneGroupDraft(); group.coordinator = inputSceneZone(household).id
    group.members = [RoomID(household: household, room: "Hall")]
    group.source = .lineIn; group.value = inputSceneSource.player
    group.lineInSelection = try Scene.LineInReference(source: inputSceneSource, household: household)
    group.playback = playing ? .playing : .paused; draft.groups = [group]
    return draft
}
private func inputSceneReply<T: Encodable>(_ value: T) throws -> HTTPReply {
    let encoder = JSONEncoder(); encoder.keyEncodingStrategy = .convertToSnakeCase
    return HTTPReply(data: try encoder.encode(value), status: 200)
}
private actor InputSceneTransport: DaemonTransport {
    let household: String
    var requests: [URLRequest] = []
    var rows: [Scene] = []
    var input = inputSceneSource
    var available = true
    var regrouped = false
    var corruptReceipt = false
    var loseReceipt = false
    init(_ household: String) { self.household = household }
    var writes: [URLRequest] { requests.filter { ($0.httpMethod ?? "GET") != "GET" } }
    func change(_ field: String) {
        switch field {
        case "missing": available = false
        case "player": input = .init(player: "RINCON_DIFFERENT_INPUT", room: input.room, name: input.name, icon: input.icon)
        case "label": input = .init(player: input.player, room: input.room, name: "Another input", icon: input.icon)
        case "destination": regrouped = true
        case "receipt": corruptReceipt = true
        case "lost": loseReceipt = true
        default: break
        }
    }
    func send(_ request: URLRequest) async throws -> HTTPReply {
        requests.append(request)
        let path = request.url!.path.removingPercentEncoding ?? request.url!.path
        if request.httpMethod == "PUT" {
            #expect(path == "/scenes/Vinyl evening")
            let fields = try JSONDecoder().decode([String: JSONValue].self, from: #require(request.httpBody))
            #expect(fields["expected_revision"] == .string("absent"))
            guard case .array(let groups)? = fields["groups"], case .object(let group)? = groups.first,
                  case .object(let source)? = group["source"] else { throw ClientError.unreadable }
            #expect(source == ["kind": .string("line_in"), "name": .string(inputSceneSource.player)])
            let wire = try DaemonClient.decode(SceneDefinition.self, from: #require(request.httpBody))
            let reference = try Scene.LineInReference(source: input, household: corruptReceipt ? "DIFFERENT_HOUSE" : household)
            let saved = Scene(name: "Vinyl evening", saved: 1900000000,
                groups: wire.groups.map { .init(coordinator: $0.coordinator, members: $0.members,
                    source: .init(kind: "line_in", name: input.player, uri: nil, mood: nil, lineIn: reference), playing: $0.playing) },
                volumes: wire.volumes, mutes: wire.mutes, revision: "scene-v1:input-saved")
            rows = [saved]
            if loseReceipt { throw URLError(.networkConnectionLost) }
            return try inputSceneReply(saved)
        }
        #expect(request.httpMethod == "GET" || request.httpMethod == nil)
        switch path {
        case "/zones":
            let zone = regrouped ? Zone(household: household, coordinatorRoom: "Listening room", members: ["Listening room"], transportState: "paused") : inputSceneZone(household)
            return try inputSceneReply([zone])
        case "/scenes": return try inputSceneReply(rows)
        case "/line-in":
            let query = URLComponents(url: request.url!, resolvingAgainstBaseURL: false)?.queryItems ?? []
            #expect(query.contains(.init(name: "zone", value: inputSceneZone(household).id.address)))
            return try inputSceneReply(LineInCatalog(sources: available ? [input] : [], unavailable: []))
        default: throw ContractError.invalid("Unexpected input scene request: \(path)")
        }
    }
    nonisolated func events(_ request: URLRequest) -> AsyncThrowingStream<EventSignal, Error> {
        AsyncThrowingStream { $0.finish() }
    }
}
private func inputSceneSession(_ transport: InputSceneTransport) throws -> CommandReviewSession {
    CommandReviewSession(client: DaemonClient(endpoint: try DaemonEndpoint("https://music.example.test"), transport: transport))
}

@Suite("Physical line-in scenes")
struct SceneLineInTests {
    @Test(arguments: ["S1", "S2"], [true, false])
    func savesExactPhysicalInputOnce(household: String, playing: Bool) async throws {
        let transport = InputSceneTransport(household), session = try inputSceneSession(transport)
        let draft = try inputSceneDraft(household, playing: playing)
        let definition = try draft.definition(zones: [inputSceneZone(household)])
        let review = try await session.prepare(SceneMutation.save(name: draft.name, definition: definition, replacing: nil))
        #expect(review.preview?.groups.first?.source.lineIn?.player == inputSceneSource.player)
        #expect(review.preview?.groups.first?.playing == playing)
        #expect(await transport.writes.isEmpty)
        let result = try await session.execute(review)
        #expect(result.saved?.groups == review.preview?.groups)
        #expect(await transport.writes.count == 1)
        await #expect(throws: ContractError.self) { try await session.execute(review) }
        #expect(await transport.writes.count == 1)
    }

    @Test(arguments: ["missing", "player", "label", "destination"])
    func changedSourceOrAudienceBlocksSave(change: String) async throws {
        let transport = InputSceneTransport("S2"), session = try inputSceneSession(transport)
        let definition = try inputSceneDraft("S2").definition(zones: [inputSceneZone("S2")])
        let review = try await session.prepare(SceneMutation.save(name: "Vinyl evening", definition: definition, replacing: nil))
        await transport.change(change)
        await #expect(throws: (any Error).self) { try await session.execute(review) }
        #expect(await transport.writes.isEmpty)
    }

    @Test(arguments: ["receipt", "lost"])
    func uncertainSaveCannotBeRepeated(change: String) async throws {
        let transport = InputSceneTransport("S2"), session = try inputSceneSession(transport)
        let definition = try inputSceneDraft("S2").definition(zones: [inputSceneZone("S2")])
        let review = try await session.prepare(SceneMutation.save(name: "Vinyl evening", definition: definition, replacing: nil))
        await transport.change(change)
        do {
            _ = try await session.execute(review)
            Issue.record("A lost or contradictory scene acknowledgement must remain uncertain")
        } catch ClientError.uncertain(let detail) {
            #expect(!detail.isEmpty)
        }
        await #expect(throws: ContractError.self) { try await session.execute(review) }
        #expect(await transport.writes.count == 1)
    }

    @Test func cannotRetargetByCopyingAReferenceIntoAnotherHousehold() throws {
        var draft = try inputSceneDraft("S1")
        draft.groups[0].coordinator = inputSceneZone("S2").id
        draft.groups[0].members = []
        #expect(throws: ContractError.self) { try draft.definition(zones: [inputSceneZone("S1"), inputSceneZone("S2")]) }
        draft.groups[0].coordinator = inputSceneZone("S1").id
        draft.groups[0].lineInSelection = nil
        #expect(throws: ContractError.self) { try draft.definition(zones: [inputSceneZone("S1")]) }
    }

    @Test func validatesSavedIdentitiesAndPermitsAnUnnamedJack() throws {
        let json = #"{"kind":"line_in","name":"RINCON_SYNTHETIC_JACK","line_in":{"household":"S2","player":"RINCON_SYNTHETIC_JACK","room":"Stereo pair","name":""}}"#
        let source = try DaemonClient.decode(Scene.Source.self, from: Data(json.utf8))
        try source.validateLineIn()
        #expect(source.lineIn?.summary.contains("Stereo pair") == true)
        for bad in [json.replacingOccurrences(of: "\"name\":\"\"", with: "\"name\":17"),
                    json.replacingOccurrences(of: "\"name\":\"\"", with: "\"extra\":\"ignored\""),
                    json.replacingOccurrences(of: "\"household\":\"S2\"", with: "\"household\":\"\"")] {
            #expect(throws: (any Error).self) {
                try DaemonClient.decode(Scene.Source.self, from: Data(bad.utf8)).validateLineIn()
            }
        }
        let mixed = Scene.Source(kind: "keep", name: nil, uri: nil, mood: nil, lineIn: source.lineIn)
        let scene = Scene(name: "Invalid", saved: 1, groups: [.init(coordinator: "Room", members: [], source: mixed, playing: nil)], volumes: [:], mutes: [:])
        #expect(throws: ContractError.self) { try scene.validated() }
    }
}
