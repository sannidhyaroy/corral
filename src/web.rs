//! `corral web`: the one gate in front of llama.cpp's router. Every door leads here, so every rule lives in one place.
//!
//! - **Doors**, from sockets systemd hands over: the gate port (plain HTTP, for apps and other devices), and with a
//!   custom `name` its port 80 (redirects to HTTPS) and 443 (TLS with the certificate in Corral's `tls` folder).
//! - **Corral off:** browsers get a page saying so, with live gauges and an **Open the gate** button; apps get
//!   `503 Corral is off`. Nothing else starts.
//! - **Corral on:** the first request starts the router and waits until it answers; after 15 minutes without
//!   requests the router is stopped again (the guard goes with it). Requests go straight to the router.
//! - Renames llama.cpp's web app from "llama-ui" to "Corral" (the tab title and the install name), and keeps the app
//!   from installing its service worker, whose cache would answer reloads instead of the server.
//! - Exits after 5 idle minutes once the router is stopped; systemd starts it again on the next request. An open
//!   chat keeps a live stream to the router, which counts as a request.
//! - Without systemd it listens on 127.0.0.1:18480, 18443 and 18937 for testing.

mod access;
mod panel;
mod replies;
mod session;

use std::collections::HashMap;
use std::io::Read;
use std::net::{IpAddr, SocketAddr};
use std::os::fd::FromRawFd;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use http_body_util::{BodyExt, Full, combinators::BoxBody};
use hyper::body::{Bytes, Incoming};
use hyper::header::{
    ACCEPT, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, ETAG, HOST, LOCATION, TRANSFER_ENCODING,
};
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};

use crate::config::{AddressRange, Config, NameListen, config_dir};
use crate::keys::Keys;
use crate::presets;
use crate::thinking::{self, Abilities};

use access::Requester;

const IDLE_EXIT: Duration = Duration::from_mins(5);
const ROUTER_IDLE: Duration = Duration::from_mins(15);
const CHECK_EVERY: Duration = Duration::from_secs(30);
/// How long a check of whether Corral is armed stays valid; a burst of requests asks systemd once.
const ARMED_FRESH: Duration = Duration::from_secs(1);
const TEST_HTTP: &str = "127.0.0.1:18480";
const TEST_HTTPS: &str = "127.0.0.1:18443";
const TEST_GATE: &str = "127.0.0.1:18937";
const OFF_PAGE: &str = include_str!("../assets/off.html");
/// Corral's favicons: the llama cut out of a circle, and a grey version without its gold eye while Corral is off, so
/// the tab shows whether the pen has a llama in it. The SVG switches between light and dark themes by itself; the
/// web UI asks for a dark ICO, which gets its own file.
const FAVICONS: &[(&str, &str, &[u8], &[u8])] = &[
    (
        "/favicon.svg",
        "image/svg+xml",
        include_bytes!("../assets/brand/favicon.svg"),
        include_bytes!("../assets/brand/favicon-off.svg"),
    ),
    (
        "/favicon-dark.svg",
        "image/svg+xml",
        include_bytes!("../assets/brand/favicon.svg"),
        include_bytes!("../assets/brand/favicon-off.svg"),
    ),
    (
        "/favicon.ico",
        "image/x-icon",
        include_bytes!("../assets/brand/favicon.ico"),
        include_bytes!("../assets/brand/favicon-off.ico"),
    ),
    (
        "/favicon-dark.ico",
        "image/x-icon",
        include_bytes!("../assets/brand/favicon-dark.ico"),
        include_bytes!("../assets/brand/favicon-off.ico"),
    ),
    (
        "/favicon.png",
        "image/png",
        include_bytes!("../assets/brand/favicon.png"),
        include_bytes!("../assets/brand/favicon-off.png"),
    ),
];
/// Corral's icons for an installed app and home screens: the full llama on its tile, whether Corral is on or off.
const APP_ICONS: &[(&str, &str, &[u8])] = &[
    (
        "/apple-touch-icon.png",
        "image/png",
        include_bytes!("../assets/brand/apple-touch-icon.png"),
    ),
    (
        "/apple-touch-icon-180x180.png",
        "image/png",
        include_bytes!("../assets/brand/apple-touch-icon.png"),
    ),
    (
        "/corral/icon-192.png",
        "image/png",
        include_bytes!("../assets/brand/icon-192.png"),
    ),
    (
        "/corral/icon-512.png",
        "image/png",
        include_bytes!("../assets/brand/icon-512.png"),
    ),
    (
        "/corral/icon-maskable-512.png",
        "image/png",
        include_bytes!("../assets/brand/icon-maskable-512.png"),
    ),
];
/// Served at /sw.js in place of the web app's service worker: removes an installed one.
const NO_WORKER: &str = include_str!("../assets/no-worker.js");
const OFF_ERROR: &str = r#"{"error":{"code":503,"type":"unavailable_error","message":"Corral is off. Run `corral on`, or open the gate on Corral's page."}}"#;

/// Added to the web app's <head>, before its own code runs:
/// - The app builds its tab title as "<chat> - llama-ui" inside its script bundle and puts the name in a <meta> for
///   home-screen installs. Rather than rewrite the 8 MB bundle, a watcher swaps the name wherever it appears.
/// - Service worker registration is turned off, so the browser never caches the app behind the server's back.
/// - On a browser's first visit, the router's built-in tools start unchecked: they act on this machine, so using them
///   should be a choice. The app keeps that list in `LlamaUi.disabledToolKeys`, set only when the browser has none, so
///   its own choices win afterwards.
const HEAD_FIX: &str = r#"<title>Corral</title><script>(()=>{try{const k="LlamaUi.disabledToolKeys";if(localStorage.getItem(k)===null)localStorage.setItem(k,JSON.stringify(["read_file","file_glob_search","grep_search","get_datetime","write_file","edit_file","exec_shell_command"].map(t=>"builtin:"+t)))}catch(e){}if(navigator.serviceWorker)navigator.serviceWorker.register=()=>Promise.reject(new Error("Corral runs without a service worker"));const fix=()=>{const t=document.title,n=t.replace(/llama-ui$/,"Corral");if(n!==t)document.title=n;for(const m of document.head.querySelectorAll('meta[content="llama-ui"]'))m.content="Corral"};new MutationObserver(fix).observe(document.head,{subtree:true,childList:true,characterData:true,attributes:true,attributeFilter:["content"]});fix()})()</script>"#;

type Body = BoxBody<Bytes, hyper::Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Door {
    /// Port 80 of the custom name: sends browsers to HTTPS.
    Redirect,
    /// Port 443 of the custom name.
    Https,
    /// The gate port, plain HTTP.
    Gate,
}

impl Door {
    fn of_port(port: u16) -> Self {
        match port {
            80 | 18480 => Self::Redirect,
            443 | 18443 => Self::Https,
            _ => Self::Gate,
        }
    }
}

/// llama.cpp's router on this machine.
static ROUTER: OnceLock<SocketAddr> = OnceLock::new();
/// Pages allowed to open the gate: Corral's own.
static ORIGINS: OnceLock<Vec<String>> = OnceLock::new();
/// Addresses treated like this machine (`trusted`).
static TRUSTED: OnceLock<Vec<AddressRange>> = OnceLock::new();
/// Who reaches the custom name's ports 80 and 443 (`name_listen`).
static NAME_LISTEN: OnceLock<NameListen> = OnceLock::new();
/// Whether chat replies outlive the app's connection (`keep_replies`).
static KEEP_REPLIES: OnceLock<bool> = OnceLock::new();
/// The devices' API keys, reread when the key file changes.
static KEYS: Mutex<Keys> = Mutex::new(Keys::empty());
/// One router start at a time; requests arriving meanwhile wait for it.
static STARTING: Mutex<()> = Mutex::new(());
/// The last answer to "is Corral armed?" and when it was asked.
static ARMED: Mutex<Option<(Instant, bool)>> = Mutex::new(None);

/// Requests in progress and the time of the last activity, for the idle exit. A connection the browser merely keeps
/// open for later doesn't count; a streamed response counts until its last byte.
static BUSY: AtomicUsize = AtomicUsize::new(0);
static LAST_ACTIVE: AtomicU64 = AtomicU64::new(0);
/// When a request last went to the router, for stopping it after idle.
static ROUTER_USED: AtomicU64 = AtomicU64::new(0);
static STOPPED_ROUTER: AtomicBool = AtomicBool::new(false);

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

struct Busy;

impl Busy {
    fn start() -> Self {
        BUSY.fetch_add(1, Ordering::SeqCst);
        LAST_ACTIVE.store(now(), Ordering::SeqCst);
        Busy
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        BUSY.fetch_sub(1, Ordering::SeqCst);
        LAST_ACTIVE.store(now(), Ordering::SeqCst);
    }
}

fn full(body: impl Into<Bytes>) -> Body {
    Full::new(body.into()).map_err(|never| match never {}).boxed()
}

/// A response Corral makes itself, never cached by the browser.
fn own(status: StatusCode, content_type: &str, body: impl Into<Bytes>) -> Response<Body> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, content_type)
        .header(CACHE_CONTROL, "no-store")
        .body(full(body))
        .expect("valid response")
}

pub fn run() -> ExitCode {
    let config = Config::load();
    let _ = ROUTER.set(SocketAddr::from(([127, 0, 0, 1], config.router_port())));
    let gate = config.gate_port();
    let mut origins = vec![
        format!("http://ai.localhost:{gate}"),
        format!("http://127.0.0.1:{gate}"),
        format!("http://{TEST_GATE}"),
    ];
    if let Some(name) = config.name() {
        origins.extend([format!("https://{name}"), format!("https://{name}:18443")]);
    }
    let _ = ORIGINS.set(origins);
    let _ = TRUSTED.set(config.trusted());
    let _ = NAME_LISTEN.set(config.name_listen());
    let _ = KEEP_REPLIES.set(config.keep_replies());

    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("corral web: {error}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(serve()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("corral web: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Listeners from systemd (`LISTEN_FDS`), or the test ports when run by hand.
fn listeners() -> std::io::Result<Vec<std::net::TcpListener>> {
    let ours = std::env::var("LISTEN_PID").ok().and_then(|pid| pid.parse::<u32>().ok()) == Some(std::process::id());
    let count: i32 = std::env::var("LISTEN_FDS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    if ours && count > 0 {
        // SAFETY: systemd passes these descriptors, starting at 3, for this process to own.
        return Ok((3..3 + count)
            .map(|fd| unsafe { std::net::TcpListener::from_raw_fd(fd) })
            .collect());
    }
    eprintln!("corral web: no sockets from systemd; testing on {TEST_GATE} (gate), {TEST_HTTP} and {TEST_HTTPS}");
    [TEST_GATE, TEST_HTTP, TEST_HTTPS]
        .into_iter()
        .map(std::net::TcpListener::bind)
        .collect()
}

fn tls_acceptor() -> Result<TlsAcceptor, Box<dyn std::error::Error>> {
    let dir = config_dir().join("tls");
    let certs = CertificateDer::pem_file_iter(dir.join("fullchain.pem"))?.collect::<Result<Vec<_>, _>>()?;
    let key = PrivateKeyDer::from_pem_file(dir.join("privkey.pem"))?;
    let mut config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(config)))
}

async fn serve() -> std::io::Result<()> {
    LAST_ACTIVE.store(now(), Ordering::SeqCst);
    ROUTER_USED.store(now(), Ordering::SeqCst);
    let mut acceptor: Option<TlsAcceptor> = None;
    for std_listener in listeners()? {
        std_listener.set_nonblocking(true)?;
        let door = Door::of_port(std_listener.local_addr()?.port());
        // The certificate is only needed when there's an HTTPS door; without it, that door stays closed
        if door == Door::Https && acceptor.is_none() {
            match tls_acceptor() {
                Ok(loaded) => acceptor = Some(loaded),
                Err(error) => {
                    eprintln!(
                        "corral web: no usable certificate in {}: {error}",
                        config_dir().join("tls").display()
                    );
                    continue;
                }
            }
        }
        let acceptor = acceptor.clone();
        let listener = TcpListener::from_std(std_listener)?;
        tokio::spawn(async move {
            loop {
                let Ok((stream, peer)) = listener.accept().await else {
                    continue;
                };
                let peer = peer.ip();
                LAST_ACTIVE.store(now(), Ordering::SeqCst);
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    // With `name_listen = armed`, the name's doors are only open to other devices while Corral is
                    // on: otherwise the connection closes before a byte is exchanged, as if the port were closed
                    let name_door = matches!(door, Door::Redirect | Door::Https);
                    if name_door
                        && NAME_LISTEN.get() == Some(&NameListen::Armed)
                        && !peer.to_canonical().is_loopback()
                        && !armed().await
                    {
                        return;
                    }
                    let http = hyper::server::conn::http1::Builder::new();
                    match (door, acceptor) {
                        (Door::Redirect, _) => {
                            let _ = http.serve_connection(TokioIo::new(stream), service_fn(redirect)).await;
                        }
                        (Door::Https, Some(acceptor)) => {
                            let Ok(tls) = acceptor.accept(stream).await else {
                                return;
                            };
                            let _ = http
                                .serve_connection(TokioIo::new(tls), service_fn(move |req| forward(req, peer)))
                                .await;
                        }
                        (Door::Https, None) => {}
                        (Door::Gate, _) => {
                            let _ = http
                                .serve_connection(TokioIo::new(stream), service_fn(move |req| forward(req, peer)))
                                .await;
                        }
                    }
                });
            }
        });
    }

    loop {
        tokio::time::sleep(CHECK_EVERY).await;
        if BUSY.load(Ordering::SeqCst) > 0 {
            continue;
        }
        let router_up = router_is_up().await;
        let router_idle = now().saturating_sub(ROUTER_USED.load(Ordering::SeqCst));
        if router_up && router_idle >= ROUTER_IDLE.as_secs() {
            match tokio::task::spawn_blocking(session::stop_router).await {
                Ok(Ok(())) => println!("stopped the router after {} idle minutes", ROUTER_IDLE.as_secs() / 60),
                Ok(Err(error)) => eprintln!("couldn't stop the router: {error}"),
                Err(error) => eprintln!("couldn't stop the router: {error}"),
            }
            STOPPED_ROUTER.store(true, Ordering::SeqCst);
            continue;
        }
        // Exit only once nothing is left to stop: the router would otherwise run until the next visit
        let idle = now().saturating_sub(LAST_ACTIVE.load(Ordering::SeqCst));
        if !router_up && idle >= IDLE_EXIT.as_secs() {
            return Ok(());
        }
    }
}

async fn router_is_up() -> bool {
    let router = *ROUTER.get().expect("set at start");
    TcpStream::connect(router).await.is_ok()
}

/// Whether Corral is armed, asking systemd at most once a second.
async fn armed() -> bool {
    if let Some((asked, armed)) = *ARMED.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
        && asked.elapsed() < ARMED_FRESH
    {
        return armed;
    }
    let armed = tokio::task::spawn_blocking(session::is_armed).await.unwrap_or(false);
    *ARMED.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((Instant::now(), armed));
    armed
}

/// A connection to the router, starting it first if it isn't running.
async fn router_connection() -> Result<TcpStream, String> {
    let router = *ROUTER.get().expect("set at start");
    if let Ok(stream) = TcpStream::connect(router).await {
        return Ok(stream);
    }
    tokio::task::spawn_blocking(move || {
        let _one_at_a_time = STARTING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if std::net::TcpStream::connect(router).is_ok() {
            return Ok(());
        }
        println!("starting the router");
        session::start_router()
    })
    .await
    .map_err(|error| error.to_string())??;
    STOPPED_ROUTER.store(false, Ordering::SeqCst);
    TcpStream::connect(router)
        .await
        .map_err(|error| format!("the router started but doesn't answer: {error}"))
}

/// Port 80: send the browser to the same address over HTTPS.
async fn redirect(req: Request<Incoming>) -> Result<Response<Body>, hyper::Error> {
    let _busy = Busy::start();
    let host = req
        .headers()
        .get(HOST)
        .and_then(|host| host.to_str().ok())
        .unwrap_or_default();
    let host = host.split(':').next().unwrap_or_default();
    let path = req.uri().path_and_query().map_or("/", |path| path.as_str());
    Ok(Response::builder()
        .status(StatusCode::PERMANENT_REDIRECT)
        .header(LOCATION, format!("https://{host}{path}"))
        .body(full(""))
        .expect("valid redirect"))
}

/// The files Corral serves itself at fixed paths: its icons and the service-worker replacement. Only a favicon asks
/// whether Corral is armed.
async fn own_file(path: &str) -> Option<Response<Body>> {
    let is_favicon = FAVICONS.iter().any(|(icon, ..)| *icon == path);
    fixed_file(path, !is_favicon || armed().await)
}

/// `own_file` without the systemd check: `on` picks the favicon for an armed Corral.
fn fixed_file(path: &str, on: bool) -> Option<Response<Body>> {
    if path == "/sw.js" {
        return Some(own(StatusCode::OK, "text/javascript", NO_WORKER));
    }
    if let Some((_, content_type, on_bytes, off_bytes)) = FAVICONS.iter().find(|(icon, ..)| *icon == path) {
        return Some(own(
            StatusCode::OK,
            content_type,
            if on { *on_bytes } else { *off_bytes },
        ));
    }
    let (_, content_type, bytes) = APP_ICONS.iter().find(|(icon, ..)| *icon == path)?;
    Some(own(StatusCode::OK, content_type, *bytes))
}

/// The web app's manifest with Corral's icons in place of llama.cpp's, so an installed app shows Corral's.
/// Anything that isn't a JSON object passes through unchanged.
fn corral_manifest(text: &str) -> String {
    let Ok(serde_json::Value::Object(mut manifest)) = serde_json::from_str(text) else {
        return text.to_string();
    };
    manifest.insert(
        "icons".into(),
        serde_json::json!([
            {"src": "/corral/icon-192.png", "sizes": "192x192", "type": "image/png", "purpose": "any"},
            {"src": "/corral/icon-512.png", "sizes": "512x512", "type": "image/png", "purpose": "any"},
            {"src": "/corral/icon-maskable-512.png", "sizes": "512x512", "type": "image/png", "purpose": "maskable"},
        ]),
    );
    serde_json::Value::Object(manifest).to_string()
}

/// What a closed gate answers: the off page for browsers, an error apps understand for everything else.
fn off(req: &Request<Incoming>) -> Response<Body> {
    let wants_page = req
        .headers()
        .get(ACCEPT)
        .and_then(|accept| accept.to_str().ok())
        .is_some_and(|accept| accept.contains("text/html"));
    if wants_page {
        own(StatusCode::SERVICE_UNAVAILABLE, "text/html; charset=utf-8", OFF_PAGE)
    } else {
        own(StatusCode::SERVICE_UNAVAILABLE, "application/json", OFF_ERROR)
    }
}

/// Who is asking: this machine or a trusted address, another device with a valid key, or a stranger.
fn requester(req: &Request<Incoming>, peer: IpAddr) -> Requester {
    let peer = peer.to_canonical();
    let trusted = TRUSTED
        .get()
        .is_some_and(|ranges| ranges.iter().any(|range| range.contains(peer)));
    if peer.is_loopback() || trusted {
        return Requester::Local;
    }
    let Some(key) = sent_key(req) else {
        return Requester::Stranger;
    };
    let mut keys = KEYS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    keys.check(&key).map_or(Requester::Stranger, |entry| Requester::Key {
        allow_tools: entry.allow_tools,
    })
}

/// A key sent OpenAI's way (`Authorization: Bearer …`) or Anthropic's (`x-api-key: …`).
fn sent_key(req: &Request<Incoming>) -> Option<String> {
    let header = |name: &str| req.headers().get(name).and_then(|value| value.to_str().ok());
    header("authorization")
        .and_then(|value| value.strip_prefix("Bearer "))
        .or_else(|| header("x-api-key"))
        .map(|key| key.trim().to_owned())
}

/// The answer to a refused request, in OpenAI's error format.
fn refused(status: StatusCode) -> Response<Body> {
    let message = if status == StatusCode::FORBIDDEN {
        "The router's tools act on the machine running Corral, so only that machine, trusted addresses and keys made \
         with `corral key add <device> --allow tools` may use them."
    } else {
        "This device needs a Corral API key: on the machine running Corral, run `corral key add <device>`, then send \
         the key as `Authorization: Bearer <key>`."
    };
    let kind = if status == StatusCode::FORBIDDEN {
        "permission_error"
    } else {
        "authentication_error"
    };
    let body = serde_json::json!({"error": {"code": status.as_u16(), "type": kind, "message": message}});
    let mut response = own(status, "application/json", body.to_string());
    if status == StatusCode::UNAUTHORIZED {
        response
            .headers_mut()
            .insert(hyper::header::WWW_AUTHENTICATE, "Bearer".parse().expect("valid header"));
    }
    response
}

/// Each model file's thinking abilities, read once: a model file doesn't change its template.
static ABILITIES: Mutex<Option<HashMap<PathBuf, Abilities>>> = Mutex::new(None);

/// The thinking abilities of the preset an app asked for, by name or alias.
fn abilities_of(model: &str) -> Option<Abilities> {
    let config = Config::load();
    let preset = presets::load().into_iter().find(|preset| preset.is(model))?;
    // A setting answers without the file, and may change at any time
    if config.get(&format!("thinking.{}", preset.id)).is_some() {
        return preset.abilities(&config).ok();
    }
    let file = preset.model.clone()?;
    let mut cache = ABILITIES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(abilities) = cache.get_or_insert_with(HashMap::new).get(&file) {
        return Some(*abilities);
    }
    let abilities = preset.abilities(&config).ok()?;
    cache.get_or_insert_with(HashMap::new).insert(file, abilities);
    Some(abilities)
}

/// Presets whose `effort-levels` were already checked against their template, with the setting checked.
static LEVELS_CHECKED: Mutex<Option<HashMap<String, Vec<String>>>> = Mutex::new(None);

/// The effort levels set for the preset an app asked for (`effort-levels.<preset>`), if any. The first time a
/// setting is used, it's checked against the model's template, and the log says so if the template names none of them.
fn levels_of(model: &str) -> Option<Vec<String>> {
    let config = Config::load();
    let preset = presets::load().into_iter().find(|preset| preset.is(model))?;
    let levels = preset.effort_levels(&config)?;
    let mut checked = LEVELS_CHECKED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let checked = checked.get_or_insert_with(HashMap::new);
    if checked.get(&preset.id) != Some(&levels) {
        if preset.template_names_none_of(&levels) {
            eprintln!(
                "thinking: {}: none of `effort-levels` ({}) appear in the model's template; check the setting",
                preset.id,
                levels.join(", ")
            );
        }
        checked.insert(preset.id.clone(), levels.clone());
    }
    Some(levels)
}

/// The model a `/props?model=…` request asks about, if any.
fn props_model(req: &Request<Incoming>) -> Option<String> {
    if req.method() != hyper::Method::GET || req.uri().path() != "/props" {
        return None;
    }
    req.uri()
        .query()?
        .split('&')
        .find_map(|pair| pair.strip_prefix("model="))
        .map(url_decode)
}

/// Percent-decoding for a query value (`+` is a space).
fn url_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => match std::str::from_utf8(&bytes[i + 1..i + 3])
                .ok()
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
            {
                Some(byte) => {
                    out.push(byte);
                    i += 2;
                }
                None => out.push(b'%'),
            },
            byte => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A model's `/props` with `chat_template_caps.reasoning_effort_levels` replaced by the preset's `effort-levels`, so
/// apps like the web UI only offer the levels the model was trained on. `None` leaves the response as it is.
fn props_with_levels(body: &[u8], levels: &[String]) -> Option<Vec<u8>> {
    let mut props: serde_json::Value = serde_json::from_slice(body).ok()?;
    let caps = props.get_mut("chat_template_caps")?.as_object_mut()?;
    caps.insert("reasoning_effort_levels".to_owned(), serde_json::json!(levels));
    serde_json::to_vec(&props).ok()
}

/// The router's answer, and for `/props?model=…` (`props_for`) with the levels the preset sets, if it sets any.
/// Plain JSON is expected; anything else, and every other answer, passes through as it came, streaming included.
async fn props_reply(response: Response<Incoming>, props_for: Option<String>) -> Result<Response<Body>, hyper::Error> {
    let Some(model) = props_for.filter(|_| response.status().is_success()) else {
        return Ok(response.map(BodyExt::boxed));
    };
    let levels = tokio::task::spawn_blocking(move || levels_of(&model))
        .await
        .ok()
        .flatten();
    let Some(levels) = levels.filter(|_| response.headers().get(CONTENT_ENCODING).is_none()) else {
        return Ok(response.map(BodyExt::boxed));
    };
    let (mut parts, body) = response.into_parts();
    let bytes = body.collect().await?.to_bytes();
    // The router streams /props in chunks; collected, it goes out whole, with its own length
    parts.headers.remove(TRANSFER_ENCODING);
    let body = match props_with_levels(&bytes, &levels) {
        Some(rewritten) => {
            parts.headers.remove(ETAG);
            Bytes::from(rewritten)
        }
        None => bytes,
    };
    parts.headers.insert(CONTENT_LENGTH, body.len().into());
    Ok(Response::from_parts(parts, full(body)))
}

/// Chat requests with the standard `reasoning_effort` are rewritten into what the requested model understands; every
/// other request passes through untouched, streaming included. For chat requests, also returns the body as sent on.
async fn translate_thinking(req: Request<Incoming>) -> Result<(Request<Body>, Option<Bytes>), hyper::Error> {
    let is_chat =
        req.method() == hyper::Method::POST && matches!(req.uri().path(), "/v1/chat/completions" | "/chat/completions");
    if !is_chat {
        return Ok((req.map(BodyExt::boxed), None));
    }
    let (mut parts, body) = req.into_parts();
    let bytes = body.collect().await?.to_bytes();
    let mut rewritten = None;
    if let Ok(mut request) = serde_json::from_slice::<serde_json::Value>(&bytes)
        && (request.get("reasoning_effort").is_some()
            || request["chat_template_kwargs"]["reasoning_effort"].is_string())
        && let Some(model) = request.get("model").and_then(|model| model.as_str()).map(str::to_owned)
    {
        let lookup = model.clone();
        // Reading models.ini and a model file's header is file work, kept off the request thread
        let (abilities, levels) = tokio::task::spawn_blocking(move || (abilities_of(&lookup), levels_of(&lookup)))
            .await
            .unwrap_or_default();
        if let Some(done) =
            abilities.and_then(|abilities| thinking::translate(&mut request, abilities, levels.as_deref()))
        {
            println!("thinking: {model}: {done}");
            rewritten = serde_json::to_vec(&request).ok();
        }
    }
    let body = rewritten.map_or(bytes, Bytes::from);
    parts.headers.insert(CONTENT_LENGTH, body.len().into());
    Ok((Request::from_parts(parts, full(body.clone())), Some(body)))
}

/// Corral's own endpoints: the gauges for the off page, and opening the gate from it.
async fn own_endpoint(req: &Request<Incoming>) -> Option<Response<Body>> {
    match (req.method().as_str(), req.uri().path()) {
        ("GET", "/corral/status") => Some(own(StatusCode::OK, "application/json", panel::status())),
        ("POST", "/corral/arm") => {
            let header = |name: &str| req.headers().get(name).and_then(|value| value.to_str().ok());
            let origins = ORIGINS.get().map_or(&[][..], Vec::as_slice);
            if !panel::arm_allowed(origins, header("origin"), header(panel::ARM_HEADER)) {
                return Some(own(
                    StatusCode::FORBIDDEN,
                    "text/plain",
                    "Only Corral's own page can open the gate.",
                ));
            }
            let result = tokio::task::spawn_blocking(panel::arm)
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            *ARMED.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            Some(match result {
                Ok(()) => own(StatusCode::ACCEPTED, "text/plain", "Corral armed."),
                Err(error) => own(StatusCode::INTERNAL_SERVER_ERROR, "text/plain", error),
            })
        }
        _ => None,
    }
}

/// The gate and the HTTPS door: Corral's own endpoints, then the router, started on demand.
async fn forward(mut req: Request<Incoming>, peer: IpAddr) -> Result<Response<Body>, hyper::Error> {
    let busy = Busy::start();
    // Corral's own files and endpoints answer whether Corral is on or off (a browser checking its worker while Corral
    // is off still drops it, and the icons stay Corral's)
    if let Some(response) = own_file(req.uri().path()).await {
        return Ok(response);
    }
    if let Some(response) = own_endpoint(&req).await {
        return Ok(response);
    }

    // Decided before anything starts: a refused request never wakes the router
    let requester = requester(&req, peer);
    if let Err(status) = access::decide(req.method().as_str(), req.uri().path(), requester) {
        return Ok(refused(status));
    }
    // Who is asking, so a kept reply only goes back to the device that asked for it: its key, or else its address
    let device = sent_key(&req).unwrap_or_else(|| peer.to_canonical().to_string());
    // Corral's keys stay at the gate; the router never sees them
    if sent_key(&req).is_some_and(|key| crate::keys::well_formed(&key)) {
        req.headers_mut().remove("authorization");
        req.headers_mut().remove("x-api-key");
    }

    if !armed().await {
        return Ok(off(&req));
    }
    // The router expects a path, not a full URL
    if let Some(path) = req.uri().path_and_query().cloned() {
        *req.uri_mut() = path.as_str().parse().expect("a path is a valid URI");
    }
    let props_for = props_model(&req);
    let (req, chat_body) = translate_thinking(req).await?;
    let kept = chat_body
        .filter(|_| KEEP_REPLIES.get() == Some(&true))
        .map(|body| replies::key(&device, req.uri().path(), &body));
    if let Some(key) = kept {
        // A retry of a reply the app lost gets it back without asking the model again
        if let Some(replay) = replies::replay(key) {
            return Ok(replay);
        }
        replies::cancel_abandoned(&device, key);
    }

    let stream = match router_connection().await {
        Ok(stream) => stream,
        Err(error) => {
            eprintln!("couldn't reach the router: {error}");
            let body = serde_json::json!({"error": {"code": 502, "type": "unavailable_error",
                "message": format!("Corral couldn't start its model router: {error}")}});
            return Ok(own(StatusCode::BAD_GATEWAY, "application/json", body.to_string()));
        }
    };
    ROUTER_USED.store(now(), Ordering::SeqCst);
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(connection);
    let response = sender.send_request(req).await?;
    if let Some(key) = kept
        && response.status().is_success()
    {
        return Ok(replies::relay(key, device, response, busy, || {
            ROUTER_USED.store(now(), Ordering::SeqCst);
        }));
    }
    let response = props_reply(response, props_for).await?;

    // Only the page and the manifest carry the app's name; everything else streams through untouched
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let is_page = content_type.starts_with("text/html");
    let is_manifest = content_type.starts_with("application/manifest+json");
    if !response.status().is_success() || !(is_page || is_manifest) {
        // The body owns the Busy guard, so a long stream (a reply, the model list) counts until it ends
        return Ok(response.map(|body| {
            body.map_frame(move |frame| {
                let _busy = &busy;
                ROUTER_USED.store(now(), Ordering::SeqCst);
                frame
            })
            .boxed()
        }));
    }

    let (mut parts, body) = response.into_parts();
    let bytes = body.collect().await?.to_bytes();
    let gzipped = parts.headers.get(CONTENT_ENCODING).is_some_and(|value| value == "gzip");
    let mut text = String::new();
    let readable = if gzipped {
        flate2::read::GzDecoder::new(&bytes[..])
            .read_to_string(&mut text)
            .is_ok()
    } else {
        std::str::from_utf8(&bytes).map(|s| text.push_str(s)).is_ok()
    };
    if !readable {
        // An unexpected encoding: pass the original through rather than break the page
        return Ok(Response::from_parts(parts, full(bytes)));
    }

    let renamed = if is_page {
        text.replacen("</head>", &format!("{HEAD_FIX}</head>"), 1)
    } else {
        corral_manifest(&text.replace("\"llama-ui\"", "\"Corral\""))
    };
    // Served plain now; drop the validators so the browser doesn't mix in an unrenamed cached copy
    parts.headers.remove(CONTENT_ENCODING);
    parts.headers.remove(CONTENT_LENGTH);
    parts.headers.remove(ETAG);
    parts
        .headers
        .insert(CACHE_CONTROL, "no-cache".parse().expect("valid header"));
    Ok(Response::from_parts(parts, full(renamed)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_manifest_gets_corrals_icons() {
        let manifest = corral_manifest(r#"{"name":"Corral","icons":[{"src":"pwa-192x192.png"}]}"#);
        let manifest: serde_json::Value = serde_json::from_str(&manifest).expect("still JSON");
        assert_eq!(manifest["name"], "Corral");
        let sources: Vec<&str> = manifest["icons"]
            .as_array()
            .expect("an icon list")
            .iter()
            .filter_map(|icon| icon["src"].as_str())
            .collect();
        assert!(
            sources.iter().all(|src| src.starts_with("/corral/icon-")),
            "{sources:?}"
        );
        // Every icon the manifest names is one Corral serves
        assert!(
            sources.iter().all(|src| fixed_file(src, false).is_some()),
            "{sources:?}"
        );
    }

    #[test]
    fn a_manifest_that_isnt_json_passes_through() {
        assert_eq!(corral_manifest("not json"), "not json");
    }

    #[test]
    fn the_web_uis_icon_paths_are_corrals() {
        for path in [
            "/favicon.svg",
            "/favicon-dark.svg",
            "/favicon.ico",
            "/favicon-dark.ico",
            "/favicon.png",
            "/apple-touch-icon-180x180.png",
        ] {
            for on in [true, false] {
                let response = fixed_file(path, on).unwrap_or_else(|| panic!("{path} isn't served"));
                assert_eq!(response.status(), StatusCode::OK, "{path}");
            }
        }
        assert!(fixed_file("/index.html", true).is_none());
    }

    #[test]
    fn query_values_are_decoded() {
        assert_eq!(url_decode("gpt-oss%20%C2%B7%20Spur"), "gpt-oss · Spur");
        assert_eq!(url_decode("a+b%2"), "a b%2");
    }

    #[test]
    fn props_list_the_presets_levels() {
        let levels = ["low".to_owned(), "medium".to_owned(), "high".to_owned()];
        let props = br#"{"chat_template_caps":{"reasoning_effort_levels":["minimal","low","medium","high","xhigh","max"]},"x":1}"#;
        let rewritten: serde_json::Value = serde_json::from_slice(&props_with_levels(props, &levels).unwrap()).unwrap();
        assert_eq!(
            rewritten["chat_template_caps"]["reasoning_effort_levels"],
            serde_json::json!(["low", "medium", "high"])
        );
        assert_eq!(rewritten["x"], 1);
        assert!(props_with_levels(b"{}", &levels).is_none());
        assert!(props_with_levels(b"not json", &levels).is_none());
    }
}
