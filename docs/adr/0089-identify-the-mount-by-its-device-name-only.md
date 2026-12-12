# 0089. Identify the mount by its device name only

- Status: Accepted
- Date: 2026-12-12

## Context

[ADR 0004](0004-device-identity-and-roles.md) has the operator assign each role
a device name and, where published, a serial. The core checks the serial of the
camera and the filter wheel. It accepted `[mount] serial` too and never read
it, so an operator who set one got no check and no warning
([issue #286](https://github.com/ceebeelabs/postvorta/issues/286)).

[The mount research](../02-mount.md#not-verified) does not settle what
identifies the mount. A serial check on it has nothing verified to rest on.

## Decision

We will identify the mount by its device name only. This amends ADR 0004 for
the mount and in nothing else: the mount has no serial to assign or compare.
The configuration is refused if `[mount]` has a `serial`, whatever its value,
with a message that names the key and says why.

## Considered options

- **Refuse the key (chosen).** Nothing is silently ignored, and nothing rests
  on an unverified driver behavior.
- **Check `Serial Number.SN` as for the camera and wheel.** It is not known
  that the mount's driver publishes one. ADR 0004 also disconnects a device
  that does not match, and the core has no mount disconnect
  ([architecture, section 2](../07-architecture.md#2-device-interfaces)).
- **Keep accepting the key.** The operator may believe the mount is checked.

## Consequences

A configuration that sets `[mount] serial` stops startup until the line is
removed. The core cannot tell that another mount has taken the configured
device name. Revisit if a bench check finds something the driver publishes
that identifies the unit.

## References

- `crates/postvorta/src/config.rs`
- [docs/07-architecture.md](../07-architecture.md), section 10
- [Issue #286](https://github.com/ceebeelabs/postvorta/issues/286)
