import XCTest
@testable import Noise

final class NotificationPolicyTests: XCTestCase {
    private func content(_ kind: String, _ body: String, sharing: Bool = false) -> NotificationContent? {
        NotificationPolicy.content(.init(title: "Northstar", body: body, channelId: 1, silent: nil, kind: kind), server: "a.example", sharingScreen: sharing)
    }

    func testDirectMessagesShowOnlyTheSender() {
        XCTAssertEqual(content("dm", "New message from Mara")?.body, "New message from Mara")
        XCTAssertEqual(content("dm", "Can you join us?")?.body, "New direct message")
        XCTAssertEqual(content("dm", "Can you\njoin?")?.body, "New direct message")
        XCTAssertNil(content("unknown", "x"))
    }

    func testScreenSharingHidesPersonalBanners() {
        XCTAssertNil(content("dm", "New message from Mara", sharing: true))
        XCTAssertNil(content("invite", "Mara invites you to Lounge", sharing: true))
        XCTAssertNotNil(content("other", "New message in #general", sharing: true))
    }

    func testTextIsOneCleanLine() {
        XCTAssertEqual(HostText.line(" a\nb\u{202E}c ", 10), "a b c")
        XCTAssertEqual(HostText.line("abcdef", 3), "abc")
    }
}
