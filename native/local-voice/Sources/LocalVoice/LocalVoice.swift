import AVFoundation
import Speech

/// One utterance at a time. The caller owns keyboard input and decides what
/// to do with final text. A partial transcript is only a replaceable preview.
@MainActor
public final class LocalVoice {
    public enum Input {
        case file(URL)
        case microphone(onStart: @MainActor () -> Void)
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
        try Task.checkCancellation()
        guard !isMuted else { throw Failure.muted }
        guard current == nil else { throw Failure.busy }
        switch input {
        case .microphone:
            try Self.requirePermission(AVCaptureDevice.authorizationStatus(for: .audio))
        case .file(let url):
            guard url.isFileURL, (url.host ?? "").isEmpty else { throw Failure.unsupportedAudio }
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
                    reportingOptions: [.volatileResults], attributeOptions: []
                )
                let analyzer = SpeechAnalyzer(modules: [module])
                session.analyzer = analyzer
                try check(session)
                if !vocabulary.isEmpty {
                    let context = AnalysisContext()
                    context.contextualStrings[.general] = vocabulary
                    try await analyzer.setContext(context)
                    try check(session)
                }

                let collector = Task {
                    var final = ""
                    for try await result in module.results {
                        try self.check(session)
                        let text = String(result.text.characters)
                        preview(final + text)
                        if result.isFinal { final += text }
                    }
                    return final.trimmingCharacters(in: .whitespacesAndNewlines)
                }
                defer { collector.cancel() }

                switch input {
                case .file(let url):
                    let file = try AVAudioFile(forReading: url)
                    try await analyzer.start(inputAudioFile: file, finishAfterFile: true)
                case .microphone(let onStart):
                    guard let format = await SpeechAnalyzer.bestAvailableAudioFormat(compatibleWith: [module])
                    else { throw Failure.unsupportedAudio }
                    try check(session)
                    try Self.requirePermission(AVCaptureDevice.authorizationStatus(for: .audio))
                    let mic = try Microphone(format: format)
                    session.microphone = mic
                    onStart()
                    try check(session)
                    try await analyzer.start(inputSequence: mic.stream)
                    try await analyzer.finalizeAndFinishThroughEndOfInput()
                }
                let result = try await collector.value
                try check(session)
                guard !result.isEmpty else { throw Failure.silence }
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

    private func check(_ session: Session) throws {
        guard current === session, !Task.isCancelled else { throw CancellationError() }
    }

    @MainActor
    private final class Session {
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
