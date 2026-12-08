//! Lines and messages of the event server (docs/03-guiding.md, section 1).
//!
//! One JSON object per line, ending CR LF. PHD2 can write a short line and
//! carry on from there, so a line that does not parse is lost information,
//! not an error to retry.

use postvorta_model::live_only;
use serde_json::Value;

/// The longest line taken in. PHD2's own events are far shorter; a longer one
/// is dropped up to its CR LF.
const MAX_LINE: usize = 1 << 20;

/// What the framer found.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Framed {
    /// A whole line, without its CR LF.
    Line(Vec<u8>),
    /// A line over the limit was dropped.
    TooLong,
}

/// Cuts a byte stream into lines, however it was split in transit.
#[derive(Default)]
pub(crate) struct Framer {
    partial: Vec<u8>,
    dropping: bool,
}

impl Framer {
    pub(crate) fn push(&mut self, bytes: &[u8]) -> Vec<Framed> {
        let mut found = Vec::new();
        for &byte in bytes {
            self.partial.push(byte);
            if self.partial.ends_with(b"\r\n") {
                let mut line = std::mem::take(&mut self.partial);
                line.truncate(line.len() - 2);
                if std::mem::take(&mut self.dropping) {
                    found.push(Framed::TooLong);
                } else {
                    found.push(Framed::Line(line));
                }
            } else if self.partial.len() > MAX_LINE {
                // Keep the last byte: it may be the CR of the CR LF.
                self.partial.drain(..self.partial.len() - 1);
                self.dropping = true;
            }
        }
        found
    }

    /// Whether the stream ended in the middle of a line.
    pub(crate) fn has_partial(&self) -> bool {
        !self.partial.is_empty() || self.dropping
    }
}

/// A line, understood.
#[derive(Debug, PartialEq)]
pub(crate) enum Message {
    Event {
        name: String,
        body: Value,
    },
    Reply {
        id: u64,
        outcome: Result<Value, String>,
    },
    /// Not JSON, not an object, or neither an event nor a reply we can match.
    Unreadable(String),
}

pub(crate) fn parse(line: &[u8]) -> Message {
    let Ok(value) = serde_json::from_slice::<Value>(line) else {
        return Message::Unreadable("a line that is not JSON".to_string());
    };
    let Some(object) = value.as_object() else {
        return Message::Unreadable("a line that is not a JSON object".to_string());
    };
    if let Some(name) = object.get("Event").and_then(Value::as_str) {
        return Message::Event {
            name: name.to_string(),
            body: value.clone(),
        };
    }
    if let Some(id) = object.get("id").and_then(Value::as_u64) {
        if let Some(error) = object.get("error") {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .map_or_else(|| "an error with no message".to_string(), live_only);
            return Message::Reply {
                id,
                outcome: Err(message),
            };
        }
        if let Some(result) = object.get("result") {
            return Message::Reply {
                id,
                outcome: Ok(result.clone()),
            };
        }
    }
    Message::Unreadable("a line that is neither an event nor a reply".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(framed: Vec<Framed>) -> Vec<String> {
        framed
            .into_iter()
            .map(|f| match f {
                Framed::Line(l) => String::from_utf8(l).unwrap(),
                Framed::TooLong => "<too long>".to_string(),
            })
            .collect()
    }

    #[test]
    fn a_line_split_anywhere_is_one_line() {
        let text = b"{\"a\":1}\r\n{\"b\":2}\r\n";
        for cut in 0..text.len() {
            let mut framer = Framer::default();
            let mut got = lines(framer.push(&text[..cut]));
            got.extend(lines(framer.push(&text[cut..])));
            assert_eq!(got, ["{\"a\":1}", "{\"b\":2}"], "cut at {cut}");
            assert!(!framer.has_partial());
        }
    }

    #[test]
    fn a_bare_newline_does_not_end_a_line() {
        let mut framer = Framer::default();
        assert!(framer.push(b"{\"a\":1}\n").is_empty());
        assert!(framer.has_partial());
    }

    #[test]
    fn a_line_over_the_limit_is_dropped_up_to_its_end() {
        let mut framer = Framer::default();
        let mut long = vec![b'x'; MAX_LINE + 10];
        assert!(framer.push(&long).is_empty());
        long.clear();
        long.extend_from_slice(b"yy\r\n{\"a\":1}\r\n");
        assert_eq!(lines(framer.push(&long)), ["<too long>", "{\"a\":1}"]);
    }

    #[test]
    fn events_and_replies_are_told_apart() {
        assert!(matches!(
            parse(br#"{"Event":"Paused","Host":"x"}"#),
            Message::Event { name, .. } if name == "Paused"
        ));
        assert_eq!(
            parse(br#"{"jsonrpc":"2.0","result":0,"id":3}"#),
            Message::Reply {
                id: 3,
                outcome: Ok(Value::from(0))
            }
        );
        assert_eq!(
            parse(br#"{"jsonrpc":"2.0","error":{"code":1,"message":"no"},"id":4}"#),
            Message::Reply {
                id: 4,
                outcome: Err(live_only("no"))
            }
        );
    }

    #[test]
    fn damaged_or_foreign_lines_are_unreadable() {
        for line in [
            &br#"{"Event":"AppSta{"Event":"Paused"}"#[..],
            b"[1,2]",
            b"{}",
            br#"{"jsonrpc":"2.0","id":1}"#,
            b"\xff\xfe",
            b"",
        ] {
            assert!(matches!(parse(line), Message::Unreadable(_)), "{line:?}");
        }
    }
}
