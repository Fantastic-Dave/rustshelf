//! A year of listening, for one person or for the whole server, in the shape Audiobookshelf's apps expect.
use crate::{App, api::{self, Out, Req, no}, auth::User, db::*};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc};

pub fn route(app: &Arc<App>, _: &Req, u: &User, m: &str, p: &[&str]) -> Res<Option<Out>> {
    let (all, year) = match (m, p) { ("GET", ["me", "stats", "year", y]) => (false, y), ("GET", ["stats", "year", y]) => (true, y), _ => return Ok(None) };
    if all && !u.admin() { return no(403).map(Some) }
    let Some(y) = year.parse::<i64>().ok().filter(|y| (2000..=9999).contains(y)) else { return Ok(Some(Out::text(400, "Invalid year"))) };
    let c = app.db.read(); api::ok(if all { server(&c, y)? } else { person(&c, &u.id, y)? }).map(Some)
}

/// Seconds added up under names, in the order the names first came up.
#[derive(Default)] struct Sums { at: HashMap<String, usize>, v: Vec<(String, f64)> }
impl Sums {
    fn add(&mut self, name: &str, t: f64) { if let Some(i) = self.at.get(name) { self.v[*i].1 += t } else { self.at.insert(name.into(), self.v.len()); self.v.push((name.into(), t)) } }
    fn best(&self, n: usize, key: &str) -> Vec<Value> { let mut v: Vec<_> = self.v.iter().map(|(n, t)| (n, t.round())).collect(); v.sort_by(|a, b| b.1.total_cmp(&a.1)); v.iter().take(n).map(|(n, t)| json!({key: n, "time": num(*t)})).collect() }
}
#[derive(Default)] struct Heard { sessions: i64, all: f64, books: f64, authors: Sums, narrators: Sums, genres: Sums, titles: Sums, months: [f64; 12] }
/// Goes through a year's sessions once. Podcasts only count towards the authors and genres of the whole server, as in Audiobookshelf.
fn heard(c: &Connection, user: Option<&str>, y: i64) -> rusqlite::Result<Heard> {
    let mut h = Heard::default(); let (from, to) = span(y);
    let mut q = c.prepare_cached("SELECT ifnull(timeListening,0),mediaItemType,mediaMetadata,displayTitle,CAST(strftime('%m',createdAt,'localtime') AS INTEGER) FROM playbackSessions WHERE createdAt>=?1 AND createdAt<?2 AND (?3 IS NULL OR userId=?3)")?; let mut rows = q.query(params![from, to, user])?;
    while let Some(r) = rows.next()? {
        let t: f64 = r.get(0)?; let book = r.get::<_, Option<String>>(1)?.as_deref() == Some("book"); h.sessions += 1; h.all += t; if let Some(n) = r.get::<_, Option<i64>>(4)?.filter(|n| (1..=12).contains(n)) { h.months[n as usize - 1] += t }
        if book { h.books += t; if let Some(d) = r.get::<_, Option<String>>(3)?.filter(|d| !d.is_empty()) { h.titles.add(&d, t) } } else if user.is_some() { continue }
        let m = parse(&r.get(2)?, Value::Null); let list = |k: &str| m[k].as_array().cloned().unwrap_or_default();
        for a in list("authors") { if let Some(n) = a["name"].as_str() { h.authors.add(n, t) } } for n in list("narrators") { if let Some(n) = n.as_str() { h.narrators.add(n, t) } }
        for g in list("genres") { if let Some(g) = g.as_str().filter(|g| { let l = g.to_lowercase(); !l.is_empty() && !l.contains("audiobook") && !l.contains("audio book") }) { h.genres.add(g, t) } }
    }
    Ok(h)
}
fn span(y: i64) -> (String, String) { (format!("{y}-01-01"), format!("{}-01-01", y + 1)) }

fn person(c: &Connection, user: &str, y: i64) -> rusqlite::Result<Value> {
    let h = heard(c, Some(user), y)?; let (from, to) = span(y); let (mut done, mut count, mut long, mut far) = (vec![], 0, Value::Null, 0.0);
    let mut q = c.prepare_cached("SELECT b.id,b.title,ifnull(p.duration,0),p.finishedAt,li.id,ifnull(b.coverPath,'')<>'' FROM mediaProgresses p JOIN books b ON b.id=p.mediaItemId JOIN libraryItems li ON li.mediaId=b.id WHERE p.userId=?1 AND p.mediaItemType='book' AND p.finishedAt>=?2 AND p.finishedAt<?3 ORDER BY p.finishedAt DESC")?; let mut rows = q.query(params![user, from, to])?;
    while let Some(r) = rows.next()? { count += 1; let (d, item): (f64, String) = (r.get(2)?, r.get(4)?); if r.get(5)? && done.len() < 5 { done.push(item) } if d > far { far = d; long = json!({"id": r.get::<_, String>(0)?, "title": r.get::<_, Option<String>>(1)?, "duration": num(d.round()), "finishedAt": ms(r.get(3)?).map(|t| date_iso(t))}) } }
    // The most listened to come first, so a picture with room for a few covers shows the ones that matter.
    let covers: Vec<String> = c.prepare_cached("SELECT li.id FROM playbackSessions s JOIN books b ON b.id=s.mediaItemId JOIN libraryItems li ON li.mediaId=b.id WHERE s.userId=?1 AND s.createdAt>=?2 AND s.createdAt<?3 AND ifnull(b.coverPath,'')<>'' GROUP BY li.id ORDER BY sum(s.timeListening) DESC LIMIT 30")?.query_map(params![user, from, to], |r| r.get(0))?.collect::<Result<_, _>>()?;
    let month = (0..12).filter(|i| h.months[*i] > 0.0).max_by(|a, b| h.months[*a].total_cmp(&h.months[*b]).then(b.cmp(a))).map(|i| json!({"month": i, "time": num(h.months[i].round())}));
    Ok(json!({"totalListeningSessions": h.sessions, "totalListeningTime": num(h.all.round()), "totalBookListeningTime": num(h.books.round()), "totalPodcastListeningTime": num((h.all - h.books).round()), "topAuthors": h.authors.best(3, "name"), "topGenres": h.genres.best(3, "genre"),
        "mostListenedNarrator": h.narrators.best(1, "name").pop(), "mostListenedMonth": month, "numBooksFinished": count, "numBooksListened": h.titles.v.len(), "longestAudiobookFinished": long, "booksWithCovers": covers.iter().filter(|x| !done.contains(x)).take(25).collect::<Vec<_>>(), "finishedBooksWithCovers": done}))
}
fn server(c: &Connection, y: i64) -> rusqlite::Result<Value> {
    let h = heard(c, None, y)?; let (from, to) = span(y); let when = params![from, to];
    let (added, size, dur) = c.query_row("SELECT count(*),sum(li.size),sum(b.duration) FROM books b JOIN libraryItems li ON li.mediaId=b.id WHERE b.createdAt>=?1 AND b.createdAt<?2", when, three)?; let (all, asize, adur) = c.query_row("SELECT count(*),sum(li.size),sum(b.duration) FROM libraryItems li JOIN books b ON b.id=li.mediaId WHERE li.mediaType='book' AND li.createdAt<?1", [&to], three)?;
    let authors: i64 = c.query_row("SELECT count(*) FROM authors WHERE createdAt>=?1 AND createdAt<?2", when, |r| r.get(0))?; let covers: Vec<String> = c.prepare_cached("SELECT li.id FROM books b JOIN libraryItems li ON li.mediaId=b.id WHERE b.createdAt>=?1 AND b.createdAt<?2 AND ifnull(b.coverPath,'')<>'' ORDER BY b.createdAt DESC LIMIT 25")?.query_map(when, |r| r.get(0))?.collect::<Result<_, _>>()?;
    Ok(json!({"numListeningSessions": h.sessions, "numBooksAdded": added, "numAuthorsAdded": authors, "totalBooksAddedSize": num(size), "totalBooksAddedDuration": num(dur.round()), "booksAddedWithCovers": covers, "totalBooksSize": num(asize), "totalBooksDuration": num(adur), "totalListeningTime": num(h.all), "numBooks": all, "topAuthors": h.authors.best(3, "name"), "topNarrators": h.narrators.best(3, "name"), "topGenres": h.genres.best(3, "genre")}))
}
fn three(r: &rusqlite::Row) -> rusqlite::Result<(i64, f64, f64)> { Ok((r.get(0)?, r.get::<_, Option<f64>>(1)?.unwrap_or(0.0), r.get::<_, Option<f64>>(2)?.unwrap_or(0.0))) }
fn date_iso(t: i64) -> String { chrono::DateTime::from_timestamp_millis(t).unwrap_or_default().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string() }
