# Building and releasing Handkite

This guide covers building the Mac host yourself, signing your own iOS runner
and host binaries, and installing, upgrading or rolling back a release on your
own Mac, and setting up optional PIN unlock. Each step runs on the Mac that owns
the USB connection, with a phone and signing identity you control.

The release contains exactly three host executables: `handkited` (the device
service), `handkitectl` (local CLI) and `handkite-mcp` (MCP bridge). Every other
binary in the workspace is a separately built operator or diagnostic tool and is
not part of the release inventory.

## Requirements

- An Apple Silicon Mac with Apple's command-line tools selected.
- The Rust toolchain pinned in `rust-toolchain.toml`.
- Your own Apple development team and code-signing certificate.
- A test iPhone with Developer Mode enabled, trusted by the Mac over USB.

## Build the host

Build from a clean, committed checkout with frozen dependencies. Fetch
dependencies once in a separate, reviewed step; the release build itself runs
offline.

Run `python3 tools/check_source_text.py` for the English source/prose check.
Unicode and IME fixtures remain in their original scripts; the Notes benchmark
exception covers expected text values only, not keys or metadata.

Set `build_dir` to a fresh absolute, account-owned mode-0700 directory.
Build the three payloads and eight local operators together. Stop on any error.

```sh
(
  set -eu
  : "${build_dir:?set the private target directory}"
  cargo fetch --locked --target aarch64-apple-darwin
  SDKROOT="$(xcrun --sdk macosx --show-sdk-path)"
  export SDKROOT MACOSX_DEPLOYMENT_TARGET=11.0
  cargo build --frozen --release --target aarch64-apple-darwin \
    --target-dir "$build_dir" --package handkite-host \
    --bin handkited --bin handkitectl --bin handkite-mcp \
    --bin handkite-release-package --bin handkite-release-verify \
    --bin handkite-release-publish --bin handkite-device-agreement \
    --bin handkite-select-initial --bin handkite-select-update \
    --bin handkite-service-stage --bin handkite-service-register
)
```

Below, `bin` means `$build_dir/aarch64-apple-darwin/release`. Use absolute
paths. Each commented POSIX shell line is a separate template. Review and enable
only the intended operation, then check its result before proceeding.

## Sign your own runner

Use one **Handkite Runner** app. The native iOS source is private and
the Mac release contains no signed phone app. Build the standalone
`HandkiteRunner` scheme from that project on a development Mac. Install
the signed `HandkiteRunner-Runner.app` for your team and device. Verify
the embedded `HandkiteRunner.xctest`, the wrapper ID ending in
`.Tests.xctrunner` and HKR1 status support. Runner Fixture is unnecessary.

[Configure the service](docs/service.md) with `runner_bundle_id` and
`target_bundle_id`. The target must already be installed. The Mac starts
the test and authenticates a fresh session. The native iPhone path reads
one app and has no input capability.

### Optional WDA compatibility

[Build the WDA runner](tools/wda/README.md) only for an explicit legacy
session. Check the [source pin](tools/wda/SOURCE.md), set `backend` to
`wda` and supply its own exact `wda_runner_bundle_id`.

Run `tools/wda/verify.py` before installation. It checks the pinned identity,
device coverage, entitlements and the expiration of both the provisioning
profile and signing certificate. Expired assets are refused. Its
`--min-validity-hours` option also rejects assets that will expire inside the
selected window; the result reports hours remaining without account identifiers.
Rebuilding with the same profile does not renew it. A replacement needs its own
verification before installation. A running service alone does not prove that
the next runner start will still have valid signing assets.

### Both backends

Before XCTest starts, the host reads the installed profiles that cover the
runner. Missing, unreadable or incomplete inventory fails with
`ProfileUnavailable`; expired evidence fails with `ProfileExpired`. The host
does not continue after either error. An owner authorization prompt is a
separate startup gate and does not authorize a PIN retry or a Settings change.

## Private installer inputs

Keep each input in a separate, nonempty regular file owned by the effective
user, mode 0600, one link, empty ACL, under a private directory. Open afresh
at offset zero for each invocation. Never pipe, alias, log or commit these
inputs. Use lowercase hex for all hashes and a single LF for each header
separator. Keep approved pins independently of the files being checked.

## Package and sign the host

In a separate private `source` directory, place single-link copies of only
the three arm64 executables from `bin` (Cargo outputs can be hard links).
Use account-owned, ACL-free files with mode 0500, 0700 or 0755. Choose a
new, absent `package_root` under a different private mode-0700 parent.
Your account must own **both** the `source` directory and the parent of
`package_root`. Both directories must have empty ACLs, even if an entry
only denies access.

Check each path back to the filesystem root with `ls -lde`, including any
volume mount point. Ancestors must belong to your account or root. The
packager refuses symlinks, special mode bits, group or other write access,
and any ACL grant on an ancestor. Choose a location that already meets
these conditions. A private subdirectory cannot fix an unsafe parent.

`package_input` starts with the independently chosen leaf certificate SHA1
(40 hex digits) and LF, followed by this JSON shape (16 KiB maximum).
Fill in this template before signing. The packager reads literal JSON and
does not expand `$` placeholders. Use lowercase hex for both 40-digit Git
IDs and all three 64-digit SHA-256 digests.

- Set `$SOURCE_SHA` from `git rev-parse HEAD` in the clean checkout.
- Set the Rust toolchain and `$COMPILER_COMMIT` from the `release` and
  `commit-hash` lines of `rustc -Vv`.
- Replace the sample SDK version and build with the output of
  `xcrun --sdk macosx --show-sdk-version` and
  `xcrun --sdk macosx --show-sdk-build-version`.
- For each **unsigned copy**, replace its sample size with the byte count
  from `stat -f %z` and its digest with the hex field from `shasum -a 256`.

```json
{
  "source_sha": "$SOURCE_SHA",
  "target": "aarch64-apple-darwin",
  "rust": {"toolchain":"1.95.0","compiler_commit":"$COMPILER_COMMIT"},
  "sdk": {"version":"26.0","build":"25A1"},
  "candidates": [
    {"name":"handkited","size":101,"sha256":"$HANDKITED_SHA256"},
    {"name":"handkitectl","size":102,"sha256":"$HANDKITECTL_SHA256"},
    {"name":"handkite-mcp","size":103,"sha256":"$HANDKITE_MCP_SHA256"}
  ]
}
```

Use exactly these fields, one entry per binary, each 1 byte to 1 GiB.
Rust takes three numeric components and the SDK two or three (1-3 digits
each, no leading zeros). The SDK build takes 1-32 ASCII alphanumerics.

```sh
# "$bin/handkite-release-package" --source "$source" --output "$package_root" < "$package_input"
```

The operator signs copies and verifies them. `release_package=inventory`
means the signed files are in `$package_root/artifacts` and their canonical
inventory is `$package_root/manifest.json`. Independently review provenance,
signer and signed bytes before approving the manifest digest. Preserve any
partial output on failure.

An Apple Development signature is not Developer ID distribution or
notarization. If signing fails with `errSecInternalComponent`, check keychain
access in the same login session that runs the signer; an SSH session can see a
different keychain state from the desktop session.

## Release verification diagnostic

Create one private release envelope per approved release. For `destination`,
concatenate these bytes in order, with no labels, spaces between parts or
trailing newline.

1. Approved SHA-256 of the exact manifest (64 hex digits), then LF.
2. Independently pinned signer certificate SHA1 (40 hex digits), then LF.
3. Exact canonical `manifest.json` bytes (at most 16 KiB). Do not reserialize.

```sh
# "$bin/handkite-release-verify" --stage "$package_root/artifacts" < "$destination"
```

| Standard output | Exit | Meaning |
| --- | --- | --- |
| `release_verify=pass` | 0 | The stage matches the manifest and signer. |
| `release_verify=reject` | 1 | The stage or inputs were rejected. |
| `release_verify=invalid` | 2 | Arguments or the input envelope were invalid. |

No paths, pins or manifest contents are printed.

## Release publication command

After verification passes, confirm the [fixed service layout](docs/service.md#staged-mac-service-layout)
exists under the effective account's home. Keep the service stopped, other
controllers out and both user and GUI Handkite jobs absent through registration.

```sh
# "$bin/handkite-release-publish" --stage "$package_root/artifacts" < "$destination"
```

Under the installer lock the publisher copies the verified artifacts into a new
digest-named directory under `releases/`, writes a receipt and re-verifies the
pair. It never changes `releases/current` or starts the service.

| Standard output | Exit | Meaning |
| --- | --- | --- |
| `release_publish=published` | 0 | Publication and re-verification succeeded. |
| `release_publish=invalid` | 2 | Arguments or stdin were invalid. |
| `release_publish=reject stage=<stage> ...` | 1 | Nothing was published; residues may remain. |
| `release_publish=unknown stage=<stage> ...` | 3 | The release directory may have changed; inspect it. |

Failures leave files in place for inspection. Do not rerun the command as a
repair step.

## Device agreement diagnostic

Record `binding` independently of config and live discovery. Use exactly
these fields (synthetic example, 4096 bytes maximum).

```json
{"schema_version":1,"device_key":"phone","usb_id":"test-device"}
```

Use 1-64 ASCII letters, digits, underscores or hyphens for the key and
1-128 bytes without whitespace or controls for the USB ID. The private
`config/host.json` (mode 0600, at most 4096 bytes) must match both fields
and include the [selected runner settings](docs/service.md) for staging
and registration. Omit `schema_version`
from that config. The diagnostic's `--service` form uses config alone for
the expected identity. Check the independent pin against config and USB.

```sh
# "$bin/handkite-device-agreement" --pinned-stdin < "$binding"
```

It prints `device_agreement=pass` (exit 0) or
`device_agreement=reject stage=<fixed-stage>` (exit 1). Stages name the failed
check (config, installer lock, USB inventory, Lockdown connection or identity
agreement, deadline) and never print device identifiers.

## Install, upgrade and roll back

Use a verified published destination on stdin and the binding on FD 3.
Choose **one** operation. Initial selection requires no `releases/current`.
For either update, FD 4 takes the full `previous` release envelope matching
the current selection. The two published digests must differ. For rollback
put the older release on stdin and the currently selected newer one on FD 4.

```sh
# "$bin/handkite-select-initial" --binding-fd 3 3< "$binding" < "$destination"
# "$bin/handkite-select-update" --operation upgrade --binding-fd 3 --previous-fd 4 3< "$binding" 4< "$previous" < "$destination"
# "$bin/handkite-select-update" --operation rollback --binding-fd 3 --previous-fd 4 3< "$binding" 4< "$previous" < "$destination"
```

Selection verifies device agreement and atomically changes `current`.
Require exit 0 and `initial_select=selected` or `update_select=selected`.
On failure (1 rejected, 2 invalid, 3 unknown), lost output or interruption,
stop. Preserve all files, including residues. Never retry, remove a journal
or change the link by hand. Initial selection has no resume command.

### Interrupted upgrade or rollback

Keep the original operation and all three inputs in their original roles.
`journal_sha256` must be the independently reviewed and pinned SHA-256
(64 lowercase hex digits) of the exact protected mode-0400
`releases/.selection-pending.json` bytes. Neither release digest suffices.
Never derive approval from whatever file is present. Without independent
evidence for this transaction, stop.

For an interrupted upgrade, inspect first. For rollback substitute
`rollback` for `upgrade` in both templates.

```sh
# "$bin/handkite-select-update" --operation upgrade --binding-fd 3 --previous-fd 4 --inspect-pending "$journal_sha256" 3< "$binding" 4< "$previous" < "$destination"
```

Inspection observes selection without contacting the phone. Even exit 0
with `update_select=inspected` grants no permission to proceed. Stop on
`observation=destination`, `observation=conflict` or any uncertainty.
Only for `observation=previous` and separate approval to complete the
original unapplied transaction, resume once with the same pin. This
rechecks the retained candidate, absent jobs and live device agreement.

```sh
# "$bin/handkite-select-update" --operation upgrade --binding-fd 3 --previous-fd 4 --resume-pending "$journal_sha256" 3< "$binding" 4< "$previous" < "$destination"
```

## Service registration

Use the confirmed **selected** release envelope as `destination`. Stage
once in the empty fixed `launchd/` directory. Require `service_stage=staged`
and review `com.handkite.host.plist` for `releases/current/handkited` with
`--service`. Staging does not query the phone. The descriptor reads
the protected backend selection on startup. An old descriptor pinned
to `--owned-wda` cannot launch native. The staging command refuses to
overwrite it. Stop the old service and use a fresh, empty staging
location in the fixed layout before registering the new descriptor.

```sh
# "$bin/handkite-service-stage" --binding-fd 3 3< "$binding" < "$destination"
```

Registration requires the existing protected `~/Library/LaunchAgents/`
directory. It rechecks selection, staged bytes and live device agreement,
then publishes the mode-0400 plist under the same name without overwriting.

```sh
# "$bin/handkite-service-register" --binding-fd 3 3< "$binding" < "$destination"
```

Require exit 0 with `service_register=registered` or
`service_register=verified_existing` (exact protected match). Stop and
preserve evidence on any other result. Registration does not bootstrap
the job. Treat activation as a separate decision after checking the
selection, runner validity and exclusive device ownership.

## PIN unlock

Handkite can enter the device passcode for you, once, under strict guards. It
is off unless you set it up: nothing in the service or the MCP bridge reads,
stores or types a PIN, and no MCP tool can request one.

### What it does

`handkite-unlock-once --config FILE` reads one PIN from stdin, checks that the
phone is the pinned device on its locked passcode screen with an empty keypad,
then types each digit once while re-verifying the session, lock state and
keypad progress between digits. It reports `unlock=code_submitted` or
`unlock=already_unlocked`, or a fixed failure category. Output never contains
the PIN, and an incomplete result reports at most the first unconfirmed digit
position.

`tools/supervised_device.py` is the supervised broker that wraps this one-shot
operator for unattended use on the Mac that owns the phone (Python 3.9 or
newer). It has three fixed modes: `pin-once`, `clock-once` (a harmless
coordinate trial) and `lock-once`. It hands the device over from the stopped
service, runs exactly one operator dispatch, verifies native lock state before
and after, and cleans up the runner.

### Guards

- **No PIN through MCP or the service.** PIN entry is a separate local binary
  that the daemon and MCP bridge never invoke.
- **One-shot entry.** One attempt per invocation; failed or uncertain input is
  never retried or resent.
- **Stop markers.** A marker file blocks every attempt before stdin is read or
  the device is contacted. An attempt marks the gate itself while it runs;
  only a confirmed submission with verified cleanup clears it. Any failure or
  uncertainty leaves PIN entry disabled until you inspect the phone and clear
  the marker yourself.
- **Pinned identity.** The PIN goes only to the device in the protected host
  config, on the expected locked keypad; changed sessions, alerts, unknown lock
  state or mismatched progress stop input.
- **Exclusive ownership.** The broker refuses while the service, another
  controller or the runtime lock is active.
- **Reviewed inputs.** Every executable, config, descriptor and stop marker the
  broker relies on is pinned by hash and file metadata in a profile whose
  digest you review; any change refuses.

### Enable, disable and configure

1. Create the state directory once, owned by you and mode 0700:
   `~/Library/Application Support/Handkite/state/iphone`. Handkite never
   creates or migrates it, and PIN entry refuses without it.
2. To disable PIN entry, create `UNLOCK-DISABLED` in that directory. To
   re-enable it after inspecting the device, remove the marker.
3. Supply the PIN from your own secret source through an anonymous pipe on
   stdin, for example your password manager's CLI:

   ```sh
   your-secret-tool read phone-pin | handkite-unlock-once --config "$config"
   ```

   Never put the PIN in arguments, environment variables, files, the broker
   profile or command output. The broker accepts only an unlinked,
   account-owned pipe as PIN input.
4. For the broker, capture the stop-state receipt into a new private file and
   review it:

   ```sh
   (umask 077; set -C; handkite-unlock-once --stop-state-snapshot > stop-state.json)
   ```

   Then write a version-1 profile (mode 0600) listing the fixed mode,
   `service_state: "stopped"`, the current release selection and the path,
   SHA-256 and metadata fingerprint of each pinned file, and run:

   ```sh
   your-secret-tool read phone-pin | /usr/bin/python3 -B tools/supervised_device.py pin-once \
     --profile-fd 3 --profile-sha256 "$reviewed_profile_sha256" 3< "$profile"
   ```

Exit 0 means confirmed completion, 2 invalid arguments, and 3 that the result
needs review. A lost response, crash or timeout never authorizes running it
again; check the phone's actual state first.

Run the offline broker tests with
`/usr/bin/python3 -B -m unittest discover -s tools -p test_supervised_device.py`.
They use temporary state and fake device outcomes. On macOS the full suite
adds a read ACL to one temporary fixture to verify refusal. To run the
remaining checks without changing any ACL, append `-k BrokerTests -k PureTests`.
This still exercises hard links, unsafe ancestors and replacement during a read.

## Compact observation presentation

`handkite_observe` accepts optional `{"tree_format":"compact"}`. The capture is
unchanged; only the MCP presentation differs. The returned
`accessibility_tree` is the same XML with the `XCUIElementType` prefix removed
from known role tags and `type` values (`XCUIElementTypeButton` becomes
`Button`); restore the prefix to recover the original roles. Attributes, text,
hierarchy, state and bounds are retained, and metadata and image are identical
to full output.

On success the payload adds `tree_format:"compact"`, `tree_format_version:1`
and `tree_format_reason:"requested"`. Unsupported, malformed or oversized XML
(over 2 MiB, 4096 elements, depth 32 or 64 KiB per value) returns the original
full tree with `tree_format:"full"` and a `tree_format_reason` of
`malformed_xml`, `unsupported_xml` or `limit_exceeded`. There is no partial tree
or silent truncation, and compact output is not guaranteed to be smaller.

## Text injection rate

Text is sent as one string at 240 characters per second by default.
`HANDKITE_TYPING_FREQUENCY` accepts a plain decimal from 60 through 600; missing
or invalid values use 240.

## Emoji keyboard text admission

Prepared text input recognizes the observed Emoji search field in its separate
keyboard container. The complete baseline and rich context must agree on both
fields and the keyboard; the native active element must still be the primary
editor immediately before typing. Search-field focus, changed or extra fields,
unknown layouts, secure fields and dialogs still refuse. Generic key and
current-selection admission are unchanged.
