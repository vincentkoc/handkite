# Handkite Live

`handkitectl live` runs the [MCP bridge](docs/mcp.md) and orchestrator
in one Rust process by default. It uses the running Mac service and the phone already
selected in its protected configuration. Only the agent and optional
WDA feed run as children. For a read-only agent, start with

```sh
bin="$HOME/Library/Application Support/Handkite/releases/current"
"$bin/handkitectl" live --status-only --agent my-agent
```

Pass the agent executable and its arguments last. The default route needs no
Python interpreter. The old Python entry points forward to the installed Rust
CLI or the one selected by `--bin-dir`. Existing Python imports remain
available for compatibility and comparison tests.

**Handkite Runner is the default.** Each view contains the foreground app's
`accessibility_tree` and `tree_format`, with `backend: "native"`, empty
`targets` and `can_tap: false`. Agents can refresh, advance to the next task
or stop. The tree can contain private app data. The default service never grants input
or starts a WDA feed. It rejects `--allow-taps` and `--local-first`.
Add `--share-screen` to opt into [native video](#connect-a-streaming-provider).

Update Runner before using Live. Each native text view reads one accessibility
snapshot without taking screenshots. It cannot confirm visual stability.
Older Runner builds may reject the request and close the connection.

[Attended Live](#attended-live) and [explicit WDA sessions](docs/service.md#use-wda-explicitly)
support target steps and local paths. WDA requires an unlocked USB test phone. Live never switches backends after a refusal.

For a foreground check, pass `--status-only` before `--agent`. Runner
returns `foreground` and the selected app ID (null when backgrounded).
No screen or tree is captured, including on refresh and task transitions.
This mode requires Runner. It never identifies an unrelated foreground app.
In a normal Runner session send
`{"type":"status","view_id":"<current view>","revision":7}` for a single
capture-free check. Use the actual revision. Each check spends one step
and replaces the previous view. Foreground state cannot establish unlock.

## Attended Live

For a supervised iPhone test, install a matching standalone Runner and its
`hkr` host. Use a private selection file with the paired device and Runner
root. Keep the starting app in front for a scoped session. Use the absolute paths
to the trusted executable and file. This starts a separate native XCTest
session and needs exclusive access to the device.

```sh
"$bin/handkitectl" live --attended /path/to/hkr /path/to/private/device.json org.example.Sample \
  --allow-input --usb --share-screen --agent my-agent
```

Omit `--usb` for paired Wi-Fi. The private selection file controls app access.

- With `"allow_apps":true`, start in any installed app, including Safari
  (`com.apple.mobilesafari`). Use `launch` with another installed bundle ID
  on the same connection. No `--also` list is needed. Runner checks installation
  before switching and verifies the foreground app afterward.
- With `"allow_browser":true`, open Safari first. Only Safari is available.
- With neither flag, start in a development app. Add `--also org.example.Second`
  before `--agent` to permit another development app.

The flags are mutually exclusive. The host releases XCTest after 45 seconds
without a successful device call. Reconnect to start a fresh session.

Use test data. The agent receives the app tree and its field values.
`--share-screen` adds adaptive JPEG frames. Runner checks original
screenshots for taps and swipes even when agent video is off.

An attended view has `backend: "attended"` and an array of accessibility
nodes. For each input include the current `view_id` and `revision`. With
video on, include the latest matching `frame_id` while the app is in front.
A target is a current `target_id` or an exact unique `label`.

| Command type | Additional fields |
| --- | --- |
| `tap` | Target |
| `text` | Previously tapped editor target and `text` |
| `key` | Same editor and `key` of `backspace`, `enter`, `tab` or `escape` |
| `swipe` | Scroll target and `direction` of `up`, `down`, `left` or `right` |
| `home` | None. Video pauses and the view reports `foreground: false`. |
| `launch` | Approved app `bundle`. From Home omit `frame_id`. |

Tap the editor first and wait for the software keyboard. Send a whole
string in one `text` command using the new target for the same editor. Secure fields
block input. For a recognized notification prompt, let the owner decide
on the phone and refresh. The agent cannot answer it. Each input consumes
one five-second view. A preview never extends it. The host stops on stale
input, missing readback or an unchanged tree and app state. Check the
expected result in the returned view before continuing. A change alone
cannot prove what caused it.

## Try it without a phone

From the repository root, use Python 3.11+, Node 22+ and the pinned Rust toolchain.

```sh
cargo build --locked -p handkite-host --bin handkitectl --bin handkite-mcp --bin handkite-feed
python3 -B -m unittest discover -s tools -p 'test_*live*.py' -v
node --test tools/handkite_media.test.mjs
cargo test --locked -p handkite-host --bin handkite-feed
cargo test --locked -p handkite-host --lib mcp::step
```

[The bridge test](tools/test_live_bridge.py) runs the compiled MCP executable
against a synthetic counter. It supplies simulated media and a simulated
provider command. Check the test count for skips. It needs Node
on PATH and the debug MCP executable under `target/debug`. It checks one tap,
an incremental read, the new value and lease release. It measures neither
model response time nor physical phone performance.

## Use one MCP call for a WDA tap

After acquiring control, call `handkite_observe` with `targets:true` and
`tree_format:"elements"`. Pass the actual `expected_revision` and `target_id`
to `handkite_step`, or send that tool request through
`handkitectl client`. The tool has the same arguments and interaction capability as
`handkite_tap_element`.

- If the tap already has a final result, the bridge returns it directly.
- If delivery was acknowledged with a pending effect, the bridge immediately
  requests a target observation using the prior baseline when available.
  It correlates the effect by token and target ID. The next inventory or delta
  can share the response with the receipt. This saves an agent round trip.
- Inspect the receipt, effect, next revision and `target_actionable` separately.
  A changed region does not prove your task succeeded. Check the expected state.
  A lost readback can leave an accepted receipt without a usable revision.
  Stop on uncertain delivery or effect. Never replay a tap to obtain proof.

## Run a local WDA path

Only run an agent you trust. It is a local program with the permissions of
your account. Even with video off, it sees the task, app ID, native labels,
target IDs and rectangles. Labels can contain personal information. Use
synthetic data and stay with the phone. A new observation can invalidate
another client's revision, so keep one executor.

The built-in path resolver looks up each exact label locally
and requires one matching final target in the same app. Start with a read-only
check. Substitute the app ID and visible target label of your test fixture.

```sh
printf '%s\n' '{"app":"example.app","path":[],"expect":"Add"}' |
  target/debug/handkitectl live --task-stdin \
    --local-first
```

For a supervised interaction, add `--allow-taps` before `--local-first` and give
a path such as `["Details","Options"]` plus a final `expect` label. Every
step uses the newly returned inventory. A missing or ambiguous label ends
the task. There is no coordinate fallback. The example requires no video,
model or account. It checks target visibility only.

The Rust host resolves each step with `--local-first`. A match returns
`path_matched`.
Optionally append `--agent <program>` as a fallback. Only a missing or
ambiguous label starts the agent and optional feed. The agent gets the current
view and a JSON goal containing the remaining path. It has the usual session
permissions. A changed app, uncertain input or exhausted path budget stops
local execution without delegation.

The host defaults to 12 steps and 120 seconds. Set `--limit` (1-100)
and `--seconds` (1-900) before `--agent`. A refresh counts toward the limit.
Ctrl-C stops the run. A dispatched request may still settle during cleanup.
The final `agent_stopped` summary records an explicit stop. In a mixed batch,
`path_matched` describes the last local check. Verify task success separately.
On interruption, inspect the phone before taking another action.

## Keep a session warm

Use `--tasks-stdin` for up to 100 nonempty task lines, each at most 4095
characters. The host reads the batch through EOF before starting. All tasks
share the same phone, MCP session, permissions, time and step limits. Each
transition spends one refresh for a new target inventory. The agent and USB
feed start on first use and stay open until the batch ends. Group only tasks
that may share context. Use separate runs for isolation.

```sh
printf '%s\n' 'Check the list' 'Check the details' |
  target/debug/handkitectl live --tasks-stdin \
    --agent my-agent
```

When `hello.more` is true, send `{"type":"next","view_id":"<current view>"}`
to request the next task. Wait for another `hello` and `view`. With
`--local-first`, the host may finish the remaining tasks locally and close
the pipe. `stop` always ends the entire session, including any queued tasks.

## Connect another agent

Pass its executable and arguments after `--agent`. The host starts it directly.
Each pipe carries one UTF-8 JSON object per line. Reserve the agent's stdout
for commands and flush each line. Handkite discards child stderr. The provider
is responsible for its own data handling.

| Host event | Meaning |
| --- | --- |
| `hello` | Version 1, Boolean `video`, optional `goal` from a task line and `more` when another task is queued. |
| `view` | Current `view_id`, `revision`, `app`, `targets`, `can_tap`, `remaining`, last `effect` and MCP `elapsed_ms`. Each row has `target_id`, `kind`, `label`, `rect` in logical points and `text_only`. |
| `frame` | Base64 `jpeg`, `frame_id` and the current view revision. A null revision marks a busy interval. Video is advisory. |

Send one of these commands using identifiers from the current view.

```json
{"type":"refresh","view_id":"<view>","revision":7}
{"type":"tap","view_id":"<view>","revision":7,"target_id":"<target>"}
{"type":"stop"}
```

In video mode the tap must also include the most recent matching `frame_id`.
Commands are limited to 8192 bytes including the newline. Wait for a fresh
view after a tap or refresh. Missing, stale and duplicate identifiers, lost
connections, an unresolved tap or unsupported input end the run. Live never
sends a second input to recover. For WDA, use ordinary MCP for typing, swipes,
Home, app launch and permission prompts.

If your agent accepts an updated `view` while thinking, add `--prefetch`
with `--share-screen`. After the first frame, a changed JPEG can trigger one
early refresh per native task or between WDA taps. This costs one step and
reserves at least one for the agent. The new view replaces the old one. Discard any
unfinished decision and wait for a matching frame. A proposal already in
flight for the superseded view is dropped. No input is carried forward.

## Connect a streaming provider

`--share-screen` sends pixels to your agent. **Overlays and notifications
can appear.** A remote provider may transmit or retain that data. Leave
screen sharing off around sensitive content.

For native Runner, update both the phone bundle and the Mac service. Run
a trusted agent that accepts JPEG frames with varying dimensions.

```sh
"$bin/handkitectl" live --share-screen --prefetch --agent my-agent
```

Runner checks the selected app around each screenshot. Live requests one
frame at a time and waits for the agent pipe before requesting another.
The initial long edge is at most 720 pixels. Slow or large frames reduce
JPEG quality and size, down to a 480-pixel limit. Sustained fast changes
can raise the limit to 960. Live targets up to eight captures per second
and roughly 500 KB/s of base64 data. These are pacing targets, not measured
throughput. Identical frames slow polling to twice per second and reach
the agent only as a heartbeat about once per second. A quality change
alone cannot trigger prefetch.

Preview frames carry the current view revision and never authorize taps.
A status view pauses video until refresh. `--status-only` cannot be combined
with video. App loss, refusal or an incompatible Runner ends the stream.
There is no separate feed process or listener for native video.

Explicit WDA sessions share the entire display. The optional `handkite-feed` binary
uses the fixed WDA MJPEG service on the configured USB phone. Build it from
source alongside `handkitectl` or pass `--bin-dir DIR` to select the trusted
feed directory. No port forwarding or HTTP listener is required.

Each changed JPEG wakes the sender. If the pipe stalls, only the newest
waiting frame is kept. An unchanged stream sends a heartbeat about once
per second. WDA supplies no capture timestamp here. Host receipt time cannot establish the age of pixels
on the device. An image never supplies a target revision.

[The media adapter](tools/handkite_media.mjs) takes an authorized media
factory. The [offline bridge test](tools/test_live_bridge.py) shows the
required methods, frame timestamps and command events. Your provider owns
session setup and authorization. Handkite does not read account credentials.

For native video, use `await runMedia({ createMedia })` without a viewport
and pass the goal with `--task-stdin`. For WDA, supply the verified
full-screen viewport width and height in logical points.

```js
import { runMedia } from "./tools/handkite_media.mjs";
import { createMedia, viewport } from "./my-authorized-provider.mjs";

await runMedia({ viewport, createMedia });
```

For a supervised test, supply a task on stdin and use the runtime your
provider requires.

```sh
target/debug/handkitectl live --task-stdin \
  --share-screen --allow-taps --agent node my-agent.mjs
```

The factory receives `{source}`, an async
JPEG supplier. It must retain the exact picture objects in timestamped sent
frames. The adapter accepts absolute moves and single left clicks or taps
on one unique target. It discards superseded frames and stops on ambiguous
hits, unsupported gestures or blocked safety checks. Never use a cropped,
rotated or letterboxed display. Check the viewport before every run.

With `--tasks-stdin`, a `computer.finish` may advance to the next
goal if the media session stays open. The adapter waits for a new view
and matching frame before sending that goal. Stop and hangup end the batch.
The offline test uses a simulated provider. Check whether your provider
supports multiple goals in a single session.

## Measure a change

Compare the same task and device with separate tap and observe calls,
then with `handkite_step`, then with video enabled. Track agent turns,
first visual change, confirmed app or fixture state, refusals, unresolved
effects and repeated inputs separately. Record cold startup separately from
warm median and p95. Use a fixture whose independent counter catches extra
taps. A smooth preview alone cannot establish an improvement.
