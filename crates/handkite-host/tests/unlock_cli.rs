use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Config(PathBuf);

impl Config {
    fn new(key: &str) -> Self {
        Self::with_backend(key, Some("wda"))
    }

    fn with_backend(key: &str, backend: Option<&str>) -> Self {
        let path = std::env::temp_dir().join(format!(
            "handkite-unlock-config-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        let mut data = serde_json::json!({"device_key":key, "usb_id":"fixture-usb"});
        if let Some(backend) = backend {
            data["backend"] = backend.into();
        }
        write!(file, "{data}").unwrap();
        Self(path)
    }

    fn run(&self, extra: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_handkite-unlock-once"))
            .arg("--config")
            .arg(&self.0)
            .args(extra)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }
}

impl Drop for Config {
    fn drop(&mut self) {
        fs::remove_file(&self.0).unwrap();
    }
}

#[test]
fn caller_state_directory_is_rejected_before_pin_input() {
    let config = Config::new("iphone");
    for extra in [
        vec!["--state-dir", "/unused/fresh-state"],
        vec![
            "--state-dir",
            "/unused/fresh-state",
            "--supervised-visibility-fallback",
        ],
        vec!["--state-dir=/unused/fresh-state"],
    ] {
        let output = config.run(&extra);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert_eq!(
            String::from_utf8(output.stderr).unwrap(),
            "handkite-unlock-once: invalid_arguments\n"
        );
    }
}

#[test]
fn owned_session_flags_refuse_before_config_state_or_input() {
    for extra in [
        vec!["--owned-wda-session"],
        vec!["--owned-wda-session", "--temporary-idle-settings"],
        vec!["--owned-wda-session", "--supervised-visibility-fallback"],
        vec![
            "--owned-wda-session",
            "--temporary-idle-settings",
            "--supervised-visibility-fallback",
            "--owned-wda-session",
        ],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_handkite-unlock-once"))
            .args(["--config", "/unused/missing-owned-session-config"])
            .args(extra)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert_eq!(
            String::from_utf8(output.stderr).unwrap(),
            "handkite-unlock-once: invalid_arguments\n"
        );
    }
}

#[test]
fn owned_session_requires_fixed_protected_config_before_stdin_or_device_work() {
    let config = Config::new("iphone");
    let output = config.run(&[
        "--owned-wda-session",
        "--temporary-idle-settings",
        "--supervised-visibility-fallback",
    ]);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "handkite-unlock-once: unlock_idle=refused reason=protected_config_required\n"
    );
}

#[test]
fn native_and_unspecified_backends_refuse_legacy_input_before_state_access() {
    for backend in [None, Some("native")] {
        let output = Config::with_backend("phone", backend).run(&[]);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert_eq!(
            output.stderr,
            b"handkite-unlock-once: this command requires backend wda\n"
        );
    }
}

#[test]
fn alternate_device_keys_are_rejected_before_state_or_pin_input() {
    for key in ["iphone", "iphone-15-pro", "other"] {
        let config = Config::new(key);
        for extra in [vec![], vec!["--supervised-visibility-fallback"]] {
            let output = config.run(&extra);
            assert!(!output.status.success());
            assert!(output.stdout.is_empty());
            assert_eq!(
                String::from_utf8(output.stderr).unwrap(),
                "handkite-unlock-once: PIN entry requires the selected device key phone\n"
            );
        }
    }
}

#[test]
fn selected_device_key_reaches_the_existing_gate_without_pin_input() {
    let config = Config::new("phone");
    let output = config.run(&[]);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(!error.contains("selected device key"));
}

#[test]
fn stop_receipt_modes_reject_action_and_path_overrides_before_state_access() {
    for mode in ["--stop-state-snapshot", "--check-stop-state"] {
        let output = Command::new(env!("CARGO_BIN_EXE_handkite-unlock-once"))
            .args([mode, "--config", "/unused/config"])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert_eq!(output.stderr, b"handkite-unlock-once: invalid_arguments\n");
    }
}

#[test]
fn stop_receipt_check_rejects_pipe_before_state_or_pin_access() {
    let output = Command::new(env!("CARGO_BIN_EXE_handkite-unlock-once"))
        .arg("--check-stop-state")
        .stdin(Stdio::piped())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert_eq!(
        output.stderr,
        b"handkite-unlock-once: stop_snapshot_invalid\n"
    );
}
