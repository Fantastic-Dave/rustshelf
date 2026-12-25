//! Library items, loaded from the database and written out in the shapes apps expect.
use crate::db::*;
use rusqlite::{Connection, Row, types::Value as Sql};
use serde::Deserialize;
use serde_json::{Value, json};

pub type S = Option<String>;
pub struct Item { pub id: String, pub ino: S, pub library_id: String, pub folder_id: S, pub path: String, pub rel_path: S, pub is_file: bool, pub mtime: Option<i64>, pub ctime: Option<i64>, pub birthtime: Option<i64>, pub added: i64, pub updated: i64, pub last_scan: Option<i64>, pub scan_version: S, pub missing: bool, pub invalid: bool, pub files: S, pub extra: S, pub size: Option<i64>, pub title: S, pub author_names: S, pub media: Media }
pub enum Media { Book(Box<Book>), Podcast(Box<Podcast>) }
pub struct BookSeries { pub link: String, pub id: String, pub name: String, pub no_prefix: S, pub sequence: S }
pub struct Book { pub id: String, pub title: S, pub subtitle: S, pub published_year: S, pub published_date: S, pub publisher: S, pub description: S, pub isbn: S, pub asin: S, pub language: S, pub explicit: Option<bool>, pub abridged: Option<bool>, pub cover: S, pub duration: Option<f64>, pub narrators: S, pub audio: S, pub ebook: S, pub chapters: S, pub tags: S, pub genres: S, pub authors: Vec<(String, String, S)>, pub series: Vec<BookSeries> }
pub struct Podcast { pub id: String, pub title: S, pub author: S, pub release_date: S, pub feed_url: S, pub image_url: S, pub description: S, pub itunes_page: S, pub itunes_id: S, pub itunes_artist: S, pub language: S, pub kind: S, pub explicit: Option<bool>, pub auto: Option<bool>, pub schedule: S, pub last_check: Option<i64>, pub keep: Option<i64>, pub max_new: Option<i64>, pub cover: S, pub tags: S, pub genres: S, pub num_episodes: i64, pub episodes: Vec<Episode> }
pub struct Episode { pub id: String, pub podcast_id: S, pub index: Option<i64>, pub season: S, pub episode: S, pub kind: S, pub title: S, pub subtitle: S, pub description: S, pub pub_date: S, pub url: S, pub url_size: Option<i64>, pub url_type: S, pub published: Option<i64>, pub audio: Value, pub chapters: Value, pub extra: Value, pub added: i64, pub updated: i64 }

/// The few fields needed for lists, read without building the whole file description in memory.
#[derive(Deserialize)] struct AudioLite { #[serde(default)] exclude: Option<bool>, metadata: SizeLite }
#[derive(Deserialize)] struct SizeLite { #[serde(default)] size: Option<f64> }
#[derive(Deserialize)] struct EbookLite { #[serde(rename = "ebookFormat", default)] format: S, metadata: SizeLite }
fn lite<'a, T: Deserialize<'a>>(s: &'a S) -> Option<T> { s.as_deref().and_then(|s| serde_json::from_str(s).ok()) }
fn count(s: &S) -> usize { if let Some(n) = s.as_deref().and_then(|s| s.strip_prefix('~')) { return n.parse().unwrap_or(0) } lite::<Vec<serde::de::IgnoredAny>>(s).map_or(0, |v| v.len()) }

const LI: &str = "li.id,li.ino,li.libraryId,li.libraryFolderId,li.path,li.relPath,li.isFile,li.mtime,li.ctime,li.birthtime,li.createdAt,li.updatedAt,li.lastScan,li.lastScanVersion,li.isMissing,li.isInvalid,li.libraryFiles,li.extraData,li.size,li.title,li.authorNamesFirstLast";
/// Every book query starts with this. Filters are added after it.
pub fn book_select(extra: &str) -> String { format!("SELECT {LI},b.id,b.title,b.subtitle,b.publishedYear,b.publishedDate,b.publisher,b.description,b.isbn,b.asin,b.language,b.explicit,b.abridged,b.coverPath,b.duration,b.narrators,b.audioFiles,b.ebookFile,b.chapters,b.tags,b.genres{extra} FROM books b JOIN libraryItems li ON li.mediaId=b.id AND li.mediaType='book'") }
pub fn podcast_select(extra: &str) -> String { format!("SELECT {LI},p.id,p.title,p.author,p.releaseDate,p.feedURL,p.imageURL,p.description,p.itunesPageURL,p.itunesId,p.itunesArtistId,p.language,p.podcastType,p.explicit,p.autoDownloadEpisodes,p.autoDownloadSchedule,p.lastEpisodeCheck,p.maxEpisodesToKeep,p.maxNewEpisodesToDownload,p.coverPath,p.tags,p.genres,p.numEpisodes{extra} FROM podcasts p JOIN libraryItems li ON li.mediaId=p.id AND li.mediaType='podcast'") }
/// The same without the long file and chapter lists, which most pages don't show. Small totals take their place.
pub fn book_light(extra: &str) -> String { book_select(extra).replacen("b.audioFiles,b.ebookFile,b.chapters", "(SELECT packed FROM rs_totals WHERE id=b.id),NULL,NULL", 1).replacen("b.tags,b.genres", "(SELECT x.tags FROM books x INDEXED BY rs_lists WHERE x.id=b.id),(SELECT x.genres FROM books x INDEXED BY rs_lists WHERE x.id=b.id)", 1).replacen("li.libraryFiles", "(SELECT '~'||n FROM rs_files WHERE id=li.id)", 1) }
fn podcast_light() -> String { podcast_select("").replacen("li.libraryFiles", "(SELECT '~'||n FROM rs_files WHERE id=li.id)", 1) }
pub const EXTRA_BOOK: usize = 41;
const EP: &str = "e.id,e.podcastId,e.\"index\",e.season,e.episode,e.episodeType,e.title,e.subtitle,e.description,e.pubDate,e.enclosureURL,e.enclosureSize,e.enclosureType,e.publishedAt,e.audioFile,e.chapters,e.extraData,e.createdAt,e.updatedAt";

/// Some text columns hold numbers in older databases.
fn text(r: &Row, i: usize) -> rusqlite::Result<S> { Ok(match r.get::<_, Sql>(i)? { Sql::Text(s) => Some(s), Sql::Integer(n) => Some(n.to_string()), Sql::Real(n) => Some(num(n).to_string()), _ => None }) }
fn flag(r: &Row, i: usize) -> rusqlite::Result<Option<bool>> { r.get(i) }

fn item_row(r: &Row, media: Media) -> rusqlite::Result<Item> {
    Ok(Item { id: r.get(0)?, ino: text(r, 1)?, library_id: text(r, 2)?.unwrap_or_default(), folder_id: text(r, 3)?, path: text(r, 4)?.unwrap_or_default(), rel_path: text(r, 5)?, is_file: flag(r, 6)?.unwrap_or(false), mtime: ms(r.get(7)?), ctime: ms(r.get(8)?), birthtime: ms(r.get(9)?), added: ms(r.get(10)?).unwrap_or(0), updated: ms(r.get(11)?).unwrap_or(0), last_scan: ms(r.get(12)?), scan_version: text(r, 13)?, missing: flag(r, 14)?.unwrap_or(false), invalid: flag(r, 15)?.unwrap_or(false), files: text(r, 16)?, extra: text(r, 17)?, size: r.get(18)?, title: text(r, 19)?, author_names: text(r, 20)?, media })
}
pub fn book_row(r: &Row) -> rusqlite::Result<Item> {
    let b = Book { id: r.get(21)?, title: text(r, 22)?, subtitle: text(r, 23)?, published_year: text(r, 24)?, published_date: text(r, 25)?, publisher: text(r, 26)?, description: text(r, 27)?, isbn: text(r, 28)?, asin: text(r, 29)?, language: text(r, 30)?, explicit: flag(r, 31)?, abridged: flag(r, 32)?, cover: text(r, 33)?, duration: r.get(34)?, narrators: text(r, 35)?, audio: text(r, 36)?, ebook: text(r, 37)?.filter(|s| s != "null"), chapters: text(r, 38)?, tags: text(r, 39)?, genres: text(r, 40)?, authors: vec![], series: vec![] };
    item_row(r, Media::Book(Box::new(b)))
}
pub fn podcast_row(r: &Row) -> rusqlite::Result<Item> {
    let p = Podcast { id: r.get(21)?, title: text(r, 22)?, author: text(r, 23)?, release_date: text(r, 24)?, feed_url: text(r, 25)?, image_url: text(r, 26)?, description: text(r, 27)?, itunes_page: text(r, 28)?, itunes_id: text(r, 29)?, itunes_artist: text(r, 30)?, language: text(r, 31)?, kind: text(r, 32)?, explicit: flag(r, 33)?, auto: flag(r, 34)?, schedule: text(r, 35)?, last_check: ms(r.get(36)?), keep: r.get(37)?, max_new: r.get(38)?, cover: text(r, 39)?, tags: text(r, 40)?, genres: text(r, 41)?, num_episodes: r.get::<_, Option<i64>>(42)?.unwrap_or(0), episodes: vec![] };
    item_row(r, Media::Podcast(Box::new(p)))
}
pub fn episode_row(r: &Row) -> rusqlite::Result<Episode> {
    Ok(Episode { id: r.get(0)?, podcast_id: text(r, 1)?, index: r.get(2)?, season: text(r, 3)?, episode: text(r, 4)?, kind: text(r, 5)?, title: text(r, 6)?, subtitle: text(r, 7)?, description: text(r, 8)?, pub_date: text(r, 9)?, url: text(r, 10)?, url_size: r.get(11)?, url_type: text(r, 12)?, published: ms(r.get(13)?), audio: parse(&text(r, 14)?, Value::Null), chapters: parse(&text(r, 15)?, Value::Null), extra: parse(&text(r, 16)?, Value::Null), added: ms(r.get(17)?).unwrap_or(0), updated: ms(r.get(18)?).unwrap_or(0) })
}
pub fn episodes(c: &Connection, tail: &str, p: &[Sql]) -> rusqlite::Result<Vec<Episode>> { c.prepare_cached(&format!("SELECT {EP} FROM podcastEpisodes e {tail}"))?.query_map(rusqlite::params_from_iter(p), episode_row)?.collect() }

/// Adds the authors and series to a book, in the order they were linked.
pub fn fill(c: &Connection, b: &mut Book) -> rusqlite::Result<()> {
    b.authors = c.prepare_cached("SELECT a.id,a.name,a.lastFirst FROM bookAuthors x JOIN authors a ON a.id=x.authorId WHERE x.bookId=?1 ORDER BY x.createdAt")?.query_map([&b.id], |r| Ok((r.get(0)?, r.get::<_, S>(1)?.unwrap_or_default(), r.get(2)?)))?.collect::<Result<_, _>>()?;
    b.series = c.prepare_cached("SELECT x.id,s.id,s.name,s.nameIgnorePrefix,x.sequence FROM bookSeries x JOIN series s ON s.id=x.seriesId WHERE x.bookId=?1 ORDER BY x.createdAt")?.query_map([&b.id], |r| Ok(BookSeries { link: r.get(0)?, id: r.get(1)?, name: r.get::<_, S>(2)?.unwrap_or_default(), no_prefix: r.get(3)?, sequence: text(r, 4)? }))?.collect::<Result<_, _>>()?;
    Ok(())
}
pub fn books_light(c: &Connection, tail: &str, p: &[Sql]) -> rusqlite::Result<Vec<Item>> { let mut v: Vec<Item> = c.prepare_cached(&format!("{} {tail}", book_light("")))?.query_map(rusqlite::params_from_iter(p), book_row)?.collect::<Result<_, _>>()?; for i in &mut v { i.fill(c)? } Ok(v) }
pub fn podcasts_light(c: &Connection, tail: &str, p: &[Sql]) -> rusqlite::Result<Vec<Item>> { c.prepare_cached(&format!("{} {tail}", podcast_light()))?.query_map(rusqlite::params_from_iter(p), podcast_row)?.collect() }
pub fn books(c: &Connection, tail: &str, p: &[Sql], with: bool) -> rusqlite::Result<Vec<Item>> {
    let mut v: Vec<Item> = c.prepare_cached(&format!("{} {tail}", book_select("")))?.query_map(rusqlite::params_from_iter(p), book_row)?.collect::<Result<_, _>>()?;
    if with { for i in &mut v { i.fill(c)? } }
    Ok(v)
}
pub fn podcasts(c: &Connection, tail: &str, p: &[Sql]) -> rusqlite::Result<Vec<Item>> { c.prepare_cached(&format!("{} {tail}", podcast_select("")))?.query_map(rusqlite::params_from_iter(p), podcast_row)?.collect() }
/// One item with everything loaded.
pub fn item(c: &Connection, id: &str) -> rusqlite::Result<Option<Item>> {
    let p = [Sql::Text(id.to_string())];
    if let Some(i) = books(c, "WHERE li.id=?1", &p, true)?.pop() { return Ok(Some(i)) }
    let Some(mut i) = podcasts(c, "WHERE li.id=?1", &p)?.pop() else { return Ok(None) };
    if let Media::Podcast(x) = &mut i.media { x.episodes = episodes(c, "WHERE e.podcastId=?1", &[Sql::Text(x.id.clone())])? }
    Ok(Some(i))
}

pub struct Prefixes(pub Vec<String>);
impl Prefixes {
    pub fn split<'a>(&self, t: &'a str) -> (&'a str, Option<String>) {
        for p in &self.0 {
            if let Some(rest) = t.get(..p.len()).filter(|h| h.to_lowercase() == *p).and_then(|_| t[p.len()..].strip_prefix(' ')) { let mut c = p.chars(); return (rest, c.next().map(|f| f.to_uppercase().chain(c).collect())) }
        }
        (t, None)
    }
    /// "The Good Book" becomes "Good Book, The".
    pub fn at_end(&self, t: &S) -> Value { t.as_deref().map_or(Value::Null, |t| match self.split(t) { (r, Some(p)) => json!(format!("{r}, {p}")), _ => json!(t) }) }
}
pub fn list(s: &S) -> Value { match parse(s, json!([])) { v @ Value::Array(_) => v, _ => json!([]) } }
pub fn strings(s: &S) -> Vec<String> { lite::<Vec<String>>(s).unwrap_or_default() }
fn with(mut a: Value, b: Value) -> Value { if let (Value::Object(x), Value::Object(y)) = (&mut a, b) { x.extend(y) } a }

/// HTML to plain text: tags go, the common entities are decoded.
pub fn plain(h: &str) -> String {
    let (mut out, mut rest) = (String::with_capacity(h.len().min(400_000)), crate::text::cap(h));
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]); let t = &rest[i + 1..];
        if !t.starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '!') { out.push('<'); rest = t; continue }
        let Some(e) = t.find('>') else { rest = ""; break }; let name = t[..e].to_lowercase(); rest = &t[e + 1..];
        for x in ["script", "style", "textarea", "option"] { if name.split([' ', '\t', '\n', '/']).next() == Some(x) { let end = format!("</{x}"); rest = crate::text::find_nocase(rest, &end).map_or("", |k| { let r = &rest[k..]; r.find('>').map_or("", |g| &r[g + 1..]) }) } }
    }
    out.push_str(rest);
    if !out.contains('&') { return out }
    let (mut d, mut rest) = (String::with_capacity(out.len()), out.as_str());
    while let Some(i) = rest.find('&') {
        d.push_str(&rest[..i]); rest = &rest[i..];
        let hit = rest[1..].find(';').filter(|e| *e < 12).and_then(|e| { let n = &rest[1..1 + e]; let c = match n { "amp" => '&', "lt" => '<', "gt" => '>', "quot" => '"', "apos" => '\'', "nbsp" => '\u{a0}', "mdash" => '—', "ndash" => '–', "hellip" => '…', "rsquo" => '’', "lsquo" => '‘', "ldquo" => '“', "rdquo" => '”', "eacute" => 'é', "copy" => '©', "reg" => '®', "trade" => '™', "bull" => '•', _ => char::from_u32(n.strip_prefix("#x").or(n.strip_prefix("#X")).and_then(|h| u32::from_str_radix(h, 16).ok()).or_else(|| n.strip_prefix('#')?.parse().ok())?)? }; Some((c, e + 2)) });
        match hit { Some((c, n)) => { d.push(c); rest = &rest[n..] } None => { d.push('&'); rest = &rest[1..] } }
    }
    d.push_str(rest); d
}

pub fn file_type(ext: &str) -> &'static str {
    match ext.trim_start_matches('.').to_lowercase().as_str() {
        "png" | "jpg" | "jpeg" | "webp" => "image", "epub" | "pdf" | "mobi" | "azw3" | "cbr" | "cbz" => "ebook", "txt" | "nfo" => "text", "opf" | "abs" | "xml" | "json" => "metadata",
        "m4b" | "mp3" | "m4a" | "flac" | "opus" | "ogg" | "oga" | "mp4" | "aac" | "wma" | "aiff" | "aif" | "wav" | "webm" | "webma" | "mka" | "awb" | "caf" | "mpg" | "mpeg" => "audio", _ => "unknown",
    }
}
fn track(file: &Value, item: &str, title: &Value, start: f64) -> Value { let mut t = file.clone(); t["title"] = title.clone(); t["startOffset"] = num(start); t["contentUrl"] = json!(format!("/api/items/{item}/file/{}", file["ino"].as_str().unwrap_or(""))); t }

impl Book {
    fn author_name(&self) -> String { self.authors.iter().map(|a| a.1.as_str()).collect::<Vec<_>>().join(", ") }
    fn series_name(&self) -> String { self.series.iter().map(|s| match s.sequence.as_deref() { Some(q) if !q.is_empty() => format!("{} #{q}", s.name), _ => s.name.clone() }).collect::<Vec<_>>().join(", ") }
    pub fn audio_files(&self) -> Vec<Value> { match list(&self.audio) { Value::Array(a) => a, _ => vec![] } }
    pub fn tracks(&self, item: &str) -> Vec<Value> {
        let mut at = 0.0;
        self.audio_files().iter().filter(|f| !truthy(&f["exclude"])).map(|f| { let t = track(f, item, &f["metadata"]["filename"], at); at += f["duration"].as_f64().unwrap_or(0.0); t }).collect()
    }
    fn metadata(&self) -> Value {
        json!({"title": self.title, "subtitle": self.subtitle, "authors": self.authors.iter().map(|a| json!({"id": a.0, "name": a.1})).collect::<Vec<_>>(), "narrators": list(&self.narrators), "series": self.series.iter().map(|s| json!({"id": s.id, "name": s.name, "sequence": s.sequence})).collect::<Vec<_>>(), "genres": list(&self.genres), "publishedYear": self.published_year, "publishedDate": self.published_date, "publisher": self.publisher, "description": self.description, "isbn": self.isbn, "asin": self.asin, "language": self.language, "explicit": self.explicit, "abridged": self.abridged})
    }
    fn names(&self, px: &Prefixes) -> Value { json!({"titleIgnorePrefix": px.at_end(&self.title), "authorName": self.author_name(), "authorNameLF": self.authors.iter().map(|a| a.2.as_deref().unwrap_or(&a.1)).collect::<Vec<_>>().join(", "), "narratorName": strings(&self.narrators).join(", "), "seriesName": self.series_name()}) }
    fn minified(&self, px: &Prefixes) -> Value {
        let n = self.names(px); let packed: Option<Vec<&str>> = self.audio.as_deref().and_then(|s| s.strip_prefix('~')).map(|s| s.splitn(6, '|').collect());
        let (tracks, files, chapters, size, ebook): (usize, usize, usize, f64, Option<S>) = match packed.as_deref() {
            Some([t, f, c, s, e, k]) => (t.parse().unwrap_or(0), f.parse().unwrap_or(0), c.parse().unwrap_or(0), s.parse().unwrap_or(0.0), (*e == "1").then(|| (!k.is_empty()).then(|| k.to_string()))),
            _ => { let audio: Vec<AudioLite> = lite(&self.audio).unwrap_or_default(); let ebook: Option<EbookLite> = lite(&self.ebook); (audio.iter().filter(|a| a.exclude != Some(true)).count(), audio.len(), count(&self.chapters), audio.iter().filter_map(|a| a.metadata.size).sum::<f64>() + ebook.as_ref().and_then(|e| e.metadata.size).unwrap_or(0.0), ebook.map(|e| e.format)) }
        };
        let mut v = json!({"id": self.id, "metadata": {"title": self.title, "titleIgnorePrefix": n["titleIgnorePrefix"], "subtitle": self.subtitle, "authorName": n["authorName"], "authorNameLF": n["authorNameLF"], "narratorName": n["narratorName"], "seriesName": n["seriesName"], "genres": list(&self.genres), "publishedYear": self.published_year, "publishedDate": self.published_date, "publisher": self.publisher, "description": self.description, "isbn": self.isbn, "asin": self.asin, "language": self.language, "explicit": self.explicit, "abridged": self.abridged}, "coverPath": self.cover, "tags": list(&self.tags), "numTracks": tracks, "numAudioFiles": files, "numChapters": chapters, "duration": numo(self.duration), "size": num(size)});
        if let Some(e) = ebook { v["ebookFormat"] = json!(e) }
        v
    }
}
impl Podcast {
    fn metadata(&self) -> Value { json!({"title": self.title, "author": self.author, "description": self.description, "releaseDate": self.release_date, "genres": list(&self.genres), "feedUrl": self.feed_url, "imageUrl": self.image_url, "itunesPageUrl": self.itunes_page, "itunesId": self.itunes_id, "itunesArtistId": self.itunes_artist, "explicit": self.explicit, "language": self.language, "type": self.kind}) }
    fn downloads(&self) -> Value { json!({"autoDownloadEpisodes": self.auto, "autoDownloadSchedule": self.schedule, "lastEpisodeCheck": self.last_check.filter(|v| *v != 0), "maxEpisodesToKeep": self.keep, "maxNewEpisodesToDownload": self.max_new}) }
    pub fn json(&self, item: &str) -> Value { with(json!({"id": self.id, "libraryItemId": item, "metadata": self.metadata(), "coverPath": self.cover, "tags": list(&self.tags), "episodes": self.episodes.iter().map(|e| e.json(item)).collect::<Vec<_>>()}), self.downloads()) }
    fn minified(&self, px: &Prefixes) -> Value {
        let mut m = self.metadata(); m["titleIgnorePrefix"] = px.at_end(&self.title);
        let mut v = with(json!({"id": self.id, "metadata": m, "coverPath": self.cover, "tags": list(&self.tags), "numEpisodes": self.episodes.len()}), self.downloads()); v["size"] = num(self.episodes.iter().map(Episode::size).sum()); v
    }
}
impl Episode {
    pub fn size(&self) -> f64 { self.audio["metadata"]["size"].as_f64().unwrap_or(0.0) }
    pub fn duration(&self) -> f64 { self.audio["duration"].as_f64().unwrap_or(0.0) }
    pub fn track(&self, item: &str) -> Value { let mut t = track(&self.audio, item, &self.audio["metadata"]["filename"], 0.0); t["index"] = json!(1); t }
    pub fn json(&self, item: &str) -> Value {
        let enclosure = self.url.as_ref().map(|u| json!({"url": u, "type": self.url_type, "length": self.url_size.map(|n| n.to_string())}));
        json!({"libraryItemId": item, "podcastId": self.podcast_id, "id": self.id, "oldEpisodeId": self.extra["oldEpisodeId"], "index": self.index, "season": self.season, "episode": self.episode, "episodeType": self.kind, "title": self.title, "subtitle": self.subtitle, "description": self.description, "enclosure": enclosure, "guid": self.extra["guid"], "pubDate": self.pub_date, "chapters": self.chapters, "audioFile": self.audio, "publishedAt": self.published.filter(|v| *v != 0), "addedAt": self.added, "updatedAt": self.updated})
    }
    pub fn expanded(&self, item: &str) -> Value { with(self.json(item), json!({"audioTrack": self.track(item), "size": num(self.size()), "duration": num(self.duration())})) }
}
impl Item {
    pub fn fill(&mut self, c: &Connection) -> rusqlite::Result<()> { if let Media::Book(b) = &mut self.media { fill(c, b)? } Ok(()) }
    pub fn is_book(&self) -> bool { matches!(self.media, Media::Book(_)) }
    pub fn media_id(&self) -> &str { match &self.media { Media::Book(b) => &b.id, Media::Podcast(p) => &p.id } }
    pub fn cover(&self) -> S { match &self.media { Media::Book(b) => b.cover.clone(), Media::Podcast(p) => p.cover.clone() } }
    pub fn explicit(&self) -> bool { match &self.media { Media::Book(b) => b.explicit, Media::Podcast(p) => p.explicit }.unwrap_or(false) }
    pub fn tags(&self) -> Vec<String> { strings(match &self.media { Media::Book(b) => &b.tags, Media::Podcast(p) => &p.tags }) }
    pub fn metadata(&self) -> Value { match &self.media { Media::Book(b) => b.metadata(), Media::Podcast(p) => p.metadata() } }
    pub fn episode(&self, id: &str) -> Option<&Episode> { match &self.media { Media::Podcast(p) => p.episodes.iter().find(|e| e.id == id), _ => None } }
    pub fn tracks(&self, ep: Option<&str>) -> Vec<Value> { match &self.media { Media::Book(b) => b.tracks(&self.id), _ => ep.and_then(|e| self.episode(e)).map(|e| vec![e.track(&self.id)]).unwrap_or_default() } }
    pub fn duration(&self, ep: Option<&str>) -> f64 { match &self.media { Media::Book(b) => b.duration.unwrap_or(0.0), _ => ep.and_then(|e| self.episode(e)).map_or(0.0, Episode::duration) } }
    pub fn play_title(&self, ep: Option<&str>) -> S { match &self.media { Media::Book(b) => b.title.clone(), _ => ep.and_then(|e| self.episode(e)).and_then(|e| e.title.clone()) } }
    pub fn play_author(&self) -> S { match &self.media { Media::Book(b) => Some(b.author_name()), Media::Podcast(p) => p.author.clone() } }
    pub fn chapters(&self, ep: Option<&str>) -> Value { match &self.media { Media::Book(b) => list(&b.chapters), _ => ep.and_then(|e| self.episode(e)).map(|e| e.chapters.clone()).filter(Value::is_array).unwrap_or(json!([])) } }
    /// The file behind an id, as long as it belongs to this item.
    pub fn file(&self, ino: &str) -> Option<Value> { self.files_json().into_iter().find(|f| f["ino"] == ino) }
    fn files_json(&self) -> Vec<Value> {
        let Value::Array(a) = list(&self.files) else { return vec![] };
        a.into_iter().map(|f| { let m = &f["metadata"]; json!({"ino": f["ino"], "metadata": {"filename": m["filename"], "ext": m["ext"], "path": m["path"], "relPath": m["relPath"], "size": m["size"], "mtimeMs": m["mtimeMs"], "ctimeMs": m["ctimeMs"], "birthtimeMs": m["birthtimeMs"]}, "isSupplementary": f["isSupplementary"], "addedAt": f["addedAt"], "updatedAt": f["updatedAt"], "fileType": file_type(m["ext"].as_str().unwrap_or(""))}) }).collect()
    }
    fn head(&self) -> Value { json!({"id": self.id, "ino": self.ino, "oldLibraryItemId": parse(&self.extra, Value::Null)["oldLibraryItemId"], "libraryId": self.library_id, "folderId": self.folder_id, "path": self.path, "relPath": self.rel_path, "isFile": self.is_file, "mtimeMs": self.mtime, "ctimeMs": self.ctime, "birthtimeMs": self.birthtime, "addedAt": self.added, "updatedAt": self.updated}) }
    fn state(&self) -> Value { json!({"isMissing": self.missing, "isInvalid": self.invalid, "mediaType": if self.is_book() { "book" } else { "podcast" }}) }
    pub fn json(&self) -> Value {
        let media = match &self.media { Media::Book(b) => json!({"id": b.id, "libraryItemId": self.id, "metadata": b.metadata(), "coverPath": b.cover, "tags": list(&b.tags), "audioFiles": b.audio_files(), "chapters": parse(&b.chapters, Value::Null), "ebookFile": parse(&b.ebook, Value::Null)}), Media::Podcast(p) => p.json(&self.id) };
        let v = with(with(self.head(), json!({"lastScan": self.last_scan, "scanVersion": self.scan_version})), self.state()); with(v, json!({"media": media, "libraryFiles": self.files_json()}))
    }
    pub fn minified(&self, px: &Prefixes) -> Value {
        let media = match &self.media { Media::Book(b) => b.minified(px), Media::Podcast(p) => p.minified(px) };
        with(with(self.head(), self.state()), json!({"media": media, "numFiles": count(&self.files), "size": self.size}))
    }
    /// The version used on library pages, which fills in totals that lists don't load.
    pub fn listed(&self, px: &Prefixes) -> Value {
        let mut v = self.minified(px);
        if let Media::Podcast(p) = &self.media && p.num_episodes != 0 { v["media"]["numEpisodes"] = json!(p.num_episodes) }
        if let Some(s) = self.size.filter(|s| *s != 0) && !truthy(&v["media"]["size"]) { v["media"]["size"] = json!(s) }
        v
    }
    pub fn expanded(&self, px: &Prefixes) -> Value {
        let mut v = self.minified(px); let mut m = v["media"].take();
        match &self.media {
            Media::Book(b) => {
                let meta = with(with(b.metadata(), b.names(px)), json!({"descriptionPlain": b.description.as_deref().filter(|d| !d.is_empty()).map(plain)}));
                m["metadata"] = meta;
                m = with(m, json!({"libraryItemId": self.id, "audioFiles": b.audio_files(), "chapters": parse(&b.chapters, Value::Null), "ebookFile": parse(&b.ebook, Value::Null), "tracks": b.tracks(&self.id)}));
            }
            Media::Podcast(p) => m = with(m, json!({"libraryItemId": self.id, "episodes": p.episodes.iter().map(|e| e.expanded(&self.id)).collect::<Vec<_>>()})),
        }
        v["media"] = m; with(v, json!({"lastScan": self.last_scan, "scanVersion": self.scan_version, "libraryFiles": self.files_json()}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn text() { assert_eq!(plain("<p>A <b>quiet</b> coast &amp; a &#39;storm&#39; 1 < 2</p><script>x()</script>!"), "A quiet coast & a 'storm' 1 < 2!") }
    #[test] fn prefixes() { let p = Prefixes(vec!["the".into(), "a".into()]); assert_eq!(p.at_end(&Some("The Good Book".into())), "Good Book, The"); assert_eq!(p.at_end(&Some("Theory".into())), "Theory"); assert_eq!(p.at_end(&Some("Élan".into())), "Élan") }
}
