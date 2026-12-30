# DesktopPerception

Dex for Mac uses this helper to read and interact with the active window.
The Electron host starts
`dex-perception` when a person starts a session and kills it on Stop. The
helper reads the frontmost window's accessibility tree, keeps one live screen
stream of the display, and performs actions the host has already approved.
Frames live in memory only: nothing is written to disk, and the helper never
talks to the network.

Build with `swift build --product dex-perception` (macOS 15 or later). Screen
Recording and Accessibility permission belong to the app that starts the
helper. `permissions` reports both, and `request_screen_access` and
`request_accessibility` show the system prompts. The host explains why
before it calls either.

## What it sends

The model receives changed regions only.

- **Accessibility first.** `snapshot` returns the focused window's elements
  with ids, roles, labels, values, frames and actions. An action names an
  element id and the helper presses it through the element's own action.
  It clicks the element's centre only when the element has no action.
- **Keyframes on a switch.** A full downscaled frame is sent when the stream
  starts, when the frontmost app changes, and on `keyframe`.
- **Deltas otherwise.** ScreenCaptureKit reports dirty rectangles for each
  frame. The helper confirms them against 32 px tile hashes, because the
  window server often marks the whole display dirty for a pass that changed
  nothing. Up to four separate regions are kept, so scattered changes do not
  merge into one screen-sized crop. With `focus` set to the window Dex is
  working in, change elsewhere is ignored. A caret blink is too small to
  send. A region that changes on almost every frame, such as a spinner, is
  muted until the next keyframe. A field that changes now and then is never
  muted. A window that does not change sends nothing.
- **Local grounding.** `ocr` runs on-device text recognition on a crop of the
  latest frame and returns text with screen boxes. Use it when the
  accessibility tree cannot name a target, as in canvases and some web
  content.

## Taking over and stopping

While the stream runs, the helper watches the person's own input. Each event
it posts carries a marker, so only real input counts. Moving the mouse,
clicking, scrolling or typing emits `user` with `pointer` or `keyboard`, and
the host pauses the agent. Pressing Escape twice within half a second emits
`escape_twice`, and the host stops. Closing stdin stops capture and exits.

Before input, the helper rechecks the process and window from the last
snapshot. Keyboard events must still target the same field. A click or
scroll needs the same window bounds and a hit inside that window. When
the target changes, the helper returns `target_changed` and Dex ends the
turn before taking another snapshot or retrying the instruction.

## Protocol

JSON lines. Requests on stdin carry an `id` and an `op`. Each reply echoes the
`id` with `ok` and either `result` or `error`. Events carry `event`: `ready`,
`frame`, `app`, `user` and `stopped`. Keys are snake_case.

| op | Does |
| --- | --- |
| `permissions` | Screen Recording and Accessibility status. |
| `start` `{fps}` | Start the stream; the reply has the display map. |
| `focus` `{screen}` | Watch only this global screen box; omit `screen` to watch the display. |
| `keyframe` | Send a full frame next. |
| `snapshot` | Read the frontmost app window, or the previous app when the host is in front. The first snapshot after a successful `set_value` also reports `value_verified` for the original field. |
| `ocr` `{screen, fast}` | Recognize text in a crop of the latest frame. |
| `act` `{kind, ...}` | `press`, `set_value`, `focus` (element); `click`, `scroll` (point); `type`, `key`, `activate`. |
| `stats` | Frames seen, keyframes, deltas and bytes sent. |
| `stop` | Stop the stream and the input watch. |

Screen boxes are global points with the origin at the top left of the main
display, the same space Electron uses.

The helper holds the field reference and a digest of the requested text until
the next snapshot or stop. It checks the full value before trimming it for
display. A missing field, unreadable value or different window fails the check.
The digest stays in memory on the Mac. A failed check never triggers a second write.

## Selected window for the Live pilot

`select_window` pins one visible `window_id` and its process. `window_keyframe`
and `window_ocr` each use a ScreenCaptureKit filter for that window, with child
windows excluded. `window_snapshot` reads Accessibility elements only after
matching a unique window for that owner, title and bounds. If the AX match is ambiguous,
the snapshot contains the verified window bounds and an empty element list so a
point can still be grounded in locally recognized text. The display stream and
general action RPCs are unavailable while a selected window is pinned.

`window_point` checks that the target is still visible in the selected window.
`window_scroll` can send one bounded vertical wheel event per selection. The
helper checks the selected app's focused window and the hit position immediately
before dispatch, then verifies movement on the same Accessibility scrollbar.
`monitor_input` runs the takeover and double Escape watcher without capture.
`stop` clears the selection and removes the watcher.

## Measuring

`perception-bench` floats a small window that it does not focus, watches only
that window, and reports frames sent while the window is still, the delay
from a change to its frame, and how long it takes to find the changed text
on-device:

```sh
swift build --product perception-bench
"$(swift build --show-bin-path)/perception-bench" --seconds 10 --changes 10 --fast-ocr
```

`swift test` covers coordinate mapping, the change gate, tile hashing and the
wire format.
