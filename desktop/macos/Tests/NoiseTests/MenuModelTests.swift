import XCTest
@testable import Noise

final class MenuModelTests: XCTestCase {
    private func call(_ fields: String = "") throws -> HostCallState {
        let json = """
        {"connected":true,"channel":3,"room":"Lounge","muted":false,"deafened":false,"listening":false,"speaking":false,"live":true,
        "inputs":[{"id":"1:a","name":"USB"},{"id":"1:b","name":"Built-in"}],"outputs":[{"id":"1:o","name":"Speakers"}],"input":"1:a","output":null\(fields)}
        """
        return try JSONDecoder().decode(HostCallState.self, from: Data(json.utf8))
    }

    private func titles(_ entries: [MenuEntry]) -> [String] {
        entries.flatMap { entry -> [String] in
            switch entry {
            case .separator: return ["-"]
            case .label(let title), .action(let title, _, _, _): return [title]
            case .submenu(let title, let inner): return [title] + titles(inner).map { "  " + $0 }
            }
        }
    }

    func testBadgePrecedence() throws {
        var state = try call()
        XCTAssertEqual(state.badge, .quiet)
        state.speaking = true
        XCTAssertEqual(state.badge, .speaking)
        state.muted = true
        XCTAssertEqual(state.badge, .muted)
        state.deafened = true
        XCTAssertEqual(state.badge, .deafened)
        XCTAssertEqual(HostCallState.idle.badge, .none)
    }

    func testMenuDuringACall() throws {
        XCTAssertEqual(titles(MenuModel.entries(call: try call(), share: nil)), [
            "Lounge · Mic on", "-", "Mute Microphone", "Deafen", "Audio Devices", "  Microphone", "  USB", "  Switch live to Built-in",
            "  -", "  Output", "  Speakers", "  -", "  Voice & Audio…", "-", "Share Screen…", "-", "Leave Call", "-", "Open Noise", "Quit Noise"])
        XCTAssertEqual(titles(MenuModel.entries(call: .idle, share: nil)), ["Open Noise", "Quit Noise"])
    }

    func testStopSharingFollowsSharing() throws {
        let share = HostShareState(title: "Sketchbook", paused: true, canResume: true, audio: "app", muted: false)
        let all = titles(MenuModel.entries(call: try call(), share: share)).filter { !$0.hasPrefix("  ") }
        XCTAssertEqual(all[0], "Lounge · Mic on · Sharing paused")
        let at = try XCTUnwrap(all.firstIndex(of: "Resume Sketchbook"))
        XCTAssertEqual(Array(all[at...].prefix(5)), ["Resume Sketchbook", "Sharing · Sketchbook", "Stop Sharing", "-", "Leave Call"])
    }

    func testOnlyALiveMicOffersToSwitchLive() throws {
        var state = try call()
        state.live = false
        XCTAssertFalse(titles(MenuModel.entries(call: state, share: nil)).contains { $0.contains("Switch live") })
    }

    func testStaleChoicesDoNothing() throws {
        var state = try call()
        XCTAssertEqual(MenuModel.event(.setMuted(true), call: state)?["action"] as? String, "toggle-mute")
        XCTAssertEqual(MenuModel.event(.selectInput("1:b", live: true), call: state)?["id"] as? String, "1:b")
        XCTAssertNil(MenuModel.event(.selectInput("0:b", live: true), call: state), "an old device list")
        XCTAssertNil(MenuModel.event(.selectInput("1:b", live: false), call: state), "now live")
        state.live = false
        XCTAssertNil(MenuModel.event(.selectInput("1:b", live: true), call: state), "no longer live")
        state.muted = true
        XCTAssertNil(MenuModel.event(.setMuted(true), call: state), "already muted")
        state.canToggle = false
        XCTAssertNil(MenuModel.event(.setMuted(false), call: state))
        XCTAssertNil(MenuModel.event(.leave, call: .idle))
    }

    func testDisconnectedClears() throws {
        let state = try JSONDecoder().decode(HostCallState.self, from: Data("{\"connected\":false,\"room\":\"Lounge\",\"muted\":true}".utf8))
        XCTAssertEqual(state, .idle)
    }

    func testMutedIsNeverLive() throws {
        let json = "{\"connected\":true,\"live\":true,\"muted\":true}"
        XCTAssertFalse(try JSONDecoder().decode(HostCallState.self, from: Data(json.utf8)).live)
    }

    func testListenOnlyAndDeafenedMenuGuards() throws {
        // Listen only with muted omitted must still emit Unmute (.setMuted(false)), never .setMuted(true), and never Switch live.
        let listenJSON = """
        {"connected":true,"room":"Lounge","listening":true,"muted":false,"live":true,"canToggle":true,
        "inputs":[{"id":"1:a","name":"USB"},{"id":"1:b","name":"Built-in"}],"input":"1:a"}
        """
        let listenState = try JSONDecoder().decode(HostCallState.self, from: Data(listenJSON.utf8))
        XCTAssertFalse(listenState.live)
        let entries = MenuModel.entries(call: listenState, share: nil)
        XCTAssertTrue(entries.contains(.action("Unmute Microphone", .setMuted(false), enabled: true, checked: false)))
        XCTAssertFalse(titles(entries).contains { $0.contains("Switch live") })
        XCTAssertEqual(MenuModel.event(.setMuted(false), call: listenState)?["action"] as? String, "toggle-mute")

        // If mic activated while menu stayed open, stale .setMuted(false) must do nothing.
        var activeState = listenState
        activeState.listening = false
        activeState.muted = false
        activeState.live = true
        XCTAssertNil(MenuModel.event(.setMuted(false), call: activeState))

        // Deafened in Listen only forces canToggle off and refuses toggle-mute (V25).
        let deafListenJSON = "{\"connected\":true,\"room\":\"Lounge\",\"listening\":true,\"deafened\":true,\"canToggle\":true}"
        let deafListen = try JSONDecoder().decode(HostCallState.self, from: Data(deafListenJSON.utf8))
        XCTAssertFalse(deafListen.canToggle)
        XCTAssertTrue(MenuModel.entries(call: deafListen, share: nil).contains(.action("Unmute Microphone", .setMuted(false), enabled: false, checked: false)))
        XCTAssertNil(MenuModel.event(.setMuted(false), call: deafListen))
    }
}
