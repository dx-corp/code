import AVFoundation
import Foundation
import Speech

/// One session at a time. The caller owns keyboard input and decides what
/// to do with final text. A partial transcript is only a replaceable preview.
@MainActor
public final class LocalVoice {
    public enum Input {
        case file(URL)
        case microphone(onStart: @MainActor () -> Void)
        case pcm48kMono(AsyncThrowingStream<Data, Error>, onStart: @MainActor () -> Void)
    }

    public enum Failure: Error {
        case busy, muted, permissionDenied, missingModel, unsupportedAudio, silence
    }

    public var isMuted = false {
        didSet { if isMuted { stop() } }
    }

    private var current: Session?
    public var isListening: Bool { current != nil }

    private let vocabulary: [String]

    /// A fixed, local domain vocabulary. Never supply the expected command.
    public init(vocabulary: [String] = []) {
        self.vocabulary = vocabulary
    }

    /// End microphone input and wait for the recognizer's final text.
    public func finish() {
        // A release during model preparation must not start the mic later.
        guard let microphone = current?.microphone else { return stop() }
        microphone.finish()
    }

    /// Synchronously invalidate every pending preview and result.
    public func stop() {
        let session = current
        current = nil
        session?.cancel()
    }

    static func requirePermission(_ status: AVAuthorizationStatus) throws {
        guard status == .authorized else { throw Failure.permissionDenied }
    }

    public func transcribe(
        _ input: Input, preview: @escaping @MainActor (String) -> Void = { _ in }
    ) async throws -> String {
        try await recognize(input, preview: preview, clause: nil)
    }

    /// Emit each finalized clause once, without restarting the audio source.
    /// Partial text replaces the preview since the last final callback.
    /// File streams replay in real time to exercise the same input path.
    public func stream(
        _ input: Input,
        partial: @escaping @MainActor (String) -> Void,
        final: @escaping @MainActor (String) -> Void
    ) async throws {
        _ = try await recognize(input, preview: partial, clause: final)
    }

    private func recognize(
        _ input: Input,
        preview: @escaping @MainActor (String) -> Void,
        clause: (@MainActor (String) -> Void)?
    ) async throws -> String {
        try Task.checkCancellation()
        guard !isMuted else { throw Failure.muted }
        guard current == nil else { throw Failure.busy }
        switch input {
        case .microphone:
            try Self.requirePermission(AVCaptureDevice.authorizationStatus(for: .audio))
        case .file(let url):
            guard url.isFileURL, (url.host ?? "").isEmpty else { throw Failure.unsupportedAudio }
        case .pcm48kMono:
            break
        }
        let session = Session()
        current = session
        defer {
            if current === session { current = nil }
            session.microphone?.finish()
        }
        return try await withTaskCancellationHandler {
            do {
                guard let locale = await DictationTranscriber.supportedLocale(
                    equivalentTo: Locale(identifier: "en-US")
                ), await DictationTranscriber.installedLocales.contains(locale)
                else { throw Failure.missingModel }

                let module = DictationTranscriber(
                    locale: locale, contentHints: [], transcriptionOptions: [],
                    reportingOptions: clause == nil ? [.volatileResults] : [.volatileResults, .frequentFinalization],
                    attributeOptions: []
                )
                // The detector marks pauses without closing the input. Dictation
                // alone can combine successive commands into a single result.
                let modules: [any SpeechModule] = clause == nil ? [module] : [module, SpeechDetector()]
                let analyzer = SpeechAnalyzer(modules: modules)
                session.analyzer = analyzer
                try check(session)
                if !vocabulary.isEmpty {
                    let context = AnalysisContext()
                    context.contextualStrings[.general] = vocabulary
                    try await analyzer.setContext(context)
                    try check(session)
                }

                let pauses = clause == nil ? nil : SpeechPauses { @MainActor [weak session] boundary in
                    guard let session, session.timeline.hasPartial else { return }
                    // Let a natural final or Stop win a race with this hint.
                    // Only recognizer finals are ever delivered to the host.
                    try? await session.analyzer?.finalize(through: boundary)
                }
                let collector = Task {
                    var final = ""
                    for try await result in module.results {
                        try self.check(session)
                        let text = String(result.text.characters)
                        if let clause {
                            let phrase = text.trimmingCharacters(in: .whitespacesAndNewlines)
                            if !phrase.isEmpty, session.timeline.accept(result.range, final: result.isFinal) {
                                if result.isFinal { clause(phrase) } else { preview(phrase) }
                            }
                            continue
                        }
                        preview(final + text)
                        if result.isFinal { final += text }
                    }
                    return final.trimmingCharacters(in: .whitespacesAndNewlines)
                }
                defer { collector.cancel() }

                switch input {
                case .file(let url):
                    let file = try AVAudioFile(forReading: url)
                    if let pauses {
                        guard let format = await SpeechAnalyzer.bestAvailableAudioFormat(compatibleWith: modules)
                        else { throw Failure.unsupportedAudio }
                        try check(session)
                        try await replay(file, format: format, analyzer: analyzer, pauses: pauses)
                    } else {
                        try await analyzer.start(inputAudioFile: file, finishAfterFile: true)
                    }
                case .microphone(let onStart):
                    guard let format = await SpeechAnalyzer.bestAvailableAudioFormat(compatibleWith: modules)
                    else { throw Failure.unsupportedAudio }
                    try check(session)
                    try Self.requirePermission(AVCaptureDevice.authorizationStatus(for: .audio))
                    let mic = try Microphone(format: format, pauses: pauses)
                    session.microphone = mic
                    onStart()
                    try check(session)
                    // Finalize the preceding clause before passing the first
                    // resumed buffer. The audio tap continues to enqueue input.
                    let audio = mic.stream.map { chunk in
                        if let boundary = chunk.boundary { await pauses?.finalize(boundary) }
                        return chunk.input
                    }
                    try await analyzer.start(inputSequence: audio)
                    try await analyzer.finalizeAndFinishThroughEndOfInput()
                case .pcm48kMono(let packets, let onStart):
                    guard let format = await SpeechAnalyzer.bestAvailableAudioFormat(compatibleWith: modules),
                          let source = AVAudioFormat(
                            commonFormat: .pcmFormatFloat32, sampleRate: 48_000, channels: 1, interleaved: false
                          ), let converter = AVAudioConverter(from: source, to: format)
                    else { throw Failure.unsupportedAudio }
                    try check(session)
                    onStart()
                    let audio = packets.map { @MainActor bytes in
                        try self.check(session)
                        guard bytes.count == 2048 * MemoryLayout<Float>.size,
                              let buffer = AVAudioPCMBuffer(pcmFormat: source, frameCapacity: 2048),
                              let samples = buffer.floatChannelData?[0]
                        else { throw Failure.unsupportedAudio }
                        buffer.frameLength = 2048
                        _ = bytes.copyBytes(to: UnsafeMutableRawBufferPointer(start: samples, count: bytes.count))
                        if let pauses, let boundary = pauses.observe(buffer) {
                            await pauses.finalize(boundary)
                        }
                        return try Microphone.convert(buffer, using: converter)
                    }
                    try await analyzer.start(inputSequence: audio)
                    try await analyzer.finalizeAndFinishThroughEndOfInput()
                }
                let result = try await collector.value
                try check(session)
                guard clause != nil || !result.isEmpty else { throw Failure.silence }
                return result
            } catch {
                session.cancel()
                try check(session)
                throw error
            }
        } onCancel: {
            Task { @MainActor in
                if self.current === session { self.stop() }
            }
        }
    }

    // Drive the analyzer with the same converted PCM buffers as live capture.
    // Absolute sample deadlines keep decoder and scheduler overhead from accumulating.
    private func replay(
        _ file: AVAudioFile, format: AVAudioFormat, analyzer: SpeechAnalyzer, pauses: SpeechPauses
    ) async throws {
        let source = file.processingFormat
        guard source.sampleRate > 0, let converter = AVAudioConverter(from: source, to: format)
        else { throw Failure.unsupportedAudio }
        let stream = Self.fileStream(file, converter: converter, pauses: pauses)
        try await analyzer.start(inputSequence: stream)
        try await analyzer.finalizeAndFinishThroughEndOfInput()
    }

    // The recognizer pulls each buffer. Decoder stalls can delay a replay,
    // but cannot overflow a producer queue or lose unconsumed audio.
    static func fileStream(
        _ file: AVAudioFile, converter: AVAudioConverter, pauses: SpeechPauses? = nil
    ) -> AsyncThrowingStream<AnalyzerInput, Error> {
        let start = ContinuousClock.now
        return AsyncThrowingStream(unfolding: { @MainActor in
            try Task.checkCancellation()
            guard file.framePosition < file.length else { return nil }
            let source = file.processingFormat
            guard let buffer = AVAudioPCMBuffer(pcmFormat: source, frameCapacity: 2048)
            else { throw Failure.unsupportedAudio }
            try file.read(into: buffer)
            let offset = Double(file.framePosition) / source.sampleRate
            try await Task.sleep(until: start.advanced(by: .seconds(offset)), clock: .continuous)
            if let pauses, let boundary = pauses.observe(buffer) {
                await pauses.finalize(boundary)
            }
            return try Microphone.convert(buffer, using: converter)
        })
    }

    private func check(_ session: Session) throws {
        guard current === session, !Task.isCancelled else { throw CancellationError() }
    }

    // Ignore revisions to already committed audio. Equal words at later
    // timestamps are distinct requests, including repeated "next one".
    struct Timeline {
        private var committed = CMTime.zero
        private(set) var hasPartial = false

        mutating func accept(_ range: CMTimeRange, final: Bool) -> Bool {
            guard range.end > committed else { return false }
            if final { committed = range.end }
            hasPartial = !final
            return true
        }
    }

    @MainActor
    private final class Session {
        var timeline = Timeline()
        var analyzer: SpeechAnalyzer?
        var microphone: Microphone?

        func cancel() {
            microphone?.finish()
            if let analyzer {
                self.analyzer = nil
                Task { await analyzer.cancelAndFinishNow() }
            }
        }
    }
}
