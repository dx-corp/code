# LocalVoice

A standalone macOS 26+ Swift package for English dictation. The host owns the
text field, the microphone permission prompt and the decision to use final
text. The recognizer uses Apple's on-device DictationTranscriber with the
installed US English model. Missing assets or permission fail closed. There is
no remote recognizer or automatic model download.

Use one LocalVoice per input surface. Keep preview text separate from typed
text. Replace the preview on each update and discard it on failure or
cancellation. Only the returned string is final. The package never executes
commands.

- Supply a fixed domain vocabulary to the initializer if needed.
- Start a single utterance with transcribe and the microphone input. Use the
  onStart callback to indicate capture. The host must already have audio
  input permission.
- On release, call finish to end capture and finalize. On Stop, call stop to
  discard the utterance. Setting isMuted to true also stops the current
  utterance. Unmuting does not restart it.

## Verification

Run in this directory with Xcode 26 or later.

```sh
swift test
swift build
"$(swift build --show-bin-path)/voice-check" --clips
```

The replay uses the local Samantha voice at four speeds and a shared vocabulary
of order terms. It checks five distinct commands per speed, requiring 18 of 20
matches on verb and target. It reports literal matches separately. Both scores
ignore case and punctuation. The intent score also accepts a different article
before the same target because the fixture has a single flagged order. A
different target, extra instruction or other word change fails. The check
includes silence, Stop and mute. The replay never opens the microphone. It prints only synthetic
transcripts and removes the generated audio on normal exit.

The separate live check requires an interactive terminal. Run
`swift run voice-check --microphone` only when the person speaking is ready.
On first use, press Return to request macOS permission or q to exit. Granting
permission does not start capture. If access was previously denied, enable
Terminal in System Settings > Privacy & Security > Microphone and reopen it.
Press Return for each of the five prompts, wait for the
listening message, then speak the displayed phrase. Enter q between prompts to
stop. Each capture ends after five seconds. Only the expected command name and
match status are reported. The live check saves neither audio nor transcripts.
