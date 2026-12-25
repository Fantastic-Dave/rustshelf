//! Fetching things from the internet: details, covers and podcast episodes.
use crate::{App, db::*};
use serde_json::Value;
use std::{io::Read, net::{IpAddr, SocketAddr}, sync::{LazyLock}, time::Duration};
use ureq::{Agent, config::Config, http::{Response, Uri}, tls::{Certificate, PemItem, RootCerts, TlsConfig}, unversioned::{resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver}, transport::{DefaultConnector, NextTimeout}}};

/// Only lets a link reach the public internet, so nobody can use the server to look around the home network.
#[derive(Debug)] struct Public(DefaultResolver);
pub fn public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(a) => { let o = a.octets(); !(a.is_private() || a.is_loopback() || a.is_link_local() || a.is_unspecified() || a.is_broadcast() || a.is_multicast() || a.is_documentation() || o[0] == 0 || o[0] >= 240 || (o[0] == 100 && o[1] & 0xc0 == 64) || (o[0] == 192 && o[1] == 0 && o[2] == 0) || (o[0] == 198 && o[1] & 0xfe == 18)) }
        IpAddr::V6(a) => { let s = a.segments(); !(a.is_loopback() || a.is_unspecified() || a.is_multicast() || s[0] & 0xe000 != 0x2000 || s[0] == 0x2002 || (s[0] == 0x2001 && (s[1] == 0 || s[1] == 0xdb8))) }
    }
}
impl Resolver for Public {
    fn resolve(&self, uri: &Uri, config: &Config, t: NextTimeout) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let all = self.0.resolve(uri, config, t)?; let mut out = self.empty(); for a in all.iter().filter(|a: &&SocketAddr| public(a.ip())) { out.push(*a) } if out.is_empty() { return Err(ureq::Error::HostNotFound) } Ok(out)
    }
}
fn config() -> Config { settings().build() }
fn direct() -> Config { settings().proxy(None).build() }
fn settings() -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    let mut tls = TlsConfig::builder(); if let Some(pem) = std::env::var_os("SSL_CERT_FILE").and_then(|p| std::fs::read(p).ok()) { let v: Vec<Certificate<'static>> = ureq::tls::parse_pem(&pem).filter_map(|x| match x { Ok(PemItem::Certificate(c)) => Some(c), _ => None }).collect(); if !v.is_empty() { tls = tls.root_certs(RootCerts::from(v.into_iter())) } }
    Agent::config_builder().tls_config(tls.build()).http_status_as_error(false).max_redirects(6).timeout_connect(Some(Duration::from_secs(10))).user_agent(concat!("rustshelf/", env!("CARGO_PKG_VERSION")))
}
/// For addresses the owner set up on purpose, such as a sign-in service at home.
pub static TRUSTED: LazyLock<Agent> = LazyLock::new(|| Agent::with_parts(config(), DefaultConnector::default(), DefaultResolver::default()));
static OPEN: LazyLock<Agent> = LazyLock::new(|| if std::env::var("DISABLE_SSRF_REQUEST_FILTER").is_ok_and(|v| v == "1") { TRUSTED.clone() } else {
    // A proxy looks names up itself, which would sidestep the check, so links from people go out directly.
    Agent::with_parts(direct(), DefaultConnector::default(), Public(DefaultResolver::default()))
});
pub fn json(url: &str, secs: u64, headers: &[(&str, &str)]) -> Option<Value> {
    let mut r = TRUSTED.get(url).config().timeout_global(Some(Duration::from_secs(secs))).build(); for (k, v) in headers { r = r.header(*k, *v) }
    let mut x = match r.call() { Ok(x) => x, Err(e) => { crate::failed!("Couldn't reach {}: {e}", url.split('?').next().unwrap_or("")); return None } }; if !x.status().is_success() { return None } let b = x.body_mut().with_config().limit(20 << 20).read_to_vec().ok()?; serde_json::from_slice(&b).ok()
}
fn literal_ok(url: &str) -> bool { let Ok(u) = url.parse::<Uri>() else { return false }; if !matches!(u.scheme_str(), Some("http" | "https")) { return false } if std::env::var("DISABLE_SSRF_REQUEST_FILTER").is_ok_and(|v| v == "1") { return true } u.host().is_some_and(|h| h.trim_matches(['[', ']']).parse::<IpAddr>().map_or(true, public)) }
/// Opens a link somebody typed in or a feed mentioned.
pub fn open(url: &str, secs: u64, headers: &[(&str, &str)]) -> Res<Response<ureq::Body>> {
    if !literal_ok(url) { return Err("That link can't be used".into()) } let mut r = OPEN.get(url).config().timeout_global(Some(Duration::from_secs(secs))).build(); for (k, v) in headers { r = r.header(*k, *v) }
    let x = r.call()?; if !x.status().is_success() { return Err(format!("The other server answered {}", x.status().as_u16()).into()) } Ok(x)
}
pub fn bytes(url: &str, max: u64) -> Res<Vec<u8>> { let mut b = vec![]; open(url, 60, &[])?.into_body().into_with_config().limit(max).reader().read_to_end(&mut b)?; Ok(b) }
/// Downloads a picture and keeps it. Returns the path it is known by.
pub fn cover(app: &App, kind: &str, id: &str, url: &str) -> Res<String> { let d = bytes(url, 30 << 20)?; keep(app, kind, id, &d)?.ok_or("Invalid image".into()) }
pub fn keep(app: &App, kind: &str, id: &str, d: &[u8]) -> Res<Option<String>> { let p = if kind == "author" { crate::scan::stored_path(id, d).replace("/items/", "/authors/").replace("/cover.", ".") } else { crate::scan::stored_path(id, d) }; Ok(app.art.store(kind, id, &p, d)?.map(|_| p)) }
pub fn query(p: &[(&str, &str)]) -> String { p.iter().map(|(k, v)| format!("{k}={}", crate::escape(v))).collect::<Vec<_>>().join("&") }
#[cfg(test)] mod tests { use super::*; #[test] fn addresses() { for a in ["192.168.1.2", "127.0.0.1", "::1", "::ffff:10.0.0.1", "169.254.169.254", "fd00::1", "100.64.0.1"] { assert!(!public(a.parse().unwrap()), "{a}") } assert!(public("8.8.8.8".parse().unwrap()) && public("2606:4700::1".parse().unwrap())); assert!(!literal_ok("file:///etc/passwd") && !literal_ok("http://[::1]/x") && literal_ok("https://example.com/a")) } }
