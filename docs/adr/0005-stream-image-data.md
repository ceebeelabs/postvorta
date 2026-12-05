# 0005. Stream image data over a separate INDI connection

- Status: Proposed
- Date: 2026-12-05

## Context

Over TCP a 16-megapixel 16-bit FITS frame is about 44 MB of base64 (arithmetic,
not measured). `indiserver` by default disconnects a client more than 128 MiB
behind. The driver's FITS headers can include site coordinates.

## Decision

We will use two connections: one for control, and one that enables only the
imaging camera's `CCD1` with `Only`. We will request FITS with compression off
and upload to the client. We will decode base64 incrementally into the temporary
file, never holding the whole frame as text, and accept it only when the element
closes, the length equals `size` and the FITS validates. The exposure's `Ok`
state does not mean a frame was saved. Capture does not wait for any interface
client. The committed file has site coordinates removed unless the operator opts
in. docs/05-fits.md decides its headers and settles the exact rewrite and
validation before the capture code is written.

## Considered options

- **Two connections, streaming decode (chosen).** Bounded memory, and control
  messages are not delayed by image bytes.
- **One connection with `Also`.** Simpler, but a frame delays state updates.
- **Buffer the whole BLOB.** About 77 MB per frame in the client.
- **Compression.** Needs fpack decoding, with no benefit expected on loopback.
- **Driver writes the file (`UPLOAD_LOCAL`).** The driver, not the core, would
  control the frame commit.
- **Shared memory.** Off by default on Apple.

## Consequences

The INDI client needs its own incremental handling of `oneBLOB`. A lost image
connection loses the frame in flight; it is reported, and retaking it is safe
only once the camera's state is known. Revisit if bench check B11 shows loopback
transfer is too slow.

## References

- docs/01-indi.md, "Image data"
- docs/charter.md, rules 3 and 4
