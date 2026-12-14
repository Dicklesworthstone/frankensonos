import Foundation
import Testing
@testable import FrankenSonosKit

private let reminderHall = RoomID(household: "TEST-A", room: "Hall")
private let reminderRooms = [reminderHall, scheduleOtherRoom]

private func reminder(_ source: ScheduledAnnouncement.Source = .speech("Time to leave", voice: "en-GB"),
                      volume: Int? = nil) throws -> ScheduledAnnouncement {
    try ScheduledAnnouncement(source: source, rooms: reminderRooms, volume: volume)
}

private func reminderCommand(_ announcement: ScheduledAnnouncement) -> ScheduleCommand {
    .add(ScheduleDraft(time: scheduleWeekdays, action: .announce(announcement)))
}

@Suite("Native reminder creation") struct NativeScheduleAnnouncementCreationTests {
    @Test func speechAndChimeUseNestedRecipesAndPreserveDefaultOrZeroVolume() throws {
        let speech = try reminder(.speech("  Time to leave\n", voice: " en-GB "))
        let command = reminderCommand(speech)
        let payload = try command.payload()
        #expect(payload.path == ["schedules"])
        #expect(payload.body == [
            "when": .string("weekdays 07:30"), "action": .string("announce"),
            "announcement": .object([
                "text": .string("Time to leave"), "voice": .string("en-GB"),
                "rooms": .array([.string("Hall@TEST-A"), .string("Studio@TEST-B")])
            ])
        ])
        #expect(speech.recipe.volume == nil)
        #expect(command.detail.contains("Time to leave"))
        #expect(command.detail.contains("Voice: en-GB"))
        #expect(command.detail.contains("Hall@TEST-A, Studio@TEST-B"))
        #expect(command.detail.contains("restore their music"))
        for chime in Announcement.Chime.allCases {
            let announcement = try reminder(.chime(chime), volume: 0)
            #expect(try reminderCommand(announcement).payload().body["announcement"] == .object([
                "chime": .string(chime.rawValue), "volume": .integer(0),
                "rooms": .array([.string("Hall@TEST-A"), .string("Studio@TEST-B")])
            ]))
            #expect(announcement.recipe.text == nil && announcement.recipe.voice == nil)
        }
    }

    @Test func composerKeepsExplicitHouseholdsAndVoiceOnlyForSpeech() throws {
        var form = ScheduleForm()
        form.action = .announce
        form.room = scheduleRoom // The ordinary action's old target is irrelevant.
        form.announcement.speech = "  A short reminder  "
        form.announcement.voice = " en-US "
        let zones = [scheduleZone(), scheduleZone("TEST-B")]
        #expect(throws: ContractError.self) { try form.draft(zones: zones, scenes: []) }
        form.announcement.selectedRooms = [scheduleOtherRoom, scheduleRoom]
        let draft = try form.draft(zones: zones, scenes: [])
        guard case .announce(let speech) = draft.action else { Issue.record("Missing reminder"); return }
        #expect(speech.rooms == [scheduleRoom, scheduleOtherRoom])
        #expect(speech.recipe.rooms == ["Studio@TEST-A", "Studio@TEST-B"])
        #expect(speech.recipe.text == "A short reminder")
        #expect(speech.recipe.voice == "en-US")
        #expect(speech.recipe.volume == nil)
        #expect(draft.action.room == nil)
        form.announcement.kind = .chime
        form.announcement.chime = .rise
        form.announcement.useDefaultVolume = false
        form.announcement.volume = 22
        guard case .announce(let chime) = try form.draft(zones: zones, scenes: []).action else {
            Issue.record("Missing chime"); return
        }
        #expect(chime.recipe.chime == "rise" && chime.recipe.voice == nil && chime.recipe.text == nil)
        #expect(chime.recipe.volume == 22)
        #expect(form.announcement.speech == "  A short reminder  " && form.announcement.voice == " en-US ")
        #expect(throws: ContractError.self) { try form.draft(zones: [scheduleZone()], scenes: []) }
        #expect(form.announcement.selectedRooms == [scheduleRoom, scheduleOtherRoom])
    }

    @Test func creationUsesExistingRecipeValidationAndRequiresExplicitRecipients() throws {
        #expect(throws: ContractError.self) {
            try ScheduledAnnouncement(source: .chime(.bell), rooms: [])
        }
        #expect(throws: ContractError.self) {
            try ScheduledAnnouncement(source: .chime(.bell), rooms: [scheduleRoom, scheduleRoom])
        }
        for source in [ScheduledAnnouncement.Source.speech(" "), .speech(String(repeating: "a", count: 1_001)),
                       .speech("Message", voice: "--flag"), .speech("Message", voice: " "), .speech("a\u{0}b")] {
            #expect(throws: ContractError.self) { try reminder(source) }
        }
        for volume in [-1, 101] {
            #expect(throws: ContractError.self) { try reminder(.chime(.bell), volume: volume) }
        }
    }

    @Test func reviewedSpeechAndChimesStoreOnceWithoutAnyImmediatePlayback() async throws {
        for source in [ScheduledAnnouncement.Source.speech("Time to leave", voice: "en-GB"), .chime(.bell)] {
            let announcement = try reminder(source, volume: 27)
            let transport = ScheduleTestTransport()
            let session = try CommandReviewSession(client: scheduleClient(transport))
            let review = try await session.prepare(reminderCommand(announcement))
            #expect(await transport.writes().isEmpty)
            let receipt = try await session.execute(review)
            #expect(receipt.schedule.action == "announce")
            #expect(receipt.schedule.announcement == announcement.recipe)
            #expect(receipt.detail.contains("Hall@TEST-A, Studio@TEST-B"))
            #expect(receipt.detail.contains("not successful playback"))
            await #expect(throws: ContractError.self) { try await session.execute(review) }
            let requests = await transport.requests
            #expect(requests.map { ($0.httpMethod ?? "") + " " + ($0.url?.path ?? "") } ==
                    ["GET /zones", "GET /zones", "POST /schedules"])
            #expect(try scheduleBody(#require(requests.last))["announcement"] == .object(announcement.recipe.fields))
        }
    }

    @Test func aMissingRecipientCannotBeReplacedByTheSameNameInAnotherHousehold() async throws {
        let announcement = try ScheduledAnnouncement(source: .chime(.beep), rooms: [scheduleRoom, scheduleOtherRoom])
        for missing in ["TEST-A", "TEST-B"] {
            let transport = ScheduleTestTransport()
            let session = try CommandReviewSession(client: scheduleClient(transport))
            let review = try await session.prepare(reminderCommand(announcement))
            await transport.setTopology([scheduleZone(missing == "TEST-A" ? "TEST-B" : "TEST-A")])
            await #expect(throws: ContractError.self) { try await session.execute(review) }
            #expect(await transport.writes().isEmpty)
        }
    }

    @Test func futureNamedRecipientsSurviveRegroupingWithoutAddingOtherRooms() async throws {
        let transport = ScheduleTestTransport()
        let session = try CommandReviewSession(client: scheduleClient(transport))
        let announcement = try reminder(.chime(.rise))
        let review = try await session.prepare(reminderCommand(announcement))
        await transport.setTopology([
            Zone(household: "TEST-A", coordinatorRoom: "Studio", members: ["Studio"], transportState: "paused"),
            Zone(household: "TEST-A", coordinatorRoom: "Hall", members: ["Hall", "Guest"], transportState: "stopped"),
            scheduleZone("TEST-B")
        ])
        let receipt = try await session.execute(review)
        #expect(receipt.schedule.announcement?.rooms == ["Hall@TEST-A", "Studio@TEST-B"])
        #expect(await transport.writes().count == 1)
    }

    @Test func lostCreationReplyCannotReplayAnAlreadyStoredReminder() async throws {
        let transport = ScheduleTestTransport()
        let session = try CommandReviewSession(client: scheduleClient(transport))
        let review = try await session.prepare(reminderCommand(reminder()))
        await transport.loseNextReply()
        await #expect(throws: ClientError.self) { try await session.execute(review) }
        await #expect(throws: ContractError.self) { try await session.execute(review) }
        let rows = await transport.rows
        #expect(rows.count == 2 && rows.last?["action"] == .string("announce"))
        #expect(await transport.writes().count == 1)
    }

    @Test func changedOrMalformedReceiptsStayUncertainAndAreNotRetried() async throws {
        let announcement = try reminder()
        let changes: [[String: JSONValue]] = [
            ["text": .string("Another message")], ["voice": .string("en-US")],
            ["rooms": .array([.string("Hall@TEST-B")])], ["volume": .integer(10)]
        ]
        var replies = [HTTPReply(data: Data("invalid".utf8), status: 200)]
        for change in changes {
            var recipe = announcement.recipe.fields
            recipe.merge(change) { _, new in new }
            let row = scheduleFixture([
                "action": .string("announce"), "announcement": .object(recipe)
            ], removing: ["zone", "mood"])
            replies.append(HTTPReply(data: try JSONEncoder().encode(row), status: 200))
        }
        for reply in replies {
            let transport = ScheduleTestTransport()
            let session = try CommandReviewSession(client: scheduleClient(transport))
            let review = try await session.prepare(reminderCommand(announcement))
            await transport.overrideReply(reply)
            await #expect(throws: ClientError.self) { try await session.execute(review) }
            await #expect(throws: ContractError.self) { try await session.execute(review) }
            #expect(await transport.writes().count == 1)
        }
    }

    @Test func cancellingTheFinalRecipientReadPreventsScheduleCreation() async throws {
        let transport = ScheduleTestTransport()
        let session = try CommandReviewSession(client: scheduleClient(transport))
        let review = try await session.prepare(reminderCommand(reminder(.chime(.bell))))
        await transport.blockNext("GET", "/zones")
        let task = Task { try await session.execute(review) }
        try await waitForScheduleGate(transport)
        await session.cancel()
        await transport.release()
        await #expect(throws: CancellationError.self) { try await task.value }
        #expect(await transport.writes().isEmpty)
    }
}
