import AppKit

/// The Noise mark from assets/icon.svg, with the W163 call badge.
enum MenuIcon {
    static func image(_ badge: MenuBadge, unread: Bool = false) -> NSImage {
        let image = NSImage(size: NSSize(width: 20, height: 18), flipped: true) { _ in
            NSGraphicsContext.saveGraphicsState()
            let place = NSAffineTransform()
            // The mark spans 8.6...55.4 by 10...52 in the 64-unit icon.
            place.translateX(by: -2.5, yBy: -2.5)
            place.scale(by: 0.36)
            place.concat()
            NSColor.labelColor.setFill()
            mark.fill()
            NSGraphicsContext.restoreGraphicsState()
            if unread {
                let dot = NSRect(x: 0.5, y: 0.5, width: 5, height: 5)
                NSGraphicsContext.saveGraphicsState()
                NSGraphicsContext.current?.compositingOperation = .clear
                NSBezierPath(ovalIn: dot.insetBy(dx: -1, dy: -1)).fill()
                NSGraphicsContext.restoreGraphicsState()
                NSColor.labelColor.setFill()
                NSBezierPath(ovalIn: dot).fill()
            }
            draw(badge, in: NSRect(x: 11, y: 9, width: 8, height: 8))
            return true
        }
        // The badge carries colour, so only the plain mark is a template.
        image.isTemplate = badge == .none
        image.cacheMode = .never
        return image
    }

    private static func draw(_ badge: MenuBadge, in box: NSRect) {
        guard badge != .none, let context = NSGraphicsContext.current else { return }
        context.saveGraphicsState()
        context.compositingOperation = .clear
        NSBezierPath(ovalIn: box.insetBy(dx: -1.5, dy: -1.5)).fill()
        context.restoreGraphicsState()
        let line = NSBezierPath()
        line.lineWidth = 1.4
        switch badge {
        case .none: break
        case .quiet:
            let ring = NSBezierPath(ovalIn: box.insetBy(dx: 0.8, dy: 0.8))
            ring.lineWidth = 1.6
            NSColor.labelColor.setStroke()
            ring.stroke()
        case .speaking:
            NSColor.systemGreen.setFill()
            NSBezierPath(ovalIn: box).fill()
        case .muted:
            NSColor.systemRed.setFill()
            NSBezierPath(ovalIn: box).fill()
            line.move(to: NSPoint(x: box.minX + 2, y: box.maxY - 2))
            line.line(to: NSPoint(x: box.maxX - 2, y: box.minY + 2))
            NSColor.white.setStroke()
            line.stroke()
        case .deafened:
            NSColor.systemOrange.setFill()
            NSBezierPath(ovalIn: box).fill()
            for x in [box.midX - 1.4, box.midX + 1.4] {
                line.move(to: NSPoint(x: x, y: box.minY + 2))
                line.line(to: NSPoint(x: x, y: box.maxY - 2))
            }
            NSColor.black.setStroke()
            line.stroke()
        }
    }

    private static let mark: NSBezierPath = {
        let path = NSBezierPath()
        func move(_ x: CGFloat, _ y: CGFloat) { path.move(to: NSPoint(x: x, y: y)) }
        func to(_ x: CGFloat, _ y: CGFloat) { path.line(to: NSPoint(x: x, y: y)) }
        func by(_ x: CGFloat, _ y: CGFloat) { path.relativeLine(to: NSPoint(x: x, y: y)) }
        func curve(_ a: CGFloat, _ b: CGFloat, _ c: CGFloat, _ d: CGFloat, _ x: CGFloat, _ y: CGFloat) {
            path.relativeCurve(to: NSPoint(x: x, y: y), controlPoint1: NSPoint(x: a, y: b), controlPoint2: NSPoint(x: c, y: d))
        }
        move(9, 35.4); to(10.4, 24); curve(0.4, -3.1, 2.6, -5.3, 5.9, -6.7); to(30, 11.6)
        curve(7.3, -3.1, 13.2, 0.1, 13.9, 6.7); by(0.5, 4.3); by(-10.8, 4.6)
        curve(-0.5, -3.7, -3.5, -4.6, -6.7, -3); to(15.5, 30); curve(-2.6, 1.4, -4.6, 3.2, -6.5, 5.4); path.close()
        move(8.6, 51.3); by(1, -7.5); curve(0.6, -3.7, 2.3, -5.6, 5.8, -7.1); to(55.4, 19); by(-2.2, 17)
        curve(-0.4, 3.1, -1.6, 5.2, -4.8, 6.6); by(-10.4, 4.3); by(0.9, -8.5)
        curve(0.3, -2.9, -1.2, -4.1, -3.7, -3.9); by(-5.2, 0.4); curve(-2.7, 0.2, -4.3, 1.6, -5, 4.2)
        by(-1.1, 4.2); by(-15.3, 8); path.close()
        return path
    }()
}
