//! rustshelf: a small, single-binary server that speaks the Audiobookshelf API.
#![recursion_limit = "256"]
mod admin; mod api; mod art; mod auth; mod cache; mod change; mod cron; mod db; mod desk; mod edit; mod feed; mod find; mod import; mod lock; mod logs; mod model; mod more; mod net; mod own; mod play; mod query; mod scan; mod sock; mod sso; mod text; mod tools; mod web; mod year;
use api::{Body, Out, Req};
use axum::{body::Body as Stream, extract::{FromRequest, FromRequestParts, Request, ws::WebSocketUpgrade}, http::{HeaderValue, StatusCode, header}, response::{IntoResponse, Response}};
use db::*;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::{collections::HashMap, io::{BufRead, SeekFrom, Write}, net::SocketAddr, path::{Path, PathBuf}, sync::{Arc, Mutex, RwLock}};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

/// The Audiobookshelf version whose API this follows. Apps check it.
pub const ABS_VERSION: &str = "3.0.1";
const HELP: &str = "rustshelf - a small server for your Audiobookshelf library

  rustshelf import <backup | config folder> [--metadata FOLDER] [--replace]
      Copy an existing Audiobookshelf library in. The original is only read.
  rustshelf [serve] [--port 13378] [--host 0.0.0.0] [--map OLD=NEW]...
      Start the server. Without an import it begins with an empty library.
      --map says where a library folder lives on this machine.
  rustshelf passwd <username>
      Set a password, for example for an account that only used single sign-on.

  rustshelf stop
      Stop the rustshelf that uses the same data folder.

  On Windows:
  rustshelf --background        start without a window
  rustshelf autostart on|off    start in the background when you sign in to Windows

  --data FOLDER       where rustshelf keeps its files (default: ./rustshelf-data, and
                      on Windows %LOCALAPPDATA%\\rustshelf)
  --cache-mb N        space for resized covers (default: 200)
  --ffmpeg PATH       the ffmpeg to use for scanning, tags and conversion
  --proxies N         how many reverse proxies stand in front, so sign-in limits see the
                      real address (default: 1 when it is on your own network, 0 for none)

Each option can also be set as RUSTSHELF_PORT, RUSTSHELF_DATA and so on.";

pub struct Config { data: PathBuf, host: String, port: u16, map: Vec<(String, String)>, cache_mb: i64, ffmpeg: String, fresh: bool, proxies: Option<usize> }
impl Default for Config { fn default() -> Self { Config { data: desk::home(), host: "0.0.0.0".into(), port: 13378, map: vec![], cache_mb: 200, ffmpeg: "ffmpeg".into(), fresh: false, proxies: None } } }
pub struct App { port: u16, everywhere: bool, pub db: Db, pub art: art::Art, pub settings: RwLock<Value>, pub secret: String, pub sessions: Mutex<HashMap<String, play::Shared>>, pub sock: sock::Sock, pub own: own::Own, pub guard: auth::Guard, pub cutoff: RwLock<HashMap<String, i64>>, pub started: std::time::Instant, proxies: Option<usize>, map: Vec<(String, String)>, pub tmp: PathBuf, pub ffmpeg: String, pub ffprobe: String, pub tasks: Mutex<Vec<(bool, Value)>>, pub scanning: Mutex<std::collections::HashSet<String>>, pub cancel: Mutex<std::collections::HashSet<String>>, pub rewatch: std::sync::atomic::AtomicBool, pub downloads: Mutex<feed::Downloads>, pub jobs: Mutex<tools::Jobs>, pub data: PathBuf, pub pages: cache::Cache, pub sso: sso::Waiting }
impl App {
    fn load(cfg: Config) -> Res<App> {
        if let Err(e) = std::fs::create_dir_all(&cfg.data).and_then(|_| { let t = cfg.data.join(".writable"); std::fs::write(&t, b"x")?; std::fs::remove_file(t) }) { return Err(format!("rustshelf can't write to its data folder, {} ({e}).{}", cfg.data.display(), if cfg!(unix) { " Give the user it runs as access to that folder. With Docker, that is the \"user:\" line in docker-compose.yml, and this on the machine itself: chown -R 1000:1000 data" } else { "" }).into()) } let path = cfg.data.join("library.db"); let bare = !path.is_file(); if bare && cfg.fresh { std::fs::create_dir_all(&cfg.data)?; admin::fresh(&path)?; println!("Started a new, empty library in {}. To bring one over from Audiobookshelf instead, stop this and use: rustshelf import <backup> --replace", cfg.data.display()) } else if bare { return Err(format!("There is no library in {} yet. Import one first:\n\n{HELP}", cfg.data.display()).into()) }
        let cpus = std::thread::available_parallelism().map_or(2, |n| n.get()); { let c = open(&path, false)?; if !import::ready(&c) { import::extras(&c)? } } let db = Db::new(path, cpus.clamp(2, 4))?;
        let mut settings = { let c = db.read(); parse(&c.query_row("SELECT value FROM settings WHERE key='server-settings'", [], |r| r.get(0)).optional()?.flatten(), json!({})) };
        let secret = match std::env::var("JWT_SECRET_KEY").ok().filter(|s| !s.is_empty()).or(settings["tokenSecret"].as_str().map(Into::into)).filter(|s| !s.is_empty()) { Some(s) => s, None => { let s = auth::new_secret(); settings["tokenSecret"] = json!(s); let t = date_text(now()); db.write().execute("INSERT INTO settings(key,value,createdAt,updatedAt) VALUES('server-settings',?1,?2,?2) ON CONFLICT(key) DO UPDATE SET value=?1", [settings.to_string(), t])?; s } };
        let tmp = std::env::temp_dir().join(format!("rustshelf-{}", std::process::id())); Ok(App { port: cfg.port, everywhere: matches!(cfg.host.as_str(), "0.0.0.0" | "::" | "[::]"), db, art: art::Art::open(&cfg.data, cfg.cache_mb.max(5) << 20, cpus.min(2))?, settings: RwLock::new(settings), secret, sessions: Default::default(), sock: Default::default(), own: own::Own::open(&cfg.data)?, guard: Default::default(), cutoff: Default::default(), started: std::time::Instant::now(), proxies: cfg.proxies, map: cfg.map, tmp, ffprobe: probe_name(&cfg.ffmpeg), ffmpeg: cfg.ffmpeg, tasks: Default::default(), scanning: Default::default(), cancel: Default::default(), rewatch: Default::default(), downloads: Default::default(), jobs: Default::default(), data: cfg.data, pages: Default::default(), sso: Default::default() })
    }
    /// Turns a path stored by Audiobookshelf into where that file is on this machine.
    pub fn path(&self, p: &str) -> PathBuf { for (a, b) in &self.map { if let Some(r) = p.strip_prefix(a.as_str()) && (r.is_empty() || r.starts_with('/')) { return Path::new(b).join(r.trim_start_matches('/')) } } if cfg!(windows) && p.len() == 2 && p.ends_with(':') { return format!("{p}/").into() } p.into() }
    pub fn px(&self) -> model::Prefixes { model::Prefixes(self.settings.read().unwrap_or_else(|e| e.into_inner())["sortingPrefixes"].as_array().into_iter().flatten().filter_map(|s| s.as_str().map(str::to_lowercase)).collect()) }
    pub fn public_settings(&self) -> Value { let mut s = self.settings.read().unwrap_or_else(|e| e.into_inner()).clone(); if let Some(o) = s.as_object_mut() { for k in ["tokenSecret", "authOpenIDClientID", "authOpenIDClientSecret", "authOpenIDMobileRedirectURIs", "authOpenIDGroupClaim", "authOpenIDAdvancedPermsClaim"] { o.shift_remove(k); } } s["version"] = json!(ABS_VERSION); s["timeZone"] = json!(iana_time_zone::get_timezone().unwrap_or("UTC".into())); s }
}
/// ffprobe comes with ffmpeg and sits next to it.
fn probe_name(f: &str) -> String { match f.rfind("ffmpeg") { Some(i) => format!("{}ffprobe{}", &f[..i], &f[i + 6..]), None => "ffprobe".into() } }
pub fn unescape(s: &str) -> String { let b = s.as_bytes(); let (mut o, mut i) = (Vec::with_capacity(b.len()), 0); while i < b.len() { if b[i] == b'%' && let Some(v) = b.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok()) { o.push(v); i += 3 } else { o.push(b[i]); i += 1 } } String::from_utf8_lossy(&o).into_owned() }
pub fn escape(s: &str) -> String { s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect() }

pub fn query_of(q: &str) -> HashMap<String, String> { q.split('&').filter(|s| !s.is_empty()).map(|p| { let (k, v) = p.split_once('=').unwrap_or((p, "")); (unescape(&k.replace('+', " ")), unescape(&v.replace('+', " "))) }).collect() }
/// Who is really asking. Only a proxy we trust may say so, and only its own word counts, because anyone can send this header.
fn address(peer: std::net::IpAddr, said: &str, proxies: Option<usize>) -> (String, bool) {
    let trust = proxies.map_or(!net::public(peer), |n| n > 0); if !trust { return (peer.to_string(), false) }
    let all: Vec<std::net::IpAddr> = said.split(',').filter_map(|s| { let s = s.trim(); s.parse().ok().or_else(|| s.parse::<SocketAddr>().ok().map(|a| a.ip())) }).map(|a: std::net::IpAddr| a.to_canonical()).collect();
    let far: Vec<_> = all.iter().rev().filter(|a| net::public(**a)).collect(); (far.get(proxies.unwrap_or(1).max(1) - 1).or(far.last()).copied().or(all.last()).copied().unwrap_or(peer).to_string(), true)
}
/// Removes uploads nobody picked up.
struct Leftovers(Vec<api::Upload>);
impl Drop for Leftovers { fn drop(&mut self) { for f in &self.0 { let _ = std::fs::remove_file(&f.path); } } }
async fn route(app: Arc<App>, peer: SocketAddr, req: Request) -> Response {
    let (mut parts, body) = req.into_parts(); let said = parts.headers.get_all("x-forwarded-for").iter().filter_map(|v| v.to_str().ok()).collect::<Vec<_>>().join(","); let (ip, trusted) = address(peer.ip().to_canonical(), &said, app.proxies); if !trusted { parts.headers.remove("x-forwarded-proto"); } let path = parts.uri.path().strip_prefix("/audiobookshelf").filter(|r| r.is_empty() || r.starts_with('/')).unwrap_or(parts.uri.path());
    if path.trim_end_matches('/') == "/socket.io" { return match WebSocketUpgrade::from_request_parts(&mut parts, &app).await { Ok(w) => { let a = app.clone(); w.max_message_size(256 << 10).max_frame_size(256 << 10).on_upgrade(move |s| sock::serve(a, s, own::far(&ip))) } Err(_) => (StatusCode::BAD_REQUEST, r#"{"code":0,"message":"Transport unknown"}"#).into_response() } }
    let query = query_of(parts.uri.query().unwrap_or(""));
    let path: Vec<String> = path.split('/').filter(|s| !s.is_empty()).map(unescape).collect(); let mut files = vec![]; let mut fields = None; let mut body = Some(body); let kind = parts.headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let head = parts.method == "HEAD"; let mut r = Req { method: if head { "GET".into() } else { parts.method.to_string() }, path, query, headers: parts.headers.clone(), body: json!({}), ip, files: vec![] };
    if kind.starts_with("multipart/form-data") {
        // Files go straight to disk, and only for people who are allowed to send them.
        let a = app.clone(); let (r2, ok) = match tokio::task::spawn_blocking(move || { let ok = auth::authenticate(&a, r.token()).is_ok_and(|u| u.can("upload") || u.admin()); (r, ok) }).await { Ok(x) => x, Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response() }; r = r2; if !ok { return (StatusCode::FORBIDDEN, "Forbidden").into_response() }
        let mut req = Request::from_parts(parts, body.take().unwrap());
        // axum stops a form at 2 MB unless told otherwise, which is smaller than any audiobook.
        axum::extract::DefaultBodyLimit::disable().apply(&mut req);
        let Ok(mut form) = axum::extract::Multipart::from_request(req, &app).await else { return (StatusCode::BAD_REQUEST, "Bad Request").into_response() }; let dir = app.data.join("uploads"); if tokio::fs::create_dir_all(&dir).await.is_err() { return StatusCode::INTERNAL_SERVER_ERROR.into_response() } let mut got = json!({}); let mut left = Leftovers(vec![]); let wait = std::time::Duration::from_secs(120);
        loop { match tokio::time::timeout(wait, form.next_field()).await.unwrap_or_else(|_| Ok(None)) { Ok(None) => break, Err(_) => return (StatusCode::BAD_REQUEST, "The upload was cut short").into_response(), Ok(Some(mut f)) => { let field = f.name().unwrap_or("").to_string(); match f.file_name().map(str::to_string) {
            None => { let mut b = vec![]; while let Ok(Ok(Some(c))) = tokio::time::timeout(wait, f.chunk()).await { b.extend_from_slice(&c); if b.len() > 1 << 20 { return StatusCode::PAYLOAD_TOO_LARGE.into_response() } } got[field.as_str()] = json!(String::from_utf8_lossy(&b)) }
            Some(name) => { let p = dir.join(edit::id()); if left.0.len() >= 5000 { return StatusCode::PAYLOAD_TOO_LARGE.into_response() } left.0.push(api::Upload { field, name, path: p.clone() }); let ok = async { let mut o = tokio::io::BufWriter::with_capacity(256 << 10, tokio::fs::File::create(&p).await?); while let Some(b) = tokio::time::timeout(wait, f.chunk()).await.map_err(std::io::Error::other)?.map_err(std::io::Error::other)? { tokio::io::AsyncWriteExt::write_all(&mut o, &b).await? } tokio::io::AsyncWriteExt::flush(&mut o).await }.await; if let Err(e) = ok { crate::failed!("Upload failed: {e}"); return (StatusCode::INTERNAL_SERVER_ERROR, "The file couldn't be saved").into_response() } }
        } } } } files = std::mem::take(&mut left.0); fields = Some(got)
    }
    // Only someone who is signed in may send more than a little, and nobody may take forever.
    let room = if r.path.first().is_some_and(|p| p == "api") && auth::verify(&app.secret, r.token()).is_some() { 10 << 20 } else { 64 << 10 };
    let b = match body { Some(b) => match tokio::time::timeout(std::time::Duration::from_secs(60), axum::body::to_bytes(b, room)).await { Ok(Ok(b)) => b, Ok(Err(_)) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(), Err(_) => return StatusCode::REQUEST_TIMEOUT.into_response() }, None => Default::default() };
    let form = kind.starts_with("application/x-www-form-urlencoded");
    let json = if let Some(f) = fields { f } else if b.is_empty() { json!({}) } else if form { json!(String::from_utf8_lossy(&b).split('&').filter_map(|p| p.split_once('=')).map(|(k, v)| (unescape(&k.replace('+', " ")), unescape(&v.replace('+', " ")))).collect::<HashMap<_, _>>()) } else { match serde_json::from_slice(&b) { Ok(v) => v, Err(_) => return (StatusCode::BAD_REQUEST, "Bad Request").into_response() } };
    let t0 = std::time::Instant::now(); r.body = json; r.files = files; let zip = r.header("accept-encoding").contains("gzip");
    let (r, out) = match tokio::task::spawn_blocking(move || { let o = api::handle(&app, &r).unwrap_or_else(|e| { crate::failed!("{} /{}: {e}", r.method, r.path.join("/")); Out::text(500, "Internal Server Error") }); drop(Leftovers(std::mem::take(&mut r.files))); let o = cache::pack(o, &r, zip); (r, o) }).await { Ok(x) => x, Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response() };
    // Addresses of shared books and downloads are secrets, so only their kind is written down.
    debug!("{} /{} {} in {:.1} ms ({})", r.method, if matches!(r.path.first().map(String::as_str), Some("public" | "share" | "hls")) { r.path[0].clone() } else { r.path.join("/") }.escape_debug(), out.status, t0.elapsed().as_secs_f64() * 1000.0, r.ip);
    let mut res = Response::builder().status(out.status); for (k, v) in &out.headers { if let Ok(v) = HeaderValue::from_str(v) { res = res.header(*k, v) } }
    let mut res = match out.body { Body::Text(s) => { let n = s.len(); res.header(header::CONTENT_LENGTH, n).body(if head { Stream::empty() } else { s.into() }) } Body::Bytes(b) => { let n = b.len(); if out.status != 304 { res = res.header(header::CONTENT_LENGTH, n) } res.body(if head { Stream::empty() } else { b.into() }) } Body::File(p) => return file(&p, &r, res, head).await, Body::Zip(v) => { let (tx, rx) = tokio::sync::mpsc::channel(8); if !head { tokio::task::spawn_blocking(move || if let Err(e) = zipped(v, Pipe(tx.clone(), Vec::with_capacity(128 << 10))) { let _ = tx.blocking_send(Err(std::io::Error::other(e.to_string()))); }); } res.body(Stream::from_stream(tokio_stream(rx))) } Body::Ready(_) => unreachable!() }.unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    secure(&mut res); res
}
/// Sends a zip while it is being made, so even huge folders need no extra space.
struct Pipe(tokio::sync::mpsc::Sender<std::io::Result<axum::body::Bytes>>, Vec<u8>);
impl Write for Pipe { fn write(&mut self, b: &[u8]) -> std::io::Result<usize> { self.1.extend_from_slice(b); if self.1.len() >= 64 << 10 { self.flush()? } Ok(b.len()) } fn flush(&mut self) -> std::io::Result<()> { if self.1.is_empty() { return Ok(()) } let b = std::mem::replace(&mut self.1, Vec::with_capacity(128 << 10)); self.0.blocking_send(Ok(b.into())).map_err(|_| std::io::ErrorKind::BrokenPipe.into()) } }
fn zipped(v: Vec<(String, PathBuf)>, p: Pipe) -> Res<()> { let mut z = zip::ZipWriter::new_stream(p); let o = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored).large_file(true); for (n, p) in v { let Ok(mut f) = std::fs::File::open(&p) else { crate::warned!("Left {} out of a download because it can't be read", p.display()); continue }; z.start_file(n, o)?; std::io::copy(&mut f, &mut z)?; } z.finish()?.into_inner().flush()?; Ok(()) }
fn tokio_stream(rx: tokio::sync::mpsc::Receiver<std::io::Result<axum::body::Bytes>>) -> impl futures_util::Stream<Item = std::io::Result<axum::body::Bytes>> { futures_util::stream::unfold(rx, |mut rx| async { rx.recv().await.map(|b| (b, rx)) }) }
fn secure(r: &mut Response) { let h = r.headers_mut(); h.insert("referrer-policy", HeaderValue::from_static("no-referrer")); h.insert("x-content-type-options", HeaderValue::from_static("nosniff")); h.insert("x-frame-options", HeaderValue::from_static("SAMEORIGIN")); h.insert("cross-origin-opener-policy", HeaderValue::from_static("same-origin"));
    let page = h.get(header::CONTENT_TYPE).is_some_and(|t| t.as_bytes().starts_with(b"text/html")); let pdf = h.get(header::CONTENT_TYPE).is_some_and(|t| t == "application/pdf"); h.insert("content-security-policy", if page { HeaderValue::from_str(&web::POLICY).unwrap_or(HeaderValue::from_static("default-src 'self'")) } else if pdf { HeaderValue::from_static("frame-ancestors 'self'") } else if h.get(header::CONTENT_TYPE).is_some_and(|t| t.as_bytes().starts_with(b"text/javascript")) { HeaderValue::from_static(web::WORKER) } else { HeaderValue::from_static("default-src 'none'; frame-ancestors 'self'") }); }
/// Sends a file, or the part of it an app asked for, without reading it all into memory.
async fn file(p: &Path, r: &Req, res: axum::http::response::Builder, head: bool) -> Response {
    let Ok(mut f) = tokio::fs::File::open(p).await else { crate::failed!("Can't open {}", p.display()); return (StatusCode::NOT_FOUND, "Not Found").into_response() }; let Ok(m) = f.metadata().await else { return StatusCode::NOT_FOUND.into_response() }; if !m.is_file() { return StatusCode::NOT_FOUND.into_response() }
    let (len, t) = (m.len(), m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64)); let tag = format!("W/\"{len:x}-{t:x}\""); let date = chrono::DateTime::from_timestamp_millis(t).unwrap_or_default().format("%a, %d %b %Y %H:%M:%S GMT").to_string();
    let mut res = res.header(header::ACCEPT_RANGES, "bytes").header(header::ETAG, &tag).header(header::LAST_MODIFIED, &date).header(header::CACHE_CONTROL, "private, max-age=0");
    let done = |b: Result<Response, axum::http::Error>| { let mut r = b.unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()); secure(&mut r); r };
    if r.header("if-none-match") == tag { return done(res.status(304).body(Stream::empty())) } let (mut a, mut z) = (0, len);
    let cond = r.header("if-range"); if let Some(x) = r.header("range").strip_prefix("bytes=").filter(|x| !x.contains(',') && (cond.is_empty() || cond == tag || cond == date)) && let Some((s, e)) = x.split_once('-') {
        let part = match (s.trim().parse::<u64>(), e.trim().parse::<u64>()) { (Ok(s), Ok(e)) if s <= e => Some((s, e.saturating_add(1).min(len))), (Ok(s), Err(_)) if e.trim().is_empty() => Some((s, len)), (Err(_), Ok(n)) if s.trim().is_empty() && n > 0 => Some((len.saturating_sub(n), len)), _ => None };
        match part { Some((s, e)) if s < len => { a = s; z = e; res = res.status(206).header(header::CONTENT_RANGE, format!("bytes {a}-{}/{len}", z - 1)) } Some(_) => return done(res.status(416).header(header::CONTENT_RANGE, format!("bytes */{len}")).body(Stream::empty())), None => {} }
    }
    if a > 0 && f.seek(SeekFrom::Start(a)).await.is_err() { return StatusCode::INTERNAL_SERVER_ERROR.into_response() }
    done(res.header(header::CONTENT_LENGTH, z - a).body(if head { Stream::empty() } else { Stream::from_stream(tokio_util::io::ReaderStream::with_capacity(f.take(z - a), 64 << 10)) }))
}

/// Raises the number of open files and connections the system allows, and says how many there are.
#[cfg(unix)]
fn files_allowed() -> usize { unsafe { let mut l = libc::rlimit { rlim_cur: 0, rlim_max: 0 }; if libc::getrlimit(libc::RLIMIT_NOFILE, &mut l) != 0 { return 1024 } let was = l.rlim_cur; l.rlim_cur = l.rlim_max.min(16_384).max(was); if libc::setrlimit(libc::RLIMIT_NOFILE, &l) == 0 { l.rlim_cur as usize } else { was as usize } } }
#[cfg(not(unix))]
fn files_allowed() -> usize { 8192 }
/// Takes connections in, with a limit in total and per address, and hangs up on those that never finish asking.
async fn accept(listen: tokio::net::TcpListener, app: Arc<App>, files: usize) {
    let room = Arc::new(tokio::sync::Semaphore::new((files / 3).clamp(128, 4096))); let each: Arc<Mutex<HashMap<String, usize>>> = Default::default(); struct Seat(Arc<Mutex<HashMap<String, usize>>>, String); impl Drop for Seat { fn drop(&mut self) { let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner()); if let Some(n) = m.get_mut(&self.1) { *n -= 1; if *n == 0 { m.remove(&self.1); } } } }
    loop {
        let (s, peer) = match listen.accept().await { Ok(x) => x, Err(_) => { tokio::time::sleep(std::time::Duration::from_millis(50)).await; continue } }; let Ok(permit) = room.clone().try_acquire_owned() else { continue }; let ip = peer.ip().to_canonical();
        // A proxy at home speaks for many people, so only addresses from outside are counted one by one.
        let seat = if net::public(ip) && app.proxies.is_none_or(|n| n == 0) { let k = auth::network(&ip.to_string()); let mut m = each.lock().unwrap_or_else(|e| e.into_inner()); let n = m.entry(k.clone()).or_default(); if *n >= 100 { continue } *n += 1; drop(m); Some(Seat(each.clone(), k)) } else { None };
        let _ = s.set_nodelay(true); let app = app.clone(); tokio::spawn(async move {
            let _keep = (permit, seat); let svc = hyper::service::service_fn(move |q: hyper::Request<hyper::body::Incoming>| { let app = app.clone(); async move { Ok::<_, std::convert::Infallible>(route(app, peer, q.map(Stream::new)).await) } });
            let _ = hyper::server::conn::http1::Builder::new().timer(hyper_util::rt::TokioTimer::new()).header_read_timeout(std::time::Duration::from_secs(30)).max_buf_size(64 << 10).serve_connection(hyper_util::rt::TokioIo::new(s), svc).with_upgrades().await;
        });
    }
}
async fn serve(cfg: Config) -> Res<()> {
    let addr = format!("{}:{}", if cfg.host.contains(':') && !cfg.host.starts_with('[') { format!("[{}]", cfg.host) } else { cfg.host.clone() }, cfg.port); let app = Arc::new(App::load(cfg)?); logs::begin(&app)?; if app.secret.len() < 32 { crate::warned!("Warning: the key that signs people in is short enough to guess. Take JWT_SECRET_KEY away, or set it to at least 32 random characters.") }
    let listen = tokio::net::TcpListener::bind(&addr).await.map_err(|e| format!("Can't listen on {addr}: {e}"))?; let v = env!("CARGO_PKG_VERSION"); if app.everywhere { crate::info!("rustshelf {v} is ready at http://localhost:{}{}", app.port, desk::lan().map(|a| format!(", and at http://{a}:{} from other devices at home", app.port)).unwrap_or_default()) } else { crate::info!("rustshelf {v} is ready at http://{addr}") } if desk::clicked() { println!("Keep this window open. Closing it stops rustshelf."); desk::browse(&format!("http://localhost:{}", app.port)) }
    if std::process::Command::new(&app.ffmpeg).arg("-version").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().is_err() { crate::warned!("ffmpeg wasn't found. Scanning, tags and conversion need it.{}", if cfg!(windows) { " To get it, run this and then start rustshelf again: winget install Gyan.FFmpeg" } else { "" }) }
    { let c = app.db.read(); let mut q = c.prepare("SELECT path FROM libraryFolders")?; for f in q.query_map([], |r| r.get::<_, String>(0))? { let f = f?; let p = app.path(&f); if !p.is_dir() { crate::warned!("Library folder {} isn't here. Use --map {f}=/where/it/is", p.display()) } } }
    let a = app.clone(); tokio::spawn(async move { loop { tokio::time::sleep(std::time::Duration::from_secs(3600)).await; let a = a.clone(); let _ = tokio::task::spawn_blocking(move || { play::sweep(&a, false); let _ = a.db.write().execute("DELETE FROM sessions WHERE expiresAt<?1", [date_text(now())]); }).await; } });
    tokio::spawn(async { loop { tokio::time::sleep(std::time::Duration::from_secs(15)).await; let _ = tokio::task::spawn_blocking(|| trim(false)).await; } });
    private(&app.data); { let a = app.clone(); std::thread::spawn(move || scan::watch(a)); let a = app.clone(); std::thread::spawn(move || admin::clock(a)); }
    let stop = async { let int = tokio::signal::ctrl_c(); #[cfg(unix)] { let mut t = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).unwrap(); tokio::select! { _ = int => {}, _ = t.recv() => {} } } #[cfg(windows)] { use tokio::signal::windows as w; let (mut a, mut b, mut c, mut d) = (w::ctrl_close().unwrap(), w::ctrl_shutdown().unwrap(), w::ctrl_logoff().unwrap(), w::ctrl_break().unwrap()); tokio::select! { _ = int => {}, _ = a.recv() => {}, _ = b.recv() => {}, _ = c.recv() => {}, _ = d.recv() => {} } } #[cfg(not(any(unix, windows)))] { let _ = int.await; } };
    let note = desk::note(&app.data); let _ = std::fs::remove_file(&note); let asked = async { while !note.exists() { tokio::time::sleep(std::time::Duration::from_secs(1)).await } };
    tokio::select! { _ = accept(listen, app.clone(), files_allowed()) => {} _ = stop => crate::info!("Stopping."), _ = asked => crate::info!("Stopping.") }
    tokio::task::block_in_place(|| play::sweep(&app, true)); let _ = std::fs::remove_dir_all(&app.tmp); let _ = std::fs::remove_file(&note); logs::finish(); Ok(())
}
/// The database holds passwords and keys, so other accounts on this machine can't read it.
#[cfg(unix)]
fn private(dir: &Path) { use std::os::unix::fs::PermissionsExt; for f in ["library.db", "library.db-wal", "library.db-shm", "extra.db", "extra.db-wal", "extra.db-shm"] { let _ = std::fs::set_permissions(dir.join(f), std::fs::Permissions::from_mode(0o600)); } }
#[cfg(not(unix))]
fn private(_: &Path) {}
#[cfg(test)] mod tests { use super::*; #[test] fn who() {
    let a = |p: &str, s: &str, n| address(p.parse().unwrap(), s, n).0; assert_eq!(a("8.8.8.8", "1.1.1.1", None), "8.8.8.8"); assert_eq!(a("172.17.0.1", "6.6.6.6, 1.1.1.1", None), "1.1.1.1"); assert_eq!(a("172.17.0.1", "6.6.6.6, 1.1.1.1, 10.0.0.2", None), "1.1.1.1");
    assert_eq!(a("10.0.0.1", "1.1.1.1, 104.16.0.1", Some(2)), "1.1.1.1"); assert_eq!(a("10.0.0.1", "1.1.1.1", Some(0)), "10.0.0.1"); assert_eq!(a("10.0.0.1", "", None), "10.0.0.1"); assert_eq!(a("8.8.8.8", "1.1.1.1", Some(1)), "1.1.1.1"); assert_eq!(a("10.0.0.1", "junk, 192.168.1.5", None), "192.168.1.5") } }
/// Hands memory back to the system after busy moments, which matters on small machines.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn trim(setup: bool) { unsafe { if setup { libc::mallopt(libc::M_ARENA_MAX, 2); libc::mallopt(libc::M_MMAP_THRESHOLD, 256 << 10); } else { libc::malloc_trim(0); } } }
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn trim(_: bool) {}
fn run() -> Res<()> {
    trim(true);
    let mut args = std::env::args().skip(1); let (mut words, mut opt): (Vec<String>, HashMap<String, Vec<String>>) = Default::default();
    for (k, v) in std::env::vars() { if let Some(k) = k.strip_prefix("RUSTSHELF_") { let v = if k == "MAP" { v.split(';').map(Into::into).collect() } else { vec![v] }; opt.insert(k.to_lowercase().replace('_', "-"), v); } }
    let mut seen = std::collections::HashSet::new();
    while let Some(a) = args.next() { match a.strip_prefix("--") { Some("help") => words = vec!["help".into()], Some(k @ ("replace" | "background")) => { opt.insert(k.into(), vec![]); } Some(k) => { let (k, v) = match k.split_once('=') { Some((k, v)) if k != "map" => (k.to_string(), v.to_string()), _ => (k.to_string(), args.next().ok_or(format!("--{k} needs a value."))?) }; if !["data", "host", "port", "map", "cache-mb", "ffmpeg", "metadata", "proxies"].contains(&k.as_str()) { return Err(format!("There is no option --{k}.\n\n{HELP}").into()) } if seen.insert(k.clone()) { opt.remove(&k); } opt.entry(k).or_default().push(v) } None => words.push(a) } }
    let one = |k: &str| opt.get(k).and_then(|v| v.last()).cloned(); let mut cfg = Config::default(); if let Some(v) = one("data") { cfg.data = v.into() } if let Some(v) = one("host") { cfg.host = v } if let Some(v) = one("ffmpeg") { cfg.ffmpeg = v }
    if let Some(v) = one("port") { cfg.port = v.parse().map_err(|_| "--port needs a number.")? } if let Some(v) = one("proxies") { cfg.proxies = Some(v.parse().map_err(|_| "--proxies needs a number.")?) } if let Some(v) = one("cache-mb") { cfg.cache_mb = v.parse().map_err(|_| "--cache-mb needs a number.")? }
    for m in opt.get("map").into_iter().flatten() { let (a, b) = m.split_once('=').ok_or("--map looks like OLD=NEW, for example /audiobooks=/mnt/books")?; cfg.map.push((a.trim_end_matches('/').into(), b.into())) } cfg.map.sort_by_key(|m| std::cmp::Reverse(m.0.len()));
    match words.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["stop"] => desk::stop(&cfg.data),
        ["autostart", how @ ("on" | "off")] => { let mut a = vec!["--background".to_string(), "--data".into(), std::path::absolute(&cfg.data)?.to_string_lossy().into_owned()]; for k in ["host", "port", "map", "cache-mb", "ffmpeg", "proxies"] { for v in opt.get(k).into_iter().flatten() { a.push(format!("--{k}")); a.push(v.clone()) } } desk::autostart(*how == "on", &a) }
        [] | ["serve"] if opt.contains_key("background") => desk::background(&cfg.data, cfg.port, &std::env::args().skip(1).filter(|a| a != "--background").collect::<Vec<_>>()),
        ["import", from] => import::run(&cfg.data, Path::new(from), one("metadata").as_deref().map(Path::new), opt.contains_key("replace")),
        ["passwd", name] => { let app = App::load(cfg)?; print!("New password for {name}: "); std::io::stdout().flush()?; let mut s = String::new(); std::io::stdin().lock().read_line(&mut s)?; let s = s.trim_end_matches(['\r', '\n']); if !auth::long_enough(s) { return Err(auth::SHORT.into()) } auth::set_password(&app.db.write(), name, s)?; println!("Done. {name} can now sign in with it."); Ok(()) }
        [] | ["serve"] => tokio::runtime::Builder::new_multi_thread().worker_threads(std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 4)).max_blocking_threads(24).thread_keep_alive(std::time::Duration::from_secs(20)).enable_all().build()?.block_on(serve(Config { fresh: true, ..cfg })),
        ["help"] => { println!("{HELP}"); Ok(()) } _ => Err(HELP.into()),
    }
}
fn main() { if let Err(e) = run() { eprintln!("{e}"); if desk::clicked() { eprintln!("\nPress Enter to close this window."); let _ = std::io::stdin().read_line(&mut String::new()); } std::process::exit(1) } }
