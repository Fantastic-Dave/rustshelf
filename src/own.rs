//! What rustshelf adds of its own: management only from home, one-time links, the security log and its alerts.
//! Kept in extra.db, so restoring a backup never wipes the log.
use crate::{App, api::{self, Out, Req, code, no}, auth::{self, User}, db::*, lock, net};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{collections::HashMap, path::Path, sync::{Arc, Mutex, RwLock}};

struct Link { user: String, path: Vec<String>, query: HashMap<String, String>, made: i64, ip: Option<String> }
pub struct Own { pub db: Mutex<Connection>, set: RwLock<Value>, links: Mutex<HashMap<String, Link>>, told: Mutex<HashMap<String, i64>> }
pub fn token() -> String { use base64::Engine; base64::engine::general_purpose::URL_SAFE_NO_PAD.encode((0..2).flat_map(|_| *uuid::Uuid::new_v4().as_bytes()).collect::<Vec<u8>>()) }
impl Own {
    pub fn open(dir: &Path) -> Res<Own> {
        let c = open(&dir.join("extra.db"), false)?; c.execute_batch("CREATE TABLE IF NOT EXISTS kept(key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID; CREATE TABLE IF NOT EXISTS log(id INTEGER PRIMARY KEY, at INTEGER NOT NULL, kind TEXT NOT NULL, user TEXT, ip TEXT, text TEXT NOT NULL, loud INTEGER NOT NULL); CREATE TABLE IF NOT EXISTS known(user TEXT NOT NULL, device TEXT NOT NULL, place TEXT NOT NULL, PRIMARY KEY(user,device,place)) WITHOUT ROWID; CREATE TABLE IF NOT EXISTS share(slug TEXT PRIMARY KEY, item TEXT NOT NULL, user TEXT NOT NULL, made INTEGER NOT NULL, ends INTEGER NOT NULL, opened INTEGER NOT NULL, last INTEGER) WITHOUT ROWID;")?;
        let mut s = json!({"adminHome": true, "alertUrl": "", "copyTo": "", "address": "", "backupSalt": "", "backupKey": ""}); let old: Option<String> = c.query_row("SELECT value FROM kept WHERE key='settings'", [], |r| r.get(0)).optional()?; for (k, v) in parse(&old, json!({})).as_object().into_iter().flatten() { s[k.as_str()] = v.clone() }
        Ok(Own { db: Mutex::new(c), set: RwLock::new(s), links: Default::default(), told: Default::default() })
    }
    pub fn get(&self, k: &str) -> String { self.set.read().unwrap_or_else(|e| e.into_inner())[k].as_str().unwrap_or("").to_string() }
    pub fn home_only(&self) -> bool { self.set.read().unwrap_or_else(|e| e.into_inner())["adminHome"] == true }
    fn save(&self, new: &[(&str, Value)]) -> Res<()> { let t = { let mut s = self.set.write().unwrap_or_else(|e| e.into_inner()); for (k, v) in new { s[*k] = v.clone() } s.to_string() }; self.lock().execute("INSERT OR REPLACE INTO kept VALUES('settings',?1)", [t])?; Ok(()) }
    pub fn lock(&self) -> std::sync::MutexGuard<'_, Connection> { self.db.lock().unwrap_or_else(|e| e.into_inner()) }
}

// ---- Management only from home ----
pub fn far(ip: &str) -> bool { ip.parse().is_ok_and(net::public) }
pub const CLOSED: &str = "Management is only open from home or Tailscale";
/// Whether this request is management, and comes from outside while that is closed.
pub fn closed(app: &App, r: &Req, m: &str, p: &[&str]) -> bool {
    let change = m != "GET"; let managing = match p {
        ["filesystem", "pathexists"] | ["libraries", _, "scan"] | ["libraries", _, "narrators", ..] => false, ["api-keys" | "backups" | "auth-settings" | "filesystem" | "custom-metadata-providers", ..] => true,
        ["users" | "libraries" | "settings" | "sorting-prefixes" | "cache" | "watcher" | "tools", ..] => change, ["items", "batch", "delete"] | ["podcasts", "episodes", "batch", "delete"] => true, ["items", _] | ["items", _, "file", _] | ["podcasts", _, "episode", _] => m == "DELETE", ["rs", "security" | "settings" | "backups" | "test-alert" | "backup-password", ..] => true, ["logger-data"] | ["rs", "logs", ..] => true, ["rs", "shares"] => m == "POST", _ => false };
    managing && app.own.home_only() && far(&r.ip)
}

// ---- One-time links ----
/// Makes a link to one file that works once, so a sign-in never ends up in an address.
fn make_link(app: &App, r: &Req, u: &User) -> Res<Out> {
    let full = r.body["path"].as_str().unwrap_or(""); let (path, q) = full.split_once('?').unwrap_or((full, "")); let p: Vec<String> = path.split('/').filter(|s| !s.is_empty()).map(crate::unescape).collect(); let v: Vec<&str> = p.iter().map(String::as_str).collect();
    if !matches!(v.as_slice(), ["api", "items", _, "download"] | ["api", "items", _, "file", _, "download"] | ["api", "items", _, "ebook"] | ["api", "items", _, "ebook", _] | ["api", "libraries", _, "download"] | ["api", "backups", _, "download"] | ["api", "rs", "logs", "download"]) { return no(400) } if closed(app, r, "GET", &v[1..]) { return Ok(Out::text(403, CLOSED)) }
    let t = token(); let mut l = app.own.links.lock().unwrap_or_else(|e| e.into_inner()); l.retain(|_, x| now() - x.made < 6 * 3_600_000); if l.values().filter(|x| x.user == u.id).count() >= 200 { return Ok(Out::text(429, "Too many downloads at once")) } l.insert(t.clone(), Link { user: u.id.clone(), path: p[1..].to_vec(), query: crate::query_of(q), made: now(), ip: None }); Ok(Out::json(json!({"url": format!("/public/get/{t}")})))
}
/// Answers such a link. It has to be opened within two minutes. After that only the same address may ask for the rest of the file, so a broken download can carry on.
pub fn follow(app: &Arc<App>, r: &Req, t: &str) -> Res<Out> {
    let (user, path, query) = { let mut l = app.own.links.lock().unwrap_or_else(|e| e.into_inner()); let Some(x) = l.get_mut(t) else { return no(404) }; let age = now() - x.made; let ok = match &x.ip { None => age < 120_000, Some(ip) => *ip == r.ip && age < 6 * 3_600_000 && r.header("range").starts_with("bytes=") }; if !ok { return Ok(Out::text(410, "This link has been used already. Start the download again.")) } x.ip = Some(r.ip.clone()); (x.user.clone(), x.path.clone(), x.query.clone()) };
    let Some(u) = auth::by_id(&app.db.read(), &user)?.filter(|u| u.active) else { return no(404) }; let q = Req { method: "GET".into(), path: std::iter::once("api".to_string()).chain(path.iter().cloned()).collect(), query, headers: r.headers.clone(), body: json!({}), ip: r.ip.clone(), files: vec![] }; let v: Vec<&str> = path.iter().map(String::as_str).collect(); if closed(app, &q, "GET", &v) { return no(403) }
    let o = api::api(app, &q, &u, "GET", &v)?; if o.status < 300 { note(app, &q, &u, "GET", &v, describe(app, &q, "GET", &v)) } Ok(o.with("cache-control", "no-store"))
}

// ---- Security log ----
/// Writes something down, and sends it to the address for alerts when it is `loud`.
pub fn log(app: &App, kind: &str, user: &str, ip: &str, text: &str, loud: bool) {
    crate::logs::put(if loud { crate::logs::WARN } else { crate::logs::INFO }, "security", format!("Security: {}{}", text.escape_debug(), if ip.is_empty() { String::new() } else { format!(" ({ip})") }));
    { let c = app.own.lock(); let _ = c.execute("INSERT INTO log(at,kind,user,ip,text,loud) VALUES(?1,?2,?3,?4,?5,?6)", params![now(), kind, user, ip, text, loud]); // A flood of wrong passwords only pushes out other wrong passwords.
      let _ = c.execute("DELETE FROM log WHERE kind=?1 AND id<=(SELECT id FROM log WHERE kind=?1 ORDER BY id DESC LIMIT 1 OFFSET ?2)", params![kind, if kind == "wrong" { 300 } else { 1000 }]); }
    if loud { app.sock.admins("rs_alert", &json!({"text": text})); let to = app.own.get("alertUrl"); if !to.is_empty() { let t = if ip.is_empty() { text.to_string() } else { format!("{text} ({ip})") }; std::thread::spawn(move || if let Err(e) = push(&to, &t) { crate::failed!("The alert couldn't be sent: {e}") }); } }
}
/// The same, but at most once every ten minutes for each key.
pub fn log_once(app: &App, key: String, kind: &str, user: &str, ip: &str, text: &str) { { let mut t = app.own.told.lock().unwrap_or_else(|e| e.into_inner()); if t.len() > 5000 { t.retain(|_, x| now() - *x < 600_000); if t.len() > 5000 { return } } if t.get(&key).is_some_and(|x| now() - x < 600_000) { return } t.insert(key, now()); } log(app, kind, user, ip, text, true) }
fn push(to: &str, text: &str) -> Res<()> {
    let discord = to.contains("discord.com/api/webhooks") || to.contains("discordapp.com/api/webhooks"); let slack = to.contains("hooks.slack.com"); let q = net::TRUSTED.post(to).config().timeout_global(Some(std::time::Duration::from_secs(15))).build();
    let x = if discord || slack { q.header("content-type", "application/json").send(json!({if discord { "content" } else { "text" }: format!("rustshelf: {text}"), "allowed_mentions": {"parse": []}}).to_string())? } else { q.header("content-type", "text/plain; charset=utf-8").header("title", "rustshelf").header("tags", "books").send(text)? }; if x.status().is_success() { Ok(()) } else { Err(format!("the other side answered {}", x.status().as_u16()).into()) }
}
/// A device in words that stay the same after an update, such as "Chrome on Windows".
pub fn device(ua: &str) -> String {
    let os = [("Android", "Android"), ("iPhone", "iPhone"), ("iPad", "iPad"), ("CrOS", "ChromeOS"), ("Windows", "Windows"), ("Mac OS X", "Mac"), ("Linux", "Linux")].iter().find(|x| ua.contains(x.0)).map(|x| x.1); let b = [("Edg/", "Edge"), ("OPR/", "Opera"), ("Firefox/", "Firefox"), ("Chrome/", "Chrome"), ("Safari/", "Safari")].iter().find(|x| ua.contains(x.0)).map(|x| x.1);
    match (b, os) { (Some(b), Some(o)) => format!("{b} on {o}"), _ => { let n: String = ua.split(['/', ' ', '(']).next().unwrap_or("").chars().filter(|c| !c.is_control()).take(40).collect(); let n = if n.is_empty() { "An app".to_string() } else { n }; match os { Some(o) => format!("{n} on {o}"), None => n } } }
}
/// Notes every sign-in, and speaks up when the device or the place is new for this person.
pub fn signed_in(app: &App, u: &User, ip: &str, ua: &str) {
    let d = device(ua); let place = if far(ip) { match ip.parse::<std::net::IpAddr>() { Ok(std::net::IpAddr::V4(a)) => { let o = a.octets(); format!("{}.{}.{}", o[0], o[1], o[2]) } _ => auth::network(ip) } } else { "home".into() };
    let (new, first) = { let c = app.own.lock(); let first = c.query_row("SELECT 1 FROM known WHERE user=?1 LIMIT 1", [&u.id], |_| Ok(())).is_err(); (c.execute("INSERT OR IGNORE INTO known VALUES(?1,?2,?3)", [&u.id, &d, &place]).unwrap_or(0) > 0, first) };
    let loud = new && (!first || place != "home"); log(app, "signin", &u.username, ip, &if loud { format!("{} signed in from a new device or place: {d}", u.username) } else { format!("{} signed in: {d}", u.username) }, loud)
}
/// Says what a change was, for the log. The second part is whether it deserves an alert. Called before the change, while names can still be looked up.
pub fn describe(app: &App, r: &Req, m: &str, p: &[&str]) -> Option<(String, bool)> {
    let b = &r.body; let s = |k: &str| b[k].as_str().unwrap_or("").chars().take(80).collect::<String>(); let person = |i: &str| auth::by_id(&app.db.read(), i).ok().flatten().map_or("someone".to_string(), |u| u.username); let named = |q: &str, i: &str| app.db.read().query_row(q, [i], |r| r.get::<_, Option<String>>(0)).ok().flatten().unwrap_or("something".into());
    Some(match (m, p) {
        ("POST", ["users"]) => (format!("added the person {} ({})", s("username"), if b["type"].is_string() { s("type") } else { "user".into() }), true), ("DELETE", ["users", i]) => (format!("removed the person {}", person(i)), true),
        ("PATCH", ["users", i, ..]) => { let mut w: Vec<&str> = vec![]; for (k, t) in [("password", "password"), ("type", "role"), ("isActive", "access"), ("permissions", "permissions"), ("username", "name"), ("email", "email")] { if b.get(k).is_some() { w.push(t) } } (format!("changed {}'s {}", person(i), if w.is_empty() { "account".into() } else { w.join(", ") }), b.get("password").is_some() || b.get("type").is_some()) }
        ("POST", ["api-keys"]) => (format!("made the API key {}", s("name")), true), ("DELETE", ["api-keys", _]) => ("removed an API key".into(), false), ("PATCH", ["api-keys", _]) => ("changed an API key".into(), true), ("PATCH", ["auth-settings"]) => ("changed how people sign in".into(), true), ("PATCH", ["settings"]) => ("changed the server settings".into(), false),
        ("POST", ["libraries"]) => (format!("added the library {}", s("name")), false), ("PATCH", ["libraries", i]) => (format!("changed the library {}", named("SELECT name FROM libraries WHERE id=?1", i)), false), ("DELETE", ["libraries", i]) => (format!("removed the library {}", named("SELECT name FROM libraries WHERE id=?1", i)), true),
        ("GET", ["backups", _, "apply"]) | ("POST", ["rs", "backups", _, "restore"]) => ("restored a backup".into(), true), ("GET", ["backups", _, "download"]) => ("downloaded a backup".into(), true), ("DELETE", ["backups", _]) => ("deleted a backup".into(), true), ("POST", ["backups", "upload"]) => ("brought in a backup file".into(), false), ("PATCH", ["backups", "path"]) => ("moved the backups folder".into(), true),
        ("DELETE", ["items", i]) => (format!("removed {}{}", named("SELECT title FROM libraryItems WHERE id=?1", i), if r.q("hard") == "1" { " and its files" } else { "" }), false), ("POST", ["items", "batch", "delete"]) => (format!("removed {} items", b["libraryItemIds"].as_array().map_or(0, Vec::len)), false), ("PATCH", ["me", "password"]) => ("changed their password".into(), true),
        ("PATCH", ["rs", "settings"]) => ("changed the security settings".into(), true), ("POST", ["rs", "backup-password"]) => (if b["password"].is_string() { "set a backup password" } else { "turned off protected backups" }.into(), true), ("POST", ["rs", "shares"]) => (format!("shared {} with a link for {} days", named("SELECT title FROM libraryItems WHERE id=?1", b["item"].as_str().unwrap_or("")), b["days"].as_i64().unwrap_or(7)), true), ("DELETE", ["rs", "shares", _]) => ("ended a share link".into(), false), _ => return None })
}
pub fn note(app: &App, r: &Req, u: &User, m: &str, _p: &[&str], what: Option<(String, bool)>) { let _ = m; if let Some((t, loud)) = what { log(app, "change", &u.username, &r.ip, &format!("{} {t}", u.username), loud) } }

fn view(app: &App) -> Value { let s = app.own.set.read().unwrap_or_else(|e| e.into_inner()); json!({"adminHome": s["adminHome"], "alertUrl": s["alertUrl"], "copyTo": s["copyTo"], "address": s["address"], "protected": s["backupKey"] != ""}) }
pub fn route(app: &Arc<App>, r: &Req, u: &User, m: &str, p: &[&str]) -> Res<Option<Out>> {
    let ["rs", p @ ..] = p else { return Ok(None) }; let b = &r.body; let bad = |s: &str| Ok(Some(Out::text(400, s))); macro_rules! admin { () => { if !u.admin() { return no(403).map(Some) } } }
    Ok(Some(match (m, p) {
        ("GET", ["about"]) => { let away = far(&r.ip); let shut = away && app.own.home_only(); let n = if u.admin() && !shut { let c = app.own.lock(); let seen: i64 = c.query_row("SELECT value FROM kept WHERE key=?1", [format!("seen {}", u.id)], |r| r.get::<_, String>(0)).optional()?.and_then(|s| s.parse().ok()).unwrap_or(0); c.query_row("SELECT count(*) FROM log WHERE loud=1 AND id>?1", [seen], |r| r.get::<_, i64>(0))? } else { 0 }; Out::json(json!({"version": env!("CARGO_PKG_VERSION"), "ip": r.ip, "away": away, "closed": shut, "alerts": n})) }
        ("POST", ["link"]) => make_link(app, r, u)?,
        ("GET", ["security"]) => { admin!(); let c = app.own.lock(); let v: Vec<Value> = c.prepare("SELECT id,at,kind,ip,text,loud FROM log ORDER BY id DESC LIMIT 300")?.query_map([], |r| Ok(json!({"id": r.get::<_, i64>(0)?, "at": r.get::<_, i64>(1)?, "kind": r.get::<_, String>(2)?, "ip": r.get::<_, Option<String>>(3)?, "text": r.get::<_, String>(4)?, "loud": r.get::<_, bool>(5)?})))?.collect::<Result<_, _>>()?; drop(c); Out::json(json!({"log": v, "settings": view(app)})) }
        ("POST", ["security", "seen"]) => { admin!(); let c = app.own.lock(); c.execute("INSERT OR REPLACE INTO kept SELECT ?1,CAST(ifnull(max(id),0) AS TEXT) FROM log", [format!("seen {}", u.id)])?; code(200) }
        ("PATCH", ["settings"]) => {
            admin!(); let mut new = vec![]; if let Some(v) = b.get("adminHome") { let Some(v) = v.as_bool() else { return no(400).map(Some) }; new.push(("adminHome", json!(v))) }
            for k in ["alertUrl", "address"] { if let Some(v) = b[k].as_str().map(str::trim) { if !(v.is_empty() || v.starts_with("https://") || v.starts_with("http://")) || v.len() > 1000 { return bad("Start the address with https:// or http://") } new.push((k, json!(v.trim_end_matches('/')))) } }
            if let Some(v) = b["copyTo"].as_str().map(str::trim) { if !v.is_empty() { let d = app.path(v); if !d.is_absolute() || !d.is_dir() { return bad("That folder isn't there. With Docker, add it as a volume first.") } let t = d.join(".rustshelf-test"); if std::fs::write(&t, b"x").is_err() { return bad("rustshelf can't write to that folder") } let _ = std::fs::remove_file(t); if d.canonicalize().ok() == crate::admin::backup_dir(app).canonicalize().ok() { return bad("That's the folder the backups are in already") } } new.push(("copyTo", json!(v))) }
            app.own.save(&new)?; Out::json(view(app))
        }
        ("POST", ["test-alert"]) => { admin!(); let to = app.own.get("alertUrl"); if to.is_empty() { return bad("Save an address first") } match push(&to, "This is a test. Alerts are working.") { Ok(()) => code(200), Err(e) => return bad(&format!("The alert couldn't be sent: {e}")) } }
        ("POST", ["backup-password"]) => { admin!(); match &b["password"] { Value::Null => app.own.save(&[("backupKey", json!("")), ("backupSalt", json!(""))])?, Value::String(pw) if auth::long_enough(pw) => { let s = lock::new_salt(); let k = lock::key(pw, &s)?; app.own.save(&[("backupKey", json!(k)), ("backupSalt", json!(s))])? } _ => return bad(auth::SHORT) } Out::json(view(app)) }
        ("POST", ["backups", i, "restore"]) => { admin!(); return crate::admin::restore_by_id(app, i, b["password"].as_str()).map(Some) }
        _ => return Ok(None),
    }))
}
#[cfg(test)] mod tests { use super::*; #[test] fn devices() { assert_eq!(device("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0 Safari/537.36"), "Chrome on Windows"); assert_eq!(device("okhttp/4.12"), "okhttp"); assert_eq!(device(""), "An app"); assert!(far("8.8.8.8") && !far("100.64.0.3") && !far("192.168.1.4") && !far("fd7a:115c:a1e0::1")) } }
