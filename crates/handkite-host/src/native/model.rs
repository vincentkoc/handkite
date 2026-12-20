//! The subset of HKR1 returned to a read-only controller.
use super::{Fault, MAX_PNG, channel::Read};
use handkite_core::protocol::{DeviceState, ImageFormat, LockState};
use serde::Deserialize;

#[derive(Clone, Copy)]
pub(super) enum Platform {
    Phone,
    #[cfg(test)]
    Simulator,
}

impl Platform {
    fn expected(self) -> (&'static str, &'static str) {
        match self {
            Self::Phone => ("iphone", "unknown"),
            #[cfg(test)]
            Self::Simulator => ("simulator", "simulator"),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Reply {
    v: u8,
    id: u64,
    png_bytes: usize,
    jpeg_bytes: Option<usize>,
    pub error: Option<String>,
    pub hello: Option<Hello>,
    pub status: Option<Status>,
    pub observation: Option<Outline>,
}

impl Reply {
    pub fn check(&self, op: Read, id: u64, bytes: usize) -> Result<(), Fault> {
        let shape = (
            self.hello.is_some(),
            self.status.is_some(),
            self.observation.is_some(),
        );
        let expected = match (self.error.is_some(), op) {
            (true, _) | (_, Read::Shutdown) => (false, false, false),
            (_, Read::Hello) => (true, false, false),
            (_, Read::Status | Read::Preview(_)) => (false, true, false),
            (_, Read::Outline(_) | Read::Tree) => (false, false, true),
        };
        let attachment = match (op, self.error.is_some()) {
            (Read::Preview(0..=2), false) => {
                self.png_bytes == 0
                    && self.jpeg_bytes == Some(bytes)
                    && (4..=1024 * 1024).contains(&bytes)
            }
            (Read::Preview(_), false) => false,
            (Read::Outline(ImageFormat::Jpeg), false) if bytes > 0 => {
                self.png_bytes == 0 && self.jpeg_bytes == Some(bytes) && bytes <= MAX_PNG
            }
            _ => {
                self.jpeg_bytes.is_none()
                    && bytes == self.png_bytes
                    && bytes <= MAX_PNG
                    && (bytes == 0
                        || matches!(op, Read::Outline(ImageFormat::Png))
                            && self.observation.is_some())
            }
        };
        if self.v != 1 || self.id != id || !attachment || shape != expected {
            return Err(Fault::Protocol);
        }
        Ok(())
    }

    pub fn terminal(&self) -> bool {
        matches!(
            self.error.as_deref(),
            Some(
                "badRequest"
                    | "sequence"
                    | "version"
                    | "handshake"
                    | "ownerLost"
                    | "unknownOutcome"
            )
        )
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Hello {
    session: String,
    platform: String,
    bundle: String,
    actions: Vec<String>,
    max_age_ms: u64,
}

fn uuid(token: &str) -> bool {
    token.len() == 36
        && token.bytes().enumerate().all(|(index, b)| match index {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
        })
}

impl Hello {
    pub fn check(&self, app: &str, platform: Platform) -> Result<(), Fault> {
        if self.bundle != app
            || self.platform != platform.expected().0
            || !uuid(&self.session)
            || self.max_age_ms != 5000
            || (matches!(platform, Platform::Phone) && !self.actions.is_empty())
        {
            return Err(Fault::Protocol);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Status {
    bundle: String,
    foreground: bool,
    lock: String,
}

fn device_state(
    app: &str,
    platform: Platform,
    bundle: &str,
    foreground: bool,
    lock: &str,
) -> Result<DeviceState, Fault> {
    if app != bundle || lock != platform.expected().1 {
        return Err(Fault::Protocol);
    }
    Ok(DeviceState {
        lock: LockState::Uncertain,
        wda_ready: false,
        foreground_app: foreground.then(|| app.to_owned()),
    })
}

impl Status {
    pub fn state(self, app: &str, platform: Platform) -> Result<DeviceState, Fault> {
        device_state(app, platform, &self.bundle, self.foreground, &self.lock)
    }
}

pub(super) fn check_preview(jpeg: &[u8], level: u8) -> Result<(), Fault> {
    let edge = 480 + 240 * u16::from(level);
    check_jpeg(jpeg, 960 * 960 * 4, |w, h| w.max(h) <= u32::from(edge))
}

fn check_jpeg(
    jpeg: &[u8],
    limit: usize,
    dimensions: impl FnOnce(u32, u32) -> bool,
) -> Result<(), Fault> {
    let mut decoder = jpeg_decoder::Decoder::new(jpeg);
    decoder.set_max_decoding_buffer_size(limit);
    decoder.read_info().map_err(|_| Fault::Protocol)?;
    let info = decoder.info().ok_or(Fault::Protocol)?;
    if !dimensions(info.width.into(), info.height.into()) || !jpeg.ends_with(&[0xff, 0xd9]) {
        return Err(Fault::Protocol);
    }
    decoder.decode().map_err(|_| Fault::Protocol)?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Outline {
    revision: String,
    mode: String,
    elapsed_ms: u64,
    context: Context,
    nodes: Vec<Node>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Context {
    bundle: String,
    foreground: bool,
    lock: String,
    width: u32,
    height: u32,
    scale: f64,
    orientation: i32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Node {
    pub parent: Option<usize>,
    pub role: String,
    pub identifier: String,
    pub label: String,
    pub value: Option<String>,
    pub placeholder: Option<String>,
    pub enabled: bool,
    pub selected: bool,
    pub frame: Option<Frame>,
    pub visible: Option<bool>,
    pub ui_focused: Option<bool>,
    #[serde(rename = "keyboardFocused")]
    _keyboard_focused: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Frame {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Outline {
    pub fn validate(
        self,
        app: &str,
        platform: Platform,
        image: Option<(ImageFormat, &[u8])>,
    ) -> Result<(DeviceState, String), Fault> {
        let c = self.context;
        let state = device_state(app, platform, &c.bundle, c.foreground, &c.lock)?;
        if self.mode != if image.is_some() { "outline" } else { "tree" }
            || self.elapsed_ms >= 5000
            || !uuid(&self.revision)
            || !(0..=6).contains(&c.orientation)
            || self.nodes.len() > 4096
        {
            return Err(Fault::Protocol);
        }
        if !c.foreground {
            if image.is_none_or(|(_, bytes)| !bytes.is_empty())
                || !self.nodes.is_empty()
                || c.width != 0
                || c.height != 0
                || c.scale != 0.0
            {
                return Err(Fault::Protocol);
            }
            return Err(Fault::Inactive);
        }
        if c.width == 0
            || c.height == 0
            || !(0.0 < c.scale && c.scale <= 8.0)
            || !self
                .nodes
                .first()
                .and_then(|n| n.frame.as_ref())
                .is_some_and(|f| {
                    f.x == 0.0
                        && f.y == 0.0
                        && f.width == f64::from(c.width)
                        && f.height == f64::from(c.height)
                })
        {
            return Err(Fault::Protocol);
        }
        let xml = super::projection::render(&self.nodes)?;
        let pixels = |size: u32| (f64::from(size) * c.scale).round() as u32;
        if let Some((format, bytes)) = image {
            let expected = (pixels(c.width), pixels(c.height));
            match format {
                ImageFormat::Jpeg => {
                    check_jpeg(bytes, 64 * 1024 * 1024, |w, h| (w, h) == expected)?
                }
                ImageFormat::Png if valid_image(bytes, expected) => {}
                ImageFormat::Png => return Err(Fault::Protocol),
            }
        } else if c.width > 16384 || c.height > 16384 || c.scale < 1.0 {
            return Err(Fault::Protocol);
        }
        Ok((state, xml))
    }
}

fn valid_image(png: &[u8], expected: (u32, u32)) -> bool {
    const LIMIT: usize = 64 * 1024 * 1024;
    if png.len() > MAX_PNG || !png.ends_with(b"\x00\x00\x00\x00IEND\xaeB\x60\x82") {
        return false;
    }
    let mut input = std::io::Cursor::new(png);
    let mut decoder = png::Decoder::new_with_limits(&mut input, png::Limits { bytes: LIMIT });
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    let Ok(mut reader) = decoder.read_info() else {
        return false;
    };
    let info = reader.info();
    if (info.width, info.height) != expected
        || info.animation_control.is_some()
        || info.interlaced
        || reader.output_buffer_size().is_none_or(|size| size > LIMIT)
    {
        return false;
    }
    for _ in 0..expected.1 {
        if !matches!(reader.next_row(), Ok(Some(_))) {
            return false;
        }
    }
    reader.finish().is_ok() && input.position() == png.len() as u64
}
