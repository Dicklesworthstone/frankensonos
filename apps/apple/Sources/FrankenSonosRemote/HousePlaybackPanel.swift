#if os(macOS) || os(iOS)
import SwiftUI
import FrankenSonosKit

@MainActor struct HousePlaybackPanel: View {
    @ObservedObject var bridge: RemoteBridge
    let openListen: () -> Void
    @State private var request = UUID()
    @State private var report: PlaybackOverview?
    @State private var updated: Date?
    @State private var loading = false
    @State private var problem: String?
    private var model: RemoteModel { bridge.model }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("Playing around the house").font(.headline)
                Spacer()
                Button { request = UUID() } label: {
                    Image(systemName: "arrow.clockwise").frame(width: 44, height: 44)
                }.accessibilityLabel("Refresh household playback").disabled(!model.active || loading)
            }
            if loading { ProgressView("Reading group playback…") }
            if let problem { Text(problem).foregroundStyle(.secondary) }
            if let report {
                if let updated { Text("Observed \(updated, style: .time)").font(.caption).foregroundStyle(.secondary) }
                if report.groups.isEmpty { Text("No playback groups found.") }
                ForEach(report.groups) { group in
                    Divider()
                    VStack(alignment: .leading, spacing: 4) {
                        Text(group.zone.title).font(.headline)
                        Text("\(group.zone.household) · \(group.playbackLabel)")
                            .font(.subheadline).foregroundStyle(.secondary)
                        if let track = group.track {
                            Text(track.displayTitle)
                            if let artist = track.creator, !artist.isEmpty { Text(artist).font(.subheadline) }
                        } else if group.trackError == nil {
                            Text("No track reported").font(.subheadline).foregroundStyle(.secondary)
                        }
                        if let error = group.transportError { Text(error).font(.caption).foregroundStyle(.secondary) }
                        if let error = group.trackError { Text("Track unavailable: \(error)").font(.caption).foregroundStyle(.secondary) }
                        if let title = group.transportTitle {
                            Button(title) { model.preparePlayback(group) }
                                .buttonStyle(.borderedProminent).disabled(!model.canSchedule || loading)
                                .accessibilityHint("Review playback for \(group.zone.title) in \(group.zone.household).")
                        }
                        Button("Open in Listen") {
                            if model.selectPlaybackGroup(group) { openListen() }
                            else { problem = "This group is missing from the room list or its membership changed. Refresh the house and try again." }
                        }
                        .buttonStyle(.bordered).disabled(!model.canSchedule)
                        .accessibilityLabel("Open \(group.zone.title) in \(group.zone.household) in Listen")
                    }
                }
            }
        }
        .remoteCard()
        .onChange(of: model.result?.id) { _, result in
            if result != nil { request = UUID() }
        }
        .task(id: model.active ? request : nil) {
            guard model.active else { return }
            loading = true; problem = nil
            do {
                let value = try await model.playbackOverview()
                try Task.checkCancellation()
                report = value; updated = Date(); loading = false
            } catch {
                guard !Task.isCancelled else { return }
                report = nil; updated = nil; loading = false; problem = error.localizedDescription
            }
        }
    }
}
#endif
