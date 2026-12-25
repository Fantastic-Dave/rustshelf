//! Library pages: filtering, sorting, home shelves, series, authors and search.
use crate::{auth::User, db::*, model::*, play};
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::{Connection, params_from_iter, types::Value as Sql};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

const SIXTY_DAYS: i64 = 60 * 24 * 3600 * 1000;
pub struct Library { pub id: String, pub book: bool, pub settings: Value, pub json: Value }
pub struct Ctx<'a> { pub c: &'a Connection, pub user: &'a User, pub px: &'a Prefixes, pub ignore_prefix: bool }
type R<T> = rusqlite::Result<T>;

/// Collects the pieces of a query. `p` hands out numbered parameters, so user text never enters the SQL.
#[derive(Default, Clone)]
struct Q { join: String, cond: Vec<String>, p: Vec<Sql> }
impl Q {
    fn p(&mut self, v: impl Into<Sql>) -> String { self.p.push(v.into()); format!("?{}", self.p.len()) }
    fn and(&mut self, s: impl Into<String>) { self.cond.push(s.into()) }
    fn tail(&self) -> String { format!("{} WHERE {}", self.join, if self.cond.is_empty() { "1".into() } else { self.cond.join(" AND ") }) }
    fn library(&mut self, id: &str) { let l = self.p(id.to_string()); self.and(format!("li.libraryId={l}")) }
    fn count(&self, c: &Connection, table: &str) -> R<i64> {
        let from = if table == "e" { "podcastEpisodes e JOIN podcasts p ON p.id=e.podcastId JOIN libraryItems li ON li.mediaId=p.id AND li.mediaType='podcast'" } else if table == "b" { "books b JOIN libraryItems li ON li.mediaId=b.id AND li.mediaType='book'" } else { "podcasts p JOIN libraryItems li ON li.mediaId=p.id AND li.mediaType='podcast'" };
        c.prepare_cached(&format!("SELECT count(DISTINCT {table}.id) FROM {from} {}", self.tail()))?.query_row(params_from_iter(&self.p), |r| r.get(0))
    }
    /// Keeps out anything this user isn't allowed to see.
    fn perms(&mut self, u: &User, t: &str) {
        if !u.can("accessExplicitContent") { self.and(format!("{t}.explicit=0")) }
        if u.perms["accessAllTags"] == true { return }
        let (tags, deny) = (u.tags(), u.perms["selectedTagsNotAccessible"] == true);
        if tags.is_empty() { if !deny { self.and("0") } return }
        let l = self.p(json!(tags).to_string());
        self.and(format!("{} EXISTS(SELECT 1 FROM json_each({t}.tags) x WHERE x.value IN (SELECT value FROM json_each({l})))", if deny { "NOT" } else { "" }));
    }
    fn restricted(u: &User) -> bool { !u.can("accessExplicitContent") || (u.perms["accessAllTags"] != true && !(u.tags().is_empty() && u.perms["selectedTagsNotAccessible"] == true)) }
    fn progress(&mut self, u: &User, media: &str, extra: &str) { let id = self.p(u.id.clone()); self.join += &format!(" LEFT JOIN mediaProgresses mp ON mp.mediaItemId={media} AND mp.userId={id}{extra}") }
}
fn page(limit: i64, offset: i64) -> String { if limit > 0 { format!(" LIMIT {limit} OFFSET {offset}") } else { String::new() } }
fn urldecode(s: &str) -> String { crate::unescape(s) }
pub fn split_filter(f: &str) -> (String, String) {
    match f.split_once('.') { Some((g, v)) => (g.to_string(), STANDARD.decode(urldecode(v).trim_end_matches('=').to_string() + ["", "", "==", "="][urldecode(v).trim_end_matches('=').len() % 4]).ok().map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default()), None => (f.to_string(), String::new()) }
}

#[derive(Default)]
pub struct Page<'a> { pub group: &'a str, pub value: &'a str, pub sort: &'a str, pub desc: bool, pub collapse: bool, pub limit: i64, pub offset: i64, pub home: bool }

fn book_filter(q: &mut Q, u: &User, f: &Page) {
    let v = f.value;
    match f.group {
        "" => {}
        "progress" => {
            q.progress(u, "b.id", if f.home { " AND mp.hideFromContinueListening=0" } else { "" });
            let ebook_only = "json_array_length(b.audioFiles)=0";
            match v {
                "not-finished" => q.and("(mp.isFinished IS NULL OR mp.isFinished=0)"), "not-started" => q.and("(mp.currentTime IS NULL OR mp.currentTime=0) AND (mp.isFinished IS NULL OR mp.isFinished=0)"),
                "finished" => q.and("mp.isFinished=1"), "in-progress" => q.and("(mp.currentTime>0 OR mp.ebookProgress>0) AND mp.isFinished=0"), "audio-in-progress" => q.and("mp.currentTime>0 AND mp.isFinished=0"),
                "ebook-in-progress" => q.and(format!("{ebook_only} AND mp.ebookProgress>0 AND mp.isFinished=0")), "ebook-finished" => q.and(format!("{ebook_only} AND mp.isFinished=1 AND b.ebookFile IS NOT NULL")), _ => {}
            }
        }
        "series" if v == "no-series" => q.and("NOT EXISTS(SELECT 1 FROM bookSeries x WHERE x.bookId=b.id)"),
        "series" => { let i = q.p(v.to_string()); q.join += &format!(" JOIN bookSeries fs ON fs.bookId=b.id AND fs.seriesId={i}") }
        "authors" => { let i = q.p(v.to_string()); q.join += &format!(" JOIN bookAuthors fa ON fa.bookId=b.id AND fa.authorId={i}") }
        "abridged" | "explicit" => q.and(format!("b.{}=1", f.group)),
        "genres" | "tags" | "narrators" => { let i = q.p(v.to_string()); q.and(format!("EXISTS(SELECT 1 FROM json_each(b.{}) x WHERE x.value={i})", f.group)) }
        "publishers" => { let i = q.p(v.to_string()); q.and(format!("b.publisher={i}")) }
        "languages" => { let i = q.p(v.to_string()); q.and(format!("b.language={i}")) }
        "tracks" => q.and(format!("json_array_length(b.audioFiles){}", match v { "none" => "=0", "multi" => ">1", _ => "=1" })),
        "ebooks" => match v { "ebook" => q.and("b.ebookFile IS NOT NULL"), "no-ebook" => q.and("b.ebookFile IS NULL"), "supplementary" => q.and("instr(li.libraryFiles,'\"isSupplementary\":true')>0"), "no-supplementary" => q.and("instr(li.libraryFiles,'\"isSupplementary\":true')=0"), _ => {} },
        "missing" => match v {
            "asin" | "isbn" | "subtitle" | "publishedYear" | "description" | "publisher" | "language" => q.and(format!("ifnull(b.{v},'')=''")), "cover" => q.and("ifnull(b.coverPath,'')=''"),
            "genres" | "tags" | "narrators" | "chapters" => q.and(format!("ifnull(json_array_length(b.{v}),0)=0")), "authors" => q.and("NOT EXISTS(SELECT 1 FROM bookAuthors x WHERE x.bookId=b.id)"), "series" => q.and("NOT EXISTS(SELECT 1 FROM bookSeries x WHERE x.bookId=b.id)"), _ => {}
        },
        "publishedDecades" => { let y: i64 = v.parse().unwrap_or(0); q.and(format!("CAST(b.publishedYear AS INTEGER) BETWEEN {y} AND {}", y + 9)) }
        "issues" => q.and("(li.isMissing=1 OR li.isInvalid=1)"),
        "recent" => { let d = q.p(date_text(now() - SIXTY_DAYS)); q.and(format!("li.createdAt>={d}")) }
        "feed-open" => q.and("EXISTS(SELECT 1 FROM feeds x WHERE x.entityId=li.id)"), "share-open" => q.and("EXISTS(SELECT 1 FROM mediaItemShares x WHERE x.mediaItemId=b.id)"),
        _ => {}
    }
}
impl Ctx<'_> {
    fn title(&self, dir: &str) -> String { format!("li.{} COLLATE NOCASE {dir}", if self.ignore_prefix { "titleIgnorePrefix" } else { "title" }) }

    fn books_page(&self, lib: &str, f: &Page) -> R<(Vec<(Item, Value)>, i64)> {
        let sort = if f.sort == "sequence" && f.group != "series" { "media.metadata.title" } else { f.sort };
        let collapse = f.collapse && f.group != "series"; let by_progress = sort.starts_with("progress"); let dir = if f.desc { "DESC" } else { "ASC" };
        let mut q = Q::default(); q.library(lib); book_filter(&mut q, self.user, f); q.perms(self.user, "b");
        if by_progress && f.group != "progress" { q.progress(self.user, "b.id", "") }
        // Collapsing shows one book per series: the first in reading order that matches the filter.
        let mut shown: HashMap<String, (i64, Vec<String>)> = HashMap::new(); let mut title = None;
        if collapse {
            let rows: Vec<(String, String, String, String, i64)> = self.c.prepare(&format!("SELECT x.seriesId,x.id,b.id,li.id,(SELECT count(*) FROM bookSeries y WHERE y.seriesId=x.seriesId) FROM books b JOIN libraryItems li ON li.mediaId=b.id AND li.mediaType='book' JOIN bookSeries x ON x.bookId=b.id {} ORDER BY CAST(x.sequence AS FLOAT) ASC NULLS LAST", q.tail()))?
                .query_map(params_from_iter(&q.p), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?.collect::<R<_>>()?;
            let (mut order, mut groups): (Vec<&str>, HashMap<&str, Vec<usize>>) = (vec![], HashMap::new());
            for (i, r) in rows.iter().enumerate() { groups.entry(&r.0).or_insert_with(|| { order.push(&r.0); vec![] }).push(i) }
            let (mut keep, mut drop): (HashSet<&str>, HashSet<&str>) = Default::default();
            for s in order {
                let mut found = false;
                for &i in &groups[s] {
                    let r = &rows[i];
                    if !found && !keep.contains(r.2.as_str()) { keep.insert(&r.2); drop.remove(r.2.as_str()); found = true; shown.insert(r.1.clone(), (r.4, groups[s].iter().map(|k| rows[*k].3.clone()).collect())); } else if !keep.contains(r.2.as_str()) { drop.insert(&r.2); }
                }
            }
            if !drop.is_empty() { let l = q.p(json!(drop).to_string()); q.and(format!("b.id NOT IN (SELECT value FROM json_each({l}))")) }
            title = Some(json!(shown.keys().collect::<Vec<_>>()).to_string());
        }
        let total = q.count(self.c, "b")?;
        let mut order = match sort {
            "addedAt" => format!("li.createdAt {dir}"), "size" => format!("li.size {dir}"), "birthtimeMs" => format!("li.birthtime {dir}"), "mtimeMs" => format!("li.mtime {dir}"), "media.duration" => format!("b.duration {dir}"),
            "media.metadata.publishedYear" => format!("CAST(b.publishedYear AS INTEGER) {dir}"), "media.metadata.authorNameLF" => format!("li.authorNamesLastFirst COLLATE NOCASE {dir},{}", self.title(dir)), "media.metadata.authorName" => format!("li.authorNamesFirstLast COLLATE NOCASE {dir},{}", self.title(dir)),
            "media.metadata.title" => match title { Some(l) => { let (l, col) = (q.p(l), if self.ignore_prefix { ("nameIgnorePrefix", "titleIgnorePrefix") } else { ("name", "title") }); format!("ifnull((SELECT s.{} FROM bookSeries x JOIN series s ON s.id=x.seriesId WHERE x.bookId=b.id AND x.id IN (SELECT value FROM json_each({l}))),li.{}) COLLATE NOCASE {dir}", col.0, col.1) } None => self.title(dir) },
            "sequence" => format!("CAST(fs.sequence AS FLOAT) {}", if f.desc { "DESC NULLS FIRST" } else { "ASC NULLS LAST" }), "progress" => format!("mp.updatedAt {dir} NULLS LAST"), "progress.createdAt" => format!("mp.createdAt {dir} NULLS LAST"), "progress.finishedAt" => format!("mp.finishedAt {dir} NULLS LAST"), "random" => "random()".into(), _ => String::new(),
        };
        if f.group == "series" && f.value != "no-series" && sort != "sequence" { order += if order.is_empty() { "" } else { "," }; order += "CAST(fs.sequence AS FLOAT) ASC NULLS LAST" }
        let order = if order.is_empty() { "ORDER BY b.rowid".to_string() } else { format!("ORDER BY {order},b.rowid") };
        let items = books_light(self.c, &format!("{} {order}{}", q.tail(), page(f.limit, f.offset)), &q.p)?;
        Ok((items.into_iter().map(|i| {
            let mut x = json!({}); let Media::Book(b) = &i.media else { return (i, x) };
            if f.group == "series" && let Some(s) = b.series.iter().find(|s| s.id == f.value) { x["series"] = json!({"id": s.id, "name": s.name, "sequence": s.sequence.as_deref().filter(|q| !q.is_empty())}) }
            if let Some((s, (n, ids))) = b.series.iter().find_map(|s| shown.get(&s.link).map(|v| (s, v))) { x["collapsedSeries"] = json!({"id": s.id, "name": s.name, "nameIgnorePrefix": s.no_prefix, "sequence": s.sequence, "numBooks": n, "libraryItemIds": ids}) }
            (i, x)
        }).collect(), total))
    }
    fn podcasts_page(&self, lib: &str, f: &Page) -> R<(Vec<Item>, i64)> {
        let mut q = Q::default(); q.library(lib); let dir = if f.desc { "DESC" } else { "ASC" };
        match f.group { "genres" | "tags" | "languages" | "explicit" | "issues" | "recent" | "feed-open" => { let mut t = Q { p: std::mem::take(&mut q.p), ..Default::default() }; book_filter(&mut t, self.user, f); q.p = t.p; for c in t.cond { q.and(c.replace("b.", "p.")) } } _ => {} }
        q.perms(self.user, "p"); let total = q.count(self.c, "p")?;
        let order = match f.sort { "addedAt" => format!("li.createdAt {dir}"), "size" => format!("li.size {dir}"), "birthtimeMs" => format!("li.birthtime {dir}"), "mtimeMs" => format!("li.mtime {dir}"), "media.metadata.author" => format!("p.author COLLATE NOCASE {}", if f.desc { "DESC NULLS FIRST" } else { "ASC NULLS LAST" }), "media.metadata.title" => self.title(dir), "media.numTracks" => format!("p.numEpisodes {dir}"), "random" => "random()".into(), _ => "p.rowid".into() };
        Ok((podcasts_light(self.c, &format!("{} ORDER BY {order},p.rowid{}", q.tail(), page(f.limit, f.offset)), &q.p)?, total))
    }
    /// One page of a library.
    pub fn items(&self, lib: &Library, f: &Page, incomplete: bool) -> R<(Vec<Value>, i64)> {
        if lib.book {
            let (v, n) = self.books_page(&lib.id, f)?;
            return Ok((v.into_iter().map(|(i, x)| { let mut j = i.listed(self.px); if !x["collapsedSeries"].is_null() { j["collapsedSeries"] = x["collapsedSeries"].clone() } if !x["series"].is_null() { j["media"]["metadata"]["series"] = x["series"].clone() } j }).collect(), n));
        }
        let (v, n) = self.podcasts_page(&lib.id, f)?; let mut done: HashMap<String, i64> = HashMap::new();
        if incomplete { let mut s = self.c.prepare_cached("SELECT podcastId,count(*) FROM mediaProgresses WHERE userId=?1 AND isFinished=1 AND podcastId IS NOT NULL GROUP BY 1")?; for r in s.query_map([&self.user.id], |r| Ok((r.get(0)?, r.get(1)?)))? { let (k, v) = r?; done.insert(k, v); } }
        Ok((v.into_iter().map(|i| { let mut j = i.listed(self.px); if incomplete && let Media::Podcast(p) = &i.media { let left = p.num_episodes - done.get(&p.id).copied().unwrap_or(0); if left != 0 { j["numEpisodesIncomplete"] = json!(left) } } j }).collect(), n))
    }
    fn episodes_page(&self, lib: &str, kind: &str, limit: i64) -> R<(Vec<Value>, i64)> {
        let mut q = Q::default(); q.library(lib);
        let order = match kind { "recent" => { let d = q.p(date_text(now() - SIXTY_DAYS)); q.and(format!("e.createdAt>={d}")); "e.createdAt" } _ => { let hide = if kind == "in-progress" { " AND mp.hideFromContinueListening=0" } else { "" }; q.progress(self.user, "e.id", hide); q.and(if kind == "in-progress" { "mp.isFinished=0 AND mp.currentTime>0" } else { "mp.isFinished=1" }); "mp.updatedAt" } };
        q.perms(self.user, "p"); let total = q.count(self.c, "e")?;
        let v = self.episode_items(&format!("{} ORDER BY {order} DESC{}", q.tail(), page(limit, 0)), &q.p, false)?;
        Ok((v.into_iter().map(|(i, e)| { let mut j = i.minified(self.px); j["recentEpisode"] = e.json(&i.id); j }).collect(), total))
    }
    fn episode_items(&self, tail: &str, p: &[Sql], full: bool) -> R<Vec<(Item, Episode)>> {
        let ids: Vec<(String, String)> = self.c.prepare(&format!("SELECT e.id,li.id FROM podcastEpisodes e JOIN podcasts p ON p.id=e.podcastId JOIN libraryItems li ON li.mediaId=p.id AND li.mediaType='podcast' {tail}"))?.query_map(params_from_iter(p), |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<R<_>>()?;
        let mut out = vec![];
        for (e, i) in ids { if let (Some(e), Some(i)) = (episodes(self.c, "WHERE e.id=?1", &[Sql::Text(e)])?.pop(), (if full { podcasts } else { podcasts_light })(self.c, "WHERE li.id=?1", &[Sql::Text(i)])?.pop()) { out.push((i, e)) } }
        Ok(out)
    }
    pub fn recent_episodes(&self, lib: &Library, limit: i64, offset: i64) -> R<Vec<Value>> {
        let mut q = Q::default(); q.library(&lib.id); q.progress(self.user, "e.id", ""); q.and("(mp.isFinished IS NULL OR mp.isFinished=0)"); q.perms(self.user, "p");
        Ok(self.episode_items(&format!("{} ORDER BY e.publishedAt DESC LIMIT {limit} OFFSET {offset}", q.tail()), &q.p, false)?.into_iter().map(|(i, e)| { let mut j = e.expanded(&i.id); if let Media::Podcast(p) = &i.media { j["podcast"] = p.json(&i.id) } j["libraryId"] = json!(i.library_id); j }).collect())
    }

    /// The rows on the home screen.
    pub fn shelves(&self, lib: &Library, limit: i64) -> R<Vec<Value>> {
        let mut out = vec![];
        let mut add = |id: &str, label: &str, kind: &str, v: Vec<Value>, n: i64| if !v.is_empty() { out.push(json!({"id": id, "label": label, "labelStringKey": format!("Label{}", label.replace(' ', "")), "type": kind, "entities": v, "total": n})) };
        let ebook = |v: &Value| truthy(&v["media"]["ebookFormat"]) && !truthy(&v["media"]["numTracks"]);
        let books = |group, value, sort, home| -> R<(Vec<Value>, i64)> { let (v, n) = self.books_page(&lib.id, &Page { group, value, sort, desc: true, limit, home, ..Default::default() })?; Ok((v.iter().map(|(i, _)| if group == "recent" { i.listed(self.px) } else { i.minified(self.px) }).collect(), n)) };
        if lib.book {
            let (v, n) = books("progress", "in-progress", "progress", true)?; let (e, a): (Vec<_>, Vec<_>) = v.into_iter().partition(ebook);
            add("continue-listening", "Continue Listening", "book", a, n); add("continue-reading", "Continue Reading", "book", e, n);
            let (v, n) = self.continue_series(lib, limit)?; add("continue-series", "Continue Series", "book", v, n);
            let (v, n) = books("recent", "", "addedAt", false)?; add("recently-added", "Recently Added", "book", v, n);
            let (v, n) = self.recent_series(lib)?; add("recent-series", "Recent Series", "series", v, n);
            let (v, n) = self.discover(lib, limit)?; add("discover", "Discover", "book", v, n);
            let (v, n) = books("progress", "finished", "progress", false)?; let (e, a): (Vec<_>, Vec<_>) = v.into_iter().partition(ebook);
            add("listen-again", "Listen Again", "book", a, n); add("read-again", "Read Again", "book", e, n);
            let (v, n) = self.authors(lib, "addedAt", true, limit, 0, true)?; add("newest-authors", "Newest Authors", "authors", v, n);
        } else {
            let (v, n) = self.episodes_page(&lib.id, "in-progress", limit)?; add("continue-listening", "Continue Listening", "episode", v, n);
            let (v, n) = self.episodes_page(&lib.id, "recent", limit)?; add("newest-episodes", "Newest Episodes", "episode", v, n);
            let (v, n) = self.podcasts_page(&lib.id, &Page { group: "recent", sort: "addedAt", desc: true, limit, ..Default::default() })?;
            add("recently-added", "Recently Added", "podcast", v.iter().map(|i| { let mut j = i.minified(self.px); if let Some(s) = i.size { j["media"]["size"] = json!(s) } j }).collect(), n);
            let (v, n) = self.episodes_page(&lib.id, "finished", limit)?; add("listen-again", "Listen Again", "episode", v, n);
        }
        Ok(out)
    }
    fn continue_series(&self, lib: &Library, limit: i64) -> R<(Vec<Value>, i64)> {
        let mut q = Q::default(); let (u, l, h) = (q.p(self.user.id.clone()), q.p(lib.id.clone()), q.p(self.user.hidden_series().to_string())); let later = lib.settings["onlyShowLaterBooksInContinueSeries"] == true;
        let mine = format!("FROM bookSeries x JOIN mediaProgresses mp ON mp.mediaItemId=x.bookId AND mp.userId={u} WHERE x.seriesId=s.id");
        let max = format!("(SELECT CAST(max(x.sequence) AS FLOAT) {mine} AND mp.isFinished=1)");
        let after = if later { format!(" AND CAST(x.sequence AS FLOAT)>{max}") } else { String::new() };
        let cond = format!("FROM series s WHERE s.libraryId={l} AND s.id NOT IN (SELECT value FROM json_each({h})) AND EXISTS(SELECT 1 {mine} AND mp.isFinished=1) AND NOT EXISTS(SELECT 1 {mine} AND mp.isFinished=0 AND mp.currentTime>0) AND EXISTS(SELECT 1 FROM bookSeries x LEFT JOIN mediaProgresses mp ON mp.mediaItemId=x.bookId AND mp.userId={u} WHERE x.seriesId=s.id AND ifnull(mp.isFinished,0)=0{after})");
        let total = self.c.query_row(&format!("SELECT count(*) {cond}"), params_from_iter(&q.p), |r| r.get(0))?;
        let rows: Vec<(String, String, Option<f64>)> = self.c.prepare(&format!("SELECT s.id,s.name,{max} {cond} ORDER BY (SELECT max(mp.updatedAt) {mine}) DESC LIMIT {limit}"))?.query_map(params_from_iter(&q.p), |r| Ok((r.get(0)?, r.get::<_, Option<String>>(1)?.unwrap_or_default(), r.get(2)?)))?.collect::<R<_>>()?;
        let mut out = vec![];
        for (sid, name, max) in rows {
            let mut q = Q::default(); let s = q.p(sid.clone()); q.join = format!(" JOIN bookSeries fs ON fs.bookId=b.id AND fs.seriesId={s}"); q.progress(self.user, "b.id", ""); q.and("ifnull(mp.isFinished,0)=0"); q.perms(self.user, "b");
            for mut i in books_light(self.c, &format!("{} ORDER BY CAST(fs.sequence AS FLOAT) ASC NULLS LAST", q.tail()), &q.p)? {
                let Media::Book(b) = &mut i.media else { continue }; let seq = b.series.iter().find(|x| x.id == sid).and_then(|x| x.sequence.clone());
                if later && !seq.as_deref().and_then(lead_num).is_some_and(|n| max.is_some_and(|m| n > m)) { continue }
                b.series.clear(); let mut j = i.minified(self.px); j["media"]["metadata"]["series"] = json!({"id": sid, "name": name, "sequence": seq}); out.push(j); break;
            }
        }
        Ok((out, total))
    }
    fn discover(&self, lib: &Library, limit: i64) -> R<(Vec<Value>, i64)> {
        // Picks from books that aren't in a series, plus the first book of a few series not started yet.
        let mut q = Q::default(); let (u, l) = (q.p(self.user.id.clone()), q.p(lib.id.clone())); q.and("fs.seriesId=s.id"); q.perms(self.user, "b");
        let first: Vec<Option<String>> = self.c.prepare(&format!("SELECT (SELECT b.id FROM bookSeries fs JOIN books b ON b.id=fs.bookId WHERE {} ORDER BY CAST(fs.sequence AS FLOAT) ASC NULLS LAST LIMIT 1) FROM series s WHERE s.libraryId={l} AND NOT EXISTS(SELECT 1 FROM bookSeries x JOIN mediaProgresses mp ON mp.mediaItemId=x.bookId AND mp.userId={u} WHERE x.seriesId=s.id AND (mp.isFinished=1 OR mp.currentTime>0)) ORDER BY random() LIMIT {limit}", q.cond.join(" AND ")))?.query_map(params_from_iter(&q.p), |r| r.get(0))?.collect::<R<_>>()?;
        let mut q = Q::default(); q.library(&lib.id); q.progress(self.user, "b.id", ""); let f = q.p(json!(first).to_string());
        q.and("ifnull(mp.isFinished,0)=0 AND ifnull(mp.currentTime,0)=0"); q.and(format!("(NOT EXISTS(SELECT 1 FROM bookSeries x WHERE x.bookId=b.id) OR b.id IN (SELECT value FROM json_each({f})))")); q.perms(self.user, "b");
        let n = q.count(self.c, "b")?;
        // Choose ids first: sorting whole books at random would drag every file list through memory.
        let ids: Vec<String> = self.c.prepare(&format!("SELECT b.id FROM books b JOIN libraryItems li ON li.mediaId=b.id AND li.mediaType='book' {} ORDER BY random() LIMIT {limit}", q.tail()))?.query_map(params_from_iter(&q.p), |r| r.get(0))?.collect::<R<_>>()?;
        let mut v = vec![]; for id in ids { if let Some(i) = books_light(self.c, "WHERE b.id=?1", &[Sql::Text(id)])?.pop() { v.push(i.minified(self.px)) } }
        Ok((v, n))
    }
    fn series_books(&self, sid: &str, with: bool) -> R<Vec<Item>> { self.series_items(sid, with, false) }
    fn series_items(&self, sid: &str, with: bool, full: bool) -> R<Vec<Item>> {
        let mut q = Q::default(); let s = q.p(sid.to_string()); q.join = format!(" JOIN bookSeries fs ON fs.bookId=b.id AND fs.seriesId={s}"); q.perms(self.user, "b");
        let mut v: Vec<(Option<String>, Item)> = self.c.prepare_cached(&format!("{} {} ORDER BY fs.rowid", if full { book_select(",fs.sequence") } else { book_light(",fs.sequence") }, q.tail()))?.query_map(params_from_iter(&q.p), |r| Ok((r.get(EXTRA_BOOK)?, book_row(r)?)))?.collect::<R<_>>()?;
        v.sort_by(|a, b| match (a.0.as_deref().filter(|s| !s.is_empty()), b.0.as_deref().filter(|s| !s.is_empty())) { (Some(x), Some(y)) => natural(x, y), (x, y) => y.is_some().cmp(&x.is_some()) });
        let mut v: Vec<Item> = v.into_iter().map(|x| x.1).collect(); if with { for i in &mut v { i.fill(self.c)? } } Ok(v)
    }
    fn series_visible(&self, lib: &Library, q: &mut Q) {
        if lib.settings["hideSingleBookSeries"] == true { q.and("(SELECT count(*) FROM bookSeries x WHERE x.seriesId=s.id)>1") }
        if Q::restricted(self.user) { let mut t = Q { p: std::mem::take(&mut q.p), ..Default::default() }; t.perms(self.user, "b"); q.p = t.p; q.and(format!("EXISTS(SELECT 1 FROM bookSeries x JOIN books b ON b.id=x.bookId WHERE x.seriesId=s.id AND {})", t.cond.join(" AND "))) }
    }
    pub fn series_json(&self, r: &rusqlite::Row) -> R<Value> { let name: Option<String> = r.get(1)?; Ok(json!({"id": r.get::<_, String>(0)?, "name": name, "nameIgnorePrefix": self.px.at_end(&name), "description": r.get::<_, Option<String>>(2)?, "addedAt": ms(r.get(3)?), "updatedAt": ms(r.get(4)?), "libraryId": r.get::<_, Option<String>>(5)?})) }
    fn recent_series(&self, lib: &Library) -> R<(Vec<Value>, i64)> {
        let mut q = Q::default(); let (l, d) = (q.p(lib.id.clone()), q.p(date_text(now() - SIXTY_DAYS))); q.and(format!("s.libraryId={l} AND s.createdAt>={d}")); self.series_visible(lib, &mut q);
        self.series_list(&q, "s.createdAt DESC", 5, 0, false)
    }
    fn series_list(&self, q: &Q, order: &str, limit: i64, offset: i64, with: bool) -> R<(Vec<Value>, i64)> {
        let n = self.c.query_row(&format!("SELECT count(*) FROM series s {}", q.tail()), params_from_iter(&q.p), |r| r.get(0))?;
        let mut v: Vec<Value> = self.c.prepare(&format!("SELECT s.id,s.name,s.description,s.createdAt,s.updatedAt,s.libraryId FROM series s {} ORDER BY {order} LIMIT {limit} OFFSET {offset}", q.tail()))?.query_map(params_from_iter(&q.p), |r| self.series_json(r))?.collect::<R<_>>()?;
        for s in &mut v { let b = self.series_books(s["id"].as_str().unwrap_or(""), with)?; s["books"] = b.iter().map(|i| i.minified(self.px)).collect() }
        Ok((v, n))
    }
    pub fn series_page(&self, lib: &Library, f: &Page) -> R<(Vec<Value>, i64)> {
        let mut q = Q::default(); let l = q.p(lib.id.clone()); q.and(format!("s.libraryId={l}")); self.series_visible(lib, &mut q); let dir = if f.desc { "DESC" } else { "ASC" };
        let has = "FROM bookSeries x JOIN books b ON b.id=x.bookId"; let v = f.value.to_string();
        match f.group {
            "genres" | "tags" | "narrators" => { let i = q.p(v); q.and(format!("EXISTS(SELECT 1 {has} WHERE x.seriesId=s.id AND EXISTS(SELECT 1 FROM json_each(b.{}) y WHERE y.value={i}))", f.group)) }
            "authors" => { let i = q.p(v); q.and(format!("EXISTS(SELECT 1 {has} JOIN bookAuthors ba ON ba.bookId=b.id WHERE x.seriesId=s.id AND ba.authorId={i})")) }
            "publishers" | "languages" => { let i = q.p(v); q.and(format!("EXISTS(SELECT 1 {has} WHERE x.seriesId=s.id AND b.{}={i})", f.group.trim_end_matches('s'))) }
            "progress" if ["not-finished", "finished", "not-started", "in-progress"].contains(&f.value) => { let u = q.p(self.user.id.clone()); let j = format!("EXISTS(SELECT 1 {has} LEFT JOIN mediaProgresses mp ON mp.mediaItemId=b.id AND mp.userId={u} WHERE x.seriesId=s.id AND "); match f.value { "not-finished" => q.and(j + "ifnull(mp.isFinished,0)=0)"), "finished" => q.and(format!("NOT {j}ifnull(mp.isFinished,0)=0)")), "not-started" => q.and(format!("NOT {j}(mp.isFinished=1 OR mp.currentTime>0))")), "in-progress" => q.and(j + "(mp.currentTime>0 OR mp.ebookProgress>0) AND mp.isFinished=0)"), _ => {} } }
            _ => {}
        }
        let order = match f.sort { "numBooks" => format!("(SELECT count(*) FROM bookSeries x WHERE x.seriesId=s.id) {dir}"), "addedAt" => format!("s.createdAt {dir}"), "name" => format!("s.{} COLLATE NOCASE {dir}", if self.ignore_prefix { "nameIgnorePrefix" } else { "name" }), "totalDuration" => format!("(SELECT sum(b.duration) {has} WHERE x.seriesId=s.id) {dir}"), "lastBookAdded" => format!("(SELECT max(b.createdAt) {has} WHERE x.seriesId=s.id) {dir}"), "lastBookUpdated" => format!("(SELECT max(b.updatedAt) {has} WHERE x.seriesId=s.id) {dir}"), "random" => "random()".into(), _ => "s.rowid".into() };
        let (mut v, n) = self.series_list(&q, &order, f.limit, f.offset, true)?;
        if f.sort == "totalDuration" { for s in &mut v { let d: Option<f64> = self.c.query_row(&format!("SELECT sum(b.duration) {has} WHERE x.seriesId=?1"), [s["id"].as_str()], |r| r.get(0))?; if let Some(d) = d.filter(|d| *d != 0.0) { let b = s.as_object_mut().and_then(|o| o.shift_remove("books")); s["totalDuration"] = num(d); s["books"] = b.unwrap_or_default() } } }
        Ok((v, n))
    }
    /// A single series, or nothing if this user can't see any book in it.
    pub fn series(&self, id: &str, library: Option<&str>, progress: bool) -> R<Option<Value>> {
        let Some(mut s) = self.c.prepare_cached("SELECT s.id,s.name,s.description,s.createdAt,s.updatedAt,s.libraryId FROM series s WHERE s.id=?1")?.query_map([id], |r| self.series_json(r))?.next().transpose()? else { return Ok(None) };
        let lib = s["libraryId"].as_str().unwrap_or("").to_string(); if library.is_some_and(|l| l != lib) || !self.user.library_ok(&lib) { return Ok(None) }
        let v = self.series_books(id, false)?; if v.is_empty() { return Ok(None) }
        if progress { let done: Vec<&str> = v.iter().filter(|i| play::progress(self.c, &self.user.id, i.media_id()).ok().flatten().is_some_and(|p| p.finished)).map(|i| i.id.as_str()).collect(); s["progress"] = json!({"libraryItemIds": v.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), "libraryItemIdsFinished": done, "isFinished": done.len() >= v.len()}) }
        Ok(Some(s))
    }

    pub fn author_json(r: &rusqlite::Row) -> R<Value> { let d: Option<String> = r.get(3)?; Ok(json!({"id": r.get::<_, String>(0)?, "asin": r.get::<_, Option<String>>(1)?, "name": r.get::<_, Option<String>>(2)?, "description": d.filter(|d| !d.is_empty()).map(|d| crate::text::sanitize(&d)).filter(|d| !d.is_empty()), "imagePath": r.get::<_, Option<String>>(4)?, "libraryId": r.get::<_, Option<String>>(5)?, "addedAt": ms(r.get(6)?), "updatedAt": ms(r.get(7)?)})) }
    /// Authors with how many of their books this user can see.
    pub fn authors(&self, lib: &Library, sort: &str, desc: bool, limit: i64, offset: i64, shelf: bool) -> R<(Vec<Value>, i64)> {
        let mut q = Q::default(); let l = q.p(lib.id.clone()); let mut b = Q { p: q.p, ..Default::default() }; b.perms(self.user, "b"); b.and("x.authorId=a.id"); q.p = b.p;
        let n = format!("(SELECT count(*) FROM bookAuthors x JOIN books b ON b.id=x.bookId WHERE {})", b.cond.join(" AND ")); q.and(format!("a.libraryId={l}"));
        if shelf { let d = q.p(date_text(now() - SIXTY_DAYS)); q.and(format!("a.createdAt>={d}")) } if shelf || !self.user.admin() { q.and(format!("{n}>0")) }
        let dir = if desc { "DESC" } else { "ASC" }; let order = match sort { "name" | "lastFirst" => format!("a.{sort} COLLATE NOCASE {dir}"), "addedAt" => format!("a.createdAt {dir}"), "updatedAt" => format!("a.updatedAt {dir}"), "numBooks" => format!("{n} {dir}"), _ => "a.rowid".into() };
        let total = self.c.query_row(&format!("SELECT count(*) FROM authors a {}", q.tail()), params_from_iter(&q.p), |r| r.get(0))?;
        let v = self.c.prepare(&format!("SELECT a.id,a.asin,a.name,a.description,a.imagePath,a.libraryId,a.createdAt,a.updatedAt,{n},a.lastFirst FROM authors a {} ORDER BY {order}{}", q.tail(), page(limit, offset)))?.query_map(params_from_iter(&q.p), |r| { let mut j = Self::author_json(r)?; j["numBooks"] = json!(r.get::<_, i64>(8)?); if !shelf { j["lastFirst"] = json!(r.get::<_, Option<String>>(9)?) } Ok(j) })?.collect::<R<_>>()?;
        Ok((v, total))
    }
    pub fn author(&self, id: &str, items: bool, series: bool) -> R<Option<Value>> {
        let Some(mut a) = self.c.prepare_cached("SELECT id,asin,name,description,imagePath,libraryId,createdAt,updatedAt FROM authors WHERE id=?1")?.query_map([id], Self::author_json)?.next().transpose()? else { return Ok(None) };
        let lib = a["libraryId"].as_str().unwrap_or("").to_string(); if !self.user.library_ok(&lib) { return Ok(None) }
        if !items { return Ok(Some(a)) }
        let (v, _) = self.books_page(&lib, &Page { group: "authors", value: id, sort: "addedAt", desc: true, ..Default::default() })?;
        if series {
            let (mut order, mut map): (Vec<&str>, HashMap<&str, (String, Vec<Value>)>) = Default::default();
            for (i, _) in &v { if let Media::Book(b) = &i.media { for s in &b.series { let mut j = i.minified(self.px); j["media"]["metadata"]["series"] = json!({"id": s.id, "name": s.name, "nameIgnorePrefix": s.no_prefix, "sequence": s.sequence}); map.entry(&s.id).or_insert_with(|| { order.push(&s.id); (s.name.clone(), vec![]) }).1.push(j) } } }
            let seq = |v: &Value| v["media"]["metadata"]["series"]["sequence"].as_str().unwrap_or("").to_string();
            a["series"] = order.into_iter().map(|id| { let (name, mut v) = map.remove(id).unwrap(); v.sort_by(|x, y| natural(&seq(x), &seq(y))); json!({"id": id, "name": name, "items": v}) }).collect();
        }
        a["libraryItems"] = v.iter().map(|(i, _)| i.minified(self.px)).collect(); Ok(Some(a))
    }

    fn json_counts(&self, table: &str, col: &str, lib: &str, m: Option<(bool, &str)>, limit: i64, offset: i64, name: (&str, &str), by_count: bool) -> R<Vec<Value>> {
        // The same few lists repeat across books, so each distinct one is only taken apart once.
        let mut q = Q::default(); q.library(lib); q.perms(self.user, "t"); let mut raw: HashMap<String, i64> = HashMap::new(); let mut st = self.c.prepare_cached(&format!("SELECT t.{col} FROM libraryItems li JOIN {table} t ON t.id=li.mediaId {}", q.tail()))?; let mut rows = st.query(params_from_iter(&q.p))?; while let Some(r) = rows.next()? { if let Some(s) = r.get_ref(0)?.as_str_or_null()? { match raw.get_mut(s) { Some(n) => *n += 1, None => { raw.insert(s.to_string(), 1); } } } }
        let mut n: HashMap<String, i64> = HashMap::new(); for (s, k) in raw { for v in serde_json::from_str::<Vec<Value>>(&s).unwrap_or_default() { if let Value::String(v) = v { *n.entry(v).or_default() += k } } }
        let mut v: Vec<(String, i64)> = n.into_iter().filter(|x| m.as_ref().is_none_or(|(accents, p)| crate::db::matches(p, &if *accents { x.0.clone() } else { unaccent(&x.0) }))).collect(); v.sort_by(|a, b| if by_count { b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)) } else { a.0.cmp(&b.0) });
        Ok(v.into_iter().skip(offset as usize).take(if limit > 0 { limit as usize } else { usize::MAX }).map(|x| json!({name.0: x.0, name.1: x.1})).collect())
    }
    pub fn search(&self, lib: &Library, text: &str, limit: i64) -> R<Value> {
        // "elan" finds "Élan", but typing the accent asks for exactly that.
        let accents = unaccent(text) != text; let t = if accents { "({}) LIKE ?2" } else { "unaccent({}) LIKE ?2" }; let pat = format!("%{text}%"); let hit = |col: &str| t.replace("{}", col); let m = Some((accents, pat.as_str()));
        let mut q = Q::default(); q.library(&lib.id); q.p(pat.clone()); let count = |table, col, a, b| self.json_counts(table, col, &lib.id, m, limit, 0, (a, b), col != "narrators");
        // The search index narrows things down first. It needs three letters, and doesn't know wildcards.
        let near = { let f = unaccent(text).to_lowercase(); (f.chars().count() >= 3 && !f.contains(['%', '_'])).then(|| format!("\"{}\"", f.replace('"', "\"\""))) };
        if !lib.book {
            q.perms(self.user, "p"); let mut e = q.clone(); if let Some(n) = &near { let n = e.p(n.clone()); e.and(format!("e.rowid IN (SELECT rowid FROM rs_titles WHERE rs_titles MATCH {n})")) } let raw = q.p(text.to_string());
            q.and(format!("({} OR {} OR instr(p.itunesId,{raw}) OR instr(p.itunesArtistId,{raw}))", hit("p.title"), hit("p.author"))); e.and(hit("e.title"));
            let pods: Vec<Value> = podcasts(self.c, &format!("{} LIMIT {limit}", q.tail()), &q.p)?.iter().map(|i| json!({"libraryItem": i.expanded(self.px)})).collect();
            let eps: Vec<Value> = self.episode_items(&format!("{} LIMIT {limit}", e.tail()), &e.p, true)?.iter().map(|(i, e)| { let mut j = i.expanded(self.px); j["recentEpisode"] = e.expanded(&i.id); json!({"libraryItem": j}) }).collect();
            return Ok(json!({"podcast": pods, "tags": count("podcasts", "tags", "name", "numItems")?, "genres": count("podcasts", "genres", "name", "numItems")?, "episodes": eps}));
        }
        q.perms(self.user, "b"); if let Some(n) = &near { let n = q.p(n.clone()); q.and(format!("b.rowid IN (SELECT rowid FROM rs_search WHERE rs_search MATCH {n})")) } let raw = q.p(text.to_string()); q.and(format!("({} OR {} OR instr(b.asin,{raw}) OR instr(b.isbn,{raw}))", hit("b.title"), hit("b.subtitle")));
        let found: Vec<Value> = books(self.c, &format!("{} LIMIT {limit}", q.tail()), &q.p, true)?.iter().map(|i| json!({"libraryItem": i.expanded(self.px)})).collect();
        let mut series = vec![];
        for s in self.c.prepare(&format!("SELECT s.id,s.name,s.description,s.createdAt,s.updatedAt,s.libraryId FROM series s WHERE s.libraryId=?1 AND {} LIMIT {limit}", hit("s.name")))?.query_map([&lib.id, &pat], |r| self.series_json(r))? { let s = s?; let b = self.series_items(s["id"].as_str().unwrap_or(""), false, true)?; if !b.is_empty() { series.push(json!({"series": s, "books": b.iter().map(Item::json).collect::<Vec<_>>()})) } }
        let may: HashSet<String> = if Q::restricted(self.user) { self.filter_data(lib)?["authors"].as_array().into_iter().flatten().filter_map(|a| a["id"].as_str().map(Into::into)).collect() } else { HashSet::new() }; let authors: Vec<Value> = self.c.prepare(&format!("SELECT a.id,a.asin,a.name,a.description,a.imagePath,a.libraryId,a.createdAt,a.updatedAt,(SELECT count(*) FROM bookAuthors x WHERE x.authorId=a.id) FROM authors a WHERE a.libraryId=?1 AND {} LIMIT {limit}", hit("a.name")))?.query_map([&lib.id, &pat], |r| { let mut j = Self::author_json(r)?; j["numBooks"] = json!(r.get::<_, i64>(8)?); Ok(j) })?.collect::<R<Vec<Value>>>()?.into_iter().filter(|a| !Q::restricted(self.user) || a["id"].as_str().is_some_and(|i| may.contains(i))).collect();
        Ok(json!({"book": found, "narrators": count("books", "narrators", "name", "numBooks")?, "tags": count("books", "tags", "name", "numItems")?, "genres": count("books", "genres", "name", "numItems")?, "series": series, "authors": authors}))
    }
    pub fn narrators(&self, lib: &Library) -> R<Vec<Value>> {
        let mut v = self.json_counts("books", "narrators", &lib.id, None, 0, 0, ("name", "numBooks"), false)?; v.sort_by(|a, b| natural(a["name"].as_str().unwrap_or(""), b["name"].as_str().unwrap_or("")));
        Ok(v.into_iter().map(|n| { let id = crate::escape(&STANDARD.encode(n["name"].as_str().unwrap_or(""))); json!({"id": id, "name": n["name"], "numBooks": n["numBooks"]}) }).collect())
    }
    pub fn filter_data(&self, lib: &Library) -> R<Value> {
        let table = if lib.book { "books" } else { "podcasts" }; let sorted = |mut v: Vec<String>| { v.sort_by(|a, b| natural(a, b)); v };
        let each = |col: &str| -> R<Vec<String>> { Ok(sorted(self.json_counts(table, col, &lib.id, None, 0, 0, ("v", "n"), false)?.into_iter().filter_map(|x| x["v"].as_str().map(Into::into)).collect())) };
        let mut seen = Q::default(); seen.library(&lib.id); seen.perms(self.user, "t"); let plain = |expr: &str| -> R<Vec<String>> { Ok(sorted(self.c.prepare(&format!("SELECT DISTINCT {expr} v FROM {table} t JOIN libraryItems li ON li.mediaId=t.id {} AND ifnull(v,'')<>''", seen.tail()))?.query_map(params_from_iter(&seen.p), |r| r.get(0))?.collect::<R<_>>()?)) };
        let named = |t: &str| -> R<Vec<Value>> { let mut q = Q::default(); let l = q.p(lib.id.clone()); q.and(format!("n.libraryId={l}")); if Q::restricted(self.user) { q.perms(self.user, "b"); let last = q.cond.split_off(1); let (link, col) = if t == "authors" { ("bookAuthors", "authorId") } else { ("bookSeries", "seriesId") }; q.and(format!("EXISTS(SELECT 1 FROM {link} x JOIN books b ON b.id=x.bookId WHERE x.{col}=n.id AND {})", last.join(" AND "))) } let mut v: Vec<(String, String)> = self.c.prepare(&format!("SELECT n.id,ifnull(n.name,'No Title') FROM {t} n {}", q.tail()))?.query_map(params_from_iter(&q.p), |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<R<_>>()?; v.sort_by(|a, b| natural(&a.1, &b.1)); Ok(v.into_iter().map(|x| json!({"id": x.0, "name": x.1})).collect()) };
        let one = |s: &str| -> R<i64> { self.c.query_row(s, [&lib.id], |r| r.get(0)) };
        let mut j = json!({"authors": [], "genres": each("genres")?, "tags": each("tags")?, "series": [], "narrators": [], "languages": plain("t.language")?, "publishers": [], "publishedDecades": [], "bookCount": 0, "authorCount": 0, "seriesCount": 0, "podcastCount": 0, "numIssues": 0});
        if lib.book {
            let (a, s) = (named("authors")?, named("series")?); j["authorCount"] = json!(a.len()); j["seriesCount"] = json!(s.len()); j["authors"] = json!(a); j["series"] = json!(s); j["narrators"] = json!(each("narrators")?); j["publishers"] = json!(plain("t.publisher")?);
            j["publishedDecades"] = json!(plain("CASE WHEN t.publishedYear GLOB '[0-9]*' AND CAST(t.publishedYear AS INTEGER) BETWEEN 1 AND 2999 AND t.publishedYear NOT GLOB '*[^0-9.]*' THEN CAST(CAST(t.publishedYear AS INTEGER)/10*10 AS TEXT) END")?);
            j["bookCount"] = json!(one("SELECT count(*) FROM libraryItems WHERE libraryId=?1")?); j["numIssues"] = json!(one("SELECT count(*) FROM libraryItems WHERE libraryId=?1 AND (isMissing=1 OR isInvalid=1)")?);
        } else { j["podcastCount"] = json!(one("SELECT count(*) FROM libraryItems WHERE libraryId=?1")?) }
        j["loadedAt"] = json!(now()); Ok(j)
    }
    pub fn stats(&self, lib: &Library, full: bool) -> R<Value> {
        let id = &lib.id; let sums = if lib.book { "SELECT sum(li.size),sum(b.duration),sum(json_array_length(b.audioFiles)),count(*) FROM libraryItems li JOIN books b ON b.id=li.mediaId WHERE li.libraryId=?1" } else { "SELECT (SELECT sum(size) FROM libraryItems WHERE libraryId=?1),sum(json_extract(e.audioFile,'$.duration')),count(e.id),count(DISTINCT li.id) FROM libraryItems li JOIN podcasts p ON p.id=li.mediaId LEFT JOIN podcastEpisodes e ON e.podcastId=p.id WHERE li.libraryId=?1" };
        let (size, dur, files, total) = self.c.query_row(sums, [id], |r| Ok((r.get::<_, Option<f64>>(0)?.unwrap_or(0.0), r.get::<_, Option<f64>>(1)?.unwrap_or(0.0), r.get::<_, Option<i64>>(2)?.unwrap_or(0), r.get::<_, i64>(3)?)))?;
        if !full { return Ok(json!({"totalSize": num(size), "totalDuration": num(dur), "numAudioFiles": files, "totalItems": total})) }
        let mut seen = Q::default(); seen.library(id); seen.perms(self.user, "t"); let table = if lib.book { "books" } else { "podcasts" }; let from = format!("FROM libraryItems li JOIN {table} t ON t.id=li.mediaId {}", seen.tail());
        let top = |sql: &str, key: &str| -> R<Vec<Value>> { self.c.prepare(sql)?.query_map(params_from_iter(&seen.p), |r| Ok(json!({"id": r.get::<_, String>(0)?, "title": r.get::<_, Option<String>>(1)?, key: numo(r.get(2)?)})))?.collect() };
        let genres = self.json_counts(if lib.book { "books" } else { "podcasts" }, "genres", id, None, 0, 0, ("genre", "count"), true)?; let mut m = Map::new();
        m.insert("largestItems".into(), json!(top(&format!("SELECT li.id,li.title,li.size {from} ORDER BY li.size DESC LIMIT 10"), "size")?));
        if lib.book {
            m.insert("totalAuthors".into(), json!(self.c.query_row("SELECT count(*) FROM authors WHERE libraryId=?1", [id], |r| r.get::<_, i64>(0))?));
            m.insert("authorsWithCount".into(), json!(self.c.prepare(&format!("SELECT a.id,a.name,count(*) n FROM bookAuthors x JOIN authors a ON a.id=x.authorId JOIN books t ON t.id=x.bookId JOIN libraryItems li ON li.mediaId=t.id {} GROUP BY a.id ORDER BY n DESC LIMIT 10", seen.tail()))?.query_map(params_from_iter(&seen.p), |r| Ok(json!({"id": r.get::<_, String>(0)?, "name": r.get::<_, Option<String>>(1)?, "count": r.get::<_, i64>(2)?})))?.collect::<R<Vec<_>>>()?));
        }
        let longest = if lib.book { format!("SELECT li.id,t.title,t.duration {from} ORDER BY t.duration DESC LIMIT 10") } else { format!("SELECT li.id,t.title,(SELECT sum(json_extract(e.audioFile,'$.duration')) FROM podcastEpisodes e WHERE e.podcastId=t.id) d {from} ORDER BY d DESC LIMIT 10") };
        for (k, v) in [("totalGenres", json!(genres.len())), ("genresWithCount", json!(genres)), ("totalItems", json!(total)), ("longestItems", json!(top(&longest, "duration")?)), ("totalSize", num(size)), ("totalDuration", num(dur)), ("numAudioTracks", json!(files))] { m.insert(k.into(), v); }
        Ok(Value::Object(m))
    }
}
/// Reads the number at the start of a sequence like "3.5" or "2 of 7".
fn lead_num(s: &str) -> Option<f64> { let s = s.trim(); (1..=s.len()).rev().filter(|n| s.is_char_boundary(*n)).find_map(|n| s[..n].parse().ok()) }

pub fn libraries(c: &Connection) -> R<Vec<Library>> {
    let mut v: Vec<Library> = c.prepare_cached("SELECT id,name,displayOrder,icon,mediaType,provider,settings,lastScan,lastScanVersion,createdAt,updatedAt FROM libraries ORDER BY displayOrder")?.query_map([], |r| {
        let (id, kind): (String, Option<String>) = (r.get(0)?, r.get(4)?); let settings = parse(&r.get(6)?, json!({}));
        Ok(Library { book: kind.as_deref() != Some("podcast"), json: json!({"id": id, "name": r.get::<_, Option<String>>(1)?, "folders": [], "displayOrder": r.get::<_, Option<i64>>(2)?, "icon": r.get::<_, Option<String>>(3)?, "mediaType": kind, "provider": r.get::<_, Option<String>>(5)?, "settings": settings, "lastScan": ms(r.get(7)?), "lastScanVersion": r.get::<_, Option<String>>(8)?, "createdAt": ms(r.get(9)?), "lastUpdate": ms(r.get(10)?)}), id, settings })
    })?.collect::<R<_>>()?;
    for l in &mut v { l.json["folders"] = c.prepare_cached("SELECT id,path,libraryId,createdAt FROM libraryFolders WHERE libraryId=?1")?.query_map([&l.id], |r| Ok(json!({"id": r.get::<_, String>(0)?, "fullPath": r.get::<_, Option<String>>(1)?, "libraryId": r.get::<_, Option<String>>(2)?, "addedAt": ms(r.get(3)?)})))?.collect::<R<Vec<_>>>()?.into() }
    Ok(v)
}
pub fn library(c: &Connection, id: &str) -> R<Option<Library>> { Ok(libraries(c)?.into_iter().find(|l| l.id == id)) }
