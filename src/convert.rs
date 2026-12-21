use core::str::Utf8Error;

use serde_json::{Number, Value};
use thiserror::Error;

use crate::decode::{DecodeConfig, DecodeError, Sink, decode_root_exact};
use crate::encode::{
    BINARY_EXT, EncodeError, INTEGER_EXT, LIST_EXT, MAP_EXT, NEW_FLOAT_EXT, NIL_EXT,
    SMALL_ATOM_EXT, SMALL_BIG_EXT, SMALL_INTEGER_EXT, VERSION_BYTE,
};
use crate::term::Term;

const MAX_BIG_BYTES: usize = 8;

#[derive(Debug, Error)]
pub enum ConvertError {
    #[error("Term::Binary payload was not valid UTF-8: {source}")]
    BinaryInvalidUtf8 {
        #[source]
        source: Utf8Error,
    },
    #[error("Term::Map key was not a string-shaped term (kind: {key_kind})")]
    NonStringMapKey { key_kind: &'static str },
    #[error("Term::Map repeats a key")]
    DuplicateMapKey,
    #[error("Term::Float was non-finite and cannot be expressed as JSON Number")]
    NonFiniteFloat,
    #[error("Term::Big has {digit_count} significant bytes, more than 8")]
    BigTooLarge { digit_count: usize },
}

impl ConvertError {
    pub fn kind_str(&self) -> &'static str {
        match self {
            Self::BinaryInvalidUtf8 { .. } => "binary_invalid_utf8",
            Self::NonStringMapKey { .. } => "non_string_map_key",
            Self::DuplicateMapKey => "duplicate_map_key",
            Self::NonFiniteFloat => "non_finite_float",
            Self::BigTooLarge { .. } => "big_too_large",
        }
    }
}

#[derive(Debug, Error)]
pub enum DecodeValueError {
    #[error(transparent)]
    Decode(#[from] DecodeError),
    #[error(transparent)]
    Convert(#[from] ConvertError),
}

impl DecodeValueError {
    pub fn kind_str(&self) -> &'static str {
        match self {
            Self::Decode(e) => e.kind_str(),
            Self::Convert(e) => e.kind_str(),
        }
    }
}

pub fn decode_value(bytes: &[u8]) -> Result<Value, DecodeValueError> {
    decode_value_with(bytes, &DecodeConfig::default())
}

pub fn decode_value_with(bytes: &[u8], cfg: &DecodeConfig) -> Result<Value, DecodeValueError> {
    decode_root_exact::<ValueSink>(bytes, cfg)
}

struct ValueSink;

impl Sink for ValueSink {
    type Out = Value;
    type Map = serde_json::Map<String, Value>;
    type Error = DecodeValueError;

    fn integer(n: i32) -> Value {
        Value::Number(Number::from(n))
    }
    fn float(f: f64) -> Result<Value, DecodeValueError> {
        Ok(float_to_value(f)?)
    }
    fn atom(name: String) -> Value {
        match name.as_str() {
            "nil" | "null" => Value::Null,
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            _ => Value::String(name),
        }
    }
    fn big(sign: bool, digits: &[u8]) -> Result<Value, DecodeValueError> {
        Ok(big_to_value(sign, digits)?)
    }
    fn binary(bytes: &[u8]) -> Result<Value, DecodeValueError> {
        Ok(binary_to_value(bytes)?)
    }
    fn tuple(elems: Vec<Value>) -> Value {
        Value::Array(elems)
    }
    fn list(elems: Vec<Value>) -> Value {
        Value::Array(elems)
    }
    fn map_begin(_capacity: usize) -> Self::Map {
        serde_json::Map::new()
    }
    fn map_insert(map: &mut Self::Map, key: Value, value: Value) -> Result<(), DecodeValueError> {
        let Value::String(key) = key else {
            return Err(ConvertError::NonStringMapKey {
                key_kind: value_kind_str(&key),
            }
            .into());
        };
        insert_unique(map, key, value)?;
        Ok(())
    }
    fn map_end(map: Self::Map) -> Value {
        Value::Object(map)
    }
}

fn value_kind_str(v: &Value) -> &'static str {
    match v {
        Value::Null | Value::Bool(_) | Value::String(_) => "atom",
        Value::Number(_) => "number",
        Value::Array(_) => "list",
        Value::Object(_) => "map",
    }
}

fn insert_unique(
    map: &mut serde_json::Map<String, Value>,
    key: String,
    value: Value,
) -> Result<(), ConvertError> {
    match map.entry(key) {
        serde_json::map::Entry::Vacant(slot) => {
            slot.insert(value);
            Ok(())
        }
        serde_json::map::Entry::Occupied(_) => Err(ConvertError::DuplicateMapKey),
    }
}

pub fn to_value(term: &Term) -> Result<Value, ConvertError> {
    match term {
        Term::Atom(s) => Ok(ValueSink::atom(s.clone())),
        Term::Integer(n) => Ok(Value::Number(Number::from(*n))),
        Term::Float(f) => float_to_value(*f),
        Term::Big { sign, digits } => big_to_value(*sign, digits),
        Term::Binary(bytes) => binary_to_value(bytes),
        Term::Tuple(elems) | Term::List(elems) => sequence_to_value(elems),
        Term::Map(entries) => map_to_value(entries),
    }
}

pub fn from_value(value: &Value) -> Term {
    match value {
        Value::Null => Term::Atom("nil".to_string()),
        Value::Bool(true) => Term::Atom("true".to_string()),
        Value::Bool(false) => Term::Atom("false".to_string()),
        Value::Number(n) => number_to_term(n),
        Value::String(s) => Term::Binary(s.as_bytes().to_vec()),
        Value::Array(arr) => Term::List(arr.iter().map(from_value).collect()),
        Value::Object(obj) => Term::Map(
            obj.iter()
                .map(|(k, v)| (Term::Binary(k.as_bytes().to_vec()), from_value(v)))
                .collect(),
        ),
    }
}

fn float_to_value(f: f64) -> Result<Value, ConvertError> {
    Number::from_f64(f)
        .map(Value::Number)
        .ok_or(ConvertError::NonFiniteFloat)
}

fn binary_to_value(bytes: &[u8]) -> Result<Value, ConvertError> {
    core::str::from_utf8(bytes)
        .map(|s| Value::String(s.to_owned()))
        .map_err(|source| ConvertError::BinaryInvalidUtf8 { source })
}

fn sequence_to_value(elems: &[Term]) -> Result<Value, ConvertError> {
    let mut arr = Vec::with_capacity(elems.len());
    for e in elems {
        arr.push(to_value(e)?);
    }
    Ok(Value::Array(arr))
}

fn map_to_value(entries: &[(Term, Term)]) -> Result<Value, ConvertError> {
    let mut obj = serde_json::Map::new();
    for (k, v) in entries {
        let key = match k {
            Term::Binary(bytes) => core::str::from_utf8(bytes)
                .map_err(|source| ConvertError::BinaryInvalidUtf8 { source })?
                .to_owned(),
            Term::Atom(s) if !is_sentinel_atom(s) => s.clone(),
            other => {
                return Err(ConvertError::NonStringMapKey {
                    key_kind: term_kind_str(other),
                });
            }
        };
        insert_unique(&mut obj, key, to_value(v)?)?;
    }
    Ok(Value::Object(obj))
}

fn is_sentinel_atom(s: &str) -> bool {
    matches!(s, "nil" | "null" | "true" | "false")
}

fn term_kind_str(t: &Term) -> &'static str {
    match t {
        Term::Atom(_) => "atom",
        Term::Integer(_) => "integer",
        Term::Float(_) => "float",
        Term::Big { .. } => "big",
        Term::Binary(_) => "binary",
        Term::Tuple(_) => "tuple",
        Term::List(_) => "list",
        Term::Map(_) => "map",
    }
}

fn big_to_value(sign: bool, digits: &[u8]) -> Result<Value, ConvertError> {
    let significant = digits.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    if significant > MAX_BIG_BYTES {
        return Err(ConvertError::BigTooLarge {
            digit_count: significant,
        });
    }
    let mut magnitude: u64 = 0;
    for (i, &byte) in digits[..significant].iter().enumerate() {
        magnitude |= u64::from(byte) << (i * 8);
    }
    if !sign {
        return Ok(Value::Number(Number::from(magnitude)));
    }
    if let Ok(m) = i64::try_from(magnitude) {
        return Ok(Value::Number(Number::from(-m)));
    }
    if magnitude == 1u64 << 63 {
        return Ok(Value::Number(Number::from(i64::MIN)));
    }
    Ok(Value::String(format!("-{magnitude}")))
}

fn number_to_term(n: &Number) -> Term {
    if let Some(v) = n.as_i64() {
        if let Ok(v32) = i32::try_from(v) {
            return Term::Integer(v32);
        }
        let (sign, magnitude) = if v < 0 {
            (true, v.unsigned_abs())
        } else {
            (false, u64::try_from(v).expect("v >= 0 fits in u64"))
        };
        return Term::Big {
            sign,
            digits: u64_to_big_digits(magnitude),
        };
    }
    if let Some(v) = n.as_u64() {
        return Term::Big {
            sign: false,
            digits: u64_to_big_digits(v),
        };
    }
    let v = n
        .as_f64()
        .expect("serde_json::Number::as_f64 returns Some for JSON-derived numbers");
    Term::Float(v)
}

fn u64_to_big_digits(n: u64) -> Vec<u8> {
    if n == 0 {
        return Vec::new();
    }
    let mut digits = n.to_le_bytes().to_vec();
    while digits.last() == Some(&0) {
        digits.pop();
    }
    digits
}

pub fn encode_value(value: &Value) -> Result<Vec<u8>, EncodeError> {
    let mut out = Vec::new();
    out.push(VERSION_BYTE);
    encode_value_into(value, &mut out)?;
    Ok(out)
}

pub fn encode_value_into(value: &Value, out: &mut Vec<u8>) -> Result<(), EncodeError> {
    match value {
        Value::Null => {
            write_small_atom(out, b"nil");
            Ok(())
        }
        Value::Bool(true) => {
            write_small_atom(out, b"true");
            Ok(())
        }
        Value::Bool(false) => {
            write_small_atom(out, b"false");
            Ok(())
        }
        Value::Number(n) => {
            write_number(n, out);
            Ok(())
        }
        Value::String(s) => write_binary(out, s.as_bytes()),
        Value::Array(arr) => write_list(arr, out),
        Value::Object(obj) => write_map(obj, out),
    }
}

fn write_small_atom(out: &mut Vec<u8>, bytes: &[u8]) {
    let len = u8::try_from(bytes.len()).expect("static atom byte length fits in u8");
    out.push(SMALL_ATOM_EXT);
    out.push(len);
    out.extend_from_slice(bytes);
}

fn write_number(n: &Number, out: &mut Vec<u8>) {
    if let Some(v) = n.as_i64() {
        if let Ok(v32) = i32::try_from(v) {
            if (0..=255).contains(&v32) {
                let v8 = u8::try_from(v32).expect("0..=255 fits in u8");
                out.push(SMALL_INTEGER_EXT);
                out.push(v8);
            } else {
                out.push(INTEGER_EXT);
                out.extend_from_slice(&v32.to_be_bytes());
            }
            return;
        }
        let (sign_byte, magnitude) = if v < 0 {
            (1u8, v.unsigned_abs())
        } else {
            (0u8, u64::try_from(v).expect("v >= 0 fits in u64"))
        };
        write_small_big(sign_byte, magnitude, out);
        return;
    }
    if let Some(v) = n.as_u64() {
        write_small_big(0u8, v, out);
        return;
    }
    let f = n
        .as_f64()
        .expect("serde_json::Number::as_f64 returns Some for JSON-derived numbers");
    out.push(NEW_FLOAT_EXT);
    out.extend_from_slice(&f.to_bits().to_be_bytes());
}

fn write_small_big(sign_byte: u8, magnitude: u64, out: &mut Vec<u8>) {
    let bytes = magnitude.to_le_bytes();
    let mut len: usize = 8;
    while len > 0 && bytes[len - 1] == 0 {
        len -= 1;
    }
    let len_u8 = u8::try_from(len).expect("len <= 8 fits in u8");
    out.push(SMALL_BIG_EXT);
    out.push(len_u8);
    out.push(sign_byte);
    out.extend_from_slice(&bytes[..len]);
}

fn write_binary(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), EncodeError> {
    let Ok(len_u32) = u32::try_from(bytes.len()) else {
        return Err(EncodeError::BinaryTooLong {
            byte_len: bytes.len(),
        });
    };
    out.push(BINARY_EXT);
    out.extend_from_slice(&len_u32.to_be_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

fn write_list(arr: &[Value], out: &mut Vec<u8>) -> Result<(), EncodeError> {
    if arr.is_empty() {
        out.push(NIL_EXT);
        return Ok(());
    }
    let Ok(arity_u32) = u32::try_from(arr.len()) else {
        return Err(EncodeError::ContainerTooLong {
            kind: "list",
            arity: arr.len(),
        });
    };
    out.push(LIST_EXT);
    out.extend_from_slice(&arity_u32.to_be_bytes());
    for item in arr {
        encode_value_into(item, out)?;
    }
    out.push(NIL_EXT);
    Ok(())
}

fn write_map(obj: &serde_json::Map<String, Value>, out: &mut Vec<u8>) -> Result<(), EncodeError> {
    let Ok(arity_u32) = u32::try_from(obj.len()) else {
        return Err(EncodeError::ContainerTooLong {
            kind: "map",
            arity: obj.len(),
        });
    };
    out.push(MAP_EXT);
    out.extend_from_slice(&arity_u32.to_be_bytes());
    for (k, v) in obj {
        write_binary(out, k.as_bytes())?;
        encode_value_into(v, out)?;
    }
    Ok(())
}
