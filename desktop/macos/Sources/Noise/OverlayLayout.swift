import AppKit

struct OverlayScreen {
    let frame: CGRect
    let safe: CGRect

    init(frame: CGRect, visible: CGRect, insets: NSEdgeInsets) {
        self.frame = frame
        let usable = CGRect(x: frame.minX + insets.left, y: frame.minY + insets.bottom,
                            width: frame.width - insets.left - insets.right,
                            height: frame.height - insets.top - insets.bottom)
        safe = visible.intersection(usable)
    }

    /// The first screen owns the menu bar and the origin of both coordinate systems.
    static func placement(quartz: CGRect, screens: [Self], kind: GameRules.Kind,
                          corner: OverlayCorner, count: Int) -> CGRect? {
        guard kind != .excluded, corner != .off, let primary = screens.first,
              !quartz.isEmpty, !quartz.isInfinite, quartz.minX.isFinite, quartz.maxX.isFinite,
              quartz.minY.isFinite, quartz.maxY.isFinite else { return nil }
        let window = CGRect(x: quartz.minX, y: primary.frame.maxY - quartz.maxY,
                            width: quartz.width, height: quartz.height)
        func overlap(_ screen: Self) -> CGFloat {
            let rect = window.intersection(screen.frame)
            return rect.isNull ? 0 : rect.width * rect.height
        }
        guard let screen = screens.max(by: { overlap($0) < overlap($1) }),
              kind == .game || window.contains(screen.frame) else { return nil }
        let area = window.intersection(screen.safe)
        guard !area.isNull, area.width >= width + 36 else { return nil }
        var rows = min(count, OverlayMember.limit)
        while rows > 0 && CGFloat(rows) * row + 36 > area.height { rows -= 1 }
        guard rows > 0 else { return nil }
        let height = CGFloat(rows) * row
        let right = corner == .topRight || corner == .bottomRight
        let bottom = corner == .bottomLeft || corner == .bottomRight
        return CGRect(x: (right ? area.maxX - 18 - width : area.minX + 18).rounded(),
                      y: (bottom ? area.minY + 18 : area.maxY - 18 - height).rounded(),
                      width: width, height: height)
    }

    static let width: CGFloat = 184
    static let row: CGFloat = 44
}
