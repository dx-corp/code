import AVFoundation
import Synchronization

/// Supplement Apple's speech detector when a short pause joins two requests.
/// Only request a boundary once speech resumes. A slow partial or an idle
/// microphone must never commit a command. Keep the audio stream open.
final class SpeechPauses: Sendable {
    private struct Position {
        var elapsed: Int64 = 0
        var lastSoundEnd: Int64?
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
        // Count the quiet samples on either side of a buffer boundary too.
        // Treating a whole buffer as sound can hide a pause between requests.
        let count = Int(buffer.frameLength)
        var first = count
        var end = 0
        for channel in 0..<Int(buffer.format.channelCount) {
            let samples = UnsafeBufferPointer(start: data[channel], count: count)
            guard let start = samples.firstIndex(where: { abs($0) >= 0.005 }),
                  let last = samples.lastIndex(where: { abs($0) >= 0.005 }) else { continue }
            first = min(first, start)
            end = max(end, last + 1)
        }
        let rate = buffer.format.sampleRate
        let boundary = position.withLock { state -> Double? in
            let offset = state.elapsed
            state.elapsed += Int64(count)
            guard end > 0 else { return nil }
            defer { state.lastSoundEnd = offset + Int64(end) }
            let resumed = offset + Int64(first)
            guard let previous = state.lastSoundEnd, Double(resumed - previous) >= 0.6 * rate else { return nil }
            return Double(previous + resumed) / (2 * rate)
        }
        return boundary.map { CMTime(seconds: $0, preferredTimescale: 16_000) }
    }
}
