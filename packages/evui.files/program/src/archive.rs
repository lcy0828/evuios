//! Packs files into a ZIP, which every phone and computer can open, and unpacks what comes from there.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use encoding_rs::GB18030;
use flate2::read::MultiGzDecoder;
use serde_json::{Value, json};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::fail::{Fail, is_the_end, say};
use crate::jobs::{End, Step, Work};
use crate::names::{self, to_text};
use crate::{files, part};

const PIECE: usize = 256 * 1024;
const SHOWN: usize = 500;
/// What is in a TAR is only known when all before it has been read. The page shows what there is until then.
const PEEK: Duration = Duration::from_secs(3);
const BROKEN: &str = "压缩包坏了，或者没有下载完整";
/// Already as small as they get.
const SMALL: [&str; 20] = ["7z", "aac", "avif", "evpkg", "flac", "gif", "gz", "heic", "jpeg", "jpg", "m4a", "mkv", "mov", "mp3", "mp4", "ogg", "png", "webm", "webp", "zip"];

impl From<zip::result::ZipError> for End {
    fn from(e: zip::result::ZipError) -> Self {
        Self::Failed(told(&e))
    }
}

fn told(e: &zip::result::ZipError) -> String {
    match e {
        zip::result::ZipError::Io(e) if e.raw_os_error().is_some() => say(e),
        zip::result::ZipError::UnsupportedArchive(w) if w.contains("assword") => "这个压缩包有密码，打不开".into(),
        zip::result::ZipError::UnsupportedArchive(_) => "这个压缩包用的压缩方式还不支持，请在电脑上解开".into(),
        _ => BROKEN.into(),
    }
}

// ---------------------------------------------------------------- packing

pub fn pack(w: &mut Work, paths: &[PathBuf], dir: &Path, name: &OsStr) -> Step<PathBuf> {
    let (f, new) = part::create(dir)?;
    let mut z = ZipWriter::new(BufWriter::with_capacity(PIECE, f));
    for p in paths {
        let name = to_text(p.file_name().unwrap_or_default());
        add(w, &mut z, p, &name, dir)?;
    }
    let f = z.finish()?.into_inner().map_err(|e| End::from(e.into_error()))?;
    let _ = f.set_permissions(fs::Permissions::from_mode(0o644));
    f.sync_all()?;
    let made = names::free(dir, name, false);
    new.becomes(&made)?;
    Ok(made)
}

fn time(m: &fs::Metadata) -> zip::DateTime {
    // The car's clock runs on UTC, and a ZIP does not say which one it means.
    let (days, rest) = (m.mtime().div_euclid(86400), m.mtime().rem_euclid(86400));
    // Howard Hinnant's way from days to a date.
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let (year, day) = (u16::try_from(year).unwrap_or(1980), (doy - (153 * mp + 2) / 5 + 1) as u8);
    zip::DateTime::from_date_and_time(year, month as u8, day, (rest / 3600) as u8, (rest / 60 % 60) as u8, (rest % 60) as u8).unwrap_or_default()
}

fn add<W: Write + Seek>(w: &mut Work, z: &mut ZipWriter<W>, p: &Path, name: &str, dir: &Path) -> Step {
    w.go_on()?;
    w.looks_at(p);
    // Links are followed at the top, where the owner has chosen them, but not further in.
    let p = &if name.contains('/') { p.to_owned() } else { names::follow(p.to_owned()) };
    let m = match if name.contains('/') { fs::symlink_metadata(p) } else { fs::metadata(p) } {
        Ok(m) => m,
        Err(e) => return w.trouble(p, &e),
    };
    let how = SimpleFileOptions::default().last_modified_time(time(&m)).unix_permissions(m.mode() & 0o777).large_file(m.len() >= u64::from(u32::MAX));
    if m.is_dir() {
        z.add_directory(name, how)?;
        w.item();
        match fs::read_dir(p) {
            Ok(all) => {
                // A link may lead to where the archive itself is being written.
                let mut all: Vec<_> = all.flatten().map(|e| e.file_name()).filter(|n| !n.as_bytes().starts_with(part::PREFIX.as_bytes())).collect();
                all.sort();
                for n in all {
                    add(w, z, &p.join(&n), &format!("{name}/{}", to_text(&n)), dir)?;
                }
            }
            Err(e) => w.trouble(p, &e)?,
        }
        return Ok(());
    }
    if m.is_symlink() {
        z.add_symlink(name, to_text(fs::read_link(p)?), how)?;
        w.item();
        return Ok(());
    }
    if !m.is_file() {
        w.note(p, "不是普通文件，没有放进去");
        return Ok(());
    }
    let mut f = match File::open(p) {
        Ok(f) => f,
        Err(e) => return w.trouble(p, &e),
    };
    let small = p.extension().is_some_and(|x| SMALL.contains(&&*x.to_string_lossy().to_ascii_lowercase()));
    z.start_file(name, how.compression_method(if small { CompressionMethod::Stored } else { CompressionMethod::Deflated }))?;
    pour(w, &mut f, z, dir, true)?;
    w.item();
    Ok(())
}

fn pour(w: &mut Work, from: &mut impl Read, to: &mut impl Write, dir: &Path, count: bool) -> Step {
    let mut buf = vec![0; PIECE];
    loop {
        w.go_on()?;
        // What does not come from the system has been said by whoever takes the archive apart.
        let n = match crate::read(from, &mut buf).map_err(|e| if e.raw_os_error().is_some() { End::from(e) } else { End::Failed(BROKEN.into()) })? {
            0 => return Ok(()),
            n => n,
        };
        w.room(dir, n as u64)?;
        to.write_all(&buf[..n])?;
        w.pace(dir, n as u64);
        if count {
            w.bytes(n as u64);
        }
    }
}

// ---------------------------------------------------------------- unpacking

enum Is {
    Zip,
    Tar,
    TarGz,
    Gz,
}

fn understand(p: &Path) -> Result<Is, Fail> {
    let start = |r: &mut dyn Read| {
        let mut b = Vec::new();
        r.take(512).read_to_end(&mut b).map(|_| b)
    };
    let is_tar = |b: &[u8]| b.get(257..262) == Some(b"ustar");
    let b = start(&mut File::open(p)?)?;
    match &b[..] {
        [b'P', b'K', 3 | 5, 4 | 6, ..] => Ok(Is::Zip),
        [0x1F, 0x8B, ..] => Ok(if start(&mut MultiGzDecoder::new(File::open(p)?)).is_ok_and(|b| is_tar(&b)) { Is::TarGz } else { Is::Gz }),
        b if is_tar(b) => Ok(Is::Tar),
        _ => Err(Fail::bad("这种压缩包打不开。能打开的有 zip、tar、tar.gz 和 gz")),
    }
}

/// Counts what is read, because nobody knows beforehand how much comes out.
struct Counted<R>(R, Arc<AtomicU64>);

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = crate::read(&mut self.0, buf)?;
        self.1.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

/// Gives up after that.
struct InTime<R>(R, Instant);

impl<R: Read> Read for InTime<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if Instant::now() > self.1 { Err(io::ErrorKind::TimedOut.into()) } else { crate::read(&mut self.0, buf) }
    }
}

/// `日志.tar.gz` goes to a folder `日志`.
fn folder_name(p: &Path) -> OsString {
    let b = p.file_name().unwrap_or_default().as_bytes();
    let lower = b.to_ascii_lowercase();
    let end = [&b".tar.gz"[..], b".tgz", b".tar", b".gz", b".zip", b".evpkg"].iter().find(|e| lower.ends_with(e) && b.len() > e.len()).map_or(0, |e| e.len());
    OsStr::from_bytes(&b[..b.len() - end]).to_owned()
}

/// Windows writes names in the encoding of its country, and nothing in the file says so.
fn zip_name(raw: &[u8]) -> OsString {
    if std::str::from_utf8(raw).is_ok() {
        return OsString::from_vec(raw.to_vec());
    }
    GB18030.decode_without_bom_handling_and_without_replacement(raw).map_or_else(|| OsString::from_vec(raw.to_vec()), |s| s.into_owned().into())
}

/// Where something from the archive goes. `None`: it wants to be somewhere else.
fn within(dir: &Path, name: &OsStr) -> Option<PathBuf> {
    let mut all = dir.to_owned();
    for part in name.as_bytes().split(|b| matches!(b, b'/' | b'\\')) {
        match part {
            b"" | b"." => {}
            b".." => return None,
            p => all.push(OsStr::from_bytes(p)),
        }
    }
    (all != dir).then_some(all)
}

pub fn unpack(w: &mut Work, p: &Path, to: &Path) -> Step<PathBuf> {
    let is = understand(p).map_err(|f| End::Failed(f.message))?;
    let made = names::free(to, &folder_name(p), !matches!(is, Is::Gz));
    let size = fs::metadata(p)?.len();
    if let Is::Gz = is {
        let (mut f, new) = part::create(to)?;
        w.expects(size, 1);
        let read = Arc::new(AtomicU64::new(0));
        let mut from = MultiGzDecoder::new(Counted(File::open(p)?, read.clone()));
        pour(w, &mut from, &mut f, to, false)?;
        w.bytes(read.load(Ordering::Relaxed));
        let _ = f.set_permissions(fs::Permissions::from_mode(0o644));
        new.becomes(&made)?;
        w.item();
        return Ok(made);
    }
    fs::create_dir(&made)?;
    let r = match is {
        Is::Zip => unzip(w, p, &made),
        Is::Tar => untar(w, File::open(p)?, size, &made),
        _ => {
            let read = Arc::new(AtomicU64::new(0));
            untar_counted(w, MultiGzDecoder::new(Counted(BufReader::with_capacity(PIECE, File::open(p)?), read.clone())), size, &read, &made)
        }
    };
    match r {
        Ok(()) => Ok(only_one(to, &made, &folder_name(p)).unwrap_or(made)),
        // Half of it helps nobody.
        Err(e) => {
            let _ = fs::remove_dir_all(&made);
            Err(e)
        }
    }
}

/// Most who pack a folder give the archive its name. Then the folder is enough, and nobody wants a second
/// one around it.
fn only_one(to: &Path, made: &Path, name: &OsStr) -> Option<PathBuf> {
    let mut all = fs::read_dir(made).ok()?;
    let (one, None) = (all.next()?.ok()?, all.next()) else { return None };
    if one.file_name() != name || !one.file_type().ok()?.is_dir() {
        return None;
    }
    let aside = to.join(format!("{}{}", part::PREFIX, crate::random()));
    fs::rename(made, &aside).ok()?;
    let there = names::free(to, name, true);
    if fs::rename(aside.join(name), &there).is_err() {
        // Back to where it was. Then there are two of them.
        let _ = fs::rename(&aside, made);
        return None;
    }
    let _ = fs::remove_dir(&aside);
    Some(there)
}

fn unzip(w: &mut Work, p: &Path, dir: &Path) -> Step {
    let mut z = ZipArchive::new(BufReader::with_capacity(PIECE, File::open(p)?))?;
    let mut all = 0u64;
    for i in 0..z.len() {
        all = all.saturating_add(z.by_index_raw(i)?.size());
    }
    w.expects(all, z.len() as u64);
    for i in 0..z.len() {
        w.go_on()?;
        let mut f = z.by_index(i)?;
        let name = zip_name(f.name_raw());
        let Some(at) = within(dir, &name) else {
            w.note(Path::new(&name), "要放到文件夹外面，没有解开");
            continue;
        };
        w.looks_at(&at);
        let is_dir = f.is_dir() || name.as_bytes().ends_with(b"\\");
        let parent = if is_dir { &at } else { at.parent().unwrap_or(dir) };
        fs::create_dir_all(parent)?;
        let mode = f.unix_mode().unwrap_or(0) & 0o777;
        if is_dir {
        } else if f.is_symlink() {
            // It could lead whatever comes later out of here.
            w.note(&at, "是一个链接，没有解开");
        } else {
            let (mut new, own) = part::create(parent)?;
            pour(w, &mut f, &mut new, dir, true)?;
            let _ = new.set_permissions(fs::Permissions::from_mode(if mode & 0o111 != 0 { 0o755 } else { 0o644 }));
            own.becomes(&at)?;
        }
        w.item();
    }
    Ok(())
}

fn untar(w: &mut Work, f: File, size: u64, dir: &Path) -> Step {
    let read = Arc::new(AtomicU64::new(0));
    untar_counted(w, Counted(BufReader::with_capacity(PIECE, f), read.clone()), size, &read, dir)
}

fn untar_counted(w: &mut Work, from: impl Read, size: u64, read: &AtomicU64, dir: &Path) -> Step {
    let mut t = tar::Archive::new(from);
    w.expects(size, 0);
    let (mut before, mut bytes) = (0, 0);
    let bad = |e: io::Error| if e.raw_os_error().is_some() { End::from(e) } else { End::Failed(BROKEN.into()) };
    for e in t.entries().map_err(bad)? {
        w.go_on()?;
        let mut e = e.map_err(bad)?;
        let name = PathBuf::from(OsString::from_vec(e.path_bytes().into_owned()));
        w.looks_at(&name);
        let n = e.size();
        // Checked before, because what follows writes all of it at once.
        if n > bytes && crate::mounts::space(dir).is_some_and(|s| s.free < n + 16 * 1024 * 1024) {
            return Err(End::Failed("空间不够了".into()));
        }
        bytes = 0;
        // Checks by itself that nothing leaves the folder, links included.
        match e.unpack_in(dir) {
            Ok(true) => w.item(),
            Ok(false) => w.note(&name, "要放到文件夹外面，没有解开"),
            Err(e) if is_the_end(&e) => return Err(e.into()),
            Err(e) if matches!(e.kind(), io::ErrorKind::UnexpectedEof | io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput) => return Err(End::Failed(BROKEN.into())),
            // All that it says by itself is that something wants to be outside.
            Err(e) if e.kind() == io::ErrorKind::Other => w.note(&name, "要放到文件夹外面，没有解开"),
            Err(e) => w.note(&name, &say(&e)),
        }
        w.pace(dir, n);
        let now = read.load(Ordering::Relaxed);
        w.bytes(now - before);
        before = now;
    }
    Ok(())
}

/// What is in it, without unpacking.
pub fn peek(p: &Path) -> Result<Value, Fail> {
    let one = |name: OsString, size: u64, dir: bool| json!({"name": to_text(name).trim_end_matches('/'), "size": size, "kind": if dir { "dir" } else { "file" }});
    let mut all = Vec::new();
    let mut more = false;
    match understand(p)? {
        Is::Zip => {
            let bad = |e: zip::result::ZipError| Fail::bad(told(&e));
            let mut z = ZipArchive::new(BufReader::new(File::open(p)?)).map_err(bad)?;
            more = z.len() > SHOWN;
            for i in 0..z.len().min(SHOWN) {
                let f = z.by_index_raw(i).map_err(bad)?;
                all.push(one(zip_name(f.name_raw()), f.size(), f.is_dir()));
            }
        }
        Is::Gz => all.push(one(folder_name(p), 0, false)),
        is => {
            let f = InTime(BufReader::new(File::open(p)?), Instant::now() + PEEK);
            let f: Box<dyn Read> = if matches!(is, Is::Tar) { Box::new(f) } else { Box::new(MultiGzDecoder::new(f)) };
            let mut t = tar::Archive::new(f);
            for e in t.entries()? {
                more = all.len() == SHOWN || e.as_ref().is_err_and(|e| e.kind() == io::ErrorKind::TimedOut);
                if more {
                    break;
                }
                let e = e.map_err(|_| Fail::bad(BROKEN))?;
                all.push(one(OsString::from_vec(e.path_bytes().into_owned()), e.size(), e.header().entry_type().is_dir()));
            }
        }
    }
    Ok(json!({"entries": all, "more": more, "folder": to_text(folder_name(p)), "at": files::entry(p)?.at}))
}
