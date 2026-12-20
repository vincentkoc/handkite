//! Persistent CLI and Live use the same serial client and embedded MCP session.
mod attended;
mod driver;
mod live;
mod transport;
mod video;
mod view;

use crate::{
    host_config::Backend,
    mcp::{
        Capabilities,
        endpoint::{self, Endpoint},
    },
};
use driver::Driver;
use serde::{
    Deserialize,
    de::{MapAccess, SeqAccess, Visitor},
};
use serde_json::Value;
use std::{collections::HashSet, fmt, io, path::PathBuf, time::Duration};
use tokio::time::timeout;
use transport::Transport;

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
fn require(ok: bool) -> io::Result<()> {
    if ok { Ok(()) } else { Err(invalid()) }
}

// Reject duplicate keys before Value can silently discard a command field.
struct Unique;
impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(Unique)
    }
}
impl<'de> Visitor<'de> for Unique {
    type Value = Self;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("unique keys")
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self, M::Error> {
        let mut keys = HashSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !keys.insert(key) {
                return Err(serde::de::Error::custom("duplicate key"));
            }
            map.next_value::<Unique>()?;
        }
        Ok(self)
    }
    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self, S::Error> {
        while seq.next_element::<Unique>()?.is_some() {}
        Ok(self)
    }
    fn visit_unit<E>(self) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_bool<E>(self, _: bool) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_u64<E>(self, _: u64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_i64<E>(self, _: i64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_f64<E>(self, _: f64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_str<E>(self, _: &str) -> Result<Self, E> {
        Ok(self)
    }
}
fn object(raw: &[u8]) -> io::Result<Value> {
    serde_json::from_slice::<Unique>(raw)?;
    let v: Value = serde_json::from_slice(raw)?;
    require(v.is_object())?;
    Ok(v)
}

struct Options<'a> {
    endpoint: Option<Endpoint<'a>>,
    command: Option<&'a [String]>,
    capabilities: Capabilities,
    budget: Duration,
    agent: &'a [String],
    bin_dir: Option<PathBuf>,
    limit: u64,
    seconds: u64,
    tasks: Option<bool>,
    taps: bool,
    local: bool,
    video: bool,
    prefetch: bool,
    status: bool,
    live: bool,
    attended: Option<(&'a str, &'a str)>,
    apps: Vec<&'a str>,
    usb: bool,
    input: bool,
}

impl<'a> Options<'a> {
    fn parse(args: &'a [String]) -> io::Result<Self> {
        let (mode, mut args) = args.split_first().ok_or_else(invalid)?;
        let live = mode == "live";
        require(live || mode == "client")?;
        let mut opt = Self {
            endpoint: None,
            command: None,
            capabilities: Capabilities::Observation,
            budget: Duration::from_secs(45),
            agent: &[],
            bin_dir: None,
            limit: 12,
            seconds: 120,
            tasks: None,
            taps: false,
            local: false,
            video: false,
            prefetch: false,
            status: false,
            live,
            attended: None,
            apps: vec![],
            usb: false,
            input: false,
        };
        let mut seen = HashSet::new();
        while let Some((flag, rest)) = args.split_first() {
            require(flag == "--also" || seen.insert(flag))?;
            args = rest;
            let mut value = || {
                let (v, tail) = args.split_first().ok_or_else(invalid)?;
                args = tail;
                Ok::<_, io::Error>(v)
            };
            match flag.as_str() {
                "--service" if opt.endpoint.is_none() => opt.endpoint = Some(Endpoint::Service),
                "--socket" | "--wda-socket" if opt.endpoint.is_none() => {
                    let socket = value()?;
                    require(value()? == "--device")?;
                    let device = value()?;
                    opt.endpoint = Some(Endpoint::Explicit {
                        socket,
                        device,
                        backend: if flag == "--socket" {
                            Backend::Native
                        } else {
                            Backend::Wda
                        },
                    });
                }
                "--timeout" if !live => {
                    let n: f64 = value()?.parse().map_err(|_| invalid())?;
                    require(n > 0. && n <= 240.)?;
                    opt.budget = Duration::from_secs_f64(n);
                }
                "--capabilities" if !live => {
                    opt.capabilities =
                        endpoint::parse_capabilities(&[flag.clone(), value()?.clone()])
                            .map_err(|_| invalid())?;
                }
                "--" if !live => {
                    require(
                        !rest.is_empty()
                            && opt.endpoint.is_none()
                            && !seen.iter().any(|s| s.as_str() == "--capabilities"),
                    )?;
                    opt.command = Some(rest);
                    break;
                }
                "--bin-dir" if live => opt.bin_dir = Some(PathBuf::from(value()?).canonicalize()?),
                "--agent" if live => {
                    require(!rest.is_empty())?;
                    opt.agent = rest;
                    break;
                }
                "--limit" if live => opt.limit = value()?.parse().map_err(|_| invalid())?,
                "--seconds" if live => opt.seconds = value()?.parse().map_err(|_| invalid())?,
                "--attended" if live => {
                    opt.attended = Some((value()?, value()?));
                    opt.apps.push(value()?);
                }
                "--also" if live && opt.attended.is_some() => opt.apps.push(value()?),
                "--usb" if live => opt.usb = true,
                "--allow-input" if live => opt.input = true,
                "--allow-taps" if live => opt.taps = true,
                "--status-only" if live => opt.status = true,
                "--share-screen" if live => opt.video = true,
                "--prefetch" if live => opt.prefetch = true,
                "--local-first" if live => opt.local = true,
                "--task-stdin" | "--tasks-stdin" if live && opt.tasks.is_none() => {
                    opt.tasks = Some(flag == "--tasks-stdin")
                }
                _ => return Err(invalid()),
            }
        }
        if live {
            require(
                (1..=100).contains(&opt.limit)
                    && (1..=900).contains(&opt.seconds)
                    && (opt.local || !opt.agent.is_empty())
                    && (!opt.local || opt.tasks.is_some())
                    && (!opt.prefetch || opt.video)
                    && (!opt.status || !(opt.video || opt.taps || opt.local)),
            )?;
            if let Some((program, selection)) = opt.attended {
                require(
                    opt.input
                        && opt.apps.len() <= 16
                        && !opt.taps
                        && opt.endpoint.is_none()
                        && !opt.status
                        && opt.bin_dir.is_none()
                        && std::path::Path::new(program).is_absolute()
                        && std::path::Path::new(selection).is_absolute(),
                )?;
                opt.taps = true;
            } else {
                require(!opt.input && !opt.usb)?;
            }
            if opt.taps {
                opt.capabilities = Capabilities::ObservationNavigationInteraction;
            }
        }
        Ok(opt)
    }
}

async fn execute(mut opt: Options<'_>) -> io::Result<()> {
    let tasks = live::tasks(&opt).await?;
    let mut transport = if let Some((program, selection)) = opt.attended {
        let mut argv = vec![
            program.to_owned(),
            "mcp".into(),
            "--selection".into(),
            selection.to_owned(),
            "--share-screen".into(),
            "--allow-touch".into(),
        ];
        if opt.usb {
            argv.extend(["--transport".into(), "usb".into()]);
        }
        for &app in &opt.apps {
            argv.extend(["--live-app".into(), app.to_owned()]);
        }
        Transport::pipe(&argv, opt.budget).await?
    } else if let Some(argv) = opt.command {
        Transport::pipe(argv, opt.budget).await?
    } else {
        Transport::embedded(
            opt.endpoint.take().unwrap_or(Endpoint::Service),
            opt.capabilities,
            opt.budget,
        )?
    };
    let mut phone = Driver {
        transport: &mut transport,
        state: Default::default(),
    };
    let result = tokio::select! {
        biased;
        _ = tokio::signal::ctrl_c() => Err(invalid()),
        r = async {
            if opt.live {
                timeout(Duration::from_secs(opt.seconds), live::run(&mut phone, &opt, tasks)).await?
            } else {
                phone.stream().await
            }
        } => r
    };
    // An interrupted attended session gives the paired owner up to 14s to stop XCTest.
    let grace = if opt.attended.is_some() { 16 } else { 3 };
    transport.close(Duration::from_secs(grace)).await?;
    result
}

pub fn run(args: &[String]) -> io::Result<()> {
    if matches!(args,[_,flag] if flag=="--help") {
        println!("handkitectl client [ENDPOINT] [--capabilities PROFILE] [--timeout SECONDS] [-- MCP_COMMAND ...]
handkitectl live [ENDPOINT] [--status-only] [--task-stdin | --tasks-stdin] [--local-first] [--allow-taps] [--share-screen [--bin-dir FEED_DIR] [--prefetch]] [--limit STEPS] [--seconds SECONDS] [--agent PROGRAM ...]
handkitectl live --attended HKR SELECTION APP --allow-input [--also BUNDLE] [--usb] [--share-screen] --agent PROGRAM ...
ENDPOINT defaults to --service or use (--socket | --wda-socket) PATH --device DEVICE_KEY");
        return Ok(());
    }
    let options = Options::parse(args)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(execute(options));
    // A terminal read may still be pending when Ctrl-C cancels stdin.
    runtime.shutdown_timeout(Duration::from_secs(1));
    result
}
