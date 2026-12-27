import AppKit

@MainActor
final class OverlayView: NSView {
    override var isFlipped: Bool { true }
    var members: [OverlayMember] = [] {
        didSet { if oldValue != members { needsDisplay = true } }
    }

    override func draw(_ dirtyRect: NSRect) {
        guard let context = NSGraphicsContext.current?.cgContext else { return }
        context.clear(bounds)
        for (index, member) in members.enumerated() {
            let top = CGFloat(index) * OverlayScreen.row
            if top >= bounds.height { break }
            context.saveGState()
            context.translateBy(x: 0, y: top)
            draw(member, in: context)
            context.restoreGState()
        }
    }

    private func draw(_ member: OverlayMember, in context: CGContext) {
        // Windows stores premultiplied BGRA. Use straight sRGB for AppKit.
        func color(_ r: CGFloat, _ g: CGFloat, _ b: CGFloat, _ a: CGFloat = 255) -> NSColor {
            NSColor(srgbRed: r / a, green: g / a, blue: b / a, alpha: a / 255)
        }
        let green = color(77, 212, 138)
        let active = member.speaking
        let plate = CGRect(x: 22, y: 6, width: 159, height: 32)
        (active ? color(19, 47, 38, 238) : color(14, 16, 20, 216)).setFill()
        NSBezierPath(roundedRect: plate, xRadius: 10, yRadius: 10).fill()

        let style = NSMutableParagraphStyle()
        style.lineBreakMode = .byTruncatingTail
        let attributes: [NSAttributedString.Key: Any] = [
            .font: NSFont.systemFont(ofSize: 14, weight: .semibold), .paragraphStyle: style,
            .foregroundColor: active ? color(190, 255, 196) : color(241, 242, 246)
        ]
        let label = member.name as NSString
        let height = ceil(label.size(withAttributes: attributes).height)
        label.draw(in: CGRect(x: 48, y: floor(22 - height / 2), width: 110, height: height), withAttributes: attributes)

        if member.muted {
            let red = color(248, 112, 112)
            red.setFill()
            red.setStroke()
            NSBezierPath(roundedRect: CGRect(x: 165.5, y: 15.5, width: 5, height: 9), xRadius: 2.5, yRadius: 2.5).fill()
            let mic = NSBezierPath()
            mic.appendArc(withCenter: CGPoint(x: 168, y: 22), radius: 5, startAngle: 0, endAngle: 180)
            mic.move(to: CGPoint(x: 168, y: 27))
            mic.line(to: CGPoint(x: 168, y: 29))
            mic.lineWidth = 1.6
            mic.stroke()
            let slash = NSBezierPath()
            slash.move(to: CGPoint(x: 162, y: 16))
            slash.line(to: CGPoint(x: 174, y: 28))
            color(17, 19, 24).setStroke()
            slash.lineWidth = 4
            slash.stroke()
            red.setStroke()
            slash.lineWidth = 1.8
            slash.stroke()
        } else if active {
            green.setFill()
            for (i, h) in [3, 7, 4].enumerated() {
                CGRect(x: 163 + 4 * i, y: 22 - h, width: 2, height: 2 * h).fill()
            }
        }

        func circle(_ radius: CGFloat, _ fill: NSColor) {
            fill.setFill()
            context.fillEllipse(in: CGRect(x: 22 - radius, y: 22 - radius, width: 2 * radius, height: 2 * radius))
        }
        circle(20.5, color(11, 12, 14, 245))
        circle(19, active ? green : color(54, 62, 73))
        circle(active ? 16.5 : 18, color(18, 20, 24))
        context.addEllipse(in: CGRect(x: 6.5, y: 6.5, width: 31, height: 31))
        context.clip()
        circle(16, color(51, 57, 68))
        if let data = member.avatar, let provider = CGDataProvider(data: data as CFData),
           let image = CGImage(width: 32, height: 32, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: 128,
                               space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: .init(rawValue: CGImageAlphaInfo.last.rawValue),
                               provider: provider, decode: nil, shouldInterpolate: true, intent: .defaultIntent) {
            context.translateBy(x: 6, y: 38)
            context.scaleBy(x: 1, y: -1)
            context.draw(image, in: CGRect(x: 0, y: 0, width: 32, height: 32))
        } else {
            color(168, 176, 180).setFill()
            context.fillEllipse(in: CGRect(x: 17, y: 13, width: 10, height: 10))
            context.fillEllipse(in: CGRect(x: 12, y: 25, width: 20, height: 20))
        }
    }
}
