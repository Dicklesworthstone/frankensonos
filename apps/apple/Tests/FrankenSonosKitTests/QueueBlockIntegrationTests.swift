import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
import Testing
@testable import FrankenSonosKit

private func integratedBlockPage(_ offset: UInt32, size: UInt32 = 25, replaced: Bool = false, playing: UInt32? = 2) -> QueuePage {
    let items = (0..<min(size, 120 - offset)).map { index in
        let position = offset + index + 1
        return QueueItem(position: position, title: "Movement \(position)",
                         uri: replaced && position == 64 ? "renderer:replaced" : "renderer:movement\(position % 9)",
                         creator: "Fixture composer", album: "Fixture work")
    }
    return QueuePage(total: 120, items: items, playing: playing, revision: "block:original")
}

private actor BlockCommandTransport: DaemonTransport {
    var requests: [URLRequest] = []
    var queueOffsets: [UInt32] = []
    var rangeReads = false
    func allowRanges() { rangeReads = true }
    var playing: UInt32? = 2
    func setPlaying(_ value: UInt32?) { playing = value }
    var replaced = false, loseReply = false, shortReceipt = false, blocked = false
    private var heldOffset: UInt32?
    private var gate: CheckedContinuation<Void, Never>?
    func replaceLaterEntry() { replaced = true }
    func loseNextReply(short: Bool) { loseReply = !short; shortReceipt = short }
    func hold(_ offset: UInt32) { heldOffset = offset }
    func release() { gate?.resume(); gate = nil; blocked = false }
    func writes() -> [URLRequest] { requests.filter { $0.httpMethod == "POST" } }
    func send(_ request: URLRequest) async throws -> HTTPReply {
        requests.append(request)
        let path = request.url!.path.removingPercentEncoding ?? request.url!.path
        if request.httpMethod == "POST" {
            if path == "/queue/remove" {
                if loseReply { throw URLError(.networkConnectionLost) }
                return HTTPReply(data: Data("""
                    {"done":"Removed block","zone":"Studio","position":26,"count":\(shortReceipt ? 1 : 60),
                     "remaining":60,"recovered":true,"undoable":true}
                    """.utf8), status: 200)
            }
            #expect(path == "/queue/move")
            if loseReply { throw URLError(.networkConnectionLost) }
            return HTTPReply(data: Data("""
                {"done":"Moved block","zone":"Studio","position":1,"count":\(shortReceipt ? 1 : 60),
                 "total":120,"revision":"block:after","changed":true,"recovered":false,"undoable":false}
                """.utf8), status: 200)
        }
        if path == "/zones" {
            return HTTPReply(data: Data("[\(zoneJSON),\(zoneJSON.replacingOccurrences(of: "S2", with: "S1"))]".utf8), status: 200)
        }
        if path.hasSuffix("/state") {
            return HTTPReply(data: Data(stateJSON.replacingOccurrences(of: "S2", with: path.contains("@S1/") ? "S1" : "S2").utf8), status: 200)
        }
        if path.hasSuffix("/queue") {
            let query = URLComponents(url: request.url!, resolvingAgainstBaseURL: false)!.queryItems ?? []
            let offset = UInt32(query.first { $0.name == "offset" }?.value ?? "")!
            let limit = try #require(UInt32(query.first(where: { $0.name == "limit" })?.value ?? ""))
            #expect(rangeReads ? (1...100).contains(limit) : limit == 25)
            queueOffsets.append(offset)
            if heldOffset == offset {
                heldOffset = nil; blocked = true
                await withCheckedContinuation { gate = $0 }
            }
            let encoder = JSONEncoder(); encoder.keyEncodingStrategy = .convertToSnakeCase
            return HTTPReply(data: try encoder.encode(integratedBlockPage(offset, size: limit, replaced: replaced, playing: playing)), status: 200)
        }
        throw ContractError.invalid("Unexpected block test route")
    }
    nonisolated func events(_ request: URLRequest) -> AsyncThrowingStream<EventSignal, Error> {
        AsyncThrowingStream { $0.yield(.connected) }
    }
}

private func blockSession(_ transport: BlockCommandTransport) throws -> CommandReviewSession {
    CommandReviewSession(client: DaemonClient(endpoint: try DaemonEndpoint("https://music.example.test"), transport: transport))
}
private func integratedMove() throws -> QueueMove {
    let page = integratedBlockPage(25, size: 60)
    return try QueueMove(page.items, in: page, to: .start)
}

@Suite("Native queue block shared-writer integration") struct QueueBlockIntegrationTests {
    @Test(arguments: ["S1", "S2"])
    func readsEveryOccurrenceTwiceThenSendsExactlyOneMove(home: String) async throws {
        let transport = BlockCommandTransport(), session = try blockSession(transport)
        let zone = try fixture(Zone.self, zoneJSON.replacingOccurrences(of: "S2", with: home))
        let move = try integratedMove()
        let review = try await session.prepare(.queueMove(move), in: zone)
        #expect(await transport.queueOffsets == [25, 50, 75])
        #expect(await transport.writes().isEmpty)
        let receipt = try await session.execute(review)
        #expect(!receipt.partial && receipt.detail.contains("60 entries"))
        #expect(await transport.queueOffsets == [25, 50, 75, 25, 50, 75])
        await #expect(throws: ContractError.self) { try await session.execute(review) }
        let writes = await transport.writes()
        #expect(writes.count == 1)
        let bodyData = try #require(writes.first?.httpBody)
        let body = try JSONDecoder().decode([String: JSONValue].self, from: bodyData)
        #expect(body == move.fields(in: zone))
        #expect(body["expected_uris"] == .array(move.items.map { .string($0.uri!) }))
        #expect(writes.first?.url?.path == "/queue/move")
    }

    @Test func aChangedOccurrenceOnTheSecondPageStopsTheEntireMove() async throws {
        let transport = BlockCommandTransport(), session = try blockSession(transport)
        let review = try await session.prepare(.queueMove(integratedMove()), in: testZone())
        await transport.replaceLaterEntry()
        await #expect(throws: ContractError.self) { try await session.execute(review) }
        #expect(await transport.queueOffsets == [25, 50, 75, 25, 50])
        #expect(await transport.writes().isEmpty)
    }

    @Test func cancellationOnALaterPageKeepsTheWriteGateUntilDrain() async throws {
        let transport = BlockCommandTransport(), session = try blockSession(transport)
        let review = try await session.prepare(.queueMove(integratedMove()), in: testZone())
        await transport.hold(50)
        let task = Task { try await session.execute(review) }
        let deadline = ContinuousClock.now.advanced(by: .seconds(3))
        while !(await transport.blocked) {
            guard ContinuousClock.now < deadline else { task.cancel(); throw URLError(.timedOut) }
            try await Task.sleep(for: .milliseconds(2))
        }
        task.cancel(); await session.cancel()
        await #expect(throws: ContractError.self) { try await session.prepare(.pause, in: testZone()) }
        await transport.release()
        await #expect(throws: CancellationError.self) { try await task.value }
        #expect(await transport.queueOffsets == [25, 50, 75, 25, 50])
        #expect(await transport.writes().isEmpty)
    }

    @Test(arguments: [false, true])
    func lostOrIncompleteAcknowledgementIsUncertainAndNeverRepeated(short: Bool) async throws {
        let transport = BlockCommandTransport(), session = try blockSession(transport)
        let review = try await session.prepare(.queueMove(integratedMove()), in: testZone())
        await transport.loseNextReply(short: short)
        do {
            _ = try await session.execute(review)
            Issue.record("An incomplete block move must not be acknowledged")
        } catch ClientError.uncertain { }
        await #expect(throws: ContractError.self) { try await session.execute(review) }
        #expect(await transport.writes().count == 1)
    }
}

private func removalDraft(in zone: Zone, playing: UInt32? = 2) throws -> QueueBlockRemoval {
    var draft = QueueSelection()
    for (offset, count): (UInt32, UInt32) in [(25, 25), (50, 25), (75, 10)] {
        try draft.selectPage(integratedBlockPage(offset, size: count, playing: playing), in: zone, offset: offset)
    }
    return try QueueBlockRemoval(draft)
}

@Suite("Reviewed queue block removal") struct QueueBlockRemovalTests {
    @Test(arguments: ["S1", "S2"])
    func removesOneExactCrossPageBlockWithoutStartingPlayback(home: String) async throws {
        let transport = BlockCommandTransport(), session = try blockSession(transport)
        let zone = try fixture(Zone.self, zoneJSON.replacingOccurrences(of: "S2", with: home))
        let removal = try removalDraft(in: zone)
        let review = try await session.prepare(.queueRemoveBlock(removal), in: zone)
        #expect(await transport.writes().isEmpty)
        for item in removal.items { #expect(removal.explanation.contains("\(item.position). \(item.title)")) }
        let receipt = try await session.execute(review)
        #expect(await transport.queueOffsets == [25, 50, 75, 25, 50, 75])
        #expect(receipt.detail.contains("60 queue entries remain") && receipt.detail.contains("Undo is available"))
        #expect(receipt.detail.contains("readback"))
        let writes = await transport.writes()
        #expect(writes.count == 1 && writes.first?.url?.path == "/queue/remove")
        let data = try #require(writes.first?.httpBody)
        let body = try JSONDecoder().decode([String: JSONValue].self, from: data)
        #expect(body == ["zone": .string("Studio@" + home), "position": .integer(26),
                         "expected_revision": .string("block:original"), "expected_uris": .array(removal.items.map { .string($0.uri!) })])
        await #expect(throws: ContractError.self) { try await session.execute(review) }
    }

    @Test(arguments: [true, false])
    func newPlaybackInsideBlockOrChangedOffPageOccurrencePreventsEveryWrite(entering: Bool) async throws {
        let transport = BlockCommandTransport(), session = try blockSession(transport)
        let zone = try testZone(), removal = try removalDraft(in: zone)
        let review = try await session.prepare(.queueRemoveBlock(removal), in: zone)
        if entering { await transport.setPlaying(63) } else { await transport.replaceLaterEntry() }
        await #expect(throws: ContractError.self) { try await session.execute(review) }
        #expect(await transport.writes().isEmpty)
    }

    @Test func sparseSelectionsAndSameNamedGroupsCannotBeRemoved() throws {
        let zone = try testZone(), other = try fixture(Zone.self, zoneJSON.replacingOccurrences(of: "S2", with: "S1"))
        let page = integratedBlockPage(0)
        var draft = QueueSelection()
        try draft.toggle(page.items[0], in: page, zone: zone, offset: 0)
        try draft.toggle(page.items[2], in: page, zone: zone, offset: 0)
        #expect(throws: ContractError.self) { try QueueBlockRemoval(draft) }
        let selected = try removalDraft(in: zone, playing: 37)
        #expect(selected.explanation.contains("position 37 is included"))
        #expect(throws: ContractError.self) { try selected.fields(in: other) }
    }

    @Test(arguments: [true, false])
    func aMissingOrInconsistentRemovalReceiptIsNeverReplayed(short: Bool) async throws {
        let transport = BlockCommandTransport(), session = try blockSession(transport)
        let zone = try testZone()
        let review = try await session.prepare(.queueRemoveBlock(removalDraft(in: zone)), in: zone)
        await transport.loseNextReply(short: short)
        do {
            _ = try await session.execute(review)
            Issue.record("An incomplete removal must not be acknowledged")
        } catch ClientError.uncertain { }
        await #expect(throws: ContractError.self) { try await session.execute(review) }
        #expect(await transport.writes().count == 1)
    }
}

@Test @MainActor func selectingAnOffPageQueueRangeUsesOneReadAndRejectsAResultAfterNavigation() async throws {
    let transport = BlockCommandTransport()
    await transport.allowRanges()
    let model = RemoteModel(client: DaemonClient(endpoint: try DaemonEndpoint("https://music.example.test"), transport: transport))
    model.resume()
    defer { model.stop() }
    let until = ContinuousClock.now.advanced(by: .seconds(5))
    while model.queue == nil || model.house?.isConnected != true || model.panelLoading {
        guard ContinuousClock.now < until else { throw URLError(.timedOut) }
        try await Task.sleep(for: .milliseconds(3))
    }
    let zone = try #require(model.selectedZone), page = try #require(model.queue)
    let result = try await model.readQueueRange(from: 24, through: 87, in: zone, visible: page, offset: 0)
    #expect(result.items.map(\.position) == Array(UInt32(24)...UInt32(87)))
    let requests = await transport.requests.filter { $0.url?.query?.contains("limit=64") == true }
    #expect(requests.count == 1 && requests[0].url?.query?.contains("offset=23") == true)
    #expect(await transport.writes().isEmpty)
    await transport.hold(23)
    let task = Task { try await model.readQueueRange(from: 24, through: 87, in: zone, visible: page, offset: 0) }
    let gateDeadline = ContinuousClock.now.advanced(by: .seconds(3))
    while !(await transport.blocked) {
        guard ContinuousClock.now < gateDeadline else { task.cancel(); throw URLError(.timedOut) }
        try await Task.sleep(for: .milliseconds(3))
    }
    model.queuePage(offset: 25)
    await transport.release()
    await #expect(throws: ContractError.self) { try await task.value }
    #expect(await transport.writes().isEmpty)
}
