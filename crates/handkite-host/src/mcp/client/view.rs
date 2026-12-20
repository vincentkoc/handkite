use super::{Options, driver::Driver, invalid, require};
use serde_json::{Value, json};
use std::{collections::HashSet, io};

pub(super) enum Step {
    Refresh,
    Status,
    Tap(String),
    Input(Value),
}

pub(super) struct Session {
    pub native: bool,
    pub attended: Option<super::attended::Live>,
    status: bool,
    taps: bool,
    app: Option<String>,
    pub device: String,
    pub remaining: u64,
    pub revision: Option<u64>,
}

impl Session {
    pub async fn start(phone: &mut Driver<'_>, opt: &Options<'_>) -> io::Result<Self> {
        let list = phone.transport.rpc("tools/list", json!({})).await?;
        let tools = list["tools"]
            .as_array()
            .ok_or_else(invalid)?
            .iter()
            .map(|v| v["name"].as_str().ok_or_else(invalid))
            .collect::<io::Result<HashSet<_>>>()?;
        if opt.attended.is_some() {
            require(
                [
                    "handkite_connect",
                    "handkite_disconnect",
                    "handkite_status",
                    "handkite_view",
                    "handkite_preview",
                    "handkite_invoke",
                ]
                .iter()
                .all(|name| tools.contains(name)),
            )?;
            return Ok(Self {
                native: true,
                attended: Some(super::attended::Live::connect(phone, opt).await?),
                status: false,
                taps: true,
                app: None,
                device: String::new(),
                remaining: opt.limit,
                revision: None,
            });
        }
        require(tools.contains("handkite_observe"))?;
        let native = tools.len() == 2 && tools.contains("handkite_status");
        if native {
            require(!(opt.local || opt.taps))?;
        } else {
            require(!opt.status)?;
        }
        if opt.taps {
            require(tools.contains("handkite_step"))?;
            let reply = phone.call("handkite_acquire_control", json!({})).await?;
            require(reply.result["isError"] != true && phone.state.control)?;
        }
        Ok(Self {
            native,
            attended: None,
            status: opt.status,
            taps: opt.taps,
            app: None,
            device: String::new(),
            remaining: opt.limit,
            revision: None,
        })
    }

    pub async fn read(&mut self, phone: &mut Driver<'_>, step: Step) -> io::Result<Value> {
        let last = self.revision.take();
        if last.is_some() {
            self.remaining = self.remaining.checked_sub(1).ok_or_else(invalid)?;
        }
        if let Some(live) = &mut self.attended {
            let view = live.read(phone, step, self.remaining).await?;
            self.revision = view["revision"].as_u64();
            return Ok(view);
        }
        require(!matches!(step, Step::Input(_)))?;
        let status = self.status || matches!(step, Step::Status);
        let tapped = matches!(step, Step::Tap(_));
        let reply = if self.native {
            require(!tapped)?;
            if status {
                phone.call("handkite_status", json!({})).await?
            } else {
                phone
                    .call(
                        "handkite_observe",
                        json!({"tree_format":"outline","image":"omit"}),
                    )
                    .await?
            }
        } else {
            require(!status)?;
            if let Step::Tap(id) = step {
                require(
                    self.taps
                        && last.is_some()
                        && phone.state.target_revision == last
                        && phone.state.revision == last,
                )?;
                phone
                    .call(
                        "handkite_step",
                        json!({"target_id":id,"response":{"image":"omit"}}),
                    )
                    .await?
            } else {
                phone
                    .call(
                        "handkite_observe",
                        json!({"targets":true,"tree_format":"elements","image":"omit"}),
                    )
                    .await?
            }
        };
        require(reply.result["isError"] != true)?;
        let p = reply.payload();
        let meta = if status {
            p
        } else {
            &p.get("observation").unwrap_or(p)["metadata"]
        };
        let device = meta["device"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(invalid)?;
        let revision = meta["revision"].as_u64().ok_or_else(invalid)?;
        require(
            last.is_none_or(|r| revision > r) && (self.device.is_empty() || self.device == device),
        )?;
        let state = &meta["state"];
        let app = state.get("foreground_app").ok_or_else(invalid)?;
        require((status && app.is_null()) || app.as_str().is_some_and(|s| !s.is_empty()))?;
        let mut view = json!({"type":"view","app":app,"revision":revision,"remaining":self.remaining,
            "elapsed_ms":reply.elapsed_ms,"effect":null,"can_tap":false,"targets":[]});
        if self.native {
            require(
                p["backend"] == "native"
                    && p["revision_scope"] == "read_only"
                    && p["allowed_actions"] == json!([])
                    && phone.state.revision.is_none()
                    && !phone.state.control,
            )?;
            if let Some(app) = app.as_str() {
                require(self.app.as_deref().is_none_or(|old| old == app))?;
                self.app = Some(app.to_owned());
            }
            view["backend"] = json!("native");
            if status {
                view["foreground"] = json!(!app.is_null());
            } else {
                require(p["accessibility_tree"].is_string() && p["tree_format"].is_string())?;
                view["accessibility_tree"] = p["accessibility_tree"].clone();
                view["tree_format"] = p["tree_format"].clone();
            }
        } else {
            if tapped {
                require(p["receipt"]["accepted"] == true && p["effect"] == "changed")?;
            }
            require(
                p["target_only"] == true
                    && state["lock"] == "unlocked"
                    && state["wda_ready"] == true
                    && Some(revision) == phone.state.target_revision
                    && Some(revision) == phone.state.revision,
            )?;
            let mut rows = Vec::with_capacity(phone.state.targets.len());
            for row in &phone.state.targets {
                let id = row["target_id"]
                    .as_str()
                    .and_then(|s| s.strip_prefix("t_"))
                    .ok_or_else(invalid)?;
                require(
                    id.len() == 32
                        && id.bytes().all(|c| matches!(c,b'0'..=b'9'|b'a'..=b'f'))
                        && row["text_only"].is_boolean(),
                )?;
                let mut projection = json!({});
                for key in ["target_id", "kind", "label", "rect", "text_only"] {
                    projection[key] = row.get(key).ok_or_else(invalid)?.clone();
                }
                rows.push(projection);
            }
            view["effect"] = p["effect"].clone();
            view["can_tap"] = json!(
                self.taps
                    && phone.state.control
                    && p["target_actionable"] == true
                    && rows.iter().any(|v| v["text_only"] == false)
            );
            view["targets"] = Value::Array(rows);
        }
        self.device = device.to_owned();
        self.revision = Some(revision);
        Ok(view)
    }
}

pub(super) fn tap(view: &Value, id: &str) -> io::Result<Step> {
    require(
        view["can_tap"] == true
            && view["targets"].as_array().is_some_and(|rows| {
                rows.iter()
                    .any(|r| r["target_id"] == id && r["text_only"] == false)
            }),
    )?;
    Ok(Step::Tap(id.to_owned()))
}
