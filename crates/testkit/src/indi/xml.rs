//! Just enough XML for a stream of INDI elements. Written for the fake alone:
//! it must not share code with the client it tests (ADR 0034).

/// Deeper than any INDI element.
const MAX_DEPTH: usize = 8;

/// One element as received.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Element {
    pub name: String,
    pub attributes: Vec<(String, String)>,
    pub children: Vec<Element>,
    /// The character data directly inside, without surrounding whitespace.
    pub text: String,
}

impl Element {
    /// The element written out again, to be passed on to another client.
    pub(super) fn to_bytes(&self) -> Vec<u8> {
        let mut out = String::new();
        self.write(&mut out, "");
        out.into_bytes()
    }

    fn write(&self, out: &mut String, indent: &str) {
        out.push_str(&format!("{indent}<{}", self.name));
        for (name, value) in &self.attributes {
            out.push_str(&format!(" {name}=\"{}\"", escape(value)));
        }
        out.push_str(">\n");
        if !self.text.is_empty() {
            out.push_str(&escape(&self.text));
            out.push('\n');
        }
        for child in &self.children {
            child.write(out, &format!("{indent}  "));
        }
        out.push_str(&format!("{indent}</{}>\n", self.name));
    }

    pub fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

pub(super) enum Stop {
    /// The bytes so far are the start of an element.
    Incomplete,
    Malformed(&'static str),
}

/// Parses the first element of `input`, returning it with the bytes it used.
pub(super) fn parse(input: &[u8]) -> Result<(Element, usize), Stop> {
    let mut reader = Reader { input, at: 0 };
    loop {
        reader.skip_space();
        if reader.eat(b"<?")? {
            reader.until(b"?>")?;
        } else if reader.eat(b"<!--")? {
            reader.until(b"-->")?;
        } else {
            break;
        }
    }
    let element = reader.element(0)?;
    Ok((element, reader.at))
}

struct Reader<'a> {
    input: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn peek(&self) -> Result<u8, Stop> {
        self.input.get(self.at).copied().ok_or(Stop::Incomplete)
    }

    fn skip_space(&mut self) {
        while self.peek().is_ok_and(|b| b.is_ascii_whitespace()) {
            self.at += 1;
        }
    }

    /// Consumes `token` if it comes next.
    fn eat(&mut self, token: &[u8]) -> Result<bool, Stop> {
        let rest = &self.input[self.at..];
        if rest.starts_with(token) {
            self.at += token.len();
            Ok(true)
        } else if token.starts_with(rest) {
            Err(Stop::Incomplete)
        } else {
            Ok(false)
        }
    }

    /// The bytes before `end`, consuming both.
    fn until(&mut self, end: &[u8]) -> Result<&'a [u8], Stop> {
        let rest = &self.input[self.at..];
        let found = rest
            .windows(end.len())
            .position(|w| w == end)
            .ok_or(Stop::Incomplete)?;
        self.at += found + end.len();
        Ok(&rest[..found])
    }

    fn name(&mut self) -> Result<String, Stop> {
        let start = self.at;
        while self.peek()?.is_ascii_alphanumeric() || b"_-.:".contains(&self.peek()?) {
            self.at += 1;
        }
        if self.at == start {
            return Err(Stop::Malformed("a name was expected"));
        }
        Ok(String::from_utf8_lossy(&self.input[start..self.at]).into_owned())
    }

    fn element(&mut self, depth: usize) -> Result<Element, Stop> {
        if depth > MAX_DEPTH {
            return Err(Stop::Malformed("elements nested too deeply"));
        }
        if !self.eat(b"<")? {
            return Err(Stop::Malformed("an element was expected"));
        }
        let mut element = Element {
            name: self.name()?,
            ..Element::default()
        };
        loop {
            self.skip_space();
            if self.eat(b"/>")? {
                return Ok(element);
            }
            if self.eat(b">")? {
                break;
            }
            let name = self.name()?;
            self.skip_space();
            if !self.eat(b"=")? {
                return Err(Stop::Malformed("an attribute without a value"));
            }
            self.skip_space();
            let quote = self.peek()?;
            if quote != b'"' && quote != b'\'' {
                return Err(Stop::Malformed("an unquoted attribute value"));
            }
            self.at += 1;
            let value = unescape(self.until(&[quote])?)?;
            element.attributes.push((name, value));
        }
        let mut text = String::new();
        loop {
            let start = self.at;
            while self.peek()? != b'<' {
                self.at += 1;
            }
            text.push_str(&unescape(&self.input[start..self.at])?);
            if self.eat(b"</")? {
                if self.name()? != element.name {
                    return Err(Stop::Malformed("mismatched end tag"));
                }
                self.skip_space();
                if !self.eat(b">")? {
                    return Err(Stop::Malformed("unterminated end tag"));
                }
                element.text = text.trim().to_string();
                return Ok(element);
            }
            if self.eat(b"<!--")? {
                self.until(b"-->")?;
            } else {
                element.children.push(self.element(depth + 1)?);
            }
        }
    }
}

fn unescape(raw: &[u8]) -> Result<String, Stop> {
    let mut rest = std::str::from_utf8(raw).map_err(|_| Stop::Malformed("not UTF-8"))?;
    let mut out = String::new();
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let (entity, after) = rest[at + 1..]
            .split_once(';')
            .ok_or(Stop::Malformed("unterminated entity"))?;
        let c = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => entity
                .strip_prefix("#x")
                .map(|hex| u32::from_str_radix(hex, 16))
                .or_else(|| entity.strip_prefix('#').map(str::parse))
                .and_then(Result::ok)
                .and_then(char::from_u32),
        };
        out.push(c.ok_or(Stop::Malformed("unknown entity"))?);
        rest = after;
    }
    out.push_str(rest);
    Ok(out)
}

pub(super) fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
