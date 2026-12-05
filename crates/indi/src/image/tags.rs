//! XML as the image connection needs it: tags one at a time, and the character
//! data between them handed on as it arrives. quick-xml returns a run of text
//! only whole, once the next markup is there, so it reads single tags here and
//! never the stream.

use std::io::{BufRead, ErrorKind};

use quick_xml::events::{BytesStart, Event};
use quick_xml::reader::Reader;

use crate::element::open;

/// The most bytes one tag or processing instruction may take. This is the
/// client's own limit, not the protocol's. It is the only thing held whole, so
/// elements and their content may be any size.
pub(super) const MAX_TAG: usize = 64 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Tag {
    Start {
        name: String,
        attributes: Vec<(String, String)>,
        /// `<name/>`: there is no end tag to come.
        empty: bool,
    },
    End(String),
}

pub(super) struct Tags<R> {
    input: R,
    tag: Vec<u8>,
}

impl<R: BufRead> Tags<R> {
    pub fn new(input: R) -> Self {
        Self {
            input,
            tag: Vec::new(),
        }
    }

    /// The next tag, after giving `text` the character data before it, in
    /// pieces no larger than the input's buffer and without resolving
    /// entities. `None` when the stream ends outside a tag.
    pub fn next(&mut self, text: &mut dyn FnMut(&[u8])) -> Result<Option<Tag>, String> {
        loop {
            loop {
                let buffer = self.fill()?;
                if buffer.is_empty() {
                    return Ok(None);
                }
                let found = buffer.iter().position(|&b| b == b'<');
                let length = found.unwrap_or(buffer.len());
                if length > 0 {
                    text(&buffer[..length]);
                }
                self.input.consume(length + usize::from(found.is_some()));
                if found.is_some() {
                    break;
                }
            }
            if let Some(tag) = self.markup()? {
                return Ok(Some(tag));
            }
        }
    }

    fn fill(&mut self) -> Result<&[u8], String> {
        // An interrupted read is tried again. The buffer is asked for a second
        // time, which reads nothing, because the borrow checker does not allow
        // it to be returned from inside the loop.
        loop {
            match self.input.fill_buf() {
                Ok(_) => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(format!("the stream could not be read: {e}")),
            }
        }
        self.input
            .fill_buf()
            .map_err(|e| format!("the stream could not be read: {e}"))
    }

    fn byte(&mut self) -> Result<u8, String> {
        let byte = self.fill()?.first().copied();
        let byte = byte.ok_or("the stream ended inside a tag")?;
        self.input.consume(1);
        Ok(byte)
    }

    /// What follows a `<`. `None` for a comment or a processing instruction.
    fn markup(&mut self) -> Result<Option<Tag>, String> {
        self.tag.clear();
        self.tag.push(b'<');
        let mut quote = None;
        loop {
            let byte = self.byte()?;
            if self.tag.len() >= MAX_TAG {
                return Err("a tag is too long".to_string());
            }
            self.tag.push(byte);
            if self.tag == b"<!--" {
                self.comment()?;
                return Ok(None);
            }
            match (quote, byte) {
                (Some(open), _) if byte == open => quote = None,
                (Some(_), _) => {}
                (None, b'"' | b'\'') => quote = Some(byte),
                (None, b'>') => break,
                (None, b'<') => return Err("a tag inside a tag".to_string()),
                (None, _) => {}
            }
        }
        let tag = std::str::from_utf8(&self.tag).map_err(|_| "a tag is not UTF-8")?;
        match self.tag[1] {
            b'?' => Ok(None),
            b'!' => Err("markup that INDI does not use".to_string()),
            b'/' => Ok(Some(Tag::End(tag[2..tag.len() - 1].trim_end().to_string()))),
            _ => match Reader::from_str(tag).read_event() {
                Ok(Event::Start(start)) => started(&start, false),
                Ok(Event::Empty(start)) => started(&start, true),
                _ => Err("a tag could not be read".to_string()),
            },
        }
    }

    fn comment(&mut self) -> Result<(), String> {
        let mut dashes = 0_u8;
        loop {
            match self.byte()? {
                b'-' => dashes = dashes.saturating_add(1),
                b'>' if dashes >= 2 => return Ok(()),
                _ => dashes = 0,
            }
        }
    }
}

fn started(start: &BytesStart<'_>, empty: bool) -> Result<Option<Tag>, String> {
    let (name, attributes) = open(start)?;
    Ok(Some(Tag::Start {
        name,
        attributes,
        empty,
    }))
}
