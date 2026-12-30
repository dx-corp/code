import AppKit
import CoreGraphics

/// Synthetic input. Every event carries `marker` in its source user data, so
/// the takeover monitor can tell the agent's input from the person's.
public enum Input {
    public static let marker: Int64 = 0x4445_5843  // "DEXC"

    private static func post(_ event: CGEvent?) {
        guard let event else { return }
        event.setIntegerValueField(.eventSourceUserData, value: marker)
        event.post(tap: .cghidEventTap)
    }

    public static func click(at point: CGPoint, button: CGMouseButton = .left, count: Int = 1) {
        let source = CGEventSource(stateID: .hidSystemState)
        let (down, up): (CGEventType, CGEventType) = button == .right
            ? (.rightMouseDown, .rightMouseUp) : (.leftMouseDown, .leftMouseUp)
        post(CGEvent(mouseEventSource: source, mouseType: .mouseMoved, mouseCursorPosition: point, mouseButton: button))
        for n in 1...max(1, min(count, 3)) {
            for type in [down, up] {
                let event = CGEvent(mouseEventSource: source, mouseType: type, mouseCursorPosition: point, mouseButton: button)
                event?.setIntegerValueField(.mouseEventClickState, value: Int64(n))
                post(event)
            }
        }
    }

    public static func scroll(at point: CGPoint, dy: Int32) {
        let source = CGEventSource(stateID: .hidSystemState)
        post(CGEvent(mouseEventSource: source, mouseType: .mouseMoved, mouseCursorPosition: point, mouseButton: .left))
        post(CGEvent(scrollWheelEvent2Source: source, units: .line, wheelCount: 1, wheel1: -dy, wheel2: 0, wheel3: 0))
    }

    /// Post one wheel event at the already verified position without moving the cursor.
    public static func scrollInWindow(at point: CGPoint, dy: Int32, pid: pid_t) -> Bool {
        let source = CGEventSource(stateID: .hidSystemState)
        guard let event = CGEvent(scrollWheelEvent2Source: source, units: .line, wheelCount: 1, wheel1: -dy, wheel2: 0, wheel3: 0)
        else { return false }
        event.location = point
        event.setIntegerValueField(.eventSourceUserData, value: marker)
        event.postToPid(pid)
        return true
    }

    public static func type(_ text: String) {
        let source = CGEventSource(stateID: .hidSystemState)
        let units = Array(text.utf16)
        var start = 0
        while start < units.count {
            let chunk = Array(units[start..<min(start + 16, units.count)])
            for down in [true, false] {
                let event = CGEvent(keyboardEventSource: source, virtualKey: 0, keyDown: down)
                event?.keyboardSetUnicodeString(stringLength: chunk.count, unicodeString: chunk)
                post(event)
            }
            start += 16
        }
    }

    static let keys: [String: CGKeyCode] = [
        "return": 36, "enter": 76, "tab": 48, "space": 49, "delete": 51, "backspace": 51,
        "escape": 53, "forward_delete": 117, "home": 115, "end": 119, "pageup": 116, "pagedown": 121,
        "left": 123, "right": 124, "down": 125, "up": 126,
        "a": 0, "s": 1, "d": 2, "f": 3, "h": 4, "g": 5, "z": 6, "x": 7, "c": 8, "v": 9, "b": 11,
        "q": 12, "w": 13, "e": 14, "r": 15, "y": 16, "t": 17, "1": 18, "2": 19, "3": 20, "4": 21,
        "6": 22, "5": 23, "9": 25, "7": 26, "8": 28, "0": 29, "o": 31, "u": 32, "i": 34, "p": 35,
        "l": 37, "j": 38, "k": 40, "n": 45, "m": 46, ",": 43, ".": 47, "/": 44, ";": 41, "'": 39,
        "[": 33, "]": 30, "-": 27, "=": 24, "`": 50, "\\": 42,
    ]

    /// `combo` is like "cmd+shift+v". Returns false for an unknown key.
    @discardableResult
    public static func key(_ combo: String) -> Bool {
        var flags: CGEventFlags = []
        var code: CGKeyCode?
        for part in combo.lowercased().split(separator: "+").map(String.init) {
            switch part {
            case "cmd", "command", "meta": flags.insert(.maskCommand)
            case "shift": flags.insert(.maskShift)
            case "alt", "option", "opt": flags.insert(.maskAlternate)
            case "ctrl", "control": flags.insert(.maskControl)
            default: code = keys[part]
            }
        }
        guard let code else { return false }
        let source = CGEventSource(stateID: .hidSystemState)
        for down in [true, false] {
            let event = CGEvent(keyboardEventSource: source, virtualKey: code, keyDown: down)
            event?.flags = flags
            post(event)
        }
        return true
    }
}

/// Watches the person's own input while the agent works. Moving the mouse,
/// clicking or typing hands control back; Escape twice in a row stops.
public final class TakeoverMonitor {
    public enum Signal: String, Codable, Sendable { case pointer, keyboard, escapeTwice = "escape_twice" }
    private var monitors: [Any] = []
    private var lastEscape: TimeInterval = 0
    private var lastPointer: TimeInterval = 0
    private let onSignal: (Signal) -> Void

    public init(onSignal: @escaping (Signal) -> Void) { self.onSignal = onSignal }

    static func isOurs(_ event: NSEvent) -> Bool {
        event.cgEvent?.getIntegerValueField(.eventSourceUserData) == Input.marker
    }

    @discardableResult
    public func start() -> Bool {
        start { mask, callback in NSEvent.addGlobalMonitorForEvents(matching: mask, handler: callback) }
    }

    func start(register: (NSEvent.EventTypeMask, @escaping (NSEvent) -> Void) -> Any?) -> Bool {
        guard monitors.isEmpty else { return monitors.count == 2 }
        let pointer: NSEvent.EventTypeMask = [.mouseMoved, .leftMouseDown, .rightMouseDown, .scrollWheel, .leftMouseDragged]
        if let monitor = register(pointer, { [weak self] event in
            guard let self, !Self.isOurs(event) else { return }
            // A resting hand jitters; require a real move.
            if event.type == .mouseMoved, abs(event.deltaX) + abs(event.deltaY) < 3 { return }
            let now = ProcessInfo.processInfo.systemUptime
            if now - self.lastPointer < 0.2 { return }
            self.lastPointer = now
            self.onSignal(.pointer)
        }) { monitors.append(monitor) }
        if let monitor = register([.keyDown], { [weak self] event in
            guard let self, !Self.isOurs(event) else { return }
            if event.keyCode == 53 {
                let now = ProcessInfo.processInfo.systemUptime
                if now - self.lastEscape < 0.5 {
                    self.lastEscape = 0
                    self.onSignal(.escapeTwice)
                } else {
                    self.lastEscape = now
                }
                return
            }
            self.onSignal(.keyboard)
        }) { monitors.append(monitor) }
        return monitors.count == 2
    }

    public func stop() {
        for monitor in monitors { NSEvent.removeMonitor(monitor) }
        monitors = []
    }
}
