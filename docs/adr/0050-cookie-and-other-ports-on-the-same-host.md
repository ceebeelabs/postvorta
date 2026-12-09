# 0050. The token cookie and other services on the same host name

- Status: Accepted
- Date: 2026-12-09

## Context

[ADR 0032](0032-network-exposure-and-token.md) has the browser exchange the token for a cookie. With wider access (issue #141) the operator reaches the core by a name such as the Mac's Bonjour name, and a browser's cookie rules do not obviously separate two servers on that name that differ only in port. The pull request that made a non-loopback `listen` stop startup asked that this be checked against RFC 6265 and decided before such an address is allowed.

What was checked: [RFC 6265, section 8.5](https://www.rfc-editor.org/rfc/rfc6265.html#section-8.5) states that cookies provide no isolation by port, so a browser sends the cookie to every port of the host name it was set for. The review of this change quoted that section; this environment's network could not fetch the RFC, so the author did not read it. The decision does not depend on the point: it holds either way.

## Decision

We will keep the cookie as it is: host-only (no `Domain` attribute, so it is kept for the exact name the operator logged in on and for no other name or device), `HttpOnly`, `SameSite=Strict`, `Path=/`, never `Secure` (plain HTTP). We treat every service on the Mac, on any port, as inside the trust of the operator who switched on wider access, and say so in the interface: in the login form, before the operator logs in, and in the warning shown while the core is reachable from the network. We will not rely on the cookie's name or port to separate anything.

What stays enforced regardless: the server refuses a request whose `Origin` is not `http://` followed by its own `Host`, so a page served by another port of the same name cannot make a browser command the core; and `Host` must be one of the configured names, so a name the operator did not list gets no answer.

## Considered options

- **Keep the host-only cookie (chosen).** One code path; the exposure is to other programs on the same Mac, which could already read the token file if they run as the same user.
- **Bearer token only on the network.** Browsers' `EventSource` cannot set a header ([architecture, section 6](../07-architecture.md#6-network-exposure-and-the-token)), so the interface would not work.
- **A cookie name that includes the port.** Does not stop a server from receiving a cookie of another name; it would only keep two cores from overwriting each other's.
- **A separate name per service (a name that only the core answers to).** Possible for the operator with `host_names`; not enforced.

## Consequences

A service of another user or program on the same host name and another port receives the cookie in requests the browser sends it, and so the token. Everything else of the plain-HTTP risk stays as in ADR 0032: anyone who can capture the network's traffic reads the token. Two cores on one name at different ports share the cookie name; the last login wins. Revisit with TLS, which would also allow `Secure`.

Not checked on hardware: a tablet browser with two ports on one name (bench #96).

## References

Issue #141; [ADR 0032](0032-network-exposure-and-token.md); `crates/postvorta/src/server.rs` (`login`, `guard`).
