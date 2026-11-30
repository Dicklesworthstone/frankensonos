import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
import Testing
@testable import FrankenSonosKit

let announcementJobTestID = "0123456789abcdef0123456789abcdef"
let announcementJobCleanReport = #"{"done":"clip finished; music restored","clean":true,"households":[{"lead":"Hall","rooms":["Hall"],"levels":[{"room":"Hall","volume":25}],"outcome":"finished"}]}"#
let announcementJobCancelledReport = #"{"done":"cancellation finished; music restored","clean":false,"households":[{"lead":"Hall","rooms":["Hall"],"levels":[{"room":"Hall","volume":25}],"outcome":"cancelled"}]}"#
let announcementJobIncompleteReport = #"{"done":"recovery stopped with incomplete restoration","clean":false,"households":[{"lead":"Hall","rooms":["Hall"],"levels":[],"outcome":"finished","not_restored":["Previous music and grouping were not restored"]}]}"#

func announcementJobFixture(
    phase: String = "queued", rooms: [String] = ["Hall@TEST-A"], kind: String = "chime",
    recovery: Bool = false, canAbandon: Bool = false, cancelled: Bool = false,
    report: String? = nil, id: String = announcementJobTestID, createdAt: Int = 100
) throws -> String {
    let terminal = ["completed", "cancelled", "failed"].contains(phase)
    var object: [String: Any] = [
        "id": id, "done": "Announcement \(phase)", "kind": kind, "rooms": rooms,
        "phase": phase, "created_at": createdAt, "cancel_requested": cancelled,
        "can_cancel": !terminal && !recovery && !cancelled,
        "recovery": recovery, "can_abandon_recovery": canAbandon,
        "progress": [["household": "TEST-A", "lead": "Hall", "rooms": ["Hall"],
                      "phase": terminal ? "complete" : phase]]
    ]
    if terminal { object["finished_at"] = 200 }
    let finalReport = report ?? (phase == "completed" ? announcementJobCleanReport
        : phase == "cancelled" ? announcementJobCancelledReport : nil)
    if let finalReport { object["result"] = try JSONSerialization.jsonObject(with: Data(finalReport.utf8)) }
    if phase == "failed" { object["error"] = ["code": "ANNOUNCEMENT_FAILED", "detail": "Delivery or restoration incomplete"] }
    return String(decoding: try JSONSerialization.data(withJSONObject: object, options: [.sortedKeys]), as: UTF8.self)
}

func announcementJobClient(_ transport: AnnouncementJobTransport) throws -> DaemonClient {
    DaemonClient(endpoint: try DaemonEndpoint("https://music.example.test"), transport: transport)
}

/// Exercise the real client/session and remote lifecycle. Jobs use this actor;
/// existing synthetic speaker replies exercise the production admission review.
actor AnnouncementJobTransport: DaemonTransport {
    let base = ReviewTransport()
    var requests: [URLRequest] = []
    var listReads = 0
    var readsInFlight = 0
    var maximumReadsInFlight = 0
    var blocked = false
    private var job: Data
    private var visible: Bool
    private var listOverride: Data?
    private var writeOverride: Data?
    private var lostWrite = false
    private var badWrite = false
    private var failedReads = false
    private var gatePath: String?
    private var gateMethod = "GET"
    private var gate: CheckedContinuation<Void, Never>?

    init(_ json: String, visible: Bool = true) {
        job = Data(json.utf8); self.visible = visible
    }
    func setJob(_ json: String) { job = Data(json.utf8) }
    func overrideList(_ json: String?) { listOverride = json.map { Data($0.utf8) } }
    func overrideWrite(_ json: String?) { writeOverride = json.map { Data($0.utf8) } }
    func failWrites(malformed: Bool = false) { lostWrite = !malformed; badWrite = malformed }
    func failReads() { failedReads = true }
    func blockNext(_ path: String, method: String = "GET") { gatePath = path; gateMethod = method; blocked = false }
    func release() { let pending = gate; gate = nil; blocked = false; pending?.resume() }
    func writes() -> [URLRequest] { requests.filter { $0.httpMethod == "POST" } }

    func send(_ request: URLRequest) async throws -> HTTPReply {
        requests.append(request)
        let path = request.url!.path.removingPercentEncoding ?? request.url!.path
        let method = request.httpMethod ?? "GET"
        guard path == "/announcements" || path.hasPrefix("/announcements/") else {
            return try await base.send(request)
        }
        let isList = method == "GET" && path == "/announcements"
        if isList {
            listReads += 1; readsInFlight += 1
            maximumReadsInFlight = max(maximumReadsInFlight, readsInFlight)
        }
        defer { if isList { readsInFlight -= 1 } }
        let before = job, listed = visible, listing = listOverride
        if gatePath == path && gateMethod == method {
            gatePath = nil; blocked = true
            // A transport may not observe task cancellation promptly.
            await withCheckedContinuation { gate = $0 }
        }
        if method == "GET" {
            if failedReads { throw URLError(.cannotConnectToHost) }
            if isList {
                return HTTPReply(data: listing ?? Data((listed ? "[" + String(decoding: before, as: UTF8.self) + "]" : "[]").utf8), status: 200)
            }
            return HTTPReply(data: before, status: 200)
        }
        visible = true
        if path.hasSuffix("/cancel") {
            var object = try JSONSerialization.jsonObject(with: job) as! [String: Any]
            object["cancel_requested"] = true; object["can_cancel"] = false
            job = try JSONSerialization.data(withJSONObject: object)
        } else if path.hasSuffix("/abandon") {
            var object = try JSONSerialization.jsonObject(with: job) as! [String: Any]
            object["phase"] = "failed"; object["can_abandon_recovery"] = false; object["finished_at"] = 200
            object["result"] = try JSONSerialization.jsonObject(with: Data(announcementJobIncompleteReport.utf8))
            object["error"] = ["code": "ANNOUNCEMENT_FAILED", "detail": "Pending recovery abandoned"]
            job = try JSONSerialization.data(withJSONObject: object)
        }
        if lostWrite { throw URLError(.networkConnectionLost) }
        if badWrite { return HTTPReply(data: Data("incomplete".utf8), status: 200) }
        return HTTPReply(data: writeOverride ?? job, status: 200)
    }

    nonisolated func events(_ request: URLRequest) -> AsyncThrowingStream<EventSignal, Error> {
        AsyncThrowingStream { $0.yield(.connected) }
    }
}

func waitForAnnouncementJobGate(_ transport: AnnouncementJobTransport) async throws {
    let deadline = ContinuousClock.now.advanced(by: .seconds(3))
    while !(await transport.blocked) {
        guard ContinuousClock.now < deadline else { throw ContractError.invalid("Announcement test gate was not reached") }
        try await Task.sleep(for: .milliseconds(2))
    }
}

@Test func backgroundAnnouncementBindsAdmissionToExactSourceAndQualifiedRecipients() throws {
    let group = reviewZone()
    let deck = Zone(household: "TEST-A", coordinatorRoom: "Deck", members: ["Deck"], transportState: "playing")
    let announcement = try Announcement(source: .chime(.bell), rooms: ["Hall", "Deck"], volume: 0, in: group, among: [group, deck])
    let command = NativeCommand.announceJob(announcement)
    let payload = try command.payload(in: group)
    #expect(payload.path == ["announcements"])
    #expect(payload.timeout == Announcement.admissionTimeout)
    #expect(payload.body == ["chime": .string("bell"), "rooms": .array([.string("Hall@TEST-A"), .string("Deck@TEST-A")]), "volume": .integer(0)])
    let json = try announcementJobFixture(rooms: ["Deck@TEST-A", "Hall@TEST-A"])
    let receipt = try command.receipt(Data(json.utf8), in: group)
    #expect(receipt.announcementJob?.id == announcementJobTestID)
    #expect(receipt.title == "Announcement accepted")
    #expect(receipt.detail.contains("does not mean the clip has played"))
    for invalid in [
        try announcementJobFixture(rooms: ["Hall@TEST-B", "Deck@TEST-A"]),
        try announcementJobFixture(rooms: ["Hall@TEST-A"]),
        try announcementJobFixture(rooms: ["Hall@TEST-A", "Deck@TEST-A"], kind: "speech"),
        try announcementJobFixture(rooms: ["Hall@TEST-A", "Deck@TEST-A"], recovery: true)
    ] {
        #expect(throws: (any Error).self) { try command.receipt(Data(invalid.utf8), in: group) }
    }
    #expect(try NativeCommand.announce(announcement).payload(in: group).path == ["announce"])
    #expect(try NativeCommand.announce(announcement).payload(in: group).timeout == Announcement.timeout)
}

@Test func announcementJobsKeepCancellationAndIncompleteRecoveryDistinctFromSuccess() throws {
    let cancellation = try fixture(AnnouncementJob.self, announcementJobFixture(phase: "restoring", cancelled: true)).validated()
    #expect(!cancellation.phase.terminal)
    #expect(cancellation.stateLabel.contains("restoration pending"))
    let cancelled = try fixture(AnnouncementJob.self, announcementJobFixture(phase: "cancelled", cancelled: true)).validated()
    #expect(cancelled.result?.clean == false)
    #expect(cancelled.result?.detail.contains("Cancellation finished") == true)
    let recovery = try fixture(AnnouncementJob.self, announcementJobFixture(
        phase: "restoring", recovery: true, canAbandon: true,
        report: #"{"done":"recovery pending","clean":false,"households":[]}"#)).validated()
    #expect(recovery.canAbandon && !recovery.canCancel)
    #expect(!recovery.phase.terminal)
    let abandoned = try fixture(AnnouncementJob.self, announcementJobFixture(
        phase: "failed", recovery: true, report: announcementJobIncompleteReport)).validated()
    #expect(abandoned.result?.clean == false)
    #expect(abandoned.detail.contains("not restored"))
    #expect(abandoned.stateLabel != "Completed and restored")
}

@Test func invalidJobIdentityAndContradictoryTerminalStateFailClosed() throws {
    let completed = try announcementJobFixture(phase: "completed")
    let invalid = [
        try announcementJobFixture(id: "../elsewhere"),
        completed.replacingOccurrences(of: #""finished_at":200,"#, with: ""),
        completed.replacingOccurrences(of: #""can_cancel":false"#, with: #""can_cancel":true"#),
        completed.replacingOccurrences(of: #""clean":true"#, with: #""clean":false"#),
        try announcementJobFixture(rooms: ["Hall@TEST-A", "Hall@TEST-A"]),
        try announcementJobFixture(phase: "queued", recovery: true, canAbandon: true),
        try announcementJobFixture(phase: "cancelled", report: announcementJobCleanReport)
    ]
    for json in invalid {
        #expect(throws: (any Error).self) { try fixture(AnnouncementJob.self, json).validated() }
    }
}

@Test func jobListIsBoundedUniqueAndExactLookupCannotSubstituteAnotherID() async throws {
    let json = try announcementJobFixture()
    let transport = AnnouncementJobTransport(json)
    let client = try announcementJobClient(transport)
    #expect(try await client.announcements().count == 1)
    for list in ["[\(json),\(json)]", "[" + Array(repeating: json, count: 65).joined(separator: ",") + "]"] {
        await transport.overrideList(list)
        await #expect(throws: ClientError.self) { try await client.announcements() }
    }
    await transport.setJob(try announcementJobFixture(id: String(repeating: "f", count: 32)))
    await #expect(throws: ClientError.self) { try await client.announcement(announcementJobTestID) }
    let before = await transport.requests.count
    await #expect(throws: ContractError.self) { try await client.announcement("../cancel") }
    #expect(await transport.requests.count == before)
}

@Test func backgroundAnnouncementReviewsEveryAffectedGroupAndUnselectedMember() async throws {
    let transport = AnnouncementJobTransport(try announcementJobFixture(rooms: ["Hall@TEST-A", "Deck@TEST-A"]))
    let session = try CommandReviewSession(client: announcementJobClient(transport))
    let group = reviewZone(), topology = await transport.base.zones()
    let request = try Announcement(source: .chime(.bell), rooms: ["Hall", "Deck"], in: group, among: topology)
    let review = try await session.prepare(.announceJob(request), in: group)
    await transport.base.setUnavailable("Studio@TEST-A")
    await #expect(throws: ContractError.self) { try await session.execute(review) }
    #expect(await transport.writes().isEmpty)
    await transport.base.setUnavailable(nil)
    let second = try await session.prepare(.announceJob(request), in: group)
    await transport.base.expandDestination()
    await #expect(throws: ContractError.self) { try await session.execute(second) }
    #expect(await transport.writes().isEmpty)
}

@Test func jobCancellationNeedsNoSpeakerReadAndConsumesExactlyOneSharedReview() async throws {
    let transport = AnnouncementJobTransport(try announcementJobFixture(phase: "playing"))
    let client = try announcementJobClient(transport), session = CommandReviewSession(client: client)
    let original = try await client.announcement(announcementJobTestID)
    let review = try await session.prepare(.cancel, for: original)
    #expect(await transport.writes().isEmpty)
    let result = try await session.execute(review)
    #expect(result.cancelRequested && !result.phase.terminal)
    #expect(await transport.requests.allSatisfy { $0.url!.path.hasPrefix("/announcements") })
    await #expect(throws: ContractError.self) { try await session.execute(review) }
    let writes = await transport.writes()
    #expect(writes.count == 1)
    #expect(writes[0].url?.path == "/announcements/\(announcementJobTestID)/cancel")
    #expect(try JSONDecoder().decode([String: JSONValue].self, from: #require(writes[0].httpBody)).isEmpty)
    // An admitted/cancel-requested job does not occupy the ordinary command lane.
    _ = try await session.execute(session.prepare(.pause, in: reviewZone()))
    #expect(await transport.writes().count == 2)
}

@Test func changedJobIdentityOrEligibilityBeforeConfirmationNeverSends() async throws {
    for changed in [
        try announcementJobFixture(rooms: ["Hall@TEST-B"]),
        try announcementJobFixture(createdAt: 101),
        try announcementJobFixture(phase: "cancelled", cancelled: true)
    ] {
        let transport = AnnouncementJobTransport(try announcementJobFixture())
        let client = try announcementJobClient(transport), session = CommandReviewSession(client: client)
        let review = try await session.prepare(.cancel, for: client.announcement(announcementJobTestID))
        await transport.setJob(changed)
        await #expect(throws: (any Error).self) { try await session.execute(review) }
        #expect(await transport.writes().isEmpty)
    }
}

@Test func failedOrMismatchedCancellationReplyStaysUncertainAndNeverReplays() async throws {
    for failure in 0..<3 {
        let transport = AnnouncementJobTransport(try announcementJobFixture())
        let client = try announcementJobClient(transport), session = CommandReviewSession(client: client)
        let review = try await session.prepare(.cancel, for: client.announcement(announcementJobTestID))
        if failure < 2 { await transport.failWrites(malformed: failure == 1) }
        else { await transport.overrideWrite(try announcementJobFixture(rooms: ["Hall@TEST-B"], cancelled: true)) }
        do {
            _ = try await session.execute(review)
            Issue.record("A failed or foreign acknowledgement must not confirm cancellation")
        } catch {
            guard case ClientError.uncertain = error else { throw error }
        }
        await #expect(throws: ContractError.self) { try await session.execute(review) }
        #expect(await transport.writes().count == 1)
    }
}

@Test func abandoningPendingRecoveryRequiresExplicitConfirmationAndRetainsIncompleteReceipt() async throws {
    let transport = AnnouncementJobTransport(try announcementJobFixture(phase: "restoring", recovery: true, canAbandon: true))
    let client = try announcementJobClient(transport), session = CommandReviewSession(client: client)
    let review = try await session.prepare(.abandon, for: client.announcement(announcementJobTestID))
    await #expect(throws: ContractError.self) { try await session.execute(review) }
    #expect(await transport.writes().isEmpty)
    let receipt = try await session.execute(review, confirmAbandon: true)
    #expect(receipt.phase == .failed && receipt.isRecovery && !receipt.canAbandon)
    #expect(receipt.result?.clean == false)
    let request = try #require(await transport.writes().first)
    #expect(request.url?.path == "/announcements/\(announcementJobTestID)/abandon")
    #expect(try JSONDecoder().decode([String: JSONValue].self, from: #require(request.httpBody)) == ["confirm_abandon": .bool(true)])
    await #expect(throws: ContractError.self) { try await session.execute(review, confirmAbandon: true) }
}
