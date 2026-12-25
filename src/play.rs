//! Listening: saved progress, open playback sessions, history, and live transcoding with ffmpeg.
use crate::{App, api::Req, auth::User, db::*, model::Item};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::{Value, json};
use std::{collections::HashMap, fmt::Write as _, path::PathBuf, process::{Child, Command, Stdio}, sync::{Arc, Mutex}, time::{Duration, Instant}};

type Fail = (u16, &'static str);
#[derive(Clone, PartialEq)]
pub struct Progress { pub id: String, user: String, pub media: String, kind: String, duration: f64, pub time: f64, pub finished: bool, hide: bool, ebook_at: Option<String>, ebook: Option<f64>, finished_at: Option<i64>, extra: Value, podcast: Option<String>, created: i64, pub updated: i64 }
const COLS: &str = "id,userId,mediaItemId,mediaItemType,duration,currentTime,isFinished,hideFromContinueListening,ebookLocation,ebookProgress,finishedAt,extraData,podcastId,createdAt,updatedAt";
fn row(r: &Row) -> rusqlite::Result<Progress> { Ok(Progress { id: r.get(0)?, user: r.get(1)?, media: r.get::<_, Option<String>>(2)?.unwrap_or_default(), kind: r.get::<_, Option<String>>(3)?.unwrap_or_default(), duration: r.get::<_, Option<f64>>(4)?.unwrap_or(0.0), time: r.get::<_, Option<f64>>(5)?.unwrap_or(0.0), finished: r.get::<_, Option<bool>>(6)?.unwrap_or(false), hide: r.get::<_, Option<bool>>(7)?.unwrap_or(false), ebook_at: r.get(8)?, ebook: r.get(9)?, finished_at: ms(r.get(10)?), extra: parse(&r.get(11)?, json!({})), podcast: r.get(12)?, created: ms(r.get(13)?).unwrap_or(0), updated: ms(r.get(14)?).unwrap_or(0) }) }
pub fn all_progress(c: &Connection, user: &str) -> rusqlite::Result<Vec<Progress>> { c.prepare_cached(&format!("SELECT {COLS} FROM mediaProgresses WHERE userId=?1 ORDER BY rowid"))?.query_map([user], row)?.collect() }
pub fn progress(c: &Connection, user: &str, media: &str) -> rusqlite::Result<Option<Progress>> { c.prepare_cached(&format!("SELECT {COLS} FROM mediaProgresses WHERE mediaItemId=?1 AND userId=?2 ORDER BY rowid LIMIT 1"))?.query_row([media, user], row).optional() }
impl Progress {
    pub fn item(&self) -> &str { self.extra["libraryItemId"].as_str().unwrap_or("") }
    pub fn episode(&self) -> Option<&str> { (self.kind == "podcastEpisode").then_some(self.media.as_str()) }
    pub fn started(&self) -> bool { !self.finished && (self.time > 0.0 || self.ebook.unwrap_or(0.0) > 0.0) }
    fn part(&self) -> f64 { if self.duration == 0.0 { 0.0 } else { (self.time / self.duration).clamp(0.0, 1.0) } }
    pub fn json(&self) -> Value { json!({"id": self.id, "userId": self.user, "libraryItemId": self.extra["libraryItemId"], "episodeId": self.episode(), "mediaItemId": self.media, "mediaItemType": self.kind, "duration": num(self.duration), "progress": num(self.extra["progress"].as_f64().unwrap_or(0.0)), "currentTime": num(self.time), "isFinished": self.finished, "hideFromContinueListening": self.hide, "ebookLocation": self.ebook_at, "ebookProgress": numo(self.ebook), "lastUpdate": self.updated, "startedAt": self.created, "finishedAt": self.finished_at.filter(|v| *v != 0)}) }
    fn save(&self, c: &Connection) -> rusqlite::Result<()> {
        c.prepare_cached(&format!("INSERT INTO mediaProgresses({COLS}) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15) ON CONFLICT(id) DO UPDATE SET duration=?5,currentTime=?6,isFinished=?7,hideFromContinueListening=?8,ebookLocation=?9,ebookProgress=?10,finishedAt=?11,extraData=?12,updatedAt=?15"))?
            .execute(params![self.id, self.user, self.media, self.kind, self.duration, self.time, self.finished, self.hide, self.ebook_at, self.ebook, self.finished_at.map(date_text), self.extra.to_string(), self.podcast, date_text(self.created), date_text(self.updated)])?; Ok(())
    }
}
/// Applies what an app reports. `p` holds only the fields it sent.
/// Where somebody is in an ebook. Some apps send a page number instead of text.
fn place(v: &Value) -> Option<String> { match v { Value::String(s) => Some(s.clone()), Value::Number(n) => Some(n.to_string()), _ => None } }
pub fn update(app: &App, u: &User, item: &str, ep: Option<&str>, p: &Value, rules: Option<&Value>) -> Result<Progress, Fail> {
    let bad = |e: rusqlite::Error| { crate::failed!("Saving progress failed: {e}"); (500, "Internal Server Error") };
    let i = { let c = app.db.read(); crate::model::item(&c, item).map_err(bad)? }.ok_or((404, "Library item not found"))?;
    let (media, podcast) = match ep { Some(e) => { if i.is_book() { return Err((400, "Episode does not belong to library item")) } i.episode(e).ok_or((404, "Episode not found"))?; (e.to_string(), Some(i.media_id().to_string())) } None if !i.is_book() => return Err((400, "Library item is not a book")), None => (i.media_id().to_string(), None) };
    if !u.item_ok(&i) { return Err((403, "User does not have access to this library item")) }
    // Read and saved under one lock, so two devices reporting at once can't lose an update.
    let c = app.db.write(); let old = progress(&c, &u.id, &media).map_err(bad)?; let has = |k: &str| p.get(k).is_some(); let t = now();
    let Some(old) = old else {
        let n = |k: &str| js_num(&p[k]).unwrap_or(0.0); let done = truthy(&p["isFinished"]);
        let x = Progress { id: uuid::Uuid::new_v4().to_string(), user: u.id.clone(), media, kind: if ep.is_some() { "podcastEpisode" } else { "book" }.into(), duration: n("duration"), time: n("currentTime"), finished: done, hide: truthy(&p["hideFromContinueListening"]), ebook_at: place(&p["ebookLocation"]).as_deref().filter(|s| !s.is_empty()).map(Into::into), ebook: Some(n("ebookProgress")), finished_at: done.then(|| json_date(&p["finishedAt"]).unwrap_or(t)), extra: json!({"libraryItemId": item, "progress": if done { json!(1) } else { num(n("progress")) }}), podcast, created: json_date(&p["createdAt"]).unwrap_or(t), updated: t };
        x.save(&c).map_err(bad)?; return Ok(x);
    };
    let mut x = old.clone(); let (mut skip_time, mut skip_end) = (false, false);
    if has("isFinished") {
        let done = truthy(&p["isFinished"]);
        if done && !x.finished { x.finished_at = Some(json_date(&p["finishedAt"]).unwrap_or(t)); x.extra["progress"] = json!(1); skip_end = true } else if !done && x.finished { x.finished_at = None; x.extra["progress"] = json!(0); x.time = 0.0; skip_end = true; skip_time = true }
        x.finished = done;
    } else if let Some(n) = js_num(&p["progress"]) { x.extra["progress"] = num(n.clamp(0.0, 1.0)) }
    if let Some(n) = js_num(&p["duration"]) { x.duration = n } if !skip_time && let Some(n) = js_num(&p["currentTime"]) { x.time = n }
    if has("hideFromContinueListening") { x.hide = truthy(&p["hideFromContinueListening"]) } if has("ebookLocation") { x.ebook_at = place(&p["ebookLocation"]).as_deref().map(Into::into) }
    if let Some(n) = js_num(&p["ebookProgress"]) { x.ebook = Some(n) } if has("finishedAt") && !skip_end { x.finished_at = json_date(&p["finishedAt"]) }
    let moved = x.time != old.time; if moved && !truthy(&p["hideFromContinueListening"]) { x.hide = false }
    let near = x.duration != 0.0 && { let r = rules.unwrap_or(&Value::Null); match js_num(&r["markAsFinishedPercentComplete"]).filter(|n| *n > 0.0) { Some(n) => n / 100.0 < x.part(), None => x.duration - x.time < js_num(&r["markAsFinishedTimeRemaining"]).unwrap_or(10.0) } };
    if !x.finished && near { x.finished = true; x.finished_at = x.finished_at.or(Some(t)); x.extra["progress"] = json!(1) } else if x.finished && moved && !near { x.finished = false; x.finished_at = None }
    if x != old { x.updated = t } if let Some(d) = json_date(&p["lastUpdate"]).filter(|d| *d != 0) { x.updated = d }
    if x != old { x.save(&c).map_err(bad)? } Ok(x)
}

// ---- Devices ----
fn agent(ua: &str) -> (Option<&'static str>, Option<&'static str>, Option<String>) {
    let os = [("Android", "Android"), ("iPhone", "iOS"), ("iPad", "iOS"), ("Windows", "Windows"), ("Mac OS X", "Mac OS"), ("Linux", "Linux")].iter().find(|x| ua.contains(x.0)).map(|x| x.1);
    let b = [("Edg/", "Edge"), ("OPR/", "Opera"), ("Firefox/", "Firefox"), ("Chrome/", "Chrome"), ("Safari/", "Safari")].iter().find(|x| ua.contains(x.0));
    (os, b.map(|x| x.1), b.and_then(|x| ua.split(x.0).nth(1)).map(|v| v.split(' ').next().unwrap_or("").to_string()))
}
pub fn device(app: &App, u: &User, r: &Req, info: &Value) -> rusqlite::Result<Value> {
    let s = |k: &str| match &info[k] { Value::String(s) => Some(crate::model::plain(s)), Value::Number(n) => Some(n.to_string()), _ => None }.filter(|s| !s.is_empty()); let (os, browser, ver) = agent(r.header("user-agent"));
    let id = uuid::Uuid::new_v4().to_string(); let (model, maker, sdk) = (s("model"), s("manufacturer"), s("sdkVersion")); let mut client = s("clientName"); let mut name = None;
    if sdk.is_some() || model.is_some() { client = client.or(Some(if sdk.is_some() { "Abs Android" } else { "Abs iOS" }.into())); name = Some(format!("{} {}", maker.as_deref().unwrap_or("Unknown"), model.as_deref().unwrap_or(""))) } else if let (Some(o), Some(b)) = (os, browser) { client = client.or(Some("Abs Web".into())); name = Some(format!("{o} N/A {b}")) }
    let mut d = json!({"id": id, "userId": u.id, "deviceId": s("deviceId").unwrap_or(id.clone()), "ipAddress": r.ip, "browserName": browser, "browserVersion": ver, "osName": os, "clientVersion": s("clientVersion").unwrap_or(crate::ABS_VERSION.into()), "manufacturer": maker, "model": model, "sdkVersion": sdk, "clientName": client.unwrap_or("Unknown".into()), "deviceName": name});
    let c = app.db.write(); let known: Option<String> = c.query_row("SELECT id FROM devices WHERE deviceId=?1 AND userId IS ?2", params![d["deviceId"].as_str(), u.id], |r| r.get(0)).optional()?; if let Some(k) = known { d["id"] = json!(k) }
    let g = |k: &str| d[k].as_str(); let mut extra = json!({}); for k in ["manufacturer", "model", "osName", "browserName"] { if let Some(v) = g(k) { extra[k] = json!(v) } }
    c.execute("INSERT INTO devices(id,deviceId,clientName,clientVersion,ipAddress,deviceName,deviceVersion,extraData,createdAt,updatedAt,userId) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?9,?10) ON CONFLICT(id) DO UPDATE SET clientName=?3,clientVersion=?4,ipAddress=?5,deviceName=?6,deviceVersion=?7,extraData=?8,updatedAt=?9", params![g("id"), g("deviceId"), g("clientName"), g("clientVersion"), g("ipAddress"), g("deviceName"), g("sdkVersion").or(g("browserVersion")), extra.to_string(), date_text(now()), u.id])?;
    d.as_object_mut().unwrap().retain(|_, v| !v.is_null()); Ok(d)
}

// ---- Sessions ----
pub struct Session { pub j: Value, pub tracks: Vec<Value>, stream: Option<Arc<Stream>>, saved: bool }
pub type Shared = Arc<Mutex<Session>>;
fn today() -> (String, String) { let n = chrono::Local::now(); (n.format("%Y-%m-%d").to_string(), n.format("%A").to_string()) }
impl Session {
    pub fn id(&self) -> &str { self.j["id"].as_str().unwrap_or("") }
    pub fn user(&self) -> &str { self.j["userId"].as_str().unwrap_or("") }
    fn ep(&self) -> Option<&str> { self.j["episodeId"].as_str() }
    fn f(&self, k: &str) -> f64 { self.j[k].as_f64().unwrap_or(0.0) }
    pub fn client(&self, app: &App, item: Option<&Item>) -> Value { let mut j = self.j.clone(); j["audioTracks"] = json!(self.tracks); j["libraryItem"] = item.map_or(Value::Null, |i| i.expanded(&app.px())); j }
    fn describe(&self) -> String { let d = &self.j["deviceInfo"]; let s = |k: &str| d[k].as_str().unwrap_or("null").to_string(); if d["model"].is_string() { if d["sdkVersion"].is_string() { format!("{} SDK {} / v{}", s("model"), s("sdkVersion"), s("clientVersion")) } else { format!("{} / v{}", s("model"), s("clientVersion")) } } else { format!("{} {} / {}", s("osName"), s("osVersion"), s("browserName")) } }
}
/// Writes a session to the listening history. The same id is updated in place.
fn store(c: &Connection, j: &Value) -> rusqlite::Result<()> {
    let s = |k: &str| j[k].as_str(); let f = |k: &str| js_num(&j[k]); let d = |k: &str| date_text(json_date(&j[k]).unwrap_or_else(now));
    c.execute("INSERT INTO playbackSessions(id,mediaItemId,mediaItemType,displayTitle,displayAuthor,duration,playMethod,mediaPlayer,startTime,currentTime,serverVersion,coverPath,timeListening,mediaMetadata,date,dayOfWeek,extraData,createdAt,updatedAt,userId,deviceId,libraryId) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22) ON CONFLICT(id) DO UPDATE SET currentTime=?10,timeListening=?13,date=?15,dayOfWeek=?16,updatedAt=?19",
        params![s("id"), s("episodeId").or(s("bookId")), if s("episodeId").is_some() { "podcastEpisode" } else { "book" }, s("displayTitle"), s("displayAuthor"), f("duration"), f("playMethod").map(|n| n as i64), s("mediaPlayer"), f("startTime"), f("currentTime"), s("serverVersion"), s("coverPath"), f("timeListening"), j["mediaMetadata"].to_string(), s("date"), s("dayOfWeek"), json!({"libraryItemId": s("libraryItemId")}).to_string(), d("startedAt"), d("updatedAt"), s("userId"), s("deviceInfoId").or(j["deviceInfo"]["id"].as_str()), s("libraryId")])?; Ok(())
}
fn blank(app: &App, u: &User, i: &Item, ep: Option<&str>) -> Value {
    let (date, day) = today(); let t = now(); let _ = app;
    json!({"id": uuid::Uuid::new_v4().to_string(), "userId": u.id, "libraryId": i.library_id, "libraryItemId": i.id, "bookId": if ep.is_some() { None } else { Some(i.media_id()) }, "episodeId": ep, "mediaType": if i.is_book() { "book" } else { "podcast" }, "mediaMetadata": i.metadata(), "chapters": i.chapters(ep), "displayTitle": i.play_title(ep), "displayAuthor": i.play_author(), "coverPath": i.cover(), "duration": num(i.duration(ep)), "playMethod": 0, "mediaPlayer": "unknown", "deviceInfo": null, "serverVersion": crate::ABS_VERSION, "date": date, "dayOfWeek": day, "timeListening": 0, "startTime": 0, "currentTime": 0, "startedAt": t, "updatedAt": t})
}
pub fn start(app: &Arc<App>, u: &User, r: &Req, i: &Item, ep: Option<&str>) -> Res<Value> {
    let d = device(app, u, r, &r.body["deviceInfo"])?; let o = &r.body;
    let old: Vec<Shared> = app.sessions.lock().unwrap_or_else(|e| e.into_inner()).values().filter(|s| { let s = s.lock().unwrap_or_else(|e| e.into_inner()); s.user() == u.id && s.j["deviceInfo"]["id"] == d["id"] }).cloned().collect(); for s in old { close(app, u, &s, None)? }
    // One person keeps at most a few things open, so nobody can fill the machine with conversions.
    loop { let mut v: Vec<(i64, Shared)> = app.sessions.lock().unwrap_or_else(|e| e.into_inner()).values().filter_map(|s| { let x = s.lock().unwrap_or_else(|e| e.into_inner()); (x.user() == u.id).then(|| (x.j["updatedAt"].as_i64().unwrap_or(0), s.clone())) }).collect(); if v.len() < 6 { break } v.sort_by_key(|x| x.0); close(app, u, &v[0].1, None)? }
    crate::info!("{} started playing {}{}", u.username, i.play_title(ep).unwrap_or_default(), d["clientName"].as_str().map(|n| format!(" in {n}")).unwrap_or_default());
    let mimes: Option<Vec<&str>> = o["supportedMimeTypes"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()); let tracks = i.tracks(ep);
    let direct = truthy(&o["forceDirectPlay"]) || (!truthy(&o["forceTranscode"]) && mimes.is_some_and(|m| tracks.iter().all(|t| m.contains(&t["mimeType"].as_str().unwrap_or("")))));
    let at = progress(&app.db.read(), &u.id, ep.unwrap_or(i.media_id()))?.filter(|p| !p.finished).map_or(0.0, |p| p.time);
    let mut j = blank(app, u, i, ep); j["deviceInfo"] = d; j["mediaPlayer"] = o["mediaPlayer"].as_str().filter(|s| !s.is_empty()).unwrap_or("unknown").into(); j["startTime"] = num(at); j["currentTime"] = num(at);
    let mut s = Session { j, tracks, stream: None, saved: false };
    if !direct {
        let id = s.id().to_string(); let st = Stream::start(app, &id, &s.tracks, i.duration(ep), at)?; s.j["playMethod"] = json!(2);
        s.tracks = vec![json!({"index": 1, "startOffset": 0, "duration": num(i.duration(ep)), "title": i.play_title(ep), "contentUrl": format!("/hls/{id}/output.m3u8"), "mimeType": "application/vnd.apple.mpegurl", "codec": null, "metadata": null})]; s.stream = Some(st);
    }
    let out = s.client(app, Some(i)); app.sessions.lock().unwrap_or_else(|e| e.into_inner()).insert(s.id().to_string(), Arc::new(Mutex::new(s))); app.sock.admins("user_stream_update", &u.public(public(app, &u.id))); Ok(out)
}
pub fn public(app: &App, user: &str) -> Value { app.sessions.lock().unwrap_or_else(|e| e.into_inner()).values().find_map(|s| { let s = s.lock().unwrap_or_else(|e| e.into_inner()); (s.user() == user).then(|| { let mut j = s.j.clone(); j["audioTracks"] = json!(s.tracks); j["libraryItem"] = Value::Null; j }) }).unwrap_or(Value::Null) }
/// Ends everything somebody is playing, for when their account is turned off or removed.
pub fn end_all(app: &App, user: &str) { let v: Vec<Shared> = app.sessions.lock().unwrap_or_else(|e| e.into_inner()).values().filter(|s| s.lock().unwrap_or_else(|e| e.into_inner()).user() == user).cloned().collect(); for s in v { let (id, st) = { let mut s = s.lock().unwrap_or_else(|e| e.into_inner()); (s.id().to_string(), s.stream.take()) }; app.sessions.lock().unwrap_or_else(|e| e.into_inner()).remove(&id); drop(st) } }
fn rules(app: &App, lib: &str) -> Value { crate::query::library(&app.db.read(), lib).ok().flatten().map_or(Value::Null, |l| l.settings) }
fn tell(app: &App, user: &str, session: &str, device: &str, p: &Progress) { app.sock.user(user, "user_item_progress_updated", &json!({"id": p.id, "sessionId": session, "deviceDescription": device, "data": p.json()})) }
pub fn sync(app: &App, u: &User, s: &Shared, d: &Value) -> bool {
    let (item, ep, body, lib, id, dev) = {
        let mut s = s.lock().unwrap_or_else(|e| e.into_inner()); if let Some(t) = js_num(&d["currentTime"]) { s.j["currentTime"] = num(t) }
        if let Some(t) = js_num(&d["timeListened"]).filter(|t| *t != 0.0) { s.j["timeListening"] = num(s.f("timeListening") + t); s.j["updatedAt"] = json!(now()) }
        let dur = js_num(&d["duration"]).filter(|n| *n != 0.0).unwrap_or(s.f("duration")); let part = if s.f("duration") == 0.0 { 0.0 } else { (s.f("currentTime") / s.f("duration")).clamp(0.0, 1.0) };
        (s.j["libraryItemId"].as_str().unwrap_or("").to_string(), s.ep().map(str::to_string), json!({"duration": dur, "currentTime": s.f("currentTime"), "progress": part}), s.j["libraryId"].as_str().unwrap_or("").to_string(), s.id().to_string(), s.describe())
    };
    match update(app, u, &item, ep.as_deref(), &body, Some(&rules(app, &lib))) { Ok(p) => tell(app, &u.id, &id, &dev, &p), Err((404, _)) => return false, Err(_) => {} }
    keep(app, s).is_ok()
}
fn keep(app: &App, s: &Shared) -> rusqlite::Result<()> { let mut s = s.lock().unwrap_or_else(|e| e.into_inner()); if s.f("timeListening") == 0.0 { return Ok(()) } store(&app.db.write(), &s.j)?; s.saved = true; Ok(()) }
pub fn close(app: &App, u: &User, s: &Shared, d: Option<&Value>) -> Res<()> {
    if let Some(d) = d { sync(app, u, s, d); } else { keep(app, s)? }
    let (id, user, stream) = { let mut s = s.lock().unwrap_or_else(|e| e.into_inner()); (s.id().to_string(), s.user().to_string(), s.stream.take()) };
    app.sessions.lock().unwrap_or_else(|e| e.into_inner()).remove(&id); drop(stream);
    app.sock.admins("user_stream_update", &u.public(public(app, &u.id))); app.sock.user(&user, "user_session_closed", &json!(id)); Ok(())
}
/// Saves what was heard so far and forgets sessions nobody has touched for a day and a half.
pub fn sweep(app: &App, all: bool) {
    let old: Vec<Shared> = app.sessions.lock().unwrap_or_else(|e| e.into_inner()).values().filter(|s| all || s.lock().unwrap_or_else(|e| e.into_inner()).j["updatedAt"].as_i64().unwrap_or(0) < now() - 36 * 3_600_000).cloned().collect();
    for s in old { if let Err(e) = keep(app, &s) { crate::failed!("Couldn't save a session: {e}") } let id = s.lock().unwrap_or_else(|e| e.into_inner()).id().to_string(); app.sessions.lock().unwrap_or_else(|e| e.into_inner()).remove(&id); s.lock().unwrap_or_else(|e| e.into_inner()).stream = None }
}
/// A session that was played offline and is reported afterwards.
pub fn sync_local(app: &App, u: &User, dev: &Value, inp: &Value) -> Res<Value> {
    let id = inp["id"].as_str().unwrap_or("").to_string(); let fail = |code: u16, e: &str| Ok(json!({"id": id, "success": false, "statusCode": code, "error": e}));
    if uuid::Uuid::parse_str(&id).is_err() { return fail(400, "Invalid session id") }
    let i = { let c = app.db.read(); crate::model::item(&c, inp["libraryItemId"].as_str().unwrap_or(""))? }; let ep = inp["episodeId"].as_str().filter(|s| !s.is_empty());
    let Some(i) = i.filter(|i| i.is_book() || ep.is_some_and(|e| i.episode(e).is_some())) else { return fail(500, "Media item not found") }; let ep = ep.filter(|_| !i.is_book());
    if !u.item_ok(&i) { return fail(403, "User does not have access to this library item") }
    let mut j = blank(app, u, &i, ep); j["deviceInfo"] = dev.clone();
    for k in ["id", "currentTime", "startTime", "timeListening", "startedAt", "updatedAt", "playMethod", "mediaPlayer", "displayTitle", "displayAuthor", "date", "dayOfWeek"] { if !inp[k].is_null() && inp[k] != "" { j[k] = inp[k].clone() } }
    let at = json_date(&j["updatedAt"]).unwrap_or_else(now); j["updatedAt"] = json!(at);
    if inp["date"].is_null() && let Some(d) = chrono::DateTime::from_timestamp_millis(at) { let d = d.with_timezone(&chrono::Local); j["date"] = json!(d.format("%Y-%m-%d").to_string()); j["dayOfWeek"] = json!(d.format("%A").to_string()) }
    if let (Some(m), Some(x)) = (inp["mediaMetadata"].as_object(), j["mediaMetadata"].as_object_mut()) { for (k, v) in m { x.insert(k.clone(), v.clone()); } }
    { let c = app.db.write(); let owner: Option<Option<String>> = c.query_row("SELECT userId FROM playbackSessions WHERE id=?1", [&id], |r| r.get(0)).optional()?; if let Some(o) = owner && o.as_deref() != Some(u.id.as_str()) { return fail(403, "Unauthorized") } store(&c, &j)? }
    // An older offline session must not move the reader back.
    let last = progress(&app.db.read(), &u.id, ep.unwrap_or(i.media_id()))?; let mut synced = false;
    if last.is_none_or(|p| p.updated <= at) {
        let (t, d) = (js_num(&j["currentTime"]).unwrap_or(0.0), i.duration(ep)); let body = json!({"duration": d, "currentTime": t, "progress": if d == 0.0 { 0.0 } else { (t / d).clamp(0.0, 1.0) }, "lastUpdate": at});
        if let Ok(p) = update(app, u, &i.id, ep, &body, Some(&rules(app, &i.library_id))) { synced = true; let s = Session { j, tracks: vec![], stream: None, saved: true }; tell(app, &u.id, &id, &s.describe(), &p) }
    }
    Ok(json!({"id": id, "success": true, "progressSynced": synced}))
}

const HIST: &str = "SELECT s.id,s.userId,s.libraryId,s.mediaItemId,s.mediaItemType,s.mediaMetadata,s.displayTitle,s.displayAuthor,s.coverPath,s.duration,s.playMethod,s.mediaPlayer,s.serverVersion,s.date,s.dayOfWeek,s.timeListening,s.startTime,s.currentTime,s.createdAt,s.updatedAt,s.extraData,d.id,d.deviceId,d.userId,d.ipAddress,d.clientName,d.clientVersion,d.deviceName,d.deviceVersion,d.extraData FROM playbackSessions s LEFT JOIN devices d ON d.id=s.deviceId";
fn hist_row(r: &Row) -> rusqlite::Result<Value> {
    let t = |i: usize| r.get::<_, Option<String>>(i); let f = |i: usize| r.get::<_, Option<f64>>(i); let ep = t(4)?.as_deref() == Some("podcastEpisode"); let media = t(3)?;
    let dev = match t(21)? { None => Value::Null, Some(id) => { let x = parse(&t(29)?, json!({})); let droid = t(25)?.as_deref() == Some("Abs Android"); let v = t(28)?; let mut d = json!({"id": id, "userId": t(23)?, "deviceId": t(22)?, "ipAddress": t(24)?, "browserName": x["browserName"], "browserVersion": if droid { None } else { v.clone() }, "osName": x["osName"], "osVersion": x["osVersion"], "clientVersion": t(26)?, "manufacturer": x["manufacturer"], "model": x["model"], "sdkVersion": if droid { v } else { None }, "clientName": t(25)?, "deviceName": t(27)?}); d.as_object_mut().unwrap().retain(|_, v| !v.is_null()); d } };
    Ok(json!({"id": t(0)?, "userId": t(1)?, "libraryId": t(2)?, "libraryItemId": parse(&t(20)?, json!({}))["libraryItemId"], "bookId": if ep { None } else { media.clone() }, "episodeId": if ep { media } else { None }, "mediaType": if ep { "podcast" } else { "book" }, "mediaMetadata": parse(&t(5)?, Value::Null), "chapters": [], "displayTitle": t(6)?.unwrap_or_default(), "displayAuthor": t(7)?.unwrap_or_default(), "coverPath": t(8)?, "duration": numo(f(9)?), "playMethod": r.get::<_, Option<i64>>(10)?, "mediaPlayer": t(11)?, "deviceInfo": dev, "serverVersion": t(12)?, "date": t(13)?, "dayOfWeek": t(14)?, "timeListening": numo(f(15)?.filter(|n| *n != 0.0)), "startTime": numo(f(16)?.or(Some(0.0))), "currentTime": numo(f(17)?.or(Some(0.0))), "startedAt": ms(r.get(18)?), "updatedAt": ms(r.get(19)?)}))
}
pub fn history(c: &Connection, user: &str, media: Option<&str>, per: i64, page: i64) -> rusqlite::Result<Value> {
    let total: i64 = c.query_row("SELECT count(*) FROM playbackSessions WHERE userId=?1 AND (?2 IS NULL OR mediaItemId=?2)", params![user, media], |r| r.get(0))?;
    let v: Vec<Value> = c.prepare_cached(&format!("{HIST} WHERE s.userId=?1 AND (?2 IS NULL OR s.mediaItemId=?2) ORDER BY s.updatedAt DESC LIMIT ?3 OFFSET ?4"))?.query_map(params![user, media, per, per.saturating_mul(page)], hist_row)?.collect::<Result<_, _>>()?;
    Ok(json!({"total": total, "numPages": (total + per - 1) / per, "page": page, "itemsPerPage": per, "sessions": v}))
}
pub fn listening_stats(c: &Connection, user: &str) -> rusqlite::Result<Value> {
    let (day, _) = today(); let mut total = 0.0; let mut out = json!({"totalTime": 0, "items": {}, "days": {}, "dayOfWeek": {}, "today": 0, "recentSessions": []});
    let sums = |sql: &str| -> rusqlite::Result<Vec<(Option<String>, f64)>> { c.prepare_cached(sql)?.query_map([user], |r| Ok((r.get(0)?, r.get::<_, Option<f64>>(1)?.unwrap_or(0.0))))?.collect() };
    for (d, t) in sums("SELECT date,sum(timeListening) FROM playbackSessions WHERE userId=?1 AND timeListening>0 GROUP BY date ORDER BY max(updatedAt) DESC")? { total += t; if let Some(d) = d.filter(|d| !d.is_empty()) { if d == day { out["today"] = num(t) } out["days"][d] = num(t) } }
    for (d, t) in sums("SELECT dayOfWeek,sum(timeListening) FROM playbackSessions WHERE userId=?1 GROUP BY dayOfWeek ORDER BY max(updatedAt) DESC")? { if let Some(d) = d.filter(|d| !d.is_empty()) { out["dayOfWeek"][d] = num(t) } }
    // SQLite hands back the metadata of the newest session in each group.
    for r in c.prepare_cached("SELECT json_extract(extraData,'$.libraryItemId') i,sum(timeListening),mediaMetadata,max(updatedAt) u FROM playbackSessions WHERE userId=?1 GROUP BY i ORDER BY u DESC")?.query_map([user], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<f64>>(1)?.unwrap_or(0.0), r.get::<_, Option<String>>(2)?)))? { let (i, t, m) = r?; out["items"][i.clone().unwrap_or("null".into())] = json!({"id": i, "timeListening": num(t), "mediaMetadata": parse(&m, Value::Null)}) }
    out["totalTime"] = num(total); out["recentSessions"] = history(c, user, None, 10, 0)?["sessions"].take(); Ok(out)
}

// ---- Transcoding ----
const SEG: f64 = 6.0;
struct Run { child: Option<Child>, first: u64, asked: Instant }
/// One ffmpeg process making a playlist's segments. Dropping it stops ffmpeg and deletes the files.
pub struct Stream { dir: PathBuf, tracks: Vec<(PathBuf, f64, String, String)>, duration: f64, ffmpeg: String, aac: Mutex<bool>, run: Mutex<Run> }
impl Drop for Stream { fn drop(&mut self) { if let Some(c) = &mut self.run.get_mut().unwrap_or_else(|e| e.into_inner()).child { let _ = c.kill(); let _ = c.wait(); } let _ = std::fs::remove_dir_all(&self.dir); } }
impl Stream {
    fn start(app: &App, id: &str, tracks: &[Value], duration: f64, at: f64) -> Res<Arc<Self>> {
        let dir = app.tmp.join(id); std::fs::create_dir_all(&dir)?; let s = |t: &Value, k: &str| t[k].as_str().unwrap_or("").to_string();
        let tracks: Vec<_> = tracks.iter().map(|t| (app.path(t["metadata"]["path"].as_str().unwrap_or("")), t["duration"].as_f64().unwrap_or(0.0), s(t, "mimeType"), s(t, "codec"))).collect();
        let aac = tracks.iter().any(|t| ["audio/flac", "audio/ogg", "audio/x-ms-wma", "audio/x-aiff", "audio/webm", "audio/amr-wb", "audio/x-caf"].contains(&t.2.as_str()) || ["alac", "ac3", "eac3", "opus", "vorbis", "flac"].contains(&t.3.as_str()));
        let st = Stream { dir, tracks, duration, ffmpeg: app.ffmpeg.clone(), aac: Mutex::new(aac), run: Mutex::new(Run { child: None, first: 0, asked: Instant::now() }) };
        { let mut r = st.run.lock().unwrap_or_else(|e| e.into_inner()); st.launch(&mut r, ((at - 30.0).max(0.0) / SEG) as u64)? } Ok(Arc::new(st))
    }
    pub fn playlist(&self) -> String {
        let mut s = String::from("#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-ALLOW-CACHE:NO\n#EXT-X-TARGETDURATION:6\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n"); let n = (self.duration / SEG) as u64;
        for i in 0..n { let _ = write!(s, "#EXTINF:6,\noutput-{i}.ts\n"); } let last = self.duration - n as f64 * SEG; if last > 0.25 { let _ = write!(s, "#EXTINF:{last},\noutput-{n}.ts\n"); } s + "#EXT-X-ENDLIST"
    }
    fn launch(&self, r: &mut Run, seg: u64) -> std::io::Result<()> {
        if let Some(mut c) = r.child.take() { let _ = c.kill(); let _ = c.wait(); }
        let at = seg as f64 * SEG; let (mut start, mut skip) = (0.0, 0); for t in &self.tracks { if at < start + t.1 || skip + 1 == self.tracks.len() { break } start += t.1; skip += 1 }
        let mut list = String::new(); for t in &self.tracks[skip..] { let _ = write!(list, "file '{}'\nduration {}\n\n", t.0.to_string_lossy().replace('\'', "'\\''"), t.1); } std::fs::write(self.dir.join("files.txt"), list)?;
        let mut c = Command::new(&self.ffmpeg); c.args(["-hide_banner", "-loglevel", "error", "-nostdin"]).args(crate::scan::SAFE).args(["-seek_timestamp", "1", "-f", "concat", "-safe", "0"]);
        if at > 0.0 { c.args(["-ss", &format!("{:.1}", at - start), "-noaccurate_seek"]); } c.arg("-i").arg(self.dir.join("files.txt")).args(["-map", "0:a", "-c:a", if *self.aac.lock().unwrap_or_else(|e| e.into_inner()) { "aac" } else { "copy" }]);
        if start > 0.0 { c.args(["-output_ts_offset", &start.to_string()]); }
        // temp_file gives a segment its real name only once it is complete, so a half-written one is never served.
        c.args(["-f", "hls", "-copyts", "-avoid_negative_ts", "make_non_negative", "-max_delay", "5000000", "-max_muxing_queue_size", "2048", "-hls_time", "6", "-hls_segment_type", "mpegts", "-hls_flags", "temp_file", "-start_number", &seg.to_string(), "-hls_playlist_type", "vod", "-hls_list_size", "0", "-hls_segment_filename"]).arg(self.dir.join("output-%d.ts")).arg(self.dir.join("made.m3u8"));
        r.first = seg; r.child = Some(c.stdin(Stdio::null()).stdout(Stdio::null()).spawn()?); Ok(())
    }
    /// The file for a segment, waiting for ffmpeg or moving it when the listener has jumped ahead.
    pub fn segment(&self, n: u64) -> Option<PathBuf> {
        if n as f64 * SEG >= self.duration { return None } let file = self.dir.join(format!("output-{n}.ts")); let (end, mut retried) = (Instant::now() + Duration::from_secs(20), false);
        while Instant::now() < end {
            if file.exists() { return Some(file) }
            {
                let mut r = self.run.lock().unwrap_or_else(|e| e.into_inner()); r.asked = Instant::now(); let newest = std::fs::read_dir(&self.dir).ok()?.flatten().filter_map(|e| e.file_name().to_str()?.strip_prefix("output-")?.strip_suffix(".ts")?.parse::<u64>().ok()).filter(|x| *x >= r.first).max().unwrap_or(r.first);
                let ended = match &mut r.child { Some(c) => c.try_wait().ok().flatten(), None => return None };
                if n < r.first || n > newest + 10 || (ended.is_some_and(|s| s.success()) && !file.exists()) { if ended.is_some() && retried { return None } retried = true; self.launch(&mut r, n.saturating_sub(1)).ok()? }
                else if ended.is_some() && !file.exists() { let mut a = self.aac.lock().unwrap_or_else(|e| e.into_inner()); if *a { return None } *a = true; drop(a); let from = n.saturating_sub(1); self.launch(&mut r, from).ok()? }
            }
            std::thread::sleep(Duration::from_millis(80));
        }
        None
    }
}
pub fn stream(app: &App, id: &str) -> Option<Arc<Stream>> { let s = app.sessions.lock().unwrap_or_else(|e| e.into_inner()).get(id).cloned()?; let s = s.lock().unwrap_or_else(|e| e.into_inner()); s.stream.clone() }
/// Everyone's listening history, for administrators.
pub fn all_history(c: &Connection, user: Option<&str>, sort: &str, desc: bool, per: i64, page: i64) -> rusqlite::Result<Value> {
    let sort = match sort { "displayTitle" | "duration" | "playMethod" | "startTime" | "currentTime" | "timeListening" | "createdAt" => sort, _ => "updatedAt" }; let total: i64 = c.query_row("SELECT count(*) FROM playbackSessions WHERE ?1 IS NULL OR userId=?1", [user], |r| r.get(0))?;
    let names: HashMap<String, String> = c.prepare("SELECT id,username FROM users")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
    let mut v: Vec<Value> = c.prepare(&format!("{HIST} WHERE (?1 IS NULL OR s.userId=?1) ORDER BY s.{sort} {} LIMIT ?2 OFFSET ?3", if desc { "DESC" } else { "ASC" }))?.query_map(params![user, per, per.saturating_mul(page)], hist_row)?.collect::<Result<_, _>>()?; for s in &mut v { if let Some(n) = s["userId"].as_str().and_then(|u| names.get(u)) { s["user"] = json!({"id": s["userId"], "username": n}) } }
    let mut j = json!({"total": total, "numPages": (total + per - 1) / per, "page": page, "itemsPerPage": per, "sessions": v}); if let Some(u) = user { j["userId"] = json!(u) } Ok(j)
}
