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

    init(title: String, id: String, flagged: Bool, frame: NSRect, inset: CGFloat) {
        self.id = id
        self.flagged = flagged
        window = NSWindow(contentRect: frame, styleMask: [.titled, .closable], backing: .buffered, defer: false)
        super.init()
        window.isReleasedWhenClosed = false
        window.title = title
        let status = NSTextField(labelWithString: flagged ? "Flagged" : "Pending")
        status.font = .systemFont(ofSize: 15, weight: .medium)
        status.textColor = flagged ? .systemOrange : .secondaryLabelColor
        let number = NSTextField(labelWithString: id)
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
}

@MainActor
final class Fixture: NSObject, NSApplicationDelegate {
    var windows: [OrderWindow] = []
    var seed: UInt32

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

    func report(_ event: String, verticalOffsets: [CGFloat]? = nil) {
        struct Snapshot: Encodable {
            let seed: UInt32
            let event: String
            let orders: [Order]
            let bundleID: String?
            let uniqueInstance: Bool?
            let isActive: Bool?
            let verticalOffsets: [CGFloat]?
        }
        // The helper resolves a bundle, so never claim focus for an ambiguous target.
        let bundleID = Bundle.main.bundleIdentifier
        let live = !CommandLine.arguments.contains("--self-test") && bundleID != nil
        let pid = ProcessInfo.processInfo.processIdentifier
        let unique = live ? bundleID.map { id in
            let matches = NSRunningApplication.runningApplications(withBundleIdentifier: id)
            return matches.count == 1 && matches[0].processIdentifier == pid
        } : nil
        let snapshot = Snapshot(
            seed: seed, event: event, orders: windows.map(\.observed), bundleID: bundleID,
            uniqueInstance: unique,
            isActive: unique.map { $0 && NSApp.isActive && NSWorkspace.shared.frontmostApplication?.processIdentifier == pid },
            verticalOffsets: verticalOffsets
        )
        var data = try! JSONEncoder().encode(snapshot)
        data.append(10)
        FileHandle.standardOutput.write(data)
    }

    private func handle(_ command: String) {
        switch command {
        case "observe":
            report("observed")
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
            windows[0].window.makeKeyAndOrderFront(nil)
            if #available(macOS 14, *) { NSApp.activate() }
            else { NSApp.activate(ignoringOtherApps: true) }
        }
        report("initial")
        // Only the evaluator owns these pipes. Parse lines, not arbitrary pipe chunks.
        DispatchQueue.global().async {
            while let command = readLine() {
                DispatchQueue.main.async { self.handle(command) }
            }
            DispatchQueue.main.async { NSApp.terminate(nil) }
        }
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
