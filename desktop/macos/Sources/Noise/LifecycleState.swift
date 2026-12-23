import Foundation

/// Lock and sleep, reduced to what Noise acts on (W192 to W194).
struct LifecycleState {
    enum Step: Equatable { case lock, unlock, sleep, wake }

    private(set) var locked = false
    private(set) var slept = false
    private var asleep = false

    mutating func willSleep() -> [Step] {
        if asleep { return [] }
        asleep = true
        slept = true
        return [.sleep, .lock]
    }

    mutating func screenLocked() -> [Step] {
        if locked { return [] }
        locked = true
        return [.lock]
    }

    mutating func screenUnlocked() -> [Step] {
        locked = false
        return settle()
    }

    /// The Mac is awake and macOS has had time to say whether it is locked.
    mutating func awake(locked: Bool) -> [Step] {
        asleep = false
        self.locked = locked
        return settle()
    }

    private mutating func settle() -> [Step] {
        guard !locked, !asleep else { return [] }
        defer { slept = false }
        return slept ? [.unlock, .wake] : [.unlock]
    }
}
