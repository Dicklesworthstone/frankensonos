import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
import Testing
@testable import FrankenSonosKit

private let archiveSource = "spotify:track:0123456789012345678901"
private func archivePlay(_ title: String = "Repeated listen", source: String = archiveSource) -> [String: Any] {
    ["source_uri": source, "title": title, "artist": "Synthetic artist", "played_at": 1_800_000_000]
}
private func archivePage(_ rows: [[String: Any]], next: Any = NSNull()) throws -> Data {
    try JSONSerialization.data(withJSONObject: ["items": rows, "next_before": next])
}
private func archiveZone(_ household: String = "TEST-A", members: [String] = ["Studio", "Hall"],
                         state: String = "playing") -> Zone {
    Zone(household: household, coordinatorRoom: "Studio", members: members, transportState: state)
}
private actor ArchiveTransport: DaemonTransport {
    var pages: [HTTPReply]
    var requests: [URLRequest] = []
    var blocked = false
    var held = false
    var gate: CheckedContinuation<Void, Never>?
    var inFlight = 0
    var peak = 0
    init(_ pages: [Data]) { self.pages = pages.map { HTTPReply(data: $0, status: 200) } }
    func replace(_ pages: [Data]) { self.pages = pages.map { HTTPReply(data: $0, status: 200) } }
    func failNext(_ status: Int) {
        pages.insert(HTTPReply(data: Data(#"{"code":"NOT_READY","detail":"History unavailable"}"#.utf8), status: status), at: 0)
    }
    func hold() { held = true }
    func release() { let saved = gate; gate = nil; blocked = false; saved?.resume() }
    func historyRequests() -> [URLRequest] { requests.filter { $0.url?.path == "/history/page" } }
    func send(_ request: URLRequest) async throws -> HTTPReply {
        requests.append(request); inFlight += 1; peak = max(peak, inFlight)
        defer { inFlight -= 1 }
        if request.httpMethod != "GET" { throw ContractError.invalid("Archive reads never write") }
        if request.url?.path == "/actions" { return HTTPReply(data: Data("[]".utf8), status: 200) }
        guard request.url?.path == "/history/page", !pages.isEmpty else {
            throw ContractError.invalid("Unexpected history request")
        }
        let page = pages.removeFirst()
        if held {
            held = false; blocked = true
            // Deliberately finish after Task cancellation, as a socket can.
            await withCheckedContinuation { gate = $0 }
        }
        return page
    }
    nonisolated func events(_ request: URLRequest) -> AsyncThrowingStream<EventSignal, Error> {
        AsyncThrowingStream { $0.finish() }
    }
}
private func archiveClient(_ transport: ArchiveTransport) throws -> DaemonClient {
    DaemonClient(endpoint: try DaemonEndpoint("https://daemon.example.test"), transport: transport)
}
@MainActor private func archiveWait(_ condition: () -> Bool) async throws {
    let deadline = ContinuousClock.now.advanced(by: .seconds(3))
    while !condition() {
        guard ContinuousClock.now < deadline else { throw ContractError.invalid("Archive operation did not settle") }
        try await Task.sleep(for: .milliseconds(3))
    }
}
private func archiveWaitForGate(_ transport: ArchiveTransport) async throws {
    let deadline = ContinuousClock.now.advanced(by: .seconds(3))
    while !(await transport.blocked) {
        guard ContinuousClock.now < deadline else { throw ContractError.invalid("Archive gate was not reached") }
        try await Task.sleep(for: .milliseconds(3))
    }
}
private func archiveItems(_ request: URLRequest) throws -> [URLQueryItem] {
    let url = try #require(request.url)
    return try #require(URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems)
}

@Test func archiveRequestPreservesFullWidthCursorAndLiteralQueryData() async throws {
    let data = try archivePage([archivePlay()])
    let transport = ArchiveTransport([data]), client = try archiveClient(transport)
    let request = try ListeningHistoryRequest(query: "  100%_ + 日本語 & next=wrong  ",
        room: RoomID(household: "TEST-B", room: "Studio + Hall/2"), limit: 500, before: "9007199254740993")
    _ = try await client.listeningHistoryPage(request)
    let sent = try #require(await transport.historyRequests().first)
    #expect(sent.url?.host == "daemon.example.test" && sent.url?.path == "/history/page")
    #expect(try archiveItems(sent) == request.queryItems)
    #expect(request.before == "9007199254740993")
    #expect(request.query == "100%_ + 日本語 & next=wrong")
    #expect(sent.httpMethod == "GET" && sent.httpBody == nil)
    #expect(sent.url?.query?.contains("+") == false)
}
@Test func archiveQueryUsesDaemonUnicodeScalarLimitAndBlankClearsSearch() throws {
    let exact = String(repeating: "e\u{301}", count: 100)
    #expect(try ListeningHistoryRequest(query: exact).query == exact)
    #expect(throws: ContractError.self) { try ListeningHistoryRequest(query: exact + "x") }
    #expect(try ListeningHistoryRequest(query: "\n \t ").queryItems == [URLQueryItem(name: "limit", value: "50")])
    #expect(throws: ContractError.self) { try ListeningHistoryRequest(query: "within\nquery") }
    #expect(try ListeningHistoryRequest(query: String(repeating: "🎵", count: 200)).query.unicodeScalars.count == 200)
}
@Test func archiveRejectsInvalidLimitsRoomsAndUnrepresentableCursors() throws {
    for limit in [0, -1, 501] {
        #expect(throws: ContractError.self) { try ListeningHistoryRequest(limit: limit) }
    }
    for cursor in ["", "0", "-1", "+1", "01", "1.0", "1e3", "9223372036854775808", " 1", "１"] {
        #expect(throws: ContractError.self) { try ListeningHistoryRequest(before: cursor) }
    }
    #expect(try ListeningHistoryRequest(before: "9223372036854775807").before == "9223372036854775807")
    #expect(throws: ContractError.self) {
        try ListeningHistoryRequest(room: RoomID(household: "", room: "Studio"))
    }
}
@Test func archivePageKeepsIdenticalOccurrencesWithoutInventingIDs() throws {
    let request = try ListeningHistoryRequest(limit: 2)
    let page = try DaemonClient.decode(ListeningHistoryPage.self,
        from: archivePage([archivePlay(), archivePlay()], next: "9007199254740993")).validated(for: request)
    #expect(page.items.count == 2 && page.items[0] == page.items[1])
    #expect(page.items[0].room == nil && page.nextBefore == "9007199254740993")
}
@Test func archivePageRejectsNonadvancingAndContradictoryContinuations() throws {
    let request = try ListeningHistoryRequest(limit: 2, before: "9007199254740993")
    for next in ["9007199254740993", "9007199254740994", "0", "not-a-cursor"] {
        let page = try DaemonClient.decode(ListeningHistoryPage.self, from: archivePage([archivePlay(), archivePlay()], next: next))
        #expect(throws: ContractError.self) { try page.validated(for: request) }
    }
    for rows in [[], [archivePlay()], [archivePlay(), archivePlay(), archivePlay()]] {
        let page = try DaemonClient.decode(ListeningHistoryPage.self, from: archivePage(rows, next: "2"))
        #expect(throws: ContractError.self) { try page.validated(for: request) }
    }
    #expect(throws: (any Error).self) {
        try DaemonClient.decode(ListeningHistoryPage.self, from: archivePage([archivePlay(), archivePlay()], next: 9_007_199_254_740_992))
    }
}
@Test func archivePageRejectsMissingSourceAndInvalidTimestamp() throws {
    let rows: [[String: Any]] = [
        ["played_at": 1_800_000_000], ["source_uri": "", "played_at": 1_800_000_000],
        ["source_uri": archiveSource, "played_at": Int64.max]
    ]
    for row in rows {
        #expect(throws: (any Error).self) {
            try DaemonClient.decode(ListeningHistoryPage.self, from: archivePage([row]))
                .validated(for: ListeningHistoryRequest())
        }
    }
}
@Test func archiveClientNeverFallsBackToRecentWindowAfterFailedSearch() async throws {
    let transport = ArchiveTransport([])
    await transport.failNext(404)
    let client = try archiveClient(transport)
    await #expect(throws: (any Error).self) {
        try await client.listeningHistoryPage(ListeningHistoryRequest(query: "older recording"))
    }
    #expect(await transport.requests.count == 1)
    #expect(await transport.requests.first?.url?.path == "/history/page")
}
@Test @MainActor func archivePagesAreExplicitBoundedAndPreserveDuplicateListens() async throws {
    let transport = ArchiveTransport([
        try archivePage([archivePlay(), archivePlay()], next: "9007199254740993"),
        try archivePage([archivePlay(), archivePlay()]),
        try archivePage([archivePlay("Newest")])
    ])
    let model = try ActivityModel(client: archiveClient(transport)); defer { model.stop() }
    model.selectHistoryLimit(2); model.editHistorySearch("Repeated"); model.resume()
    try await archiveWait { !model.loading }
    let oldID = try #require(model.history.first?.id)
    #expect(model.history.count == 2 && Set(model.history.map(\.id)).count == 2)
    #expect(model.historyPage == 1 && model.canReadOlderHistory)
    model.olderHistory()
    #expect(throws: ContractError.self) { try model.replayCommand(oldID, as: .play) }
    try await archiveWait { !model.loading }
    #expect(model.history.count == 2 && model.historyPage == 2 && !model.canReadOlderHistory)
    #expect(model.canReadNewestHistory && model.historyRequest?.before == "9007199254740993")
    let history = await transport.historyRequests()
    #expect(try archiveItems(history[1]).contains(URLQueryItem(name: "before", value: "9007199254740993")))
    #expect(try archiveItems(history[1]).contains(URLQueryItem(name: "query", value: "Repeated")))
    #expect(await transport.requests.filter { $0.url?.path == "/actions" }.count == 1)
    try await Task.sleep(for: .milliseconds(60))
    #expect(await transport.historyRequests().count == 2)
    model.newestHistory(); try await archiveWait { !model.loading }
    #expect(model.historyPage == 1 && model.historyRequest?.before == nil)
    #expect(throws: ContractError.self) { try model.replayCommand(oldID, as: .play) }
    #expect(await transport.requests.allSatisfy { $0.httpMethod == "GET" })
}
@Test @MainActor func archiveFailedContinuationRetainsObservationAndRetriesExactRead() async throws {
    let transport = ArchiveTransport([try archivePage([archivePlay(), archivePlay()], next: "12")])
    let model = try ActivityModel(client: archiveClient(transport)); defer { model.stop() }
    model.selectHistoryLimit(2); model.editHistorySearch("Repeated"); model.resume()
    try await archiveWait { !model.loading }
    let oldID = try #require(model.history.first?.id), observed = model.historyObservedAt
    await transport.failNext(503)
    model.olderHistory(); try await archiveWait { !model.loading }
    #expect(model.history.count == 2 && model.historyPage == 1 && model.historyObservedAt == observed)
    #expect(model.historyRequest?.before == nil && model.historySearch == "Repeated")
    #expect(model.historyStale && model.canRetryHistory && !model.canReadOlderHistory)
    #expect(throws: ContractError.self) { try model.replayCommand(oldID, as: .play) }
    await transport.replace([try archivePage([archivePlay("Older")])])
    model.retryHistory(); try await archiveWait { !model.loading }
    let requests = await transport.historyRequests()
    #expect(try archiveItems(requests[1]) == archiveItems(requests[2]))
    #expect(model.historyPage == 2 && model.historyRequest?.before == "12" && !model.historyStale)
}
@Test @MainActor func archiveFailedSearchKeepsDraftAndLabelsPreviousQuery() async throws {
    let transport = ArchiveTransport([try archivePage([archivePlay()])])
    let model = try ActivityModel(client: archiveClient(transport)); defer { model.stop() }
    model.editHistorySearch("First query"); model.resume(); try await archiveWait { !model.loading }
    let oldID = try #require(model.history.first?.id)
    model.editHistorySearch("  New query  ")
    #expect(model.historyStale && !model.canReadOlderHistory)
    #expect(throws: ContractError.self) { try model.replayCommand(oldID, as: .play) }
    await transport.failNext(503)
    model.searchHistory(); try await archiveWait { !model.loading }
    #expect(model.historySearch == "  New query  " && model.historyRequest?.query == "First query")
    #expect(model.history.count == 1 && model.historyProblem != nil)
    model.editHistorySearch("First query")
    #expect(model.historyStale && !model.canRetryHistory)
    #expect(throws: ContractError.self) { try model.replayCommand(oldID, as: .play) }
}
@Test @MainActor func archiveDraftEditsFenceLateReadsAndRetainOneFollowingRequest() async throws {
    let transport = ArchiveTransport([
        try archivePage([archivePlay("Obsolete")]),
        try archivePage([archivePlay("Current")])
    ])
    let model = try ActivityModel(client: archiveClient(transport)); defer { model.stop() }
    await transport.hold(); model.resume(); try await archiveWaitForGate(transport)
    model.editHistorySearch("Current")
    for _ in 0..<20 { model.searchHistory() }
    #expect(await transport.historyRequests().count == 1)
    await transport.release(); try await archiveWait { !model.loading }
    #expect(model.history.first?.play.title == "Current" && model.historyRequest?.query == "Current")
    #expect(await transport.historyRequests().count == 2)
    #expect(await transport.peak <= 2)
    #expect(await transport.requests.allSatisfy { $0.httpMethod == "GET" })
}
@Test @MainActor func archiveDraftEditWithoutSearchMakesLateReplyIneligible() async throws {
    let transport = ArchiveTransport([try archivePage([archivePlay("Obsolete")])])
    let model = try ActivityModel(client: archiveClient(transport)); defer { model.stop() }
    await transport.hold(); model.resume(); try await archiveWaitForGate(transport)
    model.editHistorySearch("Not submitted")
    await transport.release(); try await archiveWait { !model.loading }
    #expect(model.history.isEmpty && model.historyObservedAt == nil && model.historyStale)
    #expect(model.historySearch == "Not submitted")
    #expect(await transport.requests.count == 2)
}
@Test @MainActor func archiveAllGroupsWorksOfflineAndNeverBroadensMissingGroup() async throws {
    let transport = ArchiveTransport([
        try archivePage([archivePlay("Offline recording")]),
        try archivePage([archivePlay("Offline recording")])
    ])
    let model = try ActivityModel(client: archiveClient(transport)); defer { model.stop() }
    model.observeGroups([]); model.resume(); try await archiveWait { !model.loading }
    #expect(model.history.first?.play.title == "Offline recording")
    model.selectHistoryRoom(RoomID(household: "TEST-A", room: "Studio"))
    #expect(model.query.historyRoom?.room == "Studio" && model.historyStale)
    #expect(model.historyProblem?.contains("not currently listed") == true)
    #expect(await transport.historyRequests().count == 1)
    model.selectHistoryRoom(nil); try await archiveWait { !model.loading }
    #expect(!model.historyStale && model.query.historyRoom == nil)
    #expect(await transport.requests.allSatisfy { ["/actions", "/history/page"].contains($0.url!.path) })
    for request in await transport.historyRequests() {
        #expect(try archiveItems(request).allSatisfy { $0.name != "zone" })
    }
}
@Test @MainActor func archiveGroupChangeRetiresCursorWithoutChangingSelectedScope() async throws {
    let transport = ArchiveTransport([try archivePage([archivePlay(), archivePlay()], next: "9")])
    let model = try ActivityModel(client: archiveClient(transport)); defer { model.stop() }
    model.apply(ActivityQuery(historyRoom: archiveZone().id)); model.selectHistoryLimit(2)
    model.observeGroups([archiveZone()]); model.resume(); try await archiveWait { !model.loading }
    let id = try #require(model.history.first?.id)
    model.observeGroups([archiveZone(members: ["Hall", "Studio"], state: "paused")])
    #expect(!model.historyStale && model.canReadOlderHistory)
    model.observeGroups([archiveZone(members: ["Studio"])])
    #expect(model.historyStale && !model.canReadOlderHistory)
    #expect(model.query.historyRoom == archiveZone().id && model.history.count == 2)
    #expect(throws: ContractError.self) { try model.replayCommand(id, as: .play) }
    #expect(await transport.historyRequests().count == 1)
}
@Test @MainActor func archiveGroupChangeDuringReadCannotPublishNewScopeUnderOldCursor() async throws {
    let transport = ArchiveTransport([try archivePage([archivePlay()])])
    let model = try ActivityModel(client: archiveClient(transport)); defer { model.stop() }
    model.apply(ActivityQuery(historyRoom: archiveZone().id)); model.observeGroups([archiveZone()])
    await transport.hold(); model.resume(); try await archiveWaitForGate(transport)
    model.observeGroups([])
    await transport.release(); try await archiveWait { !model.loading }
    #expect(model.history.isEmpty && model.historyStale && model.historyObservedAt == nil)
    #expect(model.query.historyRoom == archiveZone().id)
    #expect(await transport.requests.count == 2)
}
@Test @MainActor func archiveChangedHouseholdFencesAnOlderPendingResult() async throws {
    let transport = ArchiveTransport([
        try archivePage([archivePlay("House A")]), try archivePage([archivePlay("House B")])
    ])
    let model = try ActivityModel(client: archiveClient(transport)); defer { model.stop() }
    model.apply(ActivityQuery(historyRoom: archiveZone().id))
    model.observeGroups([archiveZone(), archiveZone("TEST-B")])
    await transport.hold(); model.resume(); try await archiveWaitForGate(transport)
    model.selectHistoryRoom(archiveZone("TEST-B").id)
    await transport.release(); try await archiveWait { !model.loading }
    #expect(model.history.first?.play.title == "House B" && model.historyRequest?.room?.household == "TEST-B")
    let requests = await transport.historyRequests()
    #expect(try archiveItems(requests[1]).contains(URLQueryItem(name: "zone", value: "Studio@TEST-B")))
    #expect(try archiveItems(requests[1]).allSatisfy { $0.name != "before" })
}
@Test func archivePortableKindsUseExistingPlaybackAndQueueReview() throws {
    for kind in SpotifyCatalogKind.allCases {
        let source = "spotify:\(kind.rawValue):0123456789012345678901"
        let record = try DaemonClient.decode(RecordedPlay.self,
            from: JSONSerialization.data(withJSONObject: archivePlay(source: source)))
        #expect(record.replaySource == source)
        let play = NativeCommand.playSource(source), queue = NativeCommand.queueAdd(source, next: true)
        #expect(try play.payload(in: archiveZone()).body["source_uri"] == .string(source))
        #expect(try queue.payload(in: archiveZone()).body["source_uri"] == .string(source))
        #expect(play.needsSourceQueueReview == (kind == .artist || kind == .show))
        #expect(queue.needsSourceQueueReview)
    }
    for source in ["x-rincon-queue:TEST#0", "x-sonos-spotify:spotify%3atrack%3aTEST?sid=1",
                   "spotify:genre:0123456789012345678901", "spotify:episode:short"] {
        let record = try DaemonClient.decode(RecordedPlay.self,
            from: JSONSerialization.data(withJSONObject: archivePlay(source: source)))
        #expect(record.replaySource == nil)
    }
}
