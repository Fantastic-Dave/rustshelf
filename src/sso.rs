//! Signing in with Google, Authelia, Authentik, Keycloak or any other OpenID Connect service.
use crate::{App, admin, api::{Out, Req, cookie, login_payload}, auth::{self, User}, change::write, db::*, net};
use base64::{Engine, engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD as B64}};
use rusqlite::types::Value as Sql;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, sync::{Arc, Mutex}, time::Duration};

struct Wait { mobile: Option<String>, back: String, verifier: Option<String>, nonce: String, bind: String, callback: String, made: i64, ip: String }
#[derive(Default)] pub struct Waiting(Mutex<HashMap<String, Wait>>);
const LIFE: i64 = 600_000;

fn random() -> String { B64.encode((0..2).flat_map(|_| *uuid::Uuid::new_v4().as_bytes()).collect::<Vec<u8>>()) }
fn set(app: &App, k: &str) -> String { app.settings.read().unwrap_or_else(|e| e.into_inner())[k].as_str().unwrap_or("").to_string() }
pub fn on(app: &App) -> bool { app.settings.read().unwrap_or_else(|e| e.into_inner())["authActiveAuthMethods"].as_array().is_some_and(|a| a.contains(&json!("openid"))) && ["authOpenIDIssuerURL", "authOpenIDAuthorizationURL", "authOpenIDTokenURL", "authOpenIDUserInfoURL", "authOpenIDClientID", "authOpenIDClientSecret"].iter().all(|k| !set(app, k).is_empty()) }
pub fn local(app: &App) -> bool { let s = app.settings.read().unwrap_or_else(|e| e.into_inner()); s["authActiveAuthMethods"].as_array().is_none_or(|a| a.is_empty() || a.contains(&json!("local"))) }
fn origin(r: &Req) -> String { format!("{}://{}", if r.secure() { "https" } else { "http" }, r.header("host")) }
fn go(to: String) -> Out { Out::text(302, "Found").with("location", to).with("cache-control", "no-store") }
fn jar(r: &Req, name: &str, v: &str, age: i64) -> String { format!("{name}={v}; Max-Age={age}; Path=/; HttpOnly; SameSite=Lax{}", if r.secure() { "; Secure" } else { "" }) }
fn link(base: &str, q: &[(&str, &str)]) -> String { format!("{base}{}{}", if base.contains('?') { "&" } else { "?" }, net::query(q)) }
/// Only pages on this server may receive the sign-in, or a link could hand it to somebody else.
fn safe(r: &Req, u: &str) -> bool { let p = u.strip_prefix(origin(r).as_str()).unwrap_or(u); p.starts_with('/') && !p.starts_with("//") && !p.contains('\\') && !p.chars().any(char::is_control) && !crate::unescape(p).starts_with("//") }

fn begin(app: &App, r: &Req) -> Out {
    let q = |k: &str| r.q(k); let bad = |s: &str| Out::text(400, s); if !on(app) { return bad("OpenID Connect settings are not valid") } let mobile = q("response_type") == "code" || !q("redirect_uri").is_empty() || !q("code_challenge").is_empty(); if !matches!(q("response_type"), "" | "code") { return bad("Invalid response_type, only code supported") }
    let allowed = { let s = app.settings.read().unwrap_or_else(|e| e.into_inner()); s["authOpenIDMobileRedirectURIs"].as_array().is_some_and(|a| a.contains(&json!(q("redirect_uri"))) || (a.len() == 1 && a[0] == "*")) }; if mobile && (q("redirect_uri").is_empty() || !allowed) { return bad("Invalid redirect_uri") } if !mobile && !q("state").is_empty() { return bad("Invalid state, not allowed on web flow") }
    let (verifier, challenge) = if mobile { if q("code_challenge").is_empty() { return bad("code_challenge required for mobile flow (PKCE)") } if !matches!(q("code_challenge_method"), "" | "S256") { return bad("Only S256 code_challenge_method method supported") } (None, q("code_challenge").to_string()) } else { let v = random(); let c = B64.encode(Sha256::digest(v.as_bytes())); (Some(v), c) };
    let callback = q("callback").to_string(); if callback.len() > 2000 || q("redirect_uri").len() > 2000 { return bad("That address is too long") } if !mobile && !safe(r, &callback) { return bad(if callback.is_empty() { "No callback parameter" } else { "Invalid callback URL - must be same-origin" }) } let state = if q("state").is_empty() { random() } else { q("state").chars().take(512).collect() }; let (nonce, bind) = (random(), random());
    let back = format!("{}{}/auth/openid/{}", origin(r), set(app, "authOpenIDSubfolderForRedirectURLs").trim_end_matches('/'), if mobile { "mobile-redirect" } else { "callback" });
    let mut scope = "openid profile email".to_string(); for k in ["authOpenIDGroupClaim", "authOpenIDAdvancedPermsClaim"] { let c = set(app, k); if !c.is_empty() { scope = format!("{scope} {c}") } }
    let to = link(&set(app, "authOpenIDAuthorizationURL"), &[("client_id", &set(app, "authOpenIDClientID")), ("scope", &scope), ("response_type", "code"), ("redirect_uri", &back), ("state", &state), ("nonce", &nonce), ("code_challenge", &challenge), ("code_challenge_method", "S256")]);
    { let mut w = app.sso.0.lock().unwrap_or_else(|e| e.into_inner()); w.retain(|_, x| now() - x.made < LIFE); let ip = auth::network(&r.ip); if w.values().filter(|x| x.ip == ip).count() >= 30 || w.contains_key(&state) { return Out::text(429, "Too many authentication requests") } if w.len() >= 5000 && let Some(k) = w.iter().min_by_key(|x| x.1.made).map(|x| x.0.clone()) { w.remove(&k); } w.insert(state, Wait { mobile: mobile.then(|| q("redirect_uri").into()), back, verifier, nonce, bind: bind.clone(), callback, made: now(), ip }); }
    go(to).with("set-cookie", jar(r, "sso_bind", &bind, LIFE / 1000)).with("set-cookie", jar(r, "auth_method", if mobile { "openid-mobile" } else { "openid" }, 315_360_000))
}
fn claims(t: &str) -> Option<Value> { serde_json::from_slice(&B64.decode(t.split('.').nth(1)?).ok()?).ok() }
/// Trades the code for the person's details. The answer comes straight from the service over its own connection, which is what vouches for it.
fn trade(app: &App, code: &str, w: &Wait, verifier: &str) -> Res<(Value, String)> {
    let (id, secret) = (set(app, "authOpenIDClientID"), set(app, "authOpenIDClientSecret")); let form = net::query(&[("grant_type", "authorization_code"), ("code", code), ("redirect_uri", &w.back), ("code_verifier", verifier)]); let ask = |body: String, basic: bool| -> Res<(u16, Value)> {
        let mut q = net::TRUSTED.post(set(app, "authOpenIDTokenURL")).config().timeout_global(Some(Duration::from_secs(15))).build().header("content-type", "application/x-www-form-urlencoded").header("accept", "application/json"); if basic { q = q.header("authorization", format!("Basic {}", STANDARD.encode(format!("{}:{}", crate::escape(&id), crate::escape(&secret))))) } let mut x = q.send(body)?; let s = x.status().as_u16(); Ok((s, serde_json::from_slice(&x.body_mut().read_to_vec()?).unwrap_or_default())) };
    let (mut s, mut t) = ask(form.clone(), true)?; if s == 401 || t["error"] == "invalid_client" { (s, t) = ask(format!("{form}&{}", net::query(&[("client_id", &id), ("client_secret", &secret)])), false)?; }
    let Some(access) = t["access_token"].as_str().filter(|_| s < 300) else { return Err(format!("the sign-in service refused the code ({s} {})", t["error"].as_str().unwrap_or("")).into()) }; let raw = t["id_token"].as_str().unwrap_or("").to_string(); let c = claims(&raw).ok_or("the sign-in service sent no identity")?; let n = now() / 1000; let trim = |s: &str| s.trim_end_matches('/').to_string();
    if trim(c["iss"].as_str().unwrap_or("")) != trim(&set(app, "authOpenIDIssuerURL")) { return Err("the identity comes from another service than the one in the settings".into()) } if !(c["aud"] == id || c["aud"].as_array().is_some_and(|a| a.contains(&json!(id)))) { return Err("the identity is meant for another app".into()) } if c["exp"].as_f64().is_none_or(|e| (e as i64) < n - 60) { return Err("the identity has expired".into()) } if c["nonce"].as_str().is_some_and(|x| x != w.nonce) { return Err("the identity belongs to another sign-in".into()) }
    let info = net::json(&set(app, "authOpenIDUserInfoURL"), 15, &[("authorization", &format!("Bearer {access}"))]).ok_or("the sign-in service didn't send the person's details")?; if !c["sub"].is_string() || info["sub"] != c["sub"] { return Err("the details belong to somebody else".into()) } Ok((info, raw))
}
fn external(p: &Value, x: &Value) -> Res<Value> {
    let mut p = p.clone(); for (k, v) in x.as_object().ok_or("the permissions aren't an object")? { let to = match k.as_str() { "canDownload" => "download", "canUpload" => "upload", "canDelete" => "delete", "canUpdate" => "update", "canAccessExplicitContent" => "accessExplicitContent", "canAccessAllLibraries" => "accessAllLibraries", "canAccessAllTags" => "accessAllTags", "canCreateEReader" => "createEreader", "tagsAreDenylist" => "selectedTagsNotAccessible", "allowedLibraries" | "allowedTags" => continue, _ => return Err(format!("unexpected permission {k}").into()) }; p[to] = json!(truthy(v)) }
    for (all, k, from) in [("accessAllLibraries", "librariesAccessible", "allowedLibraries"), ("accessAllTags", "itemTagsSelected", "allowedTags")] { if p[all] == true { p[k] = json!([]) } else if let Some(a) = x[from].as_array().filter(|a| !a.is_empty()) { if !a.iter().all(Value::is_string) { return Err(format!("{from} must be a list of names").into()) } p[k] = json!(a) } } Ok(p)
}
/// Finds the account that belongs to these details, linking or creating one if the settings allow it.
fn person(app: &App, i: &Value) -> Res<User> {
    let sub = i["sub"].as_str().ok_or("no subject")?; let s = |k: &str| i[k].as_str().filter(|s| !s.is_empty()); let group = set(app, "authOpenIDGroupClaim"); if !group.is_empty() && !truthy(&i[&group]) { return Err(format!("the claim {group} is missing").into()) }
    let by = |q: &str, v: &str| -> Res<Option<User>> { let id: Option<String> = app.db.read().query_row(q, [v], |r| r.get(0)).ok(); Ok(match id { Some(i) => auth::by_id(&app.db.read(), &i)?, None => None }) }; let mut u = by("SELECT id FROM users WHERE json_extract(extraData,'$.authOpenIDSub')=?1", sub)?; let mut new = false;
    if u.is_none() {
        u = match set(app, "authOpenIDMatchExistingBy").as_str() { "email" => { let e = s("email").ok_or("no email address was sent")?; if i["email_verified"] == false { return Err("the email address isn't verified".into()) } by("SELECT id FROM users WHERE fold(email)=fold(?1)", e)? } "username" => { let n = s("preferred_username").or(s("username")).ok_or("no username was sent")?; auth::by_name(&app.db.read(), n)? } _ => None };
        if let Some(x) = &mut u { if truthy(&x.extra["authOpenIDSub"]) { return Err("that account is linked to someone else".into()) } if x.admin() && set(app, "authOpenIDMatchExistingBy") == "email" && i["email_verified"] != true { return Err("an administrator can only be matched by an email address the service has verified".into()) } if x.active { x.extra["authOpenIDSub"] = json!(sub); write(&app.db.write(), "users", &x.id, &vec![("extraData", Sql::Text(x.extra.to_string()))])? } }
    }
    let mut u = match u { Some(u) => u, None => { if app.settings.read().unwrap_or_else(|e| e.into_inner())["authOpenIDAutoRegister"] != true { return Err("nobody here is linked to this sign-in, and new accounts aren't made automatically".into()) } let base = s("preferred_username").or(s("name")).unwrap_or(sub).to_string(); let mut name = base.clone(); let mut k = 2; while auth::by_name(&app.db.read(), &name)?.is_some() { name = format!("{base} {k}"); k += 1 } new = true; admin::new_user(app, &name, s("email").filter(|_| i["email_verified"] == true), None, "user", true, &admin::perms("user"), json!({"authOpenIDSub": sub}))? } };
    if !u.active { return Err("the account is turned off".into()) } let r = (|| -> Res<()> {
        let mut cols = vec![]; if !group.is_empty() { let g: Vec<String> = match &i[&group] { Value::Array(a) => a.iter().filter_map(|x| x.as_str().map(str::to_lowercase)).collect(), Value::String(s) => vec![s.to_lowercase()], _ => vec![] }; let k = ["admin", "user", "guest"].into_iter().find(|k| g.iter().any(|x| x == k)).ok_or("none of the groups is admin, user or guest")?; if u.kind == "root" { if k != "admin" { return Err("the main account can't become a lesser one".into()) } } else if u.kind != k { u.kind = k.into(); cols.push(("type", Sql::Text(k.into()))) } }
        let c = set(app, "authOpenIDAdvancedPermsClaim"); if !c.is_empty() && !u.admin() { let x = match &i[&c] { Value::String(s) => serde_json::from_str(s)?, v => v.clone() }; if x.is_null() { return Err(format!("the claim {c} is missing").into()) } let p = external(&u.perms, &x)?; if p != u.perms { cols.push(("permissions", Sql::Text(p.to_string()))); u.perms = p } } write(&app.db.write(), "users", &u.id, &cols)?; Ok(()) })();
    if let Err(e) = r { if new { app.db.write().execute("DELETE FROM users WHERE id=?1", [&u.id])?; } return Err(e) } Ok(u)
}
fn finish(app: &Arc<App>, r: &Req) -> Res<Out> {
    let w = app.sso.0.lock().unwrap_or_else(|e| e.into_inner()).remove(r.q("state")).filter(|w| now() - w.made < LIFE); let phone = !r.q("code_verifier").is_empty() || w.as_ref().is_some_and(|w| w.mobile.is_some()); let fail = |s: u16, m: &str| if phone { Out::text(s, m) } else { go(format!("/login?error={}&autoLaunch=0", crate::escape(m))) }; let Some(w) = w else { return Ok(fail(400, "No sign-in session")) };
    // A browser must be the one that started this. Apps prove it with their own secret instead.
    if w.mobile.is_none() && r.cookie("sso_bind").as_deref() != Some(&w.bind) { return Ok(fail(400, "No sign-in session")) } let v = w.verifier.clone().unwrap_or_else(|| r.q("code_verifier").to_string()); if r.q("code").is_empty() || v.is_empty() { return Ok(fail(401, "Unauthorized")) }
    let (info, raw) = match trade(app, r.q("code"), &w, &v) { Ok(x) => x, Err(e) => { crate::failed!("Single sign-on failed: {e}"); return Ok(fail(500, "Error in callback")) } }; let u = match person(app, &info) { Ok(u) => u, Err(e) => { crate::warned!("Single sign-on refused: {e}"); return Ok(fail(401, "Unauthorized")) } };
    let (a, t) = auth::start_session(app, &u, &r.ip, r.header("user-agent"))?; let keep = |o: Out| if raw.len() < 3500 { o.with("set-cookie", jar(r, "openid_id_token", &raw, 315_360_000)) } else { o };
    if w.mobile.is_some() { let mut j = login_payload(app, &app.db.read(), &u)?; j["user"]["accessToken"] = json!(a); j["user"]["refreshToken"] = json!(t); return Ok(keep(Out::json(j).with("cache-control", "no-store"))) }
    Ok(keep(go(link(&w.callback, &[("accessToken", &a)])).with("set-cookie", cookie(r, &t, auth::REFRESH)).with("set-cookie", jar(r, "sso_bind", "", 0))))
}
/// Where to send someone after signing out here, so they're signed out there too.
pub fn goodbye(app: &App, r: &Req) -> Value { let m = r.cookie("auth_method").unwrap_or_default(); let u = set(app, "authOpenIDLogoutURL"); if !m.starts_with("openid") || u.is_empty() || !on(app) { return Value::Null } let id = r.cookie("openid_id_token").unwrap_or_default(); let back = format!("{}/login", origin(r)); let client = set(app, "authOpenIDClientID"); let mut q = vec![("client_id", client.as_str())]; if !id.is_empty() { q.push(("id_token_hint", &id)) } if m == "openid" { q.push(("post_logout_redirect_uri", &back)) } json!(link(&u, &q)) }
pub fn route(app: &Arc<App>, r: &Req, p: &[&str]) -> Res<Option<Out>> {
    Ok(Some(match p {
        [] => begin(app, r), ["callback"] => finish(app, r)?,
        ["mobile-redirect"] => { let w = app.sso.0.lock().unwrap_or_else(|e| e.into_inner()); let Some(to) = w.get(r.q("state")).and_then(|w| w.mobile.clone()) else { return Ok(Some(Out::text(400, "State parameter mismatch"))) }; let mut q = vec![("code", r.q("code")), ("state", r.q("state"))]; if !r.q("error").is_empty() { q = vec![("error", r.q("error")), ("state", r.q("state"))] } go(link(&to, &q)) }
        ["config"] => {
            let Ok(u) = auth::authenticate(app, r.token()) else { return Ok(Some(crate::api::code(401))) }; if !u.admin() || crate::own::closed(app, r, "GET", &["auth-settings"]) { return Ok(Some(crate::api::code(403))) } let i = r.q("issuer").trim_end_matches('/').trim_end_matches("/.well-known/openid-configuration"); if !(i.starts_with("https://") || i.starts_with("http://")) { return Ok(Some(Out::text(400, "Invalid request. Query param 'issuer' is invalid"))) }
            match net::json(&format!("{i}/.well-known/openid-configuration"), 10, &[]).filter(|c| c["issuer"].is_string()) { Some(c) => { let mut j = json!({}); for k in ["issuer", "authorization_endpoint", "token_endpoint", "userinfo_endpoint", "end_session_endpoint", "jwks_uri", "id_token_signing_alg_values_supported"] { if !c[k].is_null() { j[k] = c[k].clone() } } Out::json(j) } None => Out::text(400, "Failed to get openid configuration") }
        }
        _ => return Ok(None),
    }))
}
#[cfg(test)] mod tests { use super::*; #[test] fn permissions() { let p = admin::perms("user"); let q = external(&p, &json!({"canUpload": true, "canAccessAllLibraries": false, "allowedLibraries": ["a"]})).unwrap(); assert!(q["upload"] == true && q["librariesAccessible"][0] == "a" && q["download"] == true); assert!(external(&p, &json!({"root": true})).is_err()) } }
