//! Remembers finished pages until something they show has changed, and shrinks what goes over the network.
use crate::{App, api::{Body, Out, R, Req}, auth::User};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use std::{collections::HashMap, hash::{DefaultHasher, Hash, Hasher}, io::{Read, Write}, sync::{Arc, Mutex}};

pub struct Page { gz: Vec<u8>, tag: String, mime: String }
struct Entry { page: Arc<Page>, version: u64, made: i64, used: i64 }
#[derive(Default)] pub struct Cache(Mutex<HashMap<u64, Entry>>);
const ROOM: usize = 12 << 20;

fn gzip(b: &[u8]) -> Vec<u8> { let mut e = GzEncoder::new(Vec::with_capacity(b.len() / 5 + 64), Compression::new(4)); let _ = e.write_all(b); e.finish().unwrap_or_default() }
fn tag(b: &[u8]) -> String { let mut h = DefaultHasher::new(); b.hash(&mut h); format!("W/\"{:x}-{:x}\"", b.len(), h.finish()) }
/// Library pages worth keeping, and whether they depend on what this person has listened to.
fn kind(r: &Req, p: &[&str]) -> Option<bool> {
    let ["libraries", _, what @ ..] = p else { return None }; let q = |k: &str| r.query.get(k).map_or("", String::as_str); let own = q("filter").starts_with("progress") || q("sort").contains("rogress") || r.query.contains_key("include") || q("collapseseries") == "1";
    match what { ["personalized"] => Some(true), ["items" | "series"] => Some(own), ["filterdata" | "stats" | "narrators" | "authors" | "search"] => Some(false), _ => None }
}
pub fn through(app: &App, r: &Req, u: &User, m: &str, p: &[&str], make: impl FnOnce() -> R) -> R {
    let Some(own) = (if m == "GET" { kind(r, p) } else { None }) else { return make() };
    // What someone may see is part of the key, so nobody ever gets a page made for different permissions.
    let key = { let mut h = DefaultHasher::new(); p.hash(&mut h); let mut q: Vec<_> = r.query.iter().filter(|x| x.0 != "token").collect(); q.sort(); q.hash(&mut h); u.kind.hash(&mut h); u.active.hash(&mut h); u.perms.to_string().hash(&mut h); if own { u.id.hash(&mut h); u.extra.to_string().hash(&mut h) } h.finish() };
    let version = app.db.version(own); let now = crate::db::now(); if let Some(e) = app.pages.0.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&key).filter(|e| e.version == version && now - e.made < 300_000) { e.used = now; return Ok(Out { status: 200, headers: vec![], body: Body::Ready(e.page.clone()) }) }
    let o = make()?; let Body::Text(s) = &o.body else { return Ok(o) }; if o.status != 200 || s.len() < 512 { return Ok(o) } let page = Arc::new(Page { gz: gzip(s.as_bytes()), tag: tag(s.as_bytes()), mime: o.headers[0].1.clone() });
    let mut c = app.pages.0.lock().unwrap_or_else(|e| e.into_inner()); c.retain(|_, e| now - e.made < 300_000); c.insert(key, Entry { page: page.clone(), version, made: now, used: now }); let mut size: usize = c.values().map(|e| e.page.gz.len()).sum(); while size > ROOM { let Some(k) = c.iter().min_by_key(|e| e.1.used).map(|e| *e.0) else { break }; size -= c.remove(&k).map_or(0, |e| e.page.gz.len()) } drop(c);
    Ok(Out { status: 200, headers: vec![], body: Body::Ready(page) })
}
/// Last step before sending: skips pages an app already has, and compresses the rest.
pub fn pack(mut o: Out, r: &Req, zip: bool) -> Out {
    let same = |t: &str| r.method == "GET" && r.header("if-none-match") == t;
    match o.body {
        Body::Ready(p) => { let h = |o: Out| o.with("etag", p.tag.clone()).with("cache-control", "private, no-cache").with("vary", "accept-encoding"); if same(&p.tag) { return h(Out::bytes(p.mime.clone(), vec![]).status(304)) } if zip { return h(Out::bytes(p.mime.clone(), p.gz.clone())).with("content-encoding", "gzip") } let mut b = vec![]; let _ = GzDecoder::new(&p.gz[..]).read_to_end(&mut b); h(Out::bytes(p.mime.clone(), b)) }
        Body::Text(ref s) if s.len() >= 1400 && !o.headers.iter().any(|h| h.0 == "set-cookie") => { if r.method == "GET" && o.status == 200 { let t = tag(s.as_bytes()); if same(&t) { let kind = o.headers.iter().find(|h| h.0 == "content-type").map_or(String::new(), |h| h.1.clone()); return Out::bytes(kind, vec![]).status(304).with("etag", t) } o.headers.push(("etag", t)); if !o.headers.iter().any(|h| h.0 == "cache-control") { o.headers.push(("cache-control", "private, no-cache".into())) } } if zip { let b = gzip(s.as_bytes()); o.body = Body::Bytes(b); o = o.with("content-encoding", "gzip").with("vary", "accept-encoding") } o }
        _ => o,
    }
}
