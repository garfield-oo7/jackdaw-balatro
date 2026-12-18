//! The canonical byte encoding of a snapshot and its SHA-256 digest (`docs/snapshot-schema.md`,
//! "Canonical encoding"). It matches `tests/parity/canon.py` byte for byte, so a state's digest
//! is the same whichever engine produced it.
//!
//! Every number is a big-endian IEEE double tagged `D` (integers are converted, `-0` is `0`, and
//! every NaN is `0x7FF8000000000000`); a `{"$f": ...}` marker is the number it stands for.
//! Strings are `S` + length + UTF-8, lists `[` + length + items, objects `{` + length + entries
//! sorted by their keys' UTF-8 bytes, and `N` / `T` / `F` are null, true and false.

use std::sync::OnceLock;

use serde_json::Value;
use sha2::{Digest, Sha256};

const CANONICAL_NAN: u64 = 0x7FF8_0000_0000_0000;
const HASH_BUF_LEN: usize = 1024;

#[inline]
fn canonical_f64_bits(x: f64) -> u64 {
    if x.is_nan() {
        CANONICAL_NAN
    } else if x == 0.0 {
        0
    } else {
        x.to_bits()
    }
}

/// Detect once per process whether `serde_json::Map` iterates keys in UTF-8 byte order
/// (`BTreeMap`, default) or insertion order (`IndexMap`, when `serde_json/preserve_order` is
/// enabled elsewhere in the build graph).
#[inline]
fn map_is_sorted() -> bool {
    static SORTED: OnceLock<bool> = OnceLock::new();
    *SORTED.get_or_init(|| {
        let mut m = serde_json::Map::new();
        m.insert("b".into(), Value::Null);
        m.insert("a".into(), Value::Null);
        m.keys().next().map(String::as_str) == Some("a")
    })
}

trait Sink {
    fn push(&mut self, b: u8);
    fn write_tag_len(&mut self, tag: u8, n: usize);
    fn write_num(&mut self, x: f64);
    fn write_str(&mut self, s: &str);
}

impl Sink for Vec<u8> {
    #[inline]
    fn push(&mut self, b: u8) {
        Vec::push(self, b);
    }

    #[inline]
    fn write_tag_len(&mut self, tag: u8, n: usize) {
        let b = (n as u32).to_be_bytes();
        self.extend_from_slice(&[tag, b[0], b[1], b[2], b[3]]);
    }

    #[inline]
    fn write_num(&mut self, x: f64) {
        let b = canonical_f64_bits(x).to_be_bytes();
        self.extend_from_slice(&[b'D', b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
    }

    #[inline]
    fn write_str(&mut self, s: &str) {
        self.write_tag_len(b'S', s.len());
        self.extend_from_slice(s.as_bytes());
    }
}

/// Stack-buffered `Sha256` writer (1 KB = 16 SHA-256 blocks) so `digest` hashes directly with a
/// single heap allocation (the returned 64-byte hex string) while staying in L1 cache.
struct HashSink {
    hasher: Sha256,
    buf: [u8; HASH_BUF_LEN],
    len: usize,
}

impl HashSink {
    fn new() -> Self {
        Self {
            hasher: Sha256::new(),
            buf: [0; HASH_BUF_LEN],
            len: 0,
        }
    }

    #[cold]
    fn flush(&mut self) {
        if self.len > 0 {
            self.hasher.update(&self.buf[..self.len]);
            self.len = 0;
        }
    }

    #[cold]
    fn write_bytes_slow(&mut self, bytes: &[u8]) {
        self.flush();
        if bytes.len() < HASH_BUF_LEN {
            self.buf[..bytes.len()].copy_from_slice(bytes);
            self.len = bytes.len();
        } else {
            self.hasher.update(bytes);
        }
    }

    fn finish_hex(mut self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        if self.len > 0 {
            self.hasher.update(&self.buf[..self.len]);
        }
        let hash = self.hasher.finalize();
        let mut out = String::with_capacity(64);
        for b in hash {
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
        out
    }
}

impl Sink for HashSink {
    #[inline]
    fn push(&mut self, b: u8) {
        if self.len == HASH_BUF_LEN {
            self.flush();
        }
        self.buf[self.len] = b;
        self.len += 1;
    }

    #[inline]
    fn write_tag_len(&mut self, tag: u8, n: usize) {
        let lb = (n as u32).to_be_bytes();
        let p = self.len;
        if p + 5 <= HASH_BUF_LEN {
            self.buf[p] = tag;
            self.buf[p + 1..p + 5].copy_from_slice(&lb);
            self.len = p + 5;
        } else {
            self.write_bytes_slow(&[tag, lb[0], lb[1], lb[2], lb[3]]);
        }
    }

    #[inline]
    fn write_num(&mut self, x: f64) {
        let nb = canonical_f64_bits(x).to_be_bytes();
        let p = self.len;
        if p + 9 <= HASH_BUF_LEN {
            self.buf[p] = b'D';
            self.buf[p + 1..p + 9].copy_from_slice(&nb);
            self.len = p + 9;
        } else {
            self.write_bytes_slow(&[b'D', nb[0], nb[1], nb[2], nb[3], nb[4], nb[5], nb[6], nb[7]]);
        }
    }

    #[inline]
    fn write_str(&mut self, s: &str) {
        let sb = s.as_bytes();
        let lb = (sb.len() as u32).to_be_bytes();
        let p = self.len;
        if let Some(end) = p.checked_add(5).and_then(|x| x.checked_add(sb.len()))
            && end <= HASH_BUF_LEN
        {
            self.buf[p] = b'S';
            self.buf[p + 1..p + 5].copy_from_slice(&lb);
            self.buf[p + 5..end].copy_from_slice(sb);
            self.len = end;
        } else {
            self.write_bytes_slow(&[b'S', lb[0], lb[1], lb[2], lb[3]]);
            if self.len + sb.len() <= HASH_BUF_LEN {
                let p = self.len;
                self.buf[p..p + sb.len()].copy_from_slice(sb);
                self.len = p + sb.len();
            } else {
                self.write_bytes_slow(sb);
            }
        }
    }
}

/// The canonical encoding of a snapshot tree.
pub fn encode(v: &Value) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 << 14);
    encode_into(v, map_is_sorted(), &mut out);
    out
}

/// The SHA-256 hex digest of [`encode`].
pub fn digest(v: &Value) -> String {
    let mut sink = HashSink::new();
    encode_into(v, map_is_sorted(), &mut sink);
    sink.finish_hex()
}

/// The number a `{"$f": "inf" | "-inf" | "nan"}` marker stands for.
fn marker(map: &serde_json::Map<String, Value>) -> Option<f64> {
    if map.len() != 1 {
        return None;
    }
    match map.get("$f")?.as_str()? {
        "inf" => Some(f64::INFINITY),
        "-inf" => Some(f64::NEG_INFINITY),
        "nan" => Some(f64::NAN),
        _ => None,
    }
}

fn encode_into(v: &Value, sorted: bool, out: &mut impl Sink) {
    match v {
        Value::Null => out.push(b'N'),
        Value::Bool(true) => out.push(b'T'),
        Value::Bool(false) => out.push(b'F'),
        Value::Number(n) => out.write_num(n.as_f64().expect("a JSON number")),
        Value::String(s) => out.write_str(s),
        Value::Array(items) => {
            out.write_tag_len(b'[', items.len());
            for item in items {
                encode_into(item, sorted, out);
            }
        }
        Value::Object(map) => {
            if let Some(x) = marker(map) {
                return out.write_num(x);
            }
            out.write_tag_len(b'{', map.len());
            if sorted {
                for (k, item) in map {
                    out.write_str(k);
                    encode_into(item, true, out);
                }
            } else {
                let mut entries: Vec<(&String, &Value)> = map.iter().collect();
                entries.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
                for (k, item) in entries {
                    out.write_str(k);
                    encode_into(item, false, out);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn numbers_are_doubles_with_one_zero_and_one_nan() {
        assert_eq!(encode(&json!(1)), encode(&json!(1.0)));
        assert_eq!(encode(&json!(-0.0)), encode(&json!(0)));
        assert_eq!(encode(&json!({"$f": "nan"})), {
            let mut v = vec![b'D'];
            v.extend_from_slice(&CANONICAL_NAN.to_be_bytes());
            v
        });
    }

    #[test]
    fn objects_sort_their_keys() {
        assert_eq!(
            encode(&json!({"b": 1, "a": 2})),
            encode(&json!({"a": 2, "b": 1}))
        );
    }

    #[test]
    fn digest_matches_encode_and_unsorted_fallback() {
        let long = "x".repeat(HASH_BUF_LEN + 137);
        let sample = json!({
            "z": [null, true, false, -0.0, 42, {"b": long, "a": {"$f": "inf"}}],
            "a": {"$f": "-inf"},
            "m": {"$f": "nan"},
            "empty": {},
        });
        let spec = crate::run::RunSpec {
            back: jackdaw_data::centers::B_RED,
            stake: 1,
            seed: "CANONTEST".into(),
            challenge: None,
        };
        let snap = crate::game::Game::new_run(&spec).unwrap().snapshot();
        for val in [&sample, &snap] {
            let mut sorted_bytes = Vec::new();
            encode_into(val, true, &mut sorted_bytes);
            let mut fallback_bytes = Vec::new();
            encode_into(val, false, &mut fallback_bytes);
            assert_eq!(sorted_bytes, fallback_bytes);
            assert_eq!(sorted_bytes, encode(val));

            let expected: String = Sha256::digest(&sorted_bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            assert_eq!(digest(val), expected);
            let mut fallback_sink = HashSink::new();
            encode_into(val, false, &mut fallback_sink);
            assert_eq!(fallback_sink.finish_hex(), expected);
        }
    }
}
