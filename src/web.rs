//! The web page: one document with its styles and script inside, and the fonts it uses.
use crate::api::Out;

pub const PAGE: &str = concat!(include_str!("../web/head.html"), "<meta name=\"v\" content=\"", env!("CARGO_PKG_VERSION"), "\"><script>", include_str!("../web/look.js"), "</script><style>", include_str!("../web/app.css"), "</style>", include_str!("../web/body.html"), include_str!("../web/icons.svg"), "<script>", include_str!("../web/app.js"), "</script></body></html>\n");
/// What somebody sees who opens a link to one book.
const SHARE: &str = concat!(include_str!("../web/head.html"), "<meta name=\"robots\" content=\"noindex\"><script>", include_str!("../web/look.js"), "</script><style>", include_str!("../web/app.css"), "</style>", include_str!("../web/share.html"), include_str!("../web/icons.svg"), "<script>", include_str!("../web/share.js"), "</script></body></html>\n");
pub fn share() -> Out { Out { status: 200, headers: vec![("content-type", "text/html; charset=utf-8".into()), ("cache-control", "no-cache".into())], body: crate::api::Body::Text(SHARE.into()) } }
/// Scripts that run beside the page: they may only talk to this server, and run the picture decoders for PDFs.
pub const WORKER: &str = "default-src 'none'; connect-src 'self'; script-src 'self' 'wasm-unsafe-eval'";
pub fn worker() -> Out { Out::text(200, include_str!("../web/sw.js").replace("VERSION", env!("CARGO_PKG_VERSION"))).kind("text/javascript; charset=utf-8").with("cache-control", "no-cache") }
macro_rules! packed { ($($n:literal $t:literal)*) => { &[$(($n, $t, include_bytes!(concat!("../web/pdf/", $n, ".gz")))),*] } }
static PDF: &[(&str, &str, &[u8])] = packed!("pdf.mjs" "text/javascript" "worker.mjs" "text/javascript" "jbig2.wasm" "application/wasm" "openjpeg.wasm" "application/wasm" "qcms_bg.wasm" "application/wasm");
macro_rules! icons { ($($n:literal)*) => { &[$(($n, include_bytes!(concat!("../web/icons/", $n, ".png")))),*] } }
static ICONS: &[(&str, &[u8])] = icons!("192" "512" "full" "apple");
pub fn asset(p: &[&str]) -> Option<Out> {
    let o = match p { ["manifest.json"] => Out::text(200, include_str!("../web/manifest.json")).kind("application/manifest+json"), ["icons", n] => Out::bytes("image/png".into(), ICONS.iter().find(|i| n.strip_suffix(".png") == Some(i.0))?.1.to_vec()), ["pdf", v, n] if *v == env!("CARGO_PKG_VERSION") => { let f = PDF.iter().find(|f| f.0 == *n)?; return Some(Out::bytes(f.1.into(), f.2.to_vec()).with("content-encoding", "gzip").with("cache-control", "public, max-age=31536000, immutable")) } _ => return None }; Some(o.with("cache-control", "public, max-age=86400"))
}
/// Only the page's own scripts may run, so text from a feed or a file can never act as one.
pub static POLICY: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    use base64::Engine; use sha2::Digest; let h = |s: &str| format!("'sha256-{}'", base64::engine::general_purpose::STANDARD.encode(sha2::Sha256::digest(s.as_bytes())));
    format!("default-src 'self'; script-src {} {} {} 'strict-dynamic'; worker-src 'self'; manifest-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' https: http: data: blob:; media-src 'self' blob:; connect-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'self'", h(include_str!("../web/look.js")), h(include_str!("../web/app.js")), h(include_str!("../web/share.js")))
});
macro_rules! fonts { ($($n:literal)*) => { &[$(($n, include_bytes!(concat!("../web/fonts/", $n, ".woff2")))),*] } }
static FONTS: &[(&str, &[u8])] = fonts!("archivo-400" "archivo-600" "archivo-700" "barlow-semi-condensed-400" "barlow-semi-condensed-600" "barlow-semi-condensed-700" "bricolage-400" "bricolage-600" "bricolage-700" "gabarito-500" "gabarito-700" "literata-400-italic" "literata-400-normal" "literata-700-normal" "source-sans-3-400" "source-sans-3-600" "source-sans-3-700");
pub fn font(name: &str) -> Option<Out> { let n = name.strip_suffix(".woff2")?; let f = FONTS.iter().find(|f| f.0 == n)?; Some(Out::bytes("font/woff2".into(), f.1.to_vec()).with("cache-control", "public, max-age=31536000, immutable")) }
