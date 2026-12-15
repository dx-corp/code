import AVFoundation
import Speech
import Synchronization

/// Created only after the host has permission. There is no permission prompt,
/// recording file, or network transport in the audio path.
final class Microphone {
    private let engine = AVAudioEngine()
    typealias Chunk = (input: AnalyzerInput, boundary: CMTime?)
    let stream: AsyncThrowingStream<Chunk, Error>
    private let continuation: AsyncThrowingStream<Chunk, Error>.Continuation
    private var ended = false

    init(format: AVAudioFormat, pauses: SpeechPauses?) throws {
        (stream, continuation) = AsyncThrowingStream.makeStream(bufferingPolicy: .bufferingOldest(16))
        let node = engine.inputNode
        let source = node.outputFormat(forBus: 0)
        guard source.sampleRate > 0, source.channelCount > 0,
              let converter = AVAudioConverter(from: source, to: format)
        else { throw LocalVoice.Failure.unsupportedAudio }

        let conversion = Mutex(converter)
        let receive: @Sendable (AVAudioPCMBuffer) -> Void = { [continuation] buffer in
            do {
                let input = try conversion.withLock { try Self.convert(buffer, using: $0) }
                let chunk = Chunk(input, pauses?.observe(buffer))
                if case .dropped = continuation.yield(chunk) {
                    // Never accept a partial command after an audio gap.
                    continuation.finish(throwing: LocalVoice.Failure.unsupportedAudio)
                }
            } catch {
                continuation.finish(throwing: error)
            }
        }
        #if compiler(>=6.4)
        if #available(macOS 27, *) {
            try node.installAudioTap(onBus: 0, bufferSize: 2048, format: source) { buffer, _ in
                receive(AVAudioPCMBuffer(copying: buffer))
            }
        } else {
            node.installTap(onBus: 0, bufferSize: 2048, format: source) { buffer, _ in receive(buffer) }
        }
        #else
        node.installTap(onBus: 0, bufferSize: 2048, format: source) { buffer, _ in receive(buffer) }
        #endif
        do { try engine.start() } catch {
            finish()
            throw error
        }
    }

    func finish() {
        guard !ended else { return }
        ended = true
        engine.stop()
        engine.inputNode.removeTap(onBus: 0)
        continuation.finish()
    }

    static func convert(_ buffer: AVAudioPCMBuffer, using converter: AVAudioConverter) throws -> AnalyzerInput {
        let target = converter.outputFormat
        let frames = ceil(Double(buffer.frameLength) * target.sampleRate / buffer.format.sampleRate)
        guard let output = AVAudioPCMBuffer(pcmFormat: target, frameCapacity: AVAudioFrameCount(frames))
        else { throw LocalVoice.Failure.unsupportedAudio }
        var error: NSError?
        var sent = false
        let status = converter.convert(to: output, error: &error) { _, state in
            if sent {
                state.pointee = .noDataNow
                return nil
            }
            sent = true
            state.pointee = .haveData
            return buffer
        }
        if let error { throw error }
        guard status != .error, output.frameLength > 0 else { throw LocalVoice.Failure.unsupportedAudio }
        return AnalyzerInput(buffer: output)
    }
}

// The standalone verifier supplies its own terminal confirmation and system
// request. Library transcription never requests permission on its own.
@MainActor
package func confirmMicrophoneAccess(
    status: AVAuthorizationStatus,
    confirm: () -> Bool,
    request: () async -> Bool
) async throws {
    try Task.checkCancellation()
    if status == .notDetermined {
        guard confirm() else { throw CancellationError() }
        try Task.checkCancellation()
        guard await request() else { throw LocalVoice.Failure.permissionDenied }
        try Task.checkCancellation()
    } else {
        try LocalVoice.requirePermission(status)
    }
}
