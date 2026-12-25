//! Users, permissions, passwords and the signed tokens apps use.
use crate::{App, db::*, model::Item};
use base64::{Engine, engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD as B64}};
use hmac::{Hmac, Mac};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::Sha256;
use std::{collections::HashMap, sync::{Mutex, atomic::{AtomicUsize, Ordering::SeqCst}}};

pub const ACCESS: i64 = 3600;
pub const REFRESH: i64 = 30 * 24 * 3600;
const GRACE: i64 = 600;

#[derive(Clone)]
pub struct User { pub id: String, pub username: String, pub email: Option<String>, pub pash: Option<String>, pub kind: String, pub active: bool, pub locked: bool, pub last_seen: Option<i64>, pub perms: Value, pub bookmarks: Vec<Value>, pub extra: Value, pub created: i64 }

const COLS: &str = "id,username,email,pash,type,isActive,isLocked,lastSeen,permissions,bookmarks,extraData,createdAt";
fn row(r: &rusqlite::Row) -> rusqlite::Result<User> {
    Ok(User { id: r.get(0)?, username: r.get::<_, Option<String>>(1)?.unwrap_or_default(), email: r.get(2)?, pash: r.get(3)?, kind: r.get::<_, Option<String>>(4)?.unwrap_or_default(), active: r.get::<_, Option<bool>>(5)?.unwrap_or(false), locked: r.get::<_, Option<bool>>(6)?.unwrap_or(false), last_seen: ms(r.get(7)?), perms: parse(&r.get(8)?, json!({})), bookmarks: match parse(&r.get(9)?, json!([])) { Value::Array(a) => a, _ => vec![] }, extra: parse(&r.get(10)?, json!({})), created: ms(r.get(11)?).unwrap_or(0) })
}
pub fn by_id(c: &Connection, id: &str) -> rusqlite::Result<Option<User>> { c.prepare_cached(&format!("SELECT {COLS} FROM users WHERE id=?1 OR json_extract(extraData,'$.oldUserId')=?1 ORDER BY id=?1 DESC LIMIT 1"))?.query_row([id], row).optional() }
pub fn by_name(c: &Connection, n: &str) -> rusqlite::Result<Option<User>> {
    // Compared here rather than in SQL so that names like "Émile" match in any case.
    let want = n.to_lowercase();
    let mut q = c.prepare_cached(&format!("SELECT {COLS} FROM users"))?;
    for u in q.query_map([], row)? { let u = u?; if u.username.to_lowercase() == want { return Ok(Some(u)) } }
    Ok(None)
}

impl User {
    pub fn admin(&self) -> bool { self.kind == "root" || self.kind == "admin" }
    pub fn can(&self, p: &str) -> bool { self.active && self.perms[p] == true }
    fn list(&self, k: &str) -> Vec<&str> { self.perms[k].as_array().into_iter().flatten().filter_map(Value::as_str).collect() }
    pub fn tags(&self) -> Vec<&str> { self.list("itemTagsSelected") }
    pub fn library_ok(&self, id: &str) -> bool { self.perms["accessAllLibraries"] == true || self.list("librariesAccessible").contains(&id) }
    pub fn tags_ok(&self, tags: &[String]) -> bool {
        if self.perms["accessAllTags"] == true { return true }
        let sel = self.tags(); let hit = tags.iter().any(|t| sel.contains(&t.as_str()));
        if self.perms["selectedTagsNotAccessible"] == true { !hit } else { hit }
    }
    pub fn item_ok(&self, i: &Item) -> bool { self.library_ok(&i.library_id) && (!i.explicit() || self.can("accessExplicitContent")) && self.tags_ok(&i.tags()) }
    pub fn hidden_series(&self) -> Value { let h = &self.extra["seriesHideFromContinueListening"]; if h.is_array() { h.clone() } else { json!([]) } }
    pub fn json(&self, c: &Connection) -> rusqlite::Result<Value> {
        let mut perms = self.perms.clone(); let mut take = |k: &str| perms.as_object_mut().and_then(|o| o.shift_remove(k)).filter(Value::is_array).unwrap_or(json!([]));
        let (libs, tags) = (take("librariesAccessible"), take("itemTagsSelected"));
        Ok(json!({"id": self.id, "username": self.username, "email": self.email, "type": self.kind, "mediaProgress": crate::play::all_progress(c, &self.id)?.iter().map(|p| p.json()).collect::<Vec<_>>(), "seriesHideFromContinueListening": self.hidden_series(), "bookmarks": self.bookmarks, "isActive": self.active, "isLocked": self.locked, "lastSeen": self.last_seen, "createdAt": self.created, "permissions": perms, "librariesAccessible": libs, "itemTagsSelected": tags, "hasOpenIDLink": truthy(&self.extra["authOpenIDSub"])}))
    }
    pub fn public(&self, session: Value) -> Value { json!({"id": self.id, "username": self.username, "type": self.kind, "session": session, "lastSeen": self.last_seen, "createdAt": self.created}) }
}

fn mac(secret: &str, data: &str) -> Hmac<Sha256> { let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("any key length works"); m.update(data.as_bytes()); m }
pub fn sign(secret: &str, mut body: Value, life: i64) -> String {
    let t = now() / 1000; body["iat"] = json!(t); body["exp"] = json!(t + life);
    let data = format!("{}.{}", B64.encode(r#"{"alg":"HS256","typ":"JWT"}"#), B64.encode(body.to_string()));
    let sig = B64.encode(mac(secret, &data).finalize().into_bytes()); format!("{data}.{sig}")
}
/// Checks the signature only. The caller decides what an expired token means.
pub fn verify(secret: &str, token: &str) -> Option<Value> {
    let (data, sig) = token.rsplit_once('.')?; let (head, body) = data.split_once('.')?;
    if serde_json::from_slice::<Value>(&B64.decode(head).ok()?).ok()?["alg"] != "HS256" { return None }
    mac(secret, data).verify_slice(&B64.decode(sig).ok()?).ok()?;
    serde_json::from_slice(&B64.decode(body).ok()?).ok()
}
/// Counts failed sign-ins per address and per account, so guessing stays slow however many computers join in.
#[derive(Default)] pub struct Guard { tries: Mutex<HashMap<String, Vec<i64>>>, busy: AtomicUsize }
const WINDOW: i64 = 600_000;
/// Home networks hand out whole blocks of IPv6 addresses, so those count as one.
pub fn network(ip: &str) -> String { match ip.parse::<std::net::IpAddr>() { Ok(std::net::IpAddr::V6(a)) => { let s = a.segments(); format!("{:x}:{:x}:{:x}:{:x}", s[0], s[1], s[2], s[3]) } _ => ip.to_string() } }
impl Guard {
    /// Takes one try from each key before the password is checked, so parallel guesses can't slip through.
    fn take(&self, keys: &[(String, usize)]) -> bool {
        let mut t = self.tries.lock().unwrap_or_else(|e| e.into_inner()); let old = now() - WINDOW; if t.len() > 20_000 { t.retain(|_, v| v.last().is_some_and(|x| *x > old)); if t.len() > 20_000 { t.retain(|k, _| !k.starts_with("ip ")) } }
        for (k, max) in keys { if let Some(v) = t.get_mut(k) { v.retain(|x| *x > old); if v.len() >= *max { return false } } } for (k, _) in keys { t.entry(k.clone()).or_default().push(now()) } true
    }
    fn give_back(&self, keys: &[(String, usize)]) { let mut t = self.tries.lock().unwrap_or_else(|e| e.into_inner()); for (k, _) in keys { if let Some(v) = t.get_mut(k) { v.pop(); if v.is_empty() { t.remove(k); } } } }
}
/// Runs a password check within the limits. `None` means there were too many tries.
pub fn guarded(app: &App, ip: &str, name: &str, familiar: bool, check: impl FnOnce() -> bool) -> Option<bool> {
    // Behind some Docker setups everyone shares one local address, so that gets more room. An address this account has signed in from before isn't held up by strangers' guesses.
    let far = ip.parse().is_ok_and(crate::net::public); let mut keys = vec![(format!("ip {}", network(ip)), if far { 10 } else { 40 })]; if !familiar { keys.push((format!("name {}", name.to_lowercase().chars().take(100).collect::<String>()), 30)) }
    if !app.guard.take(&keys) { let who = name.chars().take(60).collect::<String>(); crate::own::log_once(app, keys[0].0.clone(), "blocked", &who, ip, &format!("Too many wrong passwords for {who}. Further tries are refused for ten minutes")); return None } struct Leave<'a>(&'a AtomicUsize); impl Drop for Leave<'_> { fn drop(&mut self) { self.0.fetch_sub(1, SeqCst); } }
    let n = app.guard.busy.fetch_add(1, SeqCst); let _l = Leave(&app.guard.busy); if n >= 8 { app.guard.give_back(&keys); return None } let ok = check(); if ok { app.guard.give_back(&keys) } Some(ok)
}
pub fn familiar(c: &Connection, user: &str, ip: &str) -> bool { c.query_row("SELECT 1 FROM sessions WHERE userId=?1 AND ipAddress=?2 LIMIT 1", [user, ip], |_| Ok(())).is_ok() }
/// New passwords need some length, because anyone can reach the sign-in page.
pub const SHORT: &str = "Use a password with at least 8 characters";
pub fn long_enough(p: &str) -> bool { p.chars().count() >= 8 }
/// Stops access handed out before now, for when a password changes or an account is turned off.
pub fn cut_off(app: &App, user: &str) { app.cutoff.write().unwrap_or_else(|e| e.into_inner()).insert(user.into(), now() / 1000); app.sock.kick(user) }
fn expired(t: &Value) -> bool { t["exp"].as_i64().is_some_and(|e| e < now() / 1000) }

/// Finds the user behind an access token or an API key.
pub fn authenticate(app: &App, token: &str) -> Result<User, &'static str> {
    let t = verify(&app.secret, token).ok_or("Invalid token")?; let c = app.db.read();
    let id = if t["type"] == "api" {
        let key = t["keyId"].as_str().unwrap_or("");
        let (user, active): (Option<String>, bool) = c.query_row("SELECT userId,isActive FROM apiKeys WHERE id=?1", [key], |r| Ok((r.get(0)?, r.get(1)?))).map_err(|_| "Invalid API key")?;
        if !active { return Err("Invalid API key") }
        if expired(&t) { drop(c); let _ = app.db.write().execute("UPDATE apiKeys SET isActive=0,updatedAt=?2 WHERE id=?1", params![key, date_text(now())]); return Err("API key expired") }
        user.ok_or("Invalid API key")?
    } else {
        if t["type"] != "access" || !t["exp"].is_i64() { return Err("Invalid token") }
        if expired(&t) { return Err("Token expired") }
        let id = t["userId"].as_str().ok_or("Invalid token")?.to_string(); if app.cutoff.read().unwrap_or_else(|e| e.into_inner()).get(&id).is_some_and(|c| t["iat"].as_i64().is_none_or(|i| i < *c)) { return Err("Token expired") } if let Some(s) = t["sid"].as_str() && c.prepare_cached("SELECT 1 FROM sessions WHERE id=?1 AND userId=?2").and_then(|mut q| q.exists([s, &id])).map(|x| !x).unwrap_or(true) { return Err("Token expired") } id
    };
    match by_id(&c, &id) { Ok(Some(u)) if u.active => Ok(u), Ok(Some(_)) => Err("Invalid user"), _ => Err("Invalid token") }
}

pub fn api_token(secret: &str, key: &str, name: &str, life: Option<i64>) -> String {
    let body = json!({"keyId": key, "name": name, "type": "api"}); if let Some(l) = life { return sign(secret, body, l) }
    let mut body = body; body["iat"] = json!(now() / 1000); let data = format!("{}.{}", B64.encode(r#"{"alg":"HS256","typ":"JWT"}"#), B64.encode(body.to_string())); let sig = B64.encode(mac(secret, &data).finalize().into_bytes()); format!("{data}.{sig}")
}
/// Access belongs to one sign-in, so ending that sign-in ends the access at once.
fn token(app: &App, u: &User, kind: &str, life: i64, sid: &str) -> String { let mut b = json!({"userId": u.id, "username": u.username, "jti": uuid::Uuid::new_v4().to_string(), "type": kind}); if kind == "access" { b["sid"] = json!(sid) } sign(&app.secret, b, life) }
pub fn start_session(app: &App, u: &User, ip: &str, ua: &str) -> Res<(String, String)> {
    let id = uuid::Uuid::new_v4().to_string(); let (a, r, t) = (token(app, u, "access", ACCESS, &id), token(app, u, "refresh", REFRESH, &id), now());
    app.db.write().execute("INSERT INTO sessions(id,ipAddress,userAgent,refreshToken,expiresAt,createdAt,updatedAt,userId) VALUES(?1,?2,?3,?4,?5,?6,?6,?7)", params![id, ip, ua, r, date_text(t + REFRESH * 1000), date_text(t), u.id])?; crate::own::signed_in(app, u, ip, ua);
    Ok((a, r))
}
fn rotate(app: &App, c: &Connection, id: &str, u: &User, old: &str, grace: bool) -> Res<(String, String)> {
    let (new, t) = (token(app, u, "refresh", REFRESH, id), now());
    c.execute("UPDATE sessions SET refreshToken=?2,expiresAt=?3,lastRefreshToken=?4,lastRefreshTokenExpiresAt=?5,updatedAt=?6 WHERE id=?1", params![id, new, date_text(t + REFRESH * 1000), grace.then_some(old), grace.then(|| date_text(t + GRACE * 1000)), date_text(t)])?;
    Ok((token(app, u, "access", ACCESS, id), new))
}
pub fn refresh(app: &App, tok: &str) -> Result<(User, String, String), &'static str> {
    let bad = "Invalid refresh token"; let t = verify(&app.secret, tok).ok_or(bad)?;
    if t["type"] != "refresh" { return Err("Invalid token type") }
    let c = app.db.write();
    let (id, cur, exp, last): (String, String, Option<i64>, Option<i64>) = c.query_row("SELECT id,refreshToken,expiresAt,lastRefreshTokenExpiresAt FROM sessions WHERE refreshToken=?1 OR lastRefreshToken=?1", [tok], |r| Ok((r.get(0)?, r.get(1)?, ms(r.get(2)?), ms(r.get(3)?)))).map_err(|_| bad)?;
    if expired(&t) || (cur == tok && exp.is_none_or(|e| e < now())) { let _ = c.execute("DELETE FROM sessions WHERE id=?1", [&id]); return Err("Refresh token expired") }
    let u = by_id(&c, t["userId"].as_str().unwrap_or("")).ok().flatten().filter(|u| u.active).ok_or("User not found or inactive")?;
    if cur != tok {
        // The app never received the last answer, so give it the same new token again.
        if last.is_none_or(|e| e < now()) {
            // A token that was swapped long ago is back, so somebody may have copied it. Nobody keeps this sign-in.
            let _ = c.execute("DELETE FROM sessions WHERE id=?1", [&id]); drop(c); crate::own::log(app, "token", &u.username, "", &format!("An old sign-in of {} was used again, so it was ended. If you don't know why, change the password.", u.username), true); return Err(bad)
        }
        let a = token(app, &u, "access", ACCESS, &id); return Ok((u, a, cur));
    }
    let (a, r) = rotate(app, &c, &id, &u, tok, true).map_err(|_| bad)?; Ok((u, a, r))
}
pub fn check_password(u: &User, pw: &str) -> bool {
    match u.pash.as_deref() { None | Some("") => false, Some(h) => bcrypt::verify(pw, h).unwrap_or(false) }
}
/// Old passwords stored with a weaker setting are stored again with today's once the right one is typed.
pub fn strengthen(app: &App, u: &User, pw: &str) { let cost = u.pash.as_deref().and_then(|h| h.split('$').nth(2)?.parse::<u32>().ok()).unwrap_or(10); if cost < 10 && let Ok(h) = bcrypt::hash(pw, 10) { let _ = app.db.write().execute("UPDATE users SET pash=?2 WHERE id=?1 AND pash=?3", params![u.id, h, u.pash]); } }
pub fn change_password(app: &App, u: &User, old: &str, new: &str, refresh_token: Option<&str>) -> Result<Option<(String, String)>, &'static str> {
    if !long_enough(new) { return Err(SHORT) }
    if !check_password(u, old) { return Err("Invalid password") }
    let h = bcrypt::hash(new, 10).map_err(|_| "Hash failed")?; cut_off(app, &u.id);
    let c = app.db.write(); let e = |_| "Unknown error";
    c.execute("UPDATE users SET pash=?2,updatedAt=?3 WHERE id=?1", params![u.id, h, date_text(now())]).map_err(e)?;
    // Everyone else signed in to this account has to sign in again.
    let mine: Option<String> = refresh_token.and_then(|t| c.query_row("SELECT id FROM sessions WHERE userId=?1 AND (refreshToken=?2 OR lastRefreshToken=?2)", [&u.id, t], |r| r.get(0)).ok());
    c.execute("DELETE FROM sessions WHERE userId=?1 AND id IS NOT ?2", params![u.id, mine]).map_err(|_| "Unknown error")?;
    match mine { Some(id) => rotate(app, &c, &id, u, "", false).map(Some).map_err(|_| "Unknown error"), None => Ok(None) }
}
pub fn set_password(c: &Connection, name: &str, pw: &str) -> Res<()> {
    let u = by_name(c, name)?.ok_or_else(|| format!("There is no user called \"{name}\"."))?;
    c.execute("UPDATE users SET pash=?2,updatedAt=?3 WHERE id=?1", params![u.id, bcrypt::hash(pw, 10)?, date_text(now())])?;
    c.execute("DELETE FROM sessions WHERE userId=?1", [u.id])?; Ok(())
}
pub fn new_secret() -> String { STANDARD.encode((0..16).flat_map(|_| *uuid::Uuid::new_v4().as_bytes()).collect::<Vec<u8>>()) }

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn tokens() {
        let t = sign("k", json!({"userId": "a"}), 60); assert_eq!(verify("k", &t).unwrap()["userId"], "a"); assert!(verify("x", &t).is_none());
        let none = format!("{}.{}.", B64.encode(r#"{"alg":"none"}"#), B64.encode("{}")); assert!(verify("k", &none).is_none());
    }
}
