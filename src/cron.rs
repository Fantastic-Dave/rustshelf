//! Just enough of cron to follow the schedules Audiobookshelf stores, such as `0 */4 * * 1-5`.
use chrono::{DateTime, Datelike, Local, Timelike};
const R: [(u32, u32); 5] = [(0, 59), (0, 23), (1, 31), (1, 12), (0, 7)];
fn field(s: &str, k: usize) -> Option<Vec<u32>> {
    let (lo, hi) = R[k]; let names: &[&str] = match k { 3 => &["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"], 4 => &["sun", "mon", "tue", "wed", "thu", "fri", "sat"], _ => &[] }; let n = |x: &str| { let x = x.to_lowercase(); names.iter().position(|m| x.starts_with(m) && x.chars().all(char::is_alphabetic)).map(|i| i as u32 + (k == 3) as u32).or(x.parse().ok()).filter(|v| (lo..=hi).contains(v)) }; let mut out = vec![];
    for p in s.split(',') { let (r, step) = match p.split_once('/') { Some((a, b)) => (a, b.parse::<u32>().ok().filter(|b| *b > 0)?), None => (p, 1) }; let (a, b) = if r == "*" { (lo, hi) } else if let Some((a, b)) = r.split_once('-') { (n(a)?, n(b)?) } else { let a = n(r)?; (a, if p.contains('/') { hi } else { a }) }; if a > b { return None } out.extend((a..=b).step_by(step as usize)) } if k == 4 && out.contains(&7) { out.push(0) } Some(out)
}
fn parts(s: &str) -> Option<Vec<Vec<u32>>> { let mut v: Vec<&str> = s.split_whitespace().collect(); if v.len() == 6 { field(v[0], 0)?; v.remove(0); } if v.len() != 5 { return None } v.iter().enumerate().map(|(k, f)| field(f, k)).collect() }
pub fn valid(s: &str) -> bool { parts(s).is_some() }
pub fn due(s: &str, t: &DateTime<Local>) -> bool { parts(s).is_some_and(|p| [t.minute(), t.hour(), t.day(), t.month(), t.weekday().num_days_from_sunday()].iter().zip(&p).all(|(n, p)| p.contains(n))) }
#[cfg(test)] mod tests { use super::*; use chrono::TimeZone; #[test] fn times() { let t = Local.with_ymd_and_hms(2026, 12, 24, 8, 30, 0).unwrap(); assert!(due("30 */4 * * *", &t) && due("*/15 8-9 24 dec thu", &t) && due("0 30 8 * * 4", &t) && !due("30 8 * * 1-3", &t) && !due("0 * * * *", &t)); assert!(!valid("61 * * * *") && !valid("* * *") && !valid("") && valid("30 1 * * *") && valid("0 0 * * 7")) } }
