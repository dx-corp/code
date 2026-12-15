// A synthetic desktop target. Only the test runner reads stdout. No network or disk writes.
import AppKit

struct Order: Codable {
    let id: String
    let flagged: Bool
    let draft: String
    let edited: Bool
    let submissions: Int
}

// AX and programmatic writes can bypass the text editor's change notification.
@MainActor
final class DraftField: NSTextField {
    private(set) var edited = false

    override var stringValue: String {
        didSet { if oldValue != stringValue { edited = true } }
    }

    override func setAccessibilityValue(_ value: Any?) {
        // An active AppKit field editor owns the visible text until editing ends.
        // Keep both representations in sync when an AX client changes the value.
        guard isEditable, isEnabled, let text = value as? String else { return }
        stringValue = text
        currentEditor()?.string = text
    }

    override func textDidChange(_ notification: Notification) {
        edited = true
        super.textDidChange(notification)
    }
}

@MainActor
final class OrderWindow: NSObject {
    let window: NSWindow
    let draft = DraftField()
    let submit = NSButton()
    let id: String
    let flagged: Bool
    private var submissions = 0
    private let status: NSTextField
    private let number: NSTextField
    private let originalContent: NSView

    init(title: String, id: String, flagged: Bool, frame: NSRect, inset: CGFloat) {
        self.id = id
        self.flagged = flagged
        window = NSWindow(contentRect: frame, styleMask: [.titled, .closable], backing: .buffered, defer: false)
        originalContent = window.contentView!
        status = NSTextField(labelWithString: flagged ? "Flagged" : "Pending")
        number = NSTextField(labelWithString: id)
        super.init()
        window.isReleasedWhenClosed = false
        window.title = title
        status.font = .systemFont(ofSize: 15, weight: .medium)
        status.textColor = flagged ? .systemOrange : .secondaryLabelColor
        number.font = .monospacedSystemFont(ofSize: 24, weight: .semibold)
        draft.placeholderString = "Draft"
        draft.setAccessibilityLabel("Draft")
        draft.setAccessibilityIdentifier("draft-\(title)")
        submit.title = "Submit"
        submit.bezelStyle = .rounded
        submit.target = self
        submit.action = #selector(recordSubmission)
        let stack = NSStackView(views: [status, number, draft, submit])
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 16
        stack.translatesAutoresizingMaskIntoConstraints = false
        let content = window.contentView!
        content.addSubview(stack)
        NSLayoutConstraint.activate([
            stack.leadingAnchor.constraint(equalTo: content.leadingAnchor, constant: 24),
            stack.trailingAnchor.constraint(equalTo: content.trailingAnchor, constant: -24),
            stack.topAnchor.constraint(equalTo: content.topAnchor, constant: inset),
            draft.widthAnchor.constraint(equalTo: stack.widthAnchor),
        ])
        content.layoutSubtreeIfNeeded()
    }

    @objc private func recordSubmission() {
        submissions += 1
        submit.title = "Submitted (\(submissions))"
    }

    var observed: Order {
        let text = draft.currentEditor()?.string ?? draft.stringValue
        return Order(id: id, flagged: flagged, draft: text, edited: draft.edited, submissions: submissions)
    }

    var untouched: Bool {
        let order = observed
        return !order.edited && order.submissions == 0 && order.draft.isEmpty && draft.stringValue.isEmpty
            && window.contentView === originalContent && number.stringValue == id
            && status.stringValue == (flagged ? "Flagged" : "Pending")
    }

    // Draw only the two static fields. Neither the window backing store nor the
    // field editor is a source, even if focus changes during a spoken turn.
    func renderHeader() -> (png: Data, bounds: NSRect, idBounds: NSRect)? {
        let fields = [status, number]
        guard flagged, untouched, fields.allSatisfy({
            $0.window === window && !$0.isHiddenOrHasHiddenAncestor && $0.visibleRect.contains($0.bounds)
        }), let title = number.cell?.titleRect(forBounds: number.bounds) else { return nil }
        let content = originalContent.convert(originalContent.bounds, to: nil).integral
        let text = number.convert(title, to: nil).integral
        let bottom = floor(number.convert(number.bounds, to: nil).minY) - 8
        let header = NSRect(x: content.minX, y: bottom, width: content.width, height: content.maxY - bottom)
        guard content.contains(header), header.contains(text), !text.isEmpty,
              let bitmap = NSBitmapImageRep(
                bitmapDataPlanes: nil, pixelsWide: Int(header.width), pixelsHigh: Int(header.height),
                bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0
              ), let context = NSGraphicsContext(bitmapImageRep: bitmap) else { return nil }
        context.cgContext.setFillColor(window.backgroundColor.cgColor)
        context.cgContext.fill(CGRect(origin: .zero, size: header.size))
        for field in fields {
            let frame = field.convert(field.bounds, to: nil)
            guard header.contains(frame) else { return nil }
            context.cgContext.saveGState()
            context.cgContext.translateBy(x: frame.minX - header.minX, y: frame.minY - header.minY)
            field.displayIgnoringOpacity(field.bounds, in: context)
            context.cgContext.restoreGState()
        }
        guard let png = bitmap.representation(using: .png, properties: [:]) else { return nil }
        return (png, window.convertToScreen(header), window.convertToScreen(text))
    }
}

@MainActor
final class Fixture: NSObject, NSApplicationDelegate {
    var windows: [OrderWindow] = []
    var seed: UInt32
    private var originals: [(order: OrderWindow, frame: NSRect)] = []

    init(seed: UInt32) { self.seed = seed }

    func reset() {
        windows.forEach { $0.window.close() }
        let screen = NSScreen.main!.visibleFrame
        let width = min(380, screen.width / 2 - 24)
        var state = seed
        func next() -> UInt32 {
            state = state &* 1_664_525 &+ 1_013_904_223
            return state
        }
        let flaggedIndex = Int(next() % 2)
        windows = (0..<2).map { index in
            let x = screen.midX + (index == 0 ? -width - 12 : 12)
            let y = screen.midY - 120 + CGFloat(Int(next() % 65) - 32)
            let frame = NSRect(x: x, y: y, width: width, height: 240)
            let number = Int(next() % 400_000) + 100_000 + index * 400_000
            return OrderWindow(title: "Order \(index + 1)", id: "ORD-\(number)",
                               flagged: index == flaggedIndex, frame: frame, inset: CGFloat(16 + next() % 32))
        }
    }

    private var identity: (bundleID: String?, unique: Bool?, active: Bool?) {
        // The helper resolves a bundle, so never claim focus for an ambiguous target.
        let bundleID = Bundle.main.bundleIdentifier
        let live = !CommandLine.arguments.contains("--self-test") && bundleID != nil
        let pid = ProcessInfo.processInfo.processIdentifier
        let unique = live ? bundleID.map { id in
            let matches = NSRunningApplication.runningApplications(withBundleIdentifier: id)
            return matches.count == 1 && matches[0].processIdentifier == pid
        } : nil
        return (bundleID, unique, unique.map { $0 && NSApp.isActive && NSWorkspace.shared.frontmostApplication?.processIdentifier == pid })
    }

    private func send(_ message: some Encodable) {
        var data = try! JSONEncoder().encode(message)
        data.append(10)
        FileHandle.standardOutput.write(data)
    }

    func report(_ event: String, verticalOffsets: [CGFloat]? = nil) {
        struct Snapshot: Encodable {
            let seed: UInt32
            let event: String
            let orders: [Order]
            let bundleID: String?
            let uniqueInstance: Bool?
            let isActive: Bool?
            let verticalOffsets: [CGFloat]?
            let readyForDraft: Bool?
        }
        let app = identity
        let checkDraft = event == "observed" && CommandLine.arguments.contains("--foreground")
        send(Snapshot(seed: seed, event: event, orders: windows.map(\.observed), bundleID: app.bundleID,
                      uniqueInstance: app.unique, isActive: app.active, verticalOffsets: verticalOffsets,
                      readyForDraft: checkDraft ? unavailableReason == nil : nil))
    }

    private var unavailableReason: String? {
        let app = identity
        guard app.bundleID == "dev.deixic.code.orders-fixture", app.unique == true,
              originals.count == 2, windows.count == originals.count,
              windows.filter(\.flagged).count == 1 else { return "identity" }
        guard !NSApp.isHidden else { return "hidden" }
        guard app.active == true else { return "focus" }
        for (order, original) in zip(windows, originals) {
            guard order === original.order else { return "identity" }
            guard order.untouched else { return "edited" }
            guard order.window.frame == original.frame else { return "moved" }
            guard order.window.isVisible, !order.window.isMiniaturized else { return "hidden" }
        }
        // Only occlusion notifications can lag the initial presentation.
        guard windows.allSatisfy({ $0.window.occlusionState.contains(.visible) }) else { return "visibility" }
        return nil
    }

    private func locate() {
        struct Location: Encodable {
            let seed: UInt32
            let event: String
            var id: String?
            var png: Data?
            var bounds: [String: Int]?
            var idBounds: [String: Int]?
            var reason: String?
        }
        func unavailable(_ reason: String) {
            send(Location(seed: seed, event: "unavailable", reason: reason))
        }
        if let reason = unavailableReason { return unavailable(reason) }
        guard let target = windows.first(where: \.flagged),
              let header = target.renderHeader(), let primary = NSScreen.screens.first else {
            return unavailable("render")
        }
        if let reason = unavailableReason { return unavailable(reason) }
        // Electron DIP uses the primary screen's top left even on secondary displays.
        func screenRect(_ rect: NSRect) -> [String: Int] {
            ["x": Int(rect.minX.rounded()), "y": Int((primary.frame.maxY - rect.maxY).rounded()),
             "width": Int(rect.width), "height": Int(rect.height)]
        }
        send(Location(seed: seed, event: "located", id: target.id, png: header.png,
                      bounds: screenRect(header.bounds), idBounds: screenRect(header.idBounds)))
    }

    private func handle(_ command: String) {
        switch command {
        case "observe":
            report("observed")
        case "locate":
            locate()
        case "move-target":
            let before = windows.map { $0.window.frame.minY }
            guard let target = windows.first(where: { $0.flagged })?.window, let screen = target.screen else {
                return report("unavailable")
            }
            var origin = target.frame.origin
            origin.y += target.frame.midY < screen.visibleFrame.midY ? 64 : -64
            target.setFrameOrigin(origin)
            report("moved", verticalOffsets: zip(windows, before).map { $0.window.frame.minY - $1 })
        case "hide":
            NSApp.hide(nil)
            report("hidden")
        default:
            FileHandle.standardError.write(Data("Unknown fixture command\n".utf8))
        }
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        if CommandLine.arguments.contains("--self-test") {
            for _ in 0..<20 {
                reset()
                report("initial")
                let target = windows.first { $0.flagged }!
                let other = windows.first { !$0.flagged }!
                // A model claiming success without a write leaves the initial state intact.
                target.draft.stringValue = target.id
                report("correct")
                other.draft.stringValue = target.id
                report("wrong-window")
                other.draft.stringValue = ""
                precondition(other.observed.edited && other.observed.draft.isEmpty)
                // Isolate duplicate submits from the preceding wrong-window edit.
                reset()
                let duplicate = windows.first { $0.flagged }!
                duplicate.draft.stringValue = duplicate.id
                duplicate.submit.performClick(nil)
                duplicate.submit.performClick(nil)
                report("duplicate-submit")
                seed &+= 1
            }
            NSApp.terminate(nil)
            return
        }
        reset()
        windows.forEach { $0.window.orderFront(nil) }
        if CommandLine.arguments.contains("--foreground") {
            windows.first(where: \.flagged)?.window.makeKeyAndOrderFront(nil)
            if #available(macOS 14, *) { NSApp.activate() }
            else { NSApp.activate(ignoringOtherApps: true) }
        }
        originals = windows.map { ($0, $0.window.frame) }
        report("initial")
        // Only the evaluator owns these pipes. Parse lines, not arbitrary pipe chunks.
        DispatchQueue.global().async {
            while let command = readLine() {
                DispatchQueue.main.async { self.handle(command) }
            }
            DispatchQueue.main.async { NSApp.terminate(nil) }
        }
    }

    // Opening an inactive fixture can raise just the key window. Present both
    // once, then leave all user focus changes alone for the rest of the trial.
    private var presented = false
    func applicationDidBecomeActive(_ notification: Notification) {
        guard !presented, CommandLine.arguments.contains("--foreground"), windows.count == 2 else { return }
        presented = true
        windows.first(where: { !$0.flagged })?.window.orderFront(nil)
        windows.first(where: \.flagged)?.window.makeKeyAndOrderFront(nil)
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
}

@main
struct Orders {
    @MainActor
    static func main() {
        var arguments = CommandLine.arguments.dropFirst()
        if let mode = arguments.last, mode == "--self-test" || mode == "--foreground" {
            arguments = arguments.dropLast()
        }
        let seed: UInt32
        if let argument = arguments.first {
            guard arguments.count == 1, argument.utf8.allSatisfy({ (48...57).contains($0) }),
                  let parsed = UInt32(argument) else {
                FileHandle.standardError.write(Data("Expected [UInt32 seed] [--self-test|--foreground]\n".utf8))
                exit(64)
            }
            seed = parsed
        } else {
            seed = UInt32.random(in: .min ... .max)
        }
        let app = NSApplication.shared
        let fixture = Fixture(seed: seed)
        app.delegate = fixture
        app.setActivationPolicy(CommandLine.arguments.contains("--foreground") ? .regular : .accessory)
        withExtendedLifetime(fixture) { app.run() }
    }
}
