import AppKit
import DesktopPerception

// perception-bench: measures the change gate on this Mac against a window it
// controls. It floats a small window (without taking focus), watches only that
// window, and reports frames sent while still and how fast a change arrives.
// Usage: perception-bench [--seconds 10] [--changes 10]

func flag(_ name: String, _ fallback: Int) -> Int {
    guard let i = CommandLine.arguments.firstIndex(of: name), i + 1 < CommandLine.arguments.count else { return fallback }
    return Int(CommandLine.arguments[i + 1]) ?? fallback
}
let idleSeconds = flag("--seconds", 10)
let changes = flag("--changes", 10)

let app = NSApplication.shared
app.setActivationPolicy(.accessory)
let window = NSPanel(
    contentRect: NSRect(x: 240, y: 240, width: 420, height: 160),
    styleMask: [.titled, .nonactivatingPanel], backing: .buffered, defer: false)
window.level = .floating
window.title = "Perception bench"
let label = NSTextField(labelWithString: "Ready")
label.font = .systemFont(ofSize: 28, weight: .semibold)
label.frame = NSRect(x: 24, y: 50, width: 372, height: 44)
window.contentView?.addSubview(label)
window.orderFrontRegardless()

final class Recorder: @unchecked Sendable {
    let lock = NSLock()
    var frames: [FrameEvent] = []
    func add(_ f: FrameEvent) { lock.lock(); frames.append(f); lock.unlock() }
    func take() -> [FrameEvent] { lock.lock(); defer { frames = []; lock.unlock() }; return frames }
}
let recorder = Recorder()
let stream = ScreenStream(fps: flag("--fps", 6), gate: ChangeGate(interval: Double(flag("--interval-ms", 150)) / 1000), onFrame: recorder.add, onStop: { error in
    FileHandle.standardError.write(Data("stream stopped: \(String(describing: error))\n".utf8))
    exit(1)
})

func screenFrame(_ w: NSWindow) -> CGRect {
    // AppKit is bottom-left; the stream speaks top-left global points.
    let primary = NSScreen.screens[0].frame.height
    return CGRect(x: w.frame.minX, y: primary - w.frame.maxY, width: w.frame.width, height: w.frame.height)
}

func median(_ values: [Double]) -> Double {
    let sorted = values.sorted()
    guard !sorted.isEmpty else { return .nan }
    return sorted.count % 2 == 1 ? sorted[sorted.count / 2] : (sorted[sorted.count / 2 - 1] + sorted[sorted.count / 2]) / 2
}

Task { @MainActor in
    do {
        try await stream.start(excludingPID: -1)
    } catch {
        print("start failed: \(error)")
        exit(1)
    }
    try? await Task.sleep(for: .seconds(1))
    stream.setFocus(screen: screenFrame(window))
    try? await Task.sleep(for: .seconds(1))
    _ = recorder.take()
    let before = stream.currentStats()
    try? await Task.sleep(for: .seconds(Double(idleSeconds)))
    let idle = recorder.take()
    for f in idle where CommandLine.arguments.contains("--verbose") {
        FileHandle.standardError.write(Data("  idle \(f.kind) \(f.screen)\n".utf8))
    }
    FileHandle.standardError.write(Data("window \(screenFrame(window))\n".utf8))
    FileHandle.standardError.write(Data("idle done\n".utf8))
    let afterIdle = stream.currentStats()

    var latencies: [Double] = []
    var activeBytes = 0
    var activeFrames = 0
    let activeStart = ProcessInfo.processInfo.systemUptime
    for n in 1...changes {
        let changedAt = ProcessInfo.processInfo.systemUptime
        label.stringValue = "Invoice \(1000 + n * 37)"
        var seen: FrameEvent?
        while seen == nil, ProcessInfo.processInfo.systemUptime - changedAt < 2 {
            try? await Task.sleep(for: .milliseconds(5))
            let got = recorder.take()
            activeFrames += got.count
            activeBytes += got.reduce(0) { $0 + $1.jpeg.count * 3 / 4 }
            for f in got where CommandLine.arguments.contains("--verbose") {
                FileHandle.standardError.write(Data("  +\(Int((f.at - changedAt) * 1000))ms \(f.kind) \(f.screen)\n".utf8))
            }
            seen = got.first { $0.kind == .delta }
        }
        if let seen { latencies.append((seen.at - changedAt) * 1000) }
        try? await Task.sleep(for: .milliseconds(700))
        let trailing = recorder.take()
        activeFrames += trailing.count
        activeBytes += trailing.reduce(0) { $0 + $1.jpeg.count * 3 / 4 }
    }
    let activeMinutes = (ProcessInfo.processInfo.systemUptime - activeStart) / 60

    FileHandle.standardError.write(Data("active done\n".utf8))
    // Ground the last label by on-device text recognition on its crop.
    let ocrStart = ProcessInfo.processInfo.systemUptime
    var grounded = "none"
    if let (image, origin) = stream.latestImage(screen: screenFrame(window)),
       let hits = try? TextRecognizer.recognize(image, origin: origin, fast: CommandLine.arguments.contains("--fast-ocr")),
       let hit = hits.first(where: { $0.text.contains("Invoice") }) {
        grounded = "\(hit.text) at \(hit.screen.x),\(hit.screen.y)"
    }
    let ocrMs = (ProcessInfo.processInfo.systemUptime - ocrStart) * 1000
    stream.stop()

    let idleMinutes = Double(idleSeconds) / 60
    print("""
    idle: \(idle.count) frames in \(idleSeconds)s (\(String(format: "%.1f", Double(idle.count) / idleMinutes))/min), \
    capture frames seen \(afterIdle.framesSeen - before.framesSeen)
    active: \(latencies.count)/\(changes) changes seen, median change->frame \(String(format: "%.0f", median(latencies))) ms, \
    max \(String(format: "%.0f", latencies.max() ?? .nan)) ms, \(String(format: "%.1f", Double(activeFrames) / activeMinutes)) frames/min, \
    \(String(format: "%.0f", Double(activeBytes) / activeMinutes / 1024)) KiB/min
    ocr grounding: \(grounded) in \(String(format: "%.0f", ocrMs)) ms
    """)
    exit(0)
}
app.run()
