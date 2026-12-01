#if os(macOS) || os(iOS)
import SwiftUI
import FrankenSonosKit

@MainActor struct SpeakerDiscoveryPanel: View {
    @ObservedObject var bridge: RemoteBridge
    private var model: RemoteModel { bridge.model }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Button("Find speakers", systemImage: "antenna.radiowaves.left.and.right") { model.findSpeakers() }
                .buttonStyle(.bordered).disabled(!model.canSchedule || model.findingSpeakers)
                .accessibilityHint("Search the daemon’s network for Sonos speakers.")
            if model.findingSpeakers { ProgressView("Searching for speakers…") }
            if let problem = model.discoveryProblem { Text(problem).font(.callout).textSelection(.enabled) }
            if let report = model.discoveryReport {
                if report.players.isEmpty {
                    Text("No speakers answered. Check that your speakers and daemon are on the same network.")
                } else {
                    DisclosureGroup("Found \(report.players.count) Sonos \(report.players.count == 1 ? "device" : "devices")") {
                        ForEach(report.players.indices, id: \.self) { index in
                            let player = report.players[index]
                            Text("\(player.label) · \(player.household)").frame(maxWidth: .infinity, alignment: .leading)
                        }
                    }
                }
                if let problem = report.ssdpError {
                    Label("LAN discovery: \(problem)", systemImage: "wifi.exclamationmark")
                        .font(.callout).textSelection(.enabled)
                }
                ForEach(report.unreachable.indices, id: \.self) { index in
                    let device = report.unreachable[index]
                    Label("\(device.address): \(device.reason)", systemImage: "exclamationmark.triangle")
                        .font(.callout).textSelection(.enabled)
                }
            }
            if model.discoveryReport != nil || model.discoveryProblem != nil {
                Button("Dismiss scan result") { model.dismissDiscovery() }.font(.caption)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .remoteCard()
    }
}
#endif
