//! Conversion between J2000 and the epoch of date, and offsets on the sphere
//! (ADR 0013; docs/02-mount.md).
//!
//! The crate is pure: it reads no clock, file or socket. It uses ERFA through
//! the `erfars` crate, which builds ERFA's C source, so a C compiler is needed
//! to build it. Nothing is implemented yet.
