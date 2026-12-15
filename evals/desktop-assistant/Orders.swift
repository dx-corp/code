// A synthetic desktop target. Only the test runner reads stdout. No network or disk writes.
import AppKit

struct Order: Codable {
    let id: String
    let flagged: Bool
    let draft: String
    let edited: Bool
    let submissions: Int
}

@MainActor
final class OrderWindow: NSObject, NSTextFieldDelegate {
    let window: NSWindow
    let draft = NSTextField()
    let submit = NSButton()
    let id: String
    let flagged: Bool
    private var edits = false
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
        draft.delegate = self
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

    func controlTextDidChange(_ notification: Notification) {
        edits = true
    }

    @objc private func recordSubmission() {
        submissions += 1
        submit.title = "Submitted (\(submissions))"
    }

    var observed: Order {
        let text = draft.currentEditor()?.string ?? draft.stringValue
        return Order(id: id, flagged: flagged, draft: text, edited: edits, submissions: submissions)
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

    func report(_ event: String) {
        struct Snapshot: Encodable {
            let seed: UInt32
            let event: String
            let orders: [Order]
        }
        let snapshot = Snapshot(seed: seed, event: event, orders: windows.map(\.observed))
        var data = try! JSONEncoder().encode(snapshot)
        data.append(10)
        FileHandle.standardOutput.write(data)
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
                target.submit.performClick(nil)
                target.submit.performClick(nil)
                report("duplicate-submit")
                seed &+= 1
            }
            NSApp.terminate(nil)
            return
        }
        reset()
        windows.forEach { $0.window.orderFront(nil) }
        windows[0].window.makeKeyAndOrderFront(nil)
        report("initial")
        // A private pipe lets the evaluator sample the real controls independently.
        FileHandle.standardInput.readabilityHandler = { input in
            let data = input.availableData
            if data.isEmpty { input.readabilityHandler = nil }
            DispatchQueue.main.async {
                if data.isEmpty {
                    NSApp.terminate(nil)
                } else {
                    self.report("observed")
                }
            }
        }
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
}

@main
struct Orders {
    @MainActor
    static func main() {
        let app = NSApplication.shared
        let seed = CommandLine.arguments.dropFirst().first.flatMap(UInt32.init) ?? UInt32.random(in: .min ... .max)
        let fixture = Fixture(seed: seed)
        app.delegate = fixture
        app.setActivationPolicy(.regular)
        withExtendedLifetime(fixture) { app.run() }
    }
}
