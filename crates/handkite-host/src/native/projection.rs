//! Adapt a depth-first native outline to the existing local accessibility format.
//! No visibility, hittability, focus or target identity is inferred from a frame.
use super::{Fault, model::Node};
use quick_xml::{
    Writer,
    events::{BytesEnd, BytesStart, Event},
};

struct Parent {
    index: usize,
    tag: String,
    secure: bool,
}

fn close(writer: &mut Writer<Vec<u8>>, parent: Parent) -> Result<(), Fault> {
    writer.write_event(Event::End(BytesEnd::new(&parent.tag)))?;
    Ok(())
}

pub(super) fn render(nodes: &[Node]) -> Result<String, Fault> {
    let mut output = Writer::new(Vec::new());
    let mut open: Vec<Parent> = Vec::new();
    for (index, node) in nodes.iter().enumerate() {
        if index == 0 {
            if node.parent.is_some() || node.role != "application" {
                return Err(Fault::Protocol);
            }
        } else {
            let parent = node.parent.ok_or(Fault::Protocol)?;
            while open.last().is_some_and(|item| item.index != parent) {
                close(&mut output, open.pop().unwrap())?;
            }
            if open.is_empty() || open.len() > 64 || node.role == "application" {
                return Err(Fault::Protocol);
            }
        }
        let numeric = node
            .role
            .strip_prefix("element.")
            .is_some_and(|s| s.parse::<u32>().is_ok() && s.bytes().all(|b| b.is_ascii_digit()));
        if node.role.is_empty()
            || node.role.len() > 64
            || (!numeric && !node.role.bytes().all(|b| b.is_ascii_alphanumeric()))
            || !node.role.as_bytes()[0].is_ascii_lowercase()
        {
            return Err(Fault::Protocol);
        }
        let secure = node.role == "secureTextField" || open.last().is_some_and(|p| p.secure);
        let tag = format!(
            "XCUIElementType{}{}",
            node.role[..1].to_ascii_uppercase(),
            &node.role[1..]
        );
        let mut event = BytesStart::new(&tag);
        if !secure {
            for (key, value) in [
                ("name", Some(node.identifier.as_str())),
                ("label", Some(node.label.as_str())),
                ("value", node.value.as_deref()),
                ("placeholderValue", node.placeholder.as_deref()),
            ] {
                if let Some(value) = value {
                    if value.chars().any(|c| matches!(c,'\u{0}'..='\u{8}'|'\u{b}'|'\u{c}'|'\u{e}'..='\u{1f}'|'\u{fffe}'|'\u{ffff}')) {
                        return Err(Fault::Protocol);
                    }
                    event.push_attribute((key, value));
                }
            }
        }
        for (key, state) in [
            ("enabled", Some(node.enabled)),
            ("selected", Some(node.selected)),
            ("visible", node.visible),
            ("focused", node.ui_focused),
        ] {
            if let Some(value) = state {
                event.push_attribute((key, if value { "true" } else { "false" }));
            }
        }
        if let Some(rect) = &node.frame {
            if rect.width <= 0.0 || rect.height <= 0.0 {
                return Err(Fault::Protocol);
            }
            for (name, value) in [
                ("x", rect.x),
                ("y", rect.y),
                ("width", rect.width),
                ("height", rect.height),
            ] {
                if !value.is_finite() || value.abs() > 1_000_000.0 {
                    return Err(Fault::Protocol);
                }
                event.push_attribute((name, value.to_string().as_str()));
            }
        }
        output.write_event(Event::Start(event))?;
        if output.get_ref().len() > 4 * 1024 * 1024 {
            return Err(Fault::Protocol);
        }
        open.push(Parent { index, tag, secure });
    }
    while let Some(item) = open.pop() {
        close(&mut output, item)?;
    }
    String::from_utf8(output.into_inner()).map_err(|_| Fault::Protocol)
}
