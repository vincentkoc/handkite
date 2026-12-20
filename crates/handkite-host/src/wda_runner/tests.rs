use super::*;
use handkite_core::protocol::HardwareId;
use std::future::pending;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::oneshot;

struct OnDrop(Arc<AtomicUsize>);

impl Drop for OnDrop {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

fn ready() -> Option<HttpResponse> {
    Some(HttpResponse {
        status: 200,
        body: br#"{"value":{"ready":true}}"#.to_vec(),
    })
}

async fn live(mut listener: PlanListener, dropped: Arc<AtomicUsize>) -> Result<(), RunnerError> {
    let _guard = OnDrop(dropped);
    listener.did_begin_executing_test_plan().await.unwrap();
    pending().await
}

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(30)
}

#[tokio::test(start_paused = true)]
async fn authorization_wait_survives_sixty_seconds_without_claiming_readiness() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let probes = AtomicUsize::new(0);
    let started = Instant::now();
    let runner = OwnedWdaRunner::start_task(
        |mut listener| {
            let dropped = dropped.clone();
            async move {
                let _guard = OnDrop(dropped);
                listener
                    .log_debug_message("entering wait loop for enabling automation mode")
                    .await
                    .unwrap();
                sleep(Duration::from_secs(90)).await;
                listener
                    .log_debug_message("cleaning up enabling automation mode")
                    .await
                    .unwrap();
                listener.did_begin_executing_test_plan().await.unwrap();
                pending().await
            }
        },
        || {
            probes.fetch_add(1, Ordering::SeqCst);
            async { ready() }
        },
        deadline(),
    )
    .await
    .expect("owner authorization within the bounded window must reach readiness");
    assert_eq!(Instant::now() - started, Duration::from_secs(90));
    assert_eq!(runner.ready_deadline, started + Duration::from_secs(180));
    assert_eq!(probes.load(Ordering::SeqCst), 1);
    runner
        .abort_and_join_with(|| async { Ok(()) })
        .await
        .unwrap();
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn repeated_authorization_notices_do_not_renew_the_window() {
    let started = Instant::now();
    let probes = AtomicUsize::new(0);
    let result = OwnedWdaRunner::start_task(
        |mut listener| async move {
            for delay in [0, 100] {
                sleep(Duration::from_secs(delay)).await;
                listener
                    .log_debug_message("entering wait loop for enabling automation mode")
                    .await
                    .unwrap();
            }
            pending().await
        },
        || {
            probes.fetch_add(1, Ordering::SeqCst);
            async { ready() }
        },
        deadline(),
    )
    .await;
    assert_eq!(result.err(), Some(RunnerError::AuthorizationRequired));
    assert_eq!(Instant::now() - started, Duration::from_secs(180));
    assert_eq!(probes.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn first_authorization_notice_cannot_rescue_expired_or_running_startup() {
    for (phase, delay) in [
        (PlanPhase::Starting, 30),
        (PlanPhase::Starting, 31),
        (PlanPhase::Running, 0),
        (PlanPhase::Finished, 0),
    ] {
        let initial_deadline = Instant::now() + Duration::from_secs(30);
        let (sender, receiver) = watch::channel(PlanState {
            phase,
            ..PlanState::starting()
        });
        let mut listener = PlanListener {
            phase: sender,
            initial_deadline,
        };
        sleep(Duration::from_secs(delay)).await;
        listener
            .log_debug_message("entering wait loop for enabling automation mode")
            .await
            .unwrap();
        let state = *receiver.borrow();
        assert!(state.authorization_deadline.is_none());
        assert!(!state.automation_waiting);
        assert_eq!(
            effective_startup_deadline(state, initial_deadline),
            initial_deadline
        );
    }
}

#[tokio::test(start_paused = true)]
async fn explicit_errors_still_end_an_authorization_wait_immediately() {
    for pairing in [false, true] {
        let started = Instant::now();
        let result = OwnedWdaRunner::start_task(
            |mut listener| async move {
                listener
                    .log_debug_message("entering wait loop for enabling automation mode")
                    .await
                    .unwrap();
                sleep(Duration::from_secs(70)).await;
                listener
                    .initialization_for_ui_testing_did_fail(if pairing {
                        "InvalidHostID"
                    } else {
                        "Error Domain=com.apple.LocalAuthentication Code=-2"
                    })
                    .await
                    .unwrap();
                pending().await
            },
            || -> std::future::Ready<Option<HttpResponse>> {
                panic!("failed authorization cannot probe readiness")
            },
            deadline(),
        )
        .await;
        assert_eq!(
            result.err(),
            Some(if pairing {
                RunnerError::PairingRequired
            } else {
                RunnerError::AutomationInitializationFailed
            })
        );
        assert_eq!(Instant::now() - started, Duration::from_secs(70));
    }
}

fn test_config() -> TestConfig {
    TestConfig {
        runner_bundle_id: "com.example.Runner.xctrunner".into(),
        runner_app_path: "/fixture/Runner.app".into(),
        runner_app_container: "/fixture/container".into(),
        runner_bundle_executable: "Runner-Runner".into(),
        target_bundle_id: None,
        target_app_path: None,
        target_app_env: None,
        target_app_args: None,
        tests_to_run: Some(vec!["ExistingTest".into()]),
        tests_to_skip: None,
        runner_env: None,
        runner_args: Some(vec!["existing-argument".into()]),
    }
}

#[test]
fn native_plan_limits_the_environment_and_rejects_a_different_installed_runner() {
    let target = NativeTarget {
        runner: "org.example.Kite.Tests.xctrunner".into(),
        app: "org.example.Sample".into(),
    };
    let plan = TestPlan::Native {
        target: &target,
        port: 50231,
        key: &[23; 32],
    };
    assert_eq!(
        plan.selection(),
        (target.runner.as_str(), Some(target.app.as_str()), 50231)
    );
    let app = || TestConfig {
        runner_bundle_id: target.runner.clone(),
        target_bundle_id: Some(target.app.clone()),
        target_app_path: Some("/fixture/Sample.app".into()),
        ..test_config()
    };
    assert!(matches!(
        plan.configure(app()),
        Err(RunnerError::InvalidBundleId)
    ));
    let updated = plan
        .configure(TestConfig {
            runner_bundle_executable: "HandkiteRunner-Runner".into(),
            ..app()
        })
        .unwrap();
    assert_eq!(updated.tests_to_run.unwrap(), ["RunnerTests/testServe"]);
    assert!(updated.target_app_env.is_none());
    assert!(updated.target_app_args.is_none());
    assert_eq!(
        updated.runner_args.unwrap(),
        ["existing-argument", "-XCUIApplicationStateTimeout", "180"]
    );
    let env = updated.runner_env.unwrap();
    assert_eq!(env.len(), 3);
    assert_eq!(env["HKR_BUNDLE"].as_string(), Some(target.app.as_str()));
    assert_eq!(env["HKR_PORT"].as_string(), Some("50231"));
    assert_eq!(env["HKR_KEY"].as_string().unwrap().len(), 44);
}

#[tokio::test(start_paused = true)]
async fn failed_native_authentication_ends_the_test_without_a_second_probe() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let probes = AtomicUsize::new(0);
    let result = OwnedTestRunner::start_task(
        |listener| live(listener, dropped.clone()),
        || async {
            probes.fetch_add(1, Ordering::SeqCst);
            Err::<bool, _>(RunnerError::EndpointUnproven)
        },
        deadline(),
    )
    .await;
    assert_eq!(result.err(), Some(RunnerError::EndpointUnproven));
    assert_eq!(probes.load(Ordering::SeqCst), 1);
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
}

#[test]
fn authorization_timeout_is_a_runner_argument_without_changing_environment_or_filters() {
    let config = test_config();
    let updated = authorization_runner_config(config);
    assert_eq!(
        updated.runner_args.unwrap(),
        ["existing-argument", "-XCUIApplicationStateTimeout", "180",]
    );
    assert_eq!(updated.tests_to_run.unwrap(), ["ExistingTest"]);
    assert!(updated.runner_env.is_none());
    assert!(updated.target_app_env.is_none());
    assert!(updated.target_app_args.is_none());
}

#[tokio::test(start_paused = true)]
async fn explicit_pairing_requests_stop_before_readiness_or_timeout() {
    for mode in 0..3 {
        let dropped = Arc::new(AtomicUsize::new(0));
        let probes = AtomicUsize::new(0);
        let started = Instant::now();
        let result = OwnedWdaRunner::start_task(
            |mut listener| {
                let dropped = dropped.clone();
                async move {
                    let _guard = OnDrop(dropped);
                    match mode {
                        0 => listener
                            .log_debug_message(
                                "PairingDialogResponsePending sensitive-fixture-token",
                            )
                            .await
                            .unwrap(),
                        1 => listener
                            .initialization_for_ui_testing_did_fail(
                                "device is not paired sensitive-fixture-token",
                            )
                            .await
                            .unwrap(),
                        _ => {
                            let _ = listener.did_fail_to_bootstrap("InvalidHostID").await;
                        }
                    }
                    pending().await
                }
            },
            || {
                probes.fetch_add(1, Ordering::SeqCst);
                async { ready() }
            },
            deadline(),
        )
        .await;
        assert_eq!(result.err(), Some(RunnerError::PairingRequired));
        assert_eq!(Instant::now(), started);
        assert_eq!(probes.load(Ordering::SeqCst), 0);
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn pairing_transport_errors_keep_other_failures_distinct() {
    for error in [
        IdeviceError::InvalidHostID,
        IdeviceError::UnknownErrorType("PairingDialogResponsePending".into()),
        IdeviceError::UnknownErrorType("UserDeniedPairing".into()),
        IdeviceError::UnexpectedResponse("missing PairRecordData in pair record response".into()),
    ] {
        assert_eq!(
            transport_failure(&error, RunnerError::LookupFailed),
            RunnerError::PairingRequired,
        );
    }
    for error in [
        IdeviceError::DeviceLocked,
        IdeviceError::DeveloperModeNotEnabled,
        IdeviceError::UnknownErrorType("unknown sensitive-fixture-token".into()),
    ] {
        assert_eq!(
            transport_failure(&error, RunnerError::LookupFailed),
            RunnerError::LookupFailed,
        );
    }
    for message in [
        "Timed out while enabling automation mode",
        "Error Domain=com.apple.LocalAuthentication Code=-4",
    ] {
        assert_eq!(
            initialization_failure(message, true),
            if message == "Timed out while enabling automation mode" {
                RunnerError::AuthorizationRequired
            } else {
                RunnerError::AutomationInitializationFailed
            },
        );
    }
    assert!(!pairing_required("Trust This Computer dialog dismissed"));
    assert!(!pairing_required(
        "Trust This Computer accepted successfully"
    ));
}

#[tokio::test]
async fn only_explicit_usbmux_refusal_admits_vacant_endpoint() {
    let deadline = deadline();
    assert_eq!(
        require_port_vacant(
            async { Err::<(), _>(IdeviceError::Usbmuxd(UsbmuxdError::ConnectionRefused)) },
            deadline,
        )
        .await,
        Ok(())
    );
    assert_eq!(
        require_port_vacant(async { Ok::<(), IdeviceError>(()) }, deadline).await,
        Err(RunnerError::EndpointBusy)
    );
    for error in [
        IdeviceError::Usbmuxd(UsbmuxdError::BadDevice),
        IdeviceError::Socket(std::io::Error::from(std::io::ErrorKind::ConnectionRefused)),
    ] {
        assert_eq!(
            require_port_vacant(async { Err::<(), _>(error) }, deadline).await,
            Err(RunnerError::EndpointUnproven)
        );
    }
}

#[tokio::test(start_paused = true)]
async fn vacancy_timeout_and_expired_startup_refuse() {
    assert_eq!(
        require_port_vacant(pending::<Result<(), IdeviceError>>(), deadline()).await,
        Err(RunnerError::EndpointUnproven)
    );
    for delay in [VACANCY_TIMEOUT, VACANCY_TIMEOUT + Duration::from_millis(1)] {
        assert_eq!(
            require_port_vacant(
                async {
                    sleep(delay).await;
                    Err::<(), _>(IdeviceError::Usbmuxd(UsbmuxdError::ConnectionRefused))
                },
                deadline(),
            )
            .await,
            Err(RunnerError::EndpointUnproven)
        );
    }
    assert_eq!(
        require_port_vacant(
            async { Err::<(), _>(IdeviceError::Usbmuxd(UsbmuxdError::ConnectionRefused)) },
            Instant::now(),
        )
        .await,
        Err(RunnerError::StartupTimedOut)
    );
}

#[tokio::test]
async fn read_only_liveness_survives_handoff_to_blocking_worker() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let runner = OwnedWdaRunner::start_task(
        |listener| live(listener, dropped.clone()),
        || async { ready() },
        deadline(),
    )
    .await
    .unwrap();
    let liveness = runner.liveness();
    let worker = tokio::task::spawn_blocking(move || liveness);
    let liveness = worker.await.unwrap();
    assert!(!liveness.is_finished());
    runner
        .abort_and_join_with(|| async { Ok(()) })
        .await
        .unwrap();
    assert!(liveness.is_finished());
}

#[tokio::test]
async fn settings_write_admission_tracks_ownership_and_runner_liveness() {
    use std::sync::atomic::AtomicBool;
    let dropped = Arc::new(AtomicUsize::new(0));
    let mut runner = OwnedWdaRunner::start_task(
        |listener| live(listener, dropped.clone()),
        || async { ready() },
        deadline(),
    )
    .await
    .unwrap();
    assert!(runner.write_admission().is_none());
    let owned = Arc::new(AtomicBool::new(true));
    let guard_owned = Arc::clone(&owned);
    runner.ownership = Some(Arc::new(move || guard_owned.load(Ordering::SeqCst)));
    let admission = runner.write_admission().unwrap();
    assert!(admission());
    owned.store(false, Ordering::SeqCst);
    assert!(!admission());
    owned.store(true, Ordering::SeqCst);
    assert!(admission());
    runner
        .abort_and_join_with(|| async { Ok(()) })
        .await
        .unwrap();
    assert!(!admission());
}

#[tokio::test(start_paused = true)]
async fn public_start_rejects_invalid_inputs_before_device_lookup() {
    let usb = PinnedUsb::new(HardwareId::new("test-device").unwrap());
    for bundle in [
        "",
        "com.example.Runner",
        "com.example.xctrunner ",
        "com..xctrunner",
        "com.example/xctrunner",
        "com.example.*.xctrunner",
        "com.example.\nxctrunner",
        "com.ex\u{00e4}mple.xctrunner",
        "example.xctrunner",
    ] {
        assert_eq!(
            OwnedWdaRunner::start(usb.clone(), bundle, Duration::from_secs(1), || true)
                .await
                .err(),
            Some(RunnerError::InvalidBundleId)
        );
    }
    assert!(validate_runner_bundle_id(&format!("com.{}.xctrunner", "a".repeat(255))).is_err());
    assert_eq!(
        validate_runner_bundle_id("com.example.WDA-Runner.xctrunner"),
        Ok(())
    );
    for timeout in [
        Duration::ZERO,
        MAX_STARTUP_TIMEOUT + Duration::from_nanos(1),
    ] {
        assert_eq!(
            OwnedWdaRunner::start(usb.clone(), "com.example.xctrunner", timeout, || true)
                .await
                .err(),
            Some(RunnerError::InvalidTimeout)
        );
    }
}

#[tokio::test]
async fn lost_owner_refuses_startup_before_device_access() {
    assert!(matches!(
        OwnedWdaRunner::start(
            PinnedUsb::new(HardwareId::new("fixture-device").unwrap()),
            "com.example.xctrunner",
            Duration::from_secs(1),
            || false,
        )
        .await,
        Err(RunnerError::OwnershipLost)
    ));
}

#[tokio::test(start_paused = true)]
async fn plan_start_diagnostic_tracks_callbacks_without_signalling_readiness() {
    let (phase, receiver) = watch::channel(PlanState::starting());
    let initial_deadline = deadline();
    let mut listener = PlanListener {
        phase,
        initial_deadline,
    };
    let check = |expected: &str| {
        assert!(!receiver.has_changed().unwrap());
        let state = *receiver.borrow();
        assert_eq!(
            effective_startup_deadline(state, initial_deadline),
            initial_deadline
        );
        let mut output = Vec::new();
        assert_eq!(
            startup_timeout_error(state, &mut output),
            RunnerError::PlanStartUnproven
        );
        assert_eq!(
            String::from_utf8(output).unwrap(),
            format!("handkited: runner_startup_stage=plan_start_unproven {expected}\n")
        );
    };

    listener
        .log_message("private fixture: runner_ready")
        .await
        .unwrap();
    check("bundle_ready=false runner_ready=false ui_initializing=false");
    listener.test_bundle_ready().await.unwrap();
    check("bundle_ready=true runner_ready=false ui_initializing=false");
    listener
        .did_begin_initializing_for_ui_testing()
        .await
        .unwrap();
    check("bundle_ready=true runner_ready=false ui_initializing=true");
    listener
        .test_runner_ready_with_capabilities()
        .await
        .unwrap();
    listener.test_bundle_ready().await.unwrap();
    check("bundle_ready=true runner_ready=true ui_initializing=true");
}

#[tokio::test(start_paused = true)]
async fn plan_start_diagnostic_requires_a_closed_progress_channel() {
    let (phase, receiver) = watch::channel(PlanState::starting());
    let mut listener = PlanListener {
        phase,
        initial_deadline: deadline(),
    };
    listener.test_bundle_ready().await.unwrap();
    let mut diagnostic = Vec::new();
    assert_eq!(
        wait_startup_deadline(receiver.clone(), listener.initial_deadline, &mut diagnostic).await,
        RunnerError::PlanStartUnproven
    );
    assert!(!diagnostic.is_empty());
    let mut output = Vec::new();
    report_startup_failure(&receiver, &diagnostic, &mut output);
    assert!(output.is_empty());
    drop(listener);
    report_startup_failure(&receiver, &diagnostic, &mut output);
    assert_eq!(output, diagnostic);
}

#[tokio::test(start_paused = true)]
async fn plan_start_diagnostic_ignores_progress_at_or_after_expiry() {
    for late in [Duration::ZERO, Duration::from_millis(1)] {
        let (phase, receiver) = watch::channel(PlanState::starting());
        let initial_deadline = deadline();
        let mut listener = PlanListener {
            phase,
            initial_deadline,
        };
        tokio::time::advance(initial_deadline - Instant::now() + late).await;
        // Deliver progress before polling the timeout future.
        listener.test_bundle_ready().await.unwrap();
        listener
            .test_runner_ready_with_capabilities()
            .await
            .unwrap();
        listener
            .did_begin_initializing_for_ui_testing()
            .await
            .unwrap();
        listener.did_begin_executing_test_plan().await.unwrap();
        assert!(!receiver.has_changed().unwrap());
        let mut output = Vec::new();
        assert_eq!(
            wait_startup_deadline(receiver, initial_deadline, &mut output).await,
            RunnerError::PlanStartUnproven
        );
        assert_eq!(output, b"handkited: runner_startup_stage=plan_start_unproven bundle_ready=false runner_ready=false ui_initializing=false\n");
    }
}

#[tokio::test(start_paused = true)]
async fn plan_start_diagnostic_honors_only_the_original_authorization_extension() {
    for completed in [false, true] {
        let (phase, receiver) = watch::channel(PlanState::starting());
        let initial_deadline = deadline();
        let mut listener = PlanListener {
            phase,
            initial_deadline,
        };
        let expires = Instant::now() + AUTHORIZATION_WINDOW;
        listener
            .log_debug_message("entering wait loop for enabling automation mode")
            .await
            .unwrap();
        tokio::time::advance(initial_deadline - Instant::now()).await;
        listener.test_bundle_ready().await.unwrap();
        if completed {
            listener
                .log_debug_message("cleaning up enabling automation mode")
                .await
                .unwrap();
        }
        let before = *receiver.borrow();
        assert!(before.callbacks.bundle_ready);
        assert_eq!(before.authorization_deadline, Some(expires));
        tokio::time::advance(expires - Instant::now()).await;
        listener
            .test_runner_ready_with_capabilities()
            .await
            .unwrap();
        listener
            .log_debug_message(if completed {
                "entering wait loop for enabling automation mode"
            } else {
                "cleaning up enabling automation mode"
            })
            .await
            .unwrap();
        listener.did_begin_executing_test_plan().await.unwrap();
        assert!(*receiver.borrow() == before);
        assert_eq!(
            startup_timeout_error(*receiver.borrow(), std::io::sink()),
            if completed {
                RunnerError::PlanStartUnproven
            } else {
                RunnerError::AuthorizationRequired
            }
        );
    }
}

#[tokio::test(start_paused = true)]
async fn plan_start_diagnostic_preserves_other_startup_outcomes() {
    let (phase, receiver) = watch::channel(PlanState::starting());
    let mut listener = PlanListener {
        phase,
        initial_deadline: deadline(),
    };
    let check = |expected| {
        let mut output = Vec::new();
        assert_eq!(
            startup_timeout_error(*receiver.borrow(), &mut output),
            expected
        );
        assert!(output.is_empty());
    };

    listener.test_bundle_ready().await.unwrap();
    listener
        .log_debug_message("entering wait loop for enabling automation mode")
        .await
        .unwrap();
    check(RunnerError::AuthorizationRequired);
    listener.did_begin_executing_test_plan().await.unwrap();
    check(RunnerError::StartupTimedOut);
    listener.fail(RunnerError::PairingRequired);
    check(RunnerError::PairingRequired);
}

#[tokio::test(start_paused = true)]
async fn stale_ready_endpoint_cannot_replace_this_launchs_plan_callback() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let probes = AtomicUsize::new(0);
    let result = OwnedWdaRunner::start_task(
        |mut listener| {
            let dropped = dropped.clone();
            async move {
                let _guard = OnDrop(dropped);
                // Neither of these upstream callbacks establishes a begun plan.
                listener.test_bundle_ready().await.unwrap();
                listener
                    .test_runner_ready_with_capabilities()
                    .await
                    .unwrap();
                pending().await
            }
        },
        || {
            probes.fetch_add(1, Ordering::SeqCst);
            async { ready() }
        },
        deadline(),
    )
    .await;
    assert_eq!(result.err(), Some(RunnerError::PlanStartUnproven));
    assert_eq!(probes.load(Ordering::SeqCst), 0);
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn automation_wait_is_bounded_and_done_does_not_establish_plan() {
    for done in [false, true] {
        let dropped = Arc::new(AtomicUsize::new(0));
        let probes = AtomicUsize::new(0);
        let started = Instant::now();
        let expires = started + AUTHORIZATION_WINDOW;
        let result = OwnedWdaRunner::start_task(
            |mut listener| {
                let dropped = dropped.clone();
                async move {
                    let _guard = OnDrop(dropped);
                    listener
                        .log_debug_message("entering wait loop for enabling automation mode")
                        .await
                        .unwrap();
                    if done {
                        listener
                            .log_debug_message("cleaning up enabling automation mode")
                            .await
                            .unwrap();
                    }
                    pending().await
                }
            },
            || {
                probes.fetch_add(1, Ordering::SeqCst);
                async { ready() }
            },
            deadline(),
        )
        .await;
        assert_eq!(
            result.err(),
            Some(if done {
                RunnerError::PlanStartUnproven
            } else {
                RunnerError::AuthorizationRequired
            })
        );
        assert_eq!(Instant::now(), expires);
        assert_eq!(probes.load(Ordering::SeqCst), 0);
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn explicit_startup_failures_are_terminal_and_hide_raw_messages() {
    for mode in 0..3 {
        let dropped = Arc::new(AtomicUsize::new(0));
        let probes = AtomicUsize::new(0);
        let result = OwnedWdaRunner::start_task(
            |mut listener| {
                let dropped = dropped.clone();
                async move {
                    let _guard = OnDrop(dropped);
                    if mode == 2 {
                        let _ = listener
                            .did_fail_to_bootstrap("sensitive-fixture-token")
                            .await;
                    } else if mode == 1 {
                        listener
                            .log_debug_message(
                                "Failed to initialize for UI testing: sensitive-fixture-token",
                            )
                            .await
                            .unwrap();
                    } else {
                        listener
                            .initialization_for_ui_testing_did_fail("sensitive-fixture-token")
                            .await
                            .unwrap();
                    }
                    listener.did_begin_executing_test_plan().await.unwrap();
                    pending().await
                }
            },
            || {
                probes.fetch_add(1, Ordering::SeqCst);
                async { ready() }
            },
            deadline(),
        )
        .await;
        let error = result.err().unwrap();
        assert_eq!(
            error,
            if mode == 2 {
                RunnerError::BootstrapFailed
            } else {
                RunnerError::InitializationFailed
            }
        );
        assert!(!format!("{error:?}").contains("sensitive-fixture-token"));
        assert_eq!(probes.load(Ordering::SeqCst), 0);
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn task_exit_preserves_failure_after_automation_wait() {
    for failure in [
        None,
        Some(RunnerError::RunnerFailed),
        Some(RunnerError::LookupTimedOut),
    ] {
        let probes = AtomicUsize::new(0);
        let result = OwnedWdaRunner::start_task(
            |mut listener| async move {
                listener
                    .log_debug_message("entering wait loop for enabling automation mode")
                    .await
                    .unwrap();
                failure.map_or(Ok(()), Err)
            },
            || {
                probes.fetch_add(1, Ordering::SeqCst);
                async { ready() }
            },
            deadline(),
        )
        .await;
        assert_eq!(
            result.err(),
            Some(failure.unwrap_or(RunnerError::RunnerExited))
        );
        assert_eq!(probes.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn automation_initialization_failures_are_distinct_from_wait_timeouts() {
    for mode in 0..4 {
        let probes = AtomicUsize::new(0);
        let result = OwnedWdaRunner::start_task(
            move |mut listener| async move {
                match mode {
                    0 => listener
                        .log_debug_message(
                            "Failed to initialize for UI testing: Error Domain=com.apple.LocalAuthentication Code=-4",
                        )
                        .await
                        .unwrap(),
                    1 => listener
                        .initialization_for_ui_testing_did_fail(
                            "Timed out while enabling automation mode",
                        )
                        .await
                        .unwrap(),
                    2 => {
                        listener
                            .log_debug_message("entering wait loop for enabling automation mode")
                            .await
                            .unwrap();
                        listener
                            .initialization_for_ui_testing_did_fail("opaque archive")
                            .await
                            .unwrap();
                    }
                    _ => listener
                        .log_message(
                            "Failed to initialize for UI testing: Error Domain=com.apple.LocalAuthentication Code=-2",
                        )
                        .await
                        .unwrap(),
                }
                pending().await
            },
            || {
                probes.fetch_add(1, Ordering::SeqCst);
                async { ready() }
            },
            deadline(),
        )
        .await;
        assert_eq!(
            result.err(),
            Some(if mode == 1 {
                RunnerError::AuthorizationRequired
            } else {
                RunnerError::AutomationInitializationFailed
            })
        );
        assert_eq!(probes.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn initialization_diagnostic_keeps_native_code_without_private_description() {
    assert_eq!(
        initialization_diagnostic(
            "Failed to initialize for UI testing: Error Domain=com.apple.LocalAuthentication Code=-4 UserInfo={description=sensitive-fixture-token}",
            true,
        ),
        "runner_initialization_failure automation_waiting=true local_authentication=true local_authentication_code=Some(-4)",
    );
    for message in [
        "Error Domain=other Code=-4 sensitive-fixture-token",
        "Error Domain=com.apple.LocalAuthentication Code=-4sensitive-fixture-token",
        "Error Domain=com.apple.LocalAuthentication Code=2147483648 sensitive-fixture-token",
        "sensitive-fixture-token",
    ] {
        let diagnostic = initialization_diagnostic(message, false);
        assert!(!diagnostic.contains("sensitive-fixture-token"));
        assert!(diagnostic.ends_with("local_authentication_code=None"));
    }
}

#[tokio::test]
async fn initialization_failure_during_status_probe_keeps_its_category() {
    let (release, released) = oneshot::channel();
    let mut release = Some(release);
    let result = OwnedWdaRunner::start_task(
        |mut listener| async move {
            listener.did_begin_executing_test_plan().await.unwrap();
            let _ = released.await;
            listener
                .log_debug_message("Failed to initialize for UI testing: sensitive-fixture-token")
                .await
                .unwrap();
            Err(RunnerError::RunnerFailed)
        },
        || {
            release.take().unwrap().send(()).unwrap();
            async {
                tokio::task::yield_now().await;
                ready()
            }
        },
        deadline(),
    )
    .await;
    assert_eq!(result.err(), Some(RunnerError::InitializationFailed));
}

#[tokio::test]
async fn completed_automation_wait_can_reach_a_proven_plan() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let runner = OwnedWdaRunner::start_task(
        |mut listener| {
            let dropped = dropped.clone();
            async move {
                let _guard = OnDrop(dropped);
                listener
                    .log_debug_message("entering wait loop for enabling automation mode")
                    .await
                    .unwrap();
                listener
                    .log_debug_message("cleaning up enabling automation mode")
                    .await
                    .unwrap();
                listener.did_begin_executing_test_plan().await.unwrap();
                pending().await
            }
        },
        || async { ready() },
        deadline(),
    )
    .await
    .unwrap();
    runner
        .abort_and_join_with(|| async { Ok(()) })
        .await
        .unwrap();
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
}

#[test]
fn readiness_requires_http_200_and_boolean_true() {
    assert!(strict_ready(&ready().unwrap()));
    for status in [201, 204, 301, 404, 500, 503] {
        let mut response = ready().unwrap();
        response.status = status;
        assert!(!strict_ready(&response));
    }
    for body in [
        "{}",
        r#"{"ready":true}"#,
        r#"{"value":{"ready":false}}"#,
        r#"{"value":{"ready":"true"}}"#,
        r#"{"value":{"ready":1}}"#,
        r#"{"value":{"ready":null}}"#,
        r#"{"value":{"ready":true,"error":"unknown error"}}"#,
        r#"{"value":{"ready":true,"error":null}}"#,
        r#"{"error":"unknown error","value":{"ready":true}}"#,
        r#"{"value":{"ready":true}} trailing"#,
    ] {
        assert!(!strict_ready(&HttpResponse {
            status: 200,
            body: body.as_bytes().to_vec(),
        }));
    }
}

#[tokio::test(start_paused = true)]
async fn started_plan_polls_until_strict_ready_and_keeps_task_owned() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let probes = AtomicUsize::new(0);
    let runner = OwnedWdaRunner::start_task(
        |listener| live(listener, dropped.clone()),
        || {
            let attempt = probes.fetch_add(1, Ordering::SeqCst);
            async move {
                match attempt {
                    0 => None,
                    1 => Some(HttpResponse {
                        status: 503,
                        body: ready().unwrap().body,
                    }),
                    _ => ready(),
                }
            }
        },
        deadline(),
    )
    .await
    .unwrap();
    assert_eq!(probes.load(Ordering::SeqCst), 3);
    assert!(!runner.is_finished());
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
    runner
        .abort_and_join_with(|| async { Ok(()) })
        .await
        .unwrap();
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn task_exit_before_or_during_probe_prevents_ready() {
    for during_probe in [false, true] {
        for exit in [Ok(()), Err(RunnerError::RunnerFailed)] {
            let (release, released) = oneshot::channel();
            let mut release = Some(release);
            let result = OwnedWdaRunner::start_task(
                move |mut listener| async move {
                    listener.did_begin_executing_test_plan().await.unwrap();
                    if during_probe {
                        let _ = released.await;
                    }
                    exit
                },
                || {
                    if let Some(release) = release.take() {
                        let _ = release.send(());
                    }
                    async {
                        tokio::task::yield_now().await;
                        ready()
                    }
                },
                deadline(),
            )
            .await;
            assert_eq!(
                result.err(),
                Some(exit.err().unwrap_or(RunnerError::RunnerExited))
            );
        }
    }
}

#[tokio::test(start_paused = true)]
async fn task_panic_is_a_fixed_error_and_is_not_joined_twice() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let result = OwnedWdaRunner::start_task(
        |mut listener| {
            let dropped = dropped.clone();
            async move {
                let _guard = OnDrop(dropped);
                listener.did_begin_executing_test_plan().await.unwrap();
                panic!("fixture task exit");
            }
        },
        || async { ready() },
        deadline(),
    )
    .await;
    assert_eq!(result.err(), Some(RunnerError::TaskFailed));
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn finished_plan_prevents_ready_even_while_task_is_alive() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let (finish, finished) = oneshot::channel();
    let mut finish = Some(finish);
    let result = OwnedWdaRunner::start_task(
        |mut listener| {
            let dropped = dropped.clone();
            async move {
                let _guard = OnDrop(dropped);
                listener.did_begin_executing_test_plan().await.unwrap();
                finished.await.unwrap();
                listener.did_finish_executing_test_plan().await.unwrap();
                // Repeated begin callbacks cannot reopen a finished plan.
                listener.did_begin_executing_test_plan().await.unwrap();
                pending().await
            }
        },
        || {
            finish.take().unwrap().send(()).unwrap();
            async {
                tokio::task::yield_now().await;
                ready()
            }
        },
        deadline(),
    )
    .await;
    assert_eq!(result.err(), Some(RunnerError::RunnerExited));
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn blocked_probe_is_cancelled_at_absolute_deadline_and_task_is_joined() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let probe_dropped = Arc::new(AtomicUsize::new(0));
    let expires = deadline();
    let result = OwnedWdaRunner::start_task(
        |listener| live(listener, dropped.clone()),
        || {
            let probe_dropped = probe_dropped.clone();
            async move {
                let _guard = OnDrop(probe_dropped);
                pending::<Option<HttpResponse>>().await
            }
        },
        expires,
    )
    .await;
    assert_eq!(result.err(), Some(RunnerError::StartupTimedOut));
    assert_eq!(Instant::now(), expires);
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    assert_eq!(probe_dropped.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn readiness_at_deadline_is_too_late() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let expires = deadline();
    let result = OwnedWdaRunner::start_task(
        |listener| live(listener, dropped.clone()),
        || async {
            sleep_until(expires).await;
            ready()
        },
        expires,
    )
    .await;
    assert_eq!(result.err(), Some(RunnerError::StartupTimedOut));
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn lookup_is_bounded_and_does_not_reset_startup_deadline() {
    for budget in [Duration::from_secs(2), Duration::from_secs(30)] {
        let dropped = Arc::new(AtomicUsize::new(0));
        let started = Instant::now();
        let result = lookup_before_deadline(
            async {
                let _guard = OnDrop(dropped.clone());
                pending::<Result<(), RunnerError>>().await
            },
            started + budget,
        )
        .await;
        assert_eq!(
            result,
            Err(if budget < LOOKUP_TIMEOUT {
                RunnerError::StartupTimedOut
            } else {
                RunnerError::LookupTimedOut
            })
        );
        assert_eq!(Instant::now() - started, budget.min(LOOKUP_TIMEOUT));
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
    }
    let expires = Instant::now() + Duration::from_secs(5);
    lookup_before_deadline(
        async {
            sleep(Duration::from_secs(4)).await;
            Ok(())
        },
        expires,
    )
    .await
    .unwrap();
    let dropped = Arc::new(AtomicUsize::new(0));
    let result = OwnedWdaRunner::start_task(
        |listener| live(listener, dropped.clone()),
        || async { None },
        expires,
    )
    .await;
    assert_eq!(result.err(), Some(RunnerError::StartupTimedOut));
    assert_eq!(Instant::now(), expires);
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn expired_startup_never_spawns_the_runner() {
    let result = OwnedWdaRunner::start_task(
        |_| {
            panic!("expired startup spawned a task");
            #[allow(unreachable_code)]
            async {
                Ok(())
            }
        },
        || async { ready() },
        Instant::now(),
    )
    .await;
    assert_eq!(result.err(), Some(RunnerError::StartupTimedOut));
}

#[tokio::test(start_paused = true)]
async fn cancelled_startup_aborts_the_task_without_detaching() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let task_dropped = dropped.clone();
    let (probing, probed) = oneshot::channel();
    let mut probing = Some(probing);
    let startup = tokio::spawn(OwnedWdaRunner::start_task(
        |listener| live(listener, task_dropped),
        move || {
            probing.take().unwrap().send(()).unwrap();
            pending::<Option<HttpResponse>>()
        },
        deadline(),
    ));
    probed.await.unwrap();
    startup.abort();
    assert!(startup.await.err().unwrap().is_cancelled());
    tokio::task::yield_now().await;
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn dropping_ready_handle_aborts_the_task() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let runner = OwnedWdaRunner::start_task(
        |listener| live(listener, dropped.clone()),
        || async { ready() },
        deadline(),
    )
    .await
    .unwrap();
    drop(runner);
    tokio::task::yield_now().await;
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn cancelling_abort_and_join_keeps_the_abort_guard() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let runner = OwnedWdaRunner::start_task(
        |listener| live(listener, dropped.clone()),
        || async { ready() },
        deadline(),
    )
    .await
    .unwrap();
    let mut shutdown = Box::pin(runner.abort_and_join_with(|| async { Ok(()) }));
    assert!(futures_util::poll!(shutdown.as_mut()).is_pending());
    drop(shutdown);
    tokio::task::yield_now().await;
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn shutdown_waits_for_delayed_endpoint_refusal_after_host_join() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let runner = OwnedWdaRunner::start_task(
        |listener| live(listener, dropped.clone()),
        || async { ready() },
        deadline(),
    )
    .await
    .unwrap();
    let started = Instant::now();
    let mut probes = 0;
    runner
        .abort_and_join_with(|| {
            assert_eq!(dropped.load(Ordering::SeqCst), 1);
            probes += 1;
            let result = if probes < 3 {
                Err(RunnerError::EndpointBusy)
            } else {
                Ok(())
            };
            async move { result }
        })
        .await
        .unwrap();
    assert_eq!(probes, 3);
    assert_eq!(Instant::now() - started, 2 * POLL_INTERVAL);
}

#[tokio::test]
async fn shutdown_preserves_native_failure_checkpoint() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let runner = OwnedWdaRunner::start_task(
        |listener| live(listener, dropped.clone()),
        || async { ready() },
        deadline(),
    )
    .await
    .unwrap();
    let error = RunnerError::NativeProcess(NativeProcessStep::InventoryPath);
    assert_eq!(
        runner.abort_and_join_with(|| async { Err(error) }).await,
        Err(error)
    );
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn shutdown_refuses_open_unknown_or_unresponsive_endpoint() {
    for case in 0..4 {
        let dropped = Arc::new(AtomicUsize::new(0));
        let runner = OwnedWdaRunner::start_task(
            |listener| live(listener, dropped.clone()),
            || async { ready() },
            deadline(),
        )
        .await
        .unwrap();
        let started = Instant::now();
        let result = runner
            .abort_and_join_with(|| async move {
                match case {
                    0 => Err(RunnerError::EndpointBusy),
                    1 => Err(RunnerError::EndpointUnproven),
                    2 => Err(RunnerError::LookupFailed),
                    3 => pending().await,
                    _ => unreachable!(),
                }
            })
            .await;
        assert_eq!(result, Err(RunnerError::EndpointCleanupUnproven));
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
        assert_eq!(
            Instant::now() - started,
            if case == 0 || case == 3 {
                SHUTDOWN_TIMEOUT
            } else {
                Duration::ZERO
            }
        );
    }
}

#[tokio::test(start_paused = true)]
async fn shutdown_checks_endpoint_even_when_host_task_already_finished() {
    for failed in [false, true] {
        for vacant in [false, true] {
            let (finish, finished) = oneshot::channel();
            let runner = OwnedWdaRunner::start_task(
                |mut listener| async move {
                    listener.did_begin_executing_test_plan().await.unwrap();
                    finished.await.unwrap();
                    if failed {
                        Err(RunnerError::RunnerFailed)
                    } else {
                        Ok(())
                    }
                },
                || async { ready() },
                deadline(),
            )
            .await
            .unwrap();
            finish.send(()).unwrap();
            tokio::task::yield_now().await;
            assert!(runner.is_finished());
            let mut probes = 0;
            let result = runner
                .abort_and_join_with(|| {
                    probes += 1;
                    async move {
                        if vacant {
                            Ok(())
                        } else {
                            Err(RunnerError::EndpointUnproven)
                        }
                    }
                })
                .await;
            assert_eq!(probes, 1);
            assert_eq!(
                result,
                if !vacant {
                    Err(RunnerError::EndpointCleanupUnproven)
                } else if failed {
                    Err(RunnerError::RunnerFailed)
                } else {
                    Ok(())
                }
            );
        }
    }
}

#[tokio::test]
async fn shutdown_without_pinned_endpoint_never_claims_cleanup() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let runner = OwnedWdaRunner::start_task(
        |listener| live(listener, dropped.clone()),
        || async { ready() },
        deadline(),
    )
    .await
    .unwrap();
    assert_eq!(
        runner.abort_and_join().await,
        Err(RunnerError::RunnerStopUnproven)
    );
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
}

#[test]
fn profile_expiry_refuses_only_when_effective_expiry_has_passed() {
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(2_000_000_000);
    let hour = Duration::from_secs(3600);
    let live = ProfileExpiry {
        profile: now + 100 * hour,
        certificate: Some(now + 10 * hour),
    };
    assert_eq!(classify_profile(Some(live), now), Ok(live));
    let certificate_expired = ProfileExpiry {
        certificate: Some(now - hour),
        ..live
    };
    assert_eq!(
        classify_profile(Some(certificate_expired), now),
        Err(RunnerError::ProfileExpired)
    );
    let profile_expired = ProfileExpiry {
        profile: now,
        certificate: None,
    };
    assert_eq!(
        classify_profile(Some(profile_expired), now),
        Err(RunnerError::ProfileExpired)
    );
    assert_eq!(
        classify_profile(None, now),
        Err(RunnerError::ProfileUnavailable)
    );
    assert_eq!(RunnerError::ProfileExpired.to_string(), "ProfileExpired");
}

#[tokio::test]
async fn profile_admission_preserves_errors_before_continuation() {
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(2_000_000_000);
    for error in [
        RunnerError::ProfileUnavailable,
        RunnerError::ProfileExpired,
        RunnerError::OwnershipLost,
    ] {
        let continued = AtomicUsize::new(0);
        let result = lookup_before_deadline(
            async {
                admit_profile(Err(error), now)?;
                continued.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
            deadline(),
        )
        .await;
        assert_eq!(result, Err(error));
        assert_eq!(continued.load(Ordering::SeqCst), 0);
    }
    let expiry = ProfileExpiry {
        profile: now + Duration::from_secs(10 * 86_400),
        certificate: None,
    };
    let continued = AtomicUsize::new(0);
    let result = lookup_before_deadline(
        async {
            let admitted = admit_profile(Ok(expiry), now)?;
            continued.fetch_add(1, Ordering::SeqCst);
            Ok(admitted)
        },
        deadline(),
    )
    .await;
    assert_eq!(result, Ok(expiry));
    assert_eq!(continued.load(Ordering::SeqCst), 1);
}

#[test]
#[ignore = "requires the owner's locked test device and exclusive device handoff"]
fn live_locked_profile_probe() {
    assert!(
        std::env::var("HANDKITE_LIVE_PROFILE_PROBE").as_deref() == Ok("1"),
        "profile_probe_opt_in"
    );
    let layout =
        crate::service_layout::ServiceLayout::current_account().expect("profile_probe_layout");
    let config =
        crate::install_config::load_protected_config(&layout).expect("profile_probe_config");
    let runner_id = config
        .selected_wda_runner_bundle_id()
        .expect("profile_probe_runner");
    let usb = crate::usb::PinnedUsb::new(config.binding().usb_id.clone());
    let deadline = Instant::now() + Duration::from_secs(20);
    assert_eq!(
        crate::native_lock::query_until(&config.binding().usb_id, deadline.into_std()).state,
        handkite_core::protocol::LockState::Locked,
        "profile_probe_before"
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("profile_probe_runtime");
    let started = Instant::now();
    let result = runtime.block_on(async {
        timeout_at(deadline, async {
            let provider = usb
                .provider()
                .await
                .map_err(|_| RunnerError::ProfileUnavailable)?;
            runner_profile(&*provider, runner_id, deadline).await
        })
        .await
        .unwrap_or(Err(RunnerError::ProfileUnavailable))
    });
    let profile_ms = started.elapsed().as_millis();
    let label = match &result {
        Ok(_) => "available",
        Err(RunnerError::ProfileExpired) => "ProfileExpired",
        Err(RunnerError::ProfileUnavailable) => "ProfileUnavailable",
        _ => panic!("profile_probe_unexpected_error"),
    };
    let admission = admit_profile(result, SystemTime::now());
    assert_eq!(admission.is_ok(), label == "available");
    assert_eq!(
        crate::native_lock::query_until(&config.binding().usb_id, deadline.into_std()).state,
        handkite_core::protocol::LockState::Locked,
        "profile_probe_after"
    );
    let after =
        crate::install_config::load_protected_config(&layout).expect("profile_probe_config_after");
    assert!(
        config.binding().usb_id == after.binding().usb_id,
        "profile_probe_device_changed"
    );
    assert!(
        config.binding().key == after.binding().key,
        "profile_probe_key_changed"
    );
    assert!(
        config.selected_wda_runner_bundle_id() == after.selected_wda_runner_bundle_id(),
        "profile_probe_runner_changed"
    );
    println!(
        "profile_probe={label} admission={} native_before=locked native_after=locked profile_ms={profile_ms}",
        if admission.is_ok() {
            "accepted"
        } else {
            "refused"
        }
    );
}
