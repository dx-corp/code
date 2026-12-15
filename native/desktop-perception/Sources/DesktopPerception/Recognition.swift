import CoreGraphics
import Vision

public struct TextHit: Codable, Equatable, Sendable {
    public var text: String
    public var screen: Box
    public var confidence: Float
}

/// On-device text recognition over a crop, for grounding a named target when
/// the accessibility tree has nothing to name it (canvas, images, web content).
public enum TextRecognizer {
    /// `origin` is where the crop sits on screen, in global points.
    public static func recognize(_ image: CGImage, origin: Box, fast: Bool = false) throws -> [TextHit] {
        let request = VNRecognizeTextRequest()
        request.recognitionLevel = fast ? .fast : .accurate
        request.usesLanguageCorrection = !fast
        try VNImageRequestHandler(cgImage: image).perform([request])
        let sx = CGFloat(origin.width), sy = CGFloat(origin.height)
        return (request.results ?? []).compactMap { observation in
            guard let candidate = observation.topCandidates(1).first else { return nil }
            let b = observation.boundingBox  // normalized, bottom-left origin
            return TextHit(
                text: candidate.string,
                screen: Box(CGRect(
                    x: CGFloat(origin.x) + b.minX * sx, y: CGFloat(origin.y) + (1 - b.maxY) * sy,
                    width: b.width * sx, height: b.height * sy)),
                confidence: candidate.confidence)
        }
    }
}
