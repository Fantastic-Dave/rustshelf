//! What the server is doing, for the console and for Settings > Logs. Lines are kept for a week in extra.db.
use crate::{App, api::{Out, Req, no}, auth::User, db::*};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{path::Path, sync::{Arc, LazyLock, Mutex, Weak, atomic::{AtomicU8, AtomicUsize, Ordering::Relaxed}, mpsc::{Receiver, SyncSender, sync_channel}}, time::Duration};

/// The numbers Audiobookshelf uses.
pub const DEBUG: u8 = 1; pub const INFO: u8 = 2; pub const WARN: u8 = 3; pub const ERROR: u8 = 4;
const KEEP: i64 = 7 * 86_400_000; const MOST: i64 = 50_000;
struct Line { at: i64, level: u8, source: &'static str, text: String }
static LEVEL: AtomicU8 = AtomicU8::new(INFO); static WAITING: AtomicUsize = AtomicUsize::new(0);
type Pipe = (SyncSender<Line>, Mutex<Option<Receiver<Line>>>);
static PIPE: LazyLock<Pipe> = LazyLock::new(|| { let (a, b) = sync_channel(4000); (a, Mutex::new(Some(b))) });

pub fn wants(level: u8) -> bool { level >= LEVEL.load(Relaxed) }
/// Prints a line, and hands it over to be kept. It never waits, so a flood of lines can't slow the server down.
pub fn put(level: u8, source: &'static str, text: String) {
    if level == ERROR || level == WARN { eprintln!("{text}") } else if level > DEBUG || wants(level) { println!("{text}") } if !wants(level) { return }
    let text = if text.len() > 4000 { text.chars().take(4000).collect() } else { text }; WAITING.fetch_add(1, Relaxed); if PIPE.0.try_send(Line { at: now(), level, source, text }).is_err() { WAITING.fetch_sub(1, Relaxed); }
}
#[macro_export] macro_rules! debug { ($($a:tt)*) => { if $crate::logs::wants($crate::logs::DEBUG) { $crate::logs::put($crate::logs::DEBUG, file!(), format!($($a)*)) } } }
#[macro_export] macro_rules! info { ($($a:tt)*) => { $crate::logs::put($crate::logs::INFO, file!(), format!($($a)*)) } }
#[macro_export] macro_rules! warned { ($($a:tt)*) => { $crate::logs::put($crate::logs::WARN, file!(), format!($($a)*)) } }
#[macro_export] macro_rules! failed { ($($a:tt)*) => { $crate::logs::put($crate::logs::ERROR, file!(), format!($($a)*)) } }

fn name(level: i64) -> &'static str { match level { 0 => "TRACE", 1 => "DEBUG", 2 => "INFO", 3 => "WARN", 4 => "ERROR", 5 => "FATAL", _ => "NOTE" } }
fn show(id: i64, at: i64, level: i64, source: &str, text: &str) -> Value { let t = chrono::DateTime::from_timestamp_millis(at).unwrap_or_default().with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M:%S%.3f").to_string(); json!({"id": id, "at": at, "timestamp": t, "source": source, "message": text, "levelName": name(level), "level": level}) }
pub fn set_level(s: &Value) { LEVEL.store(s["logLevel"].as_u64().filter(|n| *n <= 5).unwrap_or(2) as u8, Relaxed) }
/// Starts keeping lines, including the ones from before this point.
pub fn begin(app: &Arc<App>) -> Res<()> {
    set_level(&app.settings.read().unwrap_or_else(|e| e.into_inner())); let c = table(&app.data)?; let Some(rx) = PIPE.1.lock().unwrap_or_else(|e| e.into_inner()).take() else { return Ok(()) }; let app = Arc::downgrade(app);
    let old = std::panic::take_hook(); std::panic::set_hook(Box::new(move |p| { let why = p.payload().downcast_ref::<&str>().map(|s| s.to_string()).or(p.payload().downcast_ref::<String>().cloned()).unwrap_or_default(); put(ERROR, "crash", format!("Something went wrong inside rustshelf: {why}{}", p.location().map(|l| format!(" ({}:{})", l.file(), l.line())).unwrap_or_default())); old(p) }));
    std::thread::spawn(move || keep(c, rx, app)); Ok(())
}
fn table(dir: &Path) -> Res<Connection> { let c = open(&dir.join("extra.db"), false)?; c.execute_batch("CREATE TABLE IF NOT EXISTS lines(id INTEGER PRIMARY KEY AUTOINCREMENT, at INTEGER NOT NULL, level INTEGER NOT NULL, source TEXT NOT NULL, text TEXT NOT NULL)")?; Ok(c) }
fn keep(mut c: Connection, rx: Receiver<Line>, app: Weak<App>) {
    let mut tidied = 0; while let Ok(first) = rx.recv() {
        // Lines that come together are written together.
        std::thread::sleep(Duration::from_millis(150)); let mut v = vec![first]; while v.len() < 1000 && let Ok(l) = rx.try_recv() { v.push(l) }
        let mut out = vec![]; let r = (|| -> Res<()> { let t = c.transaction()?; { let mut q = t.prepare_cached("INSERT INTO lines(at,level,source,text) VALUES(?1,?2,?3,?4)")?; for l in &v { let s = l.source.rsplit(['/', '\\']).next().unwrap_or(""); q.execute(params![l.at, l.level, s, l.text])?; out.push((l.level, show(t.last_insert_rowid(), l.at, l.level as i64, s, &l.text))) } } t.commit()?; Ok(()) })(); if let Err(e) = r { eprintln!("The log couldn't be kept: {e}") }
        if now() - tidied > 3_600_000 { tidied = now(); let _ = c.execute("DELETE FROM lines WHERE at<?1 OR id<=(SELECT max(id) FROM lines)-?2", [now() - KEEP, MOST]); }
        if let Some(a) = app.upgrade() { for (n, j) in &out { a.sock.log(*n, j) } } WAITING.fetch_sub(v.len(), Relaxed);
    }
}
/// Waits a moment for the last lines to be kept, before the program ends.
pub fn finish() { for _ in 0..40 { if WAITING.load(Relaxed) == 0 { break } std::thread::sleep(Duration::from_millis(50)) } }

pub fn route(app: &Arc<App>, r: &Req, u: &User, m: &str, p: &[&str]) -> Res<Option<Out>> {
    if m != "GET" || !matches!(p, ["logger-data"] | ["rs", "logs"] | ["rs", "logs", "download"]) { return Ok(None) } if !u.admin() { return no(403).map(Some) } let n = |k: &str, d: i64| r.q(k).parse::<i64>().unwrap_or(d); let c = open(&app.data.join("extra.db"), true)?;
    let get = |level: i64, after: i64, before: i64, find: &str, since: i64, most: i64| -> Res<Vec<Value>> { let mut v = c.prepare("SELECT id,at,level,source,text FROM lines WHERE level>=?1 AND id>?2 AND id<?3 AND (?4='' OR instr(lower(text),?4)>0 OR instr(source,?4)>0) AND at>=?5 ORDER BY id DESC LIMIT ?6")?.query_map(params![level, after, before, find, since, most], |r| Ok(show(r.get(0)?, r.get(1)?, r.get(2)?, &r.get::<_, String>(3)?, &r.get::<_, String>(4)?)))?.collect::<Result<Vec<_>, _>>()?; v.reverse(); Ok(v) };
    Ok(Some(match p {
        ["logger-data"] => { let midnight = chrono::Local::now().date_naive().and_hms_opt(0, 0, 0).and_then(|t| t.and_local_timezone(chrono::Local).earliest()).map_or(0, |t| t.timestamp_millis()); Out::json(json!({"currentDailyLogs": get(0, 0, i64::MAX, "", midnight, 5000)?})) }
        ["rs", "logs"] => { let most = n("limit", 200).clamp(1, 1000); let v = get(n("level", 0), n("after", 0), n("before", i64::MAX), &r.q("q").to_lowercase(), 0, most)?; Out::json(json!({"more": v.len() as i64 == most, "lines": v, "level": LEVEL.load(Relaxed)})) }
        _ => { let mut t = String::new(); for l in get(0, 0, i64::MAX, "", 0, MOST)? { t += &format!("{} {:5} [{}] {}\n", l["timestamp"].as_str().unwrap_or(""), l["levelName"].as_str().unwrap_or(""), l["source"].as_str().unwrap_or(""), l["message"].as_str().unwrap_or("").replace(['\r', '\n'], " ")) } Out::text(200, t).with("content-disposition", "attachment; filename=\"rustshelf-log.txt\"") }
    }))
}
