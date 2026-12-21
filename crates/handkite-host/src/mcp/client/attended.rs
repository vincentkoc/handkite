//! Explicit paired Runner subprocess. Frame tickets stay on this side of the agent pipe.
use super::{Options, driver::Driver, invalid, require, view::Step};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{io, time::Duration};
use tokio::time::{Instant, sleep};

async fn call(phone: &mut Driver<'_>, name: &str, args: Value) -> io::Result<Value> {
    let reply = phone
        .transport
        .rpc("tools/call", json!({"name":name,"arguments":args}))
        .await?;
    require(reply["isError"] == false)?;
    super::object(
        reply["content"][0]["text"]
            .as_str()
            .ok_or_else(invalid)?
            .as_bytes(),
    )
}

pub(super) async fn preview(phone: &mut Driver<'_>, level: u8) -> io::Result<String> {
    let reply = phone
        .transport
        .rpc(
            "tools/call",
            json!({"name":"handkite_preview","arguments":{"level":level}}),
        )
        .await?;
    let image = &reply["content"][1];
    require(
        reply["isError"] == false && image["type"] == "image" && image["mimeType"] == "image/jpeg",
    )?;
    let jpeg = image["data"].as_str().ok_or_else(invalid)?;
    require(jpeg.len() <= 1_398_104)?;
    let raw = STANDARD.decode(jpeg).map_err(|_| invalid())?;
    require(raw.starts_with(&[255, 216]) && raw.ends_with(&[255, 217]))?;
    Ok(jpeg.to_owned())
}

pub(super) async fn disconnect(phone: &mut Driver<'_>) -> io::Result<()> {
    require(call(phone, "handkite_disconnect", json!({})).await?["connected"] == false)
}

pub(super) struct Live {
    apps: Vec<String>,
    all_apps: bool,
    bundle: String,
    frame: Option<String>,
    revision: u64,
}
impl Live {
    pub async fn connect(phone: &mut Driver<'_>, opt: &Options<'_>) -> io::Result<Self> {
        let bundle = opt.apps[0];
        let mut status = call(phone, "handkite_connect", json!({"bundle":bundle})).await?;
        while status["connected"] == false {
            require(matches!(
                status["state"].as_str(),
                Some("connecting" | "authorization_required")
            ))?;
            sleep(Duration::from_millis(200)).await;
            status = call(phone, "handkite_status", json!({})).await?;
        }
        require(status["connected"] == true && status["app"] == bundle)?;
        Ok(Self {
            all_apps: status["all_apps"] == true,
            apps: opt.apps.iter().map(|s| s.to_string()).collect(),
            bundle: bundle.into(),
            frame: None,
            revision: 0,
        })
    }

    pub async fn read(
        &mut self,
        phone: &mut Driver<'_>,
        step: Step,
        remaining: u64,
    ) -> io::Result<Value> {
        let started = Instant::now();
        let mut args = match step {
            Step::Refresh => Value::Null,
            Step::Tap(id) => json!({"action":"tap","target":id,"value":""}),
            Step::Input(v) => v,
            Step::Status => return Err(invalid()),
        };
        let mut reply = if args.is_null() {
            call(phone, "handkite_view", json!({})).await?
        } else {
            args["frame"] = json!(self.frame.take().ok_or_else(invalid)?);
            if args["action"] == "launch" {
                let app = args["value"].as_str().ok_or_else(invalid)?;
                require(self.all_apps || self.apps.iter().any(|s| s == app))?;
                self.bundle = app.into();
            }
            let r = call(phone, "handkite_invoke", args).await?;
            require(r["delivery"] == "acknowledged" && r["effect"] == "changed")?;
            r
        };
        let revision = reply["revision"].as_u64().ok_or_else(invalid)?;
        let foreground = reply["foreground"].as_bool().ok_or_else(invalid)?;
        let prompt = reply["prompt"].is_string();
        let targets = reply["targets"].as_array().ok_or_else(invalid)?;
        require(
            revision > self.revision
                && reply["bundle"] == self.bundle
                && reply["nodes"].is_array()
                && (foreground || targets.is_empty())
                && targets.len() <= 2048,
        )?;
        self.frame = Some(
            reply["frame"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(invalid)?
                .into(),
        );
        self.revision = revision;
        let mut view = json!({"type":"view","backend":"attended","app":self.bundle,"revision":revision,"remaining":remaining,
            "can_tap":foreground && !prompt && !targets.is_empty(),"elapsed_ms":started.elapsed().as_millis(),
            "effect":reply["effect"],"targets":targets,"tree_format":"nodes"});
        view["accessibility_tree"] = reply["nodes"].take();
        if !foreground || prompt {
            view["foreground"] = json!(foreground);
        }
        if prompt {
            view["prompt"] = reply["prompt"].take();
        }
        Ok(view)
    }
}

pub(super) fn input(view: &Value, cmd: &Value) -> io::Result<Step> {
    require(view["prompt"].is_null())?;
    let kind = cmd["type"].as_str().ok_or_else(invalid)?;
    let value_key = match kind {
        "tap" | "home" => None,
        "text" => Some("text"),
        "key" => Some("key"),
        "swipe" => Some("direction"),
        "launch" => Some("bundle"),
        _ => return Err(invalid()),
    };
    let value = if let Some(key) = value_key {
        cmd[key]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(invalid)?
    } else {
        ""
    };
    let needs_target = !matches!(kind, "home" | "launch");
    let target = if needs_target {
        require(view["can_tap"] == true)?;
        let key = if cmd.get("target_id").is_some() {
            "target_id"
        } else {
            "label"
        };
        let query = cmd[key]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(invalid)?;
        let mut rows = view["targets"]
            .as_array()
            .ok_or_else(invalid)?
            .iter()
            .filter(|r| r[key] == query);
        let row = rows.next().ok_or_else(invalid)?;
        require(rows.next().is_none())?;
        row["target_id"].as_str().ok_or_else(invalid)?
    } else {
        ""
    };
    require(
        cmd.as_object().ok_or_else(invalid)?.len()
            == 3 + usize::from(needs_target)
                + usize::from(value_key.is_some())
                + usize::from(cmd.get("frame_id").is_some()),
    )?;
    Ok(Step::Input(
        json!({"action":kind,"value":value,"target":target}),
    ))
}
