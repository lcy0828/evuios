//! What went wrong, in the words the owner reads.

use std::io;

#[derive(Debug)]
pub struct Fail {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}

impl Fail {
    pub fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self { status, code, message: message.into() }
    }

    pub fn bad(message: impl Into<String>) -> Self {
        Self::new(400, "bad_request", message)
    }
}

/// The number of the system. Whoever packs its error into one of their own leaves only the kind of it.
fn number(e: &io::Error) -> Option<i32> {
    e.raw_os_error().or(match e.kind() {
        io::ErrorKind::StorageFull => Some(libc::ENOSPC),
        io::ErrorKind::QuotaExceeded => Some(libc::EDQUOT),
        io::ErrorKind::ReadOnlyFilesystem => Some(libc::EROFS),
        io::ErrorKind::PermissionDenied => Some(libc::EACCES),
        io::ErrorKind::AlreadyExists => Some(libc::EEXIST),
        io::ErrorKind::NotFound => Some(libc::ENOENT),
        io::ErrorKind::FileTooLarge => Some(libc::EFBIG),
        io::ErrorKind::InvalidFilename => Some(libc::ENAMETOOLONG),
        io::ErrorKind::IsADirectory => Some(libc::EISDIR),
        io::ErrorKind::NotADirectory => Some(libc::ENOTDIR),
        _ => None,
    })
}

impl From<io::Error> for Fail {
    fn from(e: io::Error) -> Self {
        let (status, code) = match number(&e) {
            Some(libc::ENOENT) => (404, "not_found"),
            Some(libc::EEXIST | libc::ENOTEMPTY) => (409, "exists"),
            Some(libc::EROFS) => (403, "read_only"),
            Some(libc::EACCES | libc::EPERM) => (403, "denied"),
            Some(libc::ENOSPC | libc::EDQUOT) => (507, "no_space"),
            _ => (500, "failed"),
        };
        Self::new(status, code, say(&e))
    }
}

/// After these nothing else in the same place will work either.
pub fn is_the_end(e: &io::Error) -> bool {
    matches!(number(e), Some(libc::ENOSPC | libc::EDQUOT | libc::EROFS | libc::EIO | libc::ENODEV | libc::ENXIO | libc::ESTALE))
}

pub fn say(e: &io::Error) -> String {
    let text = match number(e) {
        Some(libc::ENOENT) => "已经不在了",
        Some(libc::EEXIST) => "已经有同名的",
        Some(libc::ENOTEMPTY) => "文件夹不是空的",
        Some(libc::EROFS) => "这里是只读的，改不了",
        Some(libc::EACCES | libc::EPERM) => "系统不允许",
        Some(libc::ENOSPC | libc::EDQUOT) => "空间不够了",
        Some(libc::EBUSY | libc::ETXTBSY) => "正在被别的程序使用",
        Some(libc::ENAMETOOLONG) => "名字太长",
        Some(libc::EFBIG) => "这个磁盘的格式放不下这么大的文件。FAT32 的 U 盘，一个文件最大 4 GB",
        Some(libc::EIO) => "读写出错，磁盘可能坏了，或者被拔掉了",
        Some(libc::ENODEV | libc::ENXIO | libc::ESTALE) => "磁盘不在了，可能被拔掉了",
        Some(libc::EXDEV) => "要放到的地方在另一个磁盘上",
        Some(libc::ELOOP) => "链接绕成了圈，打不开",
        Some(libc::ENOTDIR) => "不是文件夹",
        Some(libc::EISDIR) => "这是一个文件夹",
        Some(libc::EINVAL) => "系统不接受。U 盘上的名字不能有 \\ / : * ? \" < > |",
        Some(libc::EMFILE | libc::ENFILE) => "车机同时打开的文件太多了，请稍后再试",
        _ => return e.to_string(),
    };
    text.into()
}
