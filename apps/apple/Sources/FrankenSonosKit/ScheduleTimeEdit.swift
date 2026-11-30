import Foundation

/// A time-only edit keeps the original routine as evidence and carries its
/// complete action, including aliases, precise DJ lifetimes and speech defaults.
public struct ScheduleTimeEdit: Equatable, Sendable {
    public let original: SavedSchedule
    public var frequency: ScheduleForm.Frequency
    public var days: Set<ScheduleDay> = []
    public var time = ""
    public var once = ""

    public init(_ schedule: SavedSchedule) throws {
        _ = try schedule.validated()
        _ = try schedule.requiredRevision()
        original = schedule
        switch try ScheduleTime.stored(schedule.when) {
        case .weekly(let days, let time):
            frequency = .weekly; self.days = days; self.time = time
        case .once(let at):
            frequency = .once; once = at
        }
    }

    public func command() throws -> ScheduleCommand {
        let timing: ScheduleTime = frequency == .weekly ? .weekly(days: days, at: time) : .once(at: once)
        _ = try timing.canonical()
        return .reschedule(original, timing)
    }
}
