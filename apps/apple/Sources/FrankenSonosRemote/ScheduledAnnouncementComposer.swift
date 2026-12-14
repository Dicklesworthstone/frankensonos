#if os(macOS) || os(iOS)
import SwiftUI
import FrankenSonosKit

/// Edits a store-only schedule draft. The shared schedule review is the only
/// path that sends it; this view never synthesizes or plays an announcement.
@MainActor struct ScheduledAnnouncementComposer: View {
    @Binding var form: ScheduledAnnouncementForm
    let zones: [Zone]

    private var availableRooms: Set<RoomID> {
        Set(((try? Zone.validate(zones)) ?? []).flatMap { Array($0.rooms) })
    }
    private var presentedRooms: [RoomID] {
        availableRooms.union(form.selectedRooms).sorted { $0.address < $1.address }
    }
    private var households: [String] { Array(Set(presentedRooms.map(\.household))).sorted() }
    private var speechCount: Int { form.speech.trimmingCharacters(in: .whitespacesAndNewlines).unicodeScalars.count }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Picker("Reminder source", selection: $form.kind) {
                Text("Speech").tag(ScheduledAnnouncementForm.Kind.speech)
                Text("Chime").tag(ScheduledAnnouncementForm.Kind.chime)
            }.pickerStyle(.segmented)
            if form.kind == .speech {
                Text("Message").font(.subheadline.weight(.medium))
                TextEditor(text: $form.speech)
                    .frame(minHeight: 100, maxHeight: 200)
                    .padding(6)
                    .overlay(RoundedRectangle(cornerRadius: 8).stroke(.secondary.opacity(0.4)))
                    .accessibilityLabel("Scheduled reminder message")
                Text("\(speechCount) / \(Announcement.maximumSpeechScalars) Unicode characters")
                    .font(.caption)
                    .foregroundStyle(speechCount > Announcement.maximumSpeechScalars ? Color.red : Color.secondary)
                TextField("Optional voice on the daemon", text: $form.voice)
                    .textFieldStyle(.roundedBorder)
                    .accessibilityLabel("Scheduled speech voice; blank uses the daemon default")
                    #if os(iOS)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    #endif
                Text("The daemon generates speech at each run using its local speech engine. Leave the voice blank to use its default.")
                    .font(.caption).foregroundStyle(.secondary)
            } else {
                Picker("Scheduled chime", selection: $form.chime) {
                    ForEach(Announcement.Chime.allCases, id: \.self) { chime in
                        Text(chime.rawValue.capitalized).tag(chime)
                    }
                }
            }
            Divider()
            Text("Reminder rooms").font(.subheadline.weight(.medium)).accessibilityAddTraits(.isHeader)
            Text("\(form.selectedRooms.count) rooms selected. Only checked rooms are saved; choosing a playback room does not change these recipients.")
                .font(.caption).foregroundStyle(.secondary)
            if presentedRooms.isEmpty {
                Text("Refresh the house to choose reminder rooms.")
                    .font(.callout).foregroundStyle(.secondary)
            }
            ForEach(households, id: \.self) { household in
                GroupBox {
                    VStack(alignment: .leading, spacing: 8) {
                        ForEach(presentedRooms.filter { $0.household == household }) { room in
                            Toggle(isOn: selection(room)) {
                                Text(room.room + (availableRooms.contains(room) ? "" : " · unavailable"))
                            }
                            .accessibilityLabel("Remind \(room.room), household \(room.household)")
                            .frame(minHeight: 44)
                            .disabled(!form.selectedRooms.contains(room) &&
                                      form.selectedRooms.count >= Announcement.maximumRooms)
                        }
                        let current = availableRooms.filter { $0.household == household }
                        Button("Select household rooms") {
                            form.selectedRooms.formUnion(current)
                        }
                        .buttonStyle(.bordered)
                        .accessibilityLabel("Select current rooms in household \(household)")
                        .disabled(current.isEmpty || form.selectedRooms.union(current).count > Announcement.maximumRooms)
                    }.frame(maxWidth: .infinity, alignment: .leading)
                } label: {
                    Text("Household \(household)").textSelection(.enabled)
                }
            }
            Button("Clear selected rooms") { form.selectedRooms.removeAll() }
                .buttonStyle(.bordered).disabled(form.selectedRooms.isEmpty)
            if !form.selectedRooms.isSubset(of: availableRooms) {
                Text("Some selected rooms are unavailable. Reconnect them or uncheck them before reviewing the reminder.")
                    .font(.callout).foregroundStyle(.secondary)
            }
            Text("You can choose rooms from several households. The named rooms stay fixed; the daemon checks their groups at each run and attempts to restore their music afterward.")
                .font(.caption).foregroundStyle(.secondary)
            Divider()
            Toggle("Use daemon default volume", isOn: $form.useDefaultVolume)
            if form.useDefaultVolume {
                Text("Uses the daemon's default announcement volume of 35. Current house limits may lower it.")
                    .font(.caption).foregroundStyle(.secondary)
            } else {
                Stepper("Requested reminder volume: \(form.volume)", value: $form.volume, in: 0...100)
                    .accessibilityLabel("Scheduled reminder volume")
                    .accessibilityValue(String(form.volume))
                Text("Current house limits may lower this level at each run.")
                    .font(.caption).foregroundStyle(.secondary)
            }
        }
    }

    private func selection(_ room: RoomID) -> Binding<Bool> {
        Binding(get: { form.selectedRooms.contains(room) }, set: { selected in
            if selected {
                guard availableRooms.contains(room),
                      form.selectedRooms.count < Announcement.maximumRooms else { return }
                form.selectedRooms.insert(room)
            } else { form.selectedRooms.remove(room) }
        })
    }
}
#endif
