//! Live updates: a small Socket.IO server over WebSocket.
use crate::{App, auth::{self, User}, db::*, play};
use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::{Arc, Mutex}, time::Duration};
use tokio::sync::mpsc;

struct Client { tx: mpsc::Sender<String>, user: Option<User>, sid: String, log: Option<u8> }
#[derive(Default)] pub struct Sock(Mutex<HashMap<String, Client>>);
fn packet(event: &str, data: &Value) -> String { format!("42{}", json!([event, data])) }
impl Sock {
    // A client that has stopped reading is skipped rather than allowed to fill memory.
    fn send(&self, event: &str, data: &Value, to: impl Fn(&User) -> bool) { let mut p = None; for c in self.0.lock().unwrap_or_else(|e| e.into_inner()).values() { if c.user.as_ref().is_some_and(&to) { let _ = c.tx.try_send(p.get_or_insert_with(|| packet(event, data)).clone()); } } }
    pub fn user(&self, id: &str, event: &str, data: &Value) { self.send(event, data, |u| u.id == id) }
    pub fn admins(&self, event: &str, data: &Value) { self.send(event, data, User::admin) }
    pub fn library(&self, id: &str, event: &str, data: &Value) { self.send(event, data, |u| u.library_ok(id)) }
    pub fn item(&self, event: &str, i: &crate::model::Item, data: &Value) { self.send(event, data, |u| u.item_ok(i)) }
    /// Each person gets only the items they may see, so the message is built per person.
    pub fn items(&self, event: &str, v: &[crate::model::Item], px: &crate::model::Prefixes) {
        if v.is_empty() || self.0.lock().unwrap_or_else(|e| e.into_inner()).is_empty() { return } let full: Vec<Value> = v.iter().map(|i| i.expanded(px)).collect();
        for c in self.0.lock().unwrap_or_else(|e| e.into_inner()).values() { if let Some(u) = &c.user { let mine: Vec<&Value> = v.iter().zip(&full).filter(|(i, _)| u.item_ok(i)).map(|x| x.1).collect(); if !mine.is_empty() { let _ = c.tx.try_send(packet(event, &json!(mine))); } } }
    }
    /// Uses new permissions right away for people who are already connected.
    pub fn refresh(&self, u: &User) { for c in self.0.lock().unwrap_or_else(|e| e.into_inner()).values_mut() { if c.user.as_ref().is_some_and(|x| x.id == u.id) { c.user = u.active.then(|| u.clone()) } } }
    /// Stops live updates for one sign-in that was ended.
    pub fn end(&self, sid: &str) { for c in self.0.lock().unwrap_or_else(|e| e.into_inner()).values_mut() { if c.sid == sid { c.user = None } } }
    pub fn kick(&self, id: &str) { for c in self.0.lock().unwrap_or_else(|e| e.into_inner()).values_mut() { if c.user.as_ref().is_some_and(|x| x.id == id) { c.user = None } } }
    /// Sends a log line to administrators who are looking at the log.
    pub fn log(&self, level: u8, line: &Value) { for c in self.0.lock().unwrap_or_else(|e| e.into_inner()).values() { if c.log.is_some_and(|l| level >= l) && c.user.as_ref().is_some_and(User::admin) { let _ = c.tx.try_send(packet("log", line)); } } }
    pub fn all(&self, event: &str, data: &Value) { self.send(event, data, |_| true) }
    pub fn has(&self, id: &str) -> bool { self.0.lock().unwrap_or_else(|e| e.into_inner()).values().any(|c| c.user.as_ref().is_some_and(|u| u.id == id)) }
    pub fn online(&self, app: &App) -> Vec<Value> {
        let mut n: HashMap<String, (User, i64)> = HashMap::new(); for c in self.0.lock().unwrap_or_else(|e| e.into_inner()).values() { if let Some(u) = &c.user { n.entry(u.id.clone()).or_insert((u.clone(), 0)).1 += 1 } }
        n.into_values().map(|(u, k)| { let mut j = u.public(play::public(app, &u.id)); j["connections"] = json!(k); j }).collect()
    }
}
fn sign_in(app: &App, id: &str, token: &str) -> Result<Value, &'static str> {
    let mut u = auth::authenticate(app, token)?; u.last_seen = Some(now()); let _ = app.db.write().execute("UPDATE users SET lastSeen=?2 WHERE id=?1", [&u.id, &date_text(now())]);
    if let Some(c) = app.sock.0.lock().unwrap_or_else(|e| e.into_inner()).get_mut(id) { c.user = Some(u.clone()); c.sid = auth::verify(&app.secret, token).and_then(|t| t["sid"].as_str().map(String::from)).unwrap_or_default() }
    app.sock.admins("user_online", &u.public(play::public(app, &u.id))); let mut j = json!({"userId": u.id, "username": u.username}); if u.admin() { j["usersOnline"] = json!(app.sock.online(app)) } Ok(j)
}
pub async fn serve(app: Arc<App>, ws: WebSocket, away: bool) {
    let id = uuid::Uuid::new_v4().simple().to_string(); let (tx, mut rx) = mpsc::channel(256); let (mut out, mut inp) = ws.split();
    if out.send(Message::text(format!("0{}", json!({"sid": id, "upgrades": [], "pingInterval": 25000, "pingTimeout": 20000, "maxPayload": 1000000})))).await.is_err() { return }
    let born = tokio::time::Instant::now(); let (mut ping, mut heard) = (tokio::time::interval(Duration::from_secs(25)), tokio::time::Instant::now()); ping.tick().await; let mut known = false;
    loop {
        tokio::select! {
            m = rx.recv() => { let Some(m) = m else { break }; if out.send(Message::text(m)).await.is_err() { break } }
            _ = tokio::time::sleep_until(born + Duration::from_secs(30)), if !known => { known = app.sock.0.lock().unwrap_or_else(|e| e.into_inner()).get(&id).is_some_and(|c| c.user.is_some()); if !known { break } }
            _ = ping.tick() => { if heard.elapsed() > Duration::from_secs(50) || out.send(Message::text("2")).await.is_err() { break } }
            m = inp.next() => {
                let Some(Ok(m)) = m else { break }; heard = tokio::time::Instant::now(); let Message::Text(t) = m else { if matches!(m, Message::Close(_)) { break } else { continue } }; let t = t.as_str();
                let reply = if t.starts_with("40") { app.sock.0.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), Client { tx: tx.clone(), user: None, sid: String::new(), log: None }); Some(format!("40{}", json!({"sid": id}))) }
                    else if t.starts_with("41") || t.starts_with('1') { break }
                    else if t == "2" { Some("3".into()) }
                    else if let Some(Value::Array(a)) = t.strip_prefix("42").and_then(|j| serde_json::from_str(j).ok()) {
                        match a.first().and_then(Value::as_str) {
                            Some("auth") => { let (app, id, tok) = (app.clone(), id.clone(), a.get(1).and_then(Value::as_str).unwrap_or("").to_string()); Some(match tokio::task::spawn_blocking(move || sign_in(&app, &id, &tok)).await { Ok(Ok(j)) => packet("init", &j), Ok(Err(e)) => packet("auth_failed", &json!({"message": e})), Err(_) => break }) }
                            Some("cancel_scan") => { if app.sock.0.lock().unwrap_or_else(|e| e.into_inner()).get(&id).and_then(|c| c.user.as_ref()).is_some_and(User::admin) && let Some(l) = a.get(1).and_then(Value::as_str) { app.cancel.lock().unwrap_or_else(|e| e.into_inner()).insert(l.into()); } None } Some(e @ ("set_log_listener" | "remove_log_listener")) => { let on = e.starts_with("set") && !(away && app.own.home_only()); if let Some(c) = app.sock.0.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&id) { c.log = on.then(|| a.get(1).and_then(Value::as_u64).unwrap_or(2).min(5) as u8) } None } Some("ping") => Some("42[\"pong\"]".into()), _ => None,
                        }
                    } else { None };
                if let Some(r) = reply && out.send(Message::text(r)).await.is_err() { break }
            }
        }
    }
    let gone = app.sock.0.lock().unwrap_or_else(|e| e.into_inner()).remove(&id); if let Some(u) = gone.and_then(|c| c.user) { app.sock.admins("user_offline", &u.public(play::public(&app, &u.id))) }
}
