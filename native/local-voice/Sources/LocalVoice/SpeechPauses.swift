import AVFoundation
import Synchronization

/// Supplement Apple's speech detector when a short pause joins two requests.
/// Only request a boundary once speech resumes. A slow partial or an idle
/// microphone must never commit a command. Keep the audio stream open.
final class SpeechPauses: Sendable {
    private struct Position {
        var elapsed = 0.0
        var lastSound: Double?
    }

    private let position = Mutex(Position())
    let finalize: @Sendable (CMTime) async -> Void

    init(finalize: @escaping @Sendable (CMTime) async -> Void) {
        self.finalize = finalize
    }

    func observe(_ buffer: AVAudioPCMBuffer) -> CMTime? {
        // The engine and AVAudioFile supply float PCM. For other formats,
        // defer to native endpointing. Require quiet on every channel.
        guard let data = buffer.floatChannelData, !buffer.format.isInterleaved else { return nil }
        let hasSound = (0..<Int(buffer.format.channelCount)).contains { channel in
            let samples = UnsafeBufferPointer(start: data[channel], count: Int(buffer.frameLength))
            return samples.contains { abs($0) >= 0.005 }
        }
        let duration = Double(buffer.frameLength) / buffer.format.sampleRate
        let boundary = position.withLock { state -> Double? in
            let start = state.elapsed
            state.elapsed += duration
            guard hasSound else { return nil }
            defer { state.lastSound = state.elapsed }
            guard let previous = state.lastSound, start - previous >= 0.6 else { return nil }
            return (previous + start) / 2
        }
        return boundary.map { CMTime(seconds: $0, preferredTimescale: 16_000) }
    }
}
