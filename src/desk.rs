//! Running on somebody's own computer: starting quietly, starting at sign-in, stopping, and the few things only Windows does differently.
use crate::db::Res;
use std::path::{Path, PathBuf};

/// Where rustshelf keeps its files when nobody says otherwise. On Windows that is a folder other people on the computer can't read.
pub fn home() -> PathBuf { let here = PathBuf::from("rustshelf-data"); if cfg!(windows) && !here.is_dir() && let Some(d) = std::env::var_os("LOCALAPPDATA").filter(|d| !d.is_empty()) { return Path::new(&d).join("rustshelf") } here }
/// This machine's address at home. Nothing is sent to find it.
pub fn lan() -> Option<std::net::IpAddr> { let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?; s.connect("192.0.2.1:9").ok()?; let a = s.local_addr().ok()?.ip(); (!a.is_loopback() && !a.is_unspecified()).then_some(a) }

/// Makes sure a finished file is really on the disk. Windows only allows that through a file opened for writing.
pub fn flush(p: &Path) -> std::io::Result<()> { std::fs::File::options().read(true).write(cfg!(windows)).open(p)?.sync_all() }

/// Asks a running rustshelf to finish, by leaving a note in its folder.
pub fn stop(data: &Path) -> Res<()> {
    let f = note(data); if !data.is_dir() { return Err(format!("There is no rustshelf folder at {}.", data.display()).into()) } std::fs::write(&f, b"")?;
    for _ in 0..150 { std::thread::sleep(std::time::Duration::from_millis(200)); if !f.exists() { println!("rustshelf has stopped."); return Ok(()) } } let _ = std::fs::remove_file(&f); Err("rustshelf doesn't seem to be running.".into())
}
pub fn note(data: &Path) -> PathBuf { data.join("stop") }

#[cfg(windows)] pub use win::*;
#[cfg(windows)] mod win {
    use super::*;
    use std::{ffi::c_void, os::windows::{fs::OpenOptionsExt, io::AsRawHandle, process::CommandExt}, process::{Command, Stdio}, time::Duration};
    #[repr(C)] #[derive(Default)] struct Info { attributes: u32, times: [u32; 6], volume: u32, size: [u32; 2], links: u32, high: u32, low: u32 }
    #[link(name = "kernel32")] unsafe extern "system" { fn GetFileInformationByHandle(h: *mut c_void, i: *mut Info) -> i32; fn GetConsoleProcessList(l: *mut u32, n: u32) -> u32; }
    const NO_WINDOW: u32 = 0x0800_0000;
    /// The number Windows gives a file. It stays the same when the file is moved or renamed.
    pub fn number(p: &Path) -> Option<u64> { const FOLDERS_TOO: u32 = 0x0200_0000; let f = std::fs::OpenOptions::new().access_mode(0).custom_flags(FOLDERS_TOO).open(p).ok()?; let mut i = Info::default(); if unsafe { GetFileInformationByHandle(f.as_raw_handle() as _, &mut i) } == 0 { return None } Some((i.high as u64) << 32 | i.low as u64).filter(|n| *n != 0) }
    /// Whether the window belongs to this program alone, so it was started with a double click.
    pub fn clicked() -> bool { if !std::io::IsTerminal::is_terminal(&std::io::stdout()) { return false } let mut l = [0u32; 2]; unsafe { GetConsoleProcessList(l.as_mut_ptr(), 2) == 1 } }
    pub fn browse(url: &str) { let _ = Command::new("rundll32").args(["url.dll,FileProtocolHandler", url]).spawn(); }
    /// Starts another copy without a window. What it says goes to rustshelf.log.
    pub fn background(data: &Path, port: u16, args: &[String]) -> Res<()> {
        std::fs::create_dir_all(data)?; let log = data.join("rustshelf.log"); if std::fs::metadata(&log).is_ok_and(|m| m.len() > 5 << 20) { let _ = std::fs::rename(&log, data.join("rustshelf.old.log")); } let f = std::fs::File::options().create(true).append(true).open(&log)?; let e = f.try_clone()?;
        let mut c = Command::new(std::env::current_exe()?).args(args).env_remove("RUSTSHELF_BACKGROUND").creation_flags(NO_WINDOW).stdin(Stdio::null()).stdout(f).stderr(e).spawn()?;
        for _ in 0..50 { std::thread::sleep(Duration::from_millis(200)); if c.try_wait()?.is_some() { return Err(format!("rustshelf couldn't start. The reason is at the end of {}", log.display()).into()) } if std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(200)).is_ok() { break } }
        std::thread::sleep(Duration::from_millis(300)); if c.try_wait()?.is_some() { return Err(format!("rustshelf couldn't start. The reason is at the end of {}", log.display()).into()) } println!("rustshelf is running in the background at http://localhost:{port}\nTo stop it: rustshelf stop"); Ok(())
    }
    /// Starts rustshelf whenever this person signs in to Windows, or stops doing so.
    pub fn autostart(on: bool, args: &[String]) -> Res<()> {
        const RUN: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run"; let mut c = Command::new("reg"); if on { let exe = std::env::current_exe()?; let line = std::iter::once(exe.to_string_lossy().into_owned()).chain(args.iter().cloned()).map(|a| if a.starts_with("--") { a } else { format!("\"{}\"", a.trim_end_matches('\\')) }).collect::<Vec<_>>().join(" "); c.args(["add", RUN, "/v", "rustshelf", "/t", "REG_SZ", "/d", &line, "/f"]); } else { c.args(["delete", RUN, "/v", "rustshelf", "/f"]); }
        let o = c.output()?; if on && !o.status.success() { return Err(format!("Windows didn't accept that: {}", String::from_utf8_lossy(&o.stderr).trim()).into()) } println!("{}", if on { "rustshelf now starts when you sign in to Windows. Keep the program where it is, or run this again after moving it." } else { "rustshelf no longer starts by itself." }); Ok(())
    }
}
#[cfg(not(windows))] pub fn clicked() -> bool { false }
#[cfg(not(windows))] pub fn browse(_: &str) {}
#[cfg(not(windows))] const ELSE: &str = "That's only for Windows. On Linux, use Docker or a systemd service.";
#[cfg(not(windows))] pub fn background(_: &Path, _: u16, _: &[String]) -> Res<()> { Err(ELSE.into()) }
#[cfg(not(windows))] pub fn autostart(_: bool, _: &[String]) -> Res<()> { Err(ELSE.into()) }
