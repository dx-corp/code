import AVFoundation
import Testing
@testable import LocalVoice

@MainActor
struct VoiceTests {
    @Test func permissionIsNeverImplicit() throws {
        for status in [AVAuthorizationStatus.denied, .restricted, .notDetermined] {
            #expect(throws: LocalVoice.Failure.permissionDenied) {
                try LocalVoice.requirePermission(status)
            }
        }
        try LocalVoice.requirePermission(.authorized)
    }

    @Test func onlyConfirmedFirstUseCanRequestAccess() async throws {
        var prompts = 0
        var requests = 0
        func simulate(_ status: AVAuthorizationStatus, confirm: Bool, grant: Bool = true) async throws {
            try await confirmMicrophoneAccess(status: status, confirm: {
                prompts += 1
                return confirm
            }, request: {
                requests += 1
                return grant
            })
        }
        try await simulate(.authorized, confirm: false)
        for status in [AVAuthorizationStatus.denied, .restricted] {
            await #expect(throws: LocalVoice.Failure.permissionDenied) {
                try await simulate(status, confirm: true)
            }
        }
        #expect(prompts == 0 && requests == 0)
        await #expect(throws: CancellationError.self) { try await simulate(.notDetermined, confirm: false) }
        #expect(prompts == 1 && requests == 0)
        await #expect(throws: LocalVoice.Failure.permissionDenied) {
            try await simulate(.notDetermined, confirm: true, grant: false)
        }
        try await simulate(.notDetermined, confirm: true)
        #expect(prompts == 3 && requests == 2)
    }

    @Test func cancelledActivationNeverRequestsPermission() async throws {
        let task = Task { @MainActor in
            try await confirmMicrophoneAccess(status: .notDetermined, confirm: {
                Issue.record("Cancelled activation requested confirmation")
                return true
            }, request: {
                Issue.record("Cancelled activation requested access")
                return true
            })
        }
        task.cancel()
        await #expect(throws: CancellationError.self) { try await task.value }
    }

    @Test func committedAudioCannotEchoOrCancelTheTurn() {
        var timeline = LocalVoice.Timeline()
        let first = CMTimeRange(start: .zero, duration: CMTime(value: 1, timescale: 1))
        let second = CMTimeRange(start: first.end, duration: first.duration)
        #expect(timeline.accept(first, final: false) == true)
        #expect(timeline.hasPartial)
        #expect(timeline.accept(first, final: true) == true)
        #expect(timeline.accept(first, final: false) == false)
        #expect(timeline.accept(first, final: true) == false)
        #expect(!timeline.hasPartial)
        #expect(timeline.accept(second, final: true) == true)
        #expect(timeline.accept(first, final: false) == false)
    }

    @Test func onlyResumedSpeechAfterAQuietGapRequestsABoundary() throws {
        var boundaries: [CMTime] = []
        let pauses = SpeechPauses { _ in }
        let format = try #require(AVAudioFormat(standardFormatWithSampleRate: 16_000, channels: 2))
        let buffer = try #require(AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 1600))
        buffer.frameLength = buffer.frameCapacity
        let samples = try #require(buffer.floatChannelData)
        samples[0].update(repeating: 0, count: 1600)
        func feed(_ value: Float, count: Int) {
            samples[1].update(repeating: value, count: 1600)
            for _ in 0..<count {
                if let time = pauses.observe(buffer) { boundaries.append(time) }
            }
        }
        feed(0, count: 12)
        feed(0.2, count: 3)
        feed(0, count: 3)
        feed(0.2, count: 4)
        feed(0, count: 8)
        #expect(boundaries.isEmpty)
        feed(0.2, count: 4)
        #expect(boundaries.count == 1)
        #expect(boundaries.first?.seconds == 2.6)
    }

    @Test(arguments: [9_599, 9_600, 10_400])
    func quietSamplesAtBothBufferEdgesCountTowardThePause(gap: Int) throws {
        // 16 kHz audio. Only four complete 2048-frame buffers are silent.
        // The gap straddles the end of channel 1 and the start of channel 0.
        let format = try #require(AVAudioFormat(standardFormatWithSampleRate: 16_000, channels: 2))
        let buffer = try #require(AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 2048))
        buffer.frameLength = 2048
        let data = try #require(buffer.floatChannelData)
        let end = 800
        let resume = end + gap - 5 * 2048
        let pauses = SpeechPauses { _ in }
        for i in 0...5 {
            for channel in 0..<2 { data[channel].update(repeating: 0.001, count: 2048) }
            if i == 0 {
                data[0][0] = 0.1
                data[1][end - 1] = -0.1
            }
            if i == 5 {
                data[0][resume] = -0.1
                data[1][2047] = 0.1
            }
            let boundary = pauses.observe(buffer)
            if i < 5 || gap < 9_600 {
                #expect(boundary == nil)
            } else {
                #expect(boundary == CMTime(value: Int64(end + gap / 2), timescale: 16_000))
            }
        }
        #expect(pauses.observe(buffer) == nil)
    }

    @Test func muteWinsBeforeOpeningAnyAudioSource() async throws {
        let voice = LocalVoice()
        voice.isMuted = true
        await #expect(throws: LocalVoice.Failure.muted) {
            _ = try await voice.transcribe(.file(URL(filePath: "/missing")))
        }
        #expect(!voice.isListening)
    }

    @Test func rejectNetworkSourcesBeforeLoading() async throws {
        let voice = LocalVoice()
        for location in ["https://example.invalid/test.caf", "file://other-host/test.caf"] {
            let url = try #require(URL(string: location))
            await #expect(throws: LocalVoice.Failure.unsupportedAudio) {
                _ = try await voice.transcribe(.file(url))
            }
        }
        #expect(!voice.isListening)
    }

    @Test func cancellationBeforeLoadingDiscardsResults() async throws {
        let voice = LocalVoice()
        let task = Task { @MainActor in
            try await voice.transcribe(.file(URL(filePath: "/missing"))) { _ in
                Issue.record("A canceled session emitted a preview")
            }
        }
        task.cancel()
        await #expect(throws: CancellationError.self) { _ = try await task.value }
        #expect(!voice.isListening)
    }

    @Test func fileReplayWaitsForConsumerWithoutDroppingBuffers() async throws {
        let path = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString + ".caf")
        defer { try? FileManager.default.removeItem(at: path) }
        let source = try #require(AVAudioFormat(standardFormatWithSampleRate: 48_000, channels: 1))
        let target = try #require(AVAudioFormat(
            commonFormat: .pcmFormatInt16, sampleRate: 16_000, channels: 1, interleaved: false
        ))
        let buffer = try #require(AVAudioPCMBuffer(pcmFormat: source, frameCapacity: 2048))
        buffer.frameLength = buffer.frameCapacity
        let samples = try #require(buffer.floatChannelData)
        samples[0].update(repeating: 0, count: Int(buffer.frameLength))
        let count = 20
        do {
            let writer = try AVAudioFile(forWriting: path, settings: source.settings)
            for _ in 0..<count { try writer.write(from: buffer) }
        }
        let file = try AVAudioFile(forReading: path)
        let converter = try #require(AVAudioConverter(from: file.processingFormat, to: target))
        var iterator = LocalVoice.fileStream(file, converter: converter).makeAsyncIterator()
        _ = try #require(try await iterator.next())
        let position = file.framePosition
        // Pause longer than the previous 16-buffer replay queue could hold.
        try await Task.sleep(for: .seconds(1))
        #expect(file.framePosition == position)
        var consumed = 1
        while try await iterator.next() != nil { consumed += 1 }
        #expect(consumed == count)
        #expect(file.framePosition == file.length)
    }

    @Test func microphoneConverterAcceptsMultipleHardwareBuffers() throws {
        let source = try #require(AVAudioFormat(standardFormatWithSampleRate: 48_000, channels: 2))
        let target = try #require(AVAudioFormat(
            commonFormat: .pcmFormatInt16, sampleRate: 16_000, channels: 1, interleaved: false
        ))
        let converter = try #require(AVAudioConverter(from: source, to: target))
        let input = try #require(AVAudioPCMBuffer(pcmFormat: source, frameCapacity: 2048))
        input.frameLength = input.frameCapacity
        let data = try #require(input.floatChannelData)
        for channel in 0..<2 {
            data[channel].update(repeating: 0, count: Int(input.frameLength))
        }
        for _ in 0..<3 { _ = try Microphone.convert(input, using: converter) }
    }
}
