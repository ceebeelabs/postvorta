//! Base64 (RFC 4648, the standard alphabet) a piece at a time. Whitespace
//! between characters is skipped, so line breaks are neither needed nor in the
//! way.

#[derive(Default)]
pub(super) struct Base64 {
    /// The bits of the group of four characters being read.
    bits: u32,
    /// How many characters of that group have been read, `=` included.
    have: u8,
    /// How many of them are `=`.
    padding: u8,
    /// A padded group was read; only whitespace may follow.
    ended: bool,
}

impl Base64 {
    /// Appends what `input` completes to `out`.
    pub fn decode(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<(), &'static str> {
        for &byte in input {
            let value = match byte {
                b' ' | b'\t' | b'\r' | b'\n' => continue,
                _ if self.ended => return Err("base64 goes on after its padding"),
                b'A'..=b'Z' => byte - b'A',
                b'a'..=b'z' => byte - b'a' + 26,
                b'0'..=b'9' => byte - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                b'=' if self.have >= 2 => {
                    self.padding += 1;
                    0
                }
                _ => return Err("not base64"),
            };
            if self.padding > 0 && byte != b'=' {
                return Err("base64 goes on after its padding");
            }
            self.bits = (self.bits << 6) | u32::from(value);
            self.have += 1;
            if self.have == 4 {
                let [_, bytes @ ..] = self.bits.to_be_bytes();
                let (kept, dropped) = bytes.split_at(3 - usize::from(self.padding));
                if dropped.iter().any(|&b| b != 0) {
                    return Err("base64 with bits set after its last byte");
                }
                out.extend_from_slice(kept);
                self.ended = self.padding > 0;
                (self.bits, self.have, self.padding) = (0, 0, 0);
            }
        }
        Ok(())
    }

    /// Whether the input so far ends between two groups.
    pub fn is_complete(&self) -> bool {
        self.have == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(input: &str, step: usize) -> Result<Vec<u8>, &'static str> {
        let mut base64 = Base64::default();
        let mut out = Vec::new();
        for piece in input.as_bytes().chunks(step) {
            base64.decode(piece, &mut out)?;
        }
        if base64.is_complete() {
            Ok(out)
        } else {
            Err("incomplete")
        }
    }

    #[test]
    fn the_vectors_of_rfc_4648_decode_however_they_are_split() {
        for (encoded, plain) in [
            ("", ""),
            ("Zg==", "f"),
            ("Zm8=", "fo"),
            ("Zm9v", "foo"),
            ("Zm9vYg==", "foob"),
            ("Zm9vYmE=", "fooba"),
            ("Zm9vYmFy", "foobar"),
            (" Zm9\nvYm\r\n\tE= \n", "fooba"),
        ] {
            for step in 1..10 {
                assert_eq!(decode(encoded, step).unwrap(), plain.as_bytes(), "{step}");
            }
        }
        assert_eq!(decode("+/8=", 4).unwrap(), [0xfb, 0xff]);
    }

    #[test]
    fn anything_else_is_refused() {
        for bad in [
            "Zg",
            "Zg=",
            "Z===",
            "====",
            "Zg=v",
            "Zg==Zg==",
            "Zm9v=",
            "Zh==",
            "Zm9=",
            "Zm-v",
            "Zm_v",
            "Zm9v&amp;",
            "Zm9\u{b5}",
        ] {
            for step in 1..6 {
                assert!(decode(bad, step).is_err(), "{bad} {step}");
            }
        }
    }
}
