import AppKit
import CoreText

/// Native equivalents of the dark and light roles in src/browser/tokens.css.
/// Use the same variable font without registering or installing it.
@MainActor
final class LauncherStyle {
    static let shared = LauncherStyle(font: Bundle.main.url(forResource: "Figtree-Variable", withExtension: "woff2"),
                                      mark: Bundle.main.url(forResource: "wordmark", withExtension: "svg"))
    private let descriptor: CTFontDescriptor?
    private var fonts: [Int: NSFont] = [:]
    let mark: NSImage?

    init(font: URL?, mark: URL?) {
        let bytes = font.flatMap { try? Data(contentsOf: $0) }
        descriptor = bytes.flatMap { (CTFontManagerCreateFontDescriptorsFromData($0 as CFData) as? [CTFontDescriptor])?.first }
        self.mark = mark.flatMap(NSImage.init(contentsOf:))
        self.mark?.isTemplate = true
    }

    func font(_ size: Int, _ weight: Int = 500) -> NSFont {
        let key = size * 1000 + weight
        if let font = fonts[key] { return font }
        let font: NSFont
        if let descriptor {
            let style = CTFontDescriptorCreateCopyWithVariation(descriptor, 0x77676874 as NSNumber, CGFloat(weight))
            font = CTFontCreateWithFontDescriptor(style, CGFloat(size), nil) as NSFont
        } else {
            font = .systemFont(ofSize: CGFloat(size), weight: weight >= 600 ? .semibold : .regular)
        }
        fonts[key] = font
        return font
    }

    private static func pair(_ dark: Int, _ light: Int) -> NSColor {
        NSColor(name: nil) { appearance in
            let rgb = appearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua ? dark : light
            return NSColor(srgbRed: CGFloat(rgb >> 16) / 255, green: CGFloat(rgb >> 8 & 255) / 255,
                           blue: CGFloat(rgb & 255) / 255, alpha: 1)
        }
    }

    static let background = pair(0x121214, 0xf6f6f7)
    static let raised = pair(0x18181b, 0xffffff)
    static let hover = pair(0x1f1f23, 0xe6e6ea)
    static let pressed = pair(0x27272c, 0xdadadf)
    static let text = pair(0xececef, 0x18181b)
    static let secondary = pair(0xa8a8b0, 0x3f3f46)
    static let meta = pair(0x8b8b94, 0x5c5c66)
    static let line = pair(0x2d2d30, 0xe0e0e1)
    static let border = pair(0x38383b, 0xccccce)
    static let accent = pair(0xffb562, 0x8a4b00)
    static let ink = pair(0x1c150f, 0xffffff)
    static let green = pair(0x3ecf8e, 0x146c43)
    static let red = pair(0xf25f5c, 0xb42318)
    static let live = pair(0xc62f2f, 0xc62f2f)
    static let blue = pair(0x7aa7ff, 0x1d4ed8)
    static let markInk = pair(0xffffff, 0x19191c)

    static func fill(_ rect: CGRect, _ color: NSColor, radius: CGFloat = 8, stroke: NSColor? = nil) {
        color.setFill()
        NSBezierPath(roundedRect: rect, xRadius: radius, yRadius: radius).fill()
        if let stroke {
            stroke.setStroke()
            NSBezierPath(roundedRect: rect.insetBy(dx: 0.5, dy: 0.5), xRadius: radius, yRadius: radius).stroke()
        }
    }

    static func label(_ text: String, in rect: CGRect, font: NSFont, color: NSColor, align: NSTextAlignment = .left,
                      truncation: NSLineBreakMode = .byTruncatingTail) {
        let format = NSMutableParagraphStyle()
        format.alignment = align
        format.lineBreakMode = truncation
        let height = ceil(font.ascender - font.descender + font.leading)
        let box = CGRect(x: rect.minX, y: (rect.midY - height / 2).rounded(), width: max(0, rect.width), height: height + 1)
        (text as NSString).draw(in: box, withAttributes: [.font: font, .foregroundColor: color, .paragraphStyle: format])
    }

    static func symbol(_ name: String, _ rect: CGRect, _ color: NSColor) {
        guard let icon = NSImage(systemSymbolName: name, accessibilityDescription: nil) else { return }
        let config = NSImage.SymbolConfiguration(pointSize: rect.height, weight: .medium)
            .applying(.init(paletteColors: [color]))
        let image = icon.withSymbolConfiguration(config) ?? icon
        let factor = min(rect.width / image.size.width, rect.height / image.size.height)
        let w = image.size.width * factor, h = image.size.height * factor
        image.draw(in: CGRect(x: rect.midX - w/2, y: rect.midY - h/2, width: w, height: h),
                   from: .zero, operation: .sourceOver, fraction: 1, respectFlipped: true, hints: nil)
    }

    func textField(_ field: NSTextField, placeholder: String) {
        field.isBordered = false
        field.drawsBackground = false
        field.font = font(14)
        field.textColor = Self.text
        field.placeholderAttributedString = NSAttributedString(string: placeholder, attributes: [
            .foregroundColor: Self.meta, .font: font(14)
        ])
        field.setAccessibilityLabel(placeholder)
        field.cell?.usesSingleLineMode = true
        field.cell?.isScrollable = true
        field.cell?.sendsActionOnEndEditing = false
        field.focusRingType = .exterior
    }

    func caption(_ text: String, font: NSFont, color: NSColor? = nil) -> NSTextField {
        let label = NSTextField(wrappingLabelWithString: text)
        label.textColor = color ?? Self.secondary
        label.font = font
        label.lineBreakMode = .byWordWrapping
        label.maximumNumberOfLines = 0
        return label
    }
}

/// Text fields occupy the centre of their drawn background. Clicks in
/// the padding should focus the editor too.
@MainActor
class LauncherFieldGroup: NSView {
    override var isFlipped: Bool { true }

    override func hitTest(_ point: NSPoint) -> NSView? {
        let hit = super.hitTest(point)
        guard hit === self else { return hit }
        let local = convert(point, from: superview)
        return subviews.first {
            guard let field = $0 as? NSTextField, field.isEditable, !field.isHidden else { return false }
            return field.frame.insetBy(dx: -10, dy: -10).contains(local)
        } ?? self
    }
}

/// Keep native button activation, tracking and accessibility even for the
/// full-row actions. Only the appearance and keyboard focus are custom.
@MainActor
class LauncherButton: NSButton {
    enum Kind { case primary, secondary, quiet, row, more, disclosure }
    let style: LauncherStyle
    let kind: Kind
    var run: () -> Void = {}
    var expanded = false { didSet { needsDisplay = true } }
    private var hovered = false { didSet { needsDisplay = true } }
    private var tracking: NSTrackingArea?

    init(_ title: String, _ kind: Kind, _ style: LauncherStyle) {
        self.style = style
        self.kind = kind
        super.init(frame: .zero)
        isBordered = false
        self.title = title
        setAccessibilityLabel(title)
        target = self
        action = #selector(activate)
        focusRingType = .none
    }

    @available(*, unavailable) required init?(coder: NSCoder) { nil }

    @objc private func activate() { run() }
    override var isFlipped: Bool { true }
    override var acceptsFirstResponder: Bool { isEnabled }
    override func becomeFirstResponder() -> Bool {
        guard super.becomeFirstResponder() else { return false }
        scrollToVisible(bounds.insetBy(dx: 0, dy: -6))
        needsDisplay = true
        return true
    }
    override func resignFirstResponder() -> Bool { needsDisplay = true; return super.resignFirstResponder() }
    override func keyDown(with event: NSEvent) {
        if event.keyCode == 36 || event.keyCode == 76 {
            if !event.isARepeat { performClick(nil) }
        } else { super.keyDown(with: event) }
    }
    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let tracking { removeTrackingArea(tracking) }
        let area = NSTrackingArea(rect: bounds, options: [.inVisibleRect, .mouseEnteredAndExited, .activeInKeyWindow],
                                  owner: self, userInfo: nil)
        addTrackingArea(area)
        tracking = area
    }
    override func mouseEntered(with event: NSEvent) { hovered = true }
    override func mouseExited(with event: NSEvent) { hovered = false }

    override func draw(_ dirtyRect: NSRect) {
        let over = isEnabled && hovered
        if kind == .primary {
            LauncherStyle.fill(bounds, LauncherStyle.accent.withAlphaComponent(isHighlighted ? 0.8 : 1))
        } else if kind == .secondary || isHighlighted || over {
            LauncherStyle.fill(bounds, isHighlighted || (kind == .secondary && over) ? LauncherStyle.pressed : LauncherStyle.hover)
        }
        drawContent(over)
        if let window, window.firstResponder === self {
            (kind == .primary ? LauncherStyle.ink : LauncherStyle.accent).setStroke()
            let focus = NSBezierPath(roundedRect: bounds.insetBy(dx: 1, dy: 1), xRadius: 7, yRadius: 7)
            focus.lineWidth = 2
            focus.stroke()
        }
    }

    func drawContent(_ over: Bool) {
        switch kind {
        case .more:
            LauncherStyle.symbol("ellipsis", bounds.insetBy(dx: 6, dy: 6), over ? LauncherStyle.text : LauncherStyle.secondary)
        case .disclosure:
            LauncherStyle.symbol("shield", CGRect(x: 12, y: bounds.midY - 9, width: 18, height: 18), LauncherStyle.secondary)
            LauncherStyle.label(title, in: bounds.insetBy(dx: 40, dy: 0), font: style.font(14, 600), color: LauncherStyle.text)
            LauncherStyle.symbol(expanded ? "chevron.down" : "chevron.right",
                                 CGRect(x: bounds.maxX - 30, y: bounds.midY - 6, width: 12, height: 12), LauncherStyle.secondary)
        case .quiet:
            LauncherStyle.label(title, in: bounds.insetBy(dx: 6, dy: 0), font: style.font(12, 600),
                                color: !isEnabled ? LauncherStyle.meta : (over ? LauncherStyle.text : LauncherStyle.secondary), align: .center)
        default:
            LauncherStyle.label(title, in: bounds, font: style.font(14, 650),
                                color: kind == .primary ? LauncherStyle.ink : LauncherStyle.text, align: .center)
        }
    }
}
