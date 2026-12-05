//! The `new*` messages.

use std::fmt::Write;

use crate::state::{Kind, Property};

/// A requested change to one property: member names and what to set them to.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// Every member of the property, as the protocol asks.
    Text(Vec<(String, String)>),
    /// Every member of the property, as the protocol asks.
    Number(Vec<(String, f64)>),
    /// `true` is On.
    Switch(Vec<(String, bool)>),
}

impl Command {
    fn kind(&self) -> Kind {
        match self {
            Self::Text(_) => Kind::Text,
            Self::Number(_) => Kind::Number,
            Self::Switch(_) => Kind::Switch,
        }
    }

    fn members(&self) -> Vec<(&str, String)> {
        match self {
            Self::Text(members) => members
                .iter()
                .map(|(n, v)| (n.as_str(), v.clone()))
                .collect(),
            Self::Number(members) => members
                .iter()
                .map(|(n, v)| (n.as_str(), v.to_string()))
                .collect(),
            Self::Switch(members) => members
                .iter()
                .map(|(n, v)| (n.as_str(), if *v { "On" } else { "Off" }.to_string()))
                .collect(),
        }
    }

    /// The message, or why it must not be sent to this property.
    pub(crate) fn message(
        &self,
        device: &str,
        name: &str,
        property: &Property,
    ) -> Result<String, String> {
        let kind = self.kind();
        if property.kind != kind {
            return Err(format!("{name} does not take a {} command", kind.tag()));
        }
        if !property.writable {
            return Err(format!("{name} is not reported as writable"));
        }
        if let Self::Number(members) = self
            && members.iter().any(|(_, v)| !v.is_finite())
        {
            return Err("a value is not a finite number".to_string());
        }
        let members = self.members();
        if members.is_empty() {
            return Err("the command names no member".to_string());
        }
        for (index, (member, value)) in members.iter().enumerate() {
            if !property.has_member(member) {
                return Err(format!("{name} has no member {member}"));
            }
            if members[..index].iter().any(|(m, _)| m == member) {
                return Err(format!("{member} is named twice"));
            }
            if value.chars().any(char::is_control) {
                return Err(format!("the value of {member} has a control character"));
            }
        }
        if kind != Kind::Switch && members.len() != property.members.len() {
            return Err(format!("not every member of {name} is given"));
        }
        let tag = kind.tag();
        let mut message = format!(
            "<new{tag}Vector device='{}' name='{}'>\n",
            escape(device),
            escape(name)
        );
        for (member, value) in members {
            let _ = writeln!(
                message,
                "  <one{tag} name='{}'>{}</one{tag}>",
                escape(member),
                escape(&value)
            );
        }
        let _ = writeln!(message, "</new{tag}Vector>");
        Ok(message)
    }
}

pub(crate) fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\'', "&apos;")
        .replace('"', "&quot;")
}
