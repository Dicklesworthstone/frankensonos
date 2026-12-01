import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
import Testing
@testable import FrankenSonosKit

private actor SpeakerScanWire: DaemonTransport {
    let known = ReviewTransport()
    var requests: [URLRequest] = []
    private var answered = false
    private var pending: CheckedContinuation<HTTPReply, Never>?
    var waiting: Bool { pending != nil }

    func send(_ request: URLRequest) async throws -> HTTPReply {
        requests.append(request)
        if request.url?.path == "/discovery/refresh" {
            // Ignore cancellation until the scan actually drains.
            return await withCheckedContinuation { pending = $0 }
        }
        if request.url?.path == "/zones" && !answered {
            return HTTPReply(data: Data("[]".utf8), status: 200)
        }
        return try await known.send(request)
    }
    func answer(_ json: String, status: Int = 200) {
        answered = status == 200
        let task = pending; pending = nil
        task?.resume(returning: HTTPReply(data: Data(json.utf8), status: status))
    }
    nonisolated func events(_ request: URLRequest) -> AsyncThrowingStream<EventSignal, Error> {
        AsyncThrowingStream { $0.yield(.connected) }
    }
    func posts() -> [URLRequest] { requests.filter { $0.httpMethod == "POST" } }
}

@MainActor private func waitForScan(_ ready: () async -> Bool) async throws {
    let until = ContinuousClock.now.advanced(by: .seconds(5))
    while !(await ready()) {
        guard ContinuousClock.now < until else { throw ContractError.invalid("Discovery did not settle.") }
        try await Task.sleep(for: .milliseconds(5))
    }
}

private let discovered = """
{"players":[{"room":"Studio","household":"TEST-A","model":"One","ip":"192.0.2.10","id":"fixture","generation":"S2"}],
 "unreachable":[["192.0.2.8","Device description timed out"]],"ssdp_error":"Multicast unavailable"}
"""

@Test @MainActor func nativeEmptyHouseScansOnceThenReadsTheDiscoveredRoomsAndPartialDiagnostics() async throws {
    let wire = SpeakerScanWire()
    let model = RemoteModel(client: DaemonClient(endpoint: try DaemonEndpoint("https://music.example.test"), transport: wire))
    model.resume()
    defer { model.stop() }
    try await waitForScan { model.house?.snapshot?.zones.isEmpty == true }
    #expect(model.selectedZone == nil)
    #expect(await wire.posts().isEmpty)
    model.findSpeakers(); model.findSpeakers()
    try await waitForScan { await wire.waiting }
    let requests = await wire.posts()
    #expect(requests.count == 1 && requests.first?.url?.path == "/discovery/refresh")
    #expect(requests.first?.httpBody == Data("{}".utf8))
    await wire.answer(discovered)
    try await waitForScan { !model.findingSpeakers && model.selectedZone != nil }
    let report = try #require(model.discoveryReport)
    #expect(report.players.first?.label == "Studio")
    #expect(report.unreachable.first?.address == "192.0.2.8")
    #expect(report.unreachable.first?.reason == "Device description timed out")
    #expect(report.ssdpError == "Multicast unavailable")
    #expect(model.selectedZone?.household == "TEST-A")
    #expect(await wire.posts().count == 1)
    model.dismissDiscovery()
    #expect(model.discoveryReport == nil)
}

@Test @MainActor func nativeDiscoveryShowsPolicyHintsAndOnlyRetriesOnAnExplicitRequest() async throws {
    let wire = SpeakerScanWire()
    let model = RemoteModel(client: DaemonClient(endpoint: try DaemonEndpoint("https://music.example.test"), transport: wire))
    model.resume()
    defer { model.stop() }
    model.findSpeakers()
    try await waitForScan { await wire.waiting }
    await wire.answer(#"{"code":"POLICY_DENIED","detail":"Discovery denied.","hint":"Ask the owner."}"#, status: 403)
    try await waitForScan { !model.findingSpeakers }
    #expect(model.discoveryProblem?.contains("POLICY_DENIED") == true)
    #expect(model.discoveryProblem?.contains("Ask the owner.") == true)
    #expect(model.result == nil && model.discoveryReport == nil)
    model.findSpeakers()
    try await waitForScan { await wire.waiting }
    model.suspend(); model.resume(); model.findSpeakers()
    #expect(await wire.posts().count == 2)
    await wire.answer(discovered)
    try await waitForScan { !model.findingSpeakers }
    #expect(model.discoveryReport == nil)
    model.findSpeakers()
    try await waitForScan { await wire.waiting }
    await wire.answer(#"{"players":[],"unreachable":[],"ssdp_error":null}"#)
    try await waitForScan { !model.findingSpeakers }
    #expect(model.discoveryReport?.players.isEmpty == true)
    #expect(await wire.posts().count == 3)
}

@Test func nativeDiscoveryRejectsTruncatedDeviceDiagnostics() async throws {
    let wire = RecordingTransport(#"{"players":[],"unreachable":[["192.0.2.8"]],"ssdp_error":null}"#)
    let api = try client(wire)
    await #expect(throws: DecodingError.self) { try await api.findSpeakers() }
}
