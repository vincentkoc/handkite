# Validate a Handkite build

Start with the host checks. A Mac can run them without a phone or an
Apple account. An unsigned build checks compilation. To verify the app
on an iPhone, use a development build signed for that specific phone.

## Check the host

From the repository root on macOS, use the [pinned toolchain](RELEASE.md#requirements)
and run the following commands.

```sh
python3 -B tools/check_source_text.py
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --all-targets
cargo build --locked -p handkite-host --bin handkitectl --bin handkite-mcp
python3 -B -m unittest discover -s tools
python3 -B -m unittest discover -s tools/wda
```

The Rust and Python tests use local fixtures. The socket and installer
tests exercise real macOS filesystem permissions. Some tests create
private temporary directories in the account home. The full broker suite
also checks ACLs on a temporary fixture. If a test fails on inherited
permissions, check the fixture and its parent directories before making
any change. Keep the production access checks intact.

## Check the native integration on a simulator

If you have the private Runner checkout, follow its
`docs/verification.md` instructions for `Tools/controller_check.py`.
The test uses this checkout's library test executable, CLI and MCP client
against an isolated simulator running the standalone Runner and a sample
app. It checks that exactly two tools are available and that one session
can read both status and the sample screen. It does not exercise USB,
launchd or device signing.

## Check a dedicated phone

1. Record the host revision, selected backend, Runner revision and signed
   app before testing. Keep device IDs, configuration, profiles,
   logs and screen content private.
2. Follow the [service guide](docs/service.md) with one selected USB
   device, one owner and the matching native Handkite Runner.
   Runner Fixture is unnecessary for these checks.
3. Try [status](README.md#get-connected), then a read-only observation.
   Confirm the selected phone, foreground app, `backend=native` and
   read-only scope. The iPhone lock state stays uncertain. Stop on
   identity drift or any unexpected prompt.
4. For a separate [WDA test](docs/service.md#use-wda-explicitly) that needs input,
   verify the [WDA source](tools/wda/SOURCE.md) and lock state first.
   Use disposable data and one authorized
   action. Check the resulting state separately. Keep interrupted and
   unconfirmed attempts in the report. Never repeat an uncertain action.
5. Verify cleanup and shutdown before starting another trial. Test loss
   of the service, loss of the runner and reconnect separately.

### Diagnose the first WDA target observation

When a fresh `handkite_observe` request with `targets=true` and no
`since_revision` returns `AdapterTargetCapture`, check
`result._meta.target_capture_check`. The value `target_capture_inventory`
means inventory validation failed. Stop the trial. The diagnostic gives
no authority to act. Cached requests, OCR retries, ambiguous failures and
timeouts may leave no diagnostic.

## Measure a workflow

The following input and target benchmarks require an explicit WDA
session. For native read timing, use the simulator check above or record
status and paired screen reads separately on a dedicated phone.

Use [the MCP benchmark](tools/benchmark_mcp.py) with the active WDA service
and one persistent client. Enable `HANDKITE_TIMINGS=1` for the service
before starting. The benchmark enables timings for its MCP child.
Check both traces and keep setup separate from the measured calls.

- [App shapes](tools/benchmarks/app-shapes.md) compares observations with
  and without target data.
- [Typing](tools/benchmarks/notes-typing.md) and
  [scrolling](tools/benchmarks/notes-scroll.md) describe the initial state
  and required evidence for dedicated Notes fixtures.
- The [Notes and Settings plan](tools/benchmarks/notes-settings.json)
  also covers launch and screen reads. Its fresh Settings launch needs a
  confirmed reset from the test driver. The standalone CLI stops if that
  callback is missing. Use the Notes plans for independent checks.
- [Text input](tools/TEXT_MATRIX.md) uses [independent readback](tools/text_matrix.py)
  across keyboards and Unicode inputs.

Compare matching devices, plans, builds and settings. Use at least 20
successful trials per case. Report the median, p95, incomplete attempts,
payload sizes and failures. Compare each stage against the
[numeric reference](tools/benchmarks/reference.json) only for a matching
workload. A complete action includes verification of its effect.

## Historical USB results

These measurements came from an earlier release on one test iPhone.
They do not qualify a new build, a wireless link or another device.

| Action including verification | Trials | Median | p95 |
| --- | ---: | ---: | ---: |
| Type one character in an existing note | 20 | 1,669 ms | 1,911 ms |
| Swipe and verify movement | 20 | 1,884 ms | 4,401 ms |

Both groups completed without input or cleanup failures. Typing met
the two-second target for both measurements. Swipe missed it at p95.

Earlier English, Pinyin, Kana and Emoji tests confirmed exact readback
for specific inputs. Some runs stopped during preparation. The English
and Pinyin results came from different builds. Repeat the relevant matrix
before making a reliability claim for a keyboard.

Previous tests also covered startup with a valid profile, owned-runner
cleanup and service recovery. Expiry and invalid-profile cases used
fixtures. Profile renewal, physical reconnect and third-party agent
acceptance still need separate checks. [Anisette](crates/handkite-anisette/README.md)
is optional and has no qualified production deployment here.
