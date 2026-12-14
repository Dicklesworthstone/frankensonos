import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
import Testing
@testable import FrankenSonosKit

private let creationFirstURI = "spotify:track:0000000000000000000001"
private let creationSecondURI = "spotify:track:0000000000000000000002"
private let creationPlaylistURI = "spotify:playlist:0000000000000000000003"

private func creationZone(_ household: String = "TEST-A", coordinator: String = "Studio") -> Zone {
    Zone(household: household, coordinatorRoom: coordinator, members: ["Studio", "Hall"], transportState: "playing")
}

private func creationJSON<T: Encodable>(_ value: T, status: Int = 200) throws -> HTTPReply {
    let encoder = JSONEncoder(); encoder.keyEncodingStrategy = .convertToSnakeCase
    return HTTPReply(data: try encoder.encode(value), status: status)
}

private func creationString(_ value: JSONValue?) -> String? {
    if case .string(let text) = value { return text }; return nil
}

/// Real native client, selection, review and workflow code with a controlled
/// daemon transport. No Spotify account or speaker is used by these fixtures.
private actor PlaylistCreationTransport: DaemonTransport {
    let house = ReviewTransport()
    var requests: [URLRequest] = []
    var sourceReads: [String] = []
    var topology = [creationZone(), creationZone("TEST-B")]
    var catalogs = ["TEST-A": [SonosPlaylist(id: "SQ:7", title: "Evening", artUri: nil)], "TEST-B": []]
    var firstTitle = "First", secondTitle = "Second"
    var firstURI = creationFirstURI
    var logged = true
    var fault: String?
    var failedRead: String?
    var blocked = false
    private var holdKey: String?
    private var waiter: CheckedContinuation<Void, Never>?

    func writes() -> [URLRequest] { requests.filter { $0.httpMethod == "POST" } }
    func titles(_ first: String, _ second: String) { firstTitle = first; secondTitle = second }
    func source(_ uri: String) { firstURI = uri }
    func catalog(_ values: [SonosPlaylist], in household: String = "TEST-A") { catalogs[household] = values }
    func regroup(_ values: [Zone]) { topology = values }
    func setLogged(_ value: Bool) { logged = value }
    func respondWith(_ value: String?) { fault = value }
    func fail(_ path: String?) { failedRead = path }
    func hold(_ method: String, _ path: String) { holdKey = method + " " + path }
    func release() { blocked = false; let held = waiter; waiter = nil; held?.resume() }

    func send(_ request: URLRequest) async throws -> HTTPReply {
        requests.append(request)
        let path = request.url!.path, method = request.httpMethod ?? "GET"
        let query = URLComponents(url: request.url!, resolvingAgainstBaseURL: false)?.queryItems ?? []
        let reply: HTTPReply
        if method == "GET" {
            if failedRead == path { throw URLError(.cannotConnectToHost) }
            switch path {
            case "/zones": reply = try creationJSON(topology)
            case "/sonos/playlists":
                let address = query.first(where: { $0.name == "zone" })?.value ?? ""
                reply = try creationJSON(catalogs[address.hasSuffix("@TEST-B") ? "TEST-B" : "TEST-A"] ?? [])
            case "/library/browse":
                if query.first(where: { $0.name == "kind" })?.value == "albums" {
                    reply = try creationJSON(["kind": JSONValue.string("albums"), "coverage": .string("cached"),
                        "revision": .string("albums"), "total": .integer(0), "offset": .integer(0),
                        "limit": .integer(50), "items": .array([])])
                } else {
                    sourceReads.append(path)
                    reply = try creationJSON(["kind": JSONValue.string("tracks"), "coverage": .string("cached"),
                        "revision": .string("tracks"), "total": .integer(1), "offset": .integer(0), "limit": .integer(50),
                        "items": .array([.object(["kind": .string("track"), "source_uri": .string(firstURI),
                            "title": .string(firstTitle), "explicit": .bool(false)])])])
                }
            case "/library/playlist":
                sourceReads.append(path)
                reply = try creationJSON(["playlist_uri": JSONValue.string(creationPlaylistURI), "name": .string("Favorites"),
                    "q": .string(""), "coverage": .string("complete"), "fetched_at": .integer(5),
                    "source_total": .integer(1), "examined": .integer(1), "cached_total": .integer(1),
                    "total": .integer(1), "offset": .integer(0), "limit": .integer(50), "revision": .string("playlist"),
                    "items": .array([.object(["position": .integer(1), "source_uri": .string(creationSecondURI),
                        "title": .string(secondTitle), "subtitle": .string("Artist"), "explicit": .bool(false)])])])
            default: reply = try await house.send(request)
            }
        } else {
            guard path == "/sonos/playlists/create" else { throw ContractError.invalid("Unexpected playlist creation write: \(path)") }
            let fields = try JSONDecoder().decode([String: JSONValue].self, from: request.httpBody ?? Data())
            let household = creationString(fields["zone"])?.hasSuffix("@TEST-B") == true ? "TEST-B" : "TEST-A"
            let title = creationString(fields["title"]) ?? ""
            guard case .array(let tracks) = fields["tracks"] else { throw ClientError.unreadable }
            let sources = tracks.map { track -> JSONValue in
                guard case .object(let fields) = track else { return .null }; return fields["source_uri"] ?? .null
            }
            let titles = tracks.map { track -> JSONValue in
                guard case .object(let fields) = track else { return .null }
                // Normalize request metadata, including the XML round trip,
                // instead of accepting a client-side title by echoing it.
                let title = (creationString(fields["title"]) ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
                let bounded = String(String.UnicodeScalarView(title.unicodeScalars.prefix(256)))
                    .replacingOccurrences(of: "\r\n", with: "\n").replacingOccurrences(of: "\r", with: "\n")
                return bounded.isEmpty ? fields["source_uri"] ?? .null : .string(bounded)
            }
            catalogs[household, default: []].append(SonosPlaylist(id: "SQ:8", title: title, artUri: nil))
            var body: [String: JSONValue] = ["done": .string("Created selected playlist"),
                "zone": .string(topology.first(where: { $0.household == household })?.coordinatorRoom ?? "Studio"),
                "playlist": .object(["id": .string("SQ:8"), "title": .string(title)]),
                "revision": .string("created-2"), "total": .integer(Int64(tracks.count)),
                "source_uris": .array(sources), "titles": .array(titles), "logged": .bool(logged)]
            switch fault {
            case "wrongRoom": body["zone"] = .string("Hall")
            case "oldID": body["playlist"] = .object(["id": .string("SQ:7"), "title": .string(title)])
            case "wrongTitle": body["playlist"] = .object(["id": .string("SQ:8"), "title": .string("Another title")])
            case "shortCount": body["total"] = .integer(1)
            case "sourceOrder": body["source_uris"] = .array([sources[1], sources[0], sources[2]])
            case "titleOrder": body["titles"] = .array([titles[1], titles[0], titles[2]])
            case "badRevision": body["revision"] = .string("bad\nrevision")
            case "missingCount": body.removeValue(forKey: "total")
            case "missingLog": body.removeValue(forKey: "logged")
            default: break
            }
            if fault == "partial" {
                reply = try creationJSON(["code": "OUTCOME_UNCERTAIN",
                    "detail": "saved playlist creation stopped with 1 of 3 selected occurrences confirmed in new playlist SQ:8; an unconfirmed write may also have applied",
                    "hint": "Inspect the exact native ID in the original household; do not repeat this batch"], status: 502)
            } else if fault == "malformed" {
                reply = HTTPReply(data: Data("{}".utf8), status: 200)
            } else { reply = try creationJSON(body) }
        }
        if holdKey == method + " " + path {
            holdKey = nil; blocked = true
            await withCheckedContinuation { waiter = $0 }
        }
        if method == "POST" && fault == "lost" { throw URLError(.networkConnectionLost) }
        if method == "POST" && fault == "cancelled" { throw CancellationError() }
        return reply
    }

    nonisolated func events(_ request: URLRequest) -> AsyncThrowingStream<EventSignal, Error> {
        AsyncThrowingStream { $0.finish() }
    }
}

private func creationWait(_ ready: @Sendable () async -> Bool) async throws {
    let end = ContinuousClock.now.advanced(by: .seconds(3))
    while !(await ready()) {
        guard ContinuousClock.now < end else { throw URLError(.timedOut) }
        try await Task.sleep(for: .milliseconds(2))
    }
}

@MainActor @Suite("Native playlist creation from selected music") struct NativePlaylistCreationTests {
    private func fixture(first: String = "First", second: String = "Second") async throws
        -> (PlaylistCreationTransport, DaemonClient, CachedTrackDraft) {
        let transport = PlaylistCreationTransport()
        await transport.titles(first, second)
        let client = DaemonClient(endpoint: try DaemonEndpoint("https://music.example.test"), transport: transport)
        let catalog = LibraryCatalogModel(client: client, searchDelay: .zero)
        defer { catalog.stop() }
        catalog.resume(); catalog.browse(.tracks)
        try await creationWait { await MainActor.run { catalog.canChoose } }
        let item = try #require(catalog.selection(for: creationFirstURI))
        var draft = CachedTrackDraft()
        try draft.add(catalog.trackChoice(item))
        try catalog.playlist.open(playlistUri: creationPlaylistURI, name: "Favorites")
        try await creationWait { await MainActor.run { catalog.playlist.canChoose } }
        let observed = try #require(catalog.playlist.observation)
        let row = try #require(observed.page.items.first)
        try draft.add(catalog.playlist.trackChoice(row, from: observed.id))
        try draft.add(draft.choices[0])
        return (transport, client, draft)
    }

    @Test(arguments: [true, false]) func createsOrderedRepeatsInEmptyOrSameTitleCatalog(_ empty: Bool) async throws {
        let (transport, client, draft) = try await fixture()
        if empty { await transport.catalog([]) }
        let session = CommandReviewSession(client: client)
        let command = try SonosPlaylistMutation.create(draft, title: " Evening ", in: creationZone())
        let review = try await session.prepare(command)
        #expect(review.trackCount == 3 && review.firstTrack == "First" && review.currentSource == nil)
        #expect(review.duplicateTitles == (empty ? 0 : 1))
        #expect(await transport.writes().isEmpty)
        let receipt = try await session.execute(review)
        #expect(receipt.changed && receipt.playlist.id == "SQ:8" && receipt.playlist.title == "Evening")
        #expect(receipt.total == 3 && receipt.revision == "created-2")
        let write = try #require(await transport.writes().first)
        let fields = try JSONDecoder().decode([String: JSONValue].self, from: #require(write.httpBody))
        #expect(write.url?.path == "/sonos/playlists/create")
        #expect(fields == ["zone": .string("Studio@TEST-A"), "title": .string("Evening"), "tracks": .array([
            .object(["source_uri": .string(creationFirstURI), "title": .string("First")]),
            .object(["source_uri": .string(creationSecondURI), "title": .string("Second")]),
            .object(["source_uri": .string(creationFirstURI), "title": .string("First")])])])
        #expect(await transport.sourceReads.filter { $0 == "/library/browse" }.count == 3)
        #expect(await transport.sourceReads.filter { $0 == "/library/playlist" }.count == 3)
        let allowed = ["/zones", "/library/browse", "/library/playlist", "/sonos/playlists", "/sonos/playlists/create"]
        #expect(await transport.requests.allSatisfy { allowed.contains($0.url!.path) })
        await #expect(throws: ContractError.self) { try await session.execute(review) }
        #expect(await transport.writes().count == 1)
    }

    @Test func cosmeticTitlesMatchDaemonNormalizationAndBlankFallback() async throws {
        let long = String(repeating: "e\u{301}", count: 200)
        let (transport, client, draft) = try await fixture(first: "\u{85} \(long) \n", second: " \u{a0}")
        let expected = String(String.UnicodeScalarView(long.unicodeScalars.prefix(256)))
        #expect(draft.choices.map(\.playlistTitle) == [expected, creationSecondURI, expected])
        let session = CommandReviewSession(client: client)
        let review = try await session.prepare(SonosPlaylistMutation.create(draft, title: "Kept", in: creationZone()))
        let receipt = try await session.execute(review)
        #expect(receipt.total == 3)
        #expect(await transport.writes().count == 1)
    }

    @Test func titleTruncationAtWhitespaceSurvivesDaemonNormalization() async throws {
        let expected = String(repeating: "A", count: 255)
        let (transport, client, draft) = try await fixture(first: expected + " B")
        #expect(draft.choices[0].playlistTitle == expected)
        let session = CommandReviewSession(client: client)
        let review = try await session.prepare(SonosPlaylistMutation.create(draft, title: "Kept", in: creationZone()))
        let receipt = try await session.execute(review)
        #expect(receipt.total == 3 && receipt.changed)
        #expect(await transport.writes().count == 1)
    }

    @Test func xmlLineEndingsKeepCreationReceiptAndReviewConsistent() async throws {
        let (transport, client, draft) = try await fixture(first: "First\r\nMovement\rSecond")
        #expect(draft.choices[0].playlistTitle == "First\nMovement\nSecond")
        let session = CommandReviewSession(client: client)
        let review = try await session.prepare(SonosPlaylistMutation.create(draft, title: "Kept", in: creationZone()))
        let receipt = try await session.execute(review)
        #expect(receipt.total == 3 && receipt.changed)
        #expect(await transport.writes().count == 1)
    }

    @Test func countBoundsAndNoLoggingFailureNeverInviteAReplay() async throws {
        let (transport, client, original) = try await fixture()
        #expect(throws: ContractError.self) {
            try SonosPlaylistMutation.create(CachedTrackDraft(), title: "Empty", in: creationZone())
        }
        var draft = original
        while draft.choices.count < CachedTrackDraft.limit { try draft.add(original.choices[0]) }
        #expect(throws: ContractError.self) { try draft.add(original.choices[0]) }
        await transport.setLogged(false)
        let session = CommandReviewSession(client: client)
        let review = try await session.prepare(SonosPlaylistMutation.create(draft, title: "Ten", in: creationZone()))
        let receipt = try await session.execute(review)
        #expect(receipt.total == 10 && !receipt.logged && receipt.detail.contains("Do not repeat"))
        #expect(await transport.writes().count == 1)
    }

    @Test(arguments: ["source", "catalog", "group"]) func changedEvidenceStopsBeforeDispatch(_ change: String) async throws {
        let (transport, client, draft) = try await fixture()
        let session = CommandReviewSession(client: client)
        let review = try await session.prepare(SonosPlaylistMutation.create(draft, title: "Kept", in: creationZone()))
        switch change {
        case "source": await transport.titles("Changed under the same cache revision", "Second")
        case "catalog": await transport.catalog([SonosPlaylist(id: "SQ:9", title: "A new entry", artUri: nil)])
        default: await transport.regroup([creationZone("TEST-B")])
        }
        await #expect(throws: (any Error).self) { try await session.execute(review) }
        #expect(await transport.writes().isEmpty)
    }

    @Test func slowSourceReadCannotReviewAChangedGroup() async throws {
        let (transport, client, draft) = try await fixture()
        let session = CommandReviewSession(client: client)
        await transport.hold("GET", "/library/playlist")
        let task = Task { try await session.prepare(SonosPlaylistMutation.create(draft, title: "Kept", in: creationZone())) }
        try await creationWait { await transport.blocked }
        await transport.regroup([creationZone(coordinator: "Hall"), creationZone("TEST-B")])
        await transport.release()
        await #expect(throws: ContractError.self) { try await task.value }
        #expect(await transport.writes().isEmpty)
    }

    @Test func sharedWriteLaneAndCancellationPreventConcurrentOrUnsentCreation() async throws {
        let (transport, client, draft) = try await fixture()
        let session = CommandReviewSession(client: client)
        let review = try await session.prepare(SonosPlaylistMutation.create(draft, title: "Kept", in: creationZone()))
        await transport.hold("GET", "/library/playlist")
        let task = Task { try await session.execute(review) }
        try await creationWait { await transport.blocked }
        await #expect(throws: ContractError.self) { try await session.execute(review) }
        await #expect(throws: ContractError.self) { try await session.prepare(.pause, in: creationZone()) }
        await session.cancel(); await transport.release()
        await #expect(throws: CancellationError.self) { try await task.value }
        #expect(await transport.writes().isEmpty)
    }

    @Test(arguments: ["lost", "cancelled", "malformed", "wrongRoom", "oldID", "wrongTitle", "shortCount",
                      "sourceOrder", "titleOrder", "badRevision", "missingCount", "missingLog"])
    func incompleteOrMismatchedReceiptsStayUncertain(_ fault: String) async throws {
        let (transport, client, draft) = try await fixture()
        let session = CommandReviewSession(client: client)
        let review = try await session.prepare(SonosPlaylistMutation.create(draft, title: "Kept", in: creationZone()))
        await transport.respondWith(fault)
        do { _ = try await session.execute(review); Issue.record("Creation was incorrectly confirmed: \(fault)") }
        catch ClientError.uncertain { }
        await #expect(throws: ContractError.self) { try await session.execute(review) }
        #expect(await transport.writes().count == 1)
    }

    @Test func partialCreationRetainsOrderAndRequiresOriginalHouseholdRecovery() async throws {
        let (transport, client, draft) = try await fixture()
        let workflow = SonosPlaylistManagementWorkflow(client: client, commands: CommandReviewSession(client: client))
        workflow.resume(); defer { workflow.stop() }
        #expect(workflow.openCreate(draft, in: creationZone()))
        workflow.editTitle("Kept"); workflow.prepare()
        try await creationWait { await MainActor.run { workflow.review != nil && workflow.phase == .idle } }
        let review = try #require(workflow.review)
        await transport.respondWith("partial"); workflow.confirm(review.id)
        try await creationWait { await MainActor.run { workflow.result != nil && !workflow.isEngaged } }
        let result = try #require(workflow.result)
        #expect(result.kind == .uncertain && workflow.needsRefresh)
        #expect(result.command.tracks == draft && result.detail.contains("1 of 3") && result.detail.contains("SQ:8"))
        workflow.confirm(review.id); workflow.dismissResult()
        #expect(workflow.result?.id == result.id)
        workflow.close(); #expect(workflow.openCreate(draft, in: creationZone("TEST-B")))
        #expect(workflow.operation == nil && workflow.result?.command.zone.household == "TEST-A")
        await transport.fail("/sonos/playlists"); workflow.checkCatalog()
        try await creationWait { await MainActor.run { workflow.problem != nil && !workflow.isEngaged } }
        #expect(workflow.needsRefresh && workflow.recovery == nil)
        await transport.fail(nil)
        await transport.regroup([creationZone(coordinator: "Hall"), creationZone("TEST-B")])
        workflow.checkCatalog()
        try await creationWait { await MainActor.run { workflow.recovery != nil && !workflow.isEngaged } }
        #expect(!workflow.needsRefresh && workflow.result?.kind == .uncertain)
        #expect(workflow.result?.command.tracks == draft)
        #expect(workflow.recovery?.target == creationZone().id)
        #expect(workflow.recovery?.detail.contains("SQ:8") == true)
        #expect(workflow.recovery?.detail.contains("do not prove") == true)
        let read = try #require(await transport.requests.last(where: { $0.url?.path == "/sonos/playlists" }))
        #expect(URLComponents(url: read.url!, resolvingAgainstBaseURL: false)?.queryItems == [URLQueryItem(name: "zone", value: "Hall@TEST-A")])
        #expect(await transport.writes().count == 1)
    }

    @Test func lateCreationReceiptSurvivesBackgroundingWithOriginalTracks() async throws {
        let (transport, client, draft) = try await fixture()
        let workflow = SonosPlaylistManagementWorkflow(client: client, commands: CommandReviewSession(client: client))
        workflow.resume(); defer { workflow.stop() }
        workflow.openCreate(draft, in: creationZone()); workflow.editTitle("Kept"); workflow.prepare()
        try await creationWait { await MainActor.run { workflow.review != nil && workflow.phase == .idle } }
        let review = try #require(workflow.review)
        await transport.hold("POST", "/sonos/playlists/create"); workflow.confirm(review.id)
        try await creationWait { await transport.blocked }
        workflow.suspend(); await transport.release()
        try await creationWait { await MainActor.run { workflow.result != nil && !workflow.isEngaged } }
        #expect(workflow.result?.kind == .confirmed && workflow.result?.receipt?.total == 3)
        #expect(workflow.result?.command.zone == creationZone() && workflow.result?.command.tracks == draft)
        #expect(await transport.writes().count == 1)
    }

    @Test func changingSelectedHouseholdRetiresNativeCreationReview() async throws {
        let (transport, client, draft) = try await fixture()
        let model = RemoteModel(client: client)
        model.resume(); model.show(.library)
        defer { model.stop() }
        try await creationWait { await MainActor.run { model.canPrepare && !model.panelLoading } }
        #expect(model.openPlaylistCreate(draft, in: creationZone()))
        let workflow = model.playlistManagement
        workflow.editTitle("Kept"); workflow.prepare()
        try await creationWait { await MainActor.run { workflow.review != nil && workflow.phase == .idle } }
        let review = try #require(workflow.review)
        #expect(!model.canPrepare && !model.canSchedule)
        model.select(RoomID(household: "TEST-B", room: "Studio"))
        try await creationWait { await MainActor.run { !workflow.isEngaged } }
        workflow.confirm(review.id)
        #expect(workflow.review == nil && !workflow.isOpen)
        #expect(!model.openPlaylistCreate(draft, in: creationZone()))
        #expect(await transport.writes().isEmpty)
    }
}
