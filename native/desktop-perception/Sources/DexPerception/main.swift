import AppKit
import DesktopPerception

// dex-perception: the Mac eyes and hands for Ask Dex. The Electron host
// starts it, speaks JSON lines on stdin/stdout, and kills it on Stop. Frames
// stay in memory; nothing is written to disk.

let stdout = FileHandle.standardOutput
let writeLock = NSLock()
func send(_ data: Data) {
    writeLock.lock()
    stdout.write(data)
    writeLock.unlock()
}

let hostPID = Int32(CommandLine.arguments.dropFirst().first(where: { Int32($0) != nil }) ?? "") ?? getppid()
let reader = AccessibilityReader()
var stream: ScreenStream?
var monitor: TakeoverMonitor?
var appObserver: NSObjectProtocol?
// The last app other than the host that was in front. While the person types
// into the Ask Dex bar, the host is frontmost; Dex works in this app.
var lastExternal: NSRunningApplication? = NSWorkspace.shared.frontmostApplication.flatMap {
    $0.processIdentifier == hostPID ? nil : $0
}
let externalObserver = NSWorkspace.shared.notificationCenter.addObserver(
    forName: NSWorkspace.didActivateApplicationNotification, object: nil, queue: .main
) { note in
    if let app = note.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication,
       app.processIdentifier != hostPID {
        lastExternal = app
    }
}
func workingApp() -> NSRunningApplication? { AccessibilityReader.workingApp(excluding: hostPID, previous: lastExternal) }

func stopAll() {
    reader.clearTarget()
    stream?.stop()
    stream = nil
    monitor?.stop()
    monitor = nil
    if let appObserver { NSWorkspace.shared.notificationCenter.removeObserver(appObserver) }
    appObserver = nil
}

func number(_ value: Any?) -> Double? { (value as? NSNumber)?.doubleValue }

func handle(_ request: [String: Any]) {
    let id = request["id"] ?? NSNull()
    let op = request["op"] as? String ?? ""
    switch op {
    case "permissions":
        send(Wire.reply(id, ["screen": ScreenStream.permitted, "accessibility": AccessibilityReader.trusted]))
    case "request_screen_access":
        // Shows the system prompt once; the host explains why first.
        send(Wire.reply(id, ["screen": CGRequestScreenCaptureAccess()]))
    case "request_accessibility":
        let options = [kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary
        send(Wire.reply(id, ["accessibility": AXIsProcessTrustedWithOptions(options)]))
    case "start":
        guard stream == nil else { return send(Wire.reply(id, ["running": true])) }
        guard ScreenStream.permitted else { return send(Wire.failure(id, "screen_recording_denied")) }
        let fps = Int(number(request["fps"]) ?? 4)
        let next = ScreenStream(
            fps: fps,
            onFrame: { frame in send(Wire.event("frame", Wire.object(frame) as? [String: Any] ?? [:])) },
            onStop: { error in
                DispatchQueue.main.async {
                    stopAll()
                    send(Wire.event("stopped", ["error": error?.localizedDescription ?? NSNull()]))
                }
            })
        stream = next
        monitor = TakeoverMonitor { signal in send(Wire.event("user", ["signal": signal.rawValue])) }
        monitor?.start()
        appObserver = NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.didActivateApplicationNotification, object: nil, queue: .main
        ) { note in
            let app = note.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication
            guard let app, app.processIdentifier != hostPID else { return }
            stream?.requestKeyframe()
            send(Wire.event("app", ["pid": app.processIdentifier, "bundle_id": app.bundleIdentifier ?? NSNull(), "name": app.localizedName ?? NSNull()]))
        }
        Task { @MainActor in
            do {
                try await next.start(excludingPID: hostPID, workingPID: workingApp()?.processIdentifier)
                send(Wire.reply(id, ["running": true, "display": Wire.object(next.display)]))
            } catch {
                stopAll()
                send(Wire.failure(id, error.localizedDescription))
            }
        }
    case "stop":
        stopAll()
        send(Wire.reply(id, ["running": false]))
    case "focus":
        stream?.setFocus(screen: Wire.box(request["screen"])?.rect)
        send(Wire.reply(id, ["focused": request["screen"] is [String: Any]]))
    case "keyframe":
        stream?.requestKeyframe()
        send(Wire.reply(id, ["requested": stream != nil]))
    case "stats":
        send(Wire.reply(id, Wire.object(stream?.currentStats() ?? CaptureStats())))
    case "snapshot":
        guard AccessibilityReader.trusted else { return send(Wire.failure(id, "accessibility_denied")) }
        send(Wire.reply(id, reader.snapshot(of: workingApp()).map { Wire.object($0) } ?? NSNull()))
    case "ocr":
        guard let stream, let (image, origin) = stream.latestImage(screen: Wire.box(request["screen"])?.rect) else {
            return send(Wire.failure(id, "no_frame"))
        }
        let fast = request["fast"] as? Bool ?? false
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let hits = try TextRecognizer.recognize(image, origin: origin, fast: fast)
                send(Wire.reply(id, Wire.object(hits)))
            } catch {
                send(Wire.failure(id, error.localizedDescription))
            }
        }
    case "act":
        send(act(id, request))
    default:
        send(Wire.failure(id, "unknown_op"))
    }
}

func act(_ id: Any, _ request: [String: Any]) -> Data {
    guard AccessibilityReader.trusted else { return Wire.failure(id, "accessibility_denied") }
    let kind = request["kind"] as? String ?? ""
    let element = request["element"] as? String
    let app = workingApp()
    var at: CGPoint?
    if kind == "click" || kind == "scroll" {
        guard let x = number(request["x"]), let y = number(request["y"]) else { return Wire.failure(id, "missing_point") }
        at = CGPoint(x: x, y: y)
    }
    guard stream != nil, reader.permits(kind, in: app, at: at) else { return Wire.failure(id, "target_changed") }
    switch kind {
    case "press":
        guard let element else { return Wire.failure(id, "missing_element") }
        if reader.press(element) { return Wire.reply(id, ["via": "ax"]) }
        guard let frame = reader.frame(element) else { return Wire.failure(id, "stale_element") }
        let center = CGPoint(x: frame.rect.midX, y: frame.rect.midY)
        guard reader.permits("click", in: workingApp(), at: center) else { return Wire.failure(id, "target_changed") }
        Input.click(at: center)
        return Wire.reply(id, ["via": "pointer", "x": frame.rect.midX, "y": frame.rect.midY])
    case "set_value":
        guard let element, let text = request["text"] as? String else { return Wire.failure(id, "missing_element") }
        return reader.setValue(element, text) ? Wire.reply(id, ["via": "ax"]) : Wire.failure(id, "not_settable")
    case "focus":
        guard let element else { return Wire.failure(id, "missing_element") }
        return reader.focus(element) ? Wire.reply(id, ["via": "ax"]) : Wire.failure(id, "not_focusable")
    case "click":
        guard let at else { return Wire.failure(id, "missing_point") }
        let button: CGMouseButton = (request["button"] as? String) == "right" ? .right : .left
        Input.click(at: at, button: button, count: Int(number(request["count"]) ?? 1))
        return Wire.reply(id, ["via": "pointer"])
    case "scroll":
        guard let at else { return Wire.failure(id, "missing_point") }
        Input.scroll(at: at, dy: Int32(number(request["dy"]) ?? 3))
        return Wire.reply(id, ["via": "pointer"])
    case "type":
        guard let text = request["text"] as? String, text.count <= 4000 else { return Wire.failure(id, "missing_text") }
        Input.type(text)
        return Wire.reply(id, ["via": "keyboard"])
    case "key":
        guard let combo = request["combo"] as? String, Input.key(combo) else { return Wire.failure(id, "unknown_key") }
        return Wire.reply(id, ["via": "keyboard"])
    case "activate":
        guard let bundle = request["bundle_id"] as? String else { return Wire.failure(id, "not_running") }
        // Re-activate the observed instance, even when several use one bundle ID.
        let destination = app?.bundleIdentifier == bundle
            ? app : NSRunningApplication.runningApplications(withBundleIdentifier: bundle).first
        guard let destination else { return Wire.failure(id, "not_running") }
        guard workingApp() == app else { return Wire.failure(id, "target_changed") }
        return destination.activate() ? Wire.reply(id, ["via": "workspace"]) : Wire.failure(id, "not_activated")
    default:
        return Wire.failure(id, "unknown_action")
    }
}

let app = NSApplication.shared
app.setActivationPolicy(.prohibited)
var lines = LineBuffer()
FileHandle.standardInput.readabilityHandler = { input in
    let data = input.availableData
    if data.isEmpty {
        // The host went away: stop seeing and acting at once.
        DispatchQueue.main.async {
            stopAll()
            exit(0)
        }
        return
    }
    for line in lines.push(data) {
        guard let request = try? JSONSerialization.jsonObject(with: line) as? [String: Any] else { continue }
        DispatchQueue.main.async { handle(request) }
    }
}
signal(SIGTERM) { _ in exit(0) }
send(Wire.event("ready", ["pid": getpid(), "host_pid": hostPID]))
app.run()
