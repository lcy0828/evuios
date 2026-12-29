//! Files that people can read: shown, changed and put back the way they were written.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt, chown};
use std::path::Path;

use encoding_rs::{GB18030, UTF_8, WINDOWS_1252};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::fail::Fail;
use crate::mounts;
use crate::part;

/// More than that is shown in part, and is not to be changed here.
pub const WHOLE: u64 = 2 * 1024 * 1024;
const PART: u64 = 512 * 1024;
const BYTES: usize = 4096;

/// Two of the same mean that nobody has touched the file in between.
fn mark(m: &fs::Metadata) -> String {
    format!("{:x}.{:x}.{}.{}", m.ino(), m.len(), m.mtime(), m.mtime_nsec())
}

fn open(p: &Path) -> Result<(File, fs::Metadata), Fail> {
    // Some of what the system makes up waits until there is something new.
    let f = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(p)?;
    let m = f.metadata()?;
    if !m.is_file() {
        return Err(Fail::bad(if m.is_dir() { "这是一个文件夹" } else { "这不是普通文件，打不开" }));
    }
    Ok((f, m))
}

pub enum As {
    Text(String, &'static str),
    Bytes,
}

/// `cut`: there is more, so the last character may be half of one.
pub fn understand(b: &[u8], cut: bool) -> As {
    match b {
        [0xEF, 0xBB, 0xBF, rest @ ..] => return As::Text(String::from_utf8_lossy(rest).into_owned(), "UTF-8 BOM"),
        [0xFF, 0xFE, rest @ ..] => return As::Text(wide(rest, u16::from_le_bytes), "UTF-16 LE"),
        [0xFE, 0xFF, rest @ ..] => return As::Text(wide(rest, u16::from_be_bytes), "UTF-16 BE"),
        _ => {}
    }
    if b.contains(&0) {
        return As::Bytes;
    }
    match std::str::from_utf8(b) {
        Ok(s) => return As::Text(s.into(), "UTF-8"),
        Err(e) if cut && e.error_len().is_none() => return As::Text(String::from_utf8_lossy(&b[..e.valid_up_to()]).into_owned(), "UTF-8"),
        Err(_) => {}
    }
    let odd = b.iter().filter(|c| matches!(c, 0..=8 | 14..=26 | 28..=31 | 127)).count();
    if odd * 50 > b.len() {
        return As::Bytes;
    }
    let mut end = b.len();
    // A character has up to four bytes there.
    while end > 0 && b.len() - end < if cut { 4 } else { 1 } {
        if let Some(s) = GB18030.decode_without_bom_handling_and_without_replacement(&b[..end]) {
            return As::Text(s.into_owned(), "GB18030");
        }
        end -= 1;
    }
    As::Text(WINDOWS_1252.decode_without_bom_handling(b).0.into_owned(), "Latin-1")
}

fn wide(b: &[u8], one: fn([u8; 2]) -> u16) -> String {
    char::decode_utf16(b.chunks_exact(2).map(|c| one([c[0], c[1]]))).map(|c| c.unwrap_or('\u{FFFD}')).collect()
}

fn encode(text: &str, encoding: &str) -> Result<Vec<u8>, Fail> {
    let wide = |mark: u16, one: fn(u16) -> [u8; 2]| std::iter::once(mark).chain(text.encode_utf16()).flat_map(one).collect();
    let (to, name) = match encoding {
        "UTF-8" => return Ok(text.into()),
        "UTF-8 BOM" => return Ok([b"\xEF\xBB\xBF", text.as_bytes()].concat()),
        "UTF-16 LE" => return Ok(wide(0xFEFF, u16::to_le_bytes)),
        "UTF-16 BE" => return Ok(wide(0xFEFF, u16::to_be_bytes)),
        "GB18030" => (GB18030, "GB18030"),
        "Latin-1" => (WINDOWS_1252, "Latin-1"),
        _ => (UTF_8, ""),
    };
    match to.encode(text) {
        (b, _, false) if !name.is_empty() => Ok(b.into_owned()),
        _ => Err(Fail::new(409, "encoding", format!("里面有{name}写不出来的字，要改存成 UTF-8"))),
    }
}

/// Sixteen in a row, as every tool for this shows them.
fn dump(b: &[u8]) -> String {
    let line = |(i, l): (usize, &[u8])| {
        let hex: String = (0..16).map(|k| format!("{}{}", l.get(k).map_or("  ".into(), |c| format!("{c:02x}")), if k == 7 { "  " } else { " " })).collect();
        let seen: String = l.iter().map(|c| if (32..127).contains(c) { char::from(*c) } else { '.' }).collect();
        format!("{:08x}  {hex} {seen}\n", i * 16)
    };
    b.chunks(16).enumerate().map(line).collect()
}

/// What a file is that only programs read.
fn what(b: &[u8]) -> &'static str {
    match b {
        [0x7F, b'E', b'L', b'F', _, _, ..] => match b.get(18) {
            Some(62) => "Linux 程序（x86-64，车机能运行）",
            Some(183) => "Linux 程序（ARM，车机不能运行）",
            _ => "Linux 程序",
        },
        [b'P', b'K', 3, 4, ..] => "ZIP 压缩包",
        [0x1F, 0x8B, ..] => "GZIP 压缩包",
        [0xFD, b'7', b'z', b'X', b'Z', ..] => "XZ 压缩包",
        [b'B', b'Z', b'h', ..] => "BZIP2 压缩包",
        [0x28, 0xB5, 0x2F, 0xFD, ..] => "ZSTD 压缩包",
        [b'7', b'z', 0xBC, 0xAF, ..] => "7Z 压缩包",
        [b'R', b'a', b'r', b'!', ..] => "RAR 压缩包",
        [b'%', b'P', b'D', b'F', ..] => "PDF 文档",
        [b'S', b'Q', b'L', b'i', b't', b'e', ..] => "SQLite 数据库",
        [b'h', b's', b'q', b's', ..] => "SquashFS 磁盘映像",
        [b'M', b'Z', ..] => "Windows 程序",
        _ => "",
    }
}

/// `end`: the last part of it, for logs.
pub fn read(p: &Path, end: bool) -> Result<Value, Fail> {
    let (mut f, m) = open(p)?;
    let size = m.len();
    let whole = size <= WHOLE;
    let from = if end && !whole { size - PART } else { 0 };
    f.seek(SeekFrom::Start(from))?;
    let mut b = Vec::new();
    // What the system makes up has no size.
    let read = f.take(if whole { WHOLE + 1 } else { PART }).read_to_end(&mut b);
    if let Err(e) = read
        && e.kind() != io::ErrorKind::WouldBlock
    {
        return Err(e.into());
    }
    if from > 0 {
        let next = b.iter().position(|c| *c == b'\n').map_or(0, |i| i + 1);
        b.drain(..next);
    }
    let whole = whole && b.len() as u64 <= WHOLE;
    b.truncate(WHOLE as usize);
    let common = json!({"size": size, "mark": mark(&m), "whole": whole, "end": from > 0});
    let more = match understand(&b, !whole) {
        As::Text(text, encoding) => {
            let crlf = text.matches("\r\n").count();
            json!({"text": text, "encoding": encoding, "crlf": crlf > 0 && crlf * 2 > text.matches('\n').count()})
        }
        As::Bytes => json!({"text": null, "what": what(&b), "bytes": dump(&b[..b.len().min(BYTES)])}),
    };
    let (Value::Object(mut all), Value::Object(more)) = (common, more) else { unreachable!() };
    all.extend(more);
    Ok(all.into())
}

#[derive(Deserialize)]
pub struct Save {
    text: String,
    encoding: String,
    crlf: bool,
    /// The mark of what has been changed. Without it whatever is there is replaced.
    mark: Option<String>,
}

/// Either all of the new content is there afterwards or all of the old. Returns the new mark.
pub fn save(p: &Path, s: &Save) -> Result<String, Fail> {
    crate::jobs::guard_target(p)?;
    // A link stays a link.
    let p = &fs::canonicalize(p)?;
    crate::jobs::guard_target(p)?;
    let (_, m) = open(p)?;
    if s.mark.as_ref().is_some_and(|k| *k != mark(&m)) {
        return Err(Fail::new(409, "changed", "你打开以后，这个文件被别的程序改过"));
    }
    let text = s.text.replace("\r\n", "\n");
    let b = encode(&if s.crlf { text.replace('\n', "\r\n") } else { text }, &s.encoding)?;
    // A new file in its place would not be the same to those who know it by another name.
    let alone = m.nlink() == 1 && !mounts::is_one(&mounts::all(), p);
    let folder = p.parent().filter(|d| alone && mounts::cannot_write(d).is_none());
    if folder.is_none_or(|d| replace(d, p, &m, &b).is_err()) {
        let f = OpenOptions::new().write(true).open(p)?;
        f.write_all_at(&b, 0)?;
        // What the system makes up cannot be cut.
        if m.len() > 0 {
            f.set_len(b.len() as u64)?;
        }
        part::saved(&f)?;
    }
    mounts::flush_soon(p);
    Ok(mark(&fs::metadata(p)?))
}

fn replace(dir: &Path, p: &Path, m: &fs::Metadata, b: &[u8]) -> io::Result<()> {
    let (mut f, new) = part::create(dir)?;
    f.write_all(b)?;
    // Drives from a computer know neither of them.
    let _ = chown(&new, Some(m.uid()), Some(m.gid()));
    let _ = fs::set_permissions(&new, fs::Permissions::from_mode(m.mode() & 0o7777));
    f.sync_all()?;
    new.becomes(p)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("evui-text-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        fs::canonicalize(d).unwrap()
    }

    fn change(p: &Path, by: impl Fn(&str) -> String) -> Result<String, Fail> {
        let v = read(p, false)?;
        save(p, &Save { text: by(v["text"].as_str().unwrap()), encoding: v["encoding"].as_str().unwrap().into(), crlf: v["crlf"] == true, mark: v["mark"].as_str().map(Into::into) })
    }

    #[test]
    fn is_written_back_the_way_it_was() {
        let d = dir("same");
        let gbk = GB18030.encode("音量=30\r\n名字=小车\r\n").0.into_owned();
        let wide: Vec<u8> = std::iter::once(0xFEFFu16).chain("音量=30\n".encode_utf16()).flat_map(u16::to_le_bytes).collect();
        for (name, before) in [("a", b"v=30\n".to_vec()), ("b", gbk), ("c", wide), ("d", "\u{FEFF}音量=30".into())] {
            let p = d.join(name);
            fs::write(&p, &before).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o750)).unwrap();
            change(&p, |t| t.replace("30", "99").replace("\r\n", "\n")).unwrap();
            change(&p, |t| t.replace("99", "30")).unwrap();
            assert_eq!((fs::read(&p).unwrap(), fs::metadata(&p).unwrap().mode() & 0o777), (before, 0o750), "{name}");
        }
        assert_eq!(fs::read_dir(&d).unwrap().count(), 4);
    }

    #[test]
    fn does_not_overwrite_what_somebody_else_wrote() {
        let d = dir("others");
        let p = d.join("a");
        fs::write(&p, "one").unwrap();
        let old = read(&p, false).unwrap()["mark"].as_str().unwrap().to_owned();
        fs::write(&p, "three").unwrap();
        let s = |mark| save(&p, &Save { text: "two".into(), encoding: "UTF-8".into(), crlf: false, mark });
        assert_eq!(s(Some(old)).unwrap_err().code, "changed");
        s(None).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"two");
    }

    #[test]
    fn a_link_and_a_second_name_stay() {
        let d = dir("links");
        fs::write(d.join("real"), "1").unwrap();
        fs::hard_link(d.join("real"), d.join("also")).unwrap();
        std::os::unix::fs::symlink("real", d.join("link")).unwrap();
        change(&d.join("link"), |_| "22".into()).unwrap();
        assert!(fs::symlink_metadata(d.join("link")).unwrap().is_symlink());
        assert_eq!([fs::read(d.join("real")).unwrap(), fs::read(d.join("also")).unwrap()], [b"22", b"22"]);
    }

    #[test]
    fn says_what_does_not_fit() {
        let d = dir("fit");
        let p = d.join("a");
        fs::write(&p, GB18030.encode("你好世界，这里是车机").0).unwrap();
        assert_eq!(read(&p, false).unwrap()["encoding"], "GB18030");
        // It can write everything, the other one cannot.
        change(&p, |t| format!("{t}😀")).unwrap();
        fs::write(&p, b"caf\xE9 \x80").unwrap();
        assert_eq!(read(&p, false).unwrap()["encoding"], "Latin-1");
        assert_eq!(change(&p, |t| format!("{t}中")).unwrap_err().code, "encoding");
    }

    #[test]
    fn programs_and_long_logs() {
        let d = dir("long");
        let p = d.join("a");
        fs::write(&p, b"\x7FELF\x02\x01\x01\0\0\0\0\0\0\0\0\0\x02\0\x3E\0rest").unwrap();
        let v = read(&p, false).unwrap();
        assert!(v["text"].is_null() && v["what"].as_str().unwrap().contains("x86-64"));
        assert!(v["bytes"].as_str().unwrap().starts_with("00000000  7f 45 4c 46 02 01 01 00  00 00 00 00 00 00 00 00  .ELF"), "{}", v["bytes"]);
        fs::write(&p, "第一行 你好\n".repeat(200_000) + "最后一行").unwrap();
        let v = read(&p, true).unwrap();
        let t = v["text"].as_str().unwrap();
        assert!(t.starts_with("第一行") && t.ends_with("最后一行") && v["whole"] == false && v["end"] == true);
        // Cut in the middle of a character.
        let v = read(&p, false).unwrap();
        assert!(v["text"].as_str().unwrap().starts_with("第一行") && !v["text"].as_str().unwrap().contains('\u{FFFD}') && v["encoding"] == "UTF-8");
    }

    #[test]
    fn refuses_to_overwrite_guarded_system_files() {
        let s = Save { text: "bad".into(), encoding: "UTF-8".into(), crlf: false, mark: None };
        for bad in ["/etc/passwd", "/usr/tesla/UI/app.conf"] {
            let err = save(Path::new(bad), &s).unwrap_err();
            assert_eq!((err.status, err.code), (403, "guarded"), "{bad}");
        }
        let d = dir("guard-link");
        let link = d.join("passwd-link");
        std::os::unix::fs::symlink("/etc/passwd", &link).unwrap();
        let err = save(&link, &s).unwrap_err();
        assert_eq!((err.status, err.code), (403, "guarded"));
        let _ = fs::remove_dir_all(&d);
    }
}
