# Run the Mac service

Use this guide with the [build and installation instructions](../RELEASE.md).
The Mac owns the USB connection. Keep one service and one device operator
per phone. No phone is required to build or check the service layout.

## Staged Mac service layout

The daemon resolves the home directory of the effective macOS account.
A different `HOME` or working directory cannot redirect it. Paths below
are relative to `Library/Application Support/Handkite` in that home.

| Path | Purpose |
| --- | --- |
| `config/host.json` | One selected device, backend and target |
| `releases/` and `releases/current` | Versioned host binaries and the selected release |
| `runtime/handkite.sock` | Local service socket |
| `runtime/handkite.lock` | Exclusive process lock |
| `state/` | Persistent local state |
| `launchd/com.handkite.host.plist` | Staged LaunchAgent descriptor |

The home, Library, Application Support, Handkite and state directories
must belong to the account and deny group and other writes. Use mode
`0700` for config, releases, runtime and launchd. Use a regular,
single-link, owner-only `0600` file for the configuration. Keep its
contents private. Start with the following shape and substitute your
device and runner identifiers.

```json
{
  "device_key": "phone",
  "usb_id": "<selected USB device ID>",
  "backend": "native",
  "runner_bundle_id": "org.example.Kite.Tests.xctrunner",
  "target_bundle_id": "org.example.Sample"
}
```

Use the full native wrapper ID ending in `.Tests.xctrunner`. The
`target_bundle_id` identifies an installed, authorized third-party app.
Never point it at an Apple system app, Runner Fixture or the test plug-in.
Omitting `backend` selects `native`. A missing native pair stops startup
before device access, even if an old WDA ID is present.

## Start Handkite Runner

Check the layout without starting XCTest or contacting the phone.

```sh
root="$HOME/Library/Application Support/Handkite"
bin="$root/releases/current"
"$bin/handkited" --check-service-layout
```

Expect `service_layout=ready`. This checks the configuration and local
paths. The phone still needs the matching development-signed Runner and
the target app. Use a build that supports HKR1 `status`.

Open the target on the phone. For a foreground session with exclusive
ownership, run `"$bin/handkited"` in one terminal. The managed launchd
descriptor uses `--service` and reads the same config. Use an existing
service if it already owns the phone.

The daemon starts only `RunnerTests/testServe`, authenticates a fresh
per-run session over USB and verifies app identity and platform. Its
readiness check takes no screenshot. No passcode, listening URL or key
goes in the config. In another terminal, run the following commands.

```sh
bin="$HOME/Library/Application Support/Handkite/releases/current"
"$bin/handkitectl" --service status
"$bin/handkitectl" --service observe
```

Expect `backend=native read_only=true`. A physical Runner reports
`lock=uncertain`. A foreground app does not prove an unlocked phone.
Observation requires that app in front and matching screenshots and
context. There is no native alert, navigation, target or input command.
The low-level `--socket PATH request` command accepts only reads and
returns the entire response, which can include private text and images.
Use `--wda-socket PATH request` only with a WDA service. An older WDA
client cannot request a screen capture from the native service.

The iOS listener has a 60-second idle limit and a 15-minute session
limit. When the session ends the foreground daemon stops. A managed
service follows its launchd restart policy. Check ownership before
starting a fresh session. A lost session never initiates a WDA connection.

## Use WDA explicitly

For legacy input workflows, stop the current owner and verify cleanup.
Install the [verified WDA build](../tools/wda/README.md) and select it
in the protected config. The native and WDA builds share an iOS display
name. Keep their identifiers distinct.

```json
{
  "device_key": "phone",
  "usb_id": "<selected USB device ID>",
  "backend": "wda",
  "wda_runner_bundle_id": "org.example.Legacy.xctrunner"
}
```

Use the exact WDA wrapper ID, including its team suffix if present.
`handkited` or `handkited --owned-wda` starts the specified XCTest and
a fresh WDA session. Only `handkited --borrowed-wda` attaches to an
externally managed WDA session. It requires `"backend":"wda"` and can
omit the WDA runner ID. Borrowed mode cannot be staged for launchd.

To return to native, stop WDA and check that its owner has released
the phone. Restore the native config and matching Runner, then restart
the service and verify `backend=native`. Restart MCP clients after
changing the backend. An older launchd descriptor containing
`--owned-wda` must be replaced through the service installation workflow
before it can launch a native session.

## Troubleshooting

| Symptom | Check |
| --- | --- |
| Layout check fails | Verify the effective account, ownership, private modes, ACLs, file links and configuration. Validation creates no missing directories. |
| Device mismatch | Confirm the selected USB ID and one matching USB route. Network pairing does not satisfy this host's USB selection. |
| `ProfileUnavailable` or `ProfileExpired` | Verify the selected runner’s signing profile, device coverage and expiry. Rebuilding against the same profile cannot extend it. |
| Automation authorization wait | Check Developer Mode and **Settings → Developer → Enable UI Automation** on the phone. A timeout alone cannot identify the cause. |
| `NativeAppNotForeground` | Bring the configured app to the front and ask for a fresh observation. |
| `EndpointUnproven` or `BootstrapFailed` | Check the installed test plug-in, the build's status support and the authorized app ID. |
| WDA reports ready but startup fails | Check the test-plan callback and live task. HTTP readiness alone cannot identify the process that answered. |
| Session or lock evidence changes | Stop the operation, inspect the phone and obtain a fresh observation. Never resend uncertain input. |

The daemon takes the process lock and binds its protected socket before
device startup. The separately built `handkite-runner-check --service`
diagnostic needs exclusive ownership. It starts and stops the selected
test once without an input request. Do not run it against an active service.

Shutdown in owned mode checks session and process identity. It attempts
bounded cleanup of the owned task and checks for process absence and
a closed connection on the port used for that launch. If cleanup is uncertain, inspect the current
owner before restarting. Never stop an unrelated runner or remove a
socket or lock by guessing from its age.

## Diagnose a startup problem

The normal release contains the daemon, CLI and MCP bridge. The following
diagnostic binaries are separate development tools.

- `handkite-doctor --config PRIVATE_FILE` and `handkited --check --config PRIVATE_FILE`
  check an existing native service against the protected config without
  returning app identifiers. With `backend` set to `wda` they inspect the
  WDA endpoint, session and native lock state instead.
- `handkite-device-agreement --service` uses the protected binding and
  installer lock for one device check. Run it only when the service and
  other operators have released the device. A pass covers that check alone.
- WDA-only probes require `"backend":"wda"` in their config. For example,
  `handkite-probe idle-settings --config PRIVATE_FILE` reads the active
  session's settings. Avoid the separate touch and restore commands when
  diagnosing a connection. They can change the phone or its WDA session.

USB discovery uses the Mac's `/var/run/usbmuxd` socket. An alternate
`USBMUXD_SOCKET_ADDRESS` does not redirect this service.

## Remote clients

Keep the runner connection and the Unix socket local to the Mac. A remote MCP client can
use a restricted SSH command that fixes the local executable, device and
capabilities. Disable PTY and forwarding for that identity and ignore
caller-supplied commands. A shell that can choose the flags or open the
socket directly can also bypass the intended capability restriction.
See [MCP](mcp.md) for the read-only starting point.
