import AppKit
import ScreenCaptureKit
import Vision

// One short-lived process per explicit command. Never enumerate thumbnails,
// capture a display, or fall back to whichever window became active later.
enum CaptureError: Error { case unavailable }

struct Target: Equatable {
    let id: CGWindowID
    let owner: pid_t
    let bounds: CGRect

    static func front() throws -> Target {
        guard let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements],
                                                    kCGNullWindowID) as? [[String: Any]]
        else { throw CaptureError.unavailable }
        for item in list {
            guard item[kCGWindowLayer as String] as? Int == 0,
                  let pid = item[kCGWindowOwnerPID as String] as? pid_t,
                  pid != getppid(), pid != getpid() else { continue }
            guard let id = item[kCGWindowNumber as String] as? CGWindowID,
                  let rect = item[kCGWindowBounds as String] as? NSDictionary,
                  let bounds = CGRect(dictionaryRepresentation: rect),
                  bounds.width > 1, bounds.height > 1,
                  NSRunningApplication(processIdentifier: pid)?.activationPolicy == .regular
            else { throw CaptureError.unavailable }
            return Target(id: id, owner: pid, bounds: bounds)
        }
        throw CaptureError.unavailable
    }
}

struct Line: Encodable {
    let text: String
    let rect: [CGFloat]
}

@main struct EvidenceWindow {
    static func main() async {
        do {
            let args = Array(CommandLine.arguments.dropFirst())
            let result: Data
            switch args {
            case ["window"]:
                let target = try Target.front()
                guard CGPreflightScreenCaptureAccess() else {
                    CGRequestScreenCaptureAccess()
                    throw CaptureError.unavailable
                }
                let content = try await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: true)
                guard let window = content.windows.first(where: {
                    $0.windowID == target.id && $0.owningApplication?.processID == target.owner
                }), try Target.front() == target else { throw CaptureError.unavailable }
                let filter = SCContentFilter(desktopIndependentWindow: window)
                let config = SCStreamConfiguration()
                config.width = Int(filter.contentRect.width * CGFloat(filter.pointPixelScale))
                config.height = Int(filter.contentRect.height * CGFloat(filter.pointPixelScale))
                guard config.width > 0, config.height > 0, config.width * config.height <= 32_000_000
                else { throw CaptureError.unavailable }
                config.showsCursor = false
                config.ignoreShadowsSingleWindow = true
                let frame = try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: config)
                guard try Target.front() == target,
                      let png = NSBitmapImageRep(cgImage: frame).representation(using: .png, properties: [:]),
                      png.count <= 20 * 1024 * 1024 else { throw CaptureError.unavailable }
                result = png
            case ["read"]:
                // Vision runs locally on just the current preview, including
                // any prior blackouts. No text, title or image is logged.
                let data = FileHandle.standardInput.readDataToEndOfFile()
                guard data.count <= 20 * 1024 * 1024 else { throw CaptureError.unavailable }
                let request = VNRecognizeTextRequest()
                request.recognitionLevel = .accurate
                request.usesLanguageCorrection = false
                try VNImageRequestHandler(data: data, options: [:]).perform([request])
                let lines = (request.results ?? []).compactMap { observation -> Line? in
                    guard let text = observation.topCandidates(1).first?.string else { return nil }
                    let r = observation.boundingBox
                    return Line(text: text, rect: [r.minX, 1 - r.maxY, r.maxX, 1 - r.minY])
                }
                result = try JSONEncoder().encode(lines)
            default:
                throw CaptureError.unavailable
            }
            try FileHandle.standardOutput.write(contentsOf: result)
        } catch {
            exit(1)
        }
    }
}
