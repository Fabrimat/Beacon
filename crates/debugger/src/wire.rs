//! The game's framing: 8 lowercase hex digits + `\n` (the length of what follows), then one
//! line of JSON + `\n`. Human readable on purpose (upstream comment), not compact.

use serde_json::Value;
use std::io::{self, Read, Write};

/// Largest accepted frame. Profiler captures are big, but a header claiming more than this is a
/// broken or hostile peer, not a capture.
pub const MAX_LEN: usize = 256 * 1024 * 1024;

/// One framed message as bytes.
pub fn encode(msg: &Value) -> Vec<u8> {
    let json = serde_json::to_vec(msg).expect("a Value always serializes");
    let mut out = format!("{:08x}\n", json.len() + 1).into_bytes();
    out.extend_from_slice(&json);
    out.push(b'\n');
    out
}

pub fn write_message(w: &mut impl Write, msg: &Value) -> io::Result<()> {
    w.write_all(&encode(msg))?;
    w.flush()
}

/// Reads the next message. `Ok(None)` on a clean end of stream between messages; a short
/// header or body, a bad length or bad JSON is an `InvalidData` / `UnexpectedEof` error.
pub fn read_message(r: &mut impl Read) -> io::Result<Option<Value>> {
    let mut header = [0u8; 9];
    let mut got = 0;
    while got < header.len() {
        match r.read(&mut header[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    let bad = |m: String| io::Error::new(io::ErrorKind::InvalidData, m);
    // exactly 8 hex digits and a newline, nothing else
    if !(header[..8].iter().all(u8::is_ascii_hexdigit) && header[8] == b'\n') {
        return Err(bad(format!(
            "bad frame header {:?}",
            String::from_utf8_lossy(&header)
        )));
    }
    let text = std::str::from_utf8(&header[..8]).expect("checked ASCII");
    let len = usize::from_str_radix(text, 16).expect("checked hex digits");
    if len > MAX_LEN {
        return Err(bad(format!(
            "frame of {len} bytes exceeds the {MAX_LEN} byte limit"
        )));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|e| bad(format!("bad frame JSON: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Hands out at most `n` bytes per read, like a socket under load.
    struct Trickle<'a>(&'a [u8], usize);
    impl Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.0.len().min(self.1).min(buf.len());
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    #[test]
    fn encode_matches_upstream_layout() {
        let b = encode(&json!({"type": "resume"}));
        assert_eq!(b, b"00000012\n{\"type\":\"resume\"}\n");
    }

    #[test]
    fn round_trip_with_split_reads() {
        let a = json!({"type": "event", "event": {"type": "PrintEvent", "message": "h\u{e9}llo"}});
        let b = json!({"type": "response", "request_seq": 3, "body": [1, 2]});
        let mut bytes = encode(&a);
        bytes.extend(encode(&b));
        for step in [1, 2, 5, 9, 10, 1000] {
            let mut r = Trickle(&bytes, step);
            assert_eq!(read_message(&mut r).unwrap(), Some(a.clone()));
            assert_eq!(read_message(&mut r).unwrap(), Some(b.clone()));
            assert_eq!(read_message(&mut r).unwrap(), None);
        }
    }

    #[test]
    fn bad_input_is_an_error_not_a_panic() {
        let cases: [&[u8]; 10] = [
            b"+0000002\n{}\n",
            b" 0000002\n{}\n",
            b"0000002 \n{}\n",
            b"00000003 {}\n",
            b"zzzzzzzz\n{}\n",
            b"0000",
            b"00000010\n{}",
            b"00000003\n{]\n",
            b"\xff\xff\xff\xff\xff\xff\xff\xff\n",
            b"ffffffff\n",
        ];
        for c in cases {
            assert!(read_message(&mut &c[..]).is_err(), "{c:?}");
        }
    }
}
