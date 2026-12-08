//! The HTTP server (ADR 0032; docs/07-architecture.md, section 6).
//!
//! Every request passes [`guard`]: its `Host`, its `Origin` and, but for the
//! login, its token. So an endpoint added to [`router`] is behind all three.
//! Requests are not logged.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::post;

use crate::token::{self, Token};

/// The port when the configuration names no address: the one
/// docs/config.example.toml shows.
const PORT: u16 = 8080;
const LOGIN: &str = "/api/login";
const COOKIE: &str = "postvorta_token";

/// Where to listen. A configured address that is not loopback is given back
/// as the error: access from other devices is not built.
pub(crate) fn address(configured: Option<SocketAddr>) -> Result<SocketAddr, SocketAddr> {
    let address = configured.unwrap_or_else(|| (Ipv4Addr::LOCALHOST, PORT).into());
    if address.ip().is_loopback() {
        Ok(address)
    } else {
        Err(address)
    }
}

struct Access {
    /// Where the token file is.
    folder: PathBuf,
    /// The names a request's `Host` may have.
    names: Vec<String>,
}

impl Access {
    fn token(&self) -> Result<Token, Response> {
        token::read(&self.folder).map_err(|_| {
            let said = "the token file cannot be used; `postvorta token` says why\n";
            (StatusCode::INTERNAL_SERVER_ERROR, said).into_response()
        })
    }
}

/// The server's routes, for one that listens on `ip`, with the token in
/// `folder`.
pub(crate) fn router(folder: PathBuf, ip: IpAddr) -> Router {
    let listening = match ip {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => format!("[{ip}]"),
    };
    let names = ["localhost", "127.0.0.1", "[::1]"]
        .map(String::from)
        .into_iter()
        .chain([listening])
        .collect();
    let access = Arc::new(Access { folder, names });
    Router::new()
        .route(LOGIN, post(login))
        // Named, so that the layer covers paths that do not exist too.
        .fallback(async || StatusCode::NOT_FOUND)
        .layer(middleware::from_fn_with_state(access.clone(), guard))
        .with_state(access)
}

async fn guard(State(access): State<Arc<Access>>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    // A page on another name that resolves to this Mac is refused here.
    let Some(host) = only(headers, header::HOST).filter(|host| is_ours(host, &access.names)) else {
        return (StatusCode::FORBIDDEN, "refused: Host\n").into_response();
    };
    // A browser says which page a request comes from. Only our own may ask,
    // and another port is another page. A script sends none.
    if headers.contains_key(header::ORIGIN)
        && !only(headers, header::ORIGIN)
            .is_some_and(|origin| origin.eq_ignore_ascii_case(&format!("http://{host}")))
    {
        return (StatusCode::FORBIDDEN, "refused: Origin\n").into_response();
    }
    if request.method() == Method::POST && request.uri().path() == LOGIN {
        return next.run(request).await;
    }
    let token = match access.token() {
        Ok(token) => token,
        Err(refusal) => return refusal,
    };
    if !presents(headers, &token) {
        let challenge = [(header::WWW_AUTHENTICATE, "Bearer")];
        return (StatusCode::UNAUTHORIZED, challenge, "token required\n").into_response();
    }
    next.run(request).await
}

/// The header's value, if there is exactly one and it is text.
fn only(headers: &HeaderMap, name: HeaderName) -> Option<&str> {
    let mut values = headers.get_all(name).iter();
    match (values.next(), values.next()) {
        (Some(value), None) => value.to_str().ok(),
        _ => None,
    }
}

/// Whether `host`, a name with or without a port, has one of `names`.
fn is_ours(host: &str, names: &[String]) -> bool {
    names.iter().any(|name| {
        let Some((start, rest)) = host.split_at_checked(name.len()) else {
            return false;
        };
        start.eq_ignore_ascii_case(name)
            && (rest.is_empty()
                || rest.strip_prefix(':').is_some_and(|port| {
                    !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())
                }))
    })
}

/// Whether the token is given as a bearer token or in our cookie.
fn presents(headers: &HeaderMap, token: &Token) -> bool {
    let bearer = headers
        .get_all(header::AUTHORIZATION)
        .iter()
        .filter_map(|value| value.to_str().ok()?.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, given)| given);
    let cookie = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .filter(|(name, _)| *name == COOKIE)
        .map(|(_, given)| given);
    bearer
        .chain(cookie)
        .any(|given| token.matches(given.as_bytes()))
}

/// The token in the body, as a JSON string, gets the cookie. `Secure` cannot
/// be set: the server speaks plain HTTP.
async fn login(State(access): State<Arc<Access>>, body: Bytes) -> Response {
    let token = match access.token() {
        Ok(token) => token,
        Err(refusal) => return refusal,
    };
    // A token is hex digits, so the string that holds one has no escapes.
    let right = body
        .trim_ascii()
        .strip_prefix(b"\"")
        .and_then(|rest| rest.strip_suffix(b"\""))
        .is_some_and(|given| token.matches(given));
    if !right {
        return (StatusCode::UNAUTHORIZED, "wrong token\n").into_response();
    }
    let cookie = format!(
        "{COOKIE}={}; HttpOnly; SameSite=Strict; Path=/",
        token.reveal()
    );
    (StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Here, because a test must not take the default port.
    #[test]
    fn loopback_unless_set_and_nothing_wider() {
        let at = |text: &str| text.parse::<SocketAddr>().unwrap();
        assert_eq!(address(None), Ok(at("127.0.0.1:8080")));
        for local in ["127.0.0.1:9000", "[::1]:9000"] {
            assert_eq!(address(Some(at(local))), Ok(at(local)));
        }
        for wider in ["0.0.0.0:9000", "[::]:9000", "192.0.2.1:9000"] {
            assert_eq!(address(Some(at(wider))), Err(at(wider)));
        }
    }

    #[test]
    fn the_listen_address_is_a_host_name_too() {
        let names = ["localhost".to_string(), "127.0.0.2".to_string()];
        assert!(is_ours("127.0.0.2:8080", &names));
        assert!(!is_ours("127.0.0.3:8080", &names));
        assert!(!is_ours("127.0.0.20", &names));
    }
}
