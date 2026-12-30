import AppKit
import ScreenCaptureKit

private struct WindowRecord {
    let id: CGWindowID
    let pid: Int32
    let bounds: Box
    let layer: Int
    let alpha: Double
    let title: String?

    static func list(_ options: CGWindowListOption) -> [WindowRecord] {
        let entries = CGWindowListCopyWindowInfo(options, kCGNullWindowID) as? [[String: Any]] ?? []
        return entries.compactMap { entry in
            guard let id = (entry[kCGWindowNumber as String] as? NSNumber)?.uint32Value,
                  let pid = (entry[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value,
                  let layer = (entry[kCGWindowLayer as String] as? NSNumber)?.intValue,
                  let alpha = (entry[kCGWindowAlpha as String] as? NSNumber)?.doubleValue,
                  let raw = entry[kCGWindowBounds as String] as? [String: Any],
                  let rect = CGRect(dictionaryRepresentation: raw as CFDictionary),
                  !rect.isEmpty, !rect.isInfinite else { return nil }
            return WindowRecord(id: id, pid: pid, bounds: Box(rect), layer: layer, alpha: alpha,
                                title: entry[kCGWindowName as String] as? String)
        }
    }
}

/// The owner and CGWindowID are pinned for the life of the assistant request.
/// Capture is always one desktop-independent window with ScreenCaptureKit.
public final class SelectedWindow {
    public enum Failure: Error { case changed, unavailable }

    public let id: CGWindowID
    let app: NSRunningApplication
    private let hostPID: Int32
    private let launchDate: Date
    private var valid = true
    private var scrollUsed = false

    public init?(id: CGWindowID, excludingPID: Int32) {
        guard let record = WindowRecord.list([.optionOnScreenOnly, .excludeDesktopElements])
            .first(where: { $0.id == id && $0.layer == 0 && $0.alpha > 0 }),
              record.pid != excludingPID, record.pid != getpid(),
              let app = NSRunningApplication(processIdentifier: record.pid),
              let launchDate = app.launchDate, !app.isTerminated else { return nil }
        self.id = id
        self.app = app
        self.hostPID = excludingPID
        self.launchDate = launchDate
    }

    public func invalidate() { valid = false }

    private func isCurrent(_ record: WindowRecord) -> Bool {
        valid && !app.isTerminated && app.launchDate == launchDate &&
        record.id == id && record.pid == app.processIdentifier && record.layer == 0 && record.alpha > 0
    }

    public var bounds: Box? {
        WindowRecord.list([.optionOnScreenOnly, .excludeDesktopElements]).first(where: isCurrent)?.bounds
    }

    // AX has no documented CGWindowID lookup. Bind only on a matching title
    // and unique owner and bounds in both APIs, including other spaces.
    func identifiesAccessibilityWindow(_ box: Box, title: String?) -> Bool {
        guard let title, !title.isEmpty else { return false }
        let candidates = WindowRecord.list([.excludeDesktopElements]).filter {
            $0.pid == app.processIdentifier && $0.layer == 0 && $0.bounds == box
        }
        return candidates.count == 1 && candidates[0].id == id && candidates[0].title == title && bounds == box
    }

    public func visible(window: Box, target: Box) -> Bool {
        guard window.rect.contains(target.rect) else { return false }
        let p = CGPoint(x: target.rect.midX, y: target.rect.midY)
        var display: CGDirectDisplayID = 0
        var count: UInt32 = 0
        guard CGGetDisplaysWithPoint(p, 1, &display, &count) == .success, count > 0 else { return false }
        let first = WindowRecord.list([.optionOnScreenOnly, .excludeDesktopElements]).first {
            $0.alpha > 0 && $0.bounds.rect.contains(p)
        }
        return first.map { isCurrent($0) && $0.bounds == window } ?? false
    }

    // A typed submit may leave the Dex panel active. The wheel event is sent
    // directly to the selected owner after checking that app's focused window.
    var allowsInput: Bool {
        guard valid, let frontPID = NSWorkspace.shared.frontmostApplication?.processIdentifier else { return false }
        return frontPID == app.processIdentifier || frontPID == hostPID
    }

    @MainActor
    private func capture(widthLimit: Int, bounds expected: Box) async throws -> CGImage {
        guard bounds == expected, CGPreflightScreenCaptureAccess() else { throw Failure.changed }
        let content = try await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: true)
        guard let window = content.windows.first(where: { $0.windowID == id }),
              window.owningApplication?.processID == app.processIdentifier,
              window.windowLayer == 0, window.isOnScreen, Box(window.frame) == expected,
              bounds == expected else { throw Failure.changed }
        let filter = SCContentFilter(desktopIndependentWindow: window)
        let config = SCStreamConfiguration()
        let rect = filter.contentRect
        let scale = CGFloat(filter.pointPixelScale)
        guard rect.width > 0, rect.height > 0, scale.isFinite, scale >= 1,
              abs(rect.width - CGFloat(expected.width)) <= 1, abs(rect.height - CGFloat(expected.height)) <= 1
        else { throw Failure.unavailable }
        let width = min(widthLimit, max(1, Int(rect.width * scale)))
        let height = max(1, Int((rect.height * CGFloat(width) / rect.width).rounded()))
        guard height <= widthLimit * 2 else { throw Failure.unavailable }
        config.width = width
        config.height = height
        config.showsCursor = false
        config.capturesAudio = false
        config.ignoreShadowsSingleWindow = true
        config.ignoreGlobalClipSingleWindow = true
        config.includeChildWindows = false
        let image = try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: config)
        guard bounds == expected, CGPreflightScreenCaptureAccess() else { throw Failure.changed }
        return image
    }

    @MainActor
    public func keyframe() async throws -> FrameEvent {
        guard let screen = bounds else { throw Failure.changed }
        let image = try await capture(widthLimit: 1280, bounds: screen)
        guard let jpeg = NSBitmapImageRep(cgImage: image).representation(using: .jpeg, properties: [.compressionFactor: 0.6]),
              jpeg.count <= 4 * 1024 * 1024 else { throw Failure.unavailable }
        return FrameEvent(
            kind: .key,
            display: DisplayMap(displayID: 0, screen: screen, imageWidth: image.width, imageHeight: image.height),
            image: Box(x: 0, y: 0, width: image.width, height: image.height), screen: screen,
            jpeg: jpeg.base64EncodedString(), width: image.width, height: image.height,
            at: ProcessInfo.processInfo.systemUptime)
    }

    @MainActor
    public func recognize(window: Box) async throws -> [TextHit] {
        let image = try await capture(widthLimit: 1920, bounds: window)
        let hits = try await Task.detached(priority: .userInitiated) {
            try TextRecognizer.recognize(image, origin: window)
        }.value
        guard bounds == window, CGPreflightScreenCaptureAccess() else { throw Failure.changed }
        return hits
    }

    @MainActor
    public func scroll(window: Box, target: Box, element: String?, dy: Int32, reader: AccessibilityReader) async -> (dispatched: Bool, verified: Bool) {
        guard !scrollUsed, dy != 0, (-12...12).contains(dy),
              visible(window: window, target: target), allowsInput else { return (false, false) }
        if let element {
            guard target == reader.frame(element) else { return (false, false) }
        } else if target != window {
            return (false, false)
        }
        let point = CGPoint(x: target.rect.midX, y: target.rect.midY)
        guard let (bar, before) = reader.verticalScrollbar(in: self, at: point),
              visible(window: window, target: target), allowsInput else { return (false, false) }
        scrollUsed = true
        guard Input.scrollInWindow(at: point, dy: dy, pid: app.processIdentifier) else { return (false, false) }
        // A changed scrollbar for the same scroll area verifies movement.
        // Animations, unrelated AX changes and dispatch acknowledgement do not.
        for _ in 0..<10 {
            try? await Task.sleep(for: .milliseconds(75))
            guard visible(window: window, target: target), allowsInput,
                  let (current, value) = reader.verticalScrollbar(in: self, at: point), current == bar
            else { return (true, false) }
            if value != before { return (true, (value > before) == (dy > 0)) }
        }
        return (true, false)
    }
}
