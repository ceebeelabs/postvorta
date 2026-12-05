//! The stream of INDI elements: one top-level element at a time, however the
//! bytes are split on the way.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use quick_xml::XmlVersion;
use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::{BytesStart, Event};
use quick_xml::reader::Reader;
use tokio::io::{AsyncBufRead, AsyncRead, BufReader, ReadBuf};

/// The most bytes one top-level element may take. This is the client's own
/// limit, not the protocol's: the control connection asks for no image data.
/// The image connection has its own rule (`image/tags.rs`).
pub(crate) const MAX_ELEMENT: usize = 4 * 1024 * 1024;

/// A top-level element and its direct children. Anything nested deeper is
/// read and dropped, as no INDI message the client uses goes further.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Element {
    pub name: String,
    pub attributes: Vec<(String, String)>,
    pub children: Vec<Child>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Child {
    pub name: String,
    pub attributes: Vec<(String, String)>,
    /// The character data directly inside, without surrounding whitespace.
    pub text: String,
}

fn find<'a>(attributes: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attributes
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
}

impl Element {
    pub fn attribute(&self, name: &str) -> Option<&str> {
        find(&self.attributes, name)
    }
}

impl Child {
    pub fn attribute(&self, name: &str) -> Option<&str> {
        find(&self.attributes, name)
    }
}

/// Fails once an element has used up [`MAX_ELEMENT`] bytes, so that the XML
/// reader's buffer cannot grow without end.
struct Limited<R> {
    inner: BufReader<R>,
    used: usize,
}

impl<R: AsyncRead + Unpin> AsyncRead for Limited<R> {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_read(context, buffer)
    }
}

impl<R: AsyncRead + Unpin> AsyncBufRead for Limited<R> {
    fn poll_fill_buf(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<&[u8]>> {
        let this = self.get_mut();
        if this.used > MAX_ELEMENT {
            return Poll::Ready(Err(io::Error::other("an element is too long")));
        }
        let bytes = ready!(Pin::new(&mut this.inner).poll_fill_buf(context))?;
        Poll::Ready(Ok(bytes))
    }

    fn consume(self: Pin<&mut Self>, amount: usize) {
        let this = self.get_mut();
        this.used += amount;
        Pin::new(&mut this.inner).consume(amount);
    }
}

pub(crate) struct Elements<R> {
    reader: Reader<Limited<R>>,
    buffer: Vec<u8>,
}

impl<R: AsyncRead + Unpin> Elements<R> {
    pub fn new(input: R) -> Self {
        Self {
            reader: Reader::from_reader(Limited {
                inner: BufReader::new(input),
                used: 0,
            }),
            buffer: Vec::new(),
        }
    }

    /// The next top-level element; `None` when the stream ends between two.
    /// An error means that nothing more can be read from this stream.
    ///
    /// An error says only what kind of fault it was. The XML reader's own
    /// messages quote what the server sent, which can be a serial number.
    pub async fn next(&mut self) -> Result<Option<Element>, &'static str> {
        let mut element = Element::default();
        let mut child = Child::default();
        // 0 between elements, 1 inside one, 2 inside a child.
        let mut depth = 0_usize;
        loop {
            self.buffer.clear();
            if depth == 0 {
                self.reader.get_mut().used = 0;
            }
            let read = self.reader.read_event_into_async(&mut self.buffer).await;
            let event = match read {
                Ok(event) => event,
                Err(_) if self.reader.get_ref().used > MAX_ELEMENT => {
                    return Err("an element is too long");
                }
                Err(quick_xml::Error::Io(_)) => return Err("the stream could not be read"),
                Err(_) => return Err("the stream is not well-formed XML"),
            };
            match event {
                Event::Start(start) => {
                    match depth {
                        0 => (element.name, element.attributes) = open(&start)?,
                        1 => (child.name, child.attributes) = open(&start)?,
                        _ => {}
                    }
                    depth += 1;
                }
                Event::Empty(start) => match depth {
                    0 => {
                        (element.name, element.attributes) = open(&start)?;
                        return Ok(Some(element));
                    }
                    1 => {
                        let (name, attributes) = open(&start)?;
                        element.children.push(Child {
                            name,
                            attributes,
                            text: String::new(),
                        });
                    }
                    _ => {}
                },
                Event::End(_) => match depth {
                    // The reader refuses an end tag without its start.
                    0 | 1 => return Ok(Some(element)),
                    2 => {
                        let mut done = std::mem::take(&mut child);
                        done.text = done.text.trim().to_string();
                        element.children.push(done);
                        depth = 1;
                    }
                    _ => depth -= 1,
                },
                Event::Text(text) if depth == 2 => child.text.push_str(&text.xml10_content()),
                Event::CData(data) if depth == 2 => child.text.push_str(&data.into_inner()),
                Event::GeneralRef(reference) if depth == 2 => {
                    let resolved = reference
                        .resolve_char_ref()
                        .map_err(|_| "a bad character reference")?;
                    match resolved {
                        Some(character) => child.text.push(character),
                        None => child.text.push_str(
                            resolve_predefined_entity(&reference).ok_or("an unknown entity")?,
                        ),
                    }
                }
                Event::Eof if depth == 0 => return Ok(None),
                Event::Eof => return Err("the stream ended inside an element"),
                // Declarations, comments and character data nobody uses.
                _ => {}
            }
        }
    }
}

type Opened = (String, Vec<(String, String)>);

pub(crate) fn open(start: &BytesStart<'_>) -> Result<Opened, &'static str> {
    let name = start.name().as_ref().to_string();
    let mut attributes = Vec::new();
    for attribute in start.attributes() {
        let attribute = attribute.map_err(|_| "a bad attribute")?;
        let value = attribute
            .normalized_value(XmlVersion::Implicit1_0)
            .map_err(|_| "a bad attribute value")?;
        attributes.push((attribute.key.as_ref().to_string(), value.into_owned()));
    }
    Ok((name, attributes))
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;

    /// Gives out its bytes `step` at a time.
    struct Trickle {
        bytes: VecDeque<u8>,
        step: usize,
    }

    impl AsyncRead for Trickle {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buffer: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            let count = self.step.min(buffer.remaining()).min(self.bytes.len());
            let taken: Vec<u8> = self.bytes.drain(..count).collect();
            buffer.put_slice(&taken);
            Poll::Ready(Ok(()))
        }
    }

    async fn all(input: &[u8], step: usize) -> Result<Vec<Element>, &'static str> {
        let mut elements = Elements::new(Trickle {
            bytes: input.iter().copied().collect(),
            step,
        });
        let mut out = Vec::new();
        while let Some(element) = elements.next().await? {
            out.push(element);
        }
        Ok(out)
    }

    fn run<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(future)
    }

    /// Hand-written in the layout `libs/indicore/indiuserio.c` of INDI
    /// v2.2.6 prints; the unknown elements and the comment are invented.
    const STREAM: &str = "<?xml version='1.0'?>\n\
        <defTextVector\n  device='A &amp; B &#x41;'\n  name='NOTE'\n  state='Ok'\n  perm='rw'>\n  \
        <defText\n    name='LINE'\n    label='\u{b5}m'>\n      &lt;x&gt; &apos;y&quot; \u{b5}\n  \
        </defText>\n</defTextVector>\n\
        <!-- comment -->\n\
        <somethingNew a='1'><nested><deeper>text</deeper><empty/></nested><leaf/></somethingNew>\n\
        <pingRequest uid='1' />\n\
        <delProperty\n  device='A'\n/>\n";

    #[test]
    fn split_and_unknown_elements_parse() {
        let whole = run(all(STREAM.as_bytes(), STREAM.len())).unwrap();
        let names: Vec<&str> = whole.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "defTextVector",
                "somethingNew",
                "pingRequest",
                "delProperty"
            ]
        );
        assert_eq!(whole[0].attribute("device"), Some("A & B A"));
        assert_eq!(whole[0].children[0].attribute("label"), Some("\u{b5}m"));
        assert_eq!(whole[0].children[0].text, "<x> 'y\" \u{b5}");
        let unknown: Vec<&str> = whole[1].children.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(unknown, ["nested", "leaf"]);
        // Every step size, one byte at a time included.
        for step in 1..80 {
            assert_eq!(run(all(STREAM.as_bytes(), step)).unwrap(), whole, "{step}");
        }
    }

    #[test]
    fn broken_streams_are_errors() {
        for broken in [
            "<a><b></a>",
            "<a><b>1</b>",
            "</a>",
            "<a><b>&nope;</b></a>",
            "<a x=1/>",
        ] {
            assert!(run(all(broken.as_bytes(), 3)).is_err(), "{broken}");
        }
        // Not UTF-8: nothing is made up for the bytes.
        assert!(run(all(b"<a><b>\xff</b></a>", 3)).is_err());
        assert!(run(all(b"<a x='\xff'/>", 3)).is_err());
    }

    #[test]
    fn an_error_quotes_nothing_from_the_stream() {
        for broken in [
            "<SECRET></wrong>",
            "<a></SECRET>",
            "</SECRET>",
            "<a><b>&SECRET;</b></a>",
            "<a><b>&#SECRET;</b></a>",
            "<a SECRET=1/>",
            "<a SECRET='1' SECRET='2'/>",
            "<a x='&SECRET;'/>",
            "<a><!SECRET></a>",
            "<a><b>SECRET",
        ] {
            let error = run(all(broken.as_bytes(), 3)).unwrap_err();
            assert!(!error.contains("SECRET"), "{broken}: {error}");
        }
    }

    #[test]
    fn an_element_over_the_limit_is_an_error_and_many_under_it_are_not() {
        let long = format!("<a><b>{}</b></a>", "x".repeat(MAX_ELEMENT + 20_000));
        let error = run(all(long.as_bytes(), 8192)).unwrap_err();
        assert!(error.contains("too long"), "{error}");
        let one = format!("<a><b>{}</b></a>\n", "x".repeat(MAX_ELEMENT / 2));
        assert_eq!(run(all(one.repeat(3).as_bytes(), 8192)).unwrap().len(), 3);
    }
}
