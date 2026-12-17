//! JSON text to ETF in one pass, without a value tree. The output is the term `encode_value` writes for the
//! `serde_json::Value` of the same text, maps keeping the order of the text.

use std::fmt;

use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use thiserror::Error;

use crate::encode::{
    BINARY_EXT, INTEGER_EXT, LIST_EXT, MAP_EXT, NEW_FLOAT_EXT, NIL_EXT, SMALL_ATOM_EXT,
    SMALL_BIG_EXT, SMALL_INTEGER_EXT,
};

#[derive(Debug, Error)]
#[error("json to etf: {0}")]
pub struct TranscodeError(#[from] serde_json::Error);

/// The ETF term of `json`, without the version byte, appended to `out`. On error `out` holds a partial term.
pub fn json_to_etf_into(json: &[u8], out: &mut Vec<u8>) -> Result<(), TranscodeError> {
    let mut de = serde_json::Deserializer::from_slice(json);
    Any(out).deserialize(&mut de)?;
    de.end()?;
    Ok(())
}

/// The ETF term of `json`, without the version byte.
pub fn json_to_etf(json: &[u8]) -> Result<Vec<u8>, TranscodeError> {
    let mut out = Vec::with_capacity(json.len() + json.len() / 4 + 16);
    json_to_etf_into(json, &mut out)?;
    Ok(out)
}

/// A binary term, the form of every string and map key.
pub fn put_binary(bytes: &[u8], out: &mut Vec<u8>) {
    out.push(BINARY_EXT);
    // a json text never holds a string of 4 GiB; the caller's frames are bounded far below
    out.extend_from_slice(&u32::try_from(bytes.len()).unwrap_or(u32::MAX).to_be_bytes());
    out.extend_from_slice(bytes);
}

/// The term of a non-negative integer, as `encode_value` writes a JSON number.
pub fn put_uint(n: u64, out: &mut Vec<u8>) {
    match i32::try_from(n) {
        Ok(v) => put_i32(v, out),
        Err(_) => put_big(0, n, out),
    }
}

fn put_int(n: i64, out: &mut Vec<u8>) {
    match i32::try_from(n) {
        Ok(v) => put_i32(v, out),
        Err(_) => put_big(u8::from(n < 0), n.unsigned_abs(), out),
    }
}

fn put_i32(v: i32, out: &mut Vec<u8>) {
    if let Ok(small) = u8::try_from(v) {
        out.push(SMALL_INTEGER_EXT);
        out.push(small);
    } else {
        out.push(INTEGER_EXT);
        out.extend_from_slice(&v.to_be_bytes());
    }
}

fn put_big(sign: u8, magnitude: u64, out: &mut Vec<u8>) {
    let bytes = magnitude.to_le_bytes();
    let len = bytes
        .iter()
        .rposition(|&b| b != 0)
        .map_or(0, |last| last + 1);
    out.push(SMALL_BIG_EXT);
    out.push(u8::try_from(len).unwrap_or(8));
    out.push(sign);
    out.extend_from_slice(&bytes[..len]);
}

fn put_atom(name: &[u8], out: &mut Vec<u8>) {
    out.push(SMALL_ATOM_EXT);
    out.push(u8::try_from(name.len()).unwrap_or(u8::MAX));
    out.extend_from_slice(name);
}

struct Any<'a>(&'a mut Vec<u8>);

impl<'de> DeserializeSeed<'de> for Any<'_> {
    type Value = ();

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

// the arity of a container is known at its end: a placeholder is written, then patched
fn patch_count<E: de::Error>(out: &mut [u8], at: usize, count: usize) -> Result<(), E> {
    let n = u32::try_from(count).map_err(|_| E::custom("container arity exceeds u32"))?;
    out[at..at + 4].copy_from_slice(&n.to_be_bytes());
    Ok(())
}

impl<'de> Visitor<'de> for Any<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a json value")
    }

    fn visit_unit<E: de::Error>(self) -> Result<(), E> {
        put_atom(b"nil", self.0);
        Ok(())
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<(), E> {
        put_atom(if v { b"true" } else { b"false" }, self.0);
        Ok(())
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<(), E> {
        put_uint(v, self.0);
        Ok(())
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<(), E> {
        put_int(v, self.0);
        Ok(())
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<(), E> {
        // serde_json's Value turns a non-finite float into null; json text cannot spell one
        if !v.is_finite() {
            return self.visit_unit();
        }
        self.0.push(NEW_FLOAT_EXT);
        self.0.extend_from_slice(&v.to_bits().to_be_bytes());
        Ok(())
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<(), E> {
        put_binary(v.as_bytes(), self.0);
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let start = self.0.len();
        self.0.push(LIST_EXT);
        self.0.extend_from_slice(&[0; 4]);
        let mut count = 0usize;
        while seq.next_element_seed(Any(&mut *self.0))?.is_some() {
            count += 1;
        }
        if count == 0 {
            self.0.truncate(start);
            self.0.push(NIL_EXT);
            return Ok(());
        }
        patch_count(self.0, start + 1, count)?;
        self.0.push(NIL_EXT);
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let start = self.0.len();
        self.0.push(MAP_EXT);
        self.0.extend_from_slice(&[0; 4]);
        let mut count = 0usize;
        while map.next_key_seed(Key(&mut *self.0))?.is_some() {
            map.next_value_seed(Any(&mut *self.0))?;
            count += 1;
        }
        patch_count(self.0, start + 1, count)
    }
}

struct Key<'a>(&'a mut Vec<u8>);

impl<'de> DeserializeSeed<'de> for Key<'_> {
    type Value = ();

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl Visitor<'_> for Key<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a map key")
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<(), E> {
        put_binary(v.as_bytes(), self.0);
        Ok(())
    }
}
