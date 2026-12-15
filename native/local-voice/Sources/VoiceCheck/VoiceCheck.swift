import AVFoundation
import LocalVoice

// The synthetic fixture has one target of each kind. This vocabulary is
// only for scoring. Production dictation is free-form.
private enum Prompt: String, CaseIterable {
    case find = "Find the flagged order"
    case show = "Show the order number"
    case fill = "Fill the draft"
    case clear = "Clear the draft"
    case stop = "Stop listening"

    static func words(_ text: String) -> [Substring] {
        text.lowercased().split { !$0.isLetter && !$0.isNumber }
    }

    static func recognize(_ text: String) -> Self? {
        var heard = words(text)
        if heard.count > 2, ["a", "an"].contains(heard[1]) { heard[1] = "the" }
        return allCases.first { words($0.rawValue) == heard }
    }
}

@main
@MainActor
struct VoiceCheck {
    enum CheckFailure: Error { case usage, synthesis, mismatch, interrupted, expectedSilence }

    static func main() async {
        do {
            try await run()
        } catch LocalVoice.Failure.permissionDenied {
            if AVCaptureDevice.authorizationStatus(for: .audio) == .restricted {
                print("Microphone access is restricted on this Mac. Check Screen Time or device policy.")
            } else {
                print("Open System Settings > Privacy & Security > Microphone and enable Terminal.")
                print("Quit and reopen Terminal, then run the microphone check again.")
            }
            exit(1)
        } catch LocalVoice.Failure.missingModel {
            print("The local US English speech model is missing.")
            exit(1)
        } catch is CancellationError {
            print("Voice check stopped.")
            exit(1)
        } catch CheckFailure.usage {
            print("Run voice-check --clips or opt in from a terminal with voice-check --microphone.")
            exit(2)
        } catch {
            print("Voice check failed. \(type(of: error))")
            exit(1)
        }
    }

    static func run() async throws {
        let voice = LocalVoice(vocabulary: ["flagged order", "draft", "order number"])
        switch Array(CommandLine.arguments.dropFirst()) {
        case ["--clips"]:
            guard Prompt.recognize("find the pending order") == nil,
                  Prompt.recognize("clear the draft") != .fill,
                  Prompt.recognize("fill the draft and submit") == nil,
                  Prompt.recognize("find the flag door door") == nil
            else { throw CheckFailure.mismatch }
            try await replay(voice)
        case ["--microphone"]:
            guard isatty(STDIN_FILENO) == 1 else { throw CheckFailure.usage }
            try await confirmMicrophoneAccess(
                status: AVCaptureDevice.authorizationStatus(for: .audio),
                confirm: {
                    print("Press Return to request microphone permission from macOS or q to exit.")
                    return readLine() == ""
                },
                request: { await AVCaptureDevice.requestAccess(for: .audio) }
            )
            for prompt in Prompt.allCases {
                print("Press Return to use the microphone for five seconds or enter q to quit.")
                guard readLine() == "" else { throw CancellationError() }
                var timer: Task<Void, Error>?
                defer { timer?.cancel() }
                let text = try await voice.transcribe(.microphone {
                    print("Listening. Say “\(prompt.rawValue)”")
                    timer = Task {
                        try await Task.sleep(for: .seconds(5))
                        voice.finish()
                    }
                })
                guard Prompt.recognize(text) == prompt else { throw CheckFailure.mismatch }
                print("\(prompt) passed. Listening ended.")
            }
        default:
            throw CheckFailure.usage
        }
    }

    static func replay(_ voice: LocalVoice) async throws {
        let root = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: false)
        defer { try? FileManager.default.removeItem(at: root) }
        var matches = 0
        var literal = 0
        for speed in [130, 155, 180, 205] {
            for prompt in Prompt.allCases {
                let file = root.appending(path: "\(prompt)-\(speed).aiff")
                try synthesize(prompt.rawValue, speed: speed, file: file)

                var previews = 0
                let text = try await voice.transcribe(.file(file)) { _ in previews += 1 }
                let intent = Prompt.recognize(text)
                if intent == prompt { matches += 1 }
                if Prompt.words(text) == Prompt.words(prompt.rawValue) { literal += 1 }
                print("speed=\(speed) expected=\(prompt) heard=\(intent.map { String(describing: $0) } ?? "unknown") updates=\(previews) synthetic=\(text)")
                if speed == 130, prompt == .find {
                    try await interrupt(voice, file)
                }
            }
        }
        print("Microphone off. Matched \(matches)/20 intents and \(literal)/20 literal commands.")
        guard matches >= 18 else { throw CheckFailure.mismatch }
        try await silence(voice, root.appending(path: "silence.caf"))
        try await continuous(root.appending(path: "session.aiff"))
    }

    static func synthesize(_ text: String, speed: Int, file: URL) throws {
        let say = Process()
        say.executableURL = URL(filePath: "/usr/bin/say")
        say.arguments = ["-v", "Samantha", "-r", String(speed), "-o", file.path, text]
        try say.run()
        say.waitUntilExit()
        guard say.terminationStatus == 0 else { throw CheckFailure.synthesis }
    }

    static func continuous(_ file: URL) async throws {
        let commands: [Prompt] = [.show, .fill, .clear, .stop]
        let text = commands.map { $0.rawValue + "." }.joined(separator: " [[slnc 1500]] ")
        try synthesize(text, speed: 155, file: file)
        let voice = LocalVoice()
        var finals: [Prompt?] = []
        var previews = 0
        var firstFinal: ContinuousClock.Instant?
        var lastFinal: ContinuousClock.Instant?
        try await voice.stream(.file(file), partial: { _ in previews += 1 }, final: {
            firstFinal = firstFinal ?? .now
            lastFinal = .now
            finals.append(Prompt.recognize($0))
        })
        // A batch replay would deliver the whole session in one burst.
        guard let firstFinal, let lastFinal, firstFinal.duration(to: lastFinal) >= .seconds(3),
              previews > 0, finals == commands.map(Optional.some), !voice.isListening
        else { throw CheckFailure.mismatch }
        print("Continuous session recognized four successive commands in order")

        finals.removeAll()
        do {
            try await voice.stream(.file(file), partial: { _ in voice.stop() }, final: {
                finals.append(Prompt.recognize($0))
            })
            throw CheckFailure.interrupted
        } catch is CancellationError {
            guard finals.isEmpty, !voice.isListening else { throw CheckFailure.interrupted }
            print("Stopping a partial discarded all pending commands")
        }

        // Restart on the same instance. A repeated follow-up is a new turn.
        // The host can act on a partial Stop before it becomes a final.
        let followUps = file.deletingLastPathComponent().appending(path: "follow-ups.aiff")
        try synthesize(
            "Show me paste. [[slnc 750]] Next one. [[slnc 750]] Next one. [[slnc 750]] Stop listening. [[slnc 800]]",
            speed: 155, file: followUps
        )
        var turns: [[Substring]] = []
        var stopped = false
        do {
            try await voice.stream(.file(followUps), partial: { text in
                if Prompt.recognize(text) == .stop {
                    stopped = true
                    voice.stop()
                }
            }, final: { turns.append(Prompt.words($0)) })
            throw CheckFailure.interrupted
        } catch is CancellationError {
            guard stopped, !voice.isListening,
                  turns == ["show me paste", "next one", "next one"].map(Prompt.words)
            else { throw CheckFailure.mismatch }
            print("Restart preserved both follow-ups and stopped on a partial before a final")
        }
    }

    static func interrupt(_ voice: LocalVoice, _ file: URL) async throws {
        for mute in [false, true] {
            var updates = 0
            do {
                _ = try await voice.transcribe(.file(file)) { _ in
                    updates += 1
                    if mute { voice.isMuted = true } else { voice.stop() }
                }
                throw CheckFailure.interrupted
            } catch is CancellationError {
                guard updates == 1, !voice.isListening else { throw CheckFailure.interrupted }
                print(mute ? "Mute discarded input" : "Stop discarded input")
            }
            voice.isMuted = false
        }
    }

    static func silence(_ voice: LocalVoice, _ url: URL) async throws {
        let format = AVAudioFormat(standardFormatWithSampleRate: 16_000, channels: 1)!
        let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 16_000)!
        buffer.frameLength = buffer.frameCapacity
        buffer.floatChannelData![0].update(repeating: 0, count: Int(buffer.frameLength))
        try AVAudioFile(forWriting: url, settings: format.settings).write(from: buffer)
        do {
            _ = try await voice.transcribe(.file(url))
            throw CheckFailure.expectedSilence
        } catch LocalVoice.Failure.silence {
            print("Silence returned no command")
        }
    }
}
