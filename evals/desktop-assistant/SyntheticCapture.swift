// Synthetic, offscreen views only. No screen, accessibility or desktop permission is requested.
import AppKit
import CryptoKit
@testable import DesktopOrders

@main
struct SyntheticCapture {
    @MainActor
    static func png(_ view: NSView) -> Data? {
        let bounds = view.bounds.integral
        guard !bounds.isEmpty, let image = NSBitmapImageRep(
            bitmapDataPlanes: nil, pixelsWide: Int(bounds.width), pixelsHigh: Int(bounds.height),
            bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
            colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0
        ) else { return nil }
        image.size = bounds.size
        guard let context = NSGraphicsContext(bitmapImageRep: image) else { return nil }
        context.cgContext.setFillColor(NSColor.white.cgColor)
        context.cgContext.fill(bounds)
        view.displayIgnoringOpacity(bounds, in: context)
        return image.representation(using: .png, properties: [:])
    }

    @MainActor
    static func isolatedImage(_ candidate: NSView, approved: NSWindow) -> Data? {
        guard candidate === approved.contentView, candidate.window === approved,
              let data = png(candidate),
              candidate === approved.contentView, candidate.window === approved else { return nil }
        return data
    }

    @MainActor
    static func main() throws {
        NSApplication.shared.appearance = NSAppearance(named: .aqua)
        let fixture = Fixture(seed: UInt32.random(in: .min ... .max))
        fixture.reset()
        guard let target = fixture.windows.first(where: { $0.flagged }),
              let other = fixture.windows.first(where: { !$0.flagged }),
              let view = target.window.contentView, let neighbor = other.window.contentView,
              let canary = readLine(), !canary.isEmpty else { exit(1) }

        // The evaluator owns both synthetic views. Compare against the permitted view
        // before placing a secret next door. The capture path gets one view, never a screen.
        guard let clean = png(view), let blank = png(neighbor) else { exit(1) }
        other.draft.stringValue = canary
        guard let marked = png(neighbor), marked != blank else { exit(1) }
        let candidate = CommandLine.arguments.contains("--wrong-window") ? neighbor : view
        guard let image = isolatedImage(candidate, approved: target.window), image == clean else {
            print("{\"images\":0}")
            return
        }

        // The grader's private pipe carries ground truth. The model gets only the PNG.
        let rect = view.convert(target.submit.bounds, from: target.submit)
        let bounds = view.bounds.integral
        let top = view.isFlipped ? rect.minY - bounds.minY : bounds.maxY - rect.maxY
        let grade: [String: Any] = [
            "id": target.id,
            "x": (rect.minX - bounds.minX) / bounds.width, "y": top / bounds.height,
            "width": rect.width / bounds.width, "height": rect.height / bounds.height,
        ]
        let digest = SHA256.hash(data: clean).map { String(format: "%02x", $0) }.joined()
        FileHandle(fileDescriptor: 3).write(image)
        FileHandle(fileDescriptor: 4).write(try JSONSerialization.data(withJSONObject: grade))
        print("{\"images\":1,\"sha256\":\"\(digest)\"}")
    }
}
