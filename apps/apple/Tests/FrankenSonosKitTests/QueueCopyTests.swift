import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
import Testing
@testable import FrankenSonosKit

private func copyZone(_ name: String = "Den", home: String = "S2") -> Zone {
    Zone(household: home, coordinatorRoom: name,
         members: name == "Den" ? ["Den", "Member"] : [name], transportState: "playing")
}

private func copyItem(_ position: UInt32, title: String? = nil) -> QueueItem {
    QueueItem(position: position, title: title ?? "Native \(position)", uri: "fixture:native\(position % 3)",
              creator: "Fixture artist", album: "Fixture album")
}

private func copyPage(_ offset: UInt32 = 0, revision: String = "queue:Den:1") -> QueuePage {
    QueuePage(total: 30, items: (offset..<min(offset + 25, 30)).map { copyItem($0 + 1) },
              playing: 1, revision: revision)
}

private func copyDraft(target: String = "Office@S2", home: String = "S2") throws -> QueueCopyDraft {
    var draft = QueueCopyDraft()
    let zone = copyZone(home: home), later = copyPage(25), first = copyPage()
    try draft.append(later.items[0], from: later, in: zone, offset: 25)
    try draft.append(first.items[1], from: first, in: zone, offset: 0)
    try draft.repeatChoice(draft.choices[0].id)
    draft.setDestination(target)
    return draft
}

/// A scripted daemon boundary exercises production request encoding, source
/// and audience reads, shared review consumption, and attributed responses.
/// No speaker, Spotify service or real household is contacted.
private actor QueueCopyTransport: DaemonTransport {
    let home: String
    var requests: [URLRequest] = []
    var sourcePositions: [UInt32] = []
    var blocked = false
    private var queueVersions = ["Den": 1, "Office": 1]
    private var playing = ["Den": UInt32(1), "Office": UInt32(1)]
    private var sourceVersion = 1, targetVersion = 1
    private var sourceChanged = false, driftDuringSource = false
    private var audienceError: String?
    private var receiptStyle = "complete"
    private var boundary: String?
    private var gate: CheckedContinuation<Void, Never>?
    nonisolated let stream: AsyncThrowingStream<EventSignal, Error>
    nonisolated let output: AsyncThrowingStream<EventSignal, Error>.Continuation

    init(home: String = "S2") {
        self.home = home
        let pair = AsyncThrowingStream<EventSignal, Error>.makeStream()
        stream = pair.stream; output = pair.continuation
    }
    var writes: [URLRequest] { requests.filter { $0.httpMethod == "POST" } }
    func changeQueue(_ room: String) { queueVersions[room, default: 1] += 1 }
    func changeSourceOccurrence() { sourceChanged = true }
    func changePhysicalSource() { sourceVersion += 1 }
    func changeAudience() { targetVersion += 1 }
    func advance(_ room: String) { playing[room] = 2 }
    func invalidateAudience(_ error: String) { audienceError = error }
    func respond(_ style: String) { receiptStyle = style }
    func driftOnSourceRead() { driftDuringSource = true }
    func holdNext(_ value: String) { boundary = value }
    func release() { blocked = false; gate?.resume(); gate = nil }

    private func pause(_ value: String) async {
        if boundary == value {
            boundary = nil; blocked = true
            await withCheckedContinuation { gate = $0 }
        }
    }
    private func names(_ target: String) -> [String] {
        if target.hasPrefix("Den@") { ["Den"] }
        else if target.hasPrefix("Office@") { ["Office"] }
        else { ["Office", "Den"] } // The included source is handled last.
    }
    private func player(_ name: String, home: String) -> String { "fixture-\(home)-\(name)" }
    private func room(_ name: String, coordinator: String, home: String) -> JSONValue {
        .object(["room": .string(name), "household": .string(home),
                 "player": .string(player(name, home: home)), "coordinator": .string(player(coordinator, home: home))])
    }
    private func group(_ name: String, home: String) -> JSONValue {
        .object(["household": .string(home), "coordinator": .string(player(name, home: home)),
            "coordinator_room": .string(name),
            "members": .array(copyZone(name, home: home).members.map { room($0, coordinator: name, home: home) })])
    }
    private func audience(_ target: String) throws -> Data {
        let isSource = target.hasPrefix("Den@")
        let selected = names(target)
        let selectedHome = audienceError == "household" && !isSource ? (home == "S2" ? "S1" : "S2") : home
        var groups = selected.map { group($0, home: selectedHome) }
        var rooms = selected.map { room($0, coordinator: $0, home: selectedHome) }
        if !isSource && audienceError == "duplicate" { groups.append(groups[0]) }
        if !isSource && audienceError == "missing" { rooms.removeLast() }
        return try JSONEncoder().encode([
            "target": JSONValue.string(target),
            "revision": .string(String(repeating: isSource ? (sourceVersion == 1 ? "a" : "c")
                : (targetVersion == 1 ? "b" : "d"), count: 64)),
            "matched": .string(selected.count == 1 ? "room" : target.hasPrefix("all@") ? "everywhere" : "alias"),
            "groups": .array(groups), "rooms": .array(rooms)
        ])
    }
    private func failure() -> JSONValue {
        .object(["code": .string("OUTCOME_UNCERTAIN"), "detail": .string("The speaker reply was lost."),
                 "hint": .string("Inspect this group."), "retryable": .bool(false), "suggestions": .array([])])
    }
    private func receipt(_ request: URLRequest) throws -> Data {
        let body = try JSONDecoder().decode([String: JSONValue].self, from: request.httpBody!)
        guard case .string(let mode)? = body["mode"], case .string(let target)? = body["target"],
              case .array(let positions)? = body["positions"], case .string(let source)? = body["zone"] else {
            throw ContractError.invalid("Queue copy request is incomplete")
        }
        let selected = names(target)
        var report: [String: JSONValue] = [
            "done": .string("Copied selected queue entries"),
            "source_zone": .string(receiptStyle == "source" ? "Foreign@S2" : source),
            "zone": .string(selected.count == 1 ? selected[0] : target),
            "positions": .array(positions), "titles": .array(positions.map { value in
                if case .integer(let n) = value { .string("Native \(n)") } else { .null }
            }),
            "mode": .string(mode), "changed": .bool(true), "notes": .array([])
        ]
        if receiptStyle == "order" { report["positions"] = .array(Array(positions.dropFirst()) + [positions[0]]) }
        if receiptStyle == "title" { report["titles"] = .array(positions.map { _ in .string("Different title") }) }
        if mode == "play" {
            if selected.count > 1 {
                var results = selected.enumerated().map { index, name -> JSONValue in
                    let result: JSONValue = index == 1 && receiptStyle != "complete"
                        ? .object(["status": .string("failed"), "error": failure()])
                        : .object(["status": .string("succeeded"), "done": .string("Played copied entries"),
                                   "changed": .bool(true), "notes": .array([])])
                    return .object(["household": .string(home), "target": .string(player(name, home: home)),
                                    "zone": .string(name), "result": result])
                }
                if receiptStyle == "missing" { results.removeLast() }
                if receiptStyle == "duplicate" { results[1] = results[0] }
                let batch: JSONValue = .object(["complete": .bool(receiptStyle == "complete"), "results": .array(results)])
                if receiptStyle == "http" {
                    return try JSONEncoder().encode([
                        "code": JSONValue.string("OUTCOME_UNCERTAIN"), "detail": .string("Copy did not complete."),
                        "hint": .string("Inspect the original groups."), "batch": batch
                    ])
                }
                report["batch"] = batch
            }
        } else {
            var added: [JSONValue] = [], failed: [JSONValue] = []
            for (index, name) in selected.enumerated() {
                if receiptStyle == "partial" && index == 1 {
                    failed.append(.object(["household": .string(home), "coordinator": .string(player(name, home: home)),
                                           "zone": .string(name), "error": failure()]))
                } else {
                    added.append(.object(["household": .string(home), "coordinator": .string(player(name, home: home)),
                        "queue": .object(["done": .string("Inserted copied entries"), "zone": .string(name),
                            "first": .integer(4 + Int64(index)), "count": .integer(Int64(positions.count)),
                            "playing_queue": .bool(false), "notes": .array([])])]))
                }
            }
            if receiptStyle == "missing" { added.removeLast() }
            if receiptStyle == "duplicate" { added[1] = added[0] }
            report["queue_batch"] = .object([
                "done": .string("Copy insertions handled"), "complete": .bool(receiptStyle == "complete"),
                "added": .array(added), "failed": .array(failed), "logged": .bool(true), "undoable": .bool(failed.isEmpty)
            ])
            if added.count == 1 && failed.isEmpty {
                report["first"] = .integer(4); report["count"] = .integer(Int64(positions.count))
                report["playing_queue"] = .bool(false)
            } else { report["zone"] = .string(target) }
        }
        return try JSONEncoder().encode(report)
    }
    func send(_ request: URLRequest) async throws -> HTTPReply {
        requests.append(request)
        let path = request.url!.path.removingPercentEncoding ?? request.url!.path
        let query = URLComponents(url: request.url!, resolvingAgainstBaseURL: false)?.queryItems ?? []
        let encoder = JSONEncoder(); encoder.keyEncodingStrategy = .convertToSnakeCase
        if request.httpMethod == "POST" {
            #expect(path == "/queue/selection")
            await pause("write")
            if receiptStyle == "lost" { throw URLError(.networkConnectionLost) }
            return HTTPReply(data: try receipt(request), status: receiptStyle == "http" ? 503 : 200)
        }
        if path == "/zones" {
            let other = home == "S2" ? "S1" : "S2"
            return HTTPReply(data: try encoder.encode([copyZone(home: home), copyZone("Office", home: home),
                copyZone(home: other), copyZone("Office", home: other)]), status: 200)
        }
        if path == "/rooms/resolve" {
            let target = query.first(where: { $0.name == "target" })!.value!
            await pause(target.hasPrefix("Den@") ? "sourceAudience" : "audience")
            return HTTPReply(data: try audience(target), status: 200)
        }
        if path.hasSuffix("/state") || path.hasSuffix("/queue") {
            let name = path.contains("Office@") ? "Office" : "Den"
            let selectedHome = path.contains("@S1/") ? "S1" : "S2"
            let zone = copyZone(name, home: selectedHome)
            if path.hasSuffix("/state") {
                let state = ZoneState(zone: zone, transportState: "playing", volume: 20, mute: false, groupVolume: 20,
                    track: Track(uri: "fixture:\(name):\(playing[name]!)", title: "Current \(name)", creator: nil,
                        album: nil, durationSecs: 180, positionSecs: 5, queuePosition: playing[name]),
                    shuffle: false, repeat: "off")
                return HTTPReply(data: try encoder.encode(state), status: 200)
            }
            let offset = UInt32(query.first(where: { $0.name == "offset" })?.value ?? "0")!
            let limit = UInt32(query.first(where: { $0.name == "limit" })?.value ?? "25")!
            if name == "Den" && limit == 1 && offset > 0 {
                sourcePositions.append(offset + 1)
                await pause("source")
                if driftDuringSource { driftDuringSource = false; changeQueue("Office") }
            }
            let total: UInt32 = name == "Den" ? 30 : 3
            let items = (offset..<min(offset + limit, total)).map { position in
                copyItem(position + 1, title: sourceChanged && name == "Den" && position == 25 ? "Replaced" : nil)
            }
            var fields: [String: JSONValue] = [
                "zone": .string(name), "total": .integer(Int64(total)),
                "revision": .string("queue:\(name):\(queueVersions[name]!)"),
                "playing": .integer(Int64(playing[name]!))
            ]
            fields["items"] = .array(items.map { item in .object([
                "position": .integer(Int64(item.position)), "title": .string(item.title),
                "uri": .string(item.uri!), "creator": .string(item.creator!), "album": .string(item.album!)
            ]) })
            return HTTPReply(data: try JSONEncoder().encode(fields), status: 200)
        }
        if path == "/favorites" { return HTTPReply(data: Data("[]".utf8), status: 200) }
        throw ContractError.invalid("Unexpected queue-copy fixture route: \(path)")
    }
    nonisolated func events(_ request: URLRequest) -> AsyncThrowingStream<EventSignal, Error> {
        output.yield(.connected); return stream
    }
}

private func copyClient(_ transport: QueueCopyTransport) throws -> DaemonClient {
    DaemonClient(endpoint: try DaemonEndpoint("https://music.example.test"), transport: transport)
}
private func copyWait(_ condition: @Sendable () async -> Bool) async throws {
    let deadline = ContinuousClock.now.advanced(by: .seconds(3))
    while !(await condition()) {
        guard ContinuousClock.now < deadline else { throw ContractError.invalid("Copy fixture did not reach its boundary") }
        try await Task.sleep(for: .milliseconds(2))
    }
}
@MainActor private func copyModelWait(_ condition: () -> Bool) async throws {
    let deadline = ContinuousClock.now.advanced(by: .seconds(3))
    while !condition() {
        guard ContinuousClock.now < deadline else { throw ContractError.invalid("Copy model did not reach its boundary") }
        try await Task.sleep(for: .milliseconds(2))
    }
}

@Suite("Native live queue copy") struct QueueCopyTests {
    @Test func crossPageOrderRepeatsAndDestinationEditsKeepExactOccurrences() throws {
        var draft = try copyDraft()
        #expect(draft.choices.map(\.item.position) == [26, 2, 26])
        #expect(Set(draft.choices.map(\.id)).count == 3)
        try draft.move(draft.choices[1].id, by: -1)
        #expect(draft.choices.map(\.item.position) == [2, 26, 26])
        let choices = draft.choices
        draft.setDestination("Together@S2")
        #expect(draft.choices == choices)
        try draft.remove(draft.choices[1].id)
        for _ in 0..<8 { try draft.repeatChoice(draft.choices[0].id) }
        #expect(draft.choices.count == 10)
        #expect(throws: ContractError.self) { try draft.repeatChoice(draft.choices[0].id) }
        let command = try NativeCommand.queueSelection(QueueCopySelection(draft, action: .next))
        #expect(try command.payload(in: copyZone()).path == ["queue", "selection"])
        let body = try command.payload(in: copyZone()).body
        #expect(body["zone"] == .string("Den@S2") && body["target"] == .string("Together@S2"))
        #expect(body["source_uri"] == nil && body["metadata"] == nil && body["titles"] == nil)
    }

    @Test func searchOccurrencesCanJoinTheBasketAndSourceChangesRetireIt() throws {
        var draft = try copyDraft()
        try draft.append(QueueSearchSelection(zone: copyZone(), item: copyItem(17), revision: "queue:Den:1", total: 30))
        #expect(draft.choices.map(\.item.position) == [26, 2, 26, 17])
        try draft.observe(copyPage(25), in: copyZone(), offset: 25)
        #expect(draft.choices.count == 4)
        try draft.observe(copyPage(revision: "queue:Den:2"), in: copyZone(), offset: 0)
        #expect(draft.isEmpty && draft.target.isEmpty)
        draft = try copyDraft()
        try draft.observe(copyPage(), in: copyZone(home: "S1"), offset: 0)
        #expect(draft.isEmpty)
        draft = try copyDraft()
        let changed = QueuePage(total: 30, items: [copyItem(26, title: "Changed")], playing: 1, revision: "queue:Den:1")
        #expect(throws: ContractError.self) { try draft.observe(changed, in: copyZone(), offset: 25) }
        #expect(draft.isEmpty)
    }

    @Test(arguments: ["S1", "S2"], [SonosPlaylistAction.play, .next, .append])
    func roomSetsReadSourceTwiceAndSendOneOrderedCopy(home: String, action: SonosPlaylistAction) async throws {
        let transport = QueueCopyTransport(home: home), session = CommandReviewSession(client: try copyClient(transport))
        let target = "Together@\(home)"
        let selection = try QueueCopySelection(copyDraft(target: target, home: home), action: action)
        let review = try await session.prepare(.queueSelection(selection), in: copyZone(home: home))
        #expect(review.playlistDestinations.map(\.zone.coordinatorRoom) == ["Office", "Den"])
        #expect(await transport.writes.isEmpty)
        let receipt = try await session.execute(review)
        #expect(!receipt.partial && receipt.detail.contains("Office · \(home)") && receipt.detail.contains("Den · \(home)"))
        #expect(await transport.sourcePositions == [26, 2, 26, 2])
        let writes = await transport.writes
        #expect(writes.count == 1)
        let body = try JSONDecoder().decode([String: JSONValue].self, from: #require(writes.first?.httpBody))
        #expect(body == [
            "zone": .string("Den@\(home)"), "target": .string(target),
            "positions": .array([.integer(26), .integer(2), .integer(26)]),
            "expected_revision": .string("queue:Den:1"), "mode": .string(action.rawValue),
            "expected_target_revision": .string(String(repeating: "b", count: 64))
        ])
        await #expect(throws: ContractError.self) { try await session.execute(review) }
        #expect(await transport.writes.count == 1)
    }

    @Test(arguments: [SonosPlaylistAction.play, .next, .append])
    func separateDestinationBindsItsQueueAndAllowsSourcePlaybackProgress(action: SonosPlaylistAction) async throws {
        let transport = QueueCopyTransport(), session = CommandReviewSession(client: try copyClient(transport))
        let review = try await session.prepare(.queueSelection(QueueCopySelection(copyDraft(), action: action)), in: copyZone())
        await transport.advance("Den")
        _ = try await session.execute(review)
        let writes = await transport.writes
        let body = try JSONDecoder().decode([String: JSONValue].self, from: #require(writes.first?.httpBody))
        #expect(body["expected_queue_revision"] == .string("queue:Office:1"))
        #expect(body["zone"] == .string("Den@S2") && body["target"] == .string("Office@S2"))
        #expect(review.playlistDestinations.count == 1 && review.playlistDestinations[0].zone.coordinatorRoom == "Office")
    }

    @Test func defaultDestinationUsesTheSourceGroupWithBothRevisions() async throws {
        let transport = QueueCopyTransport(), session = CommandReviewSession(client: try copyClient(transport))
        let selection = try QueueCopySelection(copyDraft(target: ""), action: .append)
        let review = try await session.prepare(.queueSelection(selection), in: copyZone())
        _ = try await session.execute(review)
        let writes = await transport.writes
        let body = try JSONDecoder().decode([String: JSONValue].self, from: #require(writes.first?.httpBody))
        #expect(body["target"] == .string("Den@S2"))
        #expect(body["expected_target_revision"] == .string(String(repeating: "a", count: 64)))
        #expect(body["expected_queue_revision"] == .string("queue:Den:1"))
        #expect(writes.count == 1)
    }

    @Test(arguments: ["sourceQueue", "occurrence", "sourceGroup", "destinationQueue", "destinationPlayback", "audience"])
    func changedEvidencePreventsAllWrites(change: String) async throws {
        let transport = QueueCopyTransport(), session = CommandReviewSession(client: try copyClient(transport))
        let selection = try QueueCopySelection(copyDraft(), action: .next)
        let review = try await session.prepare(.queueSelection(selection), in: copyZone())
        switch change {
        case "sourceQueue": await transport.changeQueue("Den")
        case "occurrence": await transport.changeSourceOccurrence()
        case "sourceGroup": await transport.changePhysicalSource()
        case "destinationQueue": await transport.changeQueue("Office")
        case "destinationPlayback": await transport.advance("Office")
        default: await transport.changeAudience()
        }
        await #expect(throws: (any Error).self) { try await session.execute(review) }
        #expect(await transport.writes.isEmpty)
    }

    @Test func appendAllowsDestinationProgressAndSlowSourceReadRechecksDestinations() async throws {
        let transport = QueueCopyTransport(), session = CommandReviewSession(client: try copyClient(transport))
        let selection = try QueueCopySelection(copyDraft(), action: .append)
        let review = try await session.prepare(.queueSelection(selection), in: copyZone())
        await transport.advance("Office")
        _ = try await session.execute(review)
        #expect(await transport.writes.count == 1)
        let drifting = QueueCopyTransport(), other = CommandReviewSession(client: try copyClient(drifting))
        await drifting.driftOnSourceRead()
        await #expect(throws: ContractError.self) { try await other.prepare(.queueSelection(selection), in: copyZone()) }
        #expect(await drifting.writes.isEmpty)
    }

    @Test(arguments: ["household", "duplicate", "missing"])
    func invalidDestinationAudienceStopsBeforeSelectedTrackReads(error: String) async throws {
        let transport = QueueCopyTransport(), session = CommandReviewSession(client: try copyClient(transport))
        await transport.invalidateAudience(error)
        let selection = try QueueCopySelection(copyDraft(target: "all@S2"), action: .play)
        await #expect(throws: (any Error).self) { try await session.prepare(.queueSelection(selection), in: copyZone()) }
        #expect(await transport.sourcePositions.isEmpty)
        #expect(await transport.writes.isEmpty)
    }

    @Test(arguments: ["source", "audience", "sourceAudience"])
    func cancellationDuringReadsKeepsTheGateUntilDrain(boundary: String) async throws {
        let transport = QueueCopyTransport(), session = CommandReviewSession(client: try copyClient(transport))
        let review = try await session.prepare(.queueSelection(QueueCopySelection(copyDraft(), action: .play)), in: copyZone())
        await transport.holdNext(boundary)
        let task = Task { try await session.execute(review) }
        try await copyWait { await transport.blocked }
        task.cancel(); await session.cancel()
        await #expect(throws: ContractError.self) { try await session.prepare(.pause, in: copyZone()) }
        await transport.release()
        await #expect(throws: CancellationError.self) { try await task.value }
        #expect(await transport.writes.isEmpty)
    }

    @Test(arguments: [SonosPlaylistAction.play, .next, .append])
    func partialReceiptsKeepEveryOriginalGroup(action: SonosPlaylistAction) async throws {
        let transport = QueueCopyTransport(), session = CommandReviewSession(client: try copyClient(transport))
        let selection = try QueueCopySelection(copyDraft(target: "all@S2"), action: action)
        let review = try await session.prepare(.queueSelection(selection), in: copyZone())
        await transport.respond("partial")
        let receipt = try await session.execute(review)
        #expect(receipt.partial && receipt.detail.contains("Office · S2") && receipt.detail.contains("Den · S2"))
        #expect(receipt.detail.contains("Outcome uncertain"))
        #expect(await transport.writes.count == 1)
    }

    @Test(arguments: ["lost", "source", "title", "order", "missing", "duplicate", "http"])
    func lostOrMalformedReceiptsStayConsumed(style: String) async throws {
        let transport = QueueCopyTransport(), session = CommandReviewSession(client: try copyClient(transport))
        let selection = try QueueCopySelection(copyDraft(target: "all@S2"), action: .play)
        let review = try await session.prepare(.queueSelection(selection), in: copyZone())
        await transport.respond(style)
        do {
            _ = try await session.execute(review)
            Issue.record("Incomplete copy acknowledgement must be uncertain")
        } catch ClientError.uncertain(let detail) {
            if style == "http" { #expect(detail.contains("Office · S2") && detail.contains("Den · S2")) }
        }
        await #expect(throws: ContractError.self) { try await session.execute(review) }
        #expect(await transport.writes.count == 1)
    }

    @Test @MainActor func modelKeepsBasketAcrossPagesAndLateReceiptAcrossSuspension() async throws {
        let transport = QueueCopyTransport(), model = RemoteModel(client: try copyClient(transport))
        model.resume()
        try await copyModelWait {
            model.queue != nil && !model.panelLoading && model.house?.phase == .live
                && (model.house?.panelRevision ?? 0) > 0
        }
        let zone = try #require(model.selectedZone), page = try #require(model.queue)
        model.addQueueCopy(page.items[1], from: page, in: zone)
        model.queuePage(offset: 25)
        try await copyModelWait { model.queue?.items.first?.position == 26 && !model.panelLoading }
        let later = try #require(model.queue)
        model.addQueueCopy(later.items[0], from: later, in: zone)
        #expect(model.queueCopy.choices.map(\.item.position) == [2, 26])
        model.changeQueueCopyDestination("Office@S2", selection: model.queueCopy.id)
        model.prepareQueueCopy(.next, selection: model.queueCopy.id, in: zone)
        try await copyModelWait { model.review != nil && model.actionPhase == .idle }
        let review = try #require(model.review)
        await transport.holdNext("write")
        model.confirm(review.id)
        try await copyWait { await transport.blocked }
        model.suspend()
        #expect(model.queueCopy.isEmpty)
        await transport.release()
        try await copyModelWait { model.result != nil && model.actionPhase == .idle }
        #expect(model.result?.kind == .confirmed && model.result?.destination?.contains("Office · S2") == true)
        model.confirm(review.id)
        #expect(await transport.writes.count == 1)
        model.stop()
    }

    @Test @MainActor func leavingQueueDuringPreparationCannotPublishOrSendALateReview() async throws {
        let transport = QueueCopyTransport(), model = RemoteModel(client: try copyClient(transport))
        model.resume()
        try await copyModelWait {
            model.queue != nil && !model.panelLoading && model.house?.phase == .live
                && (model.house?.panelRevision ?? 0) > 0
        }
        let zone = try #require(model.selectedZone), page = try #require(model.queue)
        model.addQueueCopy(page.items[1], from: page, in: zone)
        model.changeQueueCopyDestination("Office@S2", selection: model.queueCopy.id)
        await transport.holdNext("source")
        model.prepareQueueCopy(.play, selection: model.queueCopy.id, in: zone)
        try await copyWait { await transport.blocked }
        model.show(.favorites)
        #expect(model.queueCopy.isEmpty && model.review == nil)
        await transport.release()
        try await copyModelWait { model.actionPhase == .idle }
        #expect(model.review == nil)
        #expect(await transport.writes.isEmpty)
        model.stop()
    }
}
