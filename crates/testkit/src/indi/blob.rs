//! The default image and the `setBLOBVector` that carries one.

use super::xml::escape;

/// Characters per line, as the driver writes them (docs/01-indi.md, "Image
/// data").
const LINE: usize = 72;

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let mut word = [0; 4];
        word[1..=group.len()].copy_from_slice(group);
        let word = u32::from_be_bytes(word);
        for i in 0..4 {
            if i <= group.len() {
                let index = (word >> (18 - 6 * i)) & 0x3f;
                out.push(char::from(ALPHABET[index as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// What is wrong with one delivery.
#[derive(Debug, Clone, Copy)]
pub(super) enum BlobFault {
    /// Only this many bytes of content, in an element that closes properly.
    Short(usize),
    /// The element stops after this many bytes of content.
    Cut(usize),
    /// Like `Cut`, with the connection left open.
    Stall(usize),
}

/// `size` and `enclen` always describe the whole image, whatever the fault.
/// `plain` is the server's other path: one line of base64 and no `enclen`.
pub(super) fn message(
    device: &str,
    name: &str,
    image: &[u8],
    fault: Option<BlobFault>,
    plain: bool,
) -> Vec<u8> {
    let size = image.len();
    let encoded_length = size.div_ceil(3) * 4;
    let sent = match fault {
        Some(BlobFault::Short(n) | BlobFault::Cut(n) | BlobFault::Stall(n)) => {
            &image[..n.min(size)]
        }
        None => image,
    };
    let (device, name) = (escape(device), escape(name));
    let enclen = if plain {
        String::new()
    } else {
        format!(" enclen=\"{encoded_length}\"")
    };
    let mut out = format!(
        "<setBLOBVector device=\"{device}\" name=\"{name}\" state=\"Ok\">\n  \
         <oneBLOB name=\"{name}\" size=\"{size}\"{enclen} format=\".fits\">\n"
    );
    let encoded = base64(sent);
    let line = if plain { encoded.len().max(1) } else { LINE };
    for line in encoded.as_bytes().chunks(line) {
        out.extend(line.iter().map(|&b| char::from(b)));
        out.push('\n');
    }
    if !matches!(fault, Some(BlobFault::Cut(_) | BlobFault::Stall(_))) {
        out.push_str("  </oneBLOB>\n</setBLOBVector>\n");
    }
    out.into_bytes()
}

/// What an exposure was asked for with. A `None` leaves its card as it is.
#[derive(Debug, Clone, Copy)]
pub(super) struct Asked {
    pub kind: Option<&'static str>,
    pub seconds: f64,
    pub gain: Option<f64>,
    pub offset: Option<f64>,
}

/// Rewrites the `IMAGETYP`, `EXPTIME`, `GAIN` and `OFFSET` cards of the first
/// header block, if it has them.
pub(super) fn say_what_was_asked(image: &mut [u8], asked: Asked) {
    let Asked {
        kind,
        seconds,
        gain,
        offset,
    } = asked;
    for card in image.as_chunks_mut::<80>().0.iter_mut().take(36) {
        let text = match (&card[..9], kind, gain, offset) {
            (b"IMAGETYP=", Some(kind), ..) => format!("IMAGETYP= '{kind}'"),
            (b"EXPTIME =", ..) => format!("EXPTIME = {seconds:>20}"),
            (b"GAIN    =", _, Some(gain), _) => format!("GAIN    = {gain:>20}"),
            (b"OFFSET  =", .., Some(offset)) => format!("OFFSET  = {offset:>20}"),
            _ => continue,
        };
        card.copy_from_slice(format!("{text:<80}").as_bytes());
    }
}

/// A 4 by 4 image of 16-bit unsigned pixels with the values 0 to 15: one
/// header block and one data block. Generated here, from no camera.
pub(super) fn tiny_fits() -> Vec<u8> {
    let cards = [
        "SIMPLE  =                    T",
        "BITPIX  =                   16",
        "NAXIS   =                    2",
        "NAXIS1  =                    4",
        "NAXIS2  =                    4",
        "BZERO   =                32768",
        "BSCALE  =                    1",
        "END",
    ];
    let header: String = cards.iter().map(|card| format!("{card:<80}")).collect();
    let mut fits = format!("{header:<2880}").into_bytes();
    for pixel in 0..16_u16 {
        // Stored signed: the value minus BZERO.
        fits.extend((pixel ^ 0x8000).to_be_bytes());
    }
    fits.resize(5760, 0);
    fits
}
