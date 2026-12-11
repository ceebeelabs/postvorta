//! The HTTP server (ADR 0031, ADR 0032; docs/07-architecture.md, sections 5
//! and 6).
//!
//! Every request passes [`guard`]: its `Host`, its `Origin` and, but for the
//! login and for reading the interface's own files, its token. So an endpoint
//! added to [`router`] is behind all three. Requests are not logged.
//!
//! The interface is the files of `ui/`, compiled in (ADR 0033). They are the
//! same for everyone and hold no secret.
//!
//! No client may hold the server up: [`Limits`] bounds how many connections
//! and event streams there are and how long each may take.

use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, HeaderName, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures_core::Stream;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::time::{Sleep, sleep, timeout};

use crate::commands::{Commands, Reply, Submitted};
use crate::preview::Previews;
use crate::token::{Checked, Checker, Token};

/// The port when the configuration names no address: the one
/// docs/config.example.toml shows.
const PORT: u16 = 8080;
const LOGIN: &str = "/api/login";
const COOKIE: &str = "postvorta_token";
/// The longest request body. A plan is far shorter.
const LONGEST_BODY: usize = 64 * 1024;
/// How long a browser keeps the cookie, in seconds: the operator logs in once
/// per browser (ADR 0032). A year is a choice; rotating the token ends the
/// cookie sooner.
const COOKIE_SECONDS: u32 = 365 * 24 * 60 * 60;

/// The interface: its paths, their types and their text.
const ASSETS: [(&str, &str, &str); 4] = [
    (
        "/",
        "text/html; charset=utf-8",
        include_str!("../ui/index.html"),
    ),
    (
        "/app.js",
        "text/javascript; charset=utf-8",
        include_str!("../ui/app.js"),
    ),
    (
        "/style.css",
        "text/css; charset=utf-8",
        include_str!("../ui/style.css"),
    ),
    // A browser asks for it on every load; empty, it logs no error.
    ("/favicon.ico", "image/x-icon", ""),
];
/// The page loads and asks only from where it came, is in no frame, and no
/// form of it is sent anywhere, so the token cannot end up in a URL.
const POLICY: &str = "default-src 'self'; base-uri 'none'; form-action 'none'; \
                      frame-ancestors 'none'; object-src 'none'";

/// Bounds on what clients may take. The figures are choices, not
/// measurements.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Connections at once. A further one waits to be accepted.
    pub connections: usize,
    /// Event streams at once; fewer than the connections, so that streams
    /// cannot keep a command or a Stop out.
    pub streams: usize,
    /// How long a connection may take to send a request's head, from when it
    /// is waited for: this also ends an idle connection.
    pub head: Duration,
    /// How long a request's body may take.
    pub body: Duration,
    /// How long a client may take nothing of what is being written to it.
    pub stall: Duration,
    /// How often a quiet event stream sends a named `alive` event, which the
    /// page hears and a comment it would not. The page calls its view stale
    /// when nothing comes for three times this.
    pub heartbeat: Duration,
    /// How often an open event stream looks at the token again, so that a
    /// rotation ends it within this time and not only at the next change of
    /// the state.
    pub token_check: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            connections: 64,
            streams: 16,
            head: Duration::from_secs(10),
            body: Duration::from_secs(10),
            stall: Duration::from_secs(30),
            heartbeat: Duration::from_secs(5),
            token_check: Duration::from_secs(1),
        }
    }
}

/// Where the core listens and the names a request's `Host` may have: the one
/// decision that every bind and every `Host` check follows from.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Listening {
    pub address: SocketAddr,
    /// Whether other devices can reach the address. Only a configured or
    /// command line address that is not loopback makes this so.
    pub network: bool,
    /// Lowercase, without a port.
    pub names: Vec<String>,
}

/// Where to listen, from the address the operator set, if any, and the `Host`
/// names they configured. Without an address it is loopback: a wider one is
/// never inferred. An address that names no device (`0.0.0.0`, `::`) gives no
/// name a client could put in `Host`, so it needs a configured one: the
/// address given back as the error.
pub(crate) fn listening(
    configured: Option<SocketAddr>,
    host_names: &[String],
) -> Result<Listening, SocketAddr> {
    let address = configured.unwrap_or_else(|| (Ipv4Addr::LOCALHOST, PORT).into());
    let network = !address.ip().is_loopback();
    if network && address.ip().is_unspecified() && host_names.is_empty() {
        return Err(address);
    }
    let listening = match address.ip() {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => format!("[{}]", crate::config::ipv6_text(ip)),
    };
    let mut names: Vec<String> = Vec::new();
    let own = ["localhost", "127.0.0.1", "[::1]"].map(String::from);
    let listened = (!address.ip().is_unspecified()).then_some(listening);
    for name in own
        .into_iter()
        .chain(listened)
        .chain(host_names.iter().cloned())
    {
        let name = name.to_ascii_lowercase();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    Ok(Listening {
        address,
        network,
        names,
    })
}

/// Said at startup, and logged, when `host_names` is set and the address is
/// loopback: `host_names` alone widens nothing.
pub(crate) const HOST_NAMES_ON_LOOPBACK: &str = "`host_names` is set, but the core listens on \
     loopback only, so other devices cannot reach it; only `listen` or `--listen` opens the core \
     to other devices";

/// What the startup message says of where the core can be reached.
pub(crate) fn reach(network: bool) -> &'static str {
    if network {
        "reachable from the network, over plain HTTP"
    } else {
        "reachable from this Mac only"
    }
}

struct Access {
    token: Checker,
    /// The names a request's `Host` may have.
    names: Vec<String>,
    commands: Arc<Commands>,
    snapshots: watch::Receiver<Arc<str>>,
    previews: Previews,
    streams: Arc<Semaphore>,
    limits: Limits,
}

impl Access {
    async fn token(&self) -> Result<Arc<Token>, Response> {
        match self.token.current().await {
            Checked::Token(token) => Ok(token),
            other => Err(Self::refusal(&other)),
        }
    }

    /// What a check that gave no token is answered with.
    fn refusal(checked: &Checked) -> Response {
        match checked {
            Checked::TimedOut => {
                let said = "the token file could not be checked in time; try again\n";
                (StatusCode::SERVICE_UNAVAILABLE, said).into_response()
            }
            _ => {
                let said = "the token file cannot be used; `postvorta token` says why\n";
                (StatusCode::INTERNAL_SERVER_ERROR, said).into_response()
            }
        }
    }

    /// The body, if it comes in time and is not too long.
    async fn body(&self, body: Body) -> Result<Bytes, Response> {
        let read = axum::body::to_bytes(body, LONGEST_BODY);
        match timeout(self.limits.body, read).await {
            Ok(Ok(bytes)) => Ok(bytes),
            Ok(Err(_)) => {
                let said = "the body is too long or was cut short\n";
                Err((StatusCode::PAYLOAD_TOO_LARGE, said).into_response())
            }
            Err(_) => Err((StatusCode::REQUEST_TIMEOUT, "the body is too slow\n").into_response()),
        }
    }
}

/// The server's routes, for one whose `Host` may have one of `names`.
pub(crate) fn router(
    token: Checker,
    names: Vec<String>,
    commands: Arc<Commands>,
    snapshots: watch::Receiver<Arc<str>>,
    previews: Previews,
    limits: Limits,
) -> Router {
    let access = Arc::new(Access {
        token,
        names,
        commands,
        snapshots,
        previews,
        streams: Arc::new(Semaphore::new(limits.streams)),
        limits,
    });
    let interface = ASSETS
        .into_iter()
        .fold(Router::new(), |router, (path, kind, text)| {
            router.route(path, get(move || async move { asset(kind, text) }))
        });
    interface
        .route(LOGIN, post(login))
        .route("/api/commands", post(command))
        .route("/api/stop", post(stop))
        .route("/api/events", get(events))
        .route("/api/preview/{name}", get(preview))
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
    let path = request.uri().path();
    let reads = [Method::GET, Method::HEAD].contains(request.method());
    if (request.method() == Method::POST && path == LOGIN)
        || (reads && ASSETS.iter().any(|(asset, ..)| *asset == path))
    {
        return next.run(request).await;
    }
    let token = match access.token.current().await {
        Checked::Token(token) => token,
        // ADR 0051: a Stop alone is accepted while the check is stuck, with the
        // last token a check verified. With none yet, it is refused.
        Checked::TimedOut
            if request.method() == Method::POST
                && path == "/api/stop"
                && access
                    .token
                    .last_verified()
                    .is_some_and(|last| presents(request.headers(), &last)) =>
        {
            return next.run(request).await;
        }
        other => return Access::refusal(&other),
    };
    if !presents(request.headers(), &token) {
        let challenge = [(header::WWW_AUTHENTICATE, "Bearer")];
        return (StatusCode::UNAUTHORIZED, challenge, "token required\n").into_response();
    }
    next.run(request).await
}

fn asset(kind: &'static str, text: &'static str) -> Response {
    let headers = [
        (header::CONTENT_TYPE, kind),
        (header::CONTENT_SECURITY_POLICY, POLICY),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        // So that a newer Postvorta's page is the one shown.
        (header::CACHE_CONTROL, "no-store"),
    ];
    (headers, text).into_response()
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
async fn login(State(access): State<Arc<Access>>, body: Body) -> Response {
    let body = match access.body(body).await {
        Ok(body) => body,
        Err(refusal) => return refusal,
    };
    let token = match access.token().await {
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
        "{COOKIE}={}; HttpOnly; SameSite=Strict; Path=/; Max-Age={COOKIE_SECONDS}",
        token.reveal()
    );
    (StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]).into_response()
}

fn answer(reply: Reply) -> Response {
    let status = StatusCode::from_u16(reply.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let json = [(header::CONTENT_TYPE, "application/json")];
    (status, json, reply.body.to_string()).into_response()
}

/// One command (ADR 0009). A client that goes away takes nothing back.
async fn command(State(access): State<Arc<Access>>, body: Body) -> Response {
    let body = match access.body(body).await {
        Ok(body) => body,
        Err(refusal) => return refusal,
    };
    match access.commands.submit(&body) {
        Submitted::Answered(reply) => answer(reply),
        Submitted::Waiting(reply) => match reply.await {
            Ok(reply) => answer(reply),
            Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, "the core is gone\n").into_response(),
        },
    }
}

/// The operator's Stop. It needs the token and nothing else: no run ID, no
/// prompt and no body, so none is read.
async fn stop(State(access): State<Arc<Access>>) -> Response {
    answer(access.commands.stop())
}

/// The preview of the last frame, as held in memory. Another frame's, or one
/// not made yet, is not found.
async fn preview(State(access): State<Arc<Access>>, Path(name): Path<String>) -> Response {
    let png = name
        .strip_suffix(".png")
        .and_then(|frame| access.previews.png(frame));
    match png {
        Some(png) => (
            [
                (header::CONTENT_TYPE, "image/png"),
                // The picture of a frame never changes, but what the name
                // answers for does not stay.
                (header::CACHE_CONTROL, "no-store"),
            ],
            Bytes::copy_from_slice(&png),
        )
            .into_response(),
        None => (StatusCode::NOT_FOUND, "no preview of that frame\n").into_response(),
    }
}

/// The state as server-sent events, each a whole snapshot, the first as soon
/// as there is one.
async fn events(State(access): State<Arc<Access>>, headers: HeaderMap) -> Response {
    let Ok(permit) = access.streams.clone().try_acquire_owned() else {
        let said = "too many event streams are open\n";
        return (StatusCode::SERVICE_UNAVAILABLE, said).into_response();
    };
    // The receiver kept in `access` never reads, so to its clone the latest
    // snapshot is new, and while there is none the stream waits.
    let snapshots = access.snapshots.clone();
    let beat = KeepAlive::new()
        .interval(access.limits.heartbeat)
        .event(Event::default().event("alive").data("alive"));
    let subscriber = Subscriber {
        snapshots,
        headers,
        access,
        _permit: permit,
    };
    Sse::new(Feed(Box::pin(subscriber.next())))
        .keep_alive(beat)
        .into_response()
}

struct Subscriber {
    snapshots: watch::Receiver<Arc<str>>,
    /// What the request presented, checked again before each event.
    headers: HeaderMap,
    access: Arc<Access>,
    _permit: OwnedSemaphorePermit,
}

impl Subscriber {
    /// The latest snapshot, once there is one this client has not had. `None`
    /// ends the stream: the core is gone, or the token was changed (looked for
    /// every [`Limits::token_check`], and before each event).
    async fn next(mut self) -> Option<(Event, Self)> {
        loop {
            let changed = tokio::select! {
                changed = self.snapshots.changed() => {
                    changed.ok()?;
                    true
                }
                () = tokio::time::sleep(self.access.limits.token_check) => false,
            };
            let token = self.access.token().await.ok()?;
            if !presents(&self.headers, &token) {
                return None;
            }
            if changed {
                // Cloned at once, so that the borrow never holds the core up.
                let latest = self.snapshots.borrow_and_update().clone();
                return Some((Event::default().data(&*latest), self));
            }
        }
    }
}

type Waiting = Pin<Box<dyn Future<Output = Option<(Event, Subscriber)>> + Send>>;

struct Feed(Waiting);

impl Stream for Feed {
    type Item = Result<Event, std::convert::Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.0.as_mut().poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => {
                // Polled again, it stays ended.
                self.0 = Box::pin(std::future::ready(None));
                Poll::Ready(None)
            }
            Poll::Ready(Some((event, subscriber))) => {
                self.0 = Box::pin(subscriber.next());
                Poll::Ready(Some(Ok(event)))
            }
        }
    }
}

/// Accepts connections and answers them until the process ends.
pub(crate) async fn serve(listener: TcpListener, router: Router, limits: Limits) {
    let slots = Arc::new(Semaphore::new(limits.connections));
    loop {
        // The semaphore is never closed.
        let Ok(slot) = slots.clone().acquire_owned().await else {
            return;
        };
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            // Out of file descriptors, or a connection that was given up.
            Err(_) => {
                sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let router = router.clone();
        tokio::spawn(async move {
            let _slot = slot;
            let io = TokioIo::new(Stalling::new(stream, limits.stall));
            let connection = hyper::server::conn::http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(limits.head)
                .serve_connection(io, TowerToHyperService::new(router));
            // A connection that fails is the client's matter.
            let _ = connection.await;
        });
    }
}

/// A connection that fails if the client takes nothing for too long. Reading
/// is bounded by the request's own limits.
struct Stalling {
    stream: TcpStream,
    limit: Duration,
    /// Running while a write waits.
    waiting: Option<Pin<Box<Sleep>>>,
}

impl Stalling {
    fn new(stream: TcpStream, limit: Duration) -> Self {
        Self {
            stream,
            limit,
            waiting: None,
        }
    }

    fn bounded<T>(
        &mut self,
        cx: &mut Context<'_>,
        done: Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        if done.is_ready() {
            self.waiting = None;
            return done;
        }
        let limit = self.limit;
        let waiting = self.waiting.get_or_insert_with(|| Box::pin(sleep(limit)));
        match waiting.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(Err(io::ErrorKind::TimedOut.into())),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl AsyncRead for Stalling {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buffer)
    }
}

impl AsyncWrite for Stalling {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let done = Pin::new(&mut self.stream).poll_write(cx, bytes);
        self.bounded(cx, done)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let done = Pin::new(&mut self.stream).poll_flush(cx);
        self.bounded(cx, done)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let done = Pin::new(&mut self.stream).poll_shutdown(cx);
        self.bounded(cx, done)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    fn names(listen: &str, configured: &[&str]) -> Result<Vec<String>, SocketAddr> {
        let configured: Vec<String> = configured.iter().map(|name| name.to_string()).collect();
        listening(Some(at(listen)), &configured).map(|listening| listening.names)
    }

    // Here, because a test must not take the default port.
    #[test]
    fn without_an_address_it_is_loopback_and_never_the_network() {
        let default = listening(None, &[]).unwrap();
        assert_eq!(default.address, at("127.0.0.1:8080"));
        assert!(!default.network);
        // Names alone widen nothing.
        let named = listening(None, &["mac.local".to_string()]).unwrap();
        assert_eq!(named.address, at("127.0.0.1:8080"));
        assert!(!named.network);
        for local in ["127.0.0.1:9000", "[::1]:9000"] {
            let listening = listening(Some(at(local)), &[]).unwrap();
            assert_eq!(listening.address, at(local));
            assert!(!listening.network, "{local}");
        }
    }

    #[test]
    fn an_address_that_is_set_and_not_loopback_is_the_network() {
        for wider in [
            "0.0.0.0:9000",
            "[::]:9000",
            "192.0.2.1:9000",
            "[2001:db8::1]:9000",
        ] {
            let listening = listening(Some(at(wider)), &["mac.local".to_string()]).unwrap();
            assert_eq!(listening.address, at(wider));
            assert!(listening.network, "{wider}");
        }
    }

    #[test]
    fn the_names_are_ours_and_the_configured_ones_and_the_address_if_it_names_a_device() {
        assert_eq!(
            names("192.0.2.1:9000", &[]).unwrap(),
            ["localhost", "127.0.0.1", "[::1]", "192.0.2.1"]
        );
        assert_eq!(
            names("[2001:db8::1]:9000", &[]).unwrap(),
            ["localhost", "127.0.0.1", "[::1]", "[2001:db8::1]"]
        );
        // Not twice, and not in the case it was written.
        assert_eq!(
            names("0.0.0.0:9000", &["Mac.local", "mac.LOCAL", "localhost"]).unwrap(),
            ["localhost", "127.0.0.1", "[::1]", "mac.local"]
        );
        // Nothing that says "any address" is a name a client sends.
        assert!(
            !names("[::]:9000", &["mac.local"])
                .unwrap()
                .contains(&"[::]".to_string())
        );
    }

    #[test]
    fn an_ipv6_name_is_matched_as_a_browser_writes_it() {
        let mut configured = Vec::new();
        for written in [
            "[2001:0DB8::7]",
            "[2001:db8:0:0:0:0:0:7]",
            "[::ffff:192.0.2.1]",
        ] {
            configured.push(crate::config::canonical_host_name(written));
        }
        assert_eq!(
            configured,
            ["[2001:db8::7]", "[2001:db8::7]", "[::ffff:c000:201]"]
        );
        let names = listening(Some(at("[::]:8080")), &configured).unwrap().names;
        for host in ["[2001:db8::7]:8080", "[::ffff:c000:201]"] {
            assert!(is_ours(host, &names), "{host}");
        }
        assert!(!is_ours("[2001:0db8::7]:8080", &names));
        // The listen address too, whatever its spelling.
        let names = names_of("[2001:0db8:0:0:0:0:0:7]:9000");
        assert!(is_ours("[2001:db8::7]:9000", &names));
    }

    fn names_of(listen: &str) -> Vec<String> {
        listening(Some(at(listen)), &[]).unwrap().names
    }

    #[test]
    fn an_address_that_names_no_device_stops_without_a_configured_name() {
        assert_eq!(names("0.0.0.0:9000", &[]), Err(at("0.0.0.0:9000")));
        assert_eq!(names("[::]:9000", &[]), Err(at("[::]:9000")));
        assert!(names("0.0.0.0:9000", &["mac.local"]).is_ok());
    }

    #[test]
    fn a_host_is_ours_if_it_has_a_name_of_ours_and_only_that() {
        let names = names("192.0.2.1:9000", &["mac.local"]).unwrap();
        for host in [
            "mac.local",
            "MAC.local:9000",
            "192.0.2.1:1",
            "localhost:8080",
        ] {
            assert!(is_ours(host, &names), "{host}");
        }
        for host in [
            "192.0.2.2",
            "192.0.2.10",
            "mac.local.attacker.example",
            "attacker.example",
            "mac.local:",
            "mac.local:80a",
            "xmac.local",
            "",
        ] {
            assert!(!is_ours(host, &names), "{host}");
        }
    }

    /// The server's own `guard`, as it is when the core listens on `listen`
    /// with `configured` names, asked on a loopback port: what is checked
    /// does not depend on the address the socket has.
    mod guarded {
        use std::sync::Arc;

        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        use super::*;
        use crate::token;

        struct Folder(std::path::PathBuf);

        impl Drop for Folder {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        /// The status of each request, in order, one connection each.
        fn statuses(
            listen: &str,
            configured: &[&str],
            requests: &[&dyn Fn(&str) -> String],
        ) -> Vec<u16> {
            static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let count = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("postvorta-guard-{}-{count}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            let folder = Folder(path);
            let token = token::read_or_create(&folder.0)
                .unwrap()
                .reveal()
                .to_owned();
            let checker = token::Checker::start(folder.0.clone()).unwrap();
            let configured: Vec<String> = configured.iter().map(|name| name.to_string()).collect();
            let names = listening(Some(at(listen)), &configured).unwrap().names;
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let address = listener.local_addr().unwrap();
                let (commands, _inbox) = Commands::new("a-run".to_owned());
                let (_published, snapshots) = watch::channel(Arc::<str>::from("{}"));
                let router = router(
                    checker,
                    names,
                    commands,
                    snapshots,
                    Previews::new(),
                    Limits::default(),
                );
                let ask = async {
                    let mut seen = Vec::new();
                    for request in requests {
                        let mut stream = TcpStream::connect(address).await.unwrap();
                        stream.write_all(request(&token).as_bytes()).await.unwrap();
                        let mut answer = String::new();
                        stream.read_to_string(&mut answer).await.unwrap();
                        seen.push(answer[9..12].parse().unwrap());
                    }
                    seen
                };
                tokio::select! {
                    () = serve(listener, router, Limits::default()) => panic!("the server ended"),
                    seen = ask => seen,
                }
            })
        }

        fn probe(host: &str, authorization: Option<&str>) -> impl Fn(&str) -> String {
            let host = host.to_string();
            let authorization = authorization.map(str::to_string);
            move |token: &str| {
                let authorization = authorization
                    .as_deref()
                    .map(|given| {
                        let given = if given == "right" { token } else { given };
                        format!("Authorization: Bearer {given}\r\n")
                    })
                    .unwrap_or_default();
                format!(
                    "GET /api/probe HTTP/1.1\r\nHost: {host}\r\n{authorization}Connection: close\r\n\r\n"
                )
            }
        }

        /// A server whose token check runs a stand-in program that hangs
        /// while the file `marker` exists and ends at once otherwise, with a
        /// deadline of a third of a second.
        fn stuck_rig(
            name: &str,
            body: impl AsyncFnOnce(&Folder, &dyn Fn(&str, &str, &str) -> String, SocketAddr),
        ) {
            let path =
                std::env::temp_dir().join(format!("postvorta-stuck-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            let folder = Folder(path);
            token::read_or_create(&folder.0).unwrap();
            let marker = folder.0.join("hang");
            let check = token::Check::with(
                "/bin/sh",
                &[
                    "-c",
                    "if [ -e \"$0\" ]; then exec sleep 30; fi",
                    marker.to_str().unwrap(),
                ],
                Duration::from_millis(300),
            );
            let checker = token::Checker::start_with(folder.0.clone(), check).unwrap();
            let names = listening(Some(at("127.0.0.1:9000")), &[]).unwrap().names;
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let address = listener.local_addr().unwrap();
                let (commands, _inbox) = Commands::new("a-run".to_owned());
                let (_published, snapshots) = watch::channel(Arc::<str>::from("{}"));
                let router = router(
                    checker,
                    names,
                    commands,
                    snapshots,
                    Previews::new(),
                    Limits::default(),
                );
                let request = |verb: &str, path: &str, token: &str| {
                    format!(
                        "{verb} {path} HTTP/1.1\r\nHost: 127.0.0.1:9000\r\n\
                         Authorization: Bearer {token}\r\nContent-Length: 0\r\n\
                         Connection: close\r\n\r\n"
                    )
                };
                tokio::select! {
                    () = serve(listener, router, Limits::default()) => panic!("the server ended"),
                    () = body(&folder, &request, address) => {},
                }
            });
        }

        async fn status(address: SocketAddr, request: String) -> u16 {
            let mut stream = TcpStream::connect(address).await.unwrap();
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut answer = String::new();
            stream.read_to_string(&mut answer).await.unwrap();
            answer[9..12].parse().unwrap()
        }

        /// The status of `request` once the check answers it, asked again
        /// while it is 503. A look at the file may run past the request that
        /// asked for it: one that began while the program hung goes on until
        /// the deadline ends it, and a loaded machine can be slow to start
        /// the program.
        async fn once_checked(address: SocketAddr, request: String) -> u16 {
            let asking = async {
                loop {
                    let seen = status(address, request.clone()).await;
                    if seen != 503 {
                        return seen;
                    }
                }
            };
            timeout(Duration::from_secs(30), asking)
                .await
                .expect("the check never answered")
        }

        fn current(folder: &Folder) -> String {
            token::read(&folder.0).unwrap().reveal().to_owned()
        }

        #[test]
        fn a_stuck_check_refuses_a_command_within_the_deadline_and_the_next_looks_again() {
            stuck_rig("command", async |folder, request, address| {
                std::fs::write(folder.0.join("hang"), "").unwrap();
                token::rotate(&folder.0).unwrap();
                let right = current(folder);
                let command_now = request("POST", "/api/commands", &right);
                let began = std::time::Instant::now();
                assert_eq!(status(address, command_now.clone()).await, 503);
                assert!(began.elapsed() < Duration::from_secs(3));
                // The check answers: the next request is looked at again.
                std::fs::remove_file(folder.0.join("hang")).unwrap();
                // 400: the token passed, and the request has no command.
                assert_eq!(once_checked(address, command_now).await, 400);
            });
        }

        #[test]
        fn stop_is_refused_by_a_stuck_check_when_no_token_was_verified() {
            stuck_rig("unverified", async |folder, request, address| {
                std::fs::write(folder.0.join("hang"), "").unwrap();
                let right = current(folder);
                let stop = request("POST", "/api/stop", &right);
                assert_eq!(status(address, stop).await, 503);
            });
        }

        #[test]
        fn stop_with_the_last_verified_token_is_sent_while_the_check_is_stuck() {
            stuck_rig("last", async |folder, request, address| {
                let verified = current(folder);
                let first = request("POST", "/api/stop", &verified);
                assert_eq!(once_checked(address, first).await, 200);
                std::fs::write(folder.0.join("hang"), "").unwrap();
                token::rotate(&folder.0).unwrap();
                // Still stuck: the same token goes on being the last verified.
                assert_eq!(
                    status(address, request("POST", "/api/stop", &verified)).await,
                    200
                );
                // Only Stop, and only by that token.
                let wrong = "0".repeat(32);
                assert_eq!(
                    status(address, request("POST", "/api/stop", &wrong)).await,
                    503
                );
                let new = current(folder);
                assert_eq!(
                    status(address, request("POST", "/api/stop", &new)).await,
                    503
                );
                assert_eq!(
                    status(address, request("POST", "/api/commands", &verified)).await,
                    503
                );
                assert_eq!(
                    status(address, request("GET", "/api/stop", &verified)).await,
                    503
                );
                // Once the check answers, the rotated-away token is refused.
                // Until then a Stop with it is still sent, so wait with a
                // request that has no such exception. 404: it passed.
                std::fs::remove_file(folder.0.join("hang")).unwrap();
                let probe = request("GET", "/api/probe", &new);
                assert_eq!(once_checked(address, probe).await, 404);
                assert_eq!(
                    status(address, request("POST", "/api/stop", &verified)).await,
                    401
                );
                assert_eq!(
                    status(address, request("POST", "/api/stop", &new)).await,
                    200
                );
            });
        }

        #[test]
        fn the_token_and_host_are_checked_on_a_wider_address() {
            let right = probe("192.0.2.1:9000", Some("right"));
            let named = probe("Mac.Local", Some("right"));
            let no_token = probe("192.0.2.1:9000", None);
            let wrong = probe("192.0.2.1:9000", Some("0123"));
            let stranger = probe("192.0.2.2:9000", Some("right"));
            let rebound = probe("attacker.example", Some("right"));
            let seen = statuses(
                "192.0.2.1:9000",
                &["mac.local"],
                &[&right, &named, &no_token, &wrong, &stranger, &rebound],
            );
            // 404: the checks passed and no endpoint has the path.
            assert_eq!(seen, [404, 404, 401, 401, 403, 403]);
        }

        #[test]
        fn a_wildcard_address_answers_only_to_its_configured_names() {
            let named = probe("mac.local:9000", Some("right"));
            let listed = probe("192.0.2.1:9000", Some("right"));
            let seen = statuses("0.0.0.0:9000", &["mac.local"], &[&named, &listed]);
            assert_eq!(seen, [404, 403]);
        }

        #[test]
        fn an_ipv6_name_given_expanded_is_answered_as_a_browser_writes_it() {
            let compressed = probe("[2001:db8::7]:9000", Some("right"));
            let expanded = probe("[2001:0db8::7]:9000", Some("right"));
            let seen = statuses(
                "[::]:9000",
                &[&crate::config::canonical_host_name(
                    "[2001:0DB8:0:0:0:0:0:7]",
                )],
                &[&compressed, &expanded],
            );
            assert_eq!(seen, [404, 403]);
        }

        #[test]
        fn a_page_on_another_port_of_the_name_is_refused() {
            let from = |origin: &'static str| {
                move |token: &str| {
                    format!(
                        "GET /api/probe HTTP/1.1\r\nHost: mac.local:9000\r\nOrigin: {origin}\r\n\
                         Authorization: Bearer {token}\r\nConnection: close\r\n\r\n"
                    )
                }
            };
            let own = from("http://mac.local:9000");
            let other_port = from("http://mac.local:9001");
            let other_name = from("http://attacker.example:9000");
            let seen = statuses(
                "0.0.0.0:9000",
                &["mac.local"],
                &[&own, &other_port, &other_name],
            );
            assert_eq!(seen, [404, 403, 403]);
        }
    }

    #[test]
    fn a_client_that_takes_nothing_is_given_up() {
        use tokio::io::AsyncWriteExt;

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let client = TcpStream::connect(listener.local_addr().unwrap());
            let (client, accepted) = tokio::join!(client, listener.accept());
            let (_never_read, stream) = (client.unwrap(), accepted.unwrap().0);
            let mut stalling = Stalling::new(stream, Duration::from_millis(100));
            let bytes = vec![0; 1 << 20];
            let written = timeout(Duration::from_secs(20), async {
                loop {
                    if let Err(error) = stalling.write_all(&bytes).await {
                        return error.kind();
                    }
                }
            });
            assert_eq!(written.await, Ok(io::ErrorKind::TimedOut));
        });
    }

    #[test]
    fn the_listen_address_is_a_host_name_too() {
        let names = ["localhost".to_string(), "127.0.0.2".to_string()];
        assert!(is_ours("127.0.0.2:8080", &names));
        assert!(!is_ours("127.0.0.3:8080", &names));
        assert!(!is_ours("127.0.0.20", &names));
    }
}
