//! The ebook reader, links that share one book, and the library check-up.
use crate::{App, api::{self, Out, Req, no}, auth::{self, User}, db::*, model::{self, Item, Media}, own, scan, text::Xml};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc};

// ---- Reading ebooks ----
const SHOWN: [(&str, &str); 7] = [("jpg", "image/jpeg"), ("jpeg", "image/jpeg"), ("png", "image/png"), ("gif", "image/gif"), ("webp", "image/webp"), ("svg", "image/svg+xml"), ("avif", "image/avif")];
fn picture(n: &str) -> Option<&'static str> { let e = n.rsplit_once('.')?.1.to_lowercase(); SHOWN.iter().find(|x| x.0 == e).map(|x| x.1) }
/// Where a link inside an EPUB points, seen from the file it's in.
fn near(from: &str, to: &str) -> String { let mut v: Vec<&str> = from.split('/').collect(); v.pop(); let to = crate::unescape(to.split('#').next().unwrap_or("")); for s in to.split('/') { match s { ".." => { v.pop(); } "." | "" => {} s => v.push(s) } } v.join("/") }
fn ebook(i: &Item) -> Value { match &i.media { Media::Book(b) => parse(&b.ebook, Value::Null), _ => Value::Null } }
fn read(app: &App, i: &Item, rest: &[&str]) -> Res<Out> {
    let f = ebook(i); let kind = f["metadata"]["ext"].as_str().unwrap_or("").trim_start_matches('.').to_lowercase(); if f.is_null() { return no(404) }
    if rest.is_empty() && kind == "pdf" { return api::ok(json!({"kind": "pdf", "size": f["metadata"]["size"]})) } if !matches!(kind.as_str(), "epub" | "cbz") { return if rest.is_empty() { api::ok(json!({"kind": null})) } else { no(404) } }
    let Some(mut z) = scan::unzip(app, &f) else { return Ok(Out::text(422, "This ebook can't be opened. The file may be damaged.")) };
    if let ["file", p @ ..] = rest { let n = p.join("/"); let t = picture(&n).unwrap_or("text/plain; charset=utf-8"); return match scan::entry(&mut z, &n) { Some(b) => Ok(Out::bytes(t.into(), b).with("cache-control", "private, max-age=3600")), None => no(404) } } if !rest.is_empty() { return no(404) }
    if kind == "cbz" { let mut n: Vec<String> = z.file_names().flatten().map(Into::into).collect::<Vec<String>>().into_iter().filter(|n| picture(n).is_some() && !n.starts_with("__MACOSX") && !n.rsplit('/').next().unwrap_or("").starts_with('.')).collect(); n.sort_by(|a, b| natural(a, b)); n.truncate(5000); return api::ok(json!({"kind": "cbz", "pages": n, "files": n})) }
    let info = (|| { let xml = |b: Vec<u8>| Xml::parse(&String::from_utf8_lossy(&b)); let c = xml(scan::entry(&mut z, "META-INF/container.xml")?)?; let p = c.child("rootfiles")?.child("rootfile")?.attr("full-path")?.to_string(); let x = xml(scan::entry(&mut z, &p)?)?;
        let items: Vec<(&str, String, &str, &str)> = x.child("manifest")?.kids.iter().filter(|k| k.local() == "item").filter_map(|k| Some((k.attr("id")?, near(&p, k.attr("href")?), k.attr("media-type").unwrap_or(""), k.attr("properties").unwrap_or("")))).take(20000).collect(); let by: HashMap<&str, &String> = items.iter().map(|x| (x.0, &x.1)).collect();
        let s = x.child("spine")?; let mut spine = vec![]; for k in s.kids.iter().filter(|k| k.local() == "itemref").take(5000) { let n = k.attr("idref").and_then(|i| by.get(i)).map(|s| s.to_string()).unwrap_or_default(); let size = z.by_name(&n).map(|e| e.size()).unwrap_or(0); spine.push(json!({"path": n, "size": size, "linear": k.attr("linear") != Some("no")})) }
        let nav = items.iter().find(|i| i.3.split(' ').any(|p| p == "nav")).map(|i| &i.1); let ncx = s.attr("toc").and_then(|t| by.get(t).copied()).or(items.iter().find(|i| i.2 == "application/x-dtbncx+xml").map(|i| &i.1)); let mut files: Vec<&String> = items.iter().filter(|i| picture(&i.1).is_some() || i.2.contains("html") || i.2.contains("ncx")).map(|i| &i.1).collect(); files.sort(); files.dedup();
        Some(json!({"kind": "epub", "spine": spine, "nav": nav, "ncx": ncx, "files": files})) })();
    match info { Some(j) => api::ok(j), None => Ok(Out::text(422, "This ebook can't be opened. The file may be damaged.")) }
}

// ---- Links that share one book ----
const DAY: i64 = 86_400_000;
type Share = (String, String, String, i64, i64, i64);
/// A share that still counts: not past its end, with the book still there, and made by somebody who is still in charge.
fn shared(app: &App, slug: &str) -> Res<Option<(Item, i64)>> {
    let x: Option<(String, String, i64)> = app.own.lock().query_row("SELECT item,user,ends FROM share WHERE slug=?1", [slug], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?; let Some((item, user, ends)) = x.filter(|x| x.2 > now()) else { return Ok(None) };
    let c = app.db.read(); if !auth::by_id(&c, &user)?.is_some_and(|u| u.active && u.admin()) { return Ok(None) } let i = model::item(&c, &item)?; Ok(i.filter(|i| i.is_book() && !i.missing).map(|i| (i, ends)))
}
pub fn public(app: &Arc<App>, r: &Req, slug: &str, rest: &[&str]) -> Res<Out> {
    let gone = || Ok(Out::text(404, "This link has ended")); let Some((i, ends)) = shared(app, slug)? else { return gone() };
    match rest {
        [] => { app.own.lock().execute("UPDATE share SET opened=opened+1,last=?2 WHERE slug=?1", params![slug, now()])?; let m = i.metadata(); let t: Vec<Value> = i.tracks(None).iter().map(|t| json!({"startOffset": t["startOffset"], "duration": t["duration"], "type": t["mimeType"]})).collect(); Ok(Out::json(json!({"title": m["title"], "subtitle": m["subtitle"], "author": i.play_author(), "narrators": m["narrators"], "duration": num(i.duration(None)), "chapters": i.chapters(None), "tracks": t, "cover": i.cover().is_some(), "ends": ends})).with("cache-control", "no-store")) }
        ["cover"] => { let q = Req { method: "GET".into(), path: vec!["api".into(), "items".into(), i.id.clone(), "cover".into()], query: HashMap::from([("width".into(), "800".into())]), headers: r.headers.clone(), body: json!({}), ip: r.ip.clone(), files: vec![] }; api::handle(app, &q) }
        ["track", n] => { let t = i.tracks(None); let Some(t) = n.parse::<usize>().ok().and_then(|n| t.get(n)) else { return no(404) }; Ok(api::send(app, t, None)) }
        _ => no(404),
    }
}
/// Forgets links that ended more than a month ago.
pub fn tidy(app: &App) { let _ = app.own.lock().execute("DELETE FROM share WHERE ends<?1", [now() - 30 * DAY]); }

// ---- Check-up ----
fn same(s: &str) -> String { s.to_lowercase().replace("(unabridged)", "").replace("[unabridged]", "").chars().filter(|c| c.is_alphanumeric()).collect() }
/// Lists what may need a look. It never changes or removes anything.
fn checkup(app: &App, lib: &str) -> Res<Value> {
    let c = app.db.read(); let books = model::books_light(&c, "WHERE li.libraryId=?1", &[rusqlite::types::Value::Text(lib.into())])?; let chapters: HashMap<String, i64> = c.prepare("SELECT li.id,CASE WHEN json_valid(b.chapters) THEN json_array_length(b.chapters) ELSE 0 END FROM libraryItems li JOIN books b ON b.id=li.mediaId WHERE li.libraryId=?1")?.query_map([lib], |r| Ok((r.get(0)?, r.get::<_, Option<i64>>(1)?.unwrap_or(0))))?.collect::<Result<_, _>>()?;
    let show = |i: &Item| { let m = i.metadata(); json!({"id": i.id, "title": m["title"], "author": i.play_author(), "narrator": m["narratorName"].as_str().map(String::from).unwrap_or_else(|| match &i.media { Media::Book(b) => model::strings(&b.narrators).join(", "), _ => String::new() }), "path": i.path, "size": i.size, "duration": num(i.duration(None)), "updatedAt": i.updated, "cover": i.cover().is_some(), "chapters": chapters.get(&i.id)}) };
    // Books are the same when they share an ASIN, or a title and its first author.
    let mut up: Vec<usize> = (0..books.len()).collect(); fn root(up: &mut [usize], mut n: usize) -> usize { while up[n] != n { up[n] = up[up[n]]; n = up[n] } n } let mut seen: HashMap<String, usize> = HashMap::new();
    for (n, i) in books.iter().enumerate() { let Media::Book(b) = &i.media else { continue }; let mut keys = vec![]; if let Some(a) = b.asin.as_deref().map(str::trim).filter(|a| a.len() > 5) { keys.push(format!("a{}", a.to_uppercase())) } let t = same(b.title.as_deref().unwrap_or("")); let w = i.play_author().unwrap_or_default(); let w = same(w.split(',').next().unwrap_or("")); if !t.is_empty() && !w.is_empty() { keys.push(format!("t{t}|{w}")) } for k in keys { match seen.get(&k) { Some(&o) => { let (x, y) = (root(&mut up, n), root(&mut up, o)); up[x] = y; } None => { seen.insert(k, n); } } } }
    let mut groups: std::collections::BTreeMap<usize, Vec<usize>> = Default::default(); for n in 0..books.len() { let g = root(&mut up, n); groups.entry(g).or_default().push(n) } let twice: Vec<Value> = groups.values().filter(|g| g.len() > 1).map(|g| json!(g.iter().map(|n| show(&books[*n])).collect::<Vec<_>>())).collect();
    let pods = model::podcasts_light(&c, "WHERE li.libraryId=?1", &[rusqlite::types::Value::Text(lib.into())])?; let all = || books.iter().chain(&pods); let list = |f: &dyn Fn(&&Item) -> bool| all().filter(f).map(show).collect::<Vec<_>>();
    Ok(json!({"total": books.len() + pods.len(), "duplicates": twice, "noChapters": list(&|i| i.is_book() && i.duration(None) > 1800.0 && chapters.get(&i.id).is_none_or(|n| *n == 0)), "noCover": list(&|i| i.cover().is_none()), "missing": list(&|i| i.missing || i.invalid)}))
}

pub fn route(app: &Arc<App>, r: &Req, u: &User, m: &str, p: &[&str]) -> Res<Option<Out>> {
    let ["rs", p @ ..] = p else { return Ok(None) }; macro_rules! admin { () => { if !u.admin() { return no(403).map(Some) } } } let find = |id: &str| -> Res<Option<Item>> { Ok(model::item(&app.db.read(), id)?.filter(|i| u.item_ok(i))) };
    Ok(Some(match (m, p) {
        ("GET", ["read", id, rest @ ..]) => { let Some(i) = find(id)? else { return no(404).map(Some) }; read(app, &i, rest)? }
        ("GET", ["checkup", lib]) => { admin!(); if !u.library_ok(lib) { return no(404).map(Some) } Out::json(checkup(app, lib)?) }
        ("GET", ["shares"]) => { admin!(); let v: Vec<Share> = app.own.lock().prepare("SELECT slug,item,user,made,ends,opened FROM share WHERE ends>?1 ORDER BY made DESC")?.query_map([now()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?.collect::<Result<_, _>>()?; let mut out = vec![]; for (slug, item, user, made, ends, opened) in v { let Some(i) = find(&item)? else { continue }; let by = auth::by_id(&app.db.read(), &user)?.map(|u| u.username); out.push(json!({"slug": slug, "item": item, "title": i.play_title(None), "author": i.play_author(), "by": by, "made": made, "ends": ends, "opened": opened})) } Out::json(json!({"shares": out, "address": app.own.get("address")})) }
        ("POST", ["shares"]) => {
            admin!(); let Some(i) = find(r.body["item"].as_str().unwrap_or(""))?.filter(Item::is_book) else { return no(404).map(Some) }; if i.tracks(None).is_empty() { return Ok(Some(Out::text(400, "There's no audio in this book"))) } let days = match &r.body["days"] { Value::Null => 7, v => match v.as_i64() { Some(n @ 1..=365) => n, _ => return Ok(Some(Out::text(400, "A link can last from 1 to 365 days"))) } };
            let slug = own::token(); let ends = now() + days * DAY; app.own.lock().execute("INSERT INTO share(slug,item,user,made,ends,opened) VALUES(?1,?2,?3,?4,?5,0)", params![slug, i.id, u.id, now(), ends])?; let base = app.own.get("address"); Out::json(json!({"slug": slug, "path": format!("/share/{slug}"), "url": if base.is_empty() { Value::Null } else { json!(format!("{base}/share/{slug}")) }, "ends": ends}))
        }
        ("DELETE", ["shares", s]) => { admin!(); no(if app.own.lock().execute("DELETE FROM share WHERE slug=?1", [s])? == 0 { 404 } else { 200 })? }
        _ => return Ok(None),
    }))
}
#[cfg(test)] mod tests { use super::*; #[test] fn paths() { assert_eq!(near("OEBPS/text/a.xhtml", "../img/b%20c.png#x"), "OEBPS/img/b c.png"); assert_eq!(near("a.opf", "../../../etc/passwd"), "etc/passwd"); assert_eq!(same("The Hobbit (Unabridged)"), "thehobbit"); } }
