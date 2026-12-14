import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
import Testing
@testable import FrankenSonosKit

private let editStudio = RoomID(household: "TEST-A", room: "Studio")
private let editHall = RoomID(household: "TEST-A", room: "Hall")
private let editDen = RoomID(household: "TEST-A", room: "Den")
private let editLibrary = RoomID(household: "TEST-B", room: "Library")
private let editZones = [
    Zone(household: "TEST-A", coordinatorRoom: "Studio", members: ["Studio", "Hall"], transportState: "playing"),
    Zone(household: "TEST-A", coordinatorRoom: "Den", members: ["Den"], transportState: "stopped"),
    Zone(household: "TEST-B", coordinatorRoom: "Library", members: ["Library"], transportState: "paused")
]

private func editSource(_ kind: String) throws -> Scene.Source {
    switch kind {
    case "queue", "queue_backup":
        return .init(kind: kind, name: nil, uri: nil, mood: nil,
            queue: .init(coordinator: "PLAYER_Studio", household: "TEST-A", updateId: 19,
                         track: 2, positionSecs: 47, playMode: .shuffleNoRepeat,
                         bootSeq: 8, total: kind == "queue_backup" ? 3 : nil,
                         crossfade: kind == "queue_backup" ? false : nil))
    case "uri": return .init(kind: kind, name: nil, uri: "https://radio.example.test/live/e\u{301}", mood: nil)
    case "favorite": return .init(kind: kind, name: "Saved radio", uri: "x-sonosapi-stream:saved-station", mood: nil)
    case "dj": return .init(kind: kind, name: nil, uri: nil, mood: "calm", direction: .init(forSecs: 91))
    case "legacy_dj": return .init(kind: "dj", name: nil, uri: nil, mood: nil)
    case "tracks":
        let track = Scene.Track(sourceUri: "spotify:track:1234567890123456789012", title: "First e\u{301}")
        return .init(kind: kind, name: nil, uri: nil, mood: nil, tracks: [track, track])
    case "sonos_playlist":
        return .init(kind: kind, name: "SQ:7", uri: nil, mood: nil,
            playlist: .init(household: "TEST-A", id: "SQ:7", title: "Saved mix"))
    case "sonos_playlist_tracks":
        let track = Scene.Track(sourceUri: "http://media.example.test/song.flac", title: "Repeated native track")
        return .init(kind: kind, name: "SQ:7", uri: nil, mood: nil,
            playlist: .init(household: "TEST-A", id: "SQ:7", title: "Saved mix"), tracks: [track, track])
    case "line_in":
        let input = try Scene.LineInReference(source: .init(player: "PLAYER_Input", room: "Hall", name: "Record player", icon: ""), household: "TEST-A")
        return .init(kind: kind, name: input.player, uri: nil, mood: nil, lineIn: input)
    default: return .init(kind: kind, name: nil, uri: nil, mood: nil)
    }
}

private func editScene(_ kind: String = "queue_backup", revision: String = "scene-v1:original") throws -> Scene {
    Scene(name: "Evening / e\u{301}", saved: 17,
        groups: [.init(coordinator: "Studio", members: ["Hall@TEST-A"], source: try editSource(kind),
                       playing: ["legacy_dj", "tv_input", "keep"].contains(kind) ? nil : false)],
        volumes: ["Studio": 21, "Hall@TEST-A": 14], mutes: ["Hall@TEST-A": false], revision: revision)
}

private func editReply<T: Encodable>(_ value: T, status: Int = 200) throws -> HTTPReply {
    let encoder = JSONEncoder(); encoder.keyEncodingStrategy = .convertToSnakeCase
    return HTTPReply(data: try encoder.encode(value), status: status)
}

private func editBody(_ request: URLRequest) throws -> [String: JSONValue] {
    try JSONDecoder().decode([String: JSONValue].self, from: request.httpBody ?? Data("{}".utf8))
}

/// Retaining `saved` copies the original source and absent play intent, as the
/// production scene contract does. Public DTOs never stand in for queue data.
private actor SceneEditingTransport: DaemonTransport {
    var stored: Scene
    var topology = editZones
    var requests: [URLRequest] = []
    var replacementPlayers: [RoomID: String] = [:]
    var matched = "room"
    var lostReply = false
    var badSource = false
    var normalizeSource = false
    var changedCrossfade = false
    var dropCrossfade = false
    var changeAtWrite = false
    var hiddenCoordinator = false
    var blocked = false
    private var holdKey: String?
    private var held: CheckedContinuation<Void, Never>?

    init(_ scene: Scene) { stored = scene }
    func replace(_ scene: Scene) { stored = scene }
    func replacePlayer(_ room: RoomID) { replacementPlayers[room] = "REPLACED_" + room.room }
    func setMatched(_ value: String) { matched = value }
    func setHiddenCoordinator() { hiddenCoordinator = true }
    func loseReply() { lostReply = true }
    func corruptSource() { badSource = true }
    func normalizeSourceReply() { normalizeSource = true }
    func changeCrossfadeReply(dropping: Bool) { changedCrossfade = true; dropCrossfade = dropping }
    func changeJustBeforeWrite() { changeAtWrite = true }
    func hold(_ method: String, _ path: String) { holdKey = method + " " + path }
    func release() { let old = held; held = nil; blocked = false; old?.resume() }
    func writes() -> [URLRequest] { requests.filter { ($0.httpMethod ?? "GET") != "GET" } }

    private func player(_ room: RoomID) -> String { replacementPlayers[room] ?? "PLAYER_" + room.room }
    private func coordinator(_ zone: Zone) -> String {
        hiddenCoordinator && zone.id == editStudio ? "PLAYER_Studio_hidden" : player(zone.id)
    }
    private func audience(_ target: String) throws -> [String: JSONValue] {
        let matches = topology.flatMap { zone in zone.members.map { (zone, RoomID(household: zone.household, room: $0)) } }
            .filter { _, room in target == room.address || target == room.room || target == player(room) }
        guard matches.count == 1, let (zone, room) = matches.first else { throw ContractError.invalid("Unknown or ambiguous scene reference") }
        func fields(_ room: RoomID) -> JSONValue {
            .object(["room": .string(room.room), "household": .string(room.household),
                     "player": .string(player(room)), "coordinator": .string(coordinator(zone))])
        }
        return ["target": .string(target), "matched": .string(matched),
            "revision": .string(String(repeating: replacementPlayers.isEmpty ? "a" : "b", count: 64)),
            "rooms": .array([fields(room)]),
            "groups": .array([.object(["household": .string(zone.household),
                "coordinator": .string(coordinator(zone)), "coordinator_room": .string(zone.coordinatorRoom),
                "members": .array(zone.members.map { fields(RoomID(household: zone.household, room: $0)) })])])]
    }

    func send(_ request: URLRequest) async throws -> HTTPReply {
        requests.append(request)
        let method = request.httpMethod ?? "GET"
        let path = request.url!.path.removingPercentEncoding ?? request.url!.path
        let response: HTTPReply
        if method == "GET" {
            if path == "/scenes" { response = try editReply([stored]) }
            else if path.hasPrefix("/scenes/") { response = try editReply(stored) }
            else if path == "/zones" { response = try editReply(topology) }
            else if path == "/rooms/resolve" {
                let target = URLComponents(url: request.url!, resolvingAgainstBaseURL: false)?.queryItems?.first { $0.name == "target" }?.value ?? ""
                response = try editReply(audience(target))
            } else if path.hasSuffix("/state"), let zone = topology.first(where: { path == "/zones/" + $0.id.address + "/state" }) {
                response = try editReply(ZoneState(zone: zone, transportState: zone.transportState, volume: 20,
                    mute: false, groupVolume: 20, track: nil, shuffle: false, repeat: "off"))
            } else { throw ContractError.invalid("Unexpected scene-edit read: " + path) }
        } else if method == "PUT", path.hasPrefix("/scenes/") {
            let body = try editBody(request)
            if changeAtWrite { stored = Scene(name: stored.name, saved: stored.saved, groups: stored.groups,
                volumes: stored.volumes, mutes: stored.mutes, revision: "scene-v1:concurrent-private-change") }
            guard body["expected_revision"] == stored.revision.map(JSONValue.string) else {
                return try editReply(APIProblem(code: "CONFIG_CHANGED", detail: "Scene changed", hint: "Read it again"), status: 409)
            }
            let definition = try DaemonClient.decode(SceneDefinition.self, from: JSONEncoder().encode(body))
            let groups = try definition.groups.map { group -> Scene.Group in
                guard group.source.kind == "saved" else { return group }
                guard let original = stored.groups.first(where: { $0.coordinator.utf8.elementsEqual((group.source.name ?? "").utf8) }) else {
                    throw ContractError.invalid("Unknown saved-source pointer")
                }
                return .init(coordinator: group.coordinator, members: group.members,
                    source: original.source, playing: group.playing ?? original.playing)
            }
            stored = Scene(name: stored.name, saved: 19, groups: groups, volumes: definition.volumes,
                mutes: definition.mutes, revision: "scene-v1:edited")
            if changedCrossfade {
                let changed = groups.map { group -> Scene.Group in
                    guard let queue = group.source.queue else { return group }
                    let source = Scene.Source(kind: group.source.kind, name: nil, uri: nil, mood: nil,
                        queue: .init(coordinator: queue.coordinator, household: queue.household,
                            updateId: queue.updateId, track: queue.track, positionSecs: queue.positionSecs,
                            playMode: queue.playMode, bootSeq: queue.bootSeq, total: queue.total,
                            crossfade: dropCrossfade ? nil : true))
                    return .init(coordinator: group.coordinator, members: group.members, source: source, playing: group.playing)
                }
                response = try editReply(Scene(name: stored.name, saved: stored.saved, groups: changed,
                    volumes: stored.volumes, mutes: stored.mutes, revision: stored.revision))
            } else if normalizeSource {
                let normalized = groups.map { group in Scene.Group(coordinator: group.coordinator, members: group.members,
                    source: .init(kind: "uri", name: nil, uri: group.source.uri?.precomposedStringWithCanonicalMapping, mood: nil), playing: group.playing) }
                response = try editReply(Scene(name: stored.name, saved: stored.saved, groups: normalized,
                    volumes: stored.volumes, mutes: stored.mutes, revision: stored.revision))
            } else if badSource {
                let wrong = groups.map { Scene.Group(coordinator: $0.coordinator, members: $0.members,
                    source: .init(kind: "uri", name: nil, uri: "https://wrong.example.test/source", mood: nil), playing: $0.playing) }
                response = try editReply(Scene(name: stored.name, saved: stored.saved, groups: wrong,
                    volumes: stored.volumes, mutes: stored.mutes, revision: stored.revision))
            } else { response = try editReply(stored) }
        } else { throw ContractError.invalid("Unexpected scene-edit write: " + method + " " + path) }
        if holdKey == method + " " + path {
            holdKey = nil; blocked = true
            await withCheckedContinuation { held = $0 }
        }
        if method != "GET" && lostReply { throw URLError(.networkConnectionLost) }
        return response
    }

    nonisolated func events(_ request: URLRequest) -> AsyncThrowingStream<EventSignal, Error> {
        AsyncThrowingStream { $0.yield(.connected) }
    }
}

private func editClient(_ transport: SceneEditingTransport) throws -> DaemonClient {
    DaemonClient(endpoint: try DaemonEndpoint("https://music.example.test"), transport: transport)
}

private func editReview(_ draft: SceneDraft, original: Scene, session: CommandReviewSession) async throws -> SceneMutationReview {
    let definition = try draft.definition(zones: editZones)
    return try await session.prepare(.save(name: draft.name, definition: definition, replacing: original))
}

private func editGate(_ transport: SceneEditingTransport) async throws {
    let deadline = ContinuousClock.now.advanced(by: .seconds(3))
    while !(await transport.blocked) {
        guard ContinuousClock.now < deadline else { throw ContractError.invalid("Scene-edit test gate was not reached") }
        try await Task.sleep(for: .milliseconds(3))
    }
}

@Test(arguments: ["queue", "queue_backup", "uri", "favorite", "dj", "legacy_dj", "tracks", "sonos_playlist", "sonos_playlist_tracks", "line_in", "tv_input", "keep"])
func nativeSceneEditingKeepsEverySavedSourceWhileChangingRoomsAndLevels(_ kind: String) async throws {
    let original = try editScene(kind), transport = SceneEditingTransport(original)
    let client = try editClient(transport), session = CommandReviewSession(client: client)
    var draft = try await client.editingDraft(for: original)
    #expect(draft.editingScene == original && draft.groups[0].source == .saved)
    #expect(draft.volumes == [editStudio: 21, editHall: 14] && draft.mutes == [editHall: false])
    draft.groups[0].members = [editDen]
    draft.volumes[editStudio] = 16; draft.volumes[editHall] = nil; draft.mutes[editDen] = true
    let review = try await editReview(draft, original: original, session: session)
    #expect(review.preview?.groups[0].source == original.groups[0].source)
    let receipt = try await session.execute(review)
    #expect(receipt.saved?.groups[0].source == original.groups[0].source)
    #expect(receipt.saved?.groups[0].playing == original.groups[0].playing)
    #expect(receipt.saved?.groups[0].members == [editDen.address])
    #expect(receipt.saved?.volumes == ["Studio": 16])
    let writes = await transport.writes()
    #expect(writes.count == 1 && writes[0].httpMethod == "PUT")
    let body = try editBody(writes[0])
    #expect(body["expected_revision"] == .string("scene-v1:original"))
    guard case .array(let groups) = body["groups"], case .object(let group) = groups[0] else { throw ClientError.unreadable }
    #expect(group["source"] == .object(["kind": .string("saved"), "name": .string("Studio")]))
    let reads = await transport.requests.filter { ($0.httpMethod ?? "GET") == "GET" }
    #expect(reads.allSatisfy { ["/scenes", "/zones", "/rooms/resolve"].contains($0.url!.path) || $0.url!.path.hasPrefix("/scenes/") })
    await #expect(throws: ContractError.self) { try await session.execute(review) }
    #expect(await transport.writes().count == 1)
}

@Test func nativeSceneEditingPreservesMemberOrderReferenceScopeAndUnspecifiedPlayback() async throws {
    let source = try editSource("legacy_dj")
    let original = Scene(name: "Order", saved: 1,
        groups: [.init(coordinator: "Studio", members: ["Den", "Hall@TEST-A"], source: source, playing: nil)],
        volumes: ["Hall@TEST-A": 18, "Den": 12], mutes: ["Studio": true], revision: "scene-v1:order")
    let transport = SceneEditingTransport(original), client = try editClient(transport)
    let draft = try await client.editingDraft(for: original)
    let definition = try draft.definition(zones: editZones)
    #expect(definition.groups == original.groups && definition.volumes == original.volumes && definition.mutes == original.mutes)
    let session = CommandReviewSession(client: client)
    let review = try await editReview(draft, original: original, session: session)
    #expect(try await session.execute(review).saved?.groups == original.groups)
}

@Test func nativeSceneEditingRemovingAnEarlierGroupDoesNotRetargetItsSavedSource() async throws {
    let source = try editSource("queue_backup")
    let original = Scene(name: "Two groups", saved: 1, groups: [
        .init(coordinator: "Studio", members: ["Hall@TEST-A"], source: source, playing: false),
        .init(coordinator: "Den", members: [], source: .init(kind: "uri", name: nil, uri: "https://radio.example.test/den", mood: nil), playing: true)
    ], volumes: ["Den": 12], mutes: [:], revision: "scene-v1:two")
    let transport = SceneEditingTransport(original), client = try editClient(transport)
    var draft = try await client.editingDraft(for: original); draft.groups.removeFirst()
    let session = CommandReviewSession(client: client)
    let review = try await editReview(draft, original: original, session: session)
    #expect(try await session.execute(review).saved?.groups == [original.groups[1]])
    guard case .array(let groups) = try editBody(await transport.writes()[0])["groups"],
          case .object(let group) = groups[0] else { throw ClientError.unreadable }
    #expect(group["source"] == .object(["kind": .string("saved"), "name": .string("Den")]))
}

@Test func nativeSceneEditingCanReplaceASourceExplicitlyAndThenChangeItsLeadingRoom() async throws {
    let original = try editScene(), transport = SceneEditingTransport(original), client = try editClient(transport)
    var draft = try await client.editingDraft(for: original)
    draft.groups[0].coordinator = editDen
    #expect(throws: ContractError.self) { try draft.definition(zones: editZones) }
    draft.groups[0].source = .uri
    draft.groups[0].value = "https://radio.example.test/new"
    draft.groups[0].playback = .paused
    let session = CommandReviewSession(client: client)
    let review = try await editReview(draft, original: original, session: session)
    let saved = try #require(try await session.execute(review).saved)
    #expect(saved.groups[0].coordinator == editDen.address)
    #expect(saved.groups[0].source.kind == "uri" && saved.groups[0].source.uri == "https://radio.example.test/new")
    #expect(saved.groups[0].playing == false)
    draft.name = "A different scene"
    #expect(throws: ContractError.self) { try draft.definition(zones: editZones) }
}

@Test(arguments: [true, false])
func nativeSceneEditingChangesFuturePlaybackWithoutReadingOrChangingCurrentMusic(_ playing: Bool) async throws {
    let original = try editScene(), transport = SceneEditingTransport(original), client = try editClient(transport)
    var draft = try await client.editingDraft(for: original)
    draft.groups[0].playback = playing ? .playing : .paused
    let session = CommandReviewSession(client: client)
    let review = try await editReview(draft, original: original, session: session)
    let receipt = try await session.execute(review)
    #expect(receipt.saved?.groups[0].playing == playing)
    #expect(await transport.writes().allSatisfy { $0.httpMethod == "PUT" && $0.url!.path.hasPrefix("/scenes/") })
}

@Test func nativeSceneEditingAcceptsABondedRoomsHiddenCurrentCoordinator() async throws {
    let original = try editScene(), transport = SceneEditingTransport(original), client = try editClient(transport)
    await transport.setHiddenCoordinator()
    let draft = try await client.editingDraft(for: original), session = CommandReviewSession(client: client)
    let review = try await editReview(draft, original: original, session: session)
    #expect(try await session.execute(review).saved?.groups[0].source == original.groups[0].source)
}

@Test(arguments: ["before_review", "before_confirmation", "before_write"])
func nativeSceneEditingRejectsAConcurrentPrivateSourceEdit(_ when: String) async throws {
    let original = try editScene(), transport = SceneEditingTransport(original), client = try editClient(transport)
    let draft = try await client.editingDraft(for: original), session = CommandReviewSession(client: client)
    let changed = try editScene(revision: "scene-v1:private-metadata-changed")
    if when == "before_review" {
        await transport.replace(changed)
        await #expect(throws: ContractError.self) { try await editReview(draft, original: original, session: session) }
    } else {
        let review = try await editReview(draft, original: original, session: session)
        if when == "before_write" { await transport.changeJustBeforeWrite() }
        else { await transport.replace(changed) }
        await #expect(throws: (any Error).self) { try await session.execute(review) }
    }
    #expect(await transport.writes().count == (when == "before_write" ? 1 : 0))
    #expect(await transport.stored.revision != "scene-v1:edited")
}

@Test(arguments: ["replaced_player", "alias", "prefix"], [true, false])
func nativeSceneEditingDoesNotRetargetAnOriginalRoom(_ change: String, _ duringConfirmation: Bool) async throws {
    let original = try editScene(), transport = SceneEditingTransport(original), client = try editClient(transport)
    let draft = try await client.editingDraft(for: original), session = CommandReviewSession(client: client)
    let review = duringConfirmation ? try await editReview(draft, original: original, session: session) : nil
    if change == "replaced_player" { await transport.replacePlayer(editStudio) }
    else { await transport.setMatched(change) }
    if let review { await #expect(throws: ContractError.self) { try await session.execute(review) } }
    else { await #expect(throws: ContractError.self) { try await editReview(draft, original: original, session: session) } }
    #expect(await transport.writes().isEmpty)
}

@Test func nativeSceneEditingDoesNotAcceptAUnicodeEquivalentDifferentResource() async throws {
    let original = try editScene("uri"), transport = SceneEditingTransport(original), client = try editClient(transport)
    let draft = try await client.editingDraft(for: original), session = CommandReviewSession(client: client)
    let review = try await editReview(draft, original: original, session: session)
    await transport.normalizeSourceReply()
    do { _ = try await session.execute(review); Issue.record("A different resource URI was reported as retained") }
    catch { if case ClientError.uncertain = error {} else { Issue.record("Expected uncertain save, got \(error)") } }
    #expect(await transport.writes().count == 1)
}

@Test(arguments: [true, false])
func nativeSceneEditingRequiresTheRetainedQueuesKnownCrossfadeSetting(_ missing: Bool) async throws {
    let original = try editScene(), transport = SceneEditingTransport(original), client = try editClient(transport)
    #expect(original.groups[0].source.queue?.crossfade == false)
    let draft = try await client.editingDraft(for: original), session = CommandReviewSession(client: client)
    let review = try await editReview(draft, original: original, session: session)
    await transport.changeCrossfadeReply(dropping: missing)
    do { _ = try await session.execute(review); Issue.record("Changed or missing crossfade was reported as retained") }
    catch { if case ClientError.uncertain = error {} else { Issue.record("Expected uncertain save, got \(error)") } }
    #expect(await transport.writes().count == 1)
}

@Test(arguments: [true, false])
func nativeSceneEditingLostOrContradictoryReceiptsAreNotReplayed(_ lost: Bool) async throws {
    let original = try editScene("uri"), transport = SceneEditingTransport(original), client = try editClient(transport)
    let draft = try await client.editingDraft(for: original), session = CommandReviewSession(client: client)
    let review = try await editReview(draft, original: original, session: session)
    if lost { await transport.loseReply() } else { await transport.corruptSource() }
    do { _ = try await session.execute(review); Issue.record("An unproved edit was reported as saved") }
    catch { if case ClientError.uncertain = error {} else { Issue.record("Expected uncertain save, got \(error)") } }
    await #expect(throws: ContractError.self) { try await session.execute(review) }
    #expect(await transport.writes().count == 1)
}

@Test func nativeSceneEditingCancelledConfirmationDoesNotSendTheSave() async throws {
    let original = try editScene(), transport = SceneEditingTransport(original), client = try editClient(transport)
    let draft = try await client.editingDraft(for: original), session = CommandReviewSession(client: client)
    let review = try await editReview(draft, original: original, session: session)
    await transport.hold("GET", "/rooms/resolve")
    let pending = Task { try await session.execute(review) }
    try await editGate(transport); await session.cancel(); await transport.release()
    await #expect(throws: (any Error).self) { try await pending.value }
    #expect(await transport.writes().isEmpty)
}

@MainActor private func editScreenWait(_ condition: () -> Bool) async throws {
    let deadline = ContinuousClock.now.advanced(by: .seconds(3))
    while !condition() {
        guard ContinuousClock.now < deadline else { throw ContractError.invalid("Scene-edit screen did not settle") }
        try await Task.sleep(for: .milliseconds(5))
    }
}

@MainActor private func editScreen(_ transport: SceneEditingTransport) async throws -> RemoteModel {
    let model = try RemoteModel(client: editClient(transport))
    model.show(.scenes); model.resume()
    try await editScreenWait { model.canManageScenes && model.selectedZone != nil }
    return model
}

@Test @MainActor func nativeSceneEditingScreenKeepsEditsAcrossNavigationAndCancelledReview() async throws {
    let original = try editScene(), transport = SceneEditingTransport(original)
    let model = try await editScreen(transport); defer { model.stop() }
    model.editSceneDraft(original)
    try await editScreenWait { model.sceneComposerOpen && model.canManageScenes }
    var draft = model.sceneDraft; draft.volumes[editStudio] = 31
    model.updateSceneDraft(draft); model.closeSceneDraft(); model.openSceneDraft()
    #expect(model.sceneDraft == draft && model.sceneDraftReplacing == original)
    model.prepareSceneDraft()
    try await editScreenWait { model.sceneMutationReview != nil && model.actionPhase == .idle }
    model.cancelSceneMutationReview(); model.select(editLibrary)
    #expect(model.sceneDraft == draft)
    #expect(await transport.writes().isEmpty)
}

@Test @MainActor func nativeSceneEditingCancelledLoadPreservesTheUnsentDraft() async throws {
    let original = try editScene(), transport = SceneEditingTransport(original)
    let model = try await editScreen(transport); defer { model.stop() }
    model.beginSceneDraft()
    var draft = model.sceneDraft; draft.name = "Unsent custom scene"; draft.volumes[editDen] = 17
    model.updateSceneDraft(draft)
    await transport.hold("GET", "/rooms/resolve")
    model.editSceneDraft(original)
    try await editGate(transport); model.suspend(); await transport.release()
    try await editScreenWait { model.actionPhase == .idle }
    #expect(model.sceneDraft == draft && model.sceneDraftReplacing == nil)
    #expect(model.sceneDraftProblem == nil && model.sceneMutationResult == nil)
    #expect(await transport.writes().isEmpty)
}

@Test(arguments: [true, false]) @MainActor
func nativeSceneEditingLateSavedReceiptKeepsItsOriginalSceneAndIsSingleUse(_ suspend: Bool) async throws {
    let original = try editScene(), transport = SceneEditingTransport(original)
    let model = try await editScreen(transport); defer { model.stop() }
    model.editSceneDraft(original)
    try await editScreenWait { model.sceneComposerOpen && model.canManageScenes }
    var draft = model.sceneDraft; draft.volumes[editStudio] = 31
    model.updateSceneDraft(draft); model.prepareSceneDraft()
    try await editScreenWait { model.sceneMutationReview != nil && model.actionPhase == .idle }
    let id = try #require(model.sceneMutationReview?.id)
    await transport.hold("PUT", "/scenes/" + original.name)
    model.confirmSceneMutation(id); model.confirmSceneMutation(id)
    try await editGate(transport)
    if suspend { model.suspend() } else { model.select(editLibrary) }
    await transport.release()
    try await editScreenWait { model.sceneMutationResult != nil && model.actionPhase == .idle }
    #expect(model.sceneMutationResult?.command.name == original.name)
    #expect(model.sceneMutationResult?.kind == .confirmed)
    #expect(model.sceneMutationResult?.receipt?.saved?.volumes["Studio"] == 31)
    #expect(await transport.writes().count == 1)
}
