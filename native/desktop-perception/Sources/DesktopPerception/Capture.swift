import AppKit
import CoreImage
import CoreMedia
import ScreenCaptureKit

/// What the stream hands the host: a full keyframe, or only the region that changed.
public struct FrameEvent: Codable, Sendable {
    public enum Kind: String, Codable, Sendable { case key, delta }
    public var kind: Kind
    public var display: DisplayMap
    /// The region in capture pixels and in global screen points.
    public var image: Box
    public var screen: Box
    /// JPEG, base64. Kept in memory only; never written to disk.
    public var jpeg: String
    public var width: Int
    public var height: Int
    public var at: Double
}

public struct CaptureStats: Codable, Sendable {
    public var framesSeen = 0
    public var framesIdle = 0
    public var keyframes = 0
    public var deltas = 0
    public var bytesSent = 0
    public init() {}
}

/// A continuous ScreenCaptureKit stream of one display that excludes the host
/// app's own panels. It keeps only the latest frame, in memory, and emits a
/// region only when the screen changed: a still screen emits nothing.
public final class ScreenStream: NSObject, SCStreamOutput, SCStreamDelegate {
    public let fps: Int
    public let maxWidth: Int
    private let onFrame: (FrameEvent) -> Void
    private let onStop: (Error?) -> Void
    private let queue = DispatchQueue(label: "dex.perception.capture")
    private let context = CIContext(options: [.useSoftwareRenderer: false])
    private var stream: SCStream?
    private var map: DisplayMap?
    private var gate: ChangeGate
    private var wantKey = true
    private var latest: CVPixelBuffer?
    private var lastHashes: TileHashes?
    public private(set) var stats = CaptureStats()

    public init(
        fps: Int = 4, maxWidth: Int = 1440, gate: ChangeGate = ChangeGate(),
        onFrame: @escaping (FrameEvent) -> Void, onStop: @escaping (Error?) -> Void
    ) {
        self.fps = max(1, min(fps, 10)); self.maxWidth = maxWidth; self.gate = gate
        self.onFrame = onFrame; self.onStop = onStop
    }

    public static var permitted: Bool { CGPreflightScreenCaptureAccess() }

    /// Capture the display under the frontmost window, without the host's windows.
    public func start(excludingPID: Int32, workingPID: Int32? = nil) async throws {
        let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
        let frontPID = workingPID ?? NSWorkspace.shared.frontmostApplication?.processIdentifier
        let frontWindow = content.windows.first { $0.owningApplication?.processID == frontPID && $0.isOnScreen && $0.windowLayer == 0 }
        let display = content.displays.first { d in frontWindow.map { w in d.frame.intersects(w.frame) } ?? false }
            ?? content.displays.first { $0.displayID == CGMainDisplayID() } ?? content.displays[0]
        let excluded = content.applications.filter { $0.processID == excludingPID }
        let filter = SCContentFilter(display: display, excludingApplications: excluded, exceptingWindows: [])
        let scale = CGFloat(filter.pointPixelScale)
        let pixelWidth = Int(CGFloat(display.width) * scale)
        let width = min(pixelWidth, maxWidth)
        let height = Int((CGFloat(display.height) * CGFloat(width) / CGFloat(display.width)).rounded())
        let config = SCStreamConfiguration()
        config.width = width
        config.height = height
        config.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(fps))
        config.pixelFormat = kCVPixelFormatType_32BGRA
        config.showsCursor = false
        config.queueDepth = 3
        config.capturesAudio = false
        // CGDisplayBounds is in global points with a top-left origin, as Electron uses.
        let bounds = CGDisplayBounds(display.displayID)
        map = DisplayMap(displayID: display.displayID, screen: Box(bounds), imageWidth: width, imageHeight: height)
        let stream = SCStream(filter: filter, configuration: config, delegate: self)
        try stream.addStreamOutput(self, type: .screen, sampleHandlerQueue: queue)
        try await stream.startCapture()
        self.stream = stream
    }

    public func stop() {
        let stream = self.stream
        self.stream = nil
        queue.sync {
            latest = nil
            lastHashes = nil
            gate.reset()
        }
        Task { try? await stream?.stopCapture() }
    }

    /// Only report change inside this screen region (the window Dex works in); nil watches the whole display.
    public func setFocus(screen: CGRect?) {
        queue.async {
            guard let map = self.map else { return }
            self.gate.focus = screen.map { map.toImage($0) }.flatMap { $0.isEmpty ? nil : $0 }
            self.gate.reset()
        }
    }

    public func requestKeyframe() {
        queue.async { self.wantKey = true }
    }

    public func currentStats() -> CaptureStats { queue.sync { stats } }

    public var display: DisplayMap? { queue.sync { map } }

    public func stream(_ stream: SCStream, didStopWithError error: Error) {
        onStop(error)
    }

    public func stream(_ stream: SCStream, didOutputSampleBuffer buffer: CMSampleBuffer, of type: SCStreamOutputType) {
        guard type == .screen, let map,
              let attachments = CMSampleBufferGetSampleAttachmentsArray(buffer, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]],
              let info = attachments.first,
              let raw = info[.status] as? Int, let status = SCFrameStatus(rawValue: raw)
        else { return }
        stats.framesSeen += 1
        guard status == .complete, let pixels = CMSampleBufferGetImageBuffer(buffer) else {
            stats.framesIdle += 1
            return
        }
        latest = pixels
        let bounds = CGRect(x: 0, y: 0, width: map.imageWidth, height: map.imageHeight)
        let now = ProcessInfo.processInfo.systemUptime
        if wantKey {
            wantKey = false
            gate.reset()
            lastHashes = hashes(pixels)
            emit(.key, bounds, pixels, map, now)
            return
        }
        // Dirty rects are a hint: the window server often marks the whole
        // display dirty for a compositor pass that changed nothing visible.
        // Tile hashes confirm which tiles really changed.
        let dirty = (info[.dirtyRects] as? [NSDictionary])?.compactMap { CGRect(dictionaryRepresentation: $0) }
        if dirty?.isEmpty == false || dirty == nil, let next = hashes(pixels) {
            if let previous = lastHashes {
                let hint = dirty?.reduce(CGRect.null) { $0.union($1) }
                gate.add(next.changed(since: previous).filter { hint == nil || $0.intersects(hint!) })
            }
            lastHashes = next
        }
        for region in gate.take(at: now, bounds: bounds) {
            emit(.delta, region, pixels, map, now)
        }
    }

    private func hashes(_ pixels: CVPixelBuffer) -> TileHashes? {
        CVPixelBufferLockBaseAddress(pixels, .readOnly)
        defer { CVPixelBufferUnlockBaseAddress(pixels, .readOnly) }
        guard let base = CVPixelBufferGetBaseAddress(pixels) else { return nil }
        let width = CVPixelBufferGetWidth(pixels), height = CVPixelBufferGetHeight(pixels)
        let stride = CVPixelBufferGetBytesPerRow(pixels)
        return TileHashes(bytes: UnsafeRawBufferPointer(start: base, count: stride * height), width: width, height: height, bytesPerRow: stride)
    }

    private func emit(_ kind: FrameEvent.Kind, _ region: CGRect, _ pixels: CVPixelBuffer, _ map: DisplayMap, _ now: TimeInterval) {
        // Keyframes are downscaled further; deltas keep capture resolution so text stays legible.
        guard let encoded = jpeg(pixels, region, maxWidth: kind == .key ? 1280 : 1024) else { return }
        if kind == .key { stats.keyframes += 1 } else { stats.deltas += 1 }
        stats.bytesSent += encoded.data.count
        onFrame(FrameEvent(
            kind: kind, display: map, image: Box(region), screen: map.toScreen(region),
            jpeg: encoded.data.base64EncodedString(), width: encoded.width, height: encoded.height, at: now))
    }

    /// Encode part of a frame. `region` is in capture pixels, top-left origin.
    func jpeg(_ pixels: CVPixelBuffer, _ region: CGRect, maxWidth: Int) -> (data: Data, width: Int, height: Int)? {
        let height = CGFloat(CVPixelBufferGetHeight(pixels))
        var image = CIImage(cvPixelBuffer: pixels)
            .cropped(to: CGRect(x: region.minX, y: height - region.maxY, width: region.width, height: region.height))
        image = image.transformed(by: CGAffineTransform(translationX: -image.extent.minX, y: -image.extent.minY))
        let scale = min(1, CGFloat(maxWidth) / region.width)
        if scale < 1 { image = image.transformed(by: CGAffineTransform(scaleX: scale, y: scale)) }
        guard let color = CGColorSpace(name: CGColorSpace.sRGB),
              let data = context.jpegRepresentation(
                  of: image, colorSpace: color,
                  options: [CIImageRepresentationOption(rawValue: kCGImageDestinationLossyCompressionQuality as String): 0.6])
        else { return nil }
        return (data, Int(image.extent.width.rounded()), Int(image.extent.height.rounded()))
    }

    /// A crop of the latest frame, for OCR or a requested look. Global screen points in, nil before the first frame.
    public func latestImage(screen: CGRect?) -> (CGImage, Box)? {
        queue.sync {
            guard let pixels = latest, let map else { return nil }
            let full = CGRect(x: 0, y: 0, width: map.imageWidth, height: map.imageHeight)
            let region = screen.map { map.toImage($0).integral } ?? full
            guard !region.isEmpty else { return nil }
            let height = CGFloat(CVPixelBufferGetHeight(pixels))
            let image = CIImage(cvPixelBuffer: pixels)
                .cropped(to: CGRect(x: region.minX, y: height - region.maxY, width: region.width, height: region.height))
            guard let cg = context.createCGImage(image, from: image.extent) else { return nil }
            return (cg, map.toScreen(region))
        }
    }
}
