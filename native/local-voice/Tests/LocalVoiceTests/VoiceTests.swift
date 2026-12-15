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
