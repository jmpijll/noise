import AppKit

/// Metadata only. A window number is not an identity without its owner, and
/// a PID can be reused while ScreenCaptureKit is preparing a stream.
extension GameWindow {
    private static func process(_ pid: pid_t) -> (path: String, birth: UInt64)? {
        var info = proc_bsdinfo()
        let size = Int32(MemoryLayout.size(ofValue: info))
        guard proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, size) == size else { return nil }
        var path = [CChar](repeating: 0, count: 4 * Int(MAXPATHLEN))
        guard proc_pidpath(pid, &path, UInt32(path.count)) > 0 else { return nil }
        return (String(cString: path), info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
    }

    var life: GameScan.Life {
        guard let app = Self.process(key.pid) else { return errno == ESRCH ? .exited : .unknown }
        return app.birth == birth && GameRules.name(app.path) == exe ? .alive : .exited
    }

    static func identify(_ key: Key, watching: GameWindow? = nil) -> GameWindow? {
        guard let app = process(key.pid), !GameRules.wrapped(app.path) else { return nil }
        let exe = GameRules.name(app.path)
        if let source = watching?.exe {
            let relevant = GameRules.launcher(source) ? GameRules.pair(source, exe)
                : exe == source || GameRules.launcher(exe)
            guard relevant else { return nil }
        }
        let bundle = NSRunningApplication(processIdentifier: key.pid)?.bundleIdentifier
        guard !GameRules.wrapped(bundle ?? ""), GameRules.launcher(exe) ||
            GameRules.classify(bundle: bundle, executable: app.path, pid: key.pid) == .game else { return nil }
        let parents = GameRules.ancestors(key.pid)
        guard !parents.contains(where: { GameRules.wrapped($0.path) }) else { return nil }
        return GameWindow(key: key, exe: exe, birth: app.birth,
                          parents: parents.map { ($0.pid, GameRules.name($0.path)) })
    }
}

extension GameScan {
    /// Include hidden and minimised windows in the baseline, never as targets.
    static func read(watching current: GameWindow? = nil) -> GameScan? {
        guard CGPreflightScreenCaptureAccess(), !CaptureLock.isLocked(),
              let list = CGWindowListCopyWindowInfo([.optionAll, .excludeDesktopElements], kCGNullWindowID)
                as? [[String: Any]] else { return nil }
        return collect(list, life: current?.life ?? .unknown) { key in
            guard let current else { return nil }
            return GameWindow.identify(key, watching: current)
        }
    }

    static func collect(_ list: [[String: Any]], life: Life, identify: (GameWindow.Key) -> GameWindow?) -> Self {
        var scan = GameScan(baseline: [], visible: [], life: life)
        var seen = Set<pid_t>(), apps: [pid_t: GameWindow] = [:]
        for row in list {
            guard let id = row[kCGWindowNumber as String] as? UInt32, id > 0,
                  let pid = row[kCGWindowOwnerPID as String] as? pid_t, pid > 1 else { continue }
            let key = GameWindow.Key(id: id, pid: pid)
            scan.baseline.insert(key)
            guard row[kCGWindowLayer as String] as? Int == 0,
                  row[kCGWindowIsOnscreen as String] as? Bool == true,
                  (row[kCGWindowAlpha as String] as? Double ?? 0) > 0,
                  let frame = CaptureObservation.windowFrame(row), frame.width > 1, frame.height > 1,
                  (frame.width * frame.height).isFinite else { continue }
            if seen.insert(pid).inserted { apps[pid] = identify(key) }
            guard let app = apps[pid] else { continue }
            scan.visible.append(GameWindow(key: key, exe: app.exe, birth: app.birth, parents: app.parents,
                                           area: frame.width * frame.height))
        }
        return scan
    }
}
