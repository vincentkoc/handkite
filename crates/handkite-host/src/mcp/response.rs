use super::MAX_RESPONSE;
use crate::wire::{Reply, WireImageObservation, WireObservation};
use handkite_core::protocol::ImageFormat;
use serde_json::{Value, json};
use std::io;

pub(super) fn exchange_reply<F>(request: Value, exchange: &mut F) -> Result<Reply, ()>
where
    F: FnMut(&[u8]) -> io::Result<Vec<u8>>,
{
    let request = serde_json::to_vec(&request).map_err(|_| ())?;
    let bytes = {
        let _timing = crate::timing::Span::new("mcp_service_exchange");
        exchange(&request).map_err(|_| ())?
    };
    if bytes.len() > MAX_RESPONSE {
        return Err(());
    }
    let _timing = crate::timing::Span::new("mcp_service_decode");
    serde_json::from_slice(&bytes).map_err(|_| ())
}

pub(super) fn read_only(payload: &mut Value) {
    payload["backend"] = json!("native");
    payload["revision_scope"] = json!("read_only");
    payload["allowed_actions"] = json!([]);
}

pub(super) fn native_read(reply: &Reply) -> bool {
    use crate::host_config::Backend;
    use handkite_core::protocol::LockState;
    let (source, state) = match reply {
        Reply::Status { status } => (status.backend, &status.state),
        Reply::ObservedTree { status, .. } if status.state.foreground_app.is_some() => {
            (status.backend, &status.state)
        }
        Reply::Observed { observation }
        | Reply::ObservedOutline {
            observation,
            navigation_only: false,
        } if observation.effect_updates.is_empty()
            && observation.state.foreground_app.is_some() =>
        {
            (observation.backend, &observation.state)
        }
        Reply::ObservedImage { observation } => {
            return observation.backend == Some(Backend::Native)
                && observation.effect_updates.is_empty();
        }
        _ => return false,
    };
    source == Some(Backend::Native)
        && !state.wda_ready
        && state.lock == LockState::Uncertain
        && state.foreground_app.as_deref() != Some("com.apple.springboard")
}

pub(super) fn metadata(observation: &WireObservation) -> Value {
    let mut metadata = json!({"device": observation.device, "revision": observation.revision,
        "window": observation.window, "state": observation.state});
    if observation.backend == Some(crate::host_config::Backend::Native) {
        read_only(&mut metadata);
    }
    if !observation.effect_updates.is_empty() {
        metadata["effect_updates"] = json!(observation.effect_updates);
    }
    metadata
}

pub(super) fn image_metadata(observation: &WireImageObservation) -> Value {
    let mut metadata = json!({"device":observation.device,"window":observation.window});
    if observation.backend == Some(crate::host_config::Backend::Native) {
        read_only(&mut metadata);
    }
    if !observation.effect_updates.is_empty() {
        metadata["effect_updates"] = json!(observation.effect_updates);
    }
    metadata
}

pub(super) fn image_content(observation: WireImageObservation) -> Vec<Value> {
    let mut payload = json!({"metadata":image_metadata(&observation),"capture_kind":"image_only",
        "tree":{"included":false,"reason":"not_captured"}});
    if observation.backend == Some(crate::host_config::Backend::Native) {
        payload["tree"]["reason"] = json!("omitted");
    }
    finish_observation_content(
        payload,
        observation.screenshot_format,
        observation.screenshot_base64,
        true,
    )
}

pub(super) fn navigation_content(
    observation: WireObservation,
    reason: &str,
    image: bool,
) -> Vec<Value> {
    let mut meta = metadata(&observation);
    meta["revision_scope"] = json!("navigation");
    let payload = json!({"metadata":meta,"revision":observation.revision,
        "capture_kind":"image_only","revision_scope":"navigation",
        "allowed_actions":["home","launch_app"],
        "tree":{"included":false,"reason":reason},"target_actionable":false});
    finish_observation_content(
        payload,
        observation.screenshot_format,
        observation.screenshot_base64,
        image,
    )
}

pub(super) fn text_result(value: Value) -> Value {
    json!({"content": [{"type": "text", "text": value.to_string()}]})
}

pub(super) fn with_service_code(mut result: Value, code: &str) -> Value {
    if matches!(
        code,
        "Busy"
            | "BackendMismatch"
            | "NativeSessionLost"
            | "NativeReplyInvalid"
            | "NativeAppNotForeground"
            | "NativeObservationUnavailable"
            | "NativeReadOnly"
            | "NativeRunnerUpdateRequired"
            | "Randomness"
            | "DeviceMismatch"
            | "StaleObservation"
            | "InvalidObservationWindow"
            | "RevisionExhausted"
            | "Adapter"
            | "Poisoned"
            | "InvalidOwner"
            | "InvalidLease"
            | "StaleRevision"
            | "ViewChanged"
            | "LockedAction"
            | "PacingUnsupported"
    ) || handkite_core::controller::AdapterDiagnostic::ALL
        .iter()
        .any(|diagnostic| diagnostic.code() == code)
    {
        result["structuredContent"] = json!({"code":code});
    }
    result
}

pub(super) fn project_payload(
    observation: &mut WireObservation,
    format: super::presentation::TreeFormat,
) -> Value {
    use super::presentation::TreeFormat;
    let _timing = crate::timing::Span::new("mcp_tree_projection");
    let metadata = metadata(observation);
    let original = std::mem::take(&mut observation.accessibility_tree);
    match format {
        TreeFormat::Omit => json!({"metadata":metadata,"capture_kind":"paired",
            "tree":{"included":false,"reason":"requested"}}),
        TreeFormat::Elements => {
            json!({"metadata":metadata,"tree_format":"elements","elements":[],"actionable":false})
        }
        TreeFormat::Full => json!({"metadata":metadata,"accessibility_tree":original}),
        TreeFormat::Compact => {
            let (tree, format, reason) = match super::compact::project(&original) {
                Ok(tree) => (tree, "compact", "requested"),
                Err(reason) => (original, "full", reason.reason()),
            };
            json!({"metadata":metadata,"accessibility_tree":tree,"tree_format":format,
                "tree_format_version":1,"tree_format_reason":reason})
        }
        TreeFormat::Outline => match super::outline::project(&original) {
            Ok(outline) => json!({"metadata":metadata,"accessibility_tree":outline.text,
                "tree_format":"outline","tree_format_version":1,"tree_format_reason":"requested",
                "tree_lossy":true,"tree_omissions":{"invisible_nodes":outline.invisible_nodes,"empty_wrappers":outline.empty_wrappers}}),
            Err(reason) => {
                json!({"metadata":metadata,"accessibility_tree":original,"tree_format":"full",
                "tree_format_version":1,"tree_format_reason":reason.reason()})
            }
        },
    }
}

pub(super) fn finish_observation_content(
    mut payload: Value,
    format: ImageFormat,
    image: String,
    include_image: bool,
) -> Vec<Value> {
    if payload["metadata"]["backend"] == "native" {
        read_only(&mut payload);
    }
    if !include_image && payload.get("image").is_none() {
        payload["image"] = json!({"included":false,"reason":"requested"});
    }
    let mut content = vec![json!({"type":"text", "text":payload.to_string()})];
    if include_image {
        let mime = match format {
            ImageFormat::Png => "image/png",
            ImageFormat::Jpeg => "image/jpeg",
        };
        content.push(json!({"type":"image", "data":image, "mimeType":mime}));
    }
    content
}
