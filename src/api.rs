//! Every route the server answers, in the same shapes Audiobookshelf uses.
use crate::{App, auth::{self, User}, db::*, model::{self, Item, Media}, play, query::{self, Ctx, Library, Page}};
use rusqlite::{Connection, OptionalExtension, params, types::Value as Sql};
use serde_json::{Value, json};
use std::{collections::HashMap, path::PathBuf, sync::Arc};

pub struct Req { pub method: String, pub path: Vec<String>, pub query: HashMap<String, String>, pub headers: axum::http::HeaderMap, pub body: Value, pub ip: String, pub files: Vec<Upload> }
/// A file sent with a form, already saved to disk.
pub struct Upload { pub field: String, pub name: String, pub path: PathBuf }
impl Req {
    pub fn header(&self, k: &str) -> &str { self.headers.get(k).and_then(|v| v.to_str().ok()).unwrap_or("") }
    pub fn q(&self, k: &str) -> &str { self.query.get(k).map_or("", String::as_str) }
    pub fn cookie(&self, k: &str) -> Option<String> { self.header("cookie").split(';').find_map(|c| c.trim().strip_prefix(k)?.strip_prefix('=').map(crate::unescape)) }
    pub fn token(&self) -> &str { let h = self.header("authorization"); if h.get(..7).is_some_and(|b| b.eq_ignore_ascii_case("bearer ")) { h[7..].trim() } else if self.method == "GET" { self.q("token") } else { "" } }
    pub fn includes(&self, k: &str) -> bool { self.q("include").split(',').any(|x| x.trim().eq_ignore_ascii_case(k)) }
    /// limit and page, which must be whole numbers when given.
    fn count(&self, k: &str) -> Result<i64, Out> { match self.query.get(k) { None => Ok(0), Some(s) => s.parse::<f64>().ok().map_or(Some(0), |n| (n.fract() == 0.0 && (0.0..1e9).contains(&n)).then_some(n as i64)).ok_or_else(|| Out::text(400, format!("Invalid request. {k} must be a positive integer"))) } }
    pub fn secure(&self) -> bool { self.header("x-forwarded-proto").starts_with("https") }
}
pub enum Body { Text(String), Bytes(Vec<u8>), File(PathBuf), Zip(Vec<(String, PathBuf)>), Ready(Arc<crate::cache::Page>) }
pub struct Out { pub status: u16, pub headers: Vec<(&'static str, String)>, pub body: Body }
impl Out {
    pub fn text(status: u16, s: impl Into<String>) -> Out { Out { status, headers: vec![("content-type", "text/plain; charset=utf-8".into())], body: Body::Text(s.into()) } }
    pub fn json(v: Value) -> Out { Out { status: 200, headers: vec![("content-type", "application/json; charset=utf-8".into())], body: Body::Text(v.to_string()) } }
    pub fn bytes(mime: String, b: Vec<u8>) -> Out { Out { status: 200, headers: vec![("content-type", mime)], body: Body::Bytes(b) } }
    pub fn file(p: PathBuf, mime: String) -> Out { Out { status: 200, headers: vec![("content-type", mime)], body: Body::File(p) } }
    pub fn with(mut self, k: &'static str, v: impl Into<String>) -> Out { self.headers.push((k, v.into())); self }
    /// Names what kind of file this is.
    pub fn kind(mut self, t: &str) -> Out { self.headers.retain(|h| h.0 != "content-type"); self.with("content-type", t) }
    pub fn status(mut self, s: u16) -> Out { self.status = s; self }
}
pub fn code(s: u16) -> Out { Out::text(s, match s { 200 => "OK", 400 => "Bad Request", 401 => "Unauthorized", 403 => "Forbidden", 404 => "Not Found", 501 => "This isn't in rustshelf yet", _ => "Internal Server Error" }) }
pub type R = Res<Out>;
pub fn ok<T: Into<Value>>(v: T) -> R { Ok(Out::json(v.into())) }
pub fn no(s: u16) -> R { Ok(code(s)) }
fn is_uuid(s: &str) -> bool { uuid::Uuid::parse_str(s).is_ok() }

pub fn mime(ext: &str) -> &'static str {
    match ext.trim_start_matches('.').to_lowercase().as_str() { "mp3" | "mpeg" | "mpg" => "audio/mpeg", "m4b" | "m4a" | "mp4" => "audio/mp4", "ogg" | "oga" | "opus" => "audio/ogg", "aac" => "audio/aac", "flac" => "audio/flac", "wma" => "audio/x-ms-wma", "aiff" | "aif" => "audio/x-aiff", "wav" => "audio/wav", "webm" | "webma" => "audio/webm", "mka" => "audio/x-matroska", "awb" => "audio/amr-wb", "caf" => "audio/x-caf", "epub" => "application/epub+zip", "pdf" => "application/pdf", "mobi" => "application/x-mobipocket-ebook", "azw3" => "application/vnd.amazon.ebook", "cbz" => "application/vnd.comicbook+zip", "cbr" => "application/vnd.comicbook-rar", "jpg" | "jpeg" => "image/jpeg", "png" => "image/png", "webp" => "image/webp", "json" => "application/json", "txt" | "nfo" => "text/plain; charset=utf-8", _ => "application/octet-stream" }
}
pub fn send(app: &App, f: &Value, name: Option<&str>) -> Out {
    let p = app.path(f["metadata"]["path"].as_str().unwrap_or("")); let o = Out::file(p, mime(f["metadata"]["ext"].as_str().unwrap_or("")).into());
    match name { Some(n) => attach(o, n), None => o }
}
/// Asks browsers to save the answer as a file with this name.
pub fn attach(o: Out, n: &str) -> Out { let safe: String = n.chars().map(|c| if c.is_ascii() && !c.is_ascii_control() && c != '"' && c != '\\' { c } else { '_' }).collect(); o.with("content-disposition", format!("attachment; filename=\"{safe}\"; filename*=UTF-8''{}", crate::escape(n))) }
pub fn login_payload(app: &App, c: &Connection, u: &User) -> Res<Value> {
    let libs = query::libraries(c)?; let mail: Option<String> = c.query_row("SELECT value FROM settings WHERE key='email-settings'", [], |r| r.get(0)).optional()?.flatten();
    let devices: Vec<Value> = parse(&mail, json!({}))["ereaderDevices"].as_array().into_iter().flatten().filter(|d| match d["availabilityOption"].as_str().unwrap_or("adminOrUp") { "adminOrUp" => u.admin(), "userOrUp" => u.admin() || u.kind == "user", "guestOrUp" => true, "specificUsers" => d["users"].as_array().is_some_and(|a| a.iter().any(|x| *x == u.id)), _ => false }).cloned().collect();
    Ok(json!({"user": u.json(c)?, "userDefaultLibraryId": libs.iter().find(|l| u.library_ok(&l.id)).map(|l| &l.id), "serverSettings": app.public_settings(), "ereaderDevices": devices, "Source": "docker"}))
}
pub fn cookie(r: &Req, token: &str, age: i64) -> String { format!("refresh_token={token}; Max-Age={age}; Path=/; HttpOnly; SameSite=Lax{}", if r.secure() { "; Secure" } else { "" }) }

pub fn handle(app: &Arc<App>, r: &Req) -> R {
    let p: Vec<&str> = r.path.iter().map(String::as_str).collect(); let m = r.method.as_str();
    match (m, p.as_slice()) {
        ("GET", []) | ("GET", ["login"]) => Ok(Out { status: 200, headers: vec![("content-type", "text/html; charset=utf-8".into()), ("cache-control", "no-cache".into())], body: Body::Text(crate::web::PAGE.into()) }),
        ("GET", ["web", "fonts", f]) => crate::web::font(f).map_or_else(|| no(404), Ok),
        ("GET", ["ping"]) => ok(json!({"success": true})), ("GET", ["healthcheck"]) => no(200),
        ("GET", ["status"]) => { let (sso, local) = (crate::sso::on(app), crate::sso::local(app)); let s = app.settings.read().unwrap_or_else(|e| e.into_inner()); ok(json!({"app": "audiobookshelf", "serverVersion": crate::ABS_VERSION, "isInit": crate::admin::has_root(app), "language": s["language"], "authMethods": if sso { if local { json!(["local", "openid"]) } else { json!(["openid"]) } } else { json!(["local"]) }, "authFormData": {"authLoginCustomMessage": s["authLoginCustomMessage"], "authOpenIDButtonText": s["authOpenIDButtonText"], "authOpenIDAutoLaunch": sso && s["authOpenIDAutoLaunch"] == true}, "serverName": "rustshelf", "rustshelfVersion": env!("CARGO_PKG_VERSION")})) }
        ("POST", ["init"]) => crate::admin::init(app, r),
        ("POST", ["login"]) => {
            let (n, pw) = (r.body["username"].as_str().unwrap_or(""), r.body["password"].as_str().unwrap_or(""));
            let u = auth::by_name(&app.db.read(), n)?; let near = match &u { Some(u) => auth::familiar(&app.db.read(), &u.id, &r.ip), None => false };
            let good = auth::guarded(app, &r.ip, n, near, || match &u { Some(u) if u.pash.as_deref().is_some_and(|h| !h.is_empty()) => auth::check_password(u, pw) && u.active && (crate::sso::local(app) || !crate::sso::on(app) || u.kind == "root"), _ => { let _ = bcrypt_dummy(pw); false } }); let Some(good) = good else { return Ok(Out::text(429, "Too many authentication requests")) };
            let Some(u) = u.filter(|_| good) else { crate::own::log(app, "wrong", "", &r.ip, &format!("Wrong password for {}", n.chars().take(60).collect::<String>()), false); return no(401) }; auth::strengthen(app, &u, pw);
            let (a, t) = auth::start_session(app, &u, &r.ip, r.header("user-agent"))?; let mut j = login_payload(app, &app.db.read(), &u)?; let give = r.header("x-return-tokens") == "true";
            j["user"]["refreshToken"] = if give { json!(t) } else { Value::Null }; j["user"]["accessToken"] = json!(a); let o = Out::json(j); Ok(if give { o } else { o.with("set-cookie", cookie(r, &t, auth::REFRESH)) })
        }
        ("POST", ["auth", "refresh"]) => {
            let h = r.header("x-refresh-token"); let give = !h.is_empty(); let t = if give { Some(h.to_string()) } else { r.cookie("refresh_token") }; let Some(t) = t else { return Ok(Out::json(json!({"error": "No refresh token provided"})).status(401)) };
            match auth::refresh(app, &t) { Err(e) => Ok(Out::json(json!({"error": e})).status(401)), Ok((u, a, t)) => { let mut j = login_payload(app, &app.db.read(), &u)?; j["user"]["accessToken"] = json!(a); j["user"]["refreshToken"] = if give { json!(t) } else { Value::Null }; Ok(Out::json(j).with("set-cookie", cookie(r, &t, auth::REFRESH))) } }
        }
        ("GET", ["auth", "openid", rest @ ..]) => Ok(crate::sso::route(app, r, rest)?.unwrap_or_else(|| code(404))),
        ("POST", ["logout"]) => {
            let out = crate::sso::goodbye(app, r);
            let t = r.cookie("refresh_token").unwrap_or_else(|| r.header("x-refresh-token").into());
            if !t.is_empty() { app.db.write().execute(if r.q("allDevices") == "1" { "DELETE FROM sessions WHERE userId IN (SELECT userId FROM sessions WHERE refreshToken=?1 OR lastRefreshToken=?1)" } else { "DELETE FROM sessions WHERE refreshToken=?1 OR lastRefreshToken=?1" }, [&t])?; }
            Ok(Out::json(json!({"redirect_url": out})).with("set-cookie", cookie(r, "", 0)).with("set-cookie", "auth_method=; Max-Age=0; Path=/").with("set-cookie", "openid_id_token=; Max-Age=0; Path=/"))
        }
        ("GET", ["web", f @ ..]) => crate::web::asset(f).map_or_else(|| no(404), Ok), ("GET", ["sw.js"]) => Ok(crate::web::worker()), ("GET", ["share", _]) => Ok(crate::web::share()),
        ("GET", ["public", "share", s, rest @ ..]) => crate::more::public(app, r, s, rest),
        ("GET", ["public", "get", t]) => crate::own::follow(app, r, t),
        ("GET", ["hls", id, file]) => {
            let Some(s) = play::stream(app, id) else { return no(404) }; if file.ends_with(".m3u8") { return Ok(Out::bytes("application/vnd.apple.mpegurl".into(), s.playlist().into_bytes())) }
            match file.strip_prefix("output-").and_then(|f| f.strip_suffix(".ts")).and_then(|n| n.parse().ok()) { Some(n) => match s.segment(n) { Some(f) => Ok(Out::file(f, "video/mp2t".into())), None => no(404) }, None => no(400) }
        }
        ("GET", ["public", "session", id, "track", n]) => {
            let Some(s) = app.sessions.lock().unwrap_or_else(|e| e.into_inner()).get(*id).cloned() else { return no(404) }; let s = s.lock().unwrap_or_else(|e| e.into_inner()); let Ok(n) = n.parse::<i64>() else { return no(400) };
            let t = s.tracks.iter().find(|t| t["index"].as_i64().unwrap_or(1) == n).or(if s.j["mediaType"] == "podcast" && n == 0 { s.tracks.first() } else { None }); let Some(t) = t else { return no(404) };
            if s.j["playMethod"] == 2 { return Ok(Out::text(302, "Found").with("location", t["contentUrl"].as_str().unwrap_or("").to_string())) } Ok(send(app, t, None))
        }
        // Covers and author photos are open, so image views can load them without a token.
        ("GET", ["api", kind @ ("items" | "authors"), id, "cover" | "image"]) => {
            if !is_uuid(id) { return no(400) } let kind = if *kind == "items" { "item" } else { "author" }; let px = |k: &str| r.q(k).parse::<i64>().ok().map_or(0, |n| n.clamp(0, 4096) as u32);
            let f = match r.q("format") { "" => if r.header("accept").contains("image/webp") || r.header("accept").contains("*/*") { "webp" } else { "jpeg" }, "jpg" => "jpeg", f @ ("webp" | "jpeg" | "png") => f, _ => return no(400) };
            let (w, h) = (px("width"), px("height")); let got = if r.query.contains_key("raw") { app.art.raw(app, kind, id)? } else { app.art.sized(app, kind, id, if w == 0 && h == 0 { 400 } else { w }, h, f)? };
            match got { Some((t, d)) => { let tag = { use std::hash::{DefaultHasher, Hash, Hasher}; let mut x = DefaultHasher::new(); d.hash(&mut x); format!("\"{:x}\"", x.finish()) }; let o = if r.header("if-none-match") == tag { Out::bytes(t, vec![]).status(304) } else { Out::bytes(t, d) }; Ok(o.with("etag", tag).with("cache-control", if r.query.contains_key("ts") { "private, max-age=86400" } else { "private, no-cache" })) } None => no(404) }
        }
        (_, ["api", rest @ ..]) => match auth::authenticate(app, r.token()) { Ok(u) => { if crate::own::closed(app, r, m, rest) { return Ok(Out::text(403, crate::own::CLOSED)) } let what = crate::own::describe(app, r, m, rest); let o = crate::cache::through(app, r, &u, m, rest, || api(app, r, &u, m, rest))?; if what.is_some() && o.status < 300 { crate::own::note(app, r, &u, m, rest, what) } Ok(o) } Err(_) => no(401) },
        _ => no(404),
    }
}
/// Spends the same time on unknown names, so guessing can't reveal which accounts exist.
fn bcrypt_dummy(pw: &str) -> bool { bcrypt::verify(pw, "$2b$10$abcdefghijklmnopqrstuuDvBVGR6FXY0lCw3VfhJ2Mcm8yCz3n9C").unwrap_or(false) }

pub fn api(app: &Arc<App>, r: &Req, u: &User, m: &str, p: &[&str]) -> R {
    for f in [crate::logs::route, crate::own::route, crate::more::route, crate::year::route, crate::change::route, crate::feed::route, crate::tools::route, crate::admin::route] { if let Some(o) = f(app, r, u, m, p)? { return Ok(o) } }
    let px = app.px(); let c = app.db.read(); let ctx = Ctx { c: &c, user: u, px: &px, ignore_prefix: app.settings.read().unwrap_or_else(|e| e.into_inner())["sortingIgnorePrefix"] == true };
    let changed = |app: &App| -> Res<Value> { let j = { let c = app.db.read(); auth::by_id(&c, &u.id)?.ok_or("The user is gone")?.json(&c)? }; app.sock.user(&u.id, "user_updated", &j); Ok(j) };
    macro_rules! item { ($id:expr) => { match find(&c, u, $id)? { Ok(i) => i, Err(s) => return no(s) } } }
    macro_rules! int { ($k:expr) => { match r.count($k) { Ok(n) => n, Err(o) => return Ok(o) } } }
    match (m, p) {
        ("GET", ["me"]) => ok(u.json(&c)?), ("POST", ["authorize"]) => ok(login_payload(app, &c, u)?),
        ("GET", ["libraries"]) => { let mut v = vec![]; for l in query::libraries(&c)? { if u.library_ok(&l.id) { let mut j = l.json.clone(); if r.includes("stats") { j["stats"] = ctx.stats(&l, false)? } v.push(j) } } ok(json!({"libraries": v})) }
        (_, ["libraries", id, rest @ ..]) => {
            if !u.library_ok(id) { return no(403) } let Some(l) = query::library(&c, id)? else { return Ok(Out::text(404, "Library not found")) };
            if let ("POST" | "GET", ["scan"]) = (m, rest) { if !u.admin() { return no(403) } drop(c); let (a, id, force) = (app.clone(), l.id.clone(), r.q("force") == "1"); std::thread::spawn(move || { if let Err(e) = crate::scan::library(&a, &id, force) { crate::failed!("Scan failed: {e}") } }); return no(200) }
            if m != "GET" { return no(501) } library(r, &ctx, &l, rest, int!("limit"), int!("page"))
        }
        ("POST", ["items", "batch", "get"]) => { let mut v = vec![]; for id in r.body["libraryItemIds"].as_array().into_iter().flatten().filter_map(Value::as_str) { v.push(item!(id).expanded(&px)) } if v.is_empty() { return Ok(Out::text(403, "Invalid payload")) } ok(json!({"libraryItems": v})) }
        ("GET", ["items", id]) => {
            let i = item!(id); if r.q("expanded") != "1" { return ok(i.json()) } let mut j = i.expanded(&px);
            if r.includes("progress") { let ep = r.query.get("episode"); j["userMediaProgress"] = play::all_progress(&c, &u.id)?.iter().find(|x| x.item() == i.id && ep.is_none_or(|e| x.media == *e)).map_or(Value::Null, |x| x.json()) } if r.includes("rssfeed") { j["rssFeed"] = Value::Null } if r.includes("share") && i.is_book() && u.admin() { j["mediaItemShare"] = Value::Null } if r.includes("downloads") && !i.is_book() { j["episodeDownloadsQueued"] = json!([]) } ok(j)
        }
        ("POST", ["items", id, "play"]) => { let i = item!(id); if !i.is_book() || i.tracks(None).is_empty() { return no(404) } drop(c); ok(play::start(app, u, r, &i, None)?) }
        ("POST", ["items", id, "play", ep]) => { let i = item!(id); if i.is_book() { return no(400) } if i.episode(ep).is_none() { return no(404) } drop(c); ok(play::start(app, u, r, &i, Some(ep))?) }
        ("GET", ["items", id, "file", ino, rest @ ..]) => { let i = item!(id); let Some(f) = i.file(ino) else { return no(404) }; match rest { [] => Ok(send(app, &f, None)), ["download"] => { if !u.can("download") { return no(403) } Ok(send(app, &f, f["metadata"]["filename"].as_str())) } _ => no(404) } }
        ("GET", ["items", id, "ebook", rest @ ..]) => { let i = item!(id); match rest { [] => { let f = match &i.media { Media::Book(b) => parse(&b.ebook, Value::Null), _ => Value::Null }; if f.is_null() { return no(404) } Ok(send(app, &f, None)) } [ino] => { let Some(f) = i.file(ino) else { return no(404) }; if f["fileType"] != "ebook" { return Ok(Out::text(400, "Invalid ebook file id")) } Ok(send(app, &f, None)) } _ => no(404) } }
        ("GET", ["items", id, "download"]) => { let i = item!(id); if !u.can("download") { return no(403) } if !i.is_file { return Ok(Out::text(501, "Downloading a whole folder as a zip isn't in rustshelf yet. Its files can be downloaded one by one.")) } let ext = i.path.rsplit_once('.').map_or("", |x| x.1); Ok(send(app, &json!({"metadata": {"path": i.path, "ext": ext}}), i.path.rsplit('/').next())) }
        ("POST", ["items", id, "scan"]) => { let i = item!(id); if !u.admin() { return no(403) } drop(c); ok(json!({"result": crate::scan::item(app, &i.id)?})) }
        ("GET", ["podcasts", id, "episode", ep]) => { let i = item!(id); match i.episode(ep) { Some(e) => ok(e.json(&i.id)), None => no(404) } }
        ("GET", ["authors", id]) => match ctx.author(id, r.includes("items"), r.includes("series"))? { Some(a) => ok(a), None => no(404) },
        ("GET", ["series", id]) => match ctx.series(id, None, r.includes("progress"))? { Some(mut s) => { if r.includes("rssfeed") { s["rssFeed"] = Value::Null } ok(s) } None => no(404) },

        ("GET", ["me", "progress"]) => ok(json!({"mediaProgress": play::all_progress(&c, &u.id)?.iter().map(|p| p.json()).collect::<Vec<_>>()})),
        ("GET", ["me", "progress", id, "remove-from-continue-listening"]) => { drop(c); if app.db.write().execute("UPDATE mediaProgresses SET hideFromContinueListening=1,updatedAt=CASE WHEN hideFromContinueListening=1 THEN updatedAt ELSE ?3 END WHERE id=?1 AND userId=?2", [id, u.id.as_str(), &date_text(now())])? == 0 { return no(404) } ok(changed(app)?) }
        ("GET", ["me", "progress", id, ep @ ..]) => match play::all_progress(&c, &u.id)?.iter().find(|p| p.item() == *id && ep.first().is_none_or(|e| p.media == *e)) { Some(p) => ok(p.json()), None => no(404) },
        ("PATCH", ["me", "progress", "batch", "update"]) => { drop(c); let Some(a) = r.body.as_array().filter(|a| !a.is_empty()) else { return Ok(Out::text(400, "Missing request payload")) }; let mut any = false; for x in a { any |= play::update(app, u, x["libraryItemId"].as_str().unwrap_or(""), x["episodeId"].as_str().filter(|e| !e.is_empty()), x, None).is_ok() } if any { changed(app)?; } no(200) }
        ("PATCH", ["me", "progress", id, ep @ ..]) => { drop(c); match play::update(app, u, id, ep.first().copied(), &r.body, None) { Ok(_) => { changed(app)?; no(200) } Err((s, e)) => Ok(Out::text(s, e)) } }
        ("DELETE", ["me", "progress", id]) => { drop(c); if app.db.write().execute("DELETE FROM mediaProgresses WHERE id=?1 AND userId=?2", [id, u.id.as_str()])? == 0 { return no(404) } changed(app)?; no(200) }
        ("GET", ["me", "items-in-progress"]) => {
            let limit = r.q("limit").parse::<usize>().ok().filter(|n| *n > 0).unwrap_or(25); let mut ps: Vec<_> = play::all_progress(&c, &u.id)?.into_iter().filter(|p| p.started()).collect(); ps.sort_by_key(|p| -p.updated); let mut v = vec![];
            for p in ps { if v.len() == limit { break } let Ok(i) = find(&c, u, p.item())? else { continue }; let mut j = i.minified(&px); if let Some(e) = p.episode() { let Some(e) = i.episode(e) else { continue }; j["recentEpisode"] = e.json(&i.id) } j["progressLastUpdate"] = json!(p.updated); v.push(j) } ok(json!({"libraryItems": v}))
        }
        ("GET", ["me", "bookmarks"]) => ok(json!({"bookmarks": u.bookmarks})),
        ("GET", ["me", "bookmarks", id]) => { let i = item!(id); ok(json!({"bookmarks": u.bookmarks.iter().filter(|b| b["libraryItemId"] == i.id).collect::<Vec<_>>()})) }
        ("POST" | "PATCH" | "DELETE", ["me", "item", id, "bookmark", rest @ ..]) => {
            let i = item!(id); drop(c); let del = m == "DELETE"; let Some(t) = (if del { rest.first().and_then(|t| t.parse().ok()) } else { js_num(&r.body["time"]) }) else { return Ok(Out::text(400, "Invalid time")) }; let title = r.body["title"].as_str().filter(|t| !t.is_empty()); if !del && title.is_none() { return Ok(Out::text(400, "Invalid title")) }
            let out = { let w = app.db.write(); let Some(mut u) = auth::by_id(&w, &u.id)? else { return no(404) }; let at = u.bookmarks.iter().position(|b| b["libraryItemId"] == i.id && js_num(&b["time"]) == Some(t));
                let out = match (m, at) { ("DELETE", Some(k)) => { u.bookmarks.remove(k); None } (_, Some(k)) => { u.bookmarks[k]["title"] = json!(title); Some(u.bookmarks[k].clone()) } ("POST", None) => { let b = json!({"libraryItemId": i.id, "time": r.body["time"], "title": title, "createdAt": now()}); u.bookmarks.push(b.clone()); Some(b) } _ => return no(404) };
                w.execute("UPDATE users SET bookmarks=?2,updatedAt=?3 WHERE id=?1", params![u.id, json!(u.bookmarks).to_string(), date_text(now())])?; out };
            changed(app)?; match out { Some(b) => ok(b), None => no(200) }
        }
        ("GET", ["me", "series", id, what @ ("remove-from-continue-listening" | "readd-to-continue-listening")]) => {
            if c.query_row("SELECT 1 FROM series WHERE id=?1", [id], |_| Ok(())).optional()?.is_none() { return no(404) } drop(c);
            { let w = app.db.write(); let Some(mut u) = auth::by_id(&w, &u.id)? else { return no(404) }; let mut h = u.hidden_series().as_array().cloned().unwrap_or_default(); h.retain(|x| x != id); if what.starts_with("remove") { h.push(json!(id)) } u.extra["seriesHideFromContinueListening"] = json!(h); w.execute("UPDATE users SET extraData=?2,updatedAt=?3 WHERE id=?1", params![u.id, u.extra.to_string(), date_text(now())])?; } ok(changed(app)?)
        }
        ("GET", ["me", "listening-stats"]) => ok(play::listening_stats(&c, &u.id)?),
        ("GET", ["me", "listening-sessions"]) => ok(play::history(&c, &u.id, None, per(r), int!("page"))?),
        ("GET", ["me", "item", "listening-sessions", id, ep @ ..]) => { let i = item!(id); let media = match ep.first() { Some(e) if i.episode(e).is_some() => e.to_string(), _ if i.is_book() => i.media_id().to_string(), _ => return no(404) }; ok(play::history(&c, &u.id, Some(&media), per(r), int!("page"))?) }
        ("PATCH", ["me", "password"]) => {
            drop(c); if u.kind == "guest" { return no(403) } let (Some(old), Some(new)) = (text_or_null(&r.body["password"]), text_or_null(&r.body["newPassword"])) else { return Ok(Out::text(400, "Missing or invalid password or new password")) };
            let h = r.header("x-refresh-token"); let ck = r.cookie("refresh_token"); let t = ck.as_deref().or((!h.is_empty()).then_some(h));
            let mut res = Err("Invalid password"); if auth::guarded(app, &r.ip, &u.username, true, || { res = auth::change_password(app, u, old, new, t); res.is_ok() || res == Err(auth::SHORT) }).is_none() { return Ok(Out::text(429, "Too many authentication requests")) }
            match res { Err(e) => Ok(Out::text(400, e)), Ok(Some((a, t))) => { let k = cookie(r, &t, auth::REFRESH); Ok(if h.is_empty() { code(200) } else { Out::json(json!({"success": true, "user": {"accessToken": a, "refreshToken": t}})) }.with("set-cookie", k)) } Ok(None) => no(200) }
        }
        ("GET", ["me", "sessions"]) => {
            let (n, pg) = (per(r), int!("page")); let h = r.cookie("refresh_token").unwrap_or_else(|| r.header("x-refresh-token").into()); let sid = auth::verify(&app.secret, r.token()).and_then(|t| t["sid"].as_str().map(String::from)).unwrap_or_default(); let t = date_text(now()); let total: i64 = c.query_row("SELECT count(*) FROM sessions WHERE userId=?1 AND expiresAt>?2", [&u.id, &t], |r| r.get(0))?;
            let v: Vec<Value> = c.prepare("SELECT id,ipAddress,userAgent,createdAt,updatedAt,refreshToken,lastRefreshToken FROM sessions WHERE userId=?1 AND expiresAt>?2 ORDER BY updatedAt DESC LIMIT ?3 OFFSET ?4")?.query_map(params![u.id, t, n, n.saturating_mul(pg)], |r| Ok(json!({"id": r.get::<_, String>(0)?, "ipAddress": r.get::<_, Option<String>>(1)?, "userAgent": r.get::<_, Option<String>>(2)?, "createdAt": ms(r.get(3)?), "updatedAt": ms(r.get(4)?), "current": r.get::<_, String>(0)? == sid || !h.is_empty() && (r.get::<_, String>(5)? == h || r.get::<_, Option<String>>(6)?.as_deref() == Some(&h))})))?.collect::<Result<_, _>>()?; ok(json!({"total": total, "numPages": (total + n - 1) / n, "page": pg, "itemsPerPage": n, "sessions": v}))
        }
        ("DELETE", ["me", "sessions", id]) => { drop(c); if u.kind == "guest" { return no(403) } app.sock.end(id); no(if app.db.write().execute("DELETE FROM sessions WHERE id=?1 AND userId=?2", [id, u.id.as_str()])? == 0 { 404 } else { 200 }) }

        ("POST", ["session", "local"]) => { drop(c); let d = play::device(app, u, r, &r.body["deviceInfo"])?; let x = play::sync_local(app, u, &d, &r.body)?; if x["success"] == true { no(200) } else { Ok(Out::text(x["statusCode"].as_u64().unwrap_or(500) as u16, x["error"].as_str().unwrap_or(""))) } }
        ("POST", ["session", "local-all"]) => { drop(c); let d = play::device(app, u, r, &r.body["deviceInfo"])?; let v: Vec<Value> = r.body["sessions"].as_array().into_iter().flatten().map(|s| play::sync_local(app, u, &d, s)).collect::<Res<_>>()?; ok(json!({"results": v})) }
        (_, ["session", id, rest @ ..]) => {
            let Some(s) = app.sessions.lock().unwrap_or_else(|e| e.into_inner()).get(*id).cloned() else { return no(404) }; let owner = s.lock().unwrap_or_else(|e| e.into_inner()).user().to_string(); if owner != u.id && !u.admin() { return no(403) }
            match (m, rest) { ("GET", []) => { let i = { let id = s.lock().unwrap_or_else(|e| e.into_inner()).j["libraryItemId"].as_str().unwrap_or("").to_string(); model::item(&c, &id)? }; ok(s.lock().unwrap_or_else(|e| e.into_inner()).client(app, i.as_ref())) } ("POST", ["sync"]) => { drop(c); no(if play::sync(app, u, &s, &r.body) { 200 } else { 500 }) } ("POST", ["close"]) => { drop(c); let d = r.body.as_object().filter(|o| !o.is_empty()).map(|_| &r.body); play::close(app, u, &s, d)?; no(200) } _ => no(404) }
        }

        ("GET", ["collections"]) => { let mut v = vec![]; for l in query::libraries(&c)? { if u.library_ok(&l.id) { v.extend(collections(&ctx, "libraryId", &l.id)?) } } ok(json!({"collections": v})) }
        ("GET", ["playlists"]) => { let mut v = vec![]; for l in query::libraries(&c)? { if u.library_ok(&l.id) { v.extend(playlists(&ctx, "libraryId", &l.id)?) } } ok(json!({"playlists": v})) }
        ("POST", ["collections"]) => {
            if !u.can("update") { return no(403) } drop(c); let (l, n) = (r.body["libraryId"].as_str().unwrap_or(""), model::plain(r.body["name"].as_str().unwrap_or(""))); if l.is_empty() || n.is_empty() { return Ok(Out::text(400, "Invalid collection data")) } if !u.library_ok(l) { return no(403) }
            let ids: Vec<&str> = r.body["books"].as_array().into_iter().flatten().filter_map(Value::as_str).collect(); if ids.is_empty() { return Ok(Out::text(400, "Invalid collection data. No books")) } let id = uuid::Uuid::new_v4().to_string(); let t = date_text(now());
            { let mut w = app.db.write(); let x = w.transaction()?; x.execute("INSERT INTO collections(id,name,description,createdAt,updatedAt,libraryId) VALUES(?1,?2,?3,?4,?4,?5)", params![id, n, r.body["description"].as_str(), t, l])?;
              for (k, i) in ids.iter().enumerate() { let Some(b) = media_of(&x, i, l, "book")? else { return Ok(Out::text(400, "Invalid collection data. Invalid books")) }; x.execute("INSERT OR IGNORE INTO collectionBooks(id,\"order\",createdAt,bookId,collectionId) VALUES(?1,?2,?3,?4,?5)", params![uuid::Uuid::new_v4().to_string(), k as i64 + 1, t, b, id])?; } x.commit()? }
            group_out(app, u, false, &id, "collection_added")
        }
        (_, ["collections", id, rest @ ..]) => {
            let lib: Option<String> = c.query_row("SELECT libraryId FROM collections WHERE id=?1", [id], |r| r.get(0)).optional()?.flatten(); let Some(lib) = lib.filter(|l| u.library_ok(l)) else { return Ok(Out::text(404, "Collection not found")) };
            match (m, rest) {
                ("GET", []) => match collections(&ctx, "id", id)?.pop() { Some(j) => ok(j), None => no(404) },
                ("DELETE", []) => { if !u.can("delete") { return no(403) } let j = collections(&ctx, "id", id)?.pop(); drop(c); app.db.write().execute("DELETE FROM collections WHERE id=?1", [id])?; app.sock.library(&lib, "collection_removed", &json!({"id": id, "libraryId": lib, "name": j.map_or(Value::Null, |j| j["name"].clone())})); no(200) }
                ("POST", ["book"]) => { if !u.can("update") { return no(403) } drop(c); { let w = app.db.write(); let Some(b) = media_of(&w, r.body["id"].as_str().unwrap_or(""), &lib, "book")? else { return Ok(Out::text(404, "Book not found")) }; if w.execute("INSERT OR IGNORE INTO collectionBooks(id,\"order\",createdAt,bookId,collectionId) VALUES(?1,(SELECT count(*)+1 FROM collectionBooks WHERE collectionId=?4),?2,?3,?4)", params![uuid::Uuid::new_v4().to_string(), date_text(now()), b, id])? == 0 { return Ok(Out::text(400, "Book already in collection")) } } group_out(app, u, false, id, "collection_updated") }
                ("DELETE", ["book", b]) => { if !u.can("update") { return no(403) } drop(c); { let w = app.db.write(); let Some(b) = media_of(&w, b, &lib, "book")? else { return no(404) }; w.execute("DELETE FROM collectionBooks WHERE collectionId=?1 AND bookId=?2", [id, b.as_str()])?; renumber(&w, "collectionBooks", "collectionId", id)? } group_out(app, u, false, id, "collection_updated") }
                ("PATCH", []) => { if !u.can("update") { return no(403) } drop(c); { let mut w = app.db.write(); let t = w.transaction()?; let b = &r.body; if let Some(n) = b["name"].as_str().map(model::plain).filter(|n| !n.is_empty()) { t.execute("UPDATE collections SET name=?2 WHERE id=?1", [id, n.as_str()])?; } if let Some(d) = b.get("description").filter(|d| d.is_string() || d.is_null()) { t.execute("UPDATE collections SET description=?2 WHERE id=?1", params![id, d.as_str()])?; }
                    for (k, i) in b["books"].as_array().into_iter().flatten().filter_map(Value::as_str).enumerate() { t.execute("UPDATE collectionBooks SET \"order\"=?3 WHERE collectionId=?1 AND bookId=(SELECT mediaId FROM libraryItems WHERE id=?2)", params![id, i, k as i64 + 1])?; } t.execute("UPDATE collections SET updatedAt=?2 WHERE id=?1", [id, date_text(now()).as_str()])?; t.commit()? } group_out(app, u, false, id, "collection_updated") }
                ("POST", ["batch", what @ ("add" | "remove")]) => { if !u.can("update") { return no(403) } drop(c); { let mut w = app.db.write(); let t = w.transaction()?; let mut n = 0; for i in r.body["books"].as_array().into_iter().flatten().filter_map(Value::as_str) { let Some(b) = media_of(&t, i, &lib, "book")? else { continue }; n += 1; if *what == "add" { t.execute("INSERT OR IGNORE INTO collectionBooks(id,\"order\",createdAt,bookId,collectionId) VALUES(?1,(SELECT count(*)+1 FROM collectionBooks WHERE collectionId=?4),?2,?3,?4)", params![uuid::Uuid::new_v4().to_string(), date_text(now()), b, id])?; } else { t.execute("DELETE FROM collectionBooks WHERE collectionId=?1 AND bookId=?2", [id, b.as_str()])?; } } if n == 0 { return Ok(Out::text(400, "Invalid request body. No valid books")) } renumber(&t, "collectionBooks", "collectionId", id)?; t.commit()? } group_out(app, u, false, id, "collection_updated") }
                _ => no(404),
            }
        }
        ("POST", ["playlists", "collection", id]) => {
            let Some(j) = collections(&ctx, "id", id)?.pop().filter(|j| u.library_ok(j["libraryId"].as_str().unwrap_or(""))) else { return Ok(Out::text(404, "Collection not found")) }; let books: Vec<Value> = j["books"].as_array().into_iter().flatten().map(|b| json!({"libraryItemId": b["id"]})).collect(); if books.is_empty() { return Ok(Out::text(400, "Collection has no books")) } drop(c); let (n, t, l) = (uuid::Uuid::new_v4().to_string(), date_text(now()), j["libraryId"].as_str().unwrap_or(""));
            { let mut w = app.db.write(); let x = w.transaction()?; x.execute("INSERT INTO playlists(id,name,description,createdAt,updatedAt,libraryId,userId) VALUES(?1,?2,?3,?4,?4,?5,?6)", params![n, j["name"].as_str(), j["description"].as_str(), t, l, u.id])?; for b in &books { add_to_playlist(&x, &n, l, b)?; } x.commit()? } group_out(app, u, true, &n, "playlist_added")
        }
        ("POST", ["playlists"]) => {
            drop(c); let (l, n) = (r.body["libraryId"].as_str().unwrap_or(""), model::plain(r.body["name"].as_str().unwrap_or(""))); if l.is_empty() || n.is_empty() { return Ok(Out::text(400, "Invalid playlist data")) } if !u.library_ok(l) { return no(403) } let id = uuid::Uuid::new_v4().to_string(); let t = date_text(now());
            { let mut w = app.db.write(); let x = w.transaction()?; x.execute("INSERT INTO playlists(id,name,description,createdAt,updatedAt,libraryId,userId) VALUES(?1,?2,?3,?4,?4,?5,?6)", params![id, n, r.body["description"].as_str(), t, l, u.id])?; for i in r.body["items"].as_array().into_iter().flatten() { if !add_to_playlist(&x, &id, l, i)? { return Ok(Out::text(400, "Invalid playlist data. Invalid items")) } } x.commit()? }
            group_out(app, u, true, &id, "playlist_added")
        }
        (_, ["playlists", id, rest @ ..]) => {
            let own: Option<(Option<String>, String)> = c.query_row("SELECT libraryId,userId FROM playlists WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?; let Some((lib, owner)) = own else { return Ok(Out::text(404, "Playlist not found")) }; if owner != u.id { return no(403) }
            match (m, rest) {
                ("GET", []) => match playlists(&ctx, "id", id)?.pop() { Some(j) => ok(j), None => no(404) },
                ("DELETE", []) => { let j = playlists(&ctx, "id", id)?.pop(); drop(c); app.db.write().execute("DELETE FROM playlists WHERE id=?1", [id])?; app.sock.user(&u.id, "playlist_removed", &j.unwrap_or_default()); no(200) }
                ("POST", ["item"]) => { drop(c); { let w = app.db.write(); let media = r.body["episodeId"].as_str().map(str::to_string).or(media_of(&w, r.body["libraryItemId"].as_str().unwrap_or(""), lib.as_deref().unwrap_or(""), "book")?); if w.query_row("SELECT 1 FROM playlistMediaItems WHERE playlistId=?1 AND mediaItemId=?2", params![id, media], |_| Ok(())).optional()?.is_some() { return Ok(Out::text(400, "Item already in playlist")) } if !add_to_playlist(&w, id, lib.as_deref().unwrap_or(""), &r.body)? { return Ok(Out::text(400, "Invalid item to add for this library type")) } } group_out(app, u, true, id, "playlist_updated") }
                ("DELETE", ["item", i, ep @ ..]) => {
                    drop(c); { let w = app.db.write(); let Some(media) = ep.first().map(|e| e.to_string()).or(media_of(&w, i, lib.as_deref().unwrap_or(""), "book")?) else { return Ok(Out::text(404, "Media item not found in playlist")) }; if w.execute("DELETE FROM playlistMediaItems WHERE playlistId=?1 AND mediaItemId=?2", [id, media.as_str()])? == 0 { return Ok(Out::text(404, "Media item not found in playlist")) } renumber(&w, "playlistMediaItems", "playlistId", id)? }
                    let j = { let c = app.db.read(); playlists(&Ctx { c: &c, user: u, px: &px, ignore_prefix: false }, "id", id)?.pop().unwrap_or_default() }; let empty = app.db.read().query_row("SELECT 1 FROM playlistMediaItems WHERE playlistId=?1", [id], |_| Ok(())).optional()?.is_none(); if empty { app.db.write().execute("DELETE FROM playlists WHERE id=?1", [id])?; } app.sock.user(&u.id, if empty { "playlist_removed" } else { "playlist_updated" }, &j); ok(j)
                }
                ("PATCH", []) => { drop(c); let b = &r.body; if truthy(&b["libraryId"]) || truthy(&b["userId"]) { return Ok(Out::text(400, "Invalid playlist data. Cannot update libraryId or userId")) } { let mut w = app.db.write(); let t = w.transaction()?; if let Some(n) = b["name"].as_str().map(model::plain).filter(|n| !n.is_empty()) { t.execute("UPDATE playlists SET name=?2 WHERE id=?1", [id, n.as_str()])?; } if let Some(d) = b["description"].as_str() { t.execute("UPDATE playlists SET description=?2 WHERE id=?1", [id, d])?; }
                    if let Some(a) = b["items"].as_array().filter(|a| !a.is_empty()) { if t.query_row("SELECT count(*) FROM playlistMediaItems WHERE playlistId=?1", [id], |r| r.get::<_, i64>(0))? != a.len() as i64 { return Ok(Out::text(400, "Invalid playlist items. Length mismatch")) } for (k, i) in a.iter().enumerate() { let media = match i["episodeId"].as_str().filter(|e| !e.is_empty()) { Some(e) => e.to_string(), None => match media_of(&t, i["libraryItemId"].as_str().unwrap_or(""), lib.as_deref().unwrap_or(""), "book")? { Some(m) => m, None => return Ok(Out::text(400, "Invalid playlist items. Items not found")) } }; t.execute("UPDATE playlistMediaItems SET \"order\"=?3 WHERE playlistId=?1 AND mediaItemId=?2", params![id, media, k as i64 + 1])?; } } t.execute("UPDATE playlists SET updatedAt=?2 WHERE id=?1", [id, date_text(now()).as_str()])?; t.commit()? } group_out(app, u, true, id, "playlist_updated") }
                ("POST", ["batch", what @ ("add" | "remove")]) => {
                    drop(c); let Some(a) = r.body["items"].as_array().filter(|a| !a.is_empty()) else { return Ok(Out::text(400, "Invalid request body items")) }; let l = lib.as_deref().unwrap_or(""); { let mut w = app.db.write(); let t = w.transaction()?; for i in a { let media = match i["episodeId"].as_str().filter(|e| !e.is_empty()) { Some(e) => Some(e.to_string()), None => media_of(&t, i["libraryItemId"].as_str().unwrap_or(""), l, "book")? }; let there = t.query_row("SELECT 1 FROM playlistMediaItems WHERE playlistId=?1 AND mediaItemId=?2", params![id, media], |_| Ok(())).optional()?.is_some(); if *what == "remove" { t.execute("DELETE FROM playlistMediaItems WHERE playlistId=?1 AND mediaItemId=?2", params![id, media])?; } else if !there && !add_to_playlist(&t, id, l, i)? { return Ok(Out::text(400, "Invalid item to add for this library type")) } } renumber(&t, "playlistMediaItems", "playlistId", id)?; t.commit()? }
                    let j = { let c = app.db.read(); playlists(&Ctx { c: &c, user: u, px: &px, ignore_prefix: false }, "id", id)?.pop().unwrap_or_default() }; let empty = app.db.read().query_row("SELECT 1 FROM playlistMediaItems WHERE playlistId=?1", [id], |_| Ok(())).optional()?.is_none(); if empty && *what == "remove" { app.db.write().execute("DELETE FROM playlists WHERE id=?1", [id])?; app.sock.user(&u.id, "playlist_removed", &j) } else { app.sock.user(&u.id, "playlist_updated", &j) } ok(j)
                }
                _ => no(404),
            }
        }
        ("GET", ["tags" | "genres"]) => { if !u.admin() { return no(403) } let k = p[0]; let mut v: Vec<String> = c.prepare(&format!("SELECT DISTINCT x.value FROM (SELECT {k} FROM books UNION ALL SELECT {k} FROM podcasts) t JOIN json_each(t.{k}) x WHERE x.type='text'"))?.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?; v.sort_by(|a, b| natural(a, b)); ok(json!({k: v})) }
        ("GET", ["tasks"]) => { let t: Vec<Value> = app.tasks.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|(admin, t)| u.admin() || (!admin && u.library_ok(t["data"]["libraryId"].as_str().unwrap_or("")))).map(|t| t.1.clone()).collect(); let mut j = json!({"tasks": t}); if r.includes("queue") && u.admin() { j["queuedTaskData"] = json!({"embedMetadata": crate::tools::queued(app)}) } ok(j) }
        ("GET", ["users", "online"]) => { if !u.admin() { return no(403) } let v: Vec<Value> = app.sessions.lock().unwrap_or_else(|e| e.into_inner()).values().map(|s| { let s = s.lock().unwrap_or_else(|e| e.into_inner()); let mut j = s.j.clone(); j["audioTracks"] = json!(s.tracks); j }).collect(); ok(json!({"usersOnline": app.sock.online(app), "openSessions": v})) }
        _ => no(501),
    }
}
fn text_or_null(v: &Value) -> Option<&str> { if v.is_null() { Some("") } else { v.as_str() } }
fn per(r: &Req) -> i64 { r.q("itemsPerPage").parse().ok().filter(|n| (1..=1000).contains(n)).unwrap_or(10) }
fn find(c: &Connection, u: &User, id: &str) -> Res<Result<Item, u16>> { Ok(match model::item(c, id)? { None => Err(404), Some(i) if !u.item_ok(&i) => Err(403), Some(i) => Ok(i) }) }
fn media_of(c: &Connection, item: &str, lib: &str, kind: &str) -> Res<Option<String>> { Ok(c.query_row("SELECT mediaId FROM libraryItems WHERE id=?1 AND libraryId=?2 AND mediaType=?3", [item, lib, kind], |r| r.get(0)).optional()?) }
fn renumber(c: &Connection, table: &str, col: &str, id: &str) -> Res<()> { let ids: Vec<String> = c.prepare(&format!("SELECT id FROM {table} WHERE {col}=?1 ORDER BY \"order\""))?.query_map([id], |r| r.get(0))?.collect::<Result<_, _>>()?; for (k, i) in ids.iter().enumerate() { c.execute(&format!("UPDATE {table} SET \"order\"=?2 WHERE id=?1"), params![i, k as i64 + 1])?; } Ok(()) }
fn add_to_playlist(c: &Connection, id: &str, lib: &str, i: &Value) -> Res<bool> {
    let item = i["libraryItemId"].as_str().unwrap_or(""); let ep = i["episodeId"].as_str().filter(|e| !e.is_empty());
    let media = match ep { Some(e) => { let Some(p) = media_of(c, item, lib, "podcast")? else { return Ok(false) }; c.query_row("SELECT id FROM podcastEpisodes WHERE id=?1 AND podcastId=?2", [e, &p], |r| r.get::<_, String>(0)).optional()? } None => media_of(c, item, lib, "book")? }; let Some(media) = media else { return Ok(false) };
    c.execute("INSERT INTO playlistMediaItems(id,mediaItemId,mediaItemType,\"order\",createdAt,playlistId) VALUES(?1,?2,?3,(SELECT count(*)+1 FROM playlistMediaItems WHERE playlistId=?5),?4,?5)", params![uuid::Uuid::new_v4().to_string(), media, if ep.is_some() { "podcastEpisode" } else { "book" }, date_text(now()), id])?; Ok(true)
}
fn group_out(app: &App, u: &User, playlist: bool, id: &str, event: &str) -> R {
    let px = app.px(); let c = app.db.read(); let ctx = Ctx { c: &c, user: u, px: &px, ignore_prefix: false }; let j = if playlist { playlists(&ctx, "id", id)? } else { collections(&ctx, "id", id)? }.pop().unwrap_or_default(); app.sock.user(&u.id, event, &j); ok(j)
}
fn collections(x: &Ctx, col: &str, id: &str) -> Res<Vec<Value>> {
    let v: Vec<Value> = x.c.prepare(&format!("SELECT id,libraryId,name,description,updatedAt,createdAt FROM collections WHERE {col}=?1 ORDER BY rowid"))?.query_map([id], |r| Ok(json!({"id": r.get::<_, String>(0)?, "libraryId": r.get::<_, Option<String>>(1)?, "name": r.get::<_, Option<String>>(2)?, "description": r.get::<_, Option<String>>(3)?, "books": [], "lastUpdate": ms(r.get(4)?), "createdAt": ms(r.get(5)?)})))?.collect::<Result<_, _>>()?; let mut out = vec![];
    for mut j in v { let all = model::books(x.c, "JOIN collectionBooks cb ON cb.bookId=b.id WHERE cb.collectionId=?1 ORDER BY cb.\"order\"", &[Sql::Text(j["id"].as_str().unwrap_or("").into())], true)?; let n = all.len(); let ok: Vec<Value> = all.iter().filter(|i| x.user.item_ok(i)).map(|i| i.expanded(x.px)).collect(); if ok.is_empty() && n > 0 { continue } j["books"] = json!(ok); out.push(j) } Ok(out)
}
fn playlists(x: &Ctx, col: &str, id: &str) -> Res<Vec<Value>> {
    let mut v: Vec<Value> = x.c.prepare(&format!("SELECT id,name,libraryId,userId,description,updatedAt,createdAt FROM playlists WHERE {col}=?1 AND userId=?2 ORDER BY rowid"))?.query_map([id, &x.user.id], |r| Ok(json!({"id": r.get::<_, String>(0)?, "name": r.get::<_, Option<String>>(1)?, "libraryId": r.get::<_, Option<String>>(2)?, "userId": r.get::<_, Option<String>>(3)?, "description": r.get::<_, Option<String>>(4)?, "lastUpdate": ms(r.get(5)?), "createdAt": ms(r.get(6)?)})))?.collect::<Result<_, _>>()?;
    for j in &mut v {
        let rows: Vec<(Option<String>, Option<String>, Option<String>)> = x.c.prepare_cached("SELECT p.mediaItemType,p.mediaItemId,(SELECT li.id FROM libraryItems li WHERE li.mediaId=ifnull((SELECT podcastId FROM podcastEpisodes e WHERE e.id=p.mediaItemId),p.mediaItemId)) FROM playlistMediaItems p WHERE p.playlistId=?1 ORDER BY p.\"order\"")?.query_map([j["id"].as_str()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<Result<_, _>>()?; let mut items = vec![];
        for (kind, media, item) in rows { let Some(mut i) = item.and_then(|i| model::item(x.c, &i).transpose()).transpose()? else { continue }; if !x.user.item_ok(&i) { continue } if kind.as_deref() == Some("podcastEpisode") { let Some(e) = i.episode(media.as_deref().unwrap_or("")).map(|e| e.expanded(&i.id)) else { continue }; if let Media::Podcast(p) = &mut i.media { p.episodes.clear() } items.push(json!({"episodeId": media, "episode": e, "libraryItemId": i.id, "libraryItem": i.minified(x.px)})) } else { items.push(json!({"libraryItemId": i.id, "libraryItem": i.expanded(x.px)})) } }
        j["items"] = json!(items);
    }
    Ok(v)
}
fn cut(v: Vec<Value>, limit: i64, page: i64) -> Vec<Value> { if limit == 0 { v } else { v.into_iter().skip((page * limit) as usize).take(limit as usize).collect() } }

fn library(r: &Req, x: &Ctx, l: &Library, p: &[&str], limit: i64, page: i64) -> R {
    let q = |k: &str| r.query.get(k); let include = r.q("include").split(',').map(|v| v.trim().to_lowercase()).filter(|v| !v.is_empty()).collect::<Vec<_>>().join(",");
    let head = |results: Vec<Value>, total: i64| { let mut j = json!({"results": results, "total": total, "limit": limit, "page": page, "sortDesc": r.q("desc") == "1", "minified": r.q("minified") == "1", "include": include}); if let Some(s) = q("sort") { j["sortBy"] = json!(s) } if let Some(f) = q("filter") { j["filterBy"] = json!(f) } j };
    let (group, value) = query::split_filter(r.q("filter")); let f = Page { group: &group, value: &value, sort: r.q("sort"), desc: r.q("desc") == "1", collapse: r.q("collapseseries") == "1", limit, offset: page * limit, home: false };
    match p {
        [] => { if !r.includes("filterdata") { return ok(l.json.clone()) } let d = x.filter_data(l)?; let n: i64 = x.c.query_row("SELECT count(*) FROM playlists WHERE userId=?1 AND libraryId=?2", [&x.user.id, &l.id], |r| r.get(0))?; ok(json!({"issues": d["numIssues"], "filterdata": d, "numUserPlaylists": n, "library": l.json})) }
        ["items"] => { let (v, n) = x.items(l, &f, r.includes("numepisodesincomplete"))?; let mut j = head(v, n); j["mediaType"] = l.json["mediaType"].clone(); j["collapseseries"] = json!(f.collapse); j["offset"] = json!(f.offset); ok(j) }
        ["series"] => { let (v, n) = x.series_page(l, &f)?; ok(head(v, n)) }
        ["series", id] => match x.series(id, Some(&l.id), r.includes("progress"))? { Some(mut s) => { if r.includes("rssfeed") { s["rssFeed"] = Value::Null } ok(s) } None => no(404) },
        ["collections"] => { let v = collections(x, "libraryId", &l.id)?; let n = v.len() as i64; ok(head(cut(v, limit, page), n)) }
        ["playlists"] => { let v = playlists(x, "libraryId", &l.id)?; let n = v.len(); ok(json!({"results": cut(v, limit, page), "total": n, "limit": limit, "page": page})) }
        ["personalized"] => ok(x.shelves(l, if limit == 0 { 10 } else { limit })?), ["filterdata"] => ok(x.filter_data(l)?), ["stats"] => ok(x.stats(l, true)?), ["narrators"] => ok(json!({"narrators": x.narrators(l)?})),
        ["search"] => { if r.q("q").is_empty() { return Ok(Out::text(400, "Invalid request. Query param \"q\" must be a string")) } ok(x.search(l, r.q("q").trim(), if limit == 0 { 12 } else { limit })?) }
        ["authors"] => { let paged = limit > 0 && q("page").is_some(); let (lim, off) = if paged { (limit, f.offset) } else { (0, 0) }; let (v, n) = x.authors(l, f.sort, f.desc, lim, off, false)?; if paged { let mut j = head(v, n); if q("include").is_none() { j.as_object_mut().unwrap().shift_remove("include"); } ok(j) } else { ok(json!({"authors": v})) } }
        ["recent-episodes"] => { if l.book { return no(404) } ok(json!({"episodes": x.recent_episodes(l, limit, page * limit)?, "limit": limit, "page": page})) }
        ["episode-downloads"] => ok(json!({"queue": []})),
        _ => no(501),
    }
}
