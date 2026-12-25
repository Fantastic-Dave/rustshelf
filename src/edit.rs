//! Changes to the library that several parts share: authors, series, tidying up, and telling apps about it.
use crate::{App, db::*, model::{self, Item, S}, text};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

pub fn id() -> String { uuid::Uuid::new_v4().to_string() }
pub type Links = Vec<(String, Option<String>)>;

/// Finds an author by name, or adds one. `loose` ignores upper and lower case.
pub fn author(c: &Connection, lib: &str, name: &str, loose: bool) -> rusqlite::Result<(String, bool)> {
    let known = c.prepare_cached(if loose { "SELECT id FROM authors WHERE libraryId=?1 AND fold(name)=fold(?2) ORDER BY name=?2 DESC LIMIT 1" } else { "SELECT id FROM authors WHERE libraryId=?1 AND name=?2 LIMIT 1" })?.query_row([lib, name], |r| r.get(0)).optional()?;
    if let Some(i) = known { return Ok((i, false)) } let (i, t) = (id(), date_text(now()));
    c.execute("INSERT INTO authors(id,name,lastFirst,libraryId,createdAt,updatedAt) VALUES(?1,?2,?3,?4,?5,?5)", params![i, name, text::last_first(name), lib, t])?; Ok((i, true))
}
pub fn series(c: &Connection, app: &App, lib: &str, name: &str, loose: bool) -> rusqlite::Result<String> {
    let known = c.prepare_cached(if loose { "SELECT id FROM series WHERE libraryId=?1 AND fold(name)=fold(?2) ORDER BY name=?2 DESC LIMIT 1" } else { "SELECT id FROM series WHERE libraryId=?1 AND name=?2 LIMIT 1" })?.query_row([lib, name], |r| r.get(0)).optional()?;
    if let Some(i) = known { return Ok(i) } let (i, t) = (id(), date_text(now()));
    c.execute("INSERT INTO series(id,name,nameIgnorePrefix,libraryId,createdAt,updatedAt) VALUES(?1,?2,?3,?4,?5,?5)", params![i, name, app.px().split(name).0, lib, t])?; Ok(i)
}
#[derive(Default)] pub struct Changed { pub any: bool, pub authors_gone: Vec<String>, pub series_gone: Vec<String>, pub authors_new: Vec<String> }
/// Makes a book's authors match a list, keeping links that are already right.
pub fn set_authors(c: &Connection, lib: &str, book: &str, want: &[String], loose: bool, out: &mut Changed) -> rusqlite::Result<()> {
    let same = |a: &str, b: &str| if loose { a.to_lowercase() == b.to_lowercase() } else { a == b };
    let have: Vec<(String, String)> = c.prepare_cached("SELECT a.id,a.name FROM bookAuthors x JOIN authors a ON a.id=x.authorId WHERE x.bookId=?1")?.query_map([book], |r| Ok((r.get(0)?, r.get::<_, S>(1)?.unwrap_or_default())))?.collect::<Result<_, _>>()?; let t = now();
    for (k, n) in want.iter().enumerate() { if have.iter().any(|h| same(&h.1, n)) { continue } let (a, new) = author(c, lib, n, loose)?; if c.execute("INSERT OR IGNORE INTO bookAuthors(id,createdAt,bookId,authorId) VALUES(?1,?2,?3,?4)", params![id(), date_text(t + k as i64), book, a])? > 0 { out.any = true } if new { out.authors_new.push(a) } }
    for (a, n) in have { if !want.iter().any(|w| same(w, &n)) { c.execute("DELETE FROM bookAuthors WHERE bookId=?1 AND authorId=?2", [book, &a])?; out.any = true; out.authors_gone.push(a) } } Ok(())
}
/// The same for series. `keep` leaves a stored number alone when the list has none.
pub fn set_series(c: &Connection, app: &App, lib: &str, book: &str, want: &Links, loose: bool, keep: bool, out: &mut Changed) -> rusqlite::Result<()> {
    let same = |a: &str, b: &str| if loose { a.to_lowercase() == b.to_lowercase() } else { a == b };
    let have: Vec<(String, String, String, S)> = c.prepare_cached("SELECT s.id,s.name,x.id,x.sequence FROM bookSeries x JOIN series s ON s.id=x.seriesId WHERE x.bookId=?1")?.query_map([book], |r| Ok((r.get(0)?, r.get::<_, S>(1)?.unwrap_or_default(), r.get(2)?, r.get(3)?)))?.collect::<Result<_, _>>()?; let t = now();
    for (k, (n, seq)) in want.iter().enumerate() {
        if let Some(h) = have.iter().find(|h| same(&h.1, n)) { if h.3 != *seq && !(keep && seq.as_deref().unwrap_or("").is_empty()) { c.execute("UPDATE bookSeries SET sequence=?2 WHERE id=?1", params![h.2, seq])?; out.any = true } continue }
        let s = series(c, app, lib, n, loose)?; if c.execute("INSERT OR IGNORE INTO bookSeries(id,sequence,createdAt,bookId,seriesId) VALUES(?1,?2,?3,?4,?5)", params![id(), seq, date_text(t + k as i64), book, s])? > 0 { out.any = true }
    }
    for h in have { if !want.iter().any(|w| same(&w.0, &h.1)) { c.execute("DELETE FROM bookSeries WHERE id=?1", [h.2])?; out.any = true; out.series_gone.push(h.0) } } Ok(())
}
/// Removes authors and series left with no books. An author with a photo or description is kept.
pub fn tidy(app: &App, ch: &Changed) -> Res<()> {
    let mut gone = vec![];
    { let c = app.db.write();
      for a in &ch.authors_gone { let lib: Option<S> = c.query_row("DELETE FROM authors WHERE id=?1 AND ifnull(asin,'')='' AND ifnull(description,'')='' AND ifnull(imagePath,'')='' AND NOT EXISTS(SELECT 1 FROM bookAuthors WHERE authorId=?1) RETURNING libraryId", [a], |r| r.get(0)).optional()?; if let Some(l) = lib { gone.push(("author_removed", a.clone(), l)) } }
      for s in &ch.series_gone { let lib: Option<S> = c.query_row("DELETE FROM series WHERE id=?1 AND NOT EXISTS(SELECT 1 FROM bookSeries WHERE seriesId=?1) RETURNING libraryId", [s], |r| r.get(0)).optional()?; if let Some(l) = lib { gone.push(("series_removed", s.clone(), l)) } } }
    for (e, i, l) in gone { let l = l.unwrap_or_default(); app.sock.library(&l, e, &json!({"id": i, "libraryId": l})) }
    for a in &ch.authors_new { let c = app.db.read(); if let Some((j, l)) = c.query_row("SELECT id,asin,name,description,imagePath,libraryId,createdAt,updatedAt FROM authors WHERE id=?1", [a], |r| Ok((crate::query::Ctx::author_json(r)?, r.get::<_, S>(5)?))).optional()? { app.sock.library(&l.unwrap_or_default(), "author_added", &j) } }
    Ok(())
}
pub fn touch(c: &Connection, item: &str) -> rusqlite::Result<usize> { c.execute("UPDATE libraryItems SET updatedAt=?2 WHERE id=?1", [item, &date_text(now())]) }
/// Loads an item again and tells every app that may see it.
pub fn announce(app: &App, event: &str, id: &str) -> Res<Option<Item>> { let i = model::item(&app.db.read(), id)?; if let Some(i) = &i { app.sock.item(event, i, &i.expanded(&app.px())) } Ok(i) }
/// The same for many at once, ten at a time so a big scan doesn't flood anyone.
pub fn announce_many(app: &App, event: &str, ids: &[String]) -> Res<()> { for part in ids.chunks(10) { let v: Vec<Item> = { let c = app.db.read(); part.iter().filter_map(|i| model::item(&c, i).transpose()).collect::<Result<_, _>>()? }; app.sock.items(event, &v, &app.px()) } Ok(()) }

/// Removes an item and what belongs to it. Listening history stays.
pub fn remove_item(app: &App, i: &Item, files: bool) -> Res<()> {
    let mut ch = Changed::default(); let mut media = vec![];
    match &i.media { model::Media::Book(b) => { media.push(b.id.clone()); ch.authors_gone = b.authors.iter().map(|a| a.0.clone()).collect(); ch.series_gone = b.series.iter().map(|s| s.id.clone()).collect() } model::Media::Podcast(p) => media.extend(p.episodes.iter().map(|e| e.id.clone())) }
    { let mut c = app.db.write(); let t = c.transaction()?; forget_media(&t, &media)?; for s in ["DELETE FROM mediaItemShares WHERE mediaItemId=?1", if i.is_book() { "DELETE FROM books WHERE id=?1" } else { "DELETE FROM podcasts WHERE id=?1" }] { t.execute(s, [i.media_id()])?; } t.execute("DELETE FROM feeds WHERE entityId=?1", [&i.id])?; t.execute("DELETE FROM libraryItems WHERE id=?1", [&i.id])?; t.commit()? }
    app.art.forget("item", &i.id); app.sock.library(&i.library_id, "item_removed", &json!({"id": i.id, "libraryId": i.library_id}));
    if files { let p = app.path(&i.path); let r = if p.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) }; if let Err(e) = r { crate::failed!("Couldn't delete {}: {e}", p.display()) } } tidy(app, &ch)
}
/// Drops saved positions and list entries for books or episodes that are gone.
pub fn forget_media(c: &Connection, media: &[String]) -> rusqlite::Result<()> { for m in media { for t in ["mediaProgresses", "playlistMediaItems"] { c.execute(&format!("DELETE FROM {t} WHERE mediaItemId=?1"), [m])?; } } if !media.is_empty() { c.execute("DELETE FROM playlists WHERE NOT EXISTS(SELECT 1 FROM playlistMediaItems p WHERE p.playlistId=playlists.id)", [])?; } Ok(()) }

// ---- Tasks shown in apps while something runs ----
pub fn task_start(app: &App, action: &str, title: &str, key: &str, subs: Value, data: Value, admin: bool) -> String {
    let i = id(); let t = json!({"id": i, "action": action, "data": data, "title": title, "titleKey": key, "titleSubs": subs, "description": null, "descriptionKey": null, "descriptionSubs": null, "error": null, "errorKey": null, "errorSubs": null, "showSuccess": true, "isFailed": false, "isFinished": false, "startedAt": now(), "finishedAt": null});
    send(app, "task_started", &t, admin); app.tasks.lock().unwrap_or_else(|e| e.into_inner()).push((admin, t)); i
}
pub fn task_end(app: &App, id: &str, error: Option<String>, data: Value) {
    let t = { let mut v = app.tasks.lock().unwrap_or_else(|e| e.into_inner()); v.iter().position(|t| t.1["id"] == id).map(|k| v.remove(k)) };
    if let Some((admin, mut t)) = t { t["isFinished"] = json!(true); t["finishedAt"] = json!(now()); if let Some(e) = error { t["isFailed"] = json!(true); t["error"] = json!(e) } if let (Some(a), Some(b)) = (t["data"].as_object_mut(), data.as_object()) { a.extend(b.clone()) } send(app, "task_finished", &t, admin) }
}
fn send(app: &App, event: &str, t: &Value, admin: bool) { if admin { app.sock.admins(event, t) } else { app.sock.library(t["data"]["libraryId"].as_str().unwrap_or(""), event, t) } }
