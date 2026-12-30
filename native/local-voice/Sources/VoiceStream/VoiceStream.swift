import AVFoundation
import Darwin
import Dispatch
import Foundation
import LocalVoice

@main @MainActor
struct VoiceStream {
    private struct Event: Encodable {
        let type: String
        let text: String?
    }

    private static func emit(_ type: String, _ text: String? = nil) {
        do {
            var line = try JSONEncoder().encode(Event(type: type, text: text))
            line.append(0x0A)
            try FileHandle.standardOutput.write(contentsOf: line)
        } catch {
            exit(1)
        }
    }

    // The host owns the lifetime of the session. Node can use a socket pair
    // for child stdin. A disconnected host must never trigger a permission prompt.
    private static func hostConnected() -> Bool {
        var info = stat()
        guard fstat(STDIN_FILENO, &info) == 0 else { return false }
        let kind = info.st_mode & S_IFMT
        guard kind == S_IFIFO || kind == S_IFSOCK else { return false }
        var input = pollfd(fd: STDIN_FILENO, events: Int16(POLLIN), revents: 0)
        return poll(&input, 1, 0) == 0
    }

    static func main() async {
        guard hostConnected() else { return }
        let voice = LocalVoice()
        let args = Array(CommandLine.arguments.dropFirst())
        signal(SIGTERM, SIG_IGN)
        let term = DispatchSource.makeSignalSource(signal: SIGTERM, queue: .main)
        let stop = args == ["--pcm-48k-mono"] ? nil
            : DispatchSource.makeReadSource(fileDescriptor: STDIN_FILENO, queue: .main)
        let cancel: @MainActor @Sendable () -> Void = {
            voice.stop()
            exit(0)
        }
        term.setEventHandler { MainActor.assumeIsolated { cancel() } }
        stop?.setEventHandler { MainActor.assumeIsolated { cancel() } }
        term.resume()
        stop?.resume()
        defer {
            term.cancel()
            stop?.cancel()
        }

        do {
            let input: LocalVoice.Input
            if args == ["--listen"] {
                try await confirmMicrophoneAccess(
                    status: AVCaptureDevice.authorizationStatus(for: .audio),
                    confirm: { hostConnected() },
                    request: { await AVCaptureDevice.requestAccess(for: .audio) }
                )
                guard hostConnected() else { return }
                input = .microphone { emit("listening") }
            } else if args.count == 2, args[0] == "--replay", args[1].hasPrefix("/") {
                input = .file(URL(filePath: args[1]))
                emit("listening")
            } else if args == ["--pcm-48k-mono"] {
                input = .pcm48kMono(pcmPackets(FileHandle.standardInput)) { emit("listening") }
            } else {
                emit("error", "Expected --listen or --replay /absolute/path.aiff")
                exit(1)
            }
            try await voice.stream(input, partial: { emit("partial", $0) }, final: { emit("final", $0) })
        } catch is CancellationError {
            return
        } catch LocalVoice.Failure.permissionDenied {
            emit("error", "Allow microphone access in System Settings > Privacy & Security > Microphone.")
            exit(1)
        } catch LocalVoice.Failure.missingModel {
            emit("error", "Install the US English dictation model in System Settings > Keyboard > Dictation.")
            exit(1)
        } catch {
            emit("error", "On-device dictation stopped. Check the audio source and try again.")
            exit(1)
        }
    }

    private static func pcmPackets(_ input: FileHandle) -> AsyncThrowingStream<Data, Error> {
        let packetSize = 2048 * MemoryLayout<Float>.size
        return AsyncThrowingStream(bufferingPolicy: .bufferingOldest(16)) { continuation in
            continuation.onTermination = { _ in input.readabilityHandler = nil }
            // FileHandle serializes reads. Accumulate a full packet even when
            // a socket or pipe splits a write across multiple reads.
            input.readabilityHandler = { handle in
                var packet = Data()
                do {
                    while packet.count < packetSize {
                        guard let bytes = try handle.read(upToCount: packetSize - packet.count), !bytes.isEmpty
                        else {
                            continuation.finish(throwing: CancellationError())
                            return
                        }
                        packet.append(bytes)
                    }
                    if case .dropped = continuation.yield(packet) {
                        continuation.finish(throwing: LocalVoice.Failure.unsupportedAudio)
                    }
                } catch {
                    continuation.finish(throwing: error)
                }
            }
        }
    }
}
