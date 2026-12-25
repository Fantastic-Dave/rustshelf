//! Backups that only open with a password: XChaCha20-Poly1305 in pieces, with the key made by Argon2.
use crate::db::Res;
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, aead::{Payload, stream::{DecryptorBE32, EncryptorBE32}}};
use serde_json::{Value, json};
use std::{fs::File, io::{BufReader, BufWriter, Read, Write}, path::Path};

const MAGIC: &[u8; 8] = b"RSHELF1\n";
const PIECE: usize = 64 << 10;
fn random(n: usize) -> Vec<u8> { (0..n.div_ceil(16)).flat_map(|_| *uuid::Uuid::new_v4().as_bytes()).take(n).collect() }
pub fn new_salt() -> String { B64.encode(random(16)) }
pub fn key(password: &str, salt: &str) -> Res<String> {
    let mut k = [0u8; 32]; let p = argon2::Params::new(64 << 10, 3, 1, Some(32)).map_err(|e| e.to_string())?;
    argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, p).hash_password_into(password.as_bytes(), &B64.decode(salt)?, &mut k).map_err(|e| e.to_string())?; Ok(B64.encode(k))
}
fn cipher(key: &str) -> Res<XChaCha20Poly1305> { Ok(XChaCha20Poly1305::new_from_slice(&B64.decode(key)?).map_err(|_| "The backup key is damaged")?) }
/// A new file only this user can read.
fn mine(p: &Path) -> std::io::Result<File> { let _ = std::fs::remove_file(p); let mut o = File::options(); o.write(true).create_new(true); #[cfg(unix)] { use std::os::unix::fs::OpenOptionsExt; o.mode(0o600); } o.open(p) }
/// Fills the buffer unless the file ends first.
fn fill(r: &mut impl Read, b: &mut [u8]) -> std::io::Result<usize> { let mut n = 0; while n < b.len() { match r.read(&mut b[n..])? { 0 => break, k => n += k } } Ok(n) }
/// The readable part at the front: name, date and what the key was made with.
pub fn label(p: &Path) -> Option<Value> { head(&mut File::open(p).ok()?).ok().map(|x| x.0) }
fn head(f: &mut impl Read) -> Res<(Value, Vec<u8>)> { let mut m = [0; 8]; f.read_exact(&mut m)?; if &m != MAGIC { return Err("This isn't a protected backup".into()) } let mut n = [0; 4]; f.read_exact(&mut n)?; let n = u32::from_be_bytes(n) as usize; if n > 4096 { return Err("This backup is damaged".into()) } let mut h = vec![0; n]; f.read_exact(&mut h)?; Ok((serde_json::from_slice(&h)?, h)) }
pub fn seal(from: &Path, to: &Path, key: &str, salt: &str, name: &str, at: i64) -> Res<()> {
    let nonce = random(19); let h = json!({"name": name, "at": at, "salt": salt, "nonce": B64.encode(&nonce), "version": crate::ABS_VERSION}).to_string().into_bytes(); let mut r = BufReader::new(File::open(from)?); let mut w = BufWriter::new(mine(to)?);
    w.write_all(MAGIC)?; w.write_all(&(h.len() as u32).to_be_bytes())?; w.write_all(&h)?; let mut e = EncryptorBE32::from_aead(cipher(key)?, nonce.as_slice().into()); let (mut a, mut b) = (vec![0; PIECE], vec![0; PIECE]); let mut n = fill(&mut r, &mut a)?;
    // One piece is read ahead, because the last one is marked. A backup that was cut short is noticed that way.
    loop { let m = if n == PIECE { fill(&mut r, &mut b)? } else { 0 }; let p = Payload { msg: &a[..n], aad: &h }; if m == 0 { w.write_all(&e.encrypt_last(p).map_err(|_| "The backup couldn't be protected")?)?; break } w.write_all(&e.encrypt_next(p).map_err(|_| "The backup couldn't be protected")?)?; std::mem::swap(&mut a, &mut b); n = m }
    w.into_inner().map_err(|e| e.into_error())?.sync_all()?; Ok(())
}
pub fn unseal(from: &Path, to: &Path, key: &str) -> Res<()> {
    let mut r = BufReader::new(File::open(from)?); let (l, h) = head(&mut r)?; let nonce = B64.decode(l["nonce"].as_str().unwrap_or(""))?; if nonce.len() != 19 { return Err("This backup is damaged".into()) } let mut d = DecryptorBE32::from_aead(cipher(key)?, nonce.as_slice().into()); let mut w = BufWriter::new(mine(to)?);
    let (mut a, mut b) = (vec![0; PIECE + 16], vec![0; PIECE + 16]); let mut n = fill(&mut r, &mut a)?; let mut first = true;
    loop { let m = if n == PIECE + 16 { fill(&mut r, &mut b)? } else { 0 }; let p = Payload { msg: &a[..n], aad: &h }; let bad = || if first { "That isn't the password for this backup" } else { "This backup is damaged or was cut short" }; if m == 0 { w.write_all(&d.decrypt_last(p).map_err(|_| bad())?)?; break } w.write_all(&d.decrypt_next(p).map_err(|_| bad())?)?; first = false; std::mem::swap(&mut a, &mut b); n = m }
    w.flush()?; Ok(())
}
#[cfg(test)] mod tests { use super::*; #[test] fn round() {
    let d = std::env::temp_dir().join(format!("rs-lock-{}", uuid::Uuid::new_v4())); std::fs::create_dir(&d).unwrap(); let (a, b, c) = (d.join("a"), d.join("b"), d.join("c")); let s = new_salt(); let k = key("correct horse", &s).unwrap(); assert_eq!(k, key("correct horse", &s).unwrap());
    for n in [0, 1, PIECE - 1, PIECE, PIECE + 1, PIECE * 3] { let x: Vec<u8> = (0..n).map(|i| (i * 7) as u8).collect(); std::fs::write(&a, &x).unwrap(); seal(&a, &b, &k, &s, "n", 5).unwrap(); assert_eq!(label(&b).unwrap()["at"], 5); unseal(&b, &c, &k).unwrap(); assert_eq!(std::fs::read(&c).unwrap(), x, "{n}"); assert!(unseal(&b, &c, &key("wrong", &s).unwrap()).is_err());
        let mut y = std::fs::read(&b).unwrap(); let l = y.len(); y[l - 1] ^= 1; std::fs::write(&b, &y).unwrap(); assert!(unseal(&b, &c, &k).is_err()); y[l - 1] ^= 1; if n > PIECE { y.truncate(l - 20 - (n - 1) % PIECE); std::fs::write(&b, &y).unwrap(); assert!(unseal(&b, &c, &k).is_err()) } y[30] ^= 1; std::fs::write(&b, &y).unwrap(); assert!(unseal(&b, &c, &k).is_err()) }
    std::fs::remove_dir_all(d).unwrap() } }
