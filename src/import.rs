//! Brings an existing Audiobookshelf database and its pictures in. The originals are only read.
use crate::{App, db::*};
use rusqlite::{Connection, OpenFlags};
use std::{collections::HashMap, fs::File, io::{Read, copy}, path::{Path, PathBuf}};

pub fn check(p: &Path) -> Res<()> {
    let c = Connection::open_with_flags(p, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    for (t, col) in [("libraryItems", "authorNamesLastFirst"), ("sessions", "lastRefreshToken"), ("podcasts", "numEpisodes"), ("users", "permissions")] {
        if !c.prepare(&format!("SELECT 1 FROM pragma_table_info('{t}') WHERE name='{col}'"))?.exists([])? { return Err("This database comes from an older Audiobookshelf. Update that server to version 3 and start it once, then import again.".into()) }
    }
    Ok(())
}
const VERSION: i64 = 1;
/// Everything rustshelf adds next to Audiobookshelf's own tables: indexes, small totals for lists, and a search index.
/// Triggers keep it all up to date, and it is built again when this list changes.
pub fn extras(c: &Connection) -> Res<()> {
    let v = |n: &str, col: &str| format!("CASE WHEN json_valid({n}.{col}) THEN {n}.{col} END"); let pack = |n: &str| { let (a, e, ch) = (v(n, "audioFiles"), v(n, "ebookFile"), v(n, "chapters")); format!("'~'||(SELECT count(*) FROM json_each({a}) x WHERE ifnull(json_extract(x.value,'$.exclude'),0)=0)||'|'||ifnull(json_array_length({a}),0)||'|'||ifnull(json_array_length({ch}),0)||'|'||CAST(ifnull((SELECT sum(json_extract(x.value,'$.metadata.size')) FROM json_each({a}) x),0)+ifnull(json_extract({e},'$.metadata.size'),0) AS INTEGER)||'|'||(ifnull(json_type({e}),'null')<>'null')||'|'||ifnull(json_extract({e},'$.ebookFormat'),'')") };
    let words = |n: &str, cols: &[&str]| cols.iter().map(|x| format!("ifnull({n}.{x},'')")).collect::<Vec<_>>().join("||' '||"); let (b, e) = (["title", "subtitle", "asin", "isbn"], ["title"]); let index = |n: &str, k: &[&str]| format!("fold(unaccent({}))", words(n, k)); let files = |n: &str| format!("ifnull(json_array_length({}),0)", v(n, "libraryFiles"));
    c.execute_batch(&format!("BEGIN; CREATE INDEX IF NOT EXISTS rs_progress_media ON mediaProgresses(mediaItemId,userId); CREATE INDEX IF NOT EXISTS rs_progress_user ON mediaProgresses(userId); CREATE INDEX IF NOT EXISTS rs_history ON playbackSessions(userId,updatedAt); CREATE INDEX IF NOT EXISTS rs_series_books ON bookSeries(seriesId); CREATE INDEX IF NOT EXISTS rs_author_books ON bookAuthors(authorId); CREATE INDEX IF NOT EXISTS rs_episodes ON podcastEpisodes(podcastId); CREATE INDEX IF NOT EXISTS rs_lists ON books(id,narrators,genres,tags,language,publisher,publishedYear); CREATE INDEX IF NOT EXISTS rs_item_path ON libraryItems(path);
        DROP TABLE IF EXISTS rs_totals; DROP TABLE IF EXISTS rs_files; DROP TABLE IF EXISTS rs_search; DROP TABLE IF EXISTS rs_titles; DROP TABLE IF EXISTS rs_meta;
        CREATE TABLE rs_totals(id UUID PRIMARY KEY, packed TEXT) WITHOUT ROWID; INSERT INTO rs_totals SELECT b.id,{pb} FROM books b; CREATE TABLE rs_files(id UUID PRIMARY KEY, n INTEGER) WITHOUT ROWID; INSERT INTO rs_files SELECT l.id,{fl} FROM libraryItems l;
        CREATE VIRTUAL TABLE rs_search USING fts5(t, content='', contentless_delete=1, tokenize='trigram'); INSERT INTO rs_search(rowid,t) SELECT b.rowid,{wb} FROM books b; CREATE VIRTUAL TABLE rs_titles USING fts5(t, content='', contentless_delete=1, tokenize='trigram'); INSERT INTO rs_titles(rowid,t) SELECT e.rowid,{we} FROM podcastEpisodes e;
        DROP TRIGGER IF EXISTS rs_b1; CREATE TRIGGER rs_b1 AFTER INSERT ON books BEGIN INSERT OR REPLACE INTO rs_totals VALUES(NEW.id,{pn}); INSERT INTO rs_search(rowid,t) VALUES(NEW.rowid,{wn}); END; DROP TRIGGER IF EXISTS rs_b2; CREATE TRIGGER rs_b2 AFTER UPDATE OF audioFiles,ebookFile,chapters ON books BEGIN INSERT OR REPLACE INTO rs_totals VALUES(NEW.id,{pn}); END;
        DROP TRIGGER IF EXISTS rs_b3; CREATE TRIGGER rs_b3 AFTER UPDATE OF title,subtitle,asin,isbn ON books BEGIN DELETE FROM rs_search WHERE rowid=OLD.rowid; INSERT INTO rs_search(rowid,t) VALUES(NEW.rowid,{wn}); END; DROP TRIGGER IF EXISTS rs_b4; CREATE TRIGGER rs_b4 AFTER DELETE ON books BEGIN DELETE FROM rs_totals WHERE id=OLD.id; DELETE FROM rs_search WHERE rowid=OLD.rowid; END;
        DROP TRIGGER IF EXISTS rs_l1; CREATE TRIGGER rs_l1 AFTER INSERT ON libraryItems BEGIN INSERT OR REPLACE INTO rs_files VALUES(NEW.id,{fnn}); END; DROP TRIGGER IF EXISTS rs_l2; CREATE TRIGGER rs_l2 AFTER UPDATE OF libraryFiles ON libraryItems BEGIN INSERT OR REPLACE INTO rs_files VALUES(NEW.id,{fnn}); END; DROP TRIGGER IF EXISTS rs_l3; CREATE TRIGGER rs_l3 AFTER DELETE ON libraryItems BEGIN DELETE FROM rs_files WHERE id=OLD.id; END;
        DROP TRIGGER IF EXISTS rs_e1; CREATE TRIGGER rs_e1 AFTER INSERT ON podcastEpisodes BEGIN INSERT INTO rs_titles(rowid,t) VALUES(NEW.rowid,{en}); END; DROP TRIGGER IF EXISTS rs_e2; CREATE TRIGGER rs_e2 AFTER UPDATE OF title ON podcastEpisodes BEGIN DELETE FROM rs_titles WHERE rowid=OLD.rowid; INSERT INTO rs_titles(rowid,t) VALUES(NEW.rowid,{en}); END; DROP TRIGGER IF EXISTS rs_e3; CREATE TRIGGER rs_e3 AFTER DELETE ON podcastEpisodes BEGIN DELETE FROM rs_titles WHERE rowid=OLD.rowid; END;
        CREATE TABLE rs_meta(version INTEGER); INSERT INTO rs_meta VALUES({VERSION}); COMMIT; ANALYZE;", pb = pack("b"), fl = files("l"), wb = index("b", &b), we = index("e", &e), pn = pack("NEW"), wn = index("NEW", &b), en = index("NEW", &e), fnn = files("NEW")))?; Ok(())
}
pub fn ready(c: &Connection) -> bool { c.query_row("SELECT version FROM rs_meta", [], |r| r.get::<_, i64>(0)).is_ok_and(|v| v == VERSION) }
type Zip = zip::ZipArchive<File>;
/// Copies covers and author photos into artwork.db. Returns how many worked and how many are left for later.
pub fn pictures(app: &App, mut zip: Option<&mut Zip>, metadata: Option<&Path>) -> Res<(usize, usize)> {
    let c = app.db.read(); let list = |sql: &str| -> rusqlite::Result<Vec<(String, String)>> { c.prepare(sql)?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect() };
    let mut want = vec![]; want.extend(list("SELECT li.id,b.coverPath FROM libraryItems li JOIN books b ON b.id=li.mediaId WHERE ifnull(b.coverPath,'')<>'' UNION ALL SELECT li.id,p.coverPath FROM libraryItems li JOIN podcasts p ON p.id=li.mediaId WHERE ifnull(p.coverPath,'')<>''")?.into_iter().map(|x| ("item", x.0, x.1))); want.extend(list("SELECT id,imagePath FROM authors WHERE ifnull(imagePath,'')<>''")?.into_iter().map(|x| ("author", x.0, x.1)));
    let names: HashMap<String, String> = zip.as_ref().map(|z| z.file_names().flatten().map(|n| (n.trim_start_matches('/').to_string(), n.to_string())).collect()).unwrap_or_default(); let (mut got, mut later) = (0, 0);
    for (kind, id, path) in &want {
        // Pictures kept in the metadata folder are found by the part of the path after it, whatever that folder was called in Docker.
        let tail = ["/items/", "/authors/"].iter().find_map(|k| path.rfind(k).filter(|_| kind.starts_with(&k[1..5])).map(|i| path[i + 1..].to_string()));
        let mut data = None;
        if let (Some(t), Some(z)) = (&tail, &mut zip) && let Some(n) = names.get(&format!("metadata-{t}")) { let mut b = vec![]; if z.by_name(n)?.take(40 << 20).read_to_end(&mut b).is_ok() { data = Some(b) } }
        if data.is_none() && let (Some(t), Some(m)) = (&tail, metadata) { data = std::fs::read(m.join(t)).ok() } if data.is_none() { data = std::fs::read(PathBuf::from(path)).ok() }
        match data { Some(d) if app.art.store(kind, id, path, &d)?.is_some() => got += 1, _ => later += 1 }
    }
    Ok((got, later))
}
/// `from` is a backup made in Audiobookshelf, its config folder, or the database file itself.
pub fn run(data: &Path, from: &Path, metadata: Option<&Path>, replace: bool) -> Res<()> {
    std::fs::create_dir_all(data)?; let target = data.join("library.db");
    if target.exists() && !replace { return Err(format!("{} already exists. Add --replace to throw it away and import again.", target.display()).into()) }
    let fresh = data.join("import.tmp"); let _ = std::fs::remove_file(&fresh); let mut zip = None;
    // A protected backup is opened next to the new database first, and that copy is removed again.
    struct Gone(PathBuf); impl Drop for Gone { fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); } } let opened = Gone(data.join("unlocked.tmp")); let from = if from.is_file() && let Some(l) = crate::lock::label(from) { let pw = match std::env::var("RUSTSHELF_BACKUP_PASSWORD") { Ok(p) => p, Err(_) => { print!("Password for this backup: "); std::io::Write::flush(&mut std::io::stdout())?; let mut s = String::new(); std::io::stdin().read_line(&mut s)?; s.trim_end_matches(['\r', '\n']).to_string() } }; crate::lock::unseal(from, &opened.0, &crate::lock::key(&pw, l["salt"].as_str().unwrap_or(""))?)?; opened.0.as_path() } else { from };
    let is_zip = from.is_file() && { let mut h = [0; 4]; File::open(from)?.read_exact(&mut h).is_ok() && h == *b"PK\x03\x04" };
    if is_zip { let mut z = zip::ZipArchive::new(File::open(from)?)?; copy(&mut z.by_name("absdatabase.sqlite").map_err(|_| "This backup has no database in it.")?, &mut File::create(&fresh)?)?; zip = Some(z) }
    else {
        let db = if from.is_dir() { from.join("absdatabase.sqlite") } else { from.to_path_buf() }; if !db.is_file() { return Err(format!("There is no database at {}.", db.display()).into()) }
        // SQLite's own copy, so it is complete even while Audiobookshelf is running.
        let c = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY)?; c.busy_timeout(std::time::Duration::from_secs(20))?; c.execute("VACUUM INTO ?1", [fresh.to_string_lossy()]).map_err(|e| format!("Couldn't read {} as an Audiobookshelf database or backup ({e}).", db.display()))?;
    }
    if let Err(e) = check(&fresh) { let _ = std::fs::remove_file(&fresh); return Err(e) }
    for f in ["library.db-wal", "library.db-shm", "artwork.db", "artwork.db-wal", "artwork.db-shm", "cache.db", "cache.db-wal", "cache.db-shm"] { let _ = std::fs::remove_file(data.join(f)); }
    std::fs::rename(&fresh, &target)?;
    { let c = open(&target, false)?; if c.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))? != "ok" { return Err("The imported database is damaged.".into()) } }
    let app = App::load(crate::Config { data: data.to_path_buf(), ..Default::default() })?; let c = app.db.read();
    let list = |sql: &str| -> rusqlite::Result<Vec<(String, String)>> { c.prepare(sql)?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect() };
    let (got, later) = pictures(&app, zip.as_mut(), metadata)?;
    let n = |t: &str| c.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get::<_, i64>(0)); println!("Imported {} items, {} users and {} saved positions.", n("libraryItems")?, n("users")?, n("mediaProgresses")?); println!("Pictures stored: {got}.");
    if later > 0 { println!("{later} more sit next to the audiobooks. They are picked up the first time each one is shown, once the server can see your library folders.") }
    let folders = list("SELECT path,ifnull(libraryId,'') FROM libraryFolders")?; let gone: Vec<_> = folders.iter().filter(|f| !Path::new(&f.0).is_dir()).collect();
    if !gone.is_empty() { println!("\nThese library folders don't exist on this machine:"); for g in &gone { println!("  {}", g.0) } println!("Tell the server where they are now, for example: rustshelf serve --map {}=/path/to/them", gone[0].0) }
    Ok(())
}
