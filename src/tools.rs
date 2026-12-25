//! Writing details into audio files, and joining a book into a single M4B.
use crate::{App, api::{Out, Req, code, no}, auth::User, db::*, edit, model::{self, Item, Media}, scan, text};
use serde_json::{Value, json};
use std::{collections::HashMap, io::{BufRead, BufReader}, path::{Path, PathBuf}, process::{Command, Stdio}, sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}}};

pub struct Job { stop: Arc<AtomicBool>, m4b: bool, running: bool }
#[derive(Default)] pub struct Jobs(HashMap<String, Job>);
/// Only one of these runs at a time, because each keeps the disk and a processor core busy.
static TURN: Mutex<()> = Mutex::new(());
pub fn queued(app: &App) -> Vec<Value> { app.jobs.lock().unwrap_or_else(|e| e.into_inner()).0.iter().filter(|j| !j.1.m4b && !j.1.running).map(|j| json!({"libraryItemId": j.0})).collect() }

pub fn details(i: &Item, files: usize) -> Value {
    let Media::Book(b) = &i.media else { return Value::Null }; let who = i.play_author().unwrap_or_default(); let t = b.title.clone().unwrap_or_default(); let sub = b.subtitle.clone().unwrap_or_default(); let desc = b.description.clone().unwrap_or_default(); let publ = b.publisher.clone().unwrap_or_default();
    let mut o = json!({"title": t, "artist": who, "album_artist": who, "album": if sub.is_empty() { t.clone() } else { format!("{t}: {sub}") }, "TIT3": sub, "genre": model::strings(&b.genres).join("; "), "date": b.published_year, "comment": desc, "description": desc, "composer": model::strings(&b.narrators).join(", "), "copyright": publ, "publisher": publ, "TRACKTOTAL": files.to_string(), "grouping": b.series.iter().map(|s| match s.sequence.as_deref().filter(|q| !q.is_empty()) { Some(q) => format!("{} #{q}", s.name), None => s.name.clone() }).collect::<Vec<_>>().join("; ")}); o.as_object_mut().unwrap().retain(|_, v| truthy(v)); o
}
fn esc(s: &str) -> String { s.replace('\r', "").chars().flat_map(|c| if ";=\n\\#".contains(c) { vec!['\\', c] } else { vec![c] }).collect() }
fn sheet(d: &Value, chapters: &[Value]) -> String { let mut o = String::from(";FFMETADATA1\n"); for (k, v) in d.as_object().into_iter().flatten() { o += &format!("{k}={}\n", esc(v.as_str().unwrap_or(""))) } for c in chapters { let t = |k: &str| (c[k].as_f64().unwrap_or(0.0) * 1000.0).round() as i64; o += &format!("\n[CHAPTER]\nTIMEBASE=1/1000\nSTART={}\nEND={}\ntitle={}\n", t("start"), t("end"), esc(c["title"].as_str().unwrap_or(""))) } o }
/// Runs ffmpeg while reporting progress, and stops it when asked to.
fn ffmpeg(app: &App, c: &mut Command, total: f64, stop: &AtomicBool, tell: &dyn Fn(f64)) -> Res<()> {
    let _ = std::fs::create_dir_all(&app.tmp); let log = app.tmp.join(format!("{}.log", edit::id())); let mut p = c.args(["-progress", "pipe:1"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(std::fs::File::create(&log)?).spawn()?; let out = p.stdout.take().unwrap(); let mut last = std::time::Instant::now();
    for l in BufReader::new(out).lines().map_while(Result::ok) { if stop.load(Ordering::Relaxed) { let _ = p.kill(); break } if let Some(t) = l.strip_prefix("out_time_us=").and_then(|t| t.parse::<f64>().ok()) && last.elapsed().as_millis() > 500 { last = std::time::Instant::now(); tell((t / 1e6 / total.max(1.0) * 100.0).clamp(0.0, 100.0)) } }
    let ok = p.wait()?.success(); let why = std::fs::read_to_string(&log).unwrap_or_default(); let _ = std::fs::remove_file(&log); if stop.load(Ordering::Relaxed) { return Err("Task canceled by user".into()) } if ok { Ok(()) } else { Err(why.lines().last().unwrap_or("ffmpeg failed").to_string().into()) }
}
struct Tidy(Vec<PathBuf>); impl Drop for Tidy { fn drop(&mut self) { for p in &self.0 { let _ = std::fs::remove_file(p); } } }
fn length(app: &App, p: &Path) -> Option<f64> { js_num(&scan::ffprobe(app, p)?["format"]["duration"]) }
/// Swaps a finished file in. The new one must play for as long as the old one, or nothing is touched.
fn swap(app: &App, new: &Path, old: &Path, want: f64) -> Res<()> { let d = length(app, new).unwrap_or(0.0); if (d - want).abs() > (want * 0.02).max(3.0) { return Err(format!("The new file plays for {d:.0}s instead of {want:.0}s, so the original was kept").into()) } if let Ok(m) = std::fs::metadata(old) { let _ = std::fs::set_permissions(new, m.permissions()); } std::fs::File::open(new)?.sync_all()?; std::fs::rename(new, old)?; Ok(()) }
fn tag(app: &App, file: &Path, to: &Path, meta: &Path, cover: Option<&Path>, track: Option<i64>, mime: &str, len: f64, stop: &AtomicBool, tell: &dyn Fn(f64)) -> Res<()> {
    let mut c = Command::new(&app.ffmpeg); c.args(["-loglevel", "error", "-nostdin", "-y"]).args(scan::SAFE).arg("-i").arg(file).arg("-i").arg(meta); if let Some(x) = cover { c.arg("-i").arg(x); } c.args(["-map", "0:a", "-map_metadata", "1", "-map_metadata", "0", "-map_chapters", "1", "-c", "copy"]);
    if let Some(t) = track { c.args(["-metadata", &format!("track={t}")]); } match mime { "audio/mp4" => { c.args(["-f", "mp4"]); } "audio/mpeg" => { c.args(["-id3v2_version", "3"]); } _ => {} } if cover.is_some() { c.args(["-map", "2:v", "-disposition:v:0", "attached_pic", "-metadata:s:v", "title=Cover", "-metadata:s:v", "comment=Cover"]); } else { c.args(["-map", "0:v?"]); } ffmpeg(app, c.arg(to), len, stop, tell)
}
/// Covers are kept in many formats, but players want JPEG or PNG inside audio files.
fn cover(app: &App, id: &str, dir: &Path) -> Option<PathBuf> { let (t, d) = app.art.raw(app, "item", id).ok()??; let (t, d) = if t == "image/jpeg" || t == "image/png" { (t, d) } else { app.art.sized(app, "item", id, 1200, 0, "jpeg").ok()?? }; let p = dir.join(if t == "image/png" { "cover.png" } else { "cover.jpg" }); std::fs::write(&p, d).ok()?; Some(p) }
fn work(app: &App, id: &str) -> Res<PathBuf> { let d = app.tmp.join(format!("job-{id}")); std::fs::create_dir_all(&d)?; Ok(d) }
/// Copies originals aside, so any change can be undone by hand.
fn keep(app: &App, id: &str, p: &Path) -> Res<()> { let d = app.data.join("originals").join(id); std::fs::create_dir_all(&d)?; let n = p.file_name().ok_or("no name")?; let mut to = d.join(n); let mut k = 2; while to.exists() { to = d.join(format!("{k} {}", n.to_string_lossy())); k += 1 } let part = d.join(".copying"); std::fs::copy(p, &part)?; std::fs::rename(part, to)?; Ok(()) }

fn embed(app: &App, i: &Item, chapters: bool, backup: bool, stop: &AtomicBool) -> Res<()> {
    let files: Vec<Value> = i.tracks(None); let dir = work(app, &i.id)?; let meta = dir.join("tags.txt"); let list = i.chapters(None); let one = files.len() == 1 || chapters; std::fs::write(&meta, sheet(&details(i, files.len()), if one { list.as_array().unwrap() } else { &[] }))?; let art = cover(app, &i.id, &dir); let total = i.duration(None).max(1.0); let mut at = 0.0; let id = &i.id;
    for f in &files {
        let p = app.path(f["metadata"]["path"].as_str().unwrap_or("")); let e = text::ext(f["metadata"]["filename"].as_str().unwrap_or("")).to_string(); let tmp = p.with_file_name(format!(".{}{e}", edit::id())); let _t = Tidy(vec![tmp.clone()]); let len = f["duration"].as_f64().unwrap_or(0.0); if backup { keep(app, id, &p)? }
        app.sock.admins("track_started", &json!({"libraryItemId": id, "ino": f["ino"]})); let tell = |x: f64| { app.sock.admins("task_progress", &json!({"libraryItemId": id, "progress": (at + len * x / 100.0) / total * 100.0})); app.sock.admins("track_progress", &json!({"libraryItemId": id, "ino": f["ino"], "progress": x})) };
        tag(app, &p, &tmp, &meta, art.as_deref(), f["index"].as_i64(), f["mimeType"].as_str().unwrap_or(""), len, stop, &tell).and_then(|_| swap(app, &tmp, &p, len)).map_err(|x| format!("Failed to embed metadata in file \"{}\": {x}", f["metadata"]["filename"].as_str().unwrap_or("")))?;
        app.sock.admins("track_finished", &json!({"libraryItemId": id, "ino": f["ino"]})); at += len
    } Ok(())
}
fn join(app: &App, i: &Item, o: &HashMap<String, String>, stop: &AtomicBool) -> Res<()> {
    let files = i.tracks(None); let dir = work(app, &i.id)?; let g = |k: &str, d: &str| o.get(k).filter(|v| !v.is_empty()).cloned().unwrap_or(d.into()); let (codec, rate, ch) = (g("codec", "aac"), g("bitrate", "128k"), g("channels", "2")); if !["aac", "libfdk_aac", "copy", "opus", "libopus"].contains(&codec.as_str()) || rate.trim_end_matches(['k', 'K']).parse::<u32>().is_err() || !ch.parse::<u8>().is_ok_and(|c| (1..=8).contains(&c)) { return Err("Those encoding options can't be used".into()) }
    let paths: Vec<PathBuf> = files.iter().map(|f| app.path(f["metadata"]["path"].as_str().unwrap_or(""))).collect(); if paths.iter().any(|p| p.to_string_lossy().contains(['\n', '\r'])) { return Err("A file name has a line break in it".into()) } let home = paths[0].parent().ok_or("no folder")?.to_path_buf(); let title = i.title.clone().unwrap_or_default(); let mut name = text::file_name(&title); if name.is_empty() || name.starts_with('.') { name = "audiobook".into() } let target = home.join(format!("{name}.m4b")); if target.exists() && !paths.contains(&target) { return Err(format!("{name}.m4b already exists in this folder").into()) }
    let (a, b) = (home.join(format!(".{}.m4b", edit::id())), home.join(format!(".{}.m4b", edit::id()))); let _t = Tidy(vec![a.clone(), b.clone()]); let total = i.duration(None); let id = &i.id; let tell = |from: f64, share: f64| move |x: f64| app.sock.admins("task_progress", &json!({"libraryItemId": id, "progress": from + x * share}));
    let mut c = Command::new(&app.ffmpeg); c.args(["-loglevel", "error", "-nostdin", "-y"]).args(scan::SAFE); if paths.len() == 1 { c.arg("-i").arg(&paths[0]); } else { let l = dir.join("files.txt"); std::fs::write(&l, paths.iter().map(|p| format!("file '{}'\n", p.display().to_string().replace('\'', r"'\''"))).collect::<String>())?; c.args(["-f", "concat", "-safe", "0", "-i"]).arg(l); }
    c.args(["-map", "0:a", "-c:a", &codec]); if codec != "copy" { c.args(["-ac", &ch, "-b:a", &rate]); } ffmpeg(app, c.args(["-f", "mp4"]).arg(&a), total, stop, &tell(0.0, 0.95)).map_err(|e| format!("Failed to merge audio files: {e}"))?;
    let chapters = { let l = i.chapters(None).as_array().cloned().unwrap_or_default(); if !l.is_empty() || files.len() == 1 { l } else { let mut at = 0.0; files.iter().map(|f| { let s = at; at += f["duration"].as_f64().unwrap_or(0.0); json!({"start": s, "end": at, "title": text::stem(f["metadata"]["filename"].as_str().unwrap_or(""))}) }).collect() } };
    let meta = dir.join("tags.txt"); std::fs::write(&meta, sheet(&details(i, 1), &chapters))?; let art = cover(app, &i.id, &dir); tag(app, &a, &b, &meta, art.as_deref(), Some(1), "audio/mp4", total, stop, &tell(95.0, 0.05))?;
    let d = length(app, &b).unwrap_or(0.0); if (d - total).abs() > (total * 0.02).max(5.0) { return Err(format!("The new file plays for {d:.0}s instead of {total:.0}s, so the originals were kept").into()) } std::fs::File::open(&b)?.sync_all()?; for p in &paths { keep(app, &i.id, p)? }
    // The originals are safe in the data folder by now, so they can make room for the new file.
    std::fs::rename(&b, &target)?; for p in paths.iter().filter(|p| **p != target) { std::fs::remove_file(p)? } Ok(())
}
fn run(app: &Arc<App>, i: Item, m4b: Option<HashMap<String, String>>, chapters: bool, backup: bool) -> bool {
    let stop = Arc::new(AtomicBool::new(false)); { let mut j = app.jobs.lock().unwrap_or_else(|e| e.into_inner()); if j.0.contains_key(&i.id) { return false } j.0.insert(i.id.clone(), Job { stop: stop.clone(), m4b: m4b.is_some(), running: false }); } let app = app.clone(); if m4b.is_none() { app.sock.admins("metadata_embed_queue_update", &json!({"libraryItemId": i.id, "queued": true})) }
    std::thread::spawn(move || {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner()); if let Some(j) = app.jobs.lock().unwrap_or_else(|e| e.into_inner()).0.get_mut(&i.id) { j.running = true } let t = i.title.clone().unwrap_or_default(); if m4b.is_none() { app.sock.admins("metadata_embed_queue_update", &json!({"libraryItemId": i.id, "queued": false})) } let data = json!({"libraryItemId": i.id, "libraryId": i.library_id});
        let task = if m4b.is_some() { edit::task_start(&app, "encode-m4b", "Encoding M4b", "MessageTaskEncodingM4b", Value::Null, data, true) } else { edit::task_start(&app, "embed-metadata", "Embedding Metadata", "MessageTaskEmbeddingMetadata", Value::Null, data, true) };
        let r = if stop.load(Ordering::Relaxed) { Err("Task canceled by user".into()) } else { std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match &m4b { Some(o) => join(&app, &i, o, &stop), None => embed(&app, &i, chapters, backup, &stop) })).unwrap_or_else(|_| Err("It stopped unexpectedly".into())) }; let _ = std::fs::remove_dir_all(app.tmp.join(format!("job-{}", i.id)));
        if let Err(e) = &r { eprintln!("\"{t}\": {e}") } let _ = scan::item(&app, &i.id); app.jobs.lock().unwrap_or_else(|e| e.into_inner()).0.remove(&i.id); edit::task_end(&app, &task, r.err().map(|e| e.to_string()), json!({}));
    }); true
}
pub fn route(app: &Arc<App>, r: &Req, u: &User, m: &str, p: &[&str]) -> Res<Option<Out>> {
    let bad = |s: &str| Ok(Some(Out::text(400, s))); let ready = |i: &Item| i.is_book() && !i.missing && !i.tracks(None).is_empty(); let busy = "Library item is already in queue or processing";
    let find = |id: &str| -> Res<Result<Item, u16>> { Ok(match model::item(&app.db.read(), id)? { None => Err(404), Some(i) if !u.item_ok(&i) => Err(403), Some(i) => Ok(i) }) };
    Ok(Some(match (m, p) {
        ("GET", ["items", id, "metadata-object"]) => { if !u.admin() { return no(403).map(Some) } match find(id)? { Ok(i) if ready(&i) => Out::json(details(&i, i.tracks(None).len())), Ok(_) => code(400), Err(s) => code(s) } }
        ("POST", ["tools", "batch", "embed-metadata"]) => { if !u.admin() { return no(403).map(Some) } let mut v = vec![]; for id in r.body["libraryItemIds"].as_array().into_iter().flatten().filter_map(Value::as_str) { match find(id)? { Ok(i) if ready(&i) => v.push(i), Ok(_) => return no(400).map(Some), Err(s) => return no(s).map(Some) } } if v.is_empty() { return bad("Invalid request payload") } if v.iter().any(|i| app.jobs.lock().unwrap_or_else(|e| e.into_inner()).0.contains_key(&i.id)) { return bad(busy) } for i in v { run(app, i, None, r.q("forceEmbedChapters") == "1", r.q("backup") == "1"); } code(200) }
        (_, ["tools", "item", id, what]) => { if !u.admin() { return no(403).map(Some) } let i = match find(id)? { Ok(i) => i, Err(s) => return no(s).map(Some) };
            match (m, *what) { ("POST", "embed-metadata") => { if !ready(&i) { return no(400).map(Some) } if !run(app, i, None, r.q("forceEmbedChapters") == "1", r.q("backup") == "1") { return bad(busy) } code(200) }
                ("POST", "encode-m4b") => { if !ready(&i) { return bad("Invalid audiobook: no audio tracks") } if !run(app, i, Some(r.query.clone()), false, true) { return bad("Audiobook is already processing") } code(200) }
                ("DELETE", "encode-m4b") => match app.jobs.lock().unwrap_or_else(|e| e.into_inner()).0.get(&i.id).filter(|j| j.m4b) { Some(j) => { j.stop.store(true, Ordering::Relaxed); code(200) } None => code(404) }, _ => return Ok(None) } }
        _ => return Ok(None),
    }))
}
