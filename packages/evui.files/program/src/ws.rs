//! The server's side of a WebSocket. Reading and writing are apart, because a shell and whoever looks at
//! it both speak when they like. Nobody who says something waits for a page that is slow.

use std::io::{self, BufReader, Cursor, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use base64::Engine;
use serde::Serialize;

use crate::fail::Fail;
use crate::http::Request;

const LONGEST: u64 = 8 * 1024 * 1024;
/// A page that takes nothing for so long has gone without saying so.
const PATIENCE: Duration = Duration::from_secs(30);
/// Keeps what is in between from thinking that nobody needs the connection.
const PING: Duration = Duration::from_secs(25);

pub enum Message {
    Text(String),
    Binary(Vec<u8>),
}

pub struct In {
    from: BufReader<io::Chain<Cursor<Vec<u8>>, TcpStream>>,
    /// Where a ping is answered.
    to: Arc<Out>,
}

/// When the last of these is gone, what has been said is still delivered and then it is over.
pub struct Out(Sender<(u8, Arc<[u8]>)>);

pub fn accept(req: &mut Request) -> Result<(In, Arc<Out>), Fail> {
    let key = req.header("sec-websocket-key").ok_or_else(|| Fail::bad("这里要用 WebSocket"))?;
    let hash = sha1_smol::Sha1::from(format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11")).digest().bytes();
    let hash = base64::engine::general_purpose::STANDARD.encode(hash);
    let s = &mut req.stream;
    s.write_all(format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {hash}\r\n\r\n").as_bytes())?;
    s.set_read_timeout(None)?;
    s.set_write_timeout(Some(PATIENCE))?;
    let (queue, said) = channel();
    let writes = s.try_clone()?;
    std::thread::spawn(move || deliver(writes, &said));
    let to = Arc::new(Out(queue));
    let from = Cursor::new(std::mem::take(&mut req.early)).chain(s.try_clone()?);
    Ok((In { from: BufReader::new(from), to: to.clone() }, to))
}

impl In {
    /// `None` when it is over, however that came about.
    pub fn next(&mut self) -> Option<Message> {
        let mut all = Vec::new();
        let mut kind = 0;
        loop {
            let mut head = [0; 2];
            self.from.read_exact(&mut head).ok()?;
            let (last, op) = (head[0] & 0x80 != 0, head[0] & 0x0F);
            let len = match head[1] & 0x7F {
                126 => {
                    let mut b = [0; 2];
                    self.from.read_exact(&mut b).ok()?;
                    u64::from(u16::from_be_bytes(b))
                }
                127 => {
                    let mut b = [0; 8];
                    self.from.read_exact(&mut b).ok()?;
                    u64::from_be_bytes(b)
                }
                n => u64::from(n),
            };
            // A page always masks what it says.
            if head[1] & 0x80 == 0 || all.len() as u64 + len > LONGEST {
                self.to.close();
                return None;
            }
            let mut mask = [0; 4];
            self.from.read_exact(&mut mask).ok()?;
            let mut part = vec![0; len as usize];
            self.from.read_exact(&mut part).ok()?;
            for (i, b) in part.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
            match op {
                8 => {
                    self.to.close();
                    return None;
                }
                9 => self.to.say(10, part.into()),
                10 => {}
                _ => {
                    if op != 0 {
                        kind = op;
                    }
                    all.extend(part);
                    if last {
                        return Some(if kind == 1 { Message::Text(String::from_utf8_lossy(&all).into_owned()) } else { Message::Binary(all) });
                    }
                }
            }
        }
    }
}

impl Out {
    fn say(&self, op: u8, what: Arc<[u8]>) {
        let _ = self.0.send((op, what));
    }

    pub fn json(&self, v: &impl Serialize) {
        if let Ok(b) = serde_json::to_vec(v) {
            self.say(1, b.into());
        }
    }

    pub fn text(&self, s: &Arc<[u8]>) {
        self.say(1, s.clone());
    }

    pub fn binary(&self, b: Arc<[u8]>) {
        self.say(2, b);
    }

    pub fn close(&self) {
        self.say(8, 1000u16.to_be_bytes().into());
    }
}

fn deliver(mut s: TcpStream, from: &Receiver<(u8, Arc<[u8]>)>) {
    loop {
        let (op, what) = match from.recv_timeout(PING) {
            Ok(said) => said,
            Err(RecvTimeoutError::Timeout) => (9, [].into()),
            Err(RecvTimeoutError::Disconnected) => break,
        };
        if s.write_all(&frame(op, &what)).is_err() || op == 8 {
            break;
        }
    }
    // Also wakes up whoever is reading.
    let _ = s.shutdown(Shutdown::Both);
}

fn frame(op: u8, what: &[u8]) -> Vec<u8> {
    let mut all = Vec::with_capacity(what.len() + 10);
    all.push(0x80 | op);
    match what.len() {
        n @ 0..=125 => all.push(n as u8),
        n @ 126..=0xFFFF => {
            all.push(126);
            all.extend((n as u16).to_be_bytes());
        }
        n => {
            all.push(127);
            all.extend((n as u64).to_be_bytes());
        }
    }
    all.extend_from_slice(what);
    all
}
