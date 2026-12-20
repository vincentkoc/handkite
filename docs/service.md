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
| `config/host.json` | One selected device and its installed WDA runner |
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
  "wda_runner_bundle_id": "com.example.HandkiteRunner.xctrunner"
}
```

Use the full installed **WDA** bundle ID including its team suffix if
present. The ID is different from both the Home Screen name and the
test plug-in ID. Omit `wda_runner_bundle_id` only for an externally
managed WDA. An explicit `null` is invalid.

For owned startup, check the protected layout from the selected release.
This check requires a configured runner ID.

```sh
root="$HOME/Library/Application Support/Handkite"
bin="$root/releases/current"
"$bin/handkited" --check-service-layout
```

Expect `service_layout=ready`. This checks paths and configuration.
It never starts XCTest, opens the phone or verifies an installed build.
An explicit `--check --config` diagnostic has different file checks.

## Choose who starts WDA

| Mode | Use it when | Behavior |
| --- | --- | --- |
| `handkited --owned-wda` | You installed the [verified runner](../tools/wda/README.md) | Starts the selected XCTest and a fresh WDA session. |
| `handkited` | Another trusted operator already runs WDA | Attaches to an existing ready session on the selected USB route. |

If launchd already owns the service, connect to it. For a foreground run
with exclusive ownership, start the daemon in one terminal.

```sh
"$HOME/Library/Application Support/Handkite/releases/current/handkited" --owned-wda
```

From another terminal, use the [status example](../README.md#get-connected)
or request an observation summary. Replace `phone` if you chose another key.

```sh
root="$HOME/Library/Application Support/Handkite"
"$root/releases/current/handkitectl" --socket "$root/runtime/handkite.sock" observe phone
```

`observe` prints a summary. The lower-level `request` command returns the
entire response, which can include sensitive accessibility text or images.

## Troubleshooting

| Symptom | Check |
| --- | --- |
| Layout check fails | Verify the effective account, ownership, private modes, ACLs, file links and configuration. Validation creates no missing directories. |
| Device mismatch | Confirm the selected USB ID and one matching USB route. Network pairing does not satisfy this host's USB selection. |
| `ProfileUnavailable` or `ProfileExpired` | Verify device coverage and expiry with the [runner verifier](../tools/wda/README.md). Rebuilding against the same profile cannot extend it. |
| Automation authorization wait | Check Developer Mode and **Settings → Developer → Enable UI Automation** on the phone. A timeout alone cannot identify the cause. |
| WDA reports ready but startup fails | Check the test-plan callback and live task. HTTP readiness alone cannot identify the process that answered. |
| Session or lock evidence changes | Stop the operation, inspect the phone and obtain a fresh observation. Never resend uncertain input. |

The daemon takes the process lock and binds its protected socket before
device startup. The separately built `handkite-runner-check --service`
diagnostic needs exclusive ownership. It starts and stops the selected
test once without an input request. Do not run it against an active service.

Shutdown in owned mode checks session and process identity. It attempts
bounded cleanup of the owned task and checks for process absence and
a closed WDA connection. If cleanup is uncertain, inspect the current
owner before restarting. Never stop an unrelated runner or remove a
socket or lock by guessing from its age.

## Diagnose a startup problem

The normal release contains the daemon, CLI and MCP bridge. The following
diagnostic binaries are separate development tools.

- `handkite-doctor --config PRIVATE_FILE` checks the selected USB device,
  WDA, its existing session and the native lock state. It reports
  readiness without creating a session.
- `handkite-device-agreement --service` uses the protected binding and
  installer lock for one device check. Run it only when the service and
  other operators have released the device. A pass covers that check alone.
- `handkite-probe idle-settings --config PRIVATE_FILE` reads the active
  session's settings. Avoid the separate touch and restore commands when
  diagnosing a connection. They can change the phone or its WDA session.

USB discovery uses the Mac's `/var/run/usbmuxd` socket. An alternate
`USBMUXD_SOCKET_ADDRESS` does not redirect this service.

## Remote clients

Keep WDA and the Unix socket local to the Mac. A remote MCP client can
use a restricted SSH command that fixes the local executable, device and
capabilities. Disable PTY and forwarding for that identity and ignore
caller-supplied commands. A shell that can choose the flags or open the
socket directly can also bypass the intended capability restriction.
See [MCP](mcp.md) for the read-only starting point.
