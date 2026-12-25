//! Looks books, authors, covers and podcasts up with the same services Audiobookshelf uses.
use crate::{App, db::*, model::{Item, Media, plain}, net, text::{levenshtein, re, sanitize, some}};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::{collections::{HashMap, HashSet}, sync::Mutex, time::{Duration, Instant}};

pub const PROVIDERS: [&str; 15] = ["google", "itunes", "openlibrary", "fantlab", "audiobookcovers", "audible", "audible.ca", "audible.uk", "audible.au", "audible.fr", "audible.de", "audible.jp", "audible.it", "audible.in", "audible.es"];
fn label(p: &str) -> String { match p { "all" => "All".into(), "best" => "Best".into(), "google" => "Google Books".into(), "itunes" => "iTunes".into(), "openlibrary" => "Open Library".into(), "fantlab" => "FantLab.ru".into(), "audiobookcovers" => "AudiobookCovers.com".into(), "audible" => "Audible.com".into(), "audible.uk" => "Audible.co.uk".into(), "audible.au" => "Audible.com.au".into(), "audible.jp" => "Audible.co.jp".into(), p => p.replacen('a', "A", 1) } }
pub fn providers(app: &App) -> Res<Value> {
    let c = app.db.read(); let mine: Vec<(String, String, String)> = c.prepare("SELECT id,name,mediaType FROM customMetadataProviders")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<Result<_, _>>()?;
    let own = |k: &str| mine.iter().filter(|x| x.2 == k).map(|x| json!({"value": format!("custom-{}", x.0), "text": x.1})).collect::<Vec<_>>(); let f = |p: &str| json!({"value": p, "text": label(p)}); let all = || PROVIDERS.iter();
    Ok(json!({"providers": {"books": all().filter(|p| **p != "audiobookcovers").map(|p| f(p)).chain(own("book")).collect::<Vec<_>>(), "booksCovers": std::iter::once(f("best")).chain(all().map(|p| f(p))).chain(own("book")).chain([f("all")]).collect::<Vec<_>>(), "podcasts": std::iter::once(f("itunes")).chain(own("podcast")).collect::<Vec<_>>()}}))
}
pub fn is_asin(s: &str) -> bool { re!(r"^[A-Z0-9]{10}$").is_match(&s.to_uppercase()) }
fn s(v: &Value) -> Option<&str> { v.as_str().filter(|s| !s.is_empty()) }
fn txt(v: &Value) -> Value { match v { Value::String(s) if !s.is_empty() => v.clone(), Value::Number(n) => json!(n.to_string()), _ => Value::Null } }
fn year(v: &Value) -> Value { json!(s(v).and_then(|d| d.split('-').next())) }
fn arr(v: &Value) -> impl Iterator<Item = &Value> { v.as_array().into_iter().flatten() }
fn names(v: &Value) -> Value { let n: Vec<&str> = arr(v).filter_map(|a| s(&a["name"])).collect(); if n.is_empty() { Value::Null } else { json!(n.join(", ")) } }
/// Runs lookups side by side, a few at a time, and keeps their order.
fn many<T: Sync, U: Send>(v: &[T], f: impl Fn(&T) -> Option<U> + Sync) -> Vec<U> { v.chunks(8).flat_map(|c| std::thread::scope(|s| c.iter().map(|x| s.spawn(|| f(x))).collect::<Vec<_>>().into_iter().filter_map(|h| h.join().ok().flatten()).collect::<Vec<_>>())).collect() }

// ---- Audible, through Audnexus ----
fn tld(region: &str) -> Option<&'static str> { Some(match region { "us" => ".com", "ca" => ".ca", "uk" => ".co.uk", "au" => ".com.au", "fr" => ".fr", "de" => ".de", "jp" => ".co.jp", "it" => ".it", "in" => ".in", "es" => ".es", _ => return None }) }
fn by_asin(asin: &str, region: &str) -> Option<Value> { let r = if region.is_empty() { String::new() } else { format!("?region={region}") }; net::json(&format!("https://api.audnex.us/books/{}{r}", crate::escape(&asin.to_uppercase())), 10, &[]).filter(|v| s(&v["asin"]).is_some()) }
fn audible(title: &str, author: &str, asin: &str, region: &str) -> Vec<Value> {
    let region = if tld(region).is_some() { region } else { "" }; let mut v: Vec<Value> = [asin, title].iter().filter(|a| is_asin(a)).find_map(|a| by_asin(a, region)).into_iter().collect();
    if v.is_empty() {
        let mut q = vec![("num_results", "10"), ("products_sort_by", "Relevance"), ("title", title)]; if !author.is_empty() { q.push(("author", author)) }
        let found = net::json(&format!("https://api.audible{}/1.0/catalog/products?{}", tld(region).unwrap_or(".com"), net::query(&q)), 10, &[]).unwrap_or_default(); let ids: Vec<String> = arr(&found["products"]).filter_map(|p| s(&p["asin"]).map(Into::into)).collect(); v = many(&ids, |a| by_asin(a, region));
    }
    v.iter().map(|b| {
        let g = |k: &str| { let mut seen = HashSet::new(); let v: Vec<&str> = arr(&b["genres"]).filter(|g| g["type"] == k).filter_map(|g| s(&g["name"])).filter(|n| seen.insert(*n)).collect(); if v.is_empty() { Value::Null } else { json!(v) } };
        let series: Vec<Value> = ["seriesPrimary", "seriesSecondary"].iter().filter(|k| b[**k].is_object()).map(|k| { let p = txt(&b[*k]["position"]); let p = p.as_str().unwrap_or(""); json!({"series": b[*k]["name"], "sequence": re!(r"\.\d+|\d+(?:\.\d+)?").find(p).map_or(p, |m| m.as_str())}) }).collect();
        let lang = s(&b["language"]).map(|l| { let mut c = l.chars(); c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default() });
        json!({"title": b["title"], "subtitle": txt(&b["subtitle"]), "author": names(&b["authors"]), "narrator": names(&b["narrators"]), "publisher": b["publisherName"], "publishedYear": year(&b["releaseDate"]), "description": txt(&b["summary"]), "cover": b["image"], "asin": b["asin"], "isbn": b["isbn"], "genres": g("genre"), "tags": g("tag"), "series": if series.is_empty() { Value::Null } else { json!(series) }, "language": lang, "duration": js_num(&b["runtimeLengthMin"]).map_or(json!(0), num), "region": b["region"], "rating": b["rating"], "abridged": b["formatType"] == "abridged", "explicit": truthy(&b["isAdult"])})
    }).collect()
}
/// Audnexus asks for a pause between author and chapter lookups.
fn audnexus(path: &str) -> Option<Value> { static LAST: Mutex<Option<Instant>> = Mutex::new(None); { let mut l = LAST.lock().unwrap_or_else(|e| e.into_inner()); if let Some(w) = l.and_then(|t| Duration::from_millis(150).checked_sub(t.elapsed())) { std::thread::sleep(w) } *l = Some(Instant::now()) } net::json(&format!("https://api.audnex.us{path}"), 10, &[]) }
fn reg(r: &str) -> String { if r.is_empty() { String::new() } else { format!("region={}", crate::escape(r)) } }
pub fn chapters(asin: &str, region: &str) -> Option<Value> { audnexus(&format!("/books/{}/chapters?{}", crate::escape(&asin.to_uppercase()), reg(region))) }
fn author_data(a: Value) -> Value { json!({"asin": a["asin"], "description": a["description"], "image": txt(&a["image"]), "name": a["name"]}) }
pub fn author_by_asin(asin: &str, region: &str) -> Option<Value> { if !is_asin(asin) { return None } audnexus(&format!("/authors/{}?{}", asin.to_uppercase(), reg(region))).filter(|a| a["asin"].is_string()).map(author_data) }
fn author_list(name: &str, region: &str) -> Vec<Value> { match audnexus(&format!("/authors?name={}&{}", crate::escape(name), reg(region))) { Some(Value::Array(a)) => a, _ => vec![] } }
pub fn author_by_name(name: &str, region: &str) -> Option<Value> { if name.is_empty() { return None } let v = author_list(name, region); let (d, a) = v.iter().filter_map(|a| Some((levenshtein(s(&a["name"])?, name, true), a))).min_by_key(|x| x.0)?; if d > 3 { return None } author_by_asin(s(&a["asin"])?, region) }

// ---- The other services ----
fn google(title: &str, author: &str) -> Vec<Value> {
    let a = if author.is_empty() { String::new() } else { format!("+inauthor:{}", crate::escape(author)) }; let v = net::json(&format!("https://www.googleapis.com/books/v1/volumes?q=intitle:{}{a}", crate::escape(title)), 10, &[]).unwrap_or_default();
    arr(&v["items"]).filter(|i| i["volumeInfo"].is_object()).map(|i| { let b = &i["volumeInfo"]; let id = |k: &str| arr(&b["industryIdentifiers"]).find(|x| x["type"] == k).map(|x| x["identifier"].clone()); let who: Vec<&str> = arr(&b["authors"]).filter_map(s).collect();
        json!({"id": i["id"], "title": b["title"], "subtitle": txt(&b["subtitle"]), "author": if who.is_empty() { None } else { Some(who.join(", ")) }, "publisher": b["publisher"], "publishedYear": year(if b["publisherDate"].is_string() { &b["publisherDate"] } else { &b["publishedDate"] }), "description": b["description"], "cover": b["imageLinks"].as_object().and_then(|o| o.values().next_back()).and_then(s).map(|c| c.replacen("http:", "https:", 1)), "genres": if b["categories"].is_array() { b["categories"].clone() } else { Value::Null }, "isbn": id("ISBN_13").or(id("ISBN_10"))}) }).collect()
}
fn openlibrary(title: &str) -> Vec<Value> {
    let v = net::json(&format!("https://openlibrary.org/search.json?limit=20&title={}", crate::escape(title)), 10, &[]).unwrap_or_default(); let docs: Vec<&Value> = arr(&v["docs"]).take(20).collect();
    many(&docs, |d| { let key = s(&d["key"])?; let w = net::json(&format!("https://openlibrary.org{key}.json"), 10, &[]).unwrap_or_default(); let who: Vec<&str> = arr(&d["author_name"]).filter_map(s).collect(); let y = js_num(&d["first_publish_year"]).map(|n| n.to_string()).or(s(&w["first_publish_date"]).and_then(|x| x.split('-').next()).filter(|y| y.parse::<f64>().is_ok()).map(Into::into)); let desc = s(&w["description"]).or(s(&w["description"]["value"]));
        Some(json!({"title": d["title"], "author": if who.is_empty() { None } else { Some(who.join(", ")) }, "publishedYear": y, "edition": d["cover_edition_key"], "cover": s(&d["cover_edition_key"]).map(|k| format!("https://covers.openlibrary.org/b/OLID/{k}-L.jpg")), "id": key.rsplit('/').next(), "key": key, "covers": arr(&w["covers"]).filter_map(Value::as_i64).filter(|c| *c > 0).map(|c| format!("https://covers.openlibrary.org/b/id/{c}-L.jpg")).collect::<Vec<_>>(), "first_publish_date": w["first_publish_date"], "description": desc})) })
}
fn itunes(term: &str, kind: &str, more: &[(&str, &str)]) -> Vec<Value> { if term.is_empty() { return vec![] } let mut q = vec![("term", term), ("media", kind), ("entity", kind)]; q.extend(more); match net::json(&format!("https://itunes.apple.com/search?{}", net::query(&q)), 10, &[]) { Some(mut v) => match v["results"].take() { Value::Array(a) => a, _ => vec![] }, _ => vec![] } }
fn itunes_cover(d: &Value) -> Value {
    if s(&d["artworkUrl600"]).is_some() { return d["artworkUrl600"].clone() } let sizes: Vec<(u32, &str)> = d.as_object().into_iter().flatten().filter_map(|(k, v)| Some((k.strip_prefix("artworkUrl")?.parse().ok()?, s(v)?))).collect(); if let Some(x) = sizes.iter().find(|x| x.0 > 600) { return json!(x.1) }
    for (n, u) in &sizes { let b = format!("{n}x{n}bb"); if u.contains(&b) { return json!(u.replacen(&b, "600x600bb", 1)) } } json!(sizes.last().map(|x| x.1))
}
fn itunes_author(a: &str) -> String {
    let tidy = |x: &str| x.replace(',', "").split_whitespace().collect::<Vec<_>>().join(" "); let Some((head, last)) = a.trim().rsplit_once(" & ") else { return tidy(a) }; let mut v: Vec<String> = vec![];
    for p in head.split(',').filter_map(some) { match v.last_mut() { Some(l) if !p.contains(' ') => { l.push(' '); l.push_str(&p) } _ => v.push(p) } } let l = tidy(last); if !l.is_empty() { v.push(l) } v.join(", ")
}
fn itunes_books(term: &str) -> Vec<Value> { itunes(term, "audiobook", &[]).iter().map(|d| json!({"id": d["collectionId"], "artistId": d["artistId"], "title": d["collectionName"], "author": itunes_author(s(&d["artistName"]).unwrap_or("")), "description": txt(&d["description"]), "publishedYear": year(&d["releaseDate"]), "genres": s(&d["primaryGenreName"]).map(|g| vec![g]), "cover": itunes_cover(d)})).collect() }
pub fn podcasts(term: &str, country: &str) -> Vec<Value> { let more: &[(&str, &str)] = if country.is_empty() { &[] } else { &[("country", country)] }; itunes(term, "podcast", more).iter().map(|d| { let t = s(&d["description"]).unwrap_or(""); json!({"id": d["collectionId"], "artistId": if d["artistId"].is_null() { Value::Null } else { d["artistId"].clone() }, "title": d["collectionName"], "artistName": d["artistName"], "description": sanitize(t), "descriptionPlain": plain(t), "releaseDate": d["releaseDate"], "genres": if d["genres"].is_array() { d["genres"].clone() } else { json!([]) }, "cover": itunes_cover(d), "trackCount": d["trackCount"], "feedUrl": d["feedUrl"], "pageUrl": d["collectionViewUrl"], "explicit": d["trackExplicitness"] == "explicit"}) }).collect() }
fn covers_site(q: &str) -> Vec<Value> { match net::json(&format!("https://api.audiobookcovers.com/cover/bytext/?q={}", crate::escape(q)), 10, &[]) { Some(Value::Array(a)) => a.iter().filter_map(|i| s(&i["versions"]["png"]["original"])).map(|c| json!({"cover": c})).collect(), _ => vec![] } }
fn fantlab(title: &str, author: &str) -> Vec<Value> {
    let q = if author.is_empty() { title.to_string() } else { format!("{title} {author}") }; let Some(Value::Array(v)) = net::json(&format!("https://api.fantlab.ru/search-works?q={}&page=1&onlymatches=1", crate::escape(&q)), 10, &[]) else { return vec![] };
    many(&v, |i| {
        if i["work_type_id"].as_i64().is_some_and(|t| [7, 11, 12, 22, 23, 24, 25, 26, 46, 47, 49, 51, 52, 55, 56, 57].contains(&t)) { return None } let id = js_num(&i["work_id"])?; let b = net::json(&format!("https://api.fantlab.ru/work/{id}/extended"), 10, &[])?;
        let eds = &b["editions_blocks"]; let ed = if eds["30"].is_object() { &eds["30"] } else { &eds["10"] }; let last = ed["list"].as_array().and_then(|l| l.last()).cloned().unwrap_or_default(); let img = js_num(&last["edition_id"]).and_then(|e| net::json(&format!("https://api.fantlab.ru/edition/{e}"), 10, &[])).map(|e| e["image"].clone()).unwrap_or_default(); let img = s(&img).or(s(&b["image"]));
        let g: Vec<Value> = arr(&b["classificatory"]["genre_group"]).find(|g| js_num(&g["genre_group_id"]) == Some(1.0)).and_then(|g| g["genre"].get(0)).map(|r| [r["label"].clone()].into_iter().chain(arr(&r["genre"]).map(|x| x["label"].clone())).filter(|l| s(l).is_some()).collect()).unwrap_or_default();
        Some(json!({"id": b["work_id"], "title": b["work_name"], "subtitle": txt(&b["work_name_alts"][0]), "author": names(&b["authors"]), "publisher": null, "publishedYear": b["work_year"], "description": b["work_description"], "cover": img.map(|i| format!("https://fantlab.ru{i}")), "genres": g, "isbn": txt(&last["isbn"])}))
    })
}
fn custom(app: &App, slug: &str, title: &str, author: &str, isbn: &str, kind: &str) -> Vec<Value> {
    let id = slug.trim_start_matches("custom-"); let Some((url, auth)): Option<(String, Option<String>)> = app.db.read().query_row("SELECT url,authHeaderValue FROM customMetadataProviders WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional().ok().flatten() else { return vec![] };
    let mut q = vec![("mediaType", kind), ("query", title)]; if !author.is_empty() { q.push(("author", author)) } if !isbn.is_empty() { q.push(("isbn", isbn)) } let h = auth.filter(|a| !a.is_empty()); let head: Vec<(&str, &str)> = h.iter().map(|a| ("Authorization", a.as_str())).collect();
    let v = net::json(&format!("{url}/search?{}", net::query(&q)), 10, &head).unwrap_or_default(); if kind == "podcast" { return arr(&v["matches"]).cloned().collect() } let list = |v: &Value| -> Value { let l: Vec<String> = match v { Value::String(s) => s.split(',').filter_map(some).collect(), Value::Array(a) => a.iter().filter_map(|x| some(x.as_str()?)).collect(), _ => vec![] }; if l.is_empty() { Value::Null } else { json!(crate::text::dedupe(l)) } };
    arr(&v["matches"]).map(|m| {
        let mut o = json!({}); for k in ["title", "subtitle", "author", "narrator", "publisher", "publishedYear", "cover", "isbn", "asin", "language"] { let t = match &m[k] { Value::Array(a) => json!(a.iter().filter_map(|x| txt(x).as_str().map(str::to_string)).collect::<Vec<_>>().join(",")), v => txt(v) }; if !t.is_null() { o[k] = t } }
        if let Some(d) = s(&m["description"]) { o["description"] = json!(sanitize(d)) } for k in ["genres", "tags"] { let l = list(&m[k]); if !l.is_null() { o[k] = l } } if let Some(d) = js_num(&m["duration"]) { o["duration"] = num(d) }
        let se: Vec<Value> = arr(&m["series"]).filter_map(|x| { let mut j = json!({"series": s(&x["series"])?}); let q = txt(&x["sequence"]); if !q.is_null() { j["sequence"] = q } Some(j) }).collect(); if !se.is_empty() { o["series"] = json!(se) } o
    }).collect()
}

// ---- Searching ----
fn spaces(t: &str) -> String { t.split_whitespace().collect::<Vec<_>>().join(" ") }
fn clean_title(t: &str, keep: bool) -> String { let t = spaces(t); let t = if keep { &t } else { t.split_once(": ").or(t.split_once(" - ")).map_or(t.as_str(), |x| x.0) }; unaccent(&spaces(&re!(r"\([^)]*\)").replace_all(t, "")).replace('\'', "")).to_lowercase() }
fn clean_author(a: &str) -> String {
    let a = unaccent(&spaces(a)).to_lowercase(); let a = re!(r"([a-z])\.([a-z])").replace_all(&a, "$1. $2").into_owned(); let w: Vec<&str> = a.split(' ').collect(); let one = |x: &str| re!(r"^[a-z]\.?$").is_match(x); let word = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_'); let mut out: Vec<&str> = vec![]; let mut i = 0;
    while i < w.len() { // Middle initials go, but only between two real names.
        if one(w[i]) && out.last().is_some_and(|p| { let mut c = p.chars().rev(); word(c.next()) && word(c.next()) }) { let mut k = i; while k < w.len() && one(w[k]) { k += 1 } if w.get(k).is_some_and(|n| { let mut c = n.chars(); word(c.next()) && word(c.next()) }) { i = k; continue } } out.push(w[i]); i += 1 }
    re!(r" et al\.?( |$)").replace_all(&out.join(" "), "$1").into_owned()
}
fn alike(a: &str, b: &str) -> f64 { let n = a.chars().count().max(b.chars().count()); if n == 0 { 1.0 } else { 1.0 - levenshtein(a, b, true) as f64 / n as f64 } }
fn near(v: Vec<Value>, title: &str, author: &str) -> Vec<Value> {
    let (st, sa) = (clean_title(title, false), clean_author(author)); let mut out: Vec<(usize, Value)> = v.into_iter().filter_map(|b| {
        let t = s(&b["title"])?.to_string(); let ct = clean_title(&t, false); let td = levenshtein(&ct, title, true); if !((st.len() > 4 && ct.contains(&st)) || (title.len() > 4 && t.contains(title))) && td > 4 { return None } let (mut ad, mut most) = (0, t.len());
        if !author.is_empty() { let a = s(&b["author"]).unwrap_or(""); let ca = clean_author(a); most += a.len(); ad = if a.is_empty() { author.len() } else { levenshtein(&ca, &sa, true).min(levenshtein(a, author, true)) }; if !((sa.len() > 4 && ca.contains(&sa)) || (author.len() > 4 && a.contains(author))) && ad > 4 { return None } } if most < 5 && td + ad > 0 { return None } Some((td + ad, b)) }).collect();
    out.sort_by_key(|x| x.0); out.into_iter().map(|x| x.1).collect()
}
fn once(provider: &str, title: &str, author: &str, asin: &str) -> Vec<Value> {
    let mut v = match provider { "itunes" => itunes_books(title), "openlibrary" => near(openlibrary(title), title, author), "fantlab" => fantlab(title, author), "audiobookcovers" => covers_site(title), p if p.starts_with("audible") => audible(title, author, asin, p.split_once('.').map_or("", |x| x.1)), _ => google(title, author) };
    for b in &mut v { if let Some(d) = s(&b["description"]).map(sanitize) { b["descriptionPlain"] = json!(plain(&d)); b["description"] = json!(d) } } v
}
/// Pieces of a messy title that may be the real one, best guess first.
fn title_guesses(parts: &[String], author: &str) -> Vec<String> {
    let mut v: Vec<(String, u8, usize)> = vec![]; let put = |v: &mut Vec<(String, u8, usize)>, t: String, p, k| match v.iter_mut().find(|x| x.0 == t) { Some(x) => { x.1 = p; x.2 = k } None => v.push((t, p, k)) };
    for (k, part) in parts.iter().enumerate() {
        let mut t = part.clone(); if !author.is_empty() { let c = clean_author(part); let r = regex_lite::Regex::new(&format!(r"(^| | by |){}( |$)", regex_lite::escape(author))).unwrap(); let x = r.replace_all(&c, "$2").into_owned(); if x != c { t = x.trim().into() } }
        let full = clean_title(&t, false).trim().to_string(); if full.is_empty() { continue } let mut c = full.clone();
        for (r, w) in [(re!(r"(: |[,;_]| by ).*"), ""), (re!(r"(^| )\d+k(bps)?( |$)"), " "), (re!(r" (2nd|3rd|\d+th)\s+ed(\.|ition)?"), ""), (re!(r"(^| |\.)(m4b|m4a|mp3)( |$)"), ""), (re!(r" a novel.*$"), ""), (re!(r"(^| )(un)?abridged( |$)"), " "), (re!(r"^\d+ | \d+$"), "")] { c = r.replace_all(&c, w).trim().to_string() }
        put(&mut v, full.clone(), (c != full) as u8, k); if c != full && !c.is_empty() { put(&mut v, c, 0, k) }
    }
    v.sort_by_key(|x| (x.0.bytes().all(|b| b.is_ascii_digit()), x.1, x.2)); v.into_iter().map(|x| x.0).collect()
}
fn real_author(name: &str) -> Option<String> { author_list(name, "").iter().take(11).find_map(|a| { let c = clean_author(s(&a["name"])?); if c.is_empty() { None } else if c.contains(name) { Some(name.to_string()) } else if name.contains(&c) || levenshtein(&c, name, true) <= 2 { Some(c) } else { None } }) }
pub struct Ask<'a> { pub provider: &'a str, pub title: &'a str, pub author: &'a str, pub isbn: &'a str, pub asin: &'a str, pub fuzzy: usize }
pub fn books(app: &App, item: Option<&Item>, q: &Ask) -> Vec<Value> {
    if q.provider.starts_with("custom-") { return custom(app, q.provider, q.title, q.author, q.isbn, "book") } if q.title.is_empty() { return vec![] }
    let cut = |t: &str| t.chars().take(500).collect::<String>(); let (title, author) = (cut(q.title), cut(q.author)); let (mut qt, mut qa) = (title.clone(), author.clone()); let mut v = once(q.provider, &qt, &qa, q.asin);
    if v.is_empty() && q.fuzzy > 0 {
        let t = title.trim().to_lowercase(); let ca = clean_author(author.trim()); let t = re!(r"\[[^\]]*\]|\([^)]*\)|\{[^}]*\}|_").replace_all(&t, " - ").into_owned(); let parts: Vec<String> = re!(r" - | -|- ").split(&t).map(Into::into).collect();
        let mut names: Vec<String> = vec![]; for n in [ca.clone()].into_iter().chain(parts.iter().map(|p| clean_author(p).trim().to_string())) { if !n.is_empty() && !names.contains(&n) { names.push(n) } } let mut who: Vec<String> = vec![]; for n in names.iter().take(8).filter_map(|n| real_author(n)) { if !who.contains(&n) { who.push(n) } }
        if who.is_empty() && !ca.is_empty() { let a = re!(r"[,/-].*$").replace(&ca, "").trim().to_string(); who.push(if a.is_empty() { ca } else { a }) } who.push(String::new()); let mut n = 0;
        'all: for a in &who { for t in title_guesses(&parts, a) { if t == qt && *a == qa { continue } n += 1; if n > q.fuzzy { break 'all } qt = t; qa = a.clone(); v = once(q.provider, &qt, &qa, q.asin); if !v.is_empty() { break 'all } } }
    }
    if let Some(i) = item && q.provider.starts_with("audible") {
        let mins = i.duration(None) / 60.0; for b in &mut v { let c = confidence(b, mins, &qt, &qa, is_asin(&title)); b["matchConfidence"] = json!(c) }
        if mins > 0.0 { let far = |b: &Value| b["duration"].as_f64().filter(|d| *d > 0.0).map_or(f64::INFINITY, |d| (d - mins).abs()); v.sort_by(|a, b| far(a).total_cmp(&far(b))) }
    } v
}
fn confidence(b: &Value, mins: f64, title: &str, author: &str, exact: bool) -> f64 {
    if exact { return 1.0 } let d = match b["duration"].as_f64() { Some(x) if mins > 0.0 => { let d = (x - mins).abs(); if d <= 1.0 { 1.0 } else if d <= 5.0 { 1.1 - 0.1 * d } else if d <= 10.0 { 1.2 - 0.12 * d } else { 0.0 } } _ => 0.1 };
    let sub = title.contains(": ") || title.contains(" - "); let mut bt = clean_title(s(&b["title"]).unwrap_or(""), sub); if sub && let Some(x) = s(&b["subtitle"]) { bt = format!("{bt}: {x}") } let t = alike(&clean_title(title, sub), &bt); let (qa, ba) = (clean_author(author), clean_author(s(&b["author"]).unwrap_or("")));
    let a = if qa.is_empty() { 1.0 } else if ba.split(',').all(|p| p.trim().is_empty()) { 0.0 } else { ba.split(',').map(|p| alike(&qa, p.trim())).fold(alike(&qa, &ba), f64::max) }; (0.7 * d + 0.2 * t + 0.1 * a).clamp(0.0, 1.0)
}
pub fn covers(app: &App, provider: &str, title: &str, author: &str) -> Vec<String> {
    let list: Vec<&str> = match provider { "all" => PROVIDERS.to_vec(), "best" => vec!["google", "fantlab", "audible"], p => vec![p] }; let found: HashMap<&str, Vec<Value>> = std::thread::scope(|s| list.iter().map(|p| (*p, s.spawn(|| books(app, None, &Ask { provider: p, title, author, isbn: "", asin: "", fuzzy: 5 })))).collect::<Vec<_>>().into_iter().map(|(p, h)| (p, h.join().unwrap_or_default())).collect());
    let mut out: Vec<String> = vec![]; for p in list { for b in &found[p] { for c in arr(&b["covers"]).chain([&b["cover"]]).filter_map(s) { if !out.iter().any(|o| o == c) { out.push(c.into()) } } } } out
}
/// The title and author to search with for an item.
pub fn known(i: &Item) -> (String, String, String, String) { match &i.media { Media::Book(b) => (b.title.clone().unwrap_or_default(), i.play_author().unwrap_or_default(), b.isbn.clone().unwrap_or_default(), b.asin.clone().unwrap_or_default()), Media::Podcast(p) => (p.title.clone().unwrap_or_default(), p.author.clone().unwrap_or_default(), String::new(), String::new()) } }

#[cfg(test)] mod tests { use super::*;
    #[test] fn cleaning() { assert_eq!(clean_author("J.R.R. Tolkien"), "j. r.r. tolkien"); assert_eq!(clean_author("Arthur C. Clarke"), "arthur clarke"); assert_eq!(clean_title("L'Été (Unabridged): Part One", false), "lete"); assert_eq!(itunes_author("Smith, Jr, Ann Lee & Bo Ray, PhD"), "Smith Jr, Ann Lee, Bo Ray PhD"); }
    #[test] fn guesses() { let g = title_guesses(&["01 great book by ann lee".into(), "unabridged 64kbps".into()], "ann lee"); assert_eq!(g[0], "great book") }
}
