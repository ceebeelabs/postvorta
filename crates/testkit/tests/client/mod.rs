//! A client that only matches strings, so the tests share no parsing with the
//! fake.

use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use postvorta_testkit::indi::FakeIndiServer;

pub const DEADLINE: Duration = Duration::from_secs(10);
/// How long a test listens before it concludes that nothing is coming.
pub const QUIET: Duration = Duration::from_millis(300);

pub struct Client {
    stream: TcpStream,
    pub unread: String,
}

impl Client {
    pub fn open(server: &FakeIndiServer) -> Self {
        let stream = TcpStream::connect(server.address()).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        Self {
            stream,
            unread: String::new(),
        }
    }

    pub fn send(&mut self, xml: &str) {
        self.stream.write_all(xml.as_bytes()).unwrap();
    }

    /// Reads once; false when the server closed the connection.
    pub fn fill(&mut self) -> bool {
        let mut chunk = [0; 4096];
        match self.stream.read(&mut chunk) {
            Ok(0) => false,
            Ok(n) => {
                self.unread
                    .push_str(std::str::from_utf8(&chunk[..n]).unwrap());
                true
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => true,
            Err(e) if e.kind() == ErrorKind::ConnectionReset => false,
            Err(e) => panic!("read failed: {e}"),
        }
    }

    /// The next whole top-level element named `tag`, skipping others.
    pub fn expect(&mut self, tag: &str) -> String {
        let start = Instant::now();
        loop {
            while let Some(element) = self.take() {
                if element.starts_with(&format!("<{tag} ")) {
                    return element;
                }
            }
            assert!(start.elapsed() < DEADLINE, "no <{tag}>: {}", self.unread);
            assert!(self.fill(), "closed before <{tag}>: {}", self.unread);
        }
    }

    // Not every test file that has this module uses it.
    #[allow(dead_code)]
    /// The next element named `tag` about the property `name`, skipping others.
    pub fn expect_property(&mut self, tag: &str, name: &str) -> String {
        loop {
            let element = self.expect(tag);
            if element.contains(&format!(r#"name="{name}""#)) {
                return element;
            }
        }
    }

    /// The fake ends each top-level element with a newline and indents
    /// everything inside it.
    pub fn take(&mut self) -> Option<String> {
        let mut end = 0;
        for line in self.unread.split_inclusive('\n') {
            end += line.len();
            let top_level_end = line.starts_with("</") || line.trim_end().ends_with("/>");
            if top_level_end && !line.starts_with(' ') && line.ends_with('\n') {
                let element = self.unread[..end].to_string();
                self.unread.drain(..end);
                return Some(element);
            }
        }
        None
    }

    pub fn assert_quiet(&mut self) {
        let start = Instant::now();
        while start.elapsed() < QUIET {
            assert!(self.fill(), "the connection closed");
        }
        assert_eq!(self.unread, "");
    }

    pub fn get_properties(&mut self) {
        self.send(r#"<getProperties version="1.7"/>"#);
    }
}
