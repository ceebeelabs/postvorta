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
use crate::token::{Checker, Token};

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
const ASSETS: [(&str, &str, &str); 3] = [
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
        }
    }
}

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
        self.token.current().await.ok_or_else(|| {
            let said = "the token file cannot be used; `postvorta token` says why\n";
            (StatusCode::INTERNAL_SERVER_ERROR, said).into_response()
        })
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

/// The server's routes, for one that listens on `ip`.
pub(crate) fn router(
    token: Checker,
    ip: IpAddr,
    commands: Arc<Commands>,
    snapshots: watch::Receiver<Arc<str>>,
    previews: Previews,
    limits: Limits,
) -> Router {
    let listening = match ip {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => format!("[{ip}]"),
    };
    let names = ["localhost", "127.0.0.1", "[::1]"]
        .map(String::from)
        .into_iter()
        .chain([listening])
        .collect();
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
    let token = match access.token().await {
        Ok(token) => token,
        Err(refusal) => return refusal,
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
    access.commands.stop();
    answer(Reply {
        status: 200,
        body: serde_json::json!({ "status": "accepted" }),
    })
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
    /// ends the stream: the core is gone, or the token was changed.
    async fn next(mut self) -> Option<(Event, Self)> {
        self.snapshots.changed().await.ok()?;
        let token = self.access.token().await.ok()?;
        if !presents(&self.headers, &token) {
            return None;
        }
        // Cloned at once, so that the borrow never holds the core up.
        let latest = self.snapshots.borrow_and_update().clone();
        Some((Event::default().data(&*latest), self))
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
