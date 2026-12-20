![A red and cream kite over a blue evening sky](docs/evening.jpg)

# Handkite

Handkite lets a local client read and interact with one iPhone over USB.
Start with a status check, inspect the screen, then decide whether to act.
The Mac keeps the device connection and the control lease. Clients can use
a local CLI or the Model Context Protocol (MCP).

## What goes where?

| Where | Install | What it does |
| --- | --- | --- |
| iPhone | **Handkite Runner** | Runs the [pinned WebDriverAgent build](tools/wda/SOURCE.md) under XCTest. |
| Apple Silicon Mac | `handkited` | Checks the selected phone, starts or attaches to WDA and owns the local socket. |
| Same Mac | `handkitectl` or `handkite-mcp` | Sends requests to the service. The MCP bridge defaults to observation only. |

**You need one runner on the iPhone.** This controller uses the WDA version.
Runner Fixture is a separate test app. Skip it. A native XCTest build can
have the same name and icon, but it speaks a different protocol.

## Get connected

1. Use a test iPhone you control. Trust the Mac over USB, enable Developer
   Mode and turn on **Settings → Developer → Enable UI Automation**.
2. [Build and verify the runner](tools/wda/README.md) with Xcode and your
   development team. Install the verified `HandkiteRunner-Runner.app`.
   Record its full bundle identifier, including `.xctrunner`.
3. [Build and install the Mac tools](RELEASE.md) with the pinned Rust
   toolchain. [Configure one phone](docs/service.md) and check the service
   layout. Keep the host configuration and device identifiers private.

Once the service is running, try a read-only status request. In this
example `phone` is the device key in your local configuration.

```sh
root="$HOME/Library/Application Support/Handkite"
printf '%s\n' '{"method":"status","device":"phone"}' |
  "$root/releases/current/handkitectl" --socket "$root/runtime/handkite.sock" request
```

A successful response reports the device key, revision, capture window
and device state. It leaves the screenshot and accessibility tree out of
the response. Keep foreground app information private.

## Connect an MCP client

Configure the client to start a local stdio process with the following
command. Expand the path yourself if the client does not run a shell.

```sh
"$HOME/Library/Application Support/Handkite/releases/current/handkite-mcp" \
  --service --capabilities observation
```

Call `handkite_status` with `{}`, then `handkite_observe` for screen content.
[The MCP guide](docs/mcp.md) covers capabilities, element selection,
permission alerts and how to handle an uncertain result. The
[Drive Handkite skill](skills/drive-handkite/SKILL.md) includes a compact
client loop.

**Never replay an uncertain action.** Check the phone and get a fresh
observation first. Keep PINs out of MCP. Optional local unlock is
[configured separately](RELEASE.md#pin-unlock).

## Development

- [Run local checks and interpret device measurements](VALIDATION.md)
- [Troubleshoot startup, ownership and shutdown](docs/service.md#troubleshooting)
- [Review the WDA source pin and upstream changes](tools/wda/SOURCE.md)
- [Check the text input matrix](tools/TEXT_MATRIX.md)

[Apple-account tooling](crates/handkite-anisette/README.md) is an optional,
unsupported workspace. The normal host build excludes it.

Handkite uses the [MIT license](LICENSE). See [third-party notices](THIRD_PARTY.md)
for WebDriverAgent and other dependencies.
