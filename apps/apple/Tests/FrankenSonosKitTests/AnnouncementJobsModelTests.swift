import Foundation
import Testing
@testable import FrankenSonosKit

@MainActor private func announcementJobsEventually(_ condition: () -> Bool) async throws {
    let deadline = ContinuousClock.now.advanced(by: .seconds(3))
    while !condition() {
        guard ContinuousClock.now < deadline else { throw ContractError.invalid("Announcement model state did not settle") }
        try await Task.sleep(for: .milliseconds(2))
    }
}

@MainActor private func announcementJobsWorkflow(
    _ transport: AnnouncementJobTransport,
    timing: AnnouncementJobsModel.Timing = .init(poll: .seconds(30), retry: .seconds(30))
) throws -> AnnouncementJobsModel {
    let client = try announcementJobClient(transport)
    return AnnouncementJobsModel(client: client, commands: CommandReviewSession(client: client), timing: timing)
}

@Test @MainActor func remoteBackgroundAdmissionReleasesCommandsAndRetainsOriginalJobAcrossNavigation() async throws {
    let transport = AnnouncementJobTransport(try announcementJobFixture(), visible: false)
    let model = try RemoteModel(client: announcementJobClient(transport))
    defer { model.stop() }
    model.resume()
    try await announcementJobsEventually { model.canPrepare && model.queue != nil }
    model.select(RoomID(household: "TEST-A", room: "Studio"))
    let group = try #require(model.selectedZone)
    let request = try Announcement(source: .chime(.bell), rooms: ["Hall"], in: group)
    model.prepare(.announceJob(request), in: group)
    try await announcementJobsEventually { model.review != nil && model.actionPhase == .idle }
    let review = try #require(model.review)
    model.confirm(review.id); model.confirm(review.id)
    try await announcementJobsEventually { model.announcements.submission?.job != nil && model.actionPhase == .idle }
    #expect(model.announcements.submission?.kind == .accepted)
    #expect(model.announcements.submission?.job?.phase == .queued)
    #expect(model.canPrepare && !model.announcements.isEngaged)
    #expect(await transport.writes().map { $0.url?.path } == ["/announcements"])

    model.select(RoomID(household: "TEST-B", room: "Studio"))
    model.show(.favorites)
    #expect(model.announcements.submission?.rooms == ["Hall@TEST-A"])
    #expect(model.announcements.submission?.job?.id == announcementJobTestID)
    model.prepare(.pause)
    try await announcementJobsEventually { model.review != nil && model.actionPhase == .idle }
    model.confirm(try #require(model.review?.id))
    try await announcementJobsEventually { model.result?.title == "Applied" && model.actionPhase == .idle }
    #expect(await transport.writes().map { $0.url?.path } == ["/announcements", "/pause"])
    #expect(model.announcements.submission?.job?.id == announcementJobTestID)
}

@Test @MainActor func uncertainAdmissionKeepsOriginalTargetsAndNeverGuessesAJobFromTheList() async throws {
    let transport = AnnouncementJobTransport(try announcementJobFixture(), visible: false)
    await transport.failWrites()
    let model = try RemoteModel(client: announcementJobClient(transport))
    defer { model.stop() }
    model.resume()
    try await announcementJobsEventually { model.canPrepare && model.queue != nil }
    model.select(RoomID(household: "TEST-A", room: "Studio"))
    let request = try Announcement(source: .chime(.bell), rooms: ["Hall"], in: #require(model.selectedZone))
    model.prepare(.announceJob(request))
    try await announcementJobsEventually { model.review != nil && model.actionPhase == .idle }
    let id = try #require(model.review?.id)
    model.confirm(id)
    try await announcementJobsEventually { model.announcements.submission?.kind == .uncertain && model.actionPhase == .idle }
    #expect(model.canPrepare && !model.announcements.canStart)
    model.confirm(id)
    model.select(RoomID(household: "TEST-B", room: "Studio"))
    #expect(model.announcements.submission?.rooms == ["Hall@TEST-A"])
    #expect(model.announcements.submission?.job == nil)
    model.announcements.open()
    try await announcementJobsEventually { model.announcements.explicitObservationAt != nil && !model.announcements.loading }
    #expect(model.announcements.jobs.first?.rooms == ["Hall@TEST-A"])
    #expect(!model.announcements.needsRefresh)
    #expect(model.announcements.submission?.kind == .uncertain)
    #expect(model.announcements.submission?.job == nil)
    #expect(await transport.writes().count == 1)
}

@Test @MainActor func jobControlSurvivesPanelClosureAndKeepsItsOriginalReceipt() async throws {
    let transport = AnnouncementJobTransport(try announcementJobFixture(phase: "playing"))
    let model = try announcementJobsWorkflow(transport)
    defer { model.stop() }
    model.resume(); model.open()
    try await announcementJobsEventually { model.canManage }
    let job = try #require(model.jobs.first)
    model.prepare(.cancel, job: job)
    try await announcementJobsEventually { model.review != nil && model.phase == .idle }
    let id = try #require(model.review?.id)
    await transport.blockNext("/announcements/\(job.id)/cancel", method: "POST")
    model.confirm(id); model.confirm(id)
    try await waitForAnnouncementJobGate(transport)
    model.close()
    #expect(!model.isOpen && model.isEngaged)
    await transport.release()
    try await announcementJobsEventually { model.result != nil && !model.isEngaged }
    #expect(model.result?.kind == .confirmed)
    #expect(model.result?.original.rooms == ["Hall@TEST-A"])
    #expect(model.result?.observation?.cancelRequested == true)
    #expect(model.result?.observation?.phase.terminal == false)
    #expect(await transport.writes().count == 1)
    model.suspend(); model.resume()
    #expect(model.result?.original.id == announcementJobTestID)
    #expect(model.result?.kind == .confirmed)
}

@Test @MainActor func uncertainJobControlNeedsAnExplicitReadWithoutPromotingTheEarlierReceipt() async throws {
    let transport = AnnouncementJobTransport(try announcementJobFixture(phase: "playing"))
    let model = try announcementJobsWorkflow(transport)
    defer { model.stop() }
    model.resume(); model.open()
    try await announcementJobsEventually { model.canManage }
    model.prepare(.cancel, job: try #require(model.jobs.first))
    try await announcementJobsEventually { model.review != nil && model.phase == .idle }
    await transport.failWrites()
    model.confirm(try #require(model.review?.id))
    try await announcementJobsEventually {
        model.result?.kind == .uncertain && !model.isEngaged && model.jobs.first?.cancelRequested == true && !model.loading
    }
    // The post-write automatic read can see a cancellation, but it is not an ACK.
    #expect(model.needsRefresh && !model.canStart && !model.canManage)
    #expect(model.result?.observation == nil)
    #expect(model.result?.original.id == announcementJobTestID)
    model.refresh()
    try await announcementJobsEventually { !model.needsRefresh && !model.loading }
    #expect(model.result?.kind == .uncertain)
    #expect(model.result?.observation == nil)
    #expect(await transport.writes().count == 1)
}

@Test @MainActor func suspendedLateReadCannotPublishOrOverlapItsReplacement() async throws {
    let transport = AnnouncementJobTransport(try announcementJobFixture())
    let model = try announcementJobsWorkflow(transport)
    defer { model.stop() }
    model.resume(); model.open()
    try await announcementJobsEventually { model.canManage && !model.loading }
    await transport.blockNext("/announcements")
    model.refresh()
    try await waitForAnnouncementJobGate(transport)
    let before = await transport.listReads
    model.suspend(); model.resume(); model.open(); model.refresh()
    #expect(model.stale)
    #expect(await transport.listReads == before)
    await transport.setJob(try announcementJobFixture(phase: "completed"))
    await transport.release()
    try await announcementJobsEventually { model.jobs.first?.phase == .completed && !model.loading && !model.stale }
    #expect(await transport.maximumReadsInFlight == 1)
    #expect(await transport.listReads == before + 1)
    #expect(await transport.writes().isEmpty)
}

@Test @MainActor func activeJobObservationStopsAfterThreeConsecutiveReadFailures() async throws {
    let transport = AnnouncementJobTransport(try announcementJobFixture(phase: "playing"))
    let model = try announcementJobsWorkflow(transport, timing: .init(poll: .milliseconds(5), retry: .milliseconds(3)))
    defer { model.stop() }
    model.resume(); model.open()
    try await announcementJobsEventually { model.canManage }
    await transport.failReads()
    model.refresh()
    try await announcementJobsEventually { model.problem?.contains("three failed reads") == true && !model.loading }
    let reads = await transport.listReads
    try await Task.sleep(for: .milliseconds(40))
    #expect(await transport.listReads == reads)
    #expect(model.stale && !model.canManage)
    #expect(model.jobs.first?.phase == .playing)
    #expect(await transport.writes().isEmpty)
}

@Test @MainActor func terminalJobsStopAutomaticObservationAndKeepRestorationDetails() async throws {
    let transport = AnnouncementJobTransport(try announcementJobFixture(phase: "completed"))
    let model = try announcementJobsWorkflow(transport, timing: .init(poll: .milliseconds(3), retry: .milliseconds(3)))
    defer { model.stop() }
    model.resume(); model.open()
    try await announcementJobsEventually { model.observedAt != nil && !model.loading }
    let reads = await transport.listReads
    try await Task.sleep(for: .milliseconds(30))
    #expect(await transport.listReads == reads)
    #expect(model.jobs.first?.result?.detail.contains("volume 25 after house policy") == true)
    model.close()
    #expect(model.jobs.first?.phase == .completed)
    #expect(await transport.writes().isEmpty)
}
