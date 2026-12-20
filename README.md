![A red and cream kite over a blue evening sky](docs/evening.jpg)

# Handkite

Handkite connects a Mac to one iPhone over USB. **Handkite Runner is the
default.** Check whether your app is in front, read its accessibility
tree and inspect a screenshot from the CLI or an MCP client.

The default native service is read-only. Its XCTest driver cannot verify that
a physical phone is unlocked, so it grants no control lease or input
targets. For supervised input use [Attended Live](LIVE.md#attended-live)
with the separate paired Runner host. Handkite never falls back to another backend after a refusal.

## What goes where?

| Where | Install | What it does |
| --- | --- | --- |
| iPhone | **Handkite Runner** | Runs the native XCTest test plug-in for one selected app. |
| Apple Silicon Mac | `handkited` | Pins the USB device, starts XCTest and owns the authenticated session. |
| Same Mac | `handkitectl` or `handkite-mcp` | Reads status or the selected app's screen through a private socket. |

**Install one runner.** Runner Fixture is a counter used in tests. Your
own app can already be on the phone. The native iOS project is maintained
privately. This checkout builds the Mac client and service. You need
access to a matching development-signed native build to use them together.

## Get connected

1. Use a test iPhone you control. Trust the Mac over USB, enable Developer
   Mode and turn on **Settings → Developer → Enable UI Automation**.
2. Install the standalone native Runner for your team and phone. Verify
   the wrapper ID ending in `.Tests.xctrunner` and the embedded
   `HandkiteRunner.xctest`. The name and icon alone cannot identify it.
3. [Build the Mac tools](RELEASE.md) and [configure one target app](docs/service.md).
   Use the app's bundle ID. Keep device IDs and signing data private.
4. Open that app on the phone and start `handkited`. If launchd already
   runs the current service, use it.

```sh
bin="$HOME/Library/Application Support/Handkite/releases/current"
"$bin/handkitectl" --service status
"$bin/handkitectl" --service observe
```

Look for `backend=native read_only=true`. Status checks foreground state
without capturing the screen. Observe requests a tree and a full-size JPEG
and prints only a summary. Update the phone Runner before the Mac service.
Treat the foreground app name as private.

## Connect an MCP client

Run the following stdio command. Expand the executable path yourself if
your client does not run a shell.

```sh
"$HOME/Library/Application Support/Handkite/releases/current/handkite-mcp" --service
```

Start with `handkite_status` and `{}`. To read text without returning an
image, call `handkite_observe` with `{"tree_format":"outline","image":"omit"}`.
See [MCP options](docs/mcp.md) and the [agent guide](skills/drive-handkite/SKILL.md).

For a persistent JSON client, run `"$bin/handkitectl" client`. For a local
agent, run `"$bin/handkitectl" live --agent PROGRAM`. Both use the Rust
bridge in-process. Neither command requires Python.

[Handkite Live](LIVE.md) keeps an agent connected across a bounded batch
of tasks. Runner supplies read-only app views and optional adaptive JPEG
video with `--share-screen`. Explicit WDA sessions also support target
steps, exact-label paths and USB video.

## Existing WDA installations

The [WDA compatibility setup](docs/service.md#use-wda-explicitly) remains
available for workflows that need input. It requires an explicit backend
choice and the matching WDA build. An old `wda_runner_bundle_id` by itself
does not select WDA. Never replay uncertain input. Keep PINs out of MCP.

## Development

- [Run local checks and interpret device measurements](VALIDATION.md)
- [Troubleshoot startup, ownership and shutdown](docs/service.md#troubleshooting)
- [Review the WDA source pin and upstream changes](tools/wda/SOURCE.md)
- [Check the text input matrix](tools/TEXT_MATRIX.md)

[Apple-account tooling](crates/handkite-anisette/README.md) is an optional,
unsupported workspace. The normal host build excludes it.

Handkite uses the [MIT license](LICENSE). See [third-party notices](THIRD_PARTY.md)
for WebDriverAgent and other dependencies.
