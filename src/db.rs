//! Opens the SQLite files, adds the text functions the queries need, and handles dates and numbers.
use rusqlite::{Connection, OpenFlags, functions::FunctionFlags, types::Value as Sql};
use serde_json::{Value, json};
use std::{ops::{Deref, DerefMut}, path::{Path, PathBuf}, sync::{Arc, Condvar, Mutex, MutexGuard, atomic::{AtomicU8, AtomicU64, Ordering::{Relaxed, SeqCst}}}};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

pub type Res<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub fn unaccent(s: &str) -> String { if s.is_ascii() { s.to_string() } else { s.nfd().filter(|c| !is_combining_mark(*c)).collect() } }

/// SQL LIKE that ignores case in every alphabet, not only in plain ASCII.
fn like(p: &[char], t: &[char]) -> bool {
    let (mut i, mut j, mut star, mut mark) = (0, 0, usize::MAX, 0);
    while j < t.len() {
        if i < p.len() && p[i] == '%' { star = i; mark = j; i += 1 }
        else if i < p.len() && (p[i] == '_' || p[i] == t[j]) { i += 1; j += 1 }
        else if star != usize::MAX { i = star + 1; mark += 1; j = mark }
        else { return false }
    }
    p[i..].iter().all(|c| *c == '%')
}
pub fn matches(p: &str, t: &str) -> bool { like(&fold(p), &fold(t)) }
fn fold(s: &str) -> Vec<char> { s.chars().flat_map(char::to_lowercase).collect() }

fn prepare(c: &Connection) -> rusqlite::Result<()> {
    let f = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    c.create_scalar_function("unaccent", 1, f, |x| Ok(x.get::<Option<String>>(0)?.map(|s| unaccent(&s))))?;
    c.create_scalar_function("fold", 1, f, |x| Ok(x.get::<Option<String>>(0)?.map(|s| s.to_lowercase())))?;
    c.create_scalar_function("like", 2, f, |x| {
        let text = |i: usize| -> rusqlite::Result<Option<String>> { Ok(match x.get::<Sql>(i)? { Sql::Null | Sql::Blob(_) => None, Sql::Text(s) => Some(s), Sql::Integer(n) => Some(n.to_string()), Sql::Real(n) => Some(n.to_string()) }) };
        Ok(match (text(0)?, text(1)?) { (Some(p), Some(t)) => Some(like(&fold(&p), &fold(&t))), _ => None })
    })?;
    c.set_prepared_statement_cache_capacity(64);
    Ok(())
}

pub fn open(path: &Path, read_only: bool) -> rusqlite::Result<Connection> {
    let c = if read_only { Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)? } else { Connection::open(path)? };
    c.busy_timeout(std::time::Duration::from_secs(10))?;
    if !read_only { c.pragma_update(None, "journal_mode", "WAL")?; c.pragma_update(None, "synchronous", "NORMAL")?; c.pragma_update(None, "foreign_keys", "ON")? }
    c.pragma_update(None, "cache_size", -2000)?;
    c.pragma_update(None, "temp_store", "MEMORY")?;
    prepare(&c)?;
    Ok(c)
}

/// One writer and a few readers, so a slow page load never blocks saving progress.
pub struct Db { pub path: PathBuf, touched: Arc<AtomicU8>, seen: [AtomicU64; 2], writer: Mutex<Connection>, readers: Mutex<Vec<Connection>>, free: Condvar }
pub struct Reader<'a> { db: &'a Db, c: Option<Connection> }
impl Deref for Reader<'_> { type Target = Connection; fn deref(&self) -> &Connection { self.c.as_ref().unwrap() } }
impl DerefMut for Reader<'_> { fn deref_mut(&mut self) -> &mut Connection { self.c.as_mut().unwrap() } }
impl Drop for Reader<'_> { fn drop(&mut self) { self.db.readers.lock().unwrap_or_else(|e| e.into_inner()).push(self.c.take().unwrap()); self.db.free.notify_one() } }
/// Holds the only connection that may write. Letting go of it announces what changed.
pub struct Writer<'a> { db: &'a Db, c: MutexGuard<'a, Connection> }
impl Writer<'_> { pub fn all(&self) { self.db.touched.store(3, Relaxed) } }
impl Deref for Writer<'_> { type Target = Connection; fn deref(&self) -> &Connection { &self.c } }
impl DerefMut for Writer<'_> { fn deref_mut(&mut self) -> &mut Connection { &mut self.c } }
impl Drop for Writer<'_> { fn drop(&mut self) { let t = self.db.touched.swap(0, Relaxed); for k in 0..2 { if t >> k & 1 == 1 { self.db.seen[k].fetch_add(1, SeqCst); } } } }
impl Db {
    pub fn new(path: PathBuf, readers: usize) -> rusqlite::Result<Self> {
        let mut writer = open(&path, false)?; let touched = Arc::new(AtomicU8::new(0)); let t = touched.clone();
        // Notes which kind of data changed, so remembered pages are only dropped when they have to be.
        writer.update_hook(Some(move |_, _: &str, table: &str, _| { t.fetch_or(match table { "mediaProgresses" | "playlists" | "playlistMediaItems" => 2, "playbackSessions" | "devices" | "sessions" | "users" | "apiKeys" => 0, _ => 1 }, Relaxed); }))?;
        let readers = (0..readers).map(|_| open(&path, true)).collect::<Result<_, _>>()?;
        Ok(Db { path, touched, seen: Default::default(), writer: Mutex::new(writer), readers: Mutex::new(readers), free: Condvar::new() })
    }
    pub fn read(&self) -> Reader<'_> {
        let mut r = self.readers.lock().unwrap_or_else(|e| e.into_inner());
        loop { if let Some(c) = r.pop() { return Reader { db: self, c: Some(c) } } r = self.free.wait(r).unwrap_or_else(|e| e.into_inner()) }
    }
    pub fn write(&self) -> Writer<'_> { Writer { db: self, c: self.writer.lock().unwrap_or_else(|e| e.into_inner()) } }
    /// Goes up when library data changes. With `own`, also when anyone's progress or playlists do.
    pub fn version(&self, own: bool) -> u64 { self.seen[0].load(SeqCst) + if own { self.seen[1].load(SeqCst) } else { 0 } }
}

pub fn now() -> i64 { chrono::Utc::now().timestamp_millis() }
/// Dates are stored the way Audiobookshelf stores them: `2026-12-24 05:29:58.366 +00:00`.
pub fn date_text(ms: i64) -> String { chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default().format("%Y-%m-%d %H:%M:%S%.3f +00:00").to_string() }
pub fn parse_date(s: &str) -> Option<i64> {
    let s = s.trim();
    chrono::DateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f %:z").or_else(|_| chrono::DateTime::parse_from_rfc3339(s)).map(|d| d.timestamp_millis()).ok()
        .or_else(|| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f").ok().map(|d| d.and_utc().timestamp_millis()))
}
pub fn ms(v: Sql) -> Option<i64> { match v { Sql::Text(s) => parse_date(&s), Sql::Integer(n) => Some(n), Sql::Real(n) => Some(n as i64), _ => None } }
/// A date sent by an app, as a number of milliseconds or as text.
pub fn json_date(v: &Value) -> Option<i64> { v.as_f64().map(|n| n as i64).or_else(|| v.as_str().and_then(parse_date)) }

/// Whole numbers go out as `120`, not `120.0`, because strict apps care.
pub fn num(f: f64) -> Value { if f.fract() == 0.0 && f.abs() < 9e15 { json!(f as i64) } else { json!(f) } }
pub fn numo(f: Option<f64>) -> Value { f.map_or(Value::Null, num) }
/// JSON columns hold text. Anything missing or broken becomes the fallback.
pub fn parse(s: &Option<String>, or: Value) -> Value { s.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()).filter(|v| !v.is_null()).unwrap_or(or) }
pub fn js_num(v: &Value) -> Option<f64> { v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())).filter(|n: &f64| n.is_finite()) }
pub fn truthy(v: &Value) -> bool { match v { Value::Null => false, Value::Bool(b) => *b, Value::Number(n) => n.as_f64() != Some(0.0), Value::String(s) => !s.is_empty(), _ => true } }

/// Sorts names the way people expect: "Item 9" before "Item 10", and É next to E.
pub fn natural(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    let key = |s: &str| unaccent(s).to_lowercase().chars().collect::<Vec<_>>();
    let class = |c: char| if c.is_whitespace() { 0 } else if c.is_numeric() { 2 } else if c.is_alphabetic() { 3 } else { 1 };
    let (a, b) = (key(a), key(b)); let (mut i, mut j) = (0, 0);
    loop {
        match (a.get(i), b.get(j)) {
            (None, None) => return Equal, (None, _) => return Less, (_, None) => return Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let run = |v: &[char], mut k: usize| { while v.get(k) == Some(&'0') { k += 1 } let s = k; while v.get(k).is_some_and(char::is_ascii_digit) { k += 1 } (s, k) };
                let ((s, e), (t, f)) = (run(&a, i), run(&b, j));
                match (e - s).cmp(&(f - t)).then_with(|| a[s..e].cmp(&b[t..f])) { Equal => { i = e; j = f } o => return o }
            }
            (Some(x), Some(y)) => match class(*x).cmp(&class(*y)).then(x.cmp(y)) { Equal => { i += 1; j += 1 } o => return o },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn order() { let mut v = vec!["Item 10", "Item 9", "Élan", "Ebb", "Zed", "10", "9.5", "9"]; v.sort_by(|a, b| natural(a, b)); assert_eq!(v, ["9", "9.5", "10", "Ebb", "Élan", "Item 9", "Item 10", "Zed"]) }
    #[test] fn dates() { let s = "2026-12-24 05:29:58.366 +00:00"; assert_eq!(date_text(parse_date(s).unwrap()), s) }
    #[test] fn likes() { let l = |p: &str, t: &str| like(&fold(p), &fold(t)); assert!(l("%ÉL%", "the élan") && l("a_c", "ABC") && !l("a%d", "abc") && l("%", "")) }
}
