import CoreGraphics
import Foundation

/// A rectangle in whole units. Image rectangles are capture pixels with the
/// origin at the top left of the captured display; screen rectangles are
/// global points with the origin at the top left of the primary display, the
/// space Electron and the overlay geometry use.
public struct Box: Codable, Hashable, Sendable {
    public var x: Int
    public var y: Int
    public var width: Int
    public var height: Int

    public init(x: Int, y: Int, width: Int, height: Int) {
        self.x = x; self.y = y; self.width = width; self.height = height
    }

    public init(_ rect: CGRect) {
        let r = rect.standardized.integral
        self.init(x: Int(r.minX), y: Int(r.minY), width: Int(r.width), height: Int(r.height))
    }

    public var rect: CGRect { CGRect(x: x, y: y, width: width, height: height) }
    public var area: Int { width * height }
}

/// One display as captured: where it is on screen and how many pixels a frame has.
public struct DisplayMap: Codable, Equatable, Sendable {
    public var displayID: UInt32
    public var screen: Box
    public var imageWidth: Int
    public var imageHeight: Int

    public init(displayID: UInt32, screen: Box, imageWidth: Int, imageHeight: Int) {
        self.displayID = displayID; self.screen = screen
        self.imageWidth = imageWidth; self.imageHeight = imageHeight
    }

    var sx: CGFloat { CGFloat(screen.width) / CGFloat(imageWidth) }
    var sy: CGFloat { CGFloat(screen.height) / CGFloat(imageHeight) }

    /// Capture pixels to global screen points, rounded outward.
    public func toScreen(_ image: CGRect) -> Box {
        Box(CGRect(
            x: CGFloat(screen.x) + image.minX * sx, y: CGFloat(screen.y) + image.minY * sy,
            width: image.width * sx, height: image.height * sy))
    }

    /// Global screen points to capture pixels, clipped to the frame.
    public func toImage(_ point: CGRect) -> CGRect {
        CGRect(
            x: (point.minX - CGFloat(screen.x)) / sx, y: (point.minY - CGFloat(screen.y)) / sy,
            width: point.width / sx, height: point.height / sy
        ).intersection(CGRect(x: 0, y: 0, width: imageWidth, height: imageHeight))
    }
}

/// Decides when screen change is worth a model's attention.
///
/// Changes are kept as a few separate regions (scattered small changes do
/// not balloon into one screen-sized box), clipped to the focus region (the
/// window Dex is working in) when one is set, and emitted at most once per
/// `interval`. A change smaller than `minArea` pixels in total (a blinking
/// caret) is dropped, and a region that changes in the same place on nearly
/// every frame (a spinner, a looping animation) is muted after `muteAfter`
/// back-to-back emissions until the next keyframe, so a window that is only
/// animating sends nothing. A field that changes now and then is never muted.
public struct ChangeGate: Sendable {
    public let minArea: Int
    public let interval: TimeInterval
    public let padding: CGFloat
    public let maxRegions: Int
    public let muteAfter: Int
    public var focus: CGRect?
    private(set) var pending: [CGRect] = []
    private(set) var muted: [CGRect] = []
    private var repeats: [Box: (count: Int, at: TimeInterval)] = [:]
    private var lastEmit: TimeInterval = -.infinity

    public init(minArea: Int = 900, interval: TimeInterval = 0.25, padding: CGFloat = 8, maxRegions: Int = 4, muteAfter: Int = 3) {
        self.minArea = minArea; self.interval = interval; self.padding = padding
        self.maxRegions = maxRegions; self.muteAfter = muteAfter
    }

    public mutating func add(_ rects: [CGRect]) {
        for raw in rects {
            let rect = focus.map { raw.intersection($0) } ?? raw
            guard !rect.isNull, rect.width >= 1, rect.height >= 1 else { continue }
            if muted.contains(where: { $0.contains(rect) }) { continue }
            var merged = rect
            // Absorb every region that touches this one (within 32px).
            pending.removeAll { existing in
                guard existing.insetBy(dx: -32, dy: -32).intersects(merged) else { return false }
                merged = merged.union(existing)
                return true
            }
            pending.append(merged)
        }
        while pending.count > maxRegions { mergeCheapestPair() }
    }

    private mutating func mergeCheapestPair() {
        var best = (0, 1, CGFloat.infinity)
        for i in 0..<pending.count {
            for j in (i + 1)..<pending.count {
                let a = pending[i], b = pending[j], u = a.union(b)
                let cost = u.width * u.height - a.width * a.height - b.width * b.height
                if cost < best.2 { best = (i, j, cost) }
            }
        }
        let union = pending[best.0].union(pending[best.1])
        pending.remove(at: best.1)
        pending[best.0] = union
    }

    /// The regions to send now, or nothing.
    public mutating func take(at now: TimeInterval, bounds: CGRect) -> [CGRect] {
        guard !pending.isEmpty, now - lastEmit >= interval else { return [] }
        let regions = pending
        pending = []
        let area = regions.reduce(0) { $0 + Int($1.width * $1.height) }
        guard area >= minArea else { return [] }
        lastEmit = now
        let out = regions.map { $0.insetBy(dx: -padding, dy: -padding).intersection(bounds).integral }
            .filter { !$0.isEmpty }
        // Back to back means within a few emission intervals of the last one.
        let window = max(0.5, interval * 3)
        repeats = repeats.filter { now - $0.value.at <= window }
        for region in out {
            let key = Box(region)
            let count = (repeats[key]?.count ?? 0) + 1
            repeats[key] = (count, now)
            if count >= muteAfter { muted.append(region) }
        }
        return out
    }

    /// Forget pending change and muted animations: the next frame is a fresh look.
    public mutating func reset() {
        pending = []
        muted = []
        repeats = [:]
    }
}

/// Hashes fixed tiles of a BGRA frame. Used to confirm locally that an action
/// changed the screen where expected, without another model call, and to
/// find change when a frame carries no dirty rectangles.
public struct TileHashes: Equatable, Sendable {
    public static let tile = 32
    public let columns: Int
    public let rows: Int
    public let values: [UInt64]

    public init(bytes: UnsafeRawBufferPointer, width: Int, height: Int, bytesPerRow: Int) {
        let t = Self.tile
        columns = (width + t - 1) / t
        rows = (height + t - 1) / t
        var values = [UInt64](repeating: 0xcbf29ce484222325, count: columns * rows)
        for y in 0..<height {
            let row = y / t
            let line = bytes.baseAddress!.advanced(by: y * bytesPerRow)
            for column in 0..<columns {
                let start = column * t
                let count = min(t, width - start) * 4
                var hash = values[row * columns + column]
                let pixels = line.advanced(by: start * 4).assumingMemoryBound(to: UInt8.self)
                // Sample every other pixel: enough to see any real UI change.
                var i = 0
                while i < count {
                    hash = (hash ^ UInt64(pixels[i]) ^ (UInt64(pixels[i + 1]) << 8)
                        ^ (UInt64(pixels[i + 2]) << 16)) &* 0x100000001b3
                    i += 8
                }
                values[row * columns + column] = hash
            }
        }
        self.values = values
    }

    /// Tiles that differ, as image rectangles merged per row.
    public func changed(since other: TileHashes) -> [CGRect] {
        guard other.columns == columns, other.rows == rows else {
            return [CGRect(x: 0, y: 0, width: columns * Self.tile, height: rows * Self.tile)]
        }
        let t = CGFloat(Self.tile)
        var rects: [CGRect] = []
        for row in 0..<rows {
            var run: Int?
            for column in 0...columns {
                let differs = column < columns && values[row * columns + column] != other.values[row * columns + column]
                if differs, run == nil { run = column }
                if !differs, let start = run {
                    rects.append(CGRect(x: CGFloat(start) * t, y: CGFloat(row) * t, width: CGFloat(column - start) * t, height: t))
                    run = nil
                }
            }
        }
        return rects
    }
}
