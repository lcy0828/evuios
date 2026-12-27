//! One encrypted file, written and read piece by piece, so its size does not matter to the memory.
//!
//! The code that opens it is made here and has about 99 bits, which nobody can try out. A password
//! somebody thought up would need a slow function in front; do not use this for one.
//!
//! `MAGIC · salt · nonce · blocks`, each block of 64 KB with its own tag and number. The last one is
//! marked, so a file that was cut off does not open.

use std::io::{self, Read, Write};

use chacha20poly1305::aead::generic_array::GenericArray;
use chacha20poly1305::aead::stream::{DecryptorBE32, EncryptorBE32};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305};
use sha2::{Digest, Sha256};

pub const MAGIC: &[u8; 16] = b"EvuiOS backup 1\n";
const BLOCK: usize = 64 * 1024;
const TAG: usize = 16;
/// Nothing that could be mistaken for something else.
const LETTERS: &[u8; 31] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
const CODE_CHARS: usize = 20;

fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::getrandom(&mut b).expect("OS random source unavailable");
    b
}

/// `ABCDE-FGHJK-MNPQR-STUVW`
pub fn new_code() -> String {
    let mut s = String::new();
    while s.len() < CODE_CHARS + 3 {
        let [b] = random::<1>();
        // Every letter equally likely: 248 = 8 × 31.
        if b < 248 {
            s.push(LETTERS[usize::from(b % 31)] as char);
            if s.len() % 6 == 5 && s.len() < CODE_CHARS + 3 {
                s.push('-');
            }
        }
    }
    s
}

fn key(code: &str, salt: &[u8]) -> XChaCha20Poly1305 {
    let typed: String = code.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_uppercase()).collect();
    let k = Sha256::new().chain_update(b"EvuiOS backup key").chain_update(salt).chain_update(typed).finalize();
    XChaCha20Poly1305::new(&k)
}

pub struct Writer<W: Write> {
    out: W,
    seal: EncryptorBE32<XChaCha20Poly1305>,
    plain: Vec<u8>,
}

impl<W: Write> Writer<W> {
    pub fn new(mut out: W, code: &str) -> io::Result<Self> {
        let (salt, nonce) = (random::<16>(), random::<19>());
        out.write_all(MAGIC)?;
        out.write_all(&salt)?;
        out.write_all(&nonce)?;
        Ok(Self { out, seal: EncryptorBE32::from_aead(key(code, &salt), GenericArray::from_slice(&nonce)), plain: Vec::with_capacity(BLOCK) })
    }

    pub fn finish(mut self) -> io::Result<W> {
        let last = self.seal.encrypt_last(self.plain.as_slice()).map_err(|_| io::Error::other("too long"))?;
        self.out.write_all(&last)?;
        Ok(self.out)
    }
}

impl<W: Write> Write for Writer<W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        // A full block goes out only when more follows: the last one has to be marked.
        if self.plain.len() == BLOCK {
            let s = self.seal.encrypt_next(self.plain.as_slice()).map_err(|_| io::Error::other("too long"))?;
            self.out.write_all(&s)?;
            self.plain.clear();
        }
        let n = b.len().min(BLOCK - self.plain.len());
        self.plain.extend_from_slice(&b[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub struct Reader<R: Read> {
    from: R,
    seal: Option<DecryptorBE32<XChaCha20Poly1305>>,
    /// The block after `plain`, still sealed.
    next: Vec<u8>,
    plain: Vec<u8>,
    at: usize,
}

fn block(from: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut b = Vec::with_capacity(BLOCK + TAG);
    from.take((BLOCK + TAG) as u64).read_to_end(&mut b)?;
    Ok(b)
}

fn wrong() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

impl<R: Read> Reader<R> {
    /// `InvalidInput`: not such a file. `InvalidData`, now or while reading: wrong code or damaged.
    pub fn new(mut from: R, code: &str) -> io::Result<Self> {
        let mut head = [0u8; 16 + 16 + 19];
        from.read_exact(&mut head).map_err(|_| io::ErrorKind::InvalidInput)?;
        if &head[..16] != MAGIC {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let seal = DecryptorBE32::from_aead(key(code, &head[16..32]), GenericArray::from_slice(&head[32..]));
        let next = block(&mut from)?;
        let mut me = Self { from, seal: Some(seal), next, plain: Vec::new(), at: 0 };
        me.advance()?;
        Ok(me)
    }

    fn advance(&mut self) -> io::Result<()> {
        let sealed = std::mem::take(&mut self.next);
        self.next = block(&mut self.from)?;
        self.plain = if self.next.is_empty() {
            self.seal.take().ok_or_else(wrong)?.decrypt_last(sealed.as_slice())
        } else {
            self.seal.as_mut().ok_or_else(wrong)?.decrypt_next(sealed.as_slice())
        }
        .map_err(|_| wrong())?;
        self.at = 0;
        Ok(())
    }
}

impl<R: Read> Read for Reader<R> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        while self.at == self.plain.len() && self.seal.is_some() {
            self.advance()?;
        }
        let n = b.len().min(self.plain.len() - self.at);
        b[..n].copy_from_slice(&self.plain[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seal(text: &[u8], code: &str) -> Vec<u8> {
        let mut w = Writer::new(Vec::new(), code).unwrap();
        w.write_all(text).unwrap();
        w.finish().unwrap()
    }

    fn open(b: &[u8], code: &str) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        Reader::new(b, code)?.read_to_end(&mut out)?;
        Ok(out)
    }

    #[test]
    fn only_the_whole_file_opens_and_only_with_its_code() {
        let code = new_code();
        assert_eq!((code.len(), code.split('-').map(str::len).collect::<Vec<_>>()), (23, vec![5; 4]), "{code}");
        assert_ne!(code, new_code());
        for size in [0, 1, BLOCK - 1, BLOCK, BLOCK + 1, 3 * BLOCK, 3 * BLOCK + 7] {
            let text: Vec<u8> = (0..size).map(|i| (i * 7 % 251) as u8).collect();
            let sealed = seal(&text, &code);
            assert!(open(&sealed, &code).unwrap() == text, "{size}");
            // Typed on a phone, in whatever way.
            assert!(open(&sealed, &format!(" {}", code.to_lowercase().replace('-', " "))).unwrap() == text);
            assert_eq!(open(&sealed, &new_code()).unwrap_err().kind(), io::ErrorKind::InvalidData);
            for cut in [sealed.len() - 1, 51 + BLOCK + TAG, 51] {
                assert!(cut >= sealed.len() || open(&sealed[..cut], &code).is_err(), "{size} cut at {cut}");
            }
            let mut bad = sealed.clone();
            *bad.last_mut().unwrap() ^= 1;
            assert!(open(&bad, &code).is_err());
        }
        // Blocks in another order are not the same file.
        let mut s = seal(&vec![1; 3 * BLOCK], &code);
        let (a, b) = (51, 51 + BLOCK + TAG);
        for i in 0..BLOCK + TAG {
            s.swap(a + i, b + i);
        }
        assert!(open(&s, &code).is_err());
        assert_eq!(open(b"PK\x03\x04", &code).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }
}
