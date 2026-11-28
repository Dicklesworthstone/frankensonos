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
    func replaceSource() { replaced = true }
    func shortenReceipt() { wrongCount = true }

    func send(_ request: URLRequest) async throws -> HTTPReply {
        let path = request.url!.path
        if request.httpMethod == "POST" {
            writes.append(request)
            if path == "/play/tracks" { return json(#"{"done":"Playing","changed":true}"#) }
            #expect(path == "/queue/tracks")
            return json(#"{"done":"Added","zone":"Studio","first":2,"count":\#(wrongCount ? 1 : 3),"playing_queue":false}"#)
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
}
