//! Pictures. Originals live in artwork.db (each distinct picture once), resized copies in cache.db, which is safe to delete.
use crate::{App, db::*};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::{io::Cursor, sync::Mutex};

pub struct Art { originals: Mutex<Connection>, cache: Mutex<Connection>, limit: i64, busy: Vec<Mutex<()>> }
const MAX_FILE: u64 = 40 << 20;

impl Art {
    pub fn open(dir: &std::path::Path, limit: i64, workers: usize) -> Res<Self> {
        let o = open(&dir.join("artwork.db"), false)?;
        o.execute_batch("CREATE TABLE IF NOT EXISTS pictures(hash BLOB PRIMARY KEY, mime TEXT NOT NULL, data BLOB NOT NULL); CREATE TABLE IF NOT EXISTS links(kind TEXT NOT NULL, id TEXT NOT NULL, hash BLOB NOT NULL REFERENCES pictures(hash), source TEXT NOT NULL, PRIMARY KEY(kind,id)) WITHOUT ROWID; CREATE INDEX IF NOT EXISTS links_hash ON links(hash);")?;
        let path = dir.join("cache.db"); let make = "CREATE TABLE IF NOT EXISTS thumbs(hash BLOB NOT NULL, w INTEGER NOT NULL, h INTEGER NOT NULL, format TEXT NOT NULL, used INTEGER NOT NULL, data BLOB NOT NULL, PRIMARY KEY(hash,w,h,format)); CREATE INDEX IF NOT EXISTS thumbs_used ON thumbs(used);";
        let fresh = |p| -> rusqlite::Result<Connection> { let new = !std::path::Path::new(p).exists(); let c = Connection::open(p)?; if new { c.pragma_update(None, "auto_vacuum", "INCREMENTAL")? } drop(c); let c = open(p, false)?; c.pragma_update(None, "synchronous", "OFF")?; c.execute_batch(make)?; Ok(c) };
        // A damaged cache is thrown away instead of stopping the server.
        let cache = fresh(&path).or_else(|_| { for x in ["", "-wal", "-shm"] { let _ = std::fs::remove_file(format!("{}{x}", path.display())); } fresh(&path) })?;
        Ok(Art { originals: Mutex::new(o), cache: Mutex::new(cache), limit, busy: (0..workers.max(1)).map(|_| Mutex::new(())).collect() })
    }
    pub fn store(&self, kind: &str, id: &str, source: &str, data: &[u8]) -> Res<Option<Vec<u8>>> {
        let Some(mime) = image::guess_format(data).ok().map(|f| f.to_mime_type()) else { return Ok(None) };
        let hash = Sha256::digest(data).to_vec(); let mut c = self.originals.lock().unwrap_or_else(|e| e.into_inner()); let t = c.transaction()?;
        t.execute("INSERT OR IGNORE INTO pictures VALUES(?1,?2,?3)", params![hash, mime, data])?; t.execute("INSERT OR REPLACE INTO links VALUES(?1,?2,?3,?4)", params![kind, id, hash, source])?; t.commit()?;
        Ok(Some(hash))
    }
    /// Lets go of a picture, and of its data when nothing else uses it.
    pub fn forget(&self, kind: &str, id: &str) { let c = self.originals.lock().unwrap_or_else(|e| e.into_inner()); let _ = c.execute("DELETE FROM links WHERE kind=?1 AND id=?2", [kind, id]); let _ = c.execute("DELETE FROM pictures WHERE hash NOT IN (SELECT hash FROM links)", []); }
    pub fn has(&self, kind: &str, id: &str) -> bool { self.originals.lock().unwrap_or_else(|e| e.into_inner()).query_row("SELECT 1 FROM links WHERE kind=?1 AND id=?2", [kind, id], |_| Ok(())).is_ok() }
    fn find(&self, app: &App, kind: &str, id: &str) -> Res<Option<Vec<u8>>> {
        let (table, col) = if kind == "author" { ("SELECT imagePath FROM authors WHERE id=?1", 0) } else { ("SELECT ifnull(b.coverPath,p.coverPath) FROM libraryItems li LEFT JOIN books b ON b.id=li.mediaId AND li.mediaType='book' LEFT JOIN podcasts p ON p.id=li.mediaId AND li.mediaType='podcast' WHERE li.id=?1", 0) };
        let Some(path) = app.db.read().query_row(table, [id], |r| r.get::<_, Option<String>>(col)).optional()?.flatten().filter(|p| !p.is_empty()) else { return Ok(None) };
        let known: Option<(Vec<u8>, String)> = self.originals.lock().unwrap_or_else(|e| e.into_inner()).query_row("SELECT hash,source FROM links WHERE kind=?1 AND id=?2", [kind, id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        if let Some((h, src)) = &known && *src == path { return Ok(Some(h.clone())) }
        // Not stored yet, or the item now points at another file.
        let file = app.path(&path); let data = std::fs::metadata(&file).ok().filter(|m| m.is_file() && m.len() <= MAX_FILE).and_then(|_| std::fs::read(&file).ok());
        match data { Some(d) => Ok(self.store(kind, id, &path, &d)?.or(known.map(|k| k.0))), None => Ok(known.map(|k| k.0)) }
    }
    /// Where each picture came from, for backups.
    pub fn sources(&self) -> rusqlite::Result<Vec<(String, String, Vec<u8>)>> { self.originals.lock().unwrap_or_else(|e| e.into_inner()).prepare("SELECT kind,source,hash FROM links")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect() }
    pub fn clear(&self) -> rusqlite::Result<()> { self.originals.lock().unwrap_or_else(|e| e.into_inner()).execute_batch("DELETE FROM links; DELETE FROM pictures;") }
    pub fn purge(&self) -> rusqlite::Result<()> { self.cache.lock().unwrap_or_else(|e| e.into_inner()).execute_batch("DELETE FROM thumbs; PRAGMA incremental_vacuum;") }
    pub fn original(&self, hash: &[u8]) -> rusqlite::Result<(String, Vec<u8>)> { self.originals.lock().unwrap_or_else(|e| e.into_inner()).query_row("SELECT mime,data FROM pictures WHERE hash=?1", [hash], |r| Ok((r.get(0)?, r.get(1)?))) }
    pub fn raw(&self, app: &App, kind: &str, id: &str) -> Res<Option<(String, Vec<u8>)>> { Ok(match self.find(app, kind, id)? { Some(h) => Some(self.original(&h)?), None => None }) }
    pub fn sized(&self, app: &App, kind: &str, id: &str, w: u32, h: u32, format: &str) -> Res<Option<(String, Vec<u8>)>> {
        let Some(hash) = self.find(app, kind, id)? else { return Ok(None) }; let mime = format!("image/{format}");
        let cached = || -> rusqlite::Result<Option<Vec<u8>>> { let c = self.cache.lock().unwrap_or_else(|e| e.into_inner()); let d = c.prepare_cached("SELECT data,used FROM thumbs WHERE hash=?1 AND w=?2 AND h=?3 AND format=?4")?.query_row(params![hash, w, h, format], |r| Ok((r.get(0)?, r.get::<_, i64>(1)?))).optional()?;
            // Noting the last use once a day is enough to know what to drop, and spares the disk.
            if let Some((_, used)) = d && now() - used > 86_400_000 { c.execute("UPDATE thumbs SET used=?5 WHERE hash=?1 AND w=?2 AND h=?3 AND format=?4", params![hash, w, h, format, now()])?; } Ok(d.map(|x| x.0)) };
        if let Some(d) = cached()? { return Ok(Some((mime, d))) }
        // Decoding a large cover takes tens of megabytes, so only a few happen at once.
        let _turn = self.busy[hash[0] as usize % self.busy.len()].lock().unwrap_or_else(|e| e.into_inner());
        if let Some(d) = cached()? { return Ok(Some((mime, d))) }
        let (orig_mime, data) = self.original(&hash)?;
        let Some(d) = resize(&data, w, h, format) else { return Ok(Some((orig_mime, data))) };
        let c = self.cache.lock().unwrap_or_else(|e| e.into_inner()); c.execute("INSERT OR REPLACE INTO thumbs VALUES(?1,?2,?3,?4,?5,?6)", params![hash, w, h, format, now(), d])?;
        let size = |c: &Connection| -> rusqlite::Result<i64> { c.query_row("SELECT (page_count-freelist_count)*page_size FROM pragma_page_count,pragma_freelist_count,pragma_page_size", [], |r| r.get(0)) };
        if size(&c)? > self.limit { while size(&c)? > self.limit * 9 / 10 && c.execute("DELETE FROM thumbs WHERE rowid IN (SELECT rowid FROM thumbs ORDER BY used LIMIT 50)", [])? > 0 {} c.execute_batch("PRAGMA incremental_vacuum")? }
        Ok(Some((mime, d)))
    }
}
fn resize(data: &[u8], w: u32, h: u32, format: &str) -> Option<Vec<u8>> {
    let mut r = image::ImageReader::new(Cursor::new(data)).with_guessed_format().ok()?; let mut l = image::Limits::default(); l.max_image_width = Some(12_000); l.max_image_height = Some(12_000); l.max_alloc = Some(256 << 20); r.limits(l);
    let i = r.decode().ok()?; let (iw, ih) = (i.width().max(1), i.height().max(1));
    let (w, h) = match (w, h) { (w, 0) => (w, (ih as u64 * w as u64 / iw as u64).max(1) as u32), (0, h) => ((iw as u64 * h as u64 / ih as u64).max(1) as u32, h), x => x };
    // Enlarging a small cover only makes a bigger file, not a better picture.
    let i = if w >= iw && h >= ih { i } else { i.resize_exact(w.min(12_000), h.min(12_000), image::imageops::FilterType::Triangle) };
    let mut out = Cursor::new(vec![]);
    match format { "png" => i.write_to(&mut out, image::ImageFormat::Png).ok()?, "webp" => { let i = i.into_rgba8(); return Some(webp::Encoder::from_rgba(&i, i.width(), i.height()).encode(78.0).to_vec()) } _ => image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 82).encode_image(&i.into_rgb8()).ok()? }
    Some(out.into_inner())
}
