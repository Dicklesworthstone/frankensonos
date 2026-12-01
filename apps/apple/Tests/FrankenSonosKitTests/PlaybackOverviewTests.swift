import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
import Testing
@testable import FrankenSonosKit

@Test func overviewReadsEveryGroupOnceAndPreservesIndependentPartialFailures() async throws {
    let silent = zoneJSON.replacingOccurrences(of: #""S2""#, with: #""S1""#)
        .replacingOccurrences(of: #""playing""#, with: #""unknown""#)
    let json = """
    {"groups":[
      {"zone":\(zoneJSON),"transport_status":"OK","track_error":"position timed out"},
      {"zone":\(silent),"transport_error":"transport timed out","track":{"uri":"test:track","title":"Partita","creator":"Bach"}}
    ]}
    """
    let wire = RecordingTransport(json), api = try client(wire)
    let report = try await api.playbackOverview()
    #expect(report.groups.map(\.id.address) == ["Studio@S2", "Studio@S1"])
    #expect(report.groups[0].playbackLabel == "Playing")
    #expect(report.groups[0].trackError == "position timed out")
    #expect(report.groups[1].playbackLabel == "Transport unavailable")
    #expect(report.groups[1].track?.displayTitle == "Partita")
    let requests = await wire.requests
    #expect(requests.count == 1)
    #expect(requests.first?.url?.path == "/now-playing")
    #expect(requests.first?.httpMethod == "GET")
}

@Test func overviewRejectsOverlappingRoomIdentitiesAndConflictingObservations() throws {
    let row = #"{"zone":ZONE}"#.replacingOccurrences(of: "ZONE", with: zoneJSON)
    let failed = #"{"zone":ZONE,"transport_error":"unreadable"}"#.replacingOccurrences(of: "ZONE", with: zoneJSON)
    for json in [#"{"groups":[ROW,ROW]}"#.replacingOccurrences(of: "ROW", with: row),
                 #"{"groups":[ROW]}"#.replacingOccurrences(of: "ROW", with: failed)] {
        #expect(throws: ContractError.self) { try fixture(PlaybackOverview.self, json).validated() }
    }
}
