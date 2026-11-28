import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
import Testing
@testable import FrankenSonosKit

private let libraryURI = "spotify:track:0000000000000000000001"
private let playlistURI = "spotify:track:0000000000000000000002"

private actor SelectionTransport: DaemonTransport {
    let house = ReviewTransport()
    var writes: [URLRequest] = []
    var reads: [String] = []
    var replaced = false
    var wrongCount = false
    var audienceRevision = String(repeating: "a", count: 64)
    var roomSetReply: HTTPReply?
    func changeAudience() { audienceRevision = String(repeating: "b", count: 64) }
    func respondToRoomSet(_ value: String, status: Int = 200) { roomSetReply = HTTPReply(data: Data(value.utf8), status: status) }

    func replaceSource() { replaced = true }
    func shortenReceipt() { wrongCount = true }

    func send(_ request: URLRequest) async throws -> HTTPReply {
        let path = request.url!.path
        if request.httpMethod == "POST" {
            writes.append(request)
            if path == "/sources/control" {
                guard let roomSetReply else { throw URLError(.networkConnectionLost) }
                return roomSetReply
            }
            if path == "/play/tracks" { return json(#"{"done":"Playing","changed":true}"#) }
            #expect(path == "/queue/tracks")
            return json(#"{"done":"Added","zone":"Studio","first":2,"count":\#(wrongCount ? 1 : 3),"playing_queue":false}"#)
        }
        if path == "/rooms/resolve" {
            let target = URLComponents(url: request.url!, resolvingAgainstBaseURL: false)?.queryItems?.first?.value ?? ""
            let households = target == "one group" ? ["TEST-B"] : ["TEST-A", "TEST-B"]
            let groups: [[String: Any]] = households.map { household in
                let members = ["Studio", "Hall"].map { room in
                    ["household": household, "room": room, "coordinator": "\(household)-Studio", "player": "\(household)-\(room)"]
                }
                return ["household": household, "coordinator": "\(household)-Studio", "coordinator_room": "Studio", "members": members]
            }
            let rooms = households.map { ["household": $0, "room": "Hall", "coordinator": "\($0)-Studio", "player": "\($0)-Hall"] }
            return HTTPReply(data: try JSONSerialization.data(withJSONObject: ["target": target, "matched": "alias",
                "revision": audienceRevision, "rooms": rooms, "groups": groups]), status: 200)
        }
        if path == "/library/browse" {
            let query = URLComponents(url: request.url!, resolvingAgainstBaseURL: false)?.queryItems
            if query?.first(where: { $0.name == "kind" })?.value == "albums" {
                return json(#"{"kind":"albums","total":0,"offset":0,"limit":50,"items":[],"revision":"albums","coverage":"cached"}"#)
            }
            reads.append(path)
            return json(#"""
                {"kind":"tracks","total":1,"offset":0,"limit":50,"revision":"tracks","coverage":"cached",
                 "items":[{"kind":"track","source_uri":"\#(libraryURI)","title":"\#(replaced ? "Replaced" : "First")","explicit":false}]}
                """#)
        }
        if path == "/library/playlist" {
            reads.append(path)
            return json(#"""
                {"playlist_uri":"spotify:playlist:fixture","name":"Favourites","q":"","coverage":"partial","fetched_at":5,
                 "source_total":4,"examined":2,"cached_total":1,"total":1,"offset":0,"limit":50,"revision":"playlist",
                 "items":[{"position":2,"source_uri":"\#(playlistURI)","title":"Second","subtitle":"Artist","explicit":false}]}
                """#)
        }
        return try await house.send(request)
    }
    private func json(_ value: String) -> HTTPReply { HTTPReply(data: Data(value.utf8), status: 200) }
    nonisolated func events(_ request: URLRequest) -> AsyncThrowingStream<EventSignal, Error> {
        AsyncThrowingStream { $0.finish() }
    }
}

@MainActor @Suite("Ordered native library selections") struct CachedTrackSelectionTests {
    private func fixture() async throws -> (SelectionTransport, DaemonClient, CachedTrackDraft) {
        let transport = SelectionTransport()
        let client = DaemonClient(endpoint: try DaemonEndpoint("https://music.example.test"), transport: transport)
        let model = LibraryCatalogModel(client: client, searchDelay: .zero)
        defer { model.stop() }
        model.resume(); model.browse(.tracks)
        try await wait { model.canChoose }
        let row = try #require(model.selection(for: libraryURI))
        var draft = CachedTrackDraft()
        try draft.add(model.trackChoice(row))
        try model.playlist.open(playlistUri: "spotify:playlist:fixture", name: "Favourites")
        try await wait { model.playlist.canChoose }
        let observed = try #require(model.playlist.observation)
        let item = try #require(observed.page.items.first)
        try draft.add(model.playlist.trackChoice(item, from: observed.id))
        try draft.add(draft.choices[0])
        return (transport, client, draft)
    }

    private func wait(_ ready: () -> Bool) async throws {
        let end = ContinuousClock.now.advanced(by: .seconds(2))
        while !ready() {
            guard ContinuousClock.now < end else { throw URLError(.timedOut) }
            try await Task.sleep(for: .milliseconds(1))
        }
    }

    @Test func eachModeChecksTwoPagesTwiceAndSendsOneOrderedRequest() async throws {
        for action in SonosPlaylistAction.allCases {
            let (transport, client, draft) = try await fixture()
            let zone = reviewZone(), session = CommandReviewSession(client: client)
            let selection = try CachedTrackSelection(draft, in: zone, action: action)
            let review = try await session.prepare(.cachedTracks(selection), in: zone)
            #expect(await transport.writes.isEmpty)
            #expect(review.command.explanation.contains("Favourites · position 2"))
            let receipt = try await session.execute(review)
            #expect(!receipt.partial)
            await #expect(throws: ContractError.self) { try await session.execute(review) }
            let writes = await transport.writes
            #expect(writes.count == 1)
            let sent = try #require(writes.first)
            #expect(sent.url?.path == (action == .play ? "/play/tracks" : "/queue/tracks"))
            let body = try JSONDecoder().decode([String: JSONValue].self, from: #require(sent.httpBody))
            #expect(body["tracks"] == .array([
                .object(["source_uri": .string(libraryURI), "title": .string("First")]),
                .object(["source_uri": .string(playlistURI), "title": .string("Second")]),
                .object(["source_uri": .string(libraryURI), "title": .string("First")])
            ]))
            #expect(body["zone"] == .string("Studio@TEST-A"))
            #expect(body["expected_revision"] == .string("queue-r1"))
            #expect(body["next"] == (action == .play ? nil : .bool(action == .next)))
            let reads = await transport.reads
            #expect(reads.filter { $0 == "/library/browse" }.count == 3)
            #expect(reads.filter { $0 == "/library/playlist" }.count == 3)
        }
    }

    @Test func sameRevisionCannotHideChangedMusicOrDestination() async throws {
        for changeSource in [true, false] {
            let (transport, client, draft) = try await fixture()
            let session = CommandReviewSession(client: client), zone = reviewZone()
            let command = NativeCommand.cachedTracks(try CachedTrackSelection(draft, in: zone, action: .play))
            let review = try await session.prepare(command, in: zone)
            if changeSource { await transport.replaceSource() }
            else { await transport.house.setRevision("queue-r2") }
            await #expect(throws: (any Error).self) { try await session.execute(review) }
            #expect(await transport.writes.isEmpty)
        }
    }

    @Test func shortQueueReceiptStaysUncertainAndCannotBeRetried() async throws {
        let (transport, client, draft) = try await fixture()
        let session = CommandReviewSession(client: client), zone = reviewZone()
        let command = NativeCommand.cachedTracks(try CachedTrackSelection(draft, in: zone, action: .append))
        await #expect(throws: ContractError.self) { try await client.perform(command, in: zone) }
        let review = try await session.prepare(command, in: zone)
        await transport.shortenReceipt()
        do { _ = try await session.execute(review); Issue.record("Expected an uncertain insertion") }
        catch ClientError.uncertain { }
        await #expect(throws: ContractError.self) { try await session.execute(review) }
        #expect(await transport.writes.count == 1)
    }

    @Test func repeatMoveAndRemoveKeepSeparateOccurrencesWithinLimit() async throws {
        let (_, _, original) = try await fixture()
        var draft = original
        #expect(Set(draft.choices.map(\.id)).count == 3)
        draft.move(draft.choices[1].id, by: -1)
        draft.remove(draft.choices[1].id)
        #expect(draft.choices.map(\.uri) == [playlistURI, libraryURI])
        let repeatTrack = draft.choices[0]
        while draft.choices.count < CachedTrackDraft.limit { try draft.add(repeatTrack) }
        #expect(throws: ContractError.self) { try draft.add(repeatTrack) }
        #expect(Set(draft.choices.map(\.id)).count == CachedTrackDraft.limit)
    }

    @Test func roomSetAcrossHouseholdsReviewsEveryQueueAndPreservesPartialReceipts() async throws {
        for action in SonosPlaylistAction.allCases {
            let (transport, client, draft) = try await fixture()
            let zone = reviewZone(), session = CommandReviewSession(client: client)
            let selection = try CachedTrackSelection(draft, in: zone, action: action, target: "evening")
            if action == .play {
                await transport.respondToRoomSet(#"""
                    {"done":"Partial playback","changed":true,"batch":{"complete":false,"results":[
                    {"household":"TEST-B","target":"TEST-B-Studio","zone":"Studio","result":{"status":"failed","error":{"code":"NOT_READY","detail":"Offline"}}},
                    {"household":"TEST-A","target":"TEST-A-Studio","zone":"Studio","result":{"status":"succeeded","changed":true,"done":"Started"}}]}}
                    """#)
            } else {
                await transport.respondToRoomSet(#"""
                    {"done":"Partial insertion","complete":false,"added":[{"household":"TEST-A","coordinator":"TEST-A-Studio",
                    "queue":{"zone":"Studio","done":"Added","first":2,"count":3,"playing_queue":false}}],
                    "failed":[{"household":"TEST-B","coordinator":"TEST-B-Studio","zone":"Studio","error":{"code":"NOT_READY","detail":"Offline"}}],
                    "logged":true,"undoable":true}
                    """#)
            }
            let review = try await session.prepare(.cachedTracks(selection), in: zone)
            #expect(review.playlistDestinations.map(\.zone.household) == ["TEST-A", "TEST-B"])
            #expect(await transport.writes.isEmpty)
            let receipt = try await session.execute(review)
            #expect(receipt.partial && receipt.detail.contains("TEST-A") && receipt.detail.contains("TEST-B") && receipt.detail.contains("Offline"))
            let writes = await transport.writes
            #expect(writes.count == 1)
            let write = try #require(writes.first)
            #expect(write.url?.path == "/sources/control")
            let body = try JSONDecoder().decode([String: JSONValue].self, from: #require(write.httpBody))
            #expect(Set(body.keys) == ["zone", "mode", "source", "expected_revision"])
            #expect(body["zone"] == .string("evening") && body["mode"] == .string(action.rawValue))
            #expect(body["expected_revision"] == .string(String(repeating: "a", count: 64)))
            #expect(body["source"] == .object(["kind": .string("tracks"), "tracks": .array(
                draft.choices.map { .object(["source_uri": .string($0.uri), "title": .string($0.title)]) })]))
            await #expect(throws: ContractError.self) { try await session.execute(review) }
        }
    }

    @Test func changedAudienceOrQueueBlocksRoomSetAndNeverSubstitutesSingleGroup() async throws {
        for changeAudience in [true, false] {
            let (transport, client, draft) = try await fixture()
            let session = CommandReviewSession(client: client), zone = reviewZone()
            let selected = try CachedTrackSelection(draft, in: zone, action: .next, target: "evening")
            let review = try await session.prepare(.cachedTracks(selected), in: zone)
            if changeAudience { await transport.changeAudience() } else { await transport.house.setRevision("queue-r2") }
            await #expect(throws: ContractError.self) { try await session.execute(review) }
            #expect(await transport.writes.isEmpty)
        }
    }

    @Test func oneGroupAliasAcceptsItsDestinationReceiptAndSkipsUnrelatedAnchorReads() async throws {
        let (transport, client, draft) = try await fixture()
        let zone = reviewZone(), session = CommandReviewSession(client: client)
        await transport.house.setUnavailable(zone.id.address)
        await transport.respondToRoomSet(#"{"done":"Added","zone":"Studio","first":2,"count":3,"playing_queue":false}"#)
        let command = NativeCommand.cachedTracks(try CachedTrackSelection(draft, in: zone, action: .append, target: "one group"))
        let review = try await session.prepare(command, in: zone)
        #expect(review.playlistDestinations.map(\.zone.household) == ["TEST-B"])
        let receipt = try await session.execute(review)
        #expect(!receipt.partial && receipt.detail.contains("TEST-B"))
    }

    @Test func singleReceiptForMultipleGroupsStaysUncertainAndIsNotRepeated() async throws {
        for action in [SonosPlaylistAction.play, .append] {
            let (transport, client, draft) = try await fixture()
            let session = CommandReviewSession(client: client), zone = reviewZone()
            let command = NativeCommand.cachedTracks(try CachedTrackSelection(draft, in: zone, action: action, target: "evening"))
            let review = try await session.prepare(command, in: zone)
            await transport.respondToRoomSet(action == .play ? #"{"done":"Playing","changed":true}"#
                : #"{"done":"Added","zone":"Studio","first":2,"count":3,"playing_queue":false}"#)
            do { _ = try await session.execute(review); Issue.record("Expected an uncertain result for an incomplete audience") }
            catch ClientError.uncertain { }
            await #expect(throws: ContractError.self) { try await session.execute(review) }
            #expect(await transport.writes.count == 1)
        }
    }

    @Test func partialErrorRetainsRoomAttributionAndNoReplay() async throws {
        let (transport, client, draft) = try await fixture()
        let session = CommandReviewSession(client: client), zone = reviewZone()
        await transport.respondToRoomSet(#"""
            {"code":"NOT_READY","detail":"Could not start all groups","batch":{"complete":false,"results":[
            {"household":"TEST-A","target":"TEST-A-Studio","zone":"Studio","result":{"status":"failed","error":{"code":"NOT_READY","detail":"Unreachable"}}},
            {"household":"TEST-B","target":"TEST-B-Studio","zone":"Studio","result":{"status":"not_attempted"}}]}}
            """#, status: 503)
        let selection = try CachedTrackSelection(draft, in: zone, action: .play, target: "evening")
        let review = try await session.prepare(.cachedTracks(selection), in: zone)
        do { _ = try await session.execute(review); Issue.record("Expected partial error receipt") }
        catch ClientError.uncertain(let detail) {
            #expect(detail.contains("TEST-A") && detail.contains("TEST-B") && detail.contains("Unreachable"))
        }
        await #expect(throws: ContractError.self) { try await session.execute(review) }
        #expect(await transport.writes.count == 1)
    }
}
