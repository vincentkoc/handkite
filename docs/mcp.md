# Use the MCP bridge

The bridge speaks MCP over stdio. It connects to a running [Mac service](service.md)
through the account's private Unix socket. It never chooses another phone
or starts a second daemon for a client.

## Start read-only

Configure the executable and arguments separately in clients that do not
expand shell variables.

```sh
bin="$HOME/Library/Application Support/Handkite/releases/current"
"$bin/handkite-mcp" --service --capabilities observation
```

The protected config selects the backend. **Native sessions expose exactly
two tools**. `handkite_status` checks the configured app without a screen
capture. `handkite_observe` reads that app while it is in front. Use
`tools/list` to check the active set.

| Goal | Tool | Arguments |
| --- | --- | --- |
| Check foreground state | `handkite_status` | `{}` |
| Read text without returning pixels | `handkite_observe` | `{"tree_format":"outline","image":"omit"}` |
| Inspect the tree and JPEG | `handkite_observe` | `{}` |
| Return only the JPEG and metadata | `handkite_observe` | `{"capture":"image_only","tree_format":"omit"}` |
| Inspect lossless pixels | `handkite_observe` | `{"image_format":"png"}` |

Update the phone Runner before the Mac service. Native screenshots default
to full-size JPEG at quality 85. Runner verifies the original lossless
captures before conversion. Older builds may reject the new request and
close the session. Use `image_format` only with returned images. PNG can
preserve small text better and can be smaller on flat screens.

Native replies carry `backend=native`, `revision_scope=read_only` and
an empty `allowed_actions` list. A revision can help compare reads.
It gives no input authority. The native bridge rejects control profiles,
element handles and the visible-only `elements` view. A missing visibility
fact stays unknown.

Update Runner before using `"image":"omit"`. This asks for one foreground
accessibility snapshot without screenshots. Look for `capture_kind: "tree_only"`
and `image.reason: "not_captured"`. Older builds can reject the request and
close the connection. The bridge never retries it with pixels. Use the default
paired read when you need visual evidence.

## Keep a client open

`handkitectl client` runs the Rust MCP bridge in-process with observation
capabilities by default. Write one JSON object per line and read one reply
with `elapsed_ms` and `result`. A refused tool ends the stream with exit
code 2. Keep stdout private because replies can contain screen data.

```sh
bin="$HOME/Library/Application Support/Handkite/releases/current"
printf '%s\n' '{"tool":"handkite_status","arguments":{}}' | "$bin/handkitectl" client
```

The per-request timeout defaults to 45 seconds. Set `--timeout SECONDS`
to a positive value up to 240. To use a separate trusted MCP program,
pass `-- COMMAND [ARGS...]` after the client options. The child then
selects its own endpoint and capabilities. Never retry uncertain input.

For an explicit local socket, `--socket PATH --device DEVICE_KEY` selects
the native protocol. Its requests fail against a legacy WDA daemon.
Keep the socket, images and app data private.

## Optional WDA tools

The remaining sections apply to [explicit WDA sessions](service.md#use-wda-explicitly).
Use `--service` with `backend` set to `wda` or, for a manual local endpoint,
`--wda-socket PATH --device DEVICE_KEY`. Request only the capabilities
needed for the task. A native refusal never switches protocols.

| Capabilities | What the client can request |
| --- | --- |
| `observation` | Status, screen observations and inspection of supported alerts |
| `navigation` | Acquire and release control, Home and Clock |
| `observation,navigation` | Read the device and use the navigation tools |
| `observation,navigation,interaction` | Also launch apps by ID, select targets, use gestures, enter text and answer supported notification prompts |

For an authorized WDA interaction session, request the control tools
explicitly. Acquire a lease before sending input.

```sh
bin="$HOME/Library/Application Support/Handkite/releases/current"
"$bin/handkitectl" client --service \
  --capabilities observation,navigation,interaction
```

The client takes one JSON object per line. A persistent session keeps its
lease, revision and target inventory in memory. Use only one executor.
Other clients may observe, but a new observation can supersede a revision.

## Choose the smallest useful read

| Goal | Tool and arguments |
| --- | --- |
| Check device state without returning screen content | `handkite_status` with `{}` |
| Read compact screen content | `handkite_observe` with `{"tree_format":"elements","image":"omit"}` |
| Locate actionable elements | `handkite_observe` with `{"targets":true,"tree_format":"elements","image":"omit"}` |
| Inspect pixels when the tree is incomplete | `handkite_observe` with `{"image":"always"}` |
| Inspect a supported permission prompt | `handkite_observe_alert` with `{}` |

Status uses a fresh navigation capture. It returns metadata and a revision
without XML. A navigation revision can support Home or a launch. Get fresh
targets before tapping or typing. This also applies to navigation-only
fallbacks on changing screens.

Presentation IDs describe visible rows. For an element action use the
opaque `target_id` from the same device, session and target revision.
Use `since_revision` only with the matching baseline. Apply deltas in order
and replace the inventory when the service returns a full list. An omitted
image alone cannot prove that a screen stayed unchanged. Keep screenshots,
labels, OCR results and application text private.

## Send one action and verify it

1. Acquire control explicitly with `handkite_acquire_control`. The lease
   belongs to that client. Only verified successful actions renew it.
2. Observe after acquiring control. Check the app, lock evidence and
   revision scope. Stop if the intended target is missing or ambiguous.
3. Send one request with the actual `expected_revision`. For an ordinary
   target use `handkite_tap_element` and the returned `target_id`.
4. Inspect the receipt and the observed effect separately. Acknowledgement
   alone cannot confirm the intended result. Use a returned observation as
   the next view if it is still current.
5. For a pending element action, immediately request a target observation
   with `since_revision`. Read `effect_updates` for the previous action.
   Never issue the tap again to get a verdict.
6. Release control with `handkite_release_control` when finished.

An explicit `delivery: "not_sent"` allows a fresh observation and a new
decision. An unconfirmed or unknown result calls for inspection. Stop on
a lost connection, changed owner, stale handle or uncertain delivery.
Do not replay actions automatically. A fresh observation proving a
postcondition can inform the next, different action.

For response formats and input limits see [the release guide](../RELEASE.md#compact-observation-presentation)
and the [client workflow](../skills/drive-handkite/SKILL.md).

### Pacing

Actions run without added delays by default. The bridge accepts
`--pacing natural` or `--pacing cautious` for a session. An optional
`--pacing-seed` makes the delays reproducible. Keep the policy fixed
when comparing timings. A delayed action still needs current evidence.

## Notification permission prompts

Ordinary tap targets cannot answer system prompts. Only a supported,
unambiguous notification alert exposes alert-specific buttons.
Inspection returns the prompt and an opaque alert ID plus the button
labels, rectangles and target IDs. A visible button does not grant
permission to choose it.

Wait for the user's explicit choice for that particular prompt. With an
interaction-capable session and a live lease, call `handkite_tap_alert`
once using the exact `expected_revision`, `alert_id` and `target_id` from
the observation. Recheck the result. A moved button, changed prompt,
unknown lock or replaced alert invalidates the proof.

Authentication, passcode, payment, account and verification dialogs stay
outside this flow. Never substitute coordinates or an automatic default
for a refused prompt.

## Integration limits

Direct MCP operation and a third-party agent connection require separate
checks. The [OpenClaw scope fixture](../tools/openclaw_scope_fixture.py)
uses synthetic data and does not configure or start OpenClaw. The
[App Switcher fixture](../tools/app_switcher_fixture.py) exercises a
proposed flow offline. The production bridge exposes no task-switcher
card dismissal tool.
