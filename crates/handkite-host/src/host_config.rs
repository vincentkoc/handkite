use crate::wda_bundle::validate_runner_bundle_id;
use handkite_core::protocol::{DeviceBinding, DeviceKey, HardwareId};
use serde::{Deserialize, Deserializer};
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

pub(super) const MAX_CONFIG_BYTES: u64 = 4096;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    #[default]
    Native,
    Wda,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    device_key: DeviceKey,
    usb_id: String,
    #[serde(default)]
    backend: Backend,
    #[serde(default, deserialize_with = "deserialize_app_id")]
    runner_bundle_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_app_id")]
    target_bundle_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_runner_bundle_id")]
    wda_runner_bundle_id: Option<String>,
}

fn deserialize_app_id<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let id = String::deserialize(deserializer)?;
    if id.len() > 200
        || !id.contains('.')
        || id.eq_ignore_ascii_case("com.apple")
        || id.to_ascii_lowercase().starts_with("com.apple.")
        || !id.split('.').all(|part| {
            !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return Err(serde::de::Error::custom("invalid application identifier"));
    }
    Ok(Some(id))
}

fn deserialize_runner_bundle_id<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let bundle_id = String::deserialize(deserializer)?;
    validate_runner_bundle_id(&bundle_id).map_err(serde::de::Error::custom)?;
    Ok(Some(bundle_id))
}

/// Parsed configuration. Device identity and runner ID belong to the private host.
/// This value intentionally has no logging or serialization implementation.
pub struct HostConfig {
    binding: DeviceBinding,
    backend: Backend,
    native: Option<NativeTarget>,
    wda_runner_bundle_id: Option<String>,
}

/// An explicit pair of non-system app identifiers from the protected config.
#[derive(Clone, Eq, PartialEq)]
pub struct NativeTarget {
    pub(crate) runner: String,
    pub(crate) app: String,
}

impl HostConfig {
    pub fn binding(&self) -> &DeviceBinding {
        &self.binding
    }

    pub fn backend(&self) -> Backend {
        self.backend
    }

    pub fn native_target(&self) -> Result<&NativeTarget, &'static str> {
        self.native.as_ref().ok_or(
            "Handkite Runner requires runner_bundle_id and target_bundle_id in the protected config",
        )
    }

    pub fn check_service_runner(&self) -> Result<(), &'static str> {
        match self.backend {
            Backend::Native => self.native_target().map(|_| ()),
            Backend::Wda if self.wda_runner_bundle_id.is_some() => Ok(()),
            Backend::Wda => Err("owned WDA requires wda_runner_bundle_id in the protected config"),
        }
    }

    pub(crate) fn same_native_binding(
        &self,
        binding: &DeviceBinding,
        target: &NativeTarget,
    ) -> bool {
        self.backend == Backend::Native
            && self.native.as_ref() == Some(target)
            && self.binding.key == binding.key
            && self.binding.usb_id == binding.usb_id
    }

    /// The exact configured runner ID, if present; not proof it is installed.
    pub fn wda_runner_bundle_id(&self) -> Option<&str> {
        self.wda_runner_bundle_id.as_deref()
    }

    /// A saved compatibility ID alone never selects the WDA backend.
    pub fn selected_wda_runner_bundle_id(&self) -> Option<&str> {
        match self.backend {
            Backend::Wda => self.wda_runner_bundle_id(),
            Backend::Native => None,
        }
    }

    pub(super) fn into_binding(self) -> DeviceBinding {
        self.binding
    }
}

pub fn load(path: &Path) -> Result<DeviceBinding, &'static str> {
    load_config(path).map(HostConfig::into_binding)
}

/// WDA-only diagnostics must reject the default before they open USB.
pub fn load_wda(path: &Path) -> Result<DeviceBinding, &'static str> {
    let config = load_config(path)?;
    if config.backend() != Backend::Wda {
        return Err("this command requires backend wda");
    }
    Ok(config.into_binding())
}

pub fn load_config(path: &Path) -> Result<HostConfig, &'static str> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|_| "configuration unavailable")?;
    let metadata = file.metadata().map_err(|_| "configuration unavailable")?;
    if !metadata.file_type().is_file()
        || metadata.permissions().mode() & 0o777 != 0o600
        || metadata.len() > MAX_CONFIG_BYTES
    {
        return Err("configuration must be a regular mode-0600 file under 4 KiB");
    }
    let mut bytes = Vec::new();
    file.by_ref()
        .take(MAX_CONFIG_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "configuration unreadable")?;
    parse(&bytes)
}

pub(super) fn parse(bytes: &[u8]) -> Result<HostConfig, &'static str> {
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err("configuration exceeds 4 KiB");
    }
    let config: ConfigFile =
        serde_json::from_slice(bytes).map_err(|_| "configuration is invalid")?;
    let usb_id = HardwareId::new(config.usb_id).map_err(|_| "device identity is invalid")?;
    let native = match (config.runner_bundle_id, config.target_bundle_id) {
        (None, None) => None,
        (Some(runner), Some(app)) => {
            let root = runner
                .strip_suffix(".Tests.xctrunner")
                .filter(|root| root.contains('.'))
                .ok_or("invalid Handkite Runner bundle ID")?;
            if app.to_ascii_lowercase().ends_with(".xctrunner")
                || app.eq_ignore_ascii_case(&format!("{root}.Tests"))
                || app.eq_ignore_ascii_case(&format!("{root}.Fixture"))
                || config.wda_runner_bundle_id.as_ref().is_some_and(|id| {
                    id.eq_ignore_ascii_case(&runner) || id.eq_ignore_ascii_case(&app)
                })
            {
                return Err("choose distinct runner and target apps");
            }
            Some(NativeTarget { runner, app })
        }
        _ => return Err("configure runner_bundle_id and target_bundle_id together"),
    };
    Ok(HostConfig {
        binding: DeviceBinding {
            key: config.device_key,
            usb_id,
        },
        backend: config.backend,
        native,
        wda_runner_bundle_id: config.wda_runner_bundle_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_is_default_even_for_legacy_configs_and_never_borrows_wda() {
        let mut file = serde_json::json!({
            "device_key":"phone", "usb_id":"test-device",
            "wda_runner_bundle_id":"org.example.Legacy.xctrunner"
        });
        let read = |file: &serde_json::Value| parse(&serde_json::to_vec(file).unwrap()).unwrap();
        let legacy = read(&file);
        assert_eq!(legacy.backend(), Backend::Native);
        assert_eq!(legacy.selected_wda_runner_bundle_id(), None);
        assert!(legacy.check_service_runner().is_err());
        file["runner_bundle_id"] = "org.example.Kite.Tests.xctrunner".into();
        file["target_bundle_id"] = "org.example.Sample".into();
        let config = read(&file);
        assert_eq!(config.backend(), Backend::Native);
        config.check_service_runner().unwrap();
        assert_eq!(
            config.native_target().unwrap().runner,
            "org.example.Kite.Tests.xctrunner"
        );
        assert_eq!(config.native_target().unwrap().app, "org.example.Sample");
        file["backend"] = "wda".into();
        assert_eq!(read(&file).backend(), Backend::Wda);
        assert_eq!(
            read(&file).selected_wda_runner_bundle_id(),
            Some("org.example.Legacy.xctrunner")
        );
        read(&file).check_service_runner().unwrap();
        file.as_object_mut().unwrap().remove("wda_runner_bundle_id");
        assert!(read(&file).check_service_runner().is_err());
    }

    #[test]
    fn wda_diagnostics_require_explicit_backend_selection() {
        use std::io::Write;
        for (setting, selected) in [
            ("", false),
            (r#","backend":"native""#, false),
            (r#","backend":"wda""#, true),
        ] {
            let mut file = tempfile::NamedTempFile::new().unwrap();
            write!(
                file,
                r#"{{"device_key":"phone","usb_id":"test-device"{setting}}}"#
            )
            .unwrap();
            assert!(load(file.path()).is_ok());
            assert_eq!(load_wda(file.path()).is_ok(), selected);
        }
    }

    #[test]
    fn reject_partial_unsafe_or_ambiguous_native_configuration() {
        let file = serde_json::json!({
            "device_key":"phone", "usb_id":"test-device", "backend":"native",
            "runner_bundle_id":"org.example.Kite.Tests.xctrunner",
            "target_bundle_id":"org.example.Sample"
        });
        for (name, value) in [
            ("backend", "auto"),
            ("backend", "WDA"),
            ("runner_bundle_id", "org.example.Legacy.xctrunner"),
            ("runner_bundle_id", "org.Tests.xctrunner"),
            ("runner_bundle_id", "com.apple.Test.Tests.xctrunner"),
            ("wda_runner_bundle_id", "org.example.Kite.Tests.xctrunner"),
            ("target_bundle_id", "com.Apple.Example"),
            ("target_bundle_id", "org.example.Kite.Fixture"),
            ("target_bundle_id", "org.example.Kite.Tests"),
            ("target_bundle_id", "org.example.Runner.xctrunner"),
            ("target_bundle_id", "org.example.*"),
            ("target_bundle_id", "org..Sample"),
            ("target_bundle_id", "org.example.Sample/"),
            ("target_bundle_id", &format!("org.{}", "x".repeat(197))),
        ] {
            let mut bad = file.clone();
            bad[name] = value.into();
            assert!(parse(&serde_json::to_vec(&bad).unwrap()).is_err());
        }
        for name in ["runner_bundle_id", "target_bundle_id"] {
            let mut bad = file.clone();
            bad.as_object_mut().unwrap().remove(name);
            assert!(parse(&serde_json::to_vec(&bad).unwrap()).is_err());
            bad[name] = serde_json::Value::Null;
            assert!(parse(&serde_json::to_vec(&bad).unwrap()).is_err());
        }
    }

    #[test]
    fn config_fields_are_bounded_and_pinned() {
        let valid: ConfigFile =
            serde_json::from_str(r#"{"device_key":"iphone","usb_id":"test-device"}"#).unwrap();
        assert_eq!(valid.device_key.as_str(), "iphone");
        assert!(
            serde_json::from_str::<ConfigFile>(
                r#"{"device_key":"../iphone","usb_id":"test-device"}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<ConfigFile>(
                r#"{"device_key":"iphone","usb_id":"test-device","fallback":"ipad"}"#
            )
            .is_err()
        );
    }

    #[test]
    fn runner_id_is_optional_and_retains_the_exact_validated_value() {
        let absent = parse(br#"{"device_key":"phone","usb_id":"test-device"}"#).unwrap();
        assert_eq!(absent.binding().key.as_str(), "phone");
        assert_eq!(absent.wda_runner_bundle_id(), None);
        for bundle_id in [
            "com.example.WDA-Runner.xctrunner".to_owned(),
            "com.example.WDA-Runner.xctrunner.ABCDE12345".to_owned(),
            format!("com.{}.xctrunner", "a".repeat(241)),
        ] {
            let bytes = serde_json::to_vec(&serde_json::json!({
                "device_key": "phone",
                "usb_id": "test-device",
                "wda_runner_bundle_id": bundle_id,
            }))
            .unwrap();
            let config = parse(&bytes).unwrap();
            assert_eq!(config.wda_runner_bundle_id(), Some(bundle_id.as_str()));
            assert_eq!(config.binding().usb_id.as_str(), "test-device");
        }
    }

    #[test]
    fn present_runner_id_requires_one_strict_string_with_fixed_errors() {
        for value in [
            serde_json::Value::Null,
            serde_json::json!(true),
            serde_json::json!(42),
            serde_json::json!([]),
            serde_json::json!({}),
            serde_json::json!(""),
            serde_json::json!("com.example.Runner"),
            serde_json::json!("example.xctrunner"),
            serde_json::json!("com..xctrunner"),
            serde_json::json!("com.example.*.xctrunner"),
            serde_json::json!("com.example/xctrunner"),
            serde_json::json!("com.example.xctrunner "),
            serde_json::json!("com.example.XCTRunner"),
            serde_json::json!("com.example.xctrunner.abcde12345"),
            serde_json::json!("com.example.xctrunner.ABCDE12345.extra"),
            serde_json::json!("com.ex\u{00e4}mple.xctrunner"),
            serde_json::json!(format!("com.{}.xctrunner", "a".repeat(242))),
        ] {
            let bytes = serde_json::to_vec(&serde_json::json!({
                "device_key": "phone",
                "usb_id": "test-device",
                "wda_runner_bundle_id": value,
            }))
            .unwrap();
            assert_eq!(parse(&bytes).err(), Some("configuration is invalid"));
        }
        assert_eq!(
            parse(br#"{"device_key":"phone","usb_id":"test-device","wda_runner_bundle_id":"com.example.xctrunner","wda_runner_bundle_id":"com.example.xctrunner"}"#).err(),
            Some("configuration is invalid")
        );
    }
}
