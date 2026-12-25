//! Names, folder titles, safe HTML and small XML files, read by the same rules Audiobookshelf uses.


macro_rules! re { ($s:expr) => {{ static R: std::sync::LazyLock<regex_lite::Regex> = std::sync::LazyLock::new(|| regex_lite::Regex::new($s).unwrap()); &*R }} }
pub(crate) use re;
pub fn some(s: &str) -> Option<String> { let t = s.trim(); (!t.is_empty()).then(|| t.to_string()) }
pub fn ext(name: &str) -> &str { let b = name.rsplit('/').next().unwrap_or(name); match b.rfind('.') { Some(i) if i > 0 => &b[i..], _ => "" } }
pub fn stem(name: &str) -> &str { let b = name.rsplit('/').next().unwrap_or(name); &b[..b.len() - ext(b).len()] }

// ---- People ----
const SUFFIX: &[&str] = &["esq", "esquire", "jr", "jnr", "sr", "snr", "2", "ii", "iii", "iv", "md", "phd", "j.d.", "ll.m.", "m.d.", "d.o.", "d.c.", "p.c.", "ph.d."];
const PREFIX: &[&str] = &["ab", "bar", "bin", "da", "dal", "de", "de la", "del", "della", "der", "di", "du", "ibn", "l'", "la", "le", "san", "st", "st.", "ste", "ter", "van", "van de", "van der", "van den", "vel", "ver", "vere", "von"];
const TITLE: &[&str] = &["dr", "miss", "mr", "mrs", "ms", "prof", "sir", "frau", "herr", "hr", "monsieur", "captain", "doctor", "judge", "officer", "professor", "ind", "misc", "mx"];
const JOIN: &[&str] = &["&", "and", "et", "e", "of", "the", "und", "y"];
const CASED: &[&str] = &["e", "y", "av", "af", "da", "dal", "de", "del", "der", "di", "la", "le", "van", "der", "den", "vel", "von", "II", "III", "IV", "J.D.", "LL.M.", "M.D.", "D.O.", "D.C.", "Ph.D."];

fn title_case(s: &str) -> String {
    s.split(' ').map(|w| {
        if let Some(c) = CASED.iter().find(|c| c.to_lowercase() == w.to_lowercase()) { return c.to_string() }
        let c: Vec<char> = w.chars().collect(); let up = |c: &[char]| c.iter().flat_map(|c| c.to_uppercase()).collect::<String>(); let low = |c: &[char]| c.iter().flat_map(|c| c.to_lowercase()).collect::<String>();
        if c.len() == 1 { up(&c) } else if c.len() > 2 && up(&c[..1]) == c[0].to_string() && low(&c[1..2]) == c[1].to_string() && up(&c[2..]) == c[2..].iter().collect::<String>() { c[..3].iter().collect::<String>() + &low(&c[3..]) } else if c.is_empty() { String::new() } else { up(&c[..1]) + &low(&c[1..]) }
    }).collect::<Vec<_>>().join(" ")
}
/// Splits a name into (first and middle names, last name), dropping titles, suffixes and nicknames.
pub fn full_name(input: &str) -> (String, String) {
    let input = input.trim(); if input.is_empty() { return Default::default() }
    let fix = input == input.to_uppercase() || input == input.to_lowercase(); let mut s = format!(" {input} ");
    let nick = re!(r#"\s(?:[‘’']([^‘’']+)[‘’']|[“”"]([^“”"]+)[“”"]|\[([^\]]+)\]|\(([^\)]+)\)),?\s"#); while let Some(m) = nick.find(&s) { let (a, b) = (m.start(), m.end()); s.replace_range(a..b, " ") }
    let s = s.trim(); if s.is_empty() { return Default::default() }
    let mut parts: Vec<String> = vec![]; let mut commas: Vec<bool> = vec![false];
    for p in s.split(' ') { match p.strip_suffix(',') { Some(p) => { parts.push(p.into()); commas.push(true) } None => { parts.push(p.into()); commas.push(false) } } }
    fn take(parts: &mut Vec<String>, commas: &mut Vec<bool>, i: usize) { parts.remove(i); if commas[i] && i + 1 < commas.len() { commas.remove(i + 1); } else { commas.remove(i); } }
    let known = |l: &[&str], p: &str| { let p = p.to_lowercase(); let p = p.strip_suffix('.').unwrap_or(&p).to_string(); l.contains(&p.as_str()) || l.contains(&format!("{p}.").as_str()) };
    for i in (1..parts.len()).rev() { if known(SUFFIX, &parts[i]) { take(&mut parts, &mut commas, i) } } if parts.is_empty() { return Default::default() }
    for i in (0..parts.len()).rev() { if known(TITLE, &parts[i]) { take(&mut parts, &mut commas, i) } } if parts.is_empty() { return Default::default() }
    if parts.len() > 1 { for i in (0..=parts.len() - 2).rev() { if PREFIX.contains(&parts[i].to_lowercase().as_str()) { let n = parts.remove(i + 1); parts[i] = format!("{} {n}", parts[i]); commas.remove(i + 1); } } }
    if parts.len() > 2 { let mut i = parts.len() as i64 - 3; while i >= 0 { let k = i as usize; if k + 2 < parts.len() && JOIN.contains(&parts[k + 1].to_lowercase().as_str()) { parts[k] = format!("{} {} {}", parts[k], parts[k + 1], parts[k + 2]); parts.drain(k + 1..k + 3); commas.drain(k + 1..(k + 3).min(commas.len())); i -= 1 } i -= 1 } }
    commas.pop(); let first = commas.iter().position(|c| *c); let mut left = commas.iter().filter(|c| **c).count();
    if first.is_some_and(|f| f > 1) || left > 1 { for i in (2..parts.len()).rev() { if commas.get(i) == Some(&true) { parts.remove(i); commas.remove(i); left -= 1 } else { break } } }
    let last; if left > 0 { let at = commas.iter().position(|c| *c).unwrap_or(0).min(parts.len()); last = parts.drain(..at).collect::<Vec<_>>().join(" ") } else { last = parts.pop().unwrap_or_default() }
    let first = parts.join(" "); if fix { (title_case(&first), title_case(&last)) } else { (first, last) }
}
/// "Ann Reed" becomes "Reed, Ann".
pub fn last_first(name: &str) -> String { let (f, l) = full_name(name); match (f.is_empty(), l.is_empty()) { (_, true) => f, (true, _) => l, _ => format!("{l}, {f}") } }
pub fn dedupe(v: impl IntoIterator<Item = String>) -> Vec<String> { let mut o: Vec<String> = vec![]; for s in v { let s = s.trim().to_string(); if !s.is_empty() && !o.contains(&s) { o.push(s) } } o }
/// Reads "Ann Reed & Bo Lind", "Reed, Ann, Lind, Bo" and similar lists.
pub fn names(s: &str) -> Vec<String> {
    if s.is_empty() { return vec![] }
    let outer: Vec<&str> = if s.contains('&') { s.split('&').collect() } else if s.contains(" and ") { s.split(" and ").collect() } else if s.contains(';') { s.split(';').collect() } else { vec![s] };
    let mut v: Vec<String> = outer.iter().flat_map(|p| p.split(',')).map(|p| p.trim().to_string()).collect();
    if v[0].chars().any(|c| matches!(c, '\u{4e00}'..='\u{9fff}' | '\u{3040}'..='\u{30ff}' | '\u{31f0}'..='\u{31ff}')) { return dedupe(v) }
    let show = |(f, l): (String, String)| if f.is_empty() { l } else { format!("{f} {l}") };
    if v.len() == 1 { return dedupe([show(full_name(s))]) }
    let last = s.contains(',') && (!v[0].contains(' ') || full_name(&v[0]).0.is_empty()); if last && v.len() % 2 == 1 { v.pop(); }
    dedupe(if last { v.chunks(2).map(|c| show((c[1].clone(), c[0].clone()))).collect::<Vec<_>>() } else { v.iter().map(|p| show(full_name(p))).collect() })
}
/// "The Tide Cycle #2" becomes the name and "2".
pub fn series(s: &str) -> (String, Option<String>) { match re!(r" #([^#\s]+)$").captures(s) { Some(c) => (s[..c.get(0).unwrap().start()].to_string(), Some(c[1].to_string())), None => (s.to_string(), None) } }

// ---- Folder names ----
#[derive(Default, Debug)] pub struct Folder { pub title: String, pub subtitle: Option<String>, pub asin: Option<String>, pub authors: Vec<String>, pub narrators: Vec<String>, pub series: Option<String>, pub sequence: Option<String>, pub year: Option<String> }
/// Reads author/series/title folders, such as "01 - The Low Water {Ann Reed}".
pub fn folder(rel: &str, subtitle: bool) -> Folder {
    let mut p: Vec<&str> = rel.split('/').collect(); let mut t = p.pop().unwrap_or("").to_string(); let series = if p.len() > 1 { p.pop() } else { None }; let author = p.pop(); let mut f = Folder { series: series.map(Into::into), ..Default::default() };
    if let Some(c) = re!(r"(?: |^)\[([A-Z0-9]{10})\]( |$)").captures(&t) { f.asin = Some(c[1].to_string()); let m = c.get(0).unwrap(); let end = m.end() - c[2].len(); t = format!("{}{}", &t[..m.start()], &t[end..]) } t = t.trim().to_string();
    if let Some(c) = re!(r"^(.*) \{(.*)\}$").captures(&t) { f.narrators = names(&c[2]); t = c[1].to_string() }
    if series.is_some() {
        let mut parts: Vec<String> = t.split(" - ").map(Into::into).collect();
        for i in 0..parts.len() {
            let Some(c) = re!(r"(?i)^(vol\.? |volume |book )?(\d{0,3}(?:\.\d{1,2})?)(\.?)(?: (.*))?$").captures(&parts[i]) else { continue }; let suffix = c.get(4).map_or("", |m| m.as_str()).to_string();
            if !suffix.is_empty() && c.get(1).is_none() && c[3].is_empty() { continue }
            f.sequence = Some(c[2].parse::<f64>().map_or(if c[2].is_empty() { "0".into() } else { c[2].to_string() }, |n| n.to_string())); if suffix.is_empty() { parts.remove(i); } else { parts[i] = suffix } break;
        }
        t = parts.join(" - ");
    }
    if let Some(c) = re!(r"^ *\(?([0-9]{4})\)? * - *(.+)").captures(&t) { f.year = Some(c[1].to_string()); t = c[2].to_string() }
    if subtitle && let Some((a, b)) = t.split_once(" - ") { f.subtitle = Some(b.to_string()); t = a.to_string() }
    f.title = t; f.authors = author.map(names).unwrap_or_default(); f
}

// ---- HTML ----
fn entity(s: &str) -> Option<(char, usize)> {
    let e = s[1..].find(';').filter(|e| *e < 12)?; let n = &s[1..1 + e];
    let c = match n { "amp" => '&', "lt" => '<', "gt" => '>', "quot" => '"', "apos" => '\'', "nbsp" => '\u{a0}', "mdash" => '—', "ndash" => '–', "hellip" => '…', "rsquo" => '’', "lsquo" => '‘', "ldquo" => '“', "rdquo" => '”', "eacute" => 'é', "egrave" => 'è', "agrave" => 'à', "ccedil" => 'ç', "ouml" => 'ö', "uuml" => 'ü', "auml" => 'ä', "szlig" => 'ß', "ntilde" => 'ñ', "copy" => '©', "reg" => '®', "trade" => '™', "bull" => '•', "middot" => '·', "deg" => '°', "pound" => '£', "euro" => '€',
        _ => char::from_u32(n.strip_prefix("#x").or(n.strip_prefix("#X")).and_then(|h| u32::from_str_radix(h, 16).ok()).or_else(|| n.strip_prefix('#')?.parse().ok())?)? };
    Some((c, e + 2))
}
fn decode(s: &str) -> String {
    if !s.contains('&') { return s.to_string() } let (mut o, mut r) = (String::with_capacity(s.len()), s);
    while let Some(i) = r.find('&') { o.push_str(&r[..i]); r = &r[i..]; match entity(r) { Some((c, n)) => { o.push(c); r = &r[n..] } None => { o.push('&'); r = &r[1..] } } } o.push_str(r); o
}
fn escape(s: &str, quote: bool) -> String { let s = s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;"); if quote { s.replace('"', "&quot;") } else { s } }
/// Finds plain ASCII text in any case without copying what it looks through.
pub fn find_nocase(h: &str, n: &str) -> Option<usize> { let (h, n) = (h.as_bytes(), n.as_bytes()); (0..(h.len() + 1).saturating_sub(n.len())).find(|i| h[*i] == n[0] && h[*i..*i + n.len()].eq_ignore_ascii_case(n)) }
/// No description needs more than this. It keeps a hostile feed from tying up the processor.
pub fn cap(s: &str) -> &str { let mut n = s.len().min(400_000); while !s.is_char_boundary(n) { n -= 1 } &s[..n] }
/// Splits HTML into text and tags. Tags come back lowercased with their attributes.
fn tokens(h: &str) -> Vec<(bool, String, String)> {
    let (mut v, mut r) = (vec![], h); let mut text = String::new();
    while let Some(i) = r.find('<') {
        text.push_str(&r[..i]); let t = &r[i + 1..];
        if t.starts_with("!--") { r = t.find("-->").map_or("", |e| &t[e + 3..]); continue }
        if !t.starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '!' || c == '?') { text.push('<'); r = t; continue }
        let mut q = None; let Some(e) = t.char_indices().find(|(_, c)| { match (q, *c) { (None, '>') => return true, (None, '"' | '\'') => q = Some(*c), (Some(x), c) if x == c => q = None, _ => {} } false }).map(|x| x.0) else { r = ""; break };
        let tag = &t[..e]; r = &t[e + 1..]; let n = tag.find(|c: char| c.is_whitespace() || (c == '/' && !tag.starts_with('/'))).unwrap_or(tag.len()); let name = tag[..n].to_ascii_lowercase();
        if !text.is_empty() { v.push((false, std::mem::take(&mut text), String::new())) }
        if ["script", "style", "textarea", "option"].contains(&name.as_str()) { r = find_nocase(r, &format!("</{name}")).map_or("", |k| r[k..].find('>').map_or("", |g| &r[k + g + 1..])); continue }
        if !tag.starts_with(['!', '?']) { v.push((true, name, tag[n..].to_string())) }
    }
    text.push_str(r); if !text.is_empty() { v.push((false, text, String::new())) } v
}
/// Keeps simple formatting and drops everything that could run or restyle a page.
pub fn sanitize(h: &str) -> String {
    let mut o = String::with_capacity(h.len()); let mut open: Vec<String> = vec![];
    for (tag, a, attrs) in tokens(cap(h)) {
        if !tag { o.push_str(&escape(&decode(&a), false)); continue }
        if let Some(n) = a.strip_prefix('/') { let n = n.trim(); if let Some(k) = open.iter().rposition(|x| x == n) { while open.len() > k { let t = open.pop().unwrap(); o.push_str(&format!("</{t}>")) } } continue }
        if !["p", "ol", "ul", "li", "a", "strong", "em", "del", "br", "b", "i"].contains(&a.as_str()) { continue } if a == "br" { o.push_str("<br />"); continue } if open.len() >= 100 { continue }
        if ["p", "li"].contains(&a.as_str()) && open.last() == Some(&a) { open.pop(); o.push_str(&format!("</{a}>")) }
        o.push('<'); o.push_str(&a);
        if a == "a" { for c in re!(r#"([a-zA-Z:-]+)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))"#).captures_iter(&attrs) { let (k, v) = (c[1].to_ascii_lowercase(), decode(c.get(2).or(c.get(3)).or(c.get(4)).map_or("", |m| m.as_str())));
            let clean: String = v.chars().filter(|c| !c.is_control() && !c.is_whitespace()).collect::<String>().to_lowercase(); let scheme = clean.split_once(':').filter(|(s, _)| s.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c)));
            if ["name", "target"].contains(&k.as_str()) || (k == "href" && !clean.starts_with("//") && scheme.is_none_or(|(s, _)| ["http", "https", "mailto"].contains(&s))) { o.push_str(&format!(" {k}=\"{}\"", escape(&v, true))) } } }
        o.push('>'); open.push(a);
    }
    while let Some(t) = open.pop() { o.push_str(&format!("</{t}>")) } o
}

// ---- XML ----
#[derive(Default, Debug)] pub struct Xml { pub name: String, pub attrs: Vec<(String, String)>, pub text: String, pub kids: Vec<Xml> }
impl Xml {
    pub fn parse(s: &str) -> Option<Xml> {
        use quick_xml::events::Event::*; let mut r = quick_xml::Reader::from_str(s.trim_start_matches('\u{feff}')); let mut stack = vec![Xml::default()]; let mut n = 0;
        let open = |e: &quick_xml::events::BytesStart| Some(Xml { name: e.name().as_ref().into(), attrs: e.attributes().with_checks(false).flatten().map(|a| (a.key.as_ref().to_string(), decode(&a.value))).collect(), ..Default::default() });
        loop { n += 1; if n > 200_000 { return None } match r.read_event().ok()? {
            Start(e) => { if stack.len() > 200 { return None } stack.push(open(&e)?) } Empty(e) => { let x = open(&e)?; stack.last_mut()?.kids.push(x) } End(_) => { let x = stack.pop()?; stack.last_mut()?.kids.push(x) }
            Text(t) => stack.last_mut()?.text.push_str(&decode(&t)), CData(t) => stack.last_mut()?.text.push_str(&t), GeneralRef(g) => { let s = format!("&{};", &*g); stack.last_mut()?.text.push_str(&decode(&s)) }
            Eof => break, _ => {} } }
        if stack.len() != 1 { return None } stack.pop()?.kids.into_iter().next()
    }
    pub fn local(&self) -> &str { self.name.rsplit(':').next().unwrap_or("") }
    pub fn attr(&self, k: &str) -> Option<&str> { self.attrs.iter().find(|a| a.0 == k).map(|a| a.1.as_str()) }
    pub fn all<'a>(&'a self, n: &'a str) -> impl Iterator<Item = &'a Xml> { self.kids.iter().filter(move |k| k.name == n) }
    pub fn child(&self, n: &str) -> Option<&Xml> { self.kids.iter().find(|k| k.local() == n) }
    pub fn get(&self, n: &str) -> Option<&str> { self.kids.iter().find(|k| k.name == n).map(|k| k.text.as_str()).filter(|t| !t.is_empty()) }
}

pub fn levenshtein(a: &str, b: &str, fold: bool) -> usize {
    let c = |s: &str| if fold { s.to_lowercase().chars().collect::<Vec<_>>() } else { s.chars().collect() }; let (a, b) = (c(a), c(b)); let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() { let mut prev = row[0]; row[0] = i + 1; for (j, y) in b.iter().enumerate() { let t = row[j + 1]; row[j + 1] = (prev + (x != y) as usize).min(row[j] + 1).min(t + 1); prev = t } } row[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn people() {
        for (a, b) in [("Ann Reed", "Reed, Ann"), ("Jan van der Berg", "van der Berg, Jan"), ("Dr. J. R. Smith Jr.", "Smith, J. R."), ("Plato", "Plato"), ("ursula marsh", "Marsh, Ursula"), ("Bo Lind (Bee) Oak", "Oak, Bo Lind")] { assert_eq!(last_first(a), b) }
        assert_eq!(names("Ann Reed & Bo Lind"), ["Ann Reed", "Bo Lind"]); assert_eq!(names("Reed, Ann, Lind, Bo"), ["Ann Reed", "Bo Lind"]); assert_eq!(names("Ann Reed, Bo Lind"), ["Ann Reed", "Bo Lind"]);
    }
    #[test] fn folders() {
        let f = folder("Ursula Marsh/The Tide/Vol. 3 - 1999 - Ebb - A Story {Ann Reed} [B0015T963C]", true); assert_eq!((f.title.as_str(), f.subtitle.as_deref(), f.sequence.as_deref(), f.year.as_deref(), f.asin.as_deref()), ("Ebb", Some("A Story"), Some("3"), Some("1999"), Some("B0015T963C"))); assert_eq!(f.narrators, ["Ann Reed"]);
        assert_eq!(folder("A/S/1.50. Name", false).sequence.as_deref(), Some("1.5")); assert_eq!(folder("A/S/2 Fast", false).sequence, None);
    }
    #[test] fn html() {
        assert_eq!(sanitize("<div><p onclick=x>A & <b>b</p> <a href='javascript:x'>c</a><script>evil()</script><a href=\"https://x.y/?a=1&amp;b\">d</a>"), "<p>A &amp; <b>b</b></p> <a>c</a><a href=\"https://x.y/?a=1&amp;b\">d</a>");
        assert_eq!(sanitize("<a href=\"java\nscript:x\">c</a><img src=x onerror=y>"), "<a>c</a>");
    }
    #[test] fn xml() { let x = Xml::parse("<?xml version='1.0'?><a:p b='1&amp;2'><dc:t>x &amp; y</dc:t><dc:t/></a:p>").unwrap(); assert_eq!((x.local(), x.attr("b"), x.get("dc:t"), x.kids.len()), ("p", Some("1&2"), Some("x & y"), 2)); assert!(Xml::parse("<a><b></a>").is_none()) }
}
/// Turns any text into a safe file name, the way Audiobookshelf does.
pub fn file_name(s: &str) -> String {
    use unicode_normalization::UnicodeNormalization; let s: String = s.nfc().collect::<String>().replacen(':', " - ", 1).chars().filter(|c| !"/?<>\\:*|\"".contains(*c) && !c.is_control()).collect(); let s = s.split_whitespace().collect::<Vec<_>>().join(" "); let s = s.trim_end_matches(['.', ' ']);
    if re!(r"(?i)^(con|prn|aux|nul|com[0-9]|lpt[0-9])(\..*)?$").is_match(s) { return String::new() } let e = ext(s); let e = if e.len() > 12 { "" } else { e }; let base = &s[..s.len() - e.len()]; let mut n = 0; let base: String = base.chars().take_while(|c| { n += c.len_utf8().max(c.len_utf16() * 2); n + e.len() * 2 <= 250 }).collect(); format!("{}{e}", base.trim_end())
}
#[cfg(test)] mod names { use super::*; #[test] fn files() { assert_eq!(file_name("A: B/C?.mp3"), "A - BC.mp3"); assert_eq!(file_name("../../etc"), "....etc"); assert_eq!(file_name(".."), ""); assert_eq!(file_name("CON.txt"), ""); assert!(file_name(&"é".repeat(500)).len() <= 250) } }
