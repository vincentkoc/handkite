//! Combine one acknowledged tap with the existing incremental target read.
//! Only the controller can supply the effect and the next actionable revision.
use super::{Session, Tool, presentation, response, tool_result};
use handkite_core::controller::TargetEffect;
use handkite_core::protocol::{DeviceKey, ObservedEffect, Revision, TransportReceipt};
use serde_json::{Value, json};
use std::io;

pub(super) struct Pending {
    pub revision: Revision,
    pub image: presentation::ImageMode,
    pub target: String,
    pub receipt: TransportReceipt,
    pub updates: Vec<TargetEffect>,
}

impl Pending {
    pub(super) fn read<F>(
        self,
        session: &mut Session,
        device: &DeviceKey,
        exchange: &mut F,
    ) -> Value
    where
        F: FnMut(&[u8]) -> io::Result<Vec<u8>>,
    {
        let options = presentation::Options {
            targets: true,
            tree_format: presentation::TreeFormat::Elements,
            since_revision: Some(self.revision),
            image: self.image,
            ..Default::default()
        };
        let mut read = tool_result(Tool::Observe, options, device, session, exchange);
        let payload = &mut read["structuredContent"];
        if payload["target_only"] != true
            || payload["revision"]
                .as_u64()
                .is_none_or(|r| r <= self.revision.0)
        {
            // Even a lost read after delivery must preserve the acknowledgement.
            session.target_inventory = None;
            session.presentation.clear();
            let payload = json!({"receipt":self.receipt,"effect":"pending","effect_updates":self.updates,
                "target_actionable":false,"readback":"unavailable"});
            let mut error = response::text_result(payload.clone());
            error["structuredContent"] = payload;
            error["isError"] = json!(true);
            return error;
        }

        let updates = &payload["metadata"]["effect_updates"];
        let effect = self.verdict(updates);
        payload["effect_updates"] = updates.clone();
        payload["receipt"] = json!(self.receipt);
        payload["readback"] = json!("observed");
        payload["effect"] = json!(effect);
        read["content"][0]["text"] = json!(payload.to_string());
        if effect == ObservedEffect::Unconfirmed {
            read["isError"] = json!(true);
        }
        read
    }

    fn verdict(&self, updates: &Value) -> ObservedEffect {
        let mut pending = self
            .updates
            .iter()
            .filter(|u| u.target_id == self.target && u.effect == ObservedEffect::Pending);
        let (Some(ack), None) = (pending.next(), pending.next()) else {
            return ObservedEffect::Unconfirmed;
        };
        let mut matching = updates
            .as_array()
            .into_iter()
            .flatten()
            .filter(|u| u["token"] == ack.token && u["target_id"] == self.target);
        match (matching.next(), matching.next()) {
            (Some(u), None) if u["effect"] == "changed" => ObservedEffect::Changed,
            (Some(u), None) if u["effect"] == "pending" => ObservedEffect::Pending,
            _ => ObservedEffect::Unconfirmed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::{Capabilities, process};
    const ID: &str = "t_0123456789abcdef0123456789abcdef";

    fn update(token: u64, effect: &str) -> Value {
        json!({"token":token,"target_id":ID,"effect":effect,"region":[1,2,3,4]})
    }

    fn run(follow: Option<Value>, accepted: Option<bool>) -> Value {
        let mut session = Session::default();
        session.lease = Some(handkite_core::controller::LeaseId::try_from("1".repeat(32)).unwrap());
        let mut calls = vec![];
        let request = json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{
            "name":"handkite_step","arguments":{"expected_revision":7,"target_id":ID}
        }});
        let reply = process(&request, &DeviceKey::new("phone").unwrap(),
            Capabilities::ObservationNavigationInteraction, &mut session, &mut |bytes| {
                let req: Value = serde_json::from_slice(bytes).unwrap();
                calls.push(req["method"].as_str().unwrap().to_owned());
                let reply = match calls.len() {
                    1 => json!({"type":"element_acted","receipt":{"action_kind":"tap_element","accepted":accepted},
                        "effect":"pending","effect_updates":[update(3,"pending")],"targets":[]}),
                    2 => match &follow {
                        Some(updates) => json!({"type":"observed_targets","targets":[],"observation":{
                            "device":"phone","revision":8,"window":{"started_unix_ms":1,"finished_unix_ms":2},
                            "state":{"foreground_app":"example.app","lock":"unlocked","wda_ready":true},
                            "accessibility_tree":"<AppiumAUT/>","screenshot_format":"png","screenshot_base64":"AQ==",
                            "effect_updates":updates
                        }}),
                        None => return Err(io::Error::other("lost read")),
                    },
                    _ => panic!("unexpected repeat"),
                };
                Ok(serde_json::to_vec(&reply).unwrap())
            }).unwrap();
        if accepted == Some(true) {
            assert_eq!(calls, ["act_element", "observe_targets"]);
        } else {
            assert_eq!(calls, ["act_element"]);
        }
        let result = &reply["result"];
        assert_eq!(
            serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap()).unwrap(),
            result["structuredContent"]
        );
        result.clone()
    }

    #[test]
    fn step_correlates_exact_effect_and_preserves_pending() {
        for verdict in ["changed", "pending", "unconfirmed"] {
            let result = run(
                Some(json!([update(2, "changed"), update(3, verdict)])),
                Some(true),
            );
            assert_eq!(result["structuredContent"]["effect"], verdict);
            assert_eq!(result["structuredContent"]["revision"], 8);
            assert_eq!(result["isError"] == true, verdict == "unconfirmed");
        }
    }

    #[test]
    fn oversized_readback_keeps_the_receipt_and_removes_authority() {
        let mut result = run(Some(json!([update(3, "changed")])), Some(true));
        result["content"][0]["text"] = json!("x".repeat(crate::mcp::MAX_RESPONSE));
        let (bytes, kept) =
            crate::mcp::encode_response(json!({"jsonrpc":"2.0","id":1,"result":result})).unwrap();
        assert!(!kept);
        let response: Value = serde_json::from_slice(&bytes).unwrap();
        let payload = &response["result"]["structuredContent"];
        assert_eq!(payload["receipt"]["accepted"], true);
        assert_eq!(payload["effect"], "changed");
        assert_eq!(payload["code"], "ResponseTooLarge");
        assert!(payload.get("revision").is_none());
        assert_eq!(response["result"]["isError"], true);
    }

    #[test]
    fn step_never_infers_success_or_replays() {
        let mut other = update(3, "changed");
        other["target_id"] = json!("t_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        for updates in [
            json!([other]),
            json!([update(4, "changed")]),
            json!([update(3, "changed"), update(3, "changed")]),
        ] {
            let result = run(Some(updates), Some(true));
            assert_eq!(result["structuredContent"]["effect"], "unconfirmed");
            assert_eq!(result["isError"], true);
        }
        let lost = run(None, Some(true));
        assert_eq!(lost["structuredContent"]["receipt"]["accepted"], true);
        assert_eq!(lost["structuredContent"]["readback"], "unavailable");
        assert!(lost["structuredContent"].get("revision").is_none());
        assert_eq!(run(None, None)["isError"], true);
    }
}
