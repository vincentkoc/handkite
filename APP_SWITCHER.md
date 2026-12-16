# App Switcher: proposed guarded flow

Status: **design and synthetic tests only**. No production opener, surface
classifier, card target, or return path is added by this change.
The flow still needs testing on a device.

The historical test sent one supported 1200 ms bottom-to-centre swipe. It was
acknowledged with an unconfirmed effect; the bound image still showed Clock
Alarms. A subsequent Clock observation and Status succeeded. That proves neither
Switcher opening nor a universal limitation of ordinary swipes. The action must
not be replayed or retrospectively relabeled Changed.

## Primitive and proof boundaries

The proposed opener is one continuous lift from inside the current viewport's
bottom edge, a hold at the endpoint, and release. The endpoint hold has source-level tests
but still needs independent device qualification. It does not grant any SpringBoard, lock-screen or dialog
exception. Movement plus hold must stay within the existing 5000 ms gesture
limit; the exact prepared endpoints, duration and hold must survive final
admission unchanged. Gesture duration and observation freshness are separate
existing limits, not a combined or renewed evidence budget.

The example geometry in the tests is illustrative: centre x, a start strictly
inside the bottom tenth, an endpoint at half height, 1200 ms movement and 400 ms
hold. These values are **not observed iOS activation requirements**. A later live
template must bind actual viewport/display mapping and validate finite positive
geometry before a single guarded attempt. There is no coordinate fallback after
a refusal, uncertain delivery, or an unsuccessful opening.

Keep transport acknowledgement, generic effect and semantic surface proof
separate. A Changed swipe is not sufficient Switcher proof. A later valid
read-only surface proof does not change an earlier terminal Unconfirmed effect.

## Proposed sequence

1. Capture the original app and its positive native PID, device, session, owner,
   runner and display identity. Require unlocked native brackets, complete global
   context, no secure/auth/modal exclusion, coherent images and the existing
   original evidence window. Only fresh full interaction authority can admit the
   opening gesture; a navigation-only revision cannot.
2. Revalidate those same identities, geometry and original window immediately
   before the one opening attempt. Consume its authority before dispatch. Preserve
   the exact ACK, correlation and effect. Unknown delivery or a refusal ends the
   input sequence; it does not permit another opening or a speculative return.
3. After acknowledgement, make bounded read-only observations. The proposed
   synthetic model permits at most two; the eventual implementation must also
   retain the existing per-read deadlines. Recognize Switcher only through the
   positive native SpringBoard bundle **and PID**, matching source identity,
   complete paired semantics, and a unique qualified Switcher container. Both
   frames must independently pass the same checks and exclude Home,
   Notification Centre, lock, auth and secure/modal surfaces. A second read
   must start after the first result was observed. Missing, truncated, cached
   or ambiguous evidence is unknown.
4. Expose only read-only card information. No card action handles, card taps,
   text, close gestures or force-quit capability are in scope. The model reports
   only card cardinality inside its invented semantic template.
5. Obtain a separate fresh navigation revision and control lease for a guarded
   LaunchApp to the recorded original app. Recheck native unlock, owner/session,
   current source PID, global context, display and expiry. This new capture
   must follow the last observation and confirm the same surface. Home and
   Switcher can share a process, so a PID match alone is insufficient.
   Confirm the destination
   with a fresh positive native/source app identity and ordinary-app semantics,
   with Switcher absent. ACK or bundle alone is insufficient. The model requires
   a distinct return revision and permits only one return attempt.

If opening remains in the original app, report `not observed`, with no redundant
return. A positively recognized Home surface also fails Switcher qualification;
a separately admitted normal LaunchApp can still return to the original app.
An unknown surface is not proof of physical stranding. Report the observed state
and stop instead of inventing a system-surface recovery route.

An uncertain return is never repeated. Read-only reconciliation may describe the
current state, but it cannot turn an unknown ACK into permission to resend. This
fixture reducer stops at that boundary; it does not implement recovery calls.

## SpringBoard is not a dismissal proof

Home and App Switcher share the SpringBoard bundle. Existing Home confirmation
can use a successful ACK and that destination bundle. Therefore a Home Changed
result alone cannot prove Switcher dismissal. This design uses LaunchApp plus
positive destination semantics. Any future Home-return alternative would need
its own qualified Home semantics and Switcher-absence proof; it is not enabled
by this document.

Ordinary native targets currently reject SpringBoard. Preserve that rule. A
future read-only Switcher scope must never turn its cards into ordinary native
targets or reuse navigation-only revisions for coordinate or text input.

## Synthetic contract and implementation seams

[`tools/app_switcher_fixture.py`](tools/app_switcher_fixture.py) is a pure reducer
over versioned synthetic traces. It imports no driver and accepts no transport
or dispatch callback. Its counters are simulated attempts, not device calls.
`synthetic-app-switcher-v2`, the paired container counts, and
`hypothetically_qualified_pr40` are **test inputs, not a public metadata schema,
live iOS selectors, or a qualification override**. Nothing in production consumes
the result. No real response can obtain authority by supplying these fields.

Version 2 requires a synthetic control lease for a return attempt. It must
match the device, owner, session and runner, start after the last surface
observation and remain active at dispatch. The simulated lease follows the
controller's 300-second maximum. The fixture contains no real lease token.

The hypothetical positive case establishes proof ordering only. A real producer
must derive every fact from its own guarded source/native/image evidence; a
caller/model's `complete`, `unlocked` or surface assertion is not evidence. Before
implementation, capture and independently review the exact supported semantic
template for the device/OS. No such template is claimed here. Explicitly missing
facts must remain unknown.

Existing seams to preserve when that work is authorized:

- `crates/handkite-host/src/wda_adapter.rs`: guarded native swipe, owner/native
  brackets, original deadline and single dispatch. Endpoint-hold admission
  remains a separate prerequisite.
- `crates/handkite-host/src/wda_adapter/navigation.rs`: native/app/display
  capture and restoration. A new read-only classifier would require positive
  system semantics without weakening ordinary admission.
- `crates/handkite-core/src/controller/navigation.rs`: control lease, revision,
  original window, consumed authority and bounded read-only confirmation.
- `crates/handkite-host/src/wda_adapter/targets.rs`: existing SpringBoard target
  exclusion. No Switcher card should enter its actionable target inventory.

All restoration work must drain before any result becomes usable. Restoration
failure takes precedence over ordinary capture/lock failures. Neither the model
nor a future implementation may renew timestamps, skip identity checks, or
promote cached/viewport disappearance into global surface absence.

## Qualification still required

First qualify the endpoint-hold primitive independently. Then qualify one fresh
open → read-only Switcher observation → guarded LaunchApp return on an owned
device, using reviewed positive Switcher and destination templates. Record
per-call latency, ACK/delivery/effect, actual semantic proof and final native/app
health separately. Stop at the first refusal or uncertainty; do not replenish a
failed sample by replaying input. No Notification Centre, card mutation, PIN,
Settings change, install or startup is authorized by this design.

The synthetic tests cover the proposed ordering and counterexamples. Device
testing must still verify the endpoint hold, the iOS surface template and the
runtime guards.
