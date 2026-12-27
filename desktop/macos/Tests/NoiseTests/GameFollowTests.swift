import XCTest
@testable import Noise

final class GameFollowTests: XCTestCase {
    private func window(_ id: UInt32, _ pid: pid_t, _ name: String,
                        _ parents: [(pid_t, String)] = [], area: CGFloat = 100, birth: UInt64 = 1) -> GameWindow {
        GameWindow(key: .init(id: id, pid: pid), exe: name, birth: birth, parents: parents, area: area)
    }

    private func scan(_ windows: [GameWindow], _ life: GameScan.Life = .alive,
                      hidden: [GameWindow] = []) -> GameScan {
        GameScan(baseline: Set((windows + hidden).map(\.key)), visible: windows, life: life)
    }

    private var lobby: GameWindow { window(1, 10, "leagueclientux", [(8, "leagueclient")]) }
    private var match: GameWindow { window(2, 20, "leagueoflegends", [(10, "leagueclientux")]) }

    private func follow(_ source: GameWindow, _ existing: [GameWindow] = []) -> GameFollower {
        GameFollower(source, baseline: scan(existing).baseline, permitted: true)!
    }

    func testWindowServerMetadataIncludesInvisibleBaselineButOnlyOffersVisibleWindows() {
        // Built step by step: older compilers give up on one large literal.
        let rows: [[String: Any]] = (1...5).map { (id: Int) -> [String: Any] in
            let bounds = CGRect(x: -50, y: 0, width: CGFloat(id) * 100, height: 100)
            var row: [String: Any] = [:]
            row[kCGWindowNumber as String] = NSNumber(value: id)
            row[kCGWindowOwnerPID as String] = NSNumber(value: 20)
            row[kCGWindowLayer as String] = id == 2 ? 1 : 0
            row[kCGWindowIsOnscreen as String] = NSNumber(value: id != 3)
            row[kCGWindowAlpha as String] = id == 4 ? 0.0 : 1.0
            row[kCGWindowBounds as String] = bounds.dictionaryRepresentation
            return row
        }
        var lookups = 0
        let result = GameScan.collect(rows, life: .alive) { _ in
            lookups += 1
            return match
        }
        XCTAssertEqual(lookups, 1)
        XCTAssertEqual(result.baseline.count, 5)
        XCTAssertEqual(result.visible.map(\.key.id), [1, 5])
        XCTAssertEqual(result.visible.last?.area, 50_000)
    }

    func testEligibilityAndWrappers() {
        XCTAssertNil(GameFollower(lobby, baseline: [], permitted: false))
        for name in ["finder", "excel", "steam", "java", "wow", "wine64", "crossover"] {
            XCTAssertNil(GameFollower(window(1, 10, name), baseline: [], permitted: true))
        }
        for path in ["/CrossOver Games/LeagueClient", "/opt/wine64-preloader", "WoW.exe",
                     "/Bottles/game/drive_c/Riot", "com.codeweavers.bottle"] {
            XCTAssertTrue(GameRules.wrapped(path))
        }
        XCTAssertFalse(GameRules.wrapped("/Games/League of Legends"))
        XCTAssertEqual(GameRules.name("/Applications/Minecraft.app/Contents/MacOS/launcher"), "minecraftlauncher")
    }

    func testPairsAndUnrelatedProcesses() {
        for (launcher, game) in [("riotclientux", "leagueoflegends"), ("riotclientservices", "valorant-win64-shipping"),
                                 ("battle.net", "worldofwarcraft"), ("battle.net", "hearthstone"),
                                 ("xivlauncher", "ffxiv_dx11"), ("minecraftlauncher", "minecraft.windows")] {
            var f = follow(window(1, 10, launcher))
            let target = window(3, 30, game)
            XCTAssertTrue(f.confirm(target, in: scan([target, window(4, 40, "outlook")]), at: 0))
        }
        var f = follow(lobby)
        XCTAssertNil(f.target(in: scan([window(3, 30, "valorant-win64-shipping")]), at: 0))
    }

    func testBaselineIncludesHiddenWindowsAndRefreshesOnReturn() {
        var f = follow(lobby, [match])
        XCTAssertNil(f.target(in: scan([match]), at: 0))
        let game = window(3, 30, "leagueoflegends")
        XCTAssertTrue(f.confirm(game, in: scan([match, game]), at: 1))
        f.switched(to: game, baseline: [])
        let back = scan([lobby], .exited, hidden: [match])
        XCTAssertNil(f.target(in: back, at: 2))
        XCTAssertNil(f.target(in: back, at: 3.99))
        XCTAssertTrue(f.confirm(lobby, in: back, at: 4))
        f.switched(to: lobby, baseline: back.baseline)
        XCTAssertNil(f.target(in: scan([match]), at: 5))
        XCTAssertTrue(f.confirm(game, in: scan([game]), at: 6))
    }

    func testAncestryTiersCompetingLauncherAndStaleResults() {
        var f = follow(lobby)
        let other = window(3, 30, "leagueoflegends", [(11, "leagueclientux")])
        let sibling = window(4, 40, "leagueoflegends", [(8, "leagueclient")])
        let unproven = window(5, 50, "leagueoflegends")
        XCTAssertNil(f.target(in: scan([other]), at: 0))
        XCTAssertTrue(f.confirm(sibling, in: scan([other, unproven, sibling]), at: 1))
        XCTAssertTrue(f.confirm(match, in: scan([sibling, match]), at: 2))
        let second = window(6, 60, "leagueoflegends", match.parents, area: 500)
        XCTAssertNil(f.target(in: scan([match, second]), at: 3))
        XCTAssertFalse(f.confirm(match, in: scan([match, second]), at: 3))
        XCTAssertFalse(f.confirm(match, in: scan([window(2, 20, match.exe, birth: 2)]), at: 4))
        XCTAssertFalse(f.confirm(match, in: scan([]), at: 5))
    }

    func testMinecraftRequiresSelectedLauncherInAncestry() {
        let prism = window(1, 10, "prismlauncher")
        var f = follow(prism)
        let java = window(2, 20, "java", [(11, "sh"), (10, "prismlauncher")])
        let unrelated = window(3, 30, "java", [(40, "prismlauncher")])
        XCTAssertNil(f.target(in: scan([unrelated, window(4, 50, "java")]), at: 0))
        XCTAssertTrue(f.confirm(java, in: scan([unrelated, java]), at: 1))
        let equal = window(4, 20, "java", java.parents)
        XCTAssertNil(f.target(in: scan([java, equal]), at: 2))
        let bigger = window(5, 20, "java", java.parents, area: 200)
        XCTAssertTrue(f.confirm(bigger, in: scan([java, bigger]), at: 2))
        f.switched(to: java, baseline: [])
        XCTAssertTrue(f.confirm(bigger, in: scan([bigger]), at: 3))
    }

    func testMinimisedMatchLoadingWindowAndReconnect() {
        let main = window(3, 20, match.exe)
        var f = follow(match, [main])
        XCTAssertNil(f.target(in: scan([main, lobby], .exited, hidden: [match]), at: 0))
        XCTAssertNil(f.target(in: scan([main, lobby], .exited, hidden: [match]), at: 50))
        XCTAssertTrue(f.confirm(main, in: scan([main]), at: 51))
        f.switched(to: main, baseline: [])
        let reconnect = window(4, 40, match.exe)
        XCTAssertNil(f.target(in: scan([reconnect]), at: 52))
        XCTAssertTrue(f.confirm(reconnect, in: scan([reconnect], .exited), at: 53))
    }

    func testReturnPrefersExactThenRankedClientNeverRiot() {
        let renderer = window(4, 40, "leagueclientuxrender")
        let riot = window(5, 50, "riotclientux")
        var f = follow(match)
        XCTAssertNil(f.target(in: scan([riot], .exited), at: 0))
        XCTAssertNil(f.target(in: scan([riot], .exited), at: 3))
        XCTAssertTrue(f.confirm(lobby, in: scan([renderer, lobby], .exited), at: 4))
        f = follow(renderer)
        f.switched(to: match, baseline: [])
        XCTAssertNil(f.target(in: scan([], .exited), at: 5))
        XCTAssertTrue(f.confirm(renderer, in: scan([lobby, renderer], .exited), at: 7))
        let relaunched = window(6, 60, "leagueclientux")
        XCTAssertTrue(f.confirm(relaunched, in: scan([relaunched], .exited), at: 8))
    }

    func testFailedLookupAndExitGraceResetOnRecovery() {
        var f = follow(match)
        let unknown = scan([lobby], .unknown)
        XCTAssertNil(f.target(in: unknown, at: 0))
        XCTAssertNil(f.target(in: unknown, at: 29))
        XCTAssertNil(f.target(in: scan([lobby]), at: 30))
        XCTAssertNil(f.target(in: unknown, at: 31))
        XCTAssertNil(f.target(in: unknown, at: 60.99))
        XCTAssertNil(f.target(in: unknown, at: 61))
        XCTAssertNil(f.target(in: unknown, at: 62.99))
        XCTAssertTrue(f.confirm(lobby, in: unknown, at: 63))
        XCTAssertNil(f.target(in: scan([lobby]), at: 64))
        XCTAssertNil(f.target(in: scan([lobby], .exited), at: 65))
    }

    func testFailureCooldownAndHardCloseDeadline() {
        var f = follow(lobby)
        f.failed(match, at: 1)
        XCTAssertNil(f.target(in: scan([match]), at: 3.99))
        XCTAssertTrue(f.current.matches(lobby))
        XCTAssertTrue(f.confirm(match, in: scan([match]), at: 4))
        f.switched(to: match, baseline: [])
        f.closed(at: 5)
        XCTAssertNil(f.target(in: scan([lobby], .exited), at: 5))
        f.closed(at: 6)
        XCTAssertTrue(f.confirm(lobby, in: scan([lobby], .exited), at: 7))
        XCTAssertFalse(f.confirm(lobby, in: scan([lobby], .exited), at: 8))
    }
}
