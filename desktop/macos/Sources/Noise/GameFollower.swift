import Foundation

struct GameWindow {
    struct Key: Hashable {
        let id: UInt32
        let pid: pid_t
    }

    let key: Key
    let exe: String
    let birth: UInt64
    var parents: [(pid: pid_t, exe: String)] = []
    var area: CGFloat = 0

    func matches(_ other: Self) -> Bool {
        key == other.key && exe == other.exe && birth == other.birth
    }
}

struct GameScan {
    enum Life { case alive, exited, unknown }

    var baseline: Set<GameWindow.Key>
    var visible: [GameWindow]
    var life: Life
}

/// A decision is provisional until the exact same candidate wins a fresh scan.
/// All times are monotonic seconds. No picker, capture or process access here.
struct GameFollower {
    private(set) var current: GameWindow
    private var origin: GameWindow?
    private var baseline: Set<GameWindow.Key>
    private var failed: [GameWindow.Key: TimeInterval] = [:]
    private var unknownSince: TimeInterval?
    private var exitedSince: TimeInterval?
    private(set) var closedAt: TimeInterval?

    var onGame: Bool { !GameRules.launcher(current.exe) }

    init?(_ source: GameWindow, baseline: Set<GameWindow.Key>, permitted: Bool) {
        guard permitted, GameRules.launcher(source.exe) || source.exe == "leagueoflegends" else { return nil }
        current = source
        if GameRules.launcher(source.exe) { origin = source }
        self.baseline = baseline.union([source.key])
    }

    mutating func closed(at now: TimeInterval) {
        guard closedAt == nil else { return }
        closedAt = now
        if let origin { failed[origin.key] = nil } else { failed.removeAll() }
    }

    func expired(at now: TimeInterval) -> Bool {
        guard let closedAt else { return false }
        return now - closedAt >= 3
    }

    mutating func failed(_ window: GameWindow, at now: TimeInterval) {
        failed[window.key] = now
    }

    mutating func switched(to window: GameWindow, baseline: Set<GameWindow.Key>) {
        current = window
        closedAt = nil
        unknownSince = nil
        exitedSince = nil
        if !onGame {
            origin = window
            self.baseline = baseline
        }
        self.baseline.insert(window.key)
    }

    private func lineage(_ window: GameWindow) -> Int {
        guard let origin else { return 1 }
        if let parent = window.parents.first(where: { $0.pid == origin.key.pid }) {
            return parent.exe == origin.exe ? 3 : 0
        }
        if window.exe == "java" || window.exe == "javaw" { return 0 }
        var tier = 1
        for parent in window.parents where GameRules.launcher(parent.exe) {
            if origin.parents.contains(where: { $0.pid == parent.pid && $0.exe == parent.exe }) {
                tier = 2
            } else if parent.exe == origin.exe || baseline.contains(where: { $0.pid == parent.pid }) {
                return 0
            }
        }
        return tier
    }

    private func best(_ windows: [GameWindow], rank: (GameWindow) -> Int) -> GameWindow? {
        let scored = windows.map { (rank($0), $0) }
        guard let top = scored.map(\.0).max(), top > 0 else { return nil }
        let tied = scored.filter { $0.0 == top }.map(\.1)
        guard Set(tied.map(\.key.pid)).count == 1 else { return nil }
        guard let largest = tied.max(by: { $0.area < $1.area }),
              !tied.contains(where: { $0.key != largest.key && $0.area == largest.area }) else { return nil }
        return largest
    }

    mutating func confirm(_ candidate: GameWindow, in scan: GameScan, at now: TimeInterval) -> Bool {
        target(in: scan, at: now)?.matches(candidate) == true
    }

    mutating func target(in scan: GameScan, at now: TimeInterval) -> GameWindow? {
        guard !expired(at: now) else { return nil }
        failed = failed.filter { now - $0.value < 3 }
        let available = scan.visible.filter { $0.key != current.key && failed[$0.key] == nil }
        if !onGame {
            return best(available) { window in
                guard !baseline.contains(window.key), GameRules.pair(current.exe, window.exe) else { return 0 }
                return lineage(window)
            }
        }

        // A minimised window still exists. Do not follow a dialog or another Space.
        if closedAt == nil, scan.baseline.contains(current.key) {
            unknownSince = nil
            exitedSince = nil
            return nil
        }
        let same = available.filter {
            $0.key.pid == current.key.pid && $0.birth == current.birth && $0.exe == current.exe
                && (current.exe != "java" && current.exe != "javaw" || lineage($0) == 3)
        }
        if let replacement = best(same, rank: { _ in 1 }) { return replacement }

        if scan.life != .unknown { unknownSince = nil }
        if scan.life == .unknown, unknownSince == nil { unknownSince = now }
        if scan.life == .alive || unknownSince.map({ now - $0 < 30 }) == true {
            exitedSince = nil
            return nil
        }
        if current.exe == "leagueoflegends",
           let match = best(available, rank: {
               $0.exe == current.exe && !baseline.contains($0.key) ? lineage($0) : 0
           }) { return match }

        if exitedSince == nil { exitedSince = now }
        guard let exitedSince, now - exitedSince >= 2 else { return nil }
        if let origin, let exact = available.first(where: { $0.matches(origin) }) { return exact }
        return best(available) { window in
            if origin == nil || GameRules.league.contains(origin?.exe ?? "") {
                guard let index = GameRules.league.firstIndex(of: window.exe) else { return 0 }
                return GameRules.league.count - index
            }
            return window.exe == origin?.exe ? 1 : 0
        }
    }
}
