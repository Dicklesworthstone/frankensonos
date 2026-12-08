import Foundation
import Testing
@testable import FrankenSonosKit

private let editedScheduleTime = ScheduleTime.weekly(days: [.mon, .tue, .wed, .thu, .fri], at: "08:45")

private func versionedSchedule(_ patch: [String: JSONValue] = [:], removing: [String] = []) -> [String: JSONValue] {
    var value = scheduleFixture(["revision": .string("observed-7")])
    value.merge(patch) { _, new in new }
    removing.forEach { value.removeValue(forKey: $0) }
    return value
}

@Test func nativeRoutineTimeEditPreservesCompleteSavedActions() throws {
    let rows = [
        versionedSchedule(["zone": .string("downstairs"), "direction": .object([
            "constraints": .object(["include_genres": .array([.string("jazz")]), "strict": .bool(true)]),
            "for_secs": .integer(61)
        ])]),
        versionedSchedule(["action": .string("tv_input"), "zone": .string("Studio@TEST-A")], removing: ["mood"]),
        versionedSchedule(["action": .string("pause"), "zone": .string("all@S2"), "fade_secs": .integer(599)], removing: ["mood"]),
        versionedSchedule(["action": .string("volume"), "volume": .integer(37)], removing: ["mood"]),
        versionedSchedule(["action": .string("apply_scene"), "scene": .string("Evening")], removing: ["zone", "mood"]),
        versionedSchedule(["action": .string("announce"), "announcement": .object([
            "text": .string("Time to leave"), "voice": .string("en-US"), "rooms": .array([])
        ])], removing: ["zone", "mood"])
    ]
    for row in rows {
        let original = try scheduleDecode(row).validated()
        var edit = try ScheduleTimeEdit(original)
        #expect(edit.frequency == .weekly && edit.days == [.mon, .tue, .wed, .thu, .fri] && edit.time == "07:30")
        edit.time = "08:45"
        let command = try edit.command(), payload = try command.payload()
        #expect(payload.path == ["schedules", "update"])
        #expect(payload.body["id"] == .integer(7))
        #expect(payload.body["expected_revision"] == .string("observed-7"))
        var retained = original.fields; retained["when"] = .string("weekdays 08:45")
        #expect(payload.body["schedule"] == .object(retained))
        #expect(payload.body["creator"] == nil && payload.body["enabled"] == nil)
        #expect(command.detail.contains("From: weekdays 07:30") && command.detail.contains("To: weekdays 08:45"))
        #expect(command.detail.contains(original.targetLabel))
    }
}

@Test func nativeRoutineTimeEditorKeepsOneTimeOffsetAndRejectsInvalidEdits() throws {
    let original = try scheduleDecode(versionedSchedule([
        "when": .string("once 2028-03-12T07:30:00-04:00"),
        "enabled": .bool(false)
    ], removing: ["next"])).validated()
    var edit = try ScheduleTimeEdit(original)
    #expect(edit.frequency == .once && edit.once == "2028-03-12T07:30:00-04:00")
    let command = try edit.command()
    #expect(command.detail.contains("Retains: Paused"))
    edit.once = "2028-02-30T07:30:00Z"
    #expect(throws: ContractError.self) { try edit.command() }
    edit.frequency = .weekly; edit.days = []; edit.time = "07:30"
    #expect(throws: ContractError.self) { try edit.command() }
    edit.days = [.sun]; edit.time = "24:00"
    #expect(throws: ContractError.self) { try edit.command() }
}

@Test func nativeRoutineRevisionCompatibilityDoesNotInventEditAuthority() throws {
    for row in [scheduleFixture(), versionedSchedule(["revision": .string("")])] {
        let original = try scheduleDecode(row).validated()
        #expect(!original.canReschedule)
        #expect(throws: ContractError.self) { try ScheduleTimeEdit(original) }
        #expect(throws: ContractError.self) { try ScheduleCommand.reschedule(original, editedScheduleTime).payload() }
        #expect(try ScheduleCommand.change(original, .pause).payload().body["expected_revision"] == nil)
    }
    for revision in [" ", "bad\nrevision", String(repeating: "x", count: 4_097)] {
        #expect(throws: ContractError.self) {
            try scheduleDecode(versionedSchedule(["revision": .string(revision)])).validated()
        }
    }
}

@Test func nativeRoutineTimeChangeUsesOneReviewedWriteAndRetainsPausedCreator() async throws {
    let transport = ScheduleTestTransport()
    let row = versionedSchedule(["enabled": .bool(false), "creator": .string("saved-owner")], removing: ["next"])
    await transport.setRows([row]); await transport.setTopology([]); await transport.setReadFailure("/zones")
    let original = try scheduleDecode(row), session = try CommandReviewSession(client: scheduleClient(transport))
    let review = try await session.prepare(ScheduleCommand.reschedule(original, editedScheduleTime))
    #expect(await transport.writes().isEmpty)
    let receipt = try await session.execute(review)
    #expect(receipt.schedule.id == 7 && receipt.schedule.creator == "saved-owner")
    #expect(!receipt.schedule.enabled && receipt.schedule.next == nil && !receipt.removed)
    #expect(receipt.schedule.when == "weekdays 08:45" && receipt.schedule.revision == "after-observed-7")
    #expect(receipt.schedule.fields == original.fields)
    await #expect(throws: ContractError.self) { try await session.execute(review) }
    #expect(await transport.writes().count == 1)
    #expect(await transport.requests.allSatisfy { $0.url!.path.hasPrefix("/schedules") })
}

@Test func nativeRoutineClaimOrRevisionChangeInvalidatesEveryManagedReview() async throws {
    for commandKind in 0..<4 {
        let transport = ScheduleTestTransport(), original = try scheduleDecode(versionedSchedule())
        await transport.setRows([versionedSchedule()])
        let session = try CommandReviewSession(client: scheduleClient(transport))
        let command: ScheduleCommand = commandKind == 3
            ? .reschedule(original, editedScheduleTime)
            : .change(original, [.pause, .resume, .remove][commandKind])
        let review = try await session.prepare(command)
        let after = versionedSchedule(["revision": .string("claimed-7"), "last_fired": .string("2028-03-13T11:30:00Z")])
        #expect(original.sameDefinition(as: try scheduleDecode(after)))
        await transport.setRows([after])
        await #expect(throws: ContractError.self) { try await session.execute(review) }
        #expect(await transport.writes().isEmpty)
    }
}

@Test func nativeRoutineManagementSendsTheReviewedRevision() async throws {
    for change in ScheduleChange.allCases {
        let transport = ScheduleTestTransport()
        let original = try scheduleDecode(versionedSchedule())
        await transport.setRows([versionedSchedule()])
        let session = try CommandReviewSession(client: scheduleClient(transport))
        let review = try await session.prepare(ScheduleCommand.change(original, change))
        _ = try await session.execute(review)
        let request = try #require(await transport.writes().first)
        #expect(try scheduleBody(request)["expected_revision"] == .string("observed-7"))
    }
}

@Test func nativeRoutineLostEditReplyCannotBeReplayed() async throws {
    let transport = ScheduleTestTransport(), original = try scheduleDecode(versionedSchedule())
    await transport.setRows([versionedSchedule()])
    let session = try CommandReviewSession(client: scheduleClient(transport))
    let review = try await session.prepare(ScheduleCommand.reschedule(original, editedScheduleTime))
    await transport.loseNextReply()
    await #expect(throws: ClientError.self) { try await session.execute(review) }
    await #expect(throws: ContractError.self) { try await session.execute(review) }
    #expect(await transport.writes().count == 1)
    #expect(await transport.rows.first?["when"] == .string("weekdays 08:45"))
}

@Test func nativeRoutineTimeEditRejectsContradictoryReceipts() throws {
    let original = try scheduleDecode(versionedSchedule([
        "last_fired": .string("2028-03-12T16:00:00Z")
    ]))
    let command = ScheduleCommand.reschedule(original, editedScheduleTime)
    let accepted = versionedSchedule([
        "when": .string("weekdays 08:45"), "revision": .string("after-observed-7"),
        "last_fired": .string("2028-03-12T17:00:00Z")
    ])
    _ = try command.receipt(JSONEncoder().encode(accepted))
    let patches: [[String: JSONValue]] = [
        ["id": .integer(8)], ["creator": .string("other-owner")], ["zone": .string("Studio@TEST-B")],
        ["mood": .string("calm")], ["when": .string("weekdays 09:00")],
        ["revision": .string("observed-7")], ["revision": .string("")],
        ["last_fired": .string("2028-03-12T15:00:00Z")]
    ]
    for patch in patches {
        var wrong = accepted; wrong.merge(patch) { _, new in new }
        #expect(throws: ClientError.self) { try command.receipt(JSONEncoder().encode(wrong)) }
    }
    var paused = accepted; paused["enabled"] = .bool(false); paused.removeValue(forKey: "next")
    #expect(throws: ClientError.self) { try command.receipt(JSONEncoder().encode(paused)) }
    var missingRevision = accepted; missingRevision.removeValue(forKey: "revision")
    #expect(throws: ClientError.self) { try command.receipt(JSONEncoder().encode(missingRevision)) }
}

@Test func nativeRoutineTimeEditCanConfirmAnIdenticalCompletedOneShot() throws {
    let row = versionedSchedule(["when": .string("once 2028-03-12T07:30:00-04:00")], removing: ["next"])
    let original = try scheduleDecode(row)
    let command = try ScheduleTimeEdit(original).command()
    let receipt = try command.receipt(JSONEncoder().encode(row))
    #expect(receipt.schedule == original)
}

@Test func nativeRoutineCancelledReadCannotIssueAnEdit() async throws {
    let transport = ScheduleTestTransport(), original = try scheduleDecode(versionedSchedule())
    await transport.setRows([versionedSchedule()])
    let session = try CommandReviewSession(client: scheduleClient(transport))
    let review = try await session.prepare(ScheduleCommand.reschedule(original, editedScheduleTime))
    await transport.blockNext("GET", "/schedules")
    let pending = Task { try await session.execute(review) }
    try await waitForScheduleGate(transport)
    await session.cancel()
    await transport.release()
    await #expect(throws: (any Error).self) { try await pending.value }
    #expect(await transport.writes().isEmpty)
}
