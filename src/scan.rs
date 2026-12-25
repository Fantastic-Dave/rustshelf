//! Finds new, changed and missing books and podcasts, and reads their details from folder names, tags and nearby files.
use crate::{App, db::*, edit::{self, Changed, Links, id}, model::{self, Item, Media, S, file_type}, query::{self, Library}, text::{self, Xml, re, some}};
use rusqlite::params;
use serde_json::{Map, Value, json};
use std::{collections::{BTreeMap, HashMap, HashSet}, io::Read, path::Path, process::{Command, Stdio}, sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}}, time::{Duration, Instant}};

pub const ORDER: [&str; 6] = ["folderStructure", "audioMetatags", "nfoFile", "txtFiles", "opfFile", "absMetadata"];
/// A file on disk, kept small because a big library has tens of thousands.
struct F { rel: String, ino: String, size: u64, mt: i64, ct: i64, bt: i64 }
pub struct Found { folder: String, path: String, rel: String, single: bool, ino: String, mt: i64, ct: i64, bt: i64, files: Vec<F> }
#[derive(Default)] struct Diff { any: bool, files: bool, moved: bool, removed: Vec<Value>, added: Vec<Value>, modified: Vec<(Value, Value)>, now: Vec<Value> }
#[derive(Default, Debug)] struct Meta { s: BTreeMap<&'static str, String>, narrators: Vec<String>, genres: Vec<String>, tags: Vec<String>, authors: Vec<String>, series: Links, chapters: Vec<Value>, explicit: Option<bool>, abridged: Option<bool> }

// ---- Looking at the disk ----
pub fn stat(p: &Path) -> Option<(String, u64, i64, i64, i64)> {
    let m = std::fs::metadata(p).ok()?; let t = |t: std::io::Result<std::time::SystemTime>| t.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64);
    #[cfg(unix)] let (ino, ct) = { use std::os::unix::fs::MetadataExt; (m.ino().to_string(), m.ctime() * 1000 + m.ctime_nsec() / 1_000_000) };
    #[cfg(windows)] let known = crate::desk::number(p); #[cfg(not(any(unix, windows)))] let known: Option<u64> = None;
    // Where a disk gives files no number, the path stands in for one.
    #[cfg(not(unix))] let (ino, ct) = if let Some(n) = known { (n.to_string(), t(m.modified())) } else { use std::hash::{DefaultHasher, Hash, Hasher}; let mut h = DefaultHasher::new(); p.hash(&mut h); ((h.finish() >> 11).to_string(), t(m.modified())) };
    Some((ino, m.len(), t(m.modified()), ct, t(m.created())))
}
pub fn walk(dir: &Path, rel: &str, out: &mut Vec<String>) {
    let Ok(d) = std::fs::read_dir(dir) else { return }; let mut v: Vec<(String, bool)> = d.flatten().filter_map(|e| Some((e.file_name().into_string().ok()?, e.path().is_dir()))).collect(); v.sort();
    if !rel.is_empty() && v.iter().any(|x| x.0 == ".ignore") { return }
    for (n, is_dir) in v {
        if n.starts_with('.') || n.contains("@eaDir") || [".part", ".tmp", ".crdownload", ".download", ".bak", ".old", ".temp", ".tempfile", ".tempfile~"].contains(&text::ext(&n).to_lowercase().as_str()) { continue }
        let r = if rel.is_empty() { n.clone() } else { format!("{rel}/{n}") }; if is_dir { if rel.len() < 3000 { walk(&dir.join(&n), &r, out) } } else { out.push(r) }
    }
}
/// Decides which files belong together as one book or podcast. A `None` list means a single file by itself.
fn group(files: Vec<String>, book: bool, audio_only: bool) -> Vec<(String, Option<Vec<String>>)> {
    let mut files = files; files.sort_by_key(|f| f.matches('/').count()); let mut out: Vec<(String, Option<Vec<String>>)> = vec![]; let mut at: HashMap<String, usize> = HashMap::new();
    let media = |f: &str| match file_type(text::ext(f)) { "audio" => true, "ebook" => book && !audio_only, _ => false }; let (m, o): (Vec<_>, Vec<_>) = files.into_iter().filter(|f| f.contains('/') || (book && media(f))).partition(|f| media(f));
    'next: for f in m {
        let p: Vec<&str> = f.split('/').collect(); let n = p.len() - 1; if n == 0 { at.insert(f.clone(), out.len()); out.push((f, None)); continue }
        for i in 1..=n {
            let dir = p[..i].join("/"); let rest = p[i..].join("/"); if let Some(&k) = at.get(&dir) { if let Some(v) = &mut out[k].1 { v.push(rest) } continue 'next }
            if i == n || (i + 1 == n && re!(r"(?i)^(cd|dis[ck])\s*\d{1,3}$").is_match(p[i])) { at.insert(dir.clone(), out.len()); out.push((dir, Some(vec![rest]))); continue 'next }
        }
    }
    for f in o { let p: Vec<&str> = f.split('/').collect(); for i in 1..p.len() { if let Some(&k) = at.get(&p[..i].join("/")) { if let Some(v) = &mut out[k].1 { v.push(p[i..].join("/")) } break } } }
    out
}
fn build(app: &App, folder: &str, root: &str, rel: &str, files: Option<Vec<String>>) -> Option<Found> {
    let path = format!("{root}/{rel}"); let (ino, _, mt, ct, bt) = stat(&app.path(&path))?; let single = files.is_none(); let base = if single { root.to_string() } else { path.clone() };
    let files = files.unwrap_or_else(|| vec![rel.to_string()]).into_iter().filter_map(|r| { let (ino, size, mt, ct, bt) = stat(&app.path(&format!("{base}/{r}")))?; Some(F { rel: r, ino, size, mt, ct, bt }) }).collect();
    Some(Found { folder: folder.into(), path, rel: rel.into(), single, ino, mt, ct, bt, files })
}
impl Found {
    fn base(&self) -> &str { if self.single { &self.path[..self.path.len() - self.rel.len() - 1] } else { &self.path } }
    fn file(&self, f: &F) -> Value { let n = f.rel.rsplit('/').next().unwrap_or(""); json!({"ino": f.ino, "metadata": {"filename": n, "ext": text::ext(n), "path": format!("{}/{}", self.base(), f.rel), "relPath": f.rel, "size": f.size, "mtimeMs": f.mt, "ctimeMs": f.ct, "birthtimeMs": f.bt}, "isSupplementary": null, "addedAt": now(), "updatedAt": now(), "fileType": file_type(text::ext(n))}) }
}
fn m<'a>(f: &'a Value, k: &str) -> &'a str { f["metadata"][k].as_str().unwrap_or("") }
fn is(f: &Value, k: &str) -> bool { file_type(m(f, "ext")) == k }

// ---- Reading audio files ----
fn tag(t: &Map<String, Value>, keys: &[&str]) -> Option<String> { keys.iter().find_map(|k| t.iter().find(|(x, _)| x.eq_ignore_ascii_case(k)).and_then(|(_, v)| some(v.as_str()?))) }
const TAGS: &[(&str, &[&str])] = &[("tagAlbum", &["album", "talb", "tal"]), ("tagAlbumSort", &["album-sort", "tsoa"]), ("tagArtist", &["artist", "tpe1", "tp1"]), ("tagArtistSort", &["artist-sort", "tsop"]), ("tagGenre", &["genre", "tcon", "tco"]), ("tagTitle", &["title", "tit2", "tt2"]), ("tagTitleSort", &["title-sort", "tsot"]), ("tagSeries", &["series", "show", "mvnm"]), ("tagSeriesPart", &["series-part", "episode_id", "mvin", "part"]), ("tagGrouping", &["grouping", "grp1"]), ("tagTrack", &["track", "trck", "trk"]), ("tagDisc", &["discnumber", "disc", "disk", "tpos", "tpa"]), ("tagSubtitle", &["subtitle", "tit3", "tt3"]), ("tagAlbumArtist", &["albumartist", "album_artist", "tpe2"]), ("tagDate", &["date", "tyer", "tye"]), ("tagComposer", &["composer", "tcom", "tcm"]), ("tagPublisher", &["publisher", "tpub", "tpb"]), ("tagComment", &["comment", "comm", "com"]), ("tagDescription", &["description", "desc"]), ("tagEncoder", &["encoder", "tsse", "tss"]), ("tagEncodedBy", &["encoded_by", "tenc", "ten"]), ("tagIsbn", &["isbn"]), ("tagLanguage", &["language", "lang"]), ("tagASIN", &["asin", "audible_asin"]), ("tagItunesId", &["itunes-id"]), ("tagPodcastType", &["podcast-type"]), ("tagEpisodeType", &["episode-type"]), ("tagOverdriveMediaMarker", &["OverDrive MediaMarkers"]), ("tagOriginalYear", &["originalyear"]), ("tagReleaseCountry", &["MusicBrainz Album Release Country", "releasecountry"]), ("tagReleaseType", &["MusicBrainz Album Type", "releasetype", "musicbrainz_albumtype"]), ("tagReleaseStatus", &["MusicBrainz Album Status", "releasestatus", "musicbrainz_albumstatus"]), ("tagISRC", &["tsrc", "isrc"]), ("tagMusicBrainzTrackId", &["MusicBrainz Release Track Id", "musicbrainz_releasetrackid"]), ("tagMusicBrainzAlbumId", &["MusicBrainz Album Id", "musicbrainz_albumid"]), ("tagMusicBrainzAlbumArtistId", &["MusicBrainz Album Artist Id", "musicbrainz_albumartistid"]), ("tagMusicBrainzArtistId", &["MusicBrainz Artist Id", "musicbrainz_artistid"])];
/// Limits ffmpeg to local files that really are audio. Without this, a file posing as a playlist could make it open other files or addresses.
pub const SAFE: [&str; 4] = ["-protocol_whitelist", "file,pipe", "-format_whitelist", "concat,mov,mp4,m4a,3gp,3g2,mj2,mp3,aac,ogg,flac,wav,w64,aiff,asf,matroska,webm,ape,wv,tta,mpc,mpc8,ac3,eac3,dts,amr,amrnb,amrwb,caf,mpegts,ffmetadata,image2,image2pipe,jpeg_pipe,png_pipe,webp_pipe,gif_pipe,mjpeg,gif"];
/// Runs a program but gives up on it after a while, so one broken file can't stall a scan.
pub fn run(c: &mut Command, secs: u64) -> Option<Vec<u8>> {
    let mut p = c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?; let mut o = p.stdout.take()?; let t = std::thread::spawn(move || { let mut b = vec![]; let _ = o.by_ref().take(64 << 20).read_to_end(&mut b); b }); let end = Instant::now() + Duration::from_secs(secs);
    loop { match p.try_wait() { Ok(Some(s)) => { let b = t.join().ok()?; return s.success().then_some(b) } Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(8)), _ => { let _ = p.kill(); let _ = p.wait(); return None } } }
}
pub fn ffprobe(app: &App, path: &Path) -> Option<Value> { serde_json::from_slice(&run(Command::new(&app.ffprobe).args(SAFE).args(["-hide_banner", "-loglevel", "fatal", "-show_error", "-show_format", "-show_streams", "-show_chapters", "-print_format", "json"]).arg(path), 120)?).ok() }
/// Everything stored about one audio file. `title` helps find the track number in the file name.
fn probe(app: &App, file: &Value, title: Option<(&str, Option<&str>)>) -> Option<Value> {
    let d = ffprobe(app, &app.path(m(file, "path")))?; let streams = d["streams"].as_array()?; let kind = |k: &str| streams.iter().filter(move |s| s["codec_type"] == k).collect::<Vec<_>>(); let audio = kind("audio"); let a = *audio.iter().find(|s| audio.len() > 1 && s["disposition"]["default"] == 1).or(audio.first())?;
    let empty = Map::new(); let st = a["tags"].as_object().unwrap_or(&empty); let tags = d["format"]["tags"].as_object().unwrap_or(st); let n = |v: &Value| js_num(v);
    let bps = tag(st, &["BPS"]).or(tag(st, &["BPS-eng"])).or(tag(st, &["BPS_eng"])).and_then(|s| s.parse::<f64>().ok()); let rate = n(&a["bit_rate"]).filter(|r| *r != 0.0).or(bps).or(n(&d["format"]["bit_rate"]).filter(|r| *r != 0.0)).unwrap_or(112000.0);
    let mut mt = Map::new(); for (k, keys) in TAGS { if let Some(v) = tag(tags, keys) { mt.insert(k.to_string(), json!(v)); } } let part = |k: &str| mt.get(k).and_then(Value::as_str).and_then(|t| t.split('/').next()?.trim().parse::<f64>().ok()).map(|n| n.trunc() as i64);
    let mut ch: Vec<(f64, f64, String)> = d["chapters"].as_array().into_iter().flatten().map(|c| (n(&c["start_time"]).unwrap_or(0.0), n(&c["end_time"]).unwrap_or(0.0), c["tags"]["title"].as_str().unwrap_or("").trim().to_string())).collect(); ch.sort_by(|x, y| x.0.total_cmp(&y.0));
    let (mut track, mut disc) = (None, None);
    if let Some((t, year)) = title {
        let mut b = text::stem(m(file, "filename")).to_string(); if !t.is_empty() { b = b.replacen(t, "", 1) } if let Some(y) = year { b = b.replacen(y, "", 1) }
        if let Some(c) = re!(r"(?i)\b(disc|cd) ?(\d\d?)\b").captures(&b) { disc = c[2].parse::<i64>().ok(); let g = c.get(0).unwrap(); let (x, y) = (g.start(), g.end()); b.replace_range(x..y, "") }
        if let Some(c) = m(file, "path").rsplit('/').nth(1).and_then(|p| re!(r"(?i)^(?:cd|dis[ck])\s*(\d{1,3})$").captures(p)) { disc = c[1].parse().ok() } track = re!(r"\d{1,4}").find(&b).and_then(|x| x.as_str().parse::<i64>().ok());
    }
    let s = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_string); let e = m(file, "ext").trim_start_matches('.').to_lowercase();
    Some(json!({"index": null, "ino": file["ino"], "metadata": file["metadata"], "addedAt": now(), "updatedAt": now(), "trackNumFromMeta": part("tagTrack"), "discNumFromMeta": part("tagDisc"), "trackNumFromFilename": track, "discNumFromFilename": disc, "manuallyVerified": false, "exclude": false, "error": null, "format": s(&d["format"]["format_long_name"]).unwrap_or("Unknown".into()), "duration": numo(n(&d["format"]["duration"])), "bitRate": num(rate), "language": tag(st, &["language"]), "codec": s(&a["codec_name"]), "timeBase": s(&a["time_base"]), "channels": a["channels"], "channelLayout": s(&a["channel_layout"]).map(|l| l.split('(').next().unwrap_or("").to_string()), "chapters": ch.iter().enumerate().map(|(i, c)| json!({"start": num(c.0), "end": num(c.1), "title": c.2, "id": i})).collect::<Vec<_>>(), "embeddedCoverArt": kind("video").first().and_then(|v| s(&v["codec_name"])), "metaTags": mt, "mimeType": match crate::api::mime(&e) { t if t.starts_with("audio/") && e != "wav" => t, _ => "audio/mpeg" }}))
}
/// Reads several files at once, but never more than a small machine can take.
fn probe_all(app: &App, files: &[Value], title: Option<(&str, Option<&str>)>) -> Vec<Value> {
    let next = AtomicUsize::new(0); let out = Mutex::new(vec![]); let n = std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 6).min(files.len());
    std::thread::scope(|s| { for _ in 0..n { s.spawn(|| loop { let i = next.fetch_add(1, Ordering::Relaxed); let Some(f) = files.get(i) else { break }; match probe(app, f, title) { Some(v) => out.lock().unwrap_or_else(|e| e.into_inner()).push((i, v)), None => crate::failed!("Can't read audio from {}", m(f, "path")) } }); } });
    let mut v = out.into_inner().unwrap(); v.sort_by_key(|x| x.0); v.into_iter().map(|x| x.1).collect()
}
/// The file and audio descriptions for one new file inside an item.
pub fn single(app: &App, path: &str, rel: &str) -> Option<(Value, Value)> { let (ino, size, mt, ct, bt) = stat(&app.path(path))?; let f = Found { folder: String::new(), path: path.strip_suffix(rel)?.trim_end_matches('/').into(), rel: String::new(), single: false, ino: String::new(), mt, ct, bt, files: vec![] }; let j = f.file(&F { rel: rel.into(), ino, size, mt, ct, bt }); let mut a = probe(app, &j, None)?; a["index"] = json!(1); Some((j, a)) }
fn track_order(v: &mut [Value]) {
    let all = |k: &str| { let mut n: Vec<i64> = v.iter().filter_map(|a| a[k].as_i64()).collect(); n.sort(); n }; let seq = |n: &[i64]| n.len() == v.len() && !n.is_empty() && n.windows(2).all(|w| w[1] - w[0] <= 1); let uniq = |k: &str| { let mut n = all(k); n.dedup(); n.len() };
    let disc = if seq(&all("discNumFromMeta")) { Some("discNumFromMeta") } else if seq(&all("discNumFromFilename")) { Some("discNumFromFilename") } else { None }; let track = if uniq("trackNumFromFilename") > uniq("trackNumFromMeta") { "trackNumFromFilename" } else { "trackNumFromMeta" };
    let g = |a: &Value, k: &str| a[k].as_i64().unwrap_or(0); v.sort_by_key(|a| (disc.map_or(0, |d| g(a, d)), g(a, track))); for (i, a) in v.iter_mut().enumerate() { a["index"] = json!(i + 1) }
}
fn genres(s: &str) -> Vec<String> { for p in ["/", ";"] { if s.contains(p) { return s.split(p).filter_map(some).collect() } } vec![s.to_string()] }
fn total(v: &[Value]) -> f64 { v.iter().filter_map(|a| a["duration"].as_f64()).sum() }

fn chapters(title: &str, v: &[Value]) -> Vec<Value> {
    if let Some(c) = overdrive(v) { return c } let ch = |a: &Value| a["chapters"].as_array().cloned().unwrap_or_default(); let first = ch(&v[0]);
    if !first.is_empty() {
        let same = v.len() > 1 && { let b = ch(&v[1]); b.len() == first.len() && first.iter().zip(&b).all(|(x, y)| x["title"] == y["title"] && x["start"] == y["start"]) }; if v.len() == 1 || same { return first }
        let (mut out, mut at): (Vec<Value>, f64) = (vec![], 0.0);
        for a in v { let Some(d) = a["duration"].as_f64().filter(|d| *d > 0.0) else { continue }; for mut c in ch(a) { let (s, e) = (c["start"].as_f64().unwrap_or(0.0), c["end"].as_f64().unwrap_or(0.0)); if e - s < 0.1 { continue } c["id"] = json!(out.len()); c["start"] = num(s + at); c["end"] = num(e + at); out.push(c) } at += d }
        return out;
    }
    if v.len() < 2 { return vec![] } let t = |a: &Value| a["metaTags"]["tagTitle"].as_str().filter(|t| *t != title).map(str::to_string); let tags = v.iter().filter_map(t).collect::<HashSet<_>>().len() == v.len(); let (mut out, mut at) = (vec![], 0.0);
    for a in v { let Some(d) = a["duration"].as_f64().filter(|d| *d > 0.0) else { continue }; out.push(json!({"id": out.len(), "start": num(at), "end": num(at + d), "title": if tags { t(a).unwrap_or_default() } else { text::stem(m(a, "filename")).to_string() }})); at += d } out
}
fn overdrive(v: &[Value]) -> Option<Vec<Value>> {
    let marks: Vec<Xml> = v.iter().filter_map(|a| Xml::parse(a["metaTags"]["tagOverdriveMediaMarker"].as_str()?)).collect(); if marks.is_empty() || marks.len() != v.len() { return None } let (mut out, mut at): (Vec<(f64, String)>, f64) = (vec![], 0.0);
    for (a, x) in v.iter().zip(&marks) { for c in x.all("Marker") { let n = c.get("Name").unwrap_or(""); if re!(r"([(]\d|[cC]ontinued)").is_match(n) { continue } let t = c.get("Time").unwrap_or("0").split(':').fold(0.0, |s, p| s * 60.0 + p.trim().parse::<f64>().unwrap_or(0.0)); out.push((at + t, n.to_string())) } at += a["duration"].as_f64().unwrap_or(0.0) }
    Some((0..out.len()).map(|i| json!({"id": i, "start": num(out[i].0), "end": num(out.get(i + 1).map_or(at, |n| n.0)), "title": out[i].1})).collect())
}

// ---- Details from tags and nearby files ----
impl Meta {
    fn set(&mut self, k: &'static str, v: Option<String>) { if let Some(v) = v.filter(|v| !v.is_empty()) { self.s.insert(k, v); } }
    fn get(&self, k: &str) -> Option<&str> { self.s.get(k).map(String::as_str) }
    fn list(old: &mut Vec<String>, new: Vec<String>) { if !new.is_empty() { *old = new } }
    fn folder(&mut self, f: &text::Folder) { self.set("title", Some(f.title.clone())); self.set("subtitle", f.subtitle.clone()); self.set("publishedYear", f.year.clone()); self.set("asin", f.asin.clone()); Self::list(&mut self.authors, f.authors.clone()); Self::list(&mut self.narrators, f.narrators.clone()); if let Some(s) = &f.series { self.series = vec![(s.clone(), f.sequence.clone())] } }
    fn tags(&mut self, v: &[Value]) {
        let t = v[0]["metaTags"].clone(); let g = |k: &str| t[k].as_str().and_then(some); let title = self.get("title").unwrap_or("").to_string();
        for (k, a, b) in [("description", "tagDescription", "tagComment"), ("publisher", "tagPublisher", ""), ("publishedYear", "tagDate", ""), ("subtitle", "tagSubtitle", ""), ("title", "tagAlbum", "tagTitle"), ("isbn", "tagIsbn", ""), ("language", "tagLanguage", ""), ("asin", "tagASIN", "")] { self.set(k, g(a).or(g(b))) }
        if let Some(n) = g("tagComposer") { self.narrators = text::names(&n) } if let Some(n) = g("tagArtist").or(g("tagAlbumArtist")) { self.authors = text::names(&n) } if let Some(n) = g("tagGenre") { self.genres = genres(&n) }
        if let Some(s) = g("tagSeries") {
            let split = |s: &str| s.split(';').filter_map(some).collect::<Vec<_>>(); let p = g("tagSeriesPart"); let (a, b) = (split(&s), p.as_deref().map(split).unwrap_or_default());
            self.series = if s.contains(';') && a.len() > 1 && a.len() == b.len() { a.into_iter().zip(b).map(|(a, b)| (a, Some(b))).collect() } else { vec![(s, p)] }
        } else if let Some(s) = g("tagGrouping") { let v: Links = s.split(';').filter_map(some).map(|s| text::series(&s)).collect(); if !v.is_empty() { self.series = v } }
        let c = chapters(&title, v); if !c.is_empty() { self.chapters = c }
    }
    fn nfo(&mut self, s: &str) {
        let (mut desc, mut lines): (bool, Vec<&str>) = (false, vec![]); let list = |v: &str| v.split(',').filter_map(some).collect::<Vec<_>>(); let (mut name, mut seq) = (None, None);
        for l in s.lines() {
            if re!(r"(?i)^\s*book description\s*$").is_match(l) { desc = true; continue } if desc { if !re!(r"^\s*=+\s*$").is_match(l) { lines.push(l) } continue }
            let Some((k, v)) = l.split_once(':') else { continue }; let v = v.trim(); if v.is_empty() { continue } let own = Some(v.to_string());
            match k.trim().to_lowercase().as_str() {
                "title" => match v.split_once(": ") { Some((a, b)) => { self.set("title", some(a)); self.set("subtitle", some(b)) } None => self.set("title", own) },
                "author" => self.authors = list(v), "narrator" | "read by" => self.narrators = list(v), "series name" => name = own, "position in series" => seq = own, "genre" => self.genres = list(v), "tags" => self.tags = list(v),
                "copyright" | "audible.com release" | "audiobook copyright" | "book copyright" | "recording copyright" | "release date" | "date" => self.set("publishedYear", re!(r"\d{4}").find_iter(v).last().map(|m| m.as_str().to_string())),
                "unabridged" => if !v.eq_ignore_ascii_case("yes") { self.abridged = Some(true) }, "abridged" => if !v.eq_ignore_ascii_case("no") { self.abridged = Some(true) },
                "publisher" => self.set("publisher", own), "asin" => self.set("asin", own), "isbn" | "isbn-10" | "isbn-13" => self.set("isbn", own), "language" | "lang" => self.set("language", own), _ => {}
            }
        }
        self.set("description", some(&lines.join("\n"))); if let Some(n) = name { self.series = vec![(n, seq)] }
    }
    fn opf(&mut self, package: &Xml) {
        let Some(x) = package.child("metadata") else { return }; let mut refs: HashMap<(&str, &str), &str> = HashMap::new(); let metas: Vec<&Xml> = x.kids.iter().filter(|k| k.local() == "meta").collect();
        for k in &metas { if k.attr("name").is_none() && let (Some(r), Some(p)) = (k.attr("refines"), k.attr("property")) { refs.insert((r.trim_start_matches('#'), p), &k.text); } }
        let ns = |k: &Xml, a: &str| { let p = k.attrs.iter().find_map(|a| a.0.strip_prefix("xmlns:")).unwrap_or("opf"); k.attr(&format!("{p}:{a}")).map(str::to_string) };
        let who = |role: &str| text::dedupe(x.all("dc:creator").filter(|c| !c.attrs.is_empty() && c.attr("id").and_then(|i| refs.get(&(i, "role")).map(|r| r.to_string())).or(ns(c, "role")).as_deref() == Some(role)).map(|c| c.text.clone()));
        Self::list(&mut self.authors, who("aut")); let mut nrt = who("nrt"); if nrt.is_empty() && let Some(c) = metas.iter().find(|k| k.attr("name") == Some("calibre:user_metadata:#narrators")).and_then(|k| k.attr("content")) && let Ok(j) = serde_json::from_str::<Value>(c) { nrt = j["#value#"].as_array().into_iter().flatten().filter_map(|v| some(v.as_str()?)).collect() } Self::list(&mut self.narrators, nrt);
        for (k, t) in [("title", "dc:title"), ("subtitle", "dc:subtitle"), ("publisher", "dc:publisher"), ("language", "dc:language")] { self.set(k, x.get(t).map(str::to_string)) }
        self.set("publishedYear", x.get("dc:date").and_then(|d| d.split('-').next()).filter(|y| y.len() == 4 && y.parse::<u32>().is_ok()).map(Into::into)); self.set("description", x.get("dc:description").map(|d| model::plain(&d.replace("&lt;", "<").replace("&gt;", ">"))));
        for (k, s) in [("isbn", "ISBN"), ("asin", "ASIN")] { self.set(k, x.all("dc:identifier").find(|i| ns(i, "scheme").as_deref() == Some(s)).map(|i| i.text.clone())) }
        let plain = |t: &str| { let mut v: Vec<String> = vec![]; for k in x.all(t) { if k.attrs.is_empty() && !k.text.is_empty() && !v.contains(&k.text) { v.push(k.text.clone()) } } v }; Self::list(&mut self.genres, plain("dc:subject")); Self::list(&mut self.tags, plain("dc:tag"));
        let mut s: Links = vec![]; for (i, k) in metas.iter().enumerate() { if k.attr("name") == Some("calibre:series") && let Some(n) = k.attr("content").and_then(some) { s.push((n, metas.get(i + 1).filter(|k| k.attr("name") == Some("calibre:series_index")).and_then(|k| k.attr("content")).and_then(some))) } }
        if s.len() == 1 && s[0].1.is_none() { s[0].1 = metas.iter().find(|k| k.attr("name") == Some("calibre:series_index")).and_then(|k| k.attr("content")).and_then(some) } if !s.is_empty() { self.series = s }
    }
    /// A metadata.json written by Audiobookshelf, or the same thing made from what is already stored.
    fn saved(&mut self, j: &Value) {
        let mut j = j.clone(); if let Some(o) = j.as_object_mut().and_then(|o| o.shift_remove("metadata")).and_then(|v| v.as_object().cloned()) { for (k, v) in o { j[match k.as_str() { "feedUrl" => "feedURL", "imageUrl" => "imageURL", "itunesPageUrl" => "itunesPageURL", "type" => "podcastType", k => k }] = v } }
        let t = |v: &Value| match v { Value::String(s) => Some(s.clone()), Value::Number(n) => Some(n.to_string()), _ => None };
        for k in ["title", "subtitle", "publishedYear", "publishedDate", "publisher", "description", "isbn", "asin", "language", "author", "releaseDate", "feedURL", "imageURL", "itunesPageURL", "itunesId", "itunesArtistId", "podcastType"] { if let Some(v) = t(&j[k]) { self.s.insert(k, v); } }
        let l = |k: &str| text::dedupe(j[k].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(Into::into))); for (k, v) in [("tags", &mut self.tags), ("genres", &mut self.genres), ("authors", &mut self.authors), ("narrators", &mut self.narrators)] { Self::list(v, l(k)) }
        let s: Links = l("series").iter().map(|s| text::series(s)).collect(); if !s.is_empty() { self.series = s } let b = |v: &Value| v.as_bool().or_else(|| v.as_str().and_then(|s| s.to_lowercase().parse().ok())); self.explicit = b(&j["explicit"]).or(self.explicit); self.abridged = b(&j["abridged"]).or(self.abridged);
        if let Some(c) = j["chapters"].as_array().filter(|c| !c.is_empty() && c.iter().all(|c| js_num(&c["start"]).is_some() && js_num(&c["end"]).is_some() && c["title"].is_string())) { self.chapters = c.iter().enumerate().map(|(i, c)| json!({"id": i, "start": c["start"], "end": c["end"], "title": c["title"]})).collect() }
    }
    fn stored(i: &Item) -> Value { let l = |s: &S| model::list(s); match &i.media {
        Media::Book(b) => json!({"title": b.title, "subtitle": b.subtitle, "publishedYear": b.published_year, "publishedDate": b.published_date, "publisher": b.publisher, "description": b.description, "isbn": b.isbn, "asin": b.asin, "language": b.language, "tags": l(&b.tags), "genres": l(&b.genres), "narrators": l(&b.narrators), "authors": b.authors.iter().map(|a| &a.1).collect::<Vec<_>>(), "explicit": b.explicit.unwrap_or(false), "abridged": b.abridged.unwrap_or(false), "chapters": l(&b.chapters)}),
        Media::Podcast(p) => json!({"title": p.title, "author": p.author, "description": p.description, "releaseDate": p.release_date, "feedURL": p.feed_url, "imageURL": p.image_url, "itunesPageURL": p.itunes_page, "itunesId": p.itunes_id, "itunesArtistId": p.itunes_artist, "language": p.language, "podcastType": p.kind, "tags": l(&p.tags), "genres": l(&p.genres), "explicit": p.explicit.unwrap_or(false)}) } }
}
fn read(app: &App, f: &Value) -> Option<String> { let p = app.path(m(f, "path")); if std::fs::metadata(&p).ok()?.len() > 8 << 20 { return None } std::fs::read(p).ok().map(|b| String::from_utf8_lossy(&b).into_owned()).filter(|s| !s.is_empty()) }
pub fn unzip(app: &App, f: &Value) -> Option<zip::ZipArchive<std::fs::File>> { zip::ZipArchive::new(std::fs::File::open(app.path(m(f, "path"))).ok()?).ok() }
pub fn entry(z: &mut zip::ZipArchive<std::fs::File>, n: &str) -> Option<Vec<u8>> { let mut b = vec![]; z.by_name(n).ok()?.take(40 << 20).read_to_end(&mut b).ok()?; Some(b) }
/// Details and cover from inside an EPUB or CBZ.
fn ebook(app: &App, f: &Value) -> Option<(Meta, Option<Vec<u8>>)> {
    let mut z = unzip(app, f)?; let mut t = Meta::default(); let xml = |b: Vec<u8>| Xml::parse(&String::from_utf8_lossy(&b));
    match m(f, "ext").to_lowercase().as_str() {
        ".epub" => {
            let c = xml(entry(&mut z, "META-INF/container.xml")?)?; let p = c.child("rootfiles")?.child("rootfile")?.attr("full-path")?.to_string(); let x = xml(entry(&mut z, &p)?)?; t.opf(&x);
            let items: Vec<&Xml> = x.child("manifest").map(|m| m.kids.iter().filter(|k| k.local() == "item").collect()).unwrap_or_default(); let cid = x.child("metadata").and_then(|m| m.kids.iter().find(|k| k.local() == "meta" && k.attr("name") == Some("cover"))).and_then(|k| k.attr("content"));
            let img = items.iter().find(|i| cid.is_some() && i.attr("id") == cid).or(items.iter().find(|i| i.attr("properties").is_some_and(|p| p.split(' ').any(|x| x == "cover-image")))).or(items.iter().find(|i| i.attr("media-type").is_some_and(|m| m.starts_with("image/")))).and_then(|i| i.attr("href"));
            let cover = img.and_then(|h| { let mut v: Vec<&str> = p.split('/').collect(); v.pop(); let h2 = crate::unescape(h); for s in h2.split('/') { match s { ".." => { v.pop(); } "." | "" => {} s => v.push(s) } } let n = v.join("/"); entry(&mut z, &n) }); Some((t, cover))
        }
        ".cbz" => {
            let mut n: Vec<String> = z.file_names().flatten().map(Into::into).collect(); n.sort_by(|a, b| natural(a, b)); if let Some(x) = entry(&mut z, "ComicInfo.xml").and_then(xml) { let g = |k: &str| x.child(k).and_then(|k| some(&k.text)); if let Some(s) = g("Series") { let q = g("Number"); t.set("title", Some(q.as_ref().map_or(s.clone(), |q| format!("{s} {q}")))); t.series = vec![(s, q)] } t.set("description", g("Summary")) }
            let c = n.iter().find(|n| file_type(text::ext(n)) == "image").cloned().and_then(|n| entry(&mut z, &n)); Some((t, c))
        }
        _ => None,
    }
}
fn cover_file(files: &[Value]) -> Option<String> { let v: Vec<&Value> = files.iter().filter(|f| is(f, "image")).collect(); v.iter().find(|f| re!(r"/cover\.[^./]*$").is_match(m(f, "path"))).or(v.first()).map(|f| m(f, "path").to_string()) }
fn book_meta(app: &App, l: &Library, f: &Found, files: &[Value], audio: &[Value], eb: Option<&Meta>, old: Option<&Item>) -> Meta {
    let sub = app.settings.read().unwrap_or_else(|e| e.into_inner())["scannerParseSubtitle"] == true; let folder = if f.single { text::Folder { title: text::stem(&f.rel).into(), ..Default::default() } } else { text::folder(&f.rel, sub) }; let mut t = Meta::default(); t.s.insert("title", folder.title.clone());
    let order: Vec<String> = l.settings["metadataPrecedence"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(Into::into)).collect()).unwrap_or_else(|| ORDER.map(String::from).to_vec()); let named = |n: &str| files.iter().find(|x| m(x, "filename") == n); let ext = |e: &str| files.iter().find(|x| m(x, "ext").eq_ignore_ascii_case(e));
    for o in &order { match o.as_str() {
        "folderStructure" => t.folder(&folder),
        "audioMetatags" => if !audio.is_empty() { t.tags(audio) } else if let Some(e) = eb { for (k, v) in &e.s { t.s.insert(k, v.clone()); } Meta::list(&mut t.authors, e.authors.clone()); Meta::list(&mut t.narrators, e.narrators.clone()); Meta::list(&mut t.genres, e.genres.clone()); Meta::list(&mut t.tags, e.tags.clone()); if !e.series.is_empty() { t.series = e.series.clone() } },
        "nfoFile" => if let Some(s) = ext(".nfo").and_then(|x| read(app, x)) { t.nfo(&s) },
        "txtFiles" => { if let Some(s) = named("desc.txt").and_then(|x| read(app, x)) { t.set("description", some(&s)) } if let Some(s) = named("reader.txt").and_then(|x| read(app, x)).and_then(|s| some(s.lines().next()?)) { t.narrators = text::names(&s) } }
        "opfFile" => if let Some(x) = ext(".opf").and_then(|x| read(app, x)).and_then(|s| Xml::parse(&s)) && x.local() == "package" { t.opf(&x) },
        // What is already stored wins over tags, so edits survive a rescan.
        "absMetadata" => if let Some(j) = named("metadata.json").and_then(|x| read(app, x)).and_then(|s| serde_json::from_str(&s).ok()) { t.saved(&j) } else if let Some(i) = old { t.saved(&Meta::stored(i)); if let Media::Book(b) = &i.media && !b.series.is_empty() { t.series = b.series.iter().map(|s| (s.name.clone(), s.sequence.clone())).collect() } }, _ => {}
    } }
    if let Some(d) = t.s.get_mut("description") { *d = text::sanitize(d) } t.authors = text::dedupe(std::mem::take(&mut t.authors)); let mut seen = HashSet::new(); t.series.retain(|s| !s.0.is_empty() && seen.insert(s.0.clone())); t
}

// ---- Covers ----
/// Pictures taken from inside a file live in artwork.db, under a path that only looks like a file.
pub fn stored_path(item: &str, data: &[u8]) -> String { format!("/metadata/items/{item}/cover.{}", if data.starts_with(b"\x89PNG") { "png" } else if data.starts_with(b"RIFF") { "webp" } else { "jpg" }) }
fn cover_there(app: &App, item: &str, p: &str) -> bool { app.path(p).is_file() || (p.contains(item) && app.art.has("item", item)) }
fn embedded(app: &App, item: &str, audio: &[Value], eb: Option<Vec<u8>>) -> Option<String> {
    let from_audio = audio.iter().find(|a| a["embeddedCoverArt"].is_string()).and_then(|a| run(Command::new(&app.ffmpeg).args(["-loglevel", "error", "-nostdin"]).args(SAFE).arg("-i").arg(app.path(m(a, "path"))).args(["-map", "0:v:0", "-frames:v", "1", "-c:v", "copy", "-f", "image2pipe", "-"]), 60));
    for d in [from_audio, eb].into_iter().flatten() { let p = stored_path(item, &d); if let Ok(Some(_)) = app.art.store("item", item, &p, &d) { return Some(p) } } None
}

// ---- Saving ----
struct Row { found_missing: bool, folder: S, ino: S, path: S, rel: S, single: bool, times: [Option<i64>; 3], files: Vec<Value> }
fn row(app: &App, item: &str) -> Res<Row> { Ok(app.db.read().query_row("SELECT isMissing,libraryFolderId,ino,path,relPath,isFile,mtime,ctime,birthtime,libraryFiles FROM libraryItems WHERE id=?1", [item], |r| Ok(Row { found_missing: r.get::<_, Option<bool>>(0)?.unwrap_or(false), folder: r.get(1)?, ino: r.get(2)?, path: r.get(3)?, rel: r.get(4)?, single: r.get::<_, Option<bool>>(5)?.unwrap_or(false), times: [ms(r.get(6)?), ms(r.get(7)?), ms(r.get(8)?)], files: match parse(&r.get(9)?, json!([])) { Value::Array(a) => a, _ => vec![] } }))?) }
/// Compares what is stored with what is on disk, and saves the difference.
fn compare(app: &App, item: &str, f: &Found) -> Res<Diff> {
    let o = row(app, item)?; let mut d = Diff { moved: o.path.as_deref() != Some(&f.path) || o.rel.as_deref() != Some(&f.rel), ..Default::default() }; d.any = d.moved || o.found_missing || o.folder.as_deref() != Some(&f.folder) || o.ino.as_deref() != Some(&f.ino) || o.single != f.single || o.times != [Some(f.mt), Some(f.ct), Some(f.bt)];
    let mut fresh: Vec<Option<Value>> = f.files.iter().map(|x| Some(f.file(x))).collect(); let by_path: HashMap<String, usize> = fresh.iter().enumerate().map(|(i, v)| (m(v.as_ref().unwrap(), "path").to_string(), i)).collect(); let by_ino: HashMap<String, usize> = f.files.iter().enumerate().map(|(i, x)| (x.ino.clone(), i)).collect();
    for old in o.files {
        let k = by_path.get(m(&old, "path")).or(old["ino"].as_str().and_then(|i| by_ino.get(i))).copied(); let Some(mut new) = k.and_then(|k| fresh[k].take()) else { d.removed.push(old); d.files = true; continue };
        if ["filename", "ext", "path", "relPath", "size", "mtimeMs", "ctimeMs", "birthtimeMs"].iter().all(|k| old["metadata"][*k] == new["metadata"][*k]) && old["ino"] == new["ino"] { d.now.push(old); continue }
        new["isSupplementary"] = old["isSupplementary"].clone(); new["addedAt"] = old["addedAt"].clone(); d.files = true; d.now.push(new.clone()); d.modified.push((old, new));
    }
    for mut n in fresh.into_iter().flatten() { if is(&n, "ebook") { n["isSupplementary"] = json!(true) } d.files = true; d.now.push(n.clone()); d.added.push(n) }
    d.any |= d.files; if d.any { save_item(app, item, f, &d.now, false)? } Ok(d)
}
fn save_item(app: &App, item: &str, f: &Found, files: &[Value], missing: bool) -> Res<()> {
    let t = date_text(now()); let size: i64 = files.iter().filter_map(|x| x["metadata"]["size"].as_i64()).sum();
    app.db.write().execute("UPDATE libraryItems SET libraryFolderId=?2,ino=?3,path=?4,relPath=?5,isFile=?6,mtime=?7,ctime=?8,birthtime=?9,isMissing=?10,libraryFiles=?11,size=?12,lastScan=?13,lastScanVersion=?14,updatedAt=?13 WHERE id=?1", params![item, f.folder, f.ino, f.path, f.rel, f.single, date_text(f.mt), date_text(f.ct), date_text(f.bt), missing, json!(files).to_string(), size, t, crate::ABS_VERSION])?; Ok(())
}
/// Reads new and changed audio files. A file that only moved keeps what is known about it.
fn refresh_audio(app: &App, have: &mut Vec<Value>, d: &Diff, title: Option<(&str, Option<&str>)>) -> bool {
    let aud = |v: &Value| is(v, "audio"); let gone: Vec<&Value> = d.removed.iter().filter(|x| aud(x)).collect(); let before = have.len(); have.retain(|a| !gone.iter().any(|g| m(g, "path") == m(a, "path") || g["ino"] == a["ino"])); let mut any = have.len() != before; let mut todo = vec![];
    for (old, new) in d.modified.iter().filter(|x| aud(&x.1)) {
        let k = have.iter().position(|a| m(a, "path") == m(old, "path")).or(have.iter().position(|a| a["ino"] == old["ino"])); let same = old["metadata"]["size"] == new["metadata"]["size"] && old["metadata"]["mtimeMs"] == new["metadata"]["mtimeMs"];
        match k { Some(k) if same => { have[k]["ino"] = new["ino"].clone(); have[k]["metadata"] = new["metadata"].clone(); any = true }
            Some(k) => if let Some(mut a) = probe(app, new, title) { for x in ["addedAt", "manuallyVerified", "exclude"] { a[x] = have[k][x].clone() } have[k] = a; any = true }, None => todo.push(new.clone()) }
    }
    todo.extend(d.now.iter().filter(|f| aud(f) && !d.modified.iter().any(|x| x.1["ino"] == f["ino"]) && !have.iter().any(|a| a["ino"] == f["ino"])).cloned()); if !todo.is_empty() { let v = probe_all(app, &todo, title); any |= !v.is_empty(); have.extend(v) } any
}
fn pick_ebook(l: &Library, files: &[Value]) -> Option<Value> { if l.settings["audiobooksOnly"] == true { return None } let v: Vec<&Value> = files.iter().filter(|f| is(f, "ebook")).collect(); v.iter().find(|f| m(f, "ext").eq_ignore_ascii_case(".epub")).or(v.first()).map(|f| { let mut e = (*f).clone(); e["isSupplementary"] = Value::Null; e["ebookFormat"] = json!(m(f, "ext").trim_start_matches('.').to_lowercase()); e }) }
fn mark_extra(files: &mut [Value], eb: Option<&Value>) -> bool { let mut any = false; for f in files.iter_mut().filter(|f| is(f, "ebook")) { let x = json!(eb.is_none_or(|e| e["ino"] != f["ino"])); if f["isSupplementary"] != x { f["isSupplementary"] = x; any = true } } any }
fn text_of(v: &[String]) -> String { json!(v).to_string() }
const SKEYS: [&str; 9] = ["title", "subtitle", "publishedYear", "publishedDate", "publisher", "description", "isbn", "asin", "language"];

fn rescan_book(app: &App, l: &Library, item: &str, f: &Found, d: &mut Diff, ch: &mut Changed) -> Res<bool> {
    let Some(old) = model::item(&app.db.read(), item)? else { return Ok(false) }; let Media::Book(b) = &old.media else { return Ok(false) }; let folder = text::folder(&f.rel, false); let title = Some((folder.title.as_str(), folder.year.as_deref())); let mut audio = b.audio_files(); let mut changed = false;
    if d.files || d.now.iter().filter(|x| is(x, "audio")).count() != audio.len() { if refresh_audio(app, &mut audio, d, title) { if !audio.iter().any(|a| a["manuallyVerified"] == true) { track_order(&mut audio) } else { for (i, a) in audio.iter_mut().filter(|a| a["exclude"] != true).enumerate() { a["index"] = json!(i + 1) } } changed = true } }
    let mut cover = b.cover.clone().filter(|c| !c.is_empty()); if let Some(c) = &cover { if let Some((_, n)) = d.modified.iter().find(|x| m(&x.0, "path") == c) { app.art.forget("item", item); cover = Some(m(n, "path").into()); changed = true } else if !cover_there(app, item, c) { cover = None } }
    let near = cover_file(&d.now); if cover.is_none() && near.is_some() { cover = near; app.art.forget("item", item) }
    let ebooks: Vec<&Value> = d.now.iter().filter(|x| is(x, "ebook")).collect(); let mut eb = Some(parse(&b.ebook, Value::Null)).filter(|e| !e.is_null() && l.settings["audiobooksOnly"] != true);
    if let Some(e) = &mut eb { match ebooks.iter().find(|x| m(x, "path") == m(e, "path")).or(ebooks.iter().find(|x| x["ino"] == e["ino"])) { Some(x) if x["ino"] == e["ino"] && x["metadata"] == e["metadata"] => {} Some(x) => { let mut n = (*x).clone(); n["isSupplementary"] = Value::Null; n["ebookFormat"] = json!(m(x, "ext").trim_start_matches('.').to_lowercase()); *e = n } None => eb = None } } if eb.is_none() { eb = pick_ebook(l, &d.now) }
    let inside = eb.as_ref().and_then(|e| ebook(app, e)); let t = book_meta(app, l, f, &d.now, &audio, inside.as_ref().map(|x| &x.0), Some(&old)); if cover.is_none() { cover = embedded(app, item, &audio, inside.and_then(|x| x.1)) }
    let had: HashMap<&str, &S> = HashMap::from([("title", &b.title), ("subtitle", &b.subtitle), ("publishedYear", &b.published_year), ("publishedDate", &b.published_date), ("publisher", &b.publisher), ("description", &b.description), ("isbn", &b.isbn), ("asin", &b.asin), ("language", &b.language)]);
    let set = |a: &S, n: &[String]| { let o = model::strings(a); if n.is_empty() || (o.iter().collect::<HashSet<_>>() == n.iter().collect::<HashSet<_>>()) { None } else { Some(text_of(n)) } }; let (nar, gen_, tag_) = (set(&b.narrators, &t.narrators), set(&b.genres, &t.genres), set(&b.tags, &t.tags)); let chap = (!t.chapters.is_empty() && model::list(&b.chapters) != json!(t.chapters)).then(|| json!(t.chapters).to_string());
    let str_changed = SKEYS.iter().any(|k| t.get(k).is_some() && t.get(k) != had[k].as_deref()); let flags = (t.explicit.is_some() && t.explicit != b.explicit) || (t.abridged.is_some() && t.abridged != b.abridged); let eb_text = eb.as_ref().map(Value::to_string); let eb_changed = eb.clone().unwrap_or(Value::Null) != parse(&b.ebook, Value::Null);
    let dirty = changed || str_changed || flags || nar.is_some() || gen_.is_some() || tag_.is_some() || chap.is_some() || cover != b.cover.clone().filter(|c| !c.is_empty()) || eb_changed;
    { let mut c = app.db.write(); let x = c.transaction()?;
      if !t.authors.is_empty() { edit::set_authors(&x, &l.id, &b.id, &t.authors, false, ch)? } if !t.series.is_empty() { edit::set_series(&x, app, &l.id, &b.id, &t.series, false, true, ch)? }
      if dirty { let g = |k: &str| t.get(k).map(Into::into).or(had[k].clone()); let px = app.px(); let ti: S = g("title"); let sorted = ti.as_deref().map(|s| px.split(s).0.to_string());
        x.execute("UPDATE books SET title=?2,titleIgnorePrefix=?3,subtitle=?4,publishedYear=?5,publishedDate=?6,publisher=?7,description=?8,isbn=?9,asin=?10,language=?11,explicit=?12,abridged=?13,coverPath=?14,duration=?15,narrators=ifnull(?16,narrators),genres=ifnull(?17,genres),tags=ifnull(?18,tags),chapters=ifnull(?19,chapters),audioFiles=?20,ebookFile=?21,updatedAt=?22 WHERE id=?1",
          params![b.id, ti, sorted, g("subtitle"), g("publishedYear"), g("publishedDate"), g("publisher"), g("description"), g("isbn"), g("asin"), g("language"), t.explicit.or(b.explicit), t.abridged.or(b.abridged), cover, total(&audio), nar, gen_, tag_, chap, json!(audio).to_string(), eb_text, date_text(now())])?; }
      x.commit()? }
    let missing = audio.is_empty() && eb.is_none(); let extra = mark_extra(&mut d.now, eb.as_ref()); let links = std::mem::take(&mut ch.any); if extra || missing { save_item(app, item, f, &d.now, missing)? } Ok(dirty || links || extra)
}
fn insert_item(c: &rusqlite::Connection, l: &Library, f: &Found, item: &str, media: &str, files: &[Value], title: &str, px: &model::Prefixes) -> rusqlite::Result<()> {
    let t = date_text(now()); let size: i64 = files.iter().filter_map(|x| x["metadata"]["size"].as_i64()).sum();
    c.execute("INSERT INTO libraryItems(id,ino,path,relPath,mediaId,mediaType,isFile,isMissing,isInvalid,mtime,ctime,birthtime,size,lastScan,lastScanVersion,libraryFiles,extraData,title,titleIgnorePrefix,createdAt,updatedAt,libraryId,libraryFolderId) VALUES(?1,?2,?3,?4,?5,?6,?7,0,0,?8,?9,?10,?11,?12,?13,?14,'{}',?15,?16,?12,?12,?17,?18)", params![item, f.ino, f.path, f.rel, media, if l.book { "book" } else { "podcast" }, f.single, date_text(f.mt), date_text(f.ct), date_text(f.bt), size, t, crate::ABS_VERSION, json!(files).to_string(), title, px.split(title).0, l.id, f.folder])?; Ok(())
}
fn new_book(app: &App, l: &Library, f: &Found, ch: &mut Changed) -> Res<Option<String>> {
    let mut files: Vec<Value> = f.files.iter().map(|x| f.file(x)).collect(); let folder = if f.single { text::Folder { title: text::stem(&f.rel).into(), ..Default::default() } } else { text::folder(&f.rel, false) }; let list: Vec<Value> = files.iter().filter(|x| is(x, "audio")).cloned().collect();
    let mut audio = probe_all(app, &list, Some((&folder.title, folder.year.as_deref()))); track_order(&mut audio); let eb = pick_ebook(l, &files); if eb.is_none() && audio.is_empty() { return Ok(None) } mark_extra(&mut files, eb.as_ref());
    let inside = eb.as_ref().and_then(|e| ebook(app, e)); let t = book_meta(app, l, f, &files, &audio, inside.as_ref().map(|x| &x.0), None); let (item, media) = (id(), id()); let cover = cover_file(&files).or_else(|| embedded(app, &item, &audio, inside.and_then(|x| x.1))); let g = |k: &str| t.get(k); let title = g("title").unwrap_or(""); let px = app.px(); let ts = date_text(now());
    let mut c = app.db.write(); let x = c.transaction()?;
    x.execute("INSERT INTO books(id,title,titleIgnorePrefix,subtitle,publishedYear,publishedDate,publisher,description,isbn,asin,language,explicit,abridged,coverPath,duration,narrators,audioFiles,ebookFile,chapters,tags,genres,createdAt,updatedAt) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?22)", params![media, title, px.split(title).0, g("subtitle"), g("publishedYear"), g("publishedDate"), g("publisher"), g("description"), g("isbn"), g("asin"), g("language"), t.explicit.unwrap_or(false), t.abridged.unwrap_or(false), cover, total(&audio), text_of(&t.narrators), json!(audio).to_string(), eb.map(|e| e.to_string()), json!(t.chapters).to_string(), text_of(&t.tags), text_of(&t.genres), ts])?;
    insert_item(&x, l, f, &item, &media, &files, title, &px)?; edit::set_authors(&x, &l.id, &media, &t.authors, false, ch)?; edit::set_series(&x, app, &l.id, &media, &t.series, false, false, ch)?; ch.any = false; x.commit()?; Ok(Some(item))
}

// ---- Podcasts ----
/// Reads a date written the way tags and feeds write them.
pub fn any_date(s: &str) -> Option<i64> {
    let s = s.trim(); let day = |s: &str| ["%Y-%m-%d", "%Y/%m/%d", "%d %B %Y", "%B %d, %Y"].iter().find_map(|f| chrono::NaiveDate::parse_from_str(s, f).ok()).and_then(|d| d.and_hms_opt(0, 0, 0)).map(|d| d.and_utc().timestamp_millis());
    // Feeds often name the wrong weekday, which says nothing about the date itself.
    let bare = re!(r"^[A-Za-z]{3,9},?\s+(\d)").replace(s, "$1").into_owned(); let long = re!(r"^(\d{1,2} [A-Za-z]{3})[a-z]+ (\d{4}.*)$").replace(&bare, "$1 $2").into_owned();
    parse_date(s).or_else(|| chrono::DateTime::parse_from_rfc2822(&long).ok().map(|d| d.timestamp_millis())).or_else(|| day(s)).or_else(|| day(&bare)).or_else(|| (s.len() == 7).then(|| day(&format!("{s}-01"))).flatten()).or_else(|| (s.len() == 4).then(|| day(&format!("{s}-01-01"))).flatten())
}
pub struct NewEpisode { pub id: String, pub title: S, pub subtitle: S, pub description: S, pub season: S, pub episode: S, pub kind: S, pub pub_date: S, pub published: Option<i64>, pub audio: Value, pub chapters: Value }
pub fn episode_from(mut a: Value) -> NewEpisode {
    a["index"] = json!(1); let g = |k: &str| a["metaTags"][k].as_str().and_then(some); let date = g("tagDate").filter(|d| any_date(d).is_some());
    NewEpisode { id: id(), title: g("tagTitle").or(Some(text::stem(m(&a, "filename")).into())), subtitle: g("tagSubtitle").map(|s| text::sanitize(&s)), description: g("tagComment").or(g("tagDescription")).map(|s| text::sanitize(&s)), season: g("tagDisc"), episode: g("tagTrack").or(g("tagSeriesPart")), kind: g("tagEpisodeType").filter(|k| ["full", "trailer", "bonus"].contains(&k.as_str())), published: date.as_deref().and_then(any_date), pub_date: date, chapters: a["chapters"].clone(), audio: a }
}
pub fn insert_episode(c: &rusqlite::Connection, podcast: &str, e: &NewEpisode, url: Option<(&str, Option<&str>, Option<i64>)>, extra: &Value) -> rusqlite::Result<()> {
    let t = date_text(now()); c.execute("INSERT INTO podcastEpisodes(id,podcastId,title,subtitle,description,season,episode,episodeType,pubDate,publishedAt,audioFile,chapters,enclosureURL,enclosureType,enclosureSize,extraData,createdAt,updatedAt) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?17)", params![e.id, podcast, e.title, e.subtitle, e.description, e.season, e.episode, e.kind, e.pub_date, e.published.map(date_text), e.audio.to_string(), e.chapters.to_string(), url.map(|u| u.0), url.and_then(|u| u.1), url.and_then(|u| u.2), if extra.is_null() { None } else { Some(extra.to_string()) }, t])?;
    c.execute("UPDATE podcasts SET numEpisodes=(SELECT count(*) FROM podcastEpisodes WHERE podcastId=?1),updatedAt=?2 WHERE id=?1", [podcast, &t])?; Ok(())
}
fn podcast_meta(app: &App, f: &Found, files: &[Value], first: Option<&Value>, old: Option<&Item>) -> Meta {
    let mut t = Meta::default(); t.s.insert("title", f.rel.rsplit('/').next().unwrap_or("").into());
    if let Some(a) = first { let g = |k: &str| a["metaTags"][k].as_str().and_then(some); for (k, x, y) in [("title", "tagAlbum", "tagSeries"), ("author", "tagAlbumArtist", "tagArtist"), ("language", "tagLanguage", ""), ("itunesId", "tagItunesId", ""), ("podcastType", "tagPodcastType", "")] { t.set(k, g(x).or(g(y))) } if let Some(n) = g("tagGenre") { t.genres = genres(&n) } }
    if let Some(j) = files.iter().find(|x| m(x, "filename") == "metadata.json").and_then(|x| read(app, x)).and_then(|s| serde_json::from_str(&s).ok()) { t.saved(&j) } else if let Some(i) = old { t.saved(&Meta::stored(i)) } if let Some(d) = t.s.get_mut("description") { *d = text::sanitize(d) } t
}
fn new_podcast(app: &App, l: &Library, f: &Found) -> Res<Option<String>> {
    let files: Vec<Value> = f.files.iter().map(|x| f.file(x)).collect(); let list: Vec<Value> = files.iter().filter(|x| is(x, "audio")).cloned().collect(); let audio = probe_all(app, &list, None); if audio.is_empty() { return Ok(None) }
    let t = podcast_meta(app, f, &files, audio.first(), None); let (item, media) = (id(), id()); let cover = cover_file(&files).or_else(|| embedded(app, &item, &audio, None)); let px = app.px(); let g = |k: &str| t.get(k); let title = g("title").unwrap_or("");
    let mut c = app.db.write(); let x = c.transaction()?; insert_podcast(&x, &media, title, &px, &t, cover.as_deref())?; insert_item(&x, l, f, &item, &media, &files, title, &px)?; for a in audio { insert_episode(&x, &media, &episode_from(a), None, &Value::Null)? } x.commit()?; Ok(Some(item))
}
fn insert_podcast(x: &rusqlite::Connection, media: &str, title: &str, px: &model::Prefixes, t: &Meta, cover: Option<&str>) -> rusqlite::Result<()> {
    let g = |k: &str| t.get(k); x.execute("INSERT INTO podcasts(id,title,titleIgnorePrefix,author,releaseDate,feedURL,imageURL,description,itunesPageURL,itunesId,itunesArtistId,language,podcastType,explicit,autoDownloadEpisodes,autoDownloadSchedule,lastEpisodeCheck,maxEpisodesToKeep,maxNewEpisodesToDownload,coverPath,tags,genres,numEpisodes,createdAt,updatedAt) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,0,'0 * * * *',?15,0,3,?16,?17,?18,0,?19,?19)", params![media, title, px.split(title).0, g("author"), g("releaseDate"), g("feedURL"), g("imageURL"), g("description"), g("itunesPageURL"), g("itunesId"), g("itunesArtistId"), g("language"), g("podcastType").unwrap_or("episodic"), t.explicit.unwrap_or(false), date_text(0), cover, text_of(&t.tags), text_of(&t.genres), date_text(now())])?; Ok(())
}
fn rescan_podcast(app: &App, item: &str, f: &Found, d: &Diff) -> Res<bool> {
    let Some(old) = model::item(&app.db.read(), item)? else { return Ok(false) }; let Media::Podcast(p) = &old.media else { return Ok(false) }; let mut any = false; let aud = |v: &&Value| is(v, "audio"); let mut have: Vec<(String, Value)> = p.episodes.iter().map(|e| (e.id.clone(), e.audio.clone())).collect();
    let gone: Vec<String> = have.iter().filter(|(_, a)| d.removed.iter().filter(aud).any(|g| m(g, "path") == m(a, "path") || g["ino"] == a["ino"])).map(|x| x.0.clone()).collect(); have.retain(|h| !gone.contains(&h.0)); let mut updates = vec![]; let mut todo = vec![];
    for (o, n) in d.modified.iter().filter(|x| is(&x.1, "audio")) { let Some(k) = have.iter().position(|h| m(&h.1, "path") == m(o, "path") || h.1["ino"] == o["ino"]) else { todo.push(n.clone()); continue }; let mut a = if o["metadata"]["size"] == n["metadata"]["size"] && o["metadata"]["mtimeMs"] == n["metadata"]["mtimeMs"] { let mut a = have[k].1.clone(); a["ino"] = n["ino"].clone(); a["metadata"] = n["metadata"].clone(); a } else { match probe(app, n, None) { Some(a) => a, None => continue } }; a["index"] = json!(1); have[k].1 = a.clone(); updates.push((have[k].0.clone(), a)) }
    todo.extend(d.now.iter().filter(aud).filter(|f| !d.modified.iter().any(|x| x.1["ino"] == f["ino"]) && !have.iter().any(|h| h.1["ino"] == f["ino"] || m(&h.1, "path") == m(f, "path"))).cloned()); let new = probe_all(app, &todo, None); any |= !gone.is_empty() || !updates.is_empty() || !new.is_empty();
    let mut cover = p.cover.clone().filter(|c| !c.is_empty()); if let Some(c) = &cover { if let Some((_, n)) = d.modified.iter().find(|x| m(&x.0, "path") == c) { app.art.forget("item", item); cover = Some(m(n, "path").into()); any = true } else if !cover_there(app, item, c) { cover = None } } if cover.is_none() { cover = cover_file(&d.now).or_else(|| embedded(app, item, &have.iter().map(|h| h.1.clone()).chain(new.iter().cloned()).collect::<Vec<_>>(), None)) }
    let t = podcast_meta(app, f, &d.now, have.first().map(|h| &h.1).or(new.first()), Some(&old)); let title = t.get("title").unwrap_or(""); let dirty = cover != p.cover.clone().filter(|c| !c.is_empty()) || Some(title) != p.title.as_deref() || t.get("author") != p.author.as_deref() || t.get("language") != p.language.as_deref();
    let mut c = app.db.write(); let x = c.transaction()?; edit::forget_media(&x, &gone)?; for g in &gone { x.execute("DELETE FROM podcastEpisodes WHERE id=?1", [g])?; } for (e, a) in &updates { x.execute("UPDATE podcastEpisodes SET audioFile=?2,updatedAt=?3 WHERE id=?1", params![e, a.to_string(), date_text(now())])?; } for a in new { insert_episode(&x, &p.id, &episode_from(a), None, &Value::Null)? }
    if any || dirty { x.execute("UPDATE podcasts SET title=?2,titleIgnorePrefix=?3,author=ifnull(?4,author),language=ifnull(?5,language),coverPath=?6,numEpisodes=(SELECT count(*) FROM podcastEpisodes WHERE podcastId=?1),updatedAt=?7 WHERE id=?1", params![p.id, title, app.px().split(title).0, t.get("author"), t.get("language"), cover, date_text(now())])?; } x.commit()?; Ok(any || dirty)
}

// ---- The scan itself ----
#[derive(Default)] pub struct Tally { pub added: usize, pub updated: usize, pub missing: usize }
fn look(app: &App, l: &Library, folder: &str, root: &str) -> Option<Vec<Found>> {
    let p = app.path(root); if !p.is_dir() { crate::warned!("Library folder {} isn't there right now, so it was skipped.", p.display()); return None }
    let mut v = vec![]; walk(&p, "", &mut v); Some(group(v, l.book, l.settings["audiobooksOnly"] == true).into_iter().filter_map(|(rel, files)| build(app, folder, root, &rel, files)).collect())
}
/// Scans one library. `force` rereads details even when no file changed.
/// Looks for a cover for each new book that came without one, when that's turned on.
fn find_covers(app: &App, lib: &str, since: i64) {
    let (on, from) = { let s = app.settings.read().unwrap_or_else(|e| e.into_inner()); (truthy(&s["scannerFindCovers"]), s["scannerCoverProvider"].as_str().unwrap_or("google").to_string()) }; if !on { return }
    let ids: Vec<String> = { let c = app.db.read(); c.prepare("SELECT li.id FROM libraryItems li JOIN books b ON b.id=li.mediaId WHERE li.libraryId=?1 AND li.createdAt>=?2 AND ifnull(b.coverPath,'')=''").and_then(|mut q| q.query_map([lib, &date_text(since)], |r| r.get(0))?.collect()).unwrap_or_default() };
    for id in ids { let Ok(Some(i)) = model::item(&app.db.read(), &id) else { continue }; let title = i.play_title(None).unwrap_or_default(); let by = i.play_author().unwrap_or_default(); let mut got = false; for u in crate::find::covers(app, &from, &title, &by).iter().take(3) { if let Ok(p) = crate::net::cover(app, "item", &id, u) && crate::change::set_cover(app, &i, Some(&p)).is_ok() { got = true; let _ = edit::announce(app, "item_updated", &id); break } } crate::info!("{} a cover for {title}", if got { "Found" } else { "Didn't find" }) }
}
pub fn library(app: &Arc<App>, lib: &str, force: bool) -> Res<Tally> {
    let began = now();
    let Some(l) = query::library(&app.db.read(), lib)? else { return Err("Library not found".into()) }; if !app.scanning.lock().unwrap_or_else(|e| e.into_inner()).insert(l.id.clone()) { return Err("This library is already being scanned".into()) } app.cancel.lock().unwrap_or_else(|e| e.into_inner()).remove(&l.id);
    let name = l.json["name"].as_str().unwrap_or("").to_string(); let t0 = Instant::now(); let task = edit::task_start(app, "library-scan", &format!("Scanning \"{name}\" library"), "MessageTaskScanningLibrary", json!([name]), json!({"libraryId": l.id, "libraryName": name, "libraryMediaType": l.json["mediaType"]}), false);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| scan(app, &l, force))).unwrap_or_else(|_| Err("The scan stopped unexpectedly".into())); app.scanning.lock().unwrap_or_else(|e| e.into_inner()).remove(&l.id); let stopped = app.cancel.lock().unwrap_or_else(|e| e.into_inner()).remove(&l.id);
    let n = match &r { Ok(n) => [n.added, n.updated, n.missing], _ => [0; 3] }; let words: Vec<String> = n.iter().zip(["added", "updated", "missing"]).filter(|x| *x.0 > 0).map(|(n, w)| format!("{n} {w}")).collect(); let said = if words.is_empty() { "No changes needed".into() } else { words.join(", ") };
    edit::task_end(app, &task, r.as_ref().err().map(|e| e.to_string()).or(stopped.then(|| "Task canceled by user".into())), json!({"scanResults": {"added": n[0], "updated": n[1], "missing": n[2], "elapsed": t0.elapsed().as_millis() as u64, "text": format!("{said} ({:.0}s)", t0.elapsed().as_secs_f64())}})); crate::info!("Scanned \"{name}\": {said} in {:.1}s", t0.elapsed().as_secs_f64()); if r.is_ok() && !stopped && l.book { find_covers(app, &l.id, began) } r
}
fn scan(app: &Arc<App>, l: &Library, force: bool) -> Res<Tally> {
    let stop = || app.cancel.lock().unwrap_or_else(|e| e.into_inner()).contains(&l.id); let order = l.settings["metadataPrecedence"].as_array().cloned().unwrap_or_else(|| ORDER.map(|s| json!(s)).to_vec()); let extra: Value = parse(&app.db.read().query_row("SELECT extraData FROM libraries WHERE id=?1", [&l.id], |r| r.get(0))?, json!({})); let force = force || (l.book && !extra["lastScanMetadataPrecedence"].is_null() && extra["lastScanMetadataPrecedence"] != json!(order));
    let (mut found, mut away): (Vec<Option<Found>>, HashSet<String>) = Default::default(); let mut held: HashMap<String, usize> = HashMap::new();
    struct Old { id: String, path: String, ino: String, single: bool, missing: bool, folder: String } let olds: Vec<Old> = app.db.read().prepare("SELECT id,path,ino,isFile,isMissing,libraryFolderId FROM libraryItems WHERE libraryId=?1")?.query_map([&l.id], |r| { let s = |i| r.get::<_, S>(i).map(Option::unwrap_or_default); let b = |i| r.get::<_, Option<bool>>(i).map(|v| v.unwrap_or(false)); Ok(Old { id: s(0)?, path: s(1)?, ino: s(2)?, single: b(3)?, missing: b(4)?, folder: s(5)? }) })?.collect::<Result<_, _>>()?;
    for o in olds.iter().filter(|o| !o.missing) { *held.entry(o.folder.clone()).or_default() += 1 }
    for f in l.json["folders"].as_array().into_iter().flatten() { let (id, root) = (f["id"].as_str().unwrap_or(""), f["fullPath"].as_str().unwrap_or("").trim_end_matches('/')); match look(app, l, id, root) {
        // An empty folder that used to hold books is far more likely an unplugged drive than a deleted library.
        Some(v) if v.is_empty() && held.get(id).is_some_and(|n| *n > 1) => { crate::warned!("Library folder {root} looks empty, so nothing in it was marked as missing. If you emptied it on purpose, delete the items in the app."); away.insert(id.into()); } Some(v) => found.extend(v.into_iter().map(Some)), None => { away.insert(id.into()); } } }
    let by_path: HashMap<String, usize> = found.iter().enumerate().map(|(i, f)| (f.as_ref().unwrap().path.clone(), i)).collect(); let by_ino: HashMap<String, usize> = found.iter().enumerate().map(|(i, f)| (f.as_ref().unwrap().ino.clone(), i)).collect(); let mut n = Tally::default(); let mut ch = Changed::default(); let mut told = vec![]; let known: HashSet<&str> = olds.iter().map(|o| o.path.as_str()).collect();
    for o in &olds {
        if stop() { return Ok(n) } let free = |i: &usize| found[*i].as_ref().is_some_and(|f| !known.contains(f.path.as_str()));
        let k = by_path.get(&o.path).copied().or_else(|| by_ino.get(&o.ino).copied().filter(free)).or_else(|| { if away.contains(&o.folder) || (o.missing && !o.single) { return None } let r = row(app, &o.id).ok()?; let inos: HashSet<&str> = r.files.iter().filter_map(|f| f["ino"].as_str()).collect(); found.iter().position(|f| f.as_ref().is_some_and(|f| !known.contains(f.path.as_str()) && ((f.single && inos.contains(f.ino.as_str())) || (o.single && f.files.iter().any(|x| x.ino == o.ino))))) });
        let Some(f) = k.and_then(|k| found[k].take()) else { if away.contains(&o.folder) || (!l.book && app.path(&o.path).is_dir()) { continue } n.missing += 1; if !o.missing { app.db.write().execute("UPDATE libraryItems SET isMissing=1,lastScan=?2,updatedAt=?2 WHERE id=?1", [&o.id, &date_text(now())])?; told.push(o.id.clone()) } continue };
        match one(app, l, &o.id, &f, force, &mut ch) { Ok(true) => { n.updated += 1; told.push(o.id.clone()) } Ok(false) => {} Err(e) => crate::failed!("Couldn't scan {}: {e}", f.path) } if told.len() >= 10 { edit::announce_many(app, "items_updated", &std::mem::take(&mut told))? }
    }
    edit::announce_many(app, "items_updated", &told)?; let mut told = vec![];
    for f in found.into_iter().flatten() { if stop() { return Ok(n) } match if l.book { new_book(app, l, &f, &mut ch) } else { new_podcast(app, l, &f) } { Ok(Some(i)) => { n.added += 1; told.push(i) } Ok(None) => {} Err(e) => crate::failed!("Couldn't add {}: {e}", f.path) } if told.len() >= 10 { edit::announce_many(app, "items_added", &std::mem::take(&mut told))? } }
    edit::announce_many(app, "items_added", &told)?; edit::tidy(app, &ch)?; let mut extra = extra; extra["lastScanMetadataPrecedence"] = json!(order); app.db.write().execute("UPDATE libraries SET lastScan=?2,lastScanVersion=?3,extraData=?4 WHERE id=?1", params![l.id, date_text(now()), crate::ABS_VERSION, extra.to_string()])?; Ok(n)
}
fn one(app: &App, l: &Library, item: &str, f: &Found, force: bool, ch: &mut Changed) -> Res<bool> { let mut d = compare(app, item, f)?; if !(force || d.files || d.moved) { return Ok(d.any) } let any = if l.book { rescan_book(app, l, item, f, &mut d, ch)? } else { rescan_podcast(app, item, f, &d)? }; Ok(any || d.any) }
/// Rereads a single item. Says what happened in the words apps know.
pub fn item(app: &App, id: &str) -> Res<&'static str> {
    let Some(i) = model::item(&app.db.read(), id)? else { return Ok("NOTHING") }; let Some(l) = query::library(&app.db.read(), &i.library_id)? else { return Ok("NOTHING") }; let Some(root) = l.json["folders"].as_array().into_iter().flatten().find(|f| f["id"].as_str() == i.folder_id.as_deref()).and_then(|f| f["fullPath"].as_str()) else { return Ok("NOTHING") }; let root = root.trim_end_matches('/'); let Some(rel) = i.path.strip_prefix(root).map(|r| r.trim_start_matches('/')) else { return Ok("NOTHING") };
    let files = if i.is_file { None } else { let mut v = vec![]; walk(&app.path(&i.path), "", &mut v); Some(v) }; let Some(f) = build(app, i.folder_id.as_deref().unwrap_or(""), root, rel, files) else { if app.path(root).is_dir() { app.db.write().execute("UPDATE libraryItems SET isMissing=1,updatedAt=?2 WHERE id=?1", [id, &date_text(now())])?; edit::announce(app, "item_updated", id)?; return Ok("REMOVED") } return Ok("NOTHING") };
    let mut ch = Changed::default(); let any = one(app, &l, id, &f, true, &mut ch)?; if any { edit::announce(app, "item_updated", id)?; } edit::tidy(app, &ch)?; Ok(if any { "UPDATED" } else { "UPTODATE" })
}

// ---- Noticing changes by itself ----
/// Watches library folders and scans once things have been quiet for a little while.
pub fn watch(app: Arc<App>) {
    use notify::{RecursiveMode, Watcher}; let (tx, rx) = std::sync::mpsc::channel::<notify::Result<notify::Event>>(); let mut w: Option<notify::RecommendedWatcher>; let mut roots: Vec<(String, std::path::PathBuf)> = vec![]; let mut dirty: HashMap<String, Instant> = HashMap::new(); let mut checked = Instant::now() - Duration::from_secs(3600);
    loop {
        if checked.elapsed() > Duration::from_secs(60) || app.rewatch.swap(false, Ordering::Relaxed) {
            checked = Instant::now(); let off = app.settings.read().unwrap_or_else(|e| e.into_inner())["scannerDisableWatcher"] == true; let libs = query::libraries(&app.db.read()).unwrap_or_default(); let want: Vec<_> = libs.iter().filter(|l| !off && l.settings["disableWatcher"] != true).flat_map(|l| l.json["folders"].as_array().into_iter().flatten().filter_map(|f| Some((l.id.clone(), app.path(f["fullPath"].as_str()?)))).collect::<Vec<_>>()).filter(|x| x.1.is_dir()).collect();
            if want != roots { let t = tx.clone(); w = notify::recommended_watcher(move |e| { let _ = t.send(e); }).ok(); if let Some(w) = &mut w { for r in &want { if let Err(e) = w.watch(&r.1, RecursiveMode::Recursive) { crate::warned!("Can't watch {}: {e}. New books there show up after a scan.", r.1.display()) } } } roots = want }
        }
        if let Ok(Ok(e)) = rx.recv_timeout(Duration::from_secs(1)) && !matches!(e.kind, notify::EventKind::Access(_)) { for p in &e.paths { if p.components().any(|c| c.as_os_str().to_string_lossy().starts_with('.')) { continue } if let Some(r) = roots.iter().find(|r| p.starts_with(&r.1)) { dirty.insert(r.0.clone(), Instant::now()); } } }
        let ready: Vec<String> = dirty.iter().filter(|x| x.1.elapsed() > Duration::from_secs(10)).map(|x| x.0.clone()).collect(); for l in ready { dirty.remove(&l); if app.scanning.lock().unwrap_or_else(|e| e.into_inner()).contains(&l) { dirty.insert(l, Instant::now()); continue } if let Err(e) = library(&app, &l, false) { crate::failed!("Scan failed: {e}") } }
    }
}
#[cfg(test)] mod tests { use super::*; #[test] fn dates() { let d = |s| any_date(s); assert_eq!(d("Tue, 03 Dec 2026 10:00:00 +0000"), Some(1796292000000)); assert_eq!(d("Thu, 3 Dec 2026 10:00:00 GMT"), d("Thu, 3 December 2026 10:00:00 GMT")); assert_eq!(d("2021"), d("2021-01-01")); assert_eq!(d("nonsense"), None) }
    #[test] fn groups() { let g = |v: &[&str]| group(v.iter().map(|s| s.to_string()).collect(), true, false).into_iter().map(|x| x.0).collect::<Vec<_>>(); assert_eq!(g(&["A/B/CD1/x.mp3", "A/B/CD 2/x.mp3", "A/B/c.jpg", "l.mp3", "n.txt"]), ["l.mp3", "A/B"]); } }
