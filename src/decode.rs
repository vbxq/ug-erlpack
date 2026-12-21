//! ETF decoder

use core::str::Utf8Error;

use thiserror::Error;

use crate::term::Term;

const NEW_FLOAT_EXT: u8 = 70;
const BIT_BINARY_EXT: u8 = 77;
const COMPRESSED: u8 = 80;
const SMALL_INTEGER_EXT: u8 = 97;
const INTEGER_EXT: u8 = 98;
const FLOAT_EXT: u8 = 99;
const ATOM_EXT: u8 = 100;
const REFERENCE_EXT: u8 = 101;
const PORT_EXT: u8 = 102;
const PID_EXT: u8 = 103;
const SMALL_TUPLE_EXT: u8 = 104;
const LARGE_TUPLE_EXT: u8 = 105;
const NIL_EXT: u8 = 106;
const STRING_EXT: u8 = 107;
const LIST_EXT: u8 = 108;
const BINARY_EXT: u8 = 109;
const SMALL_BIG_EXT: u8 = 110;
const LARGE_BIG_EXT: u8 = 111;
const NEW_FUN_EXT: u8 = 112;
const EXPORT_EXT: u8 = 113;
const NEW_REFERENCE_EXT: u8 = 114;
const SMALL_ATOM_EXT: u8 = 115;
const MAP_EXT: u8 = 116;
const FUN_EXT: u8 = 117;
const ATOM_UTF8_EXT: u8 = 118;
const SMALL_ATOM_UTF8_EXT: u8 = 119;
const VERSION_BYTE: u8 = 131;

const DEFAULT_BIG_DIGIT_CEILING: u32 = 8;
const DEFAULT_MAX_DEPTH: u32 = 32;
pub const MAX_DEPTH_LIMIT: u32 = 128;
const MAX_PREALLOC: usize = 64;

#[derive(Clone, Debug)]
pub struct DecodeConfig {
    pub big_digit_ceiling: u32,
    pub max_depth: u32,
}

impl DecodeConfig {
    pub fn new() -> Self {
        Self::default()
    }
    #[must_use]
    pub fn with_big_digit_ceiling(mut self, max_bytes: u32) -> Self {
        self.big_digit_ceiling = max_bytes;
        self
    }
    #[must_use]
    pub fn with_max_depth(mut self, max_depth: u32) -> Self {
        self.max_depth = max_depth.min(MAX_DEPTH_LIMIT);
        self
    }
}

impl Default for DecodeConfig {
    fn default() -> Self {
        Self {
            big_digit_ceiling: DEFAULT_BIG_DIGIT_CEILING,
            max_depth: DEFAULT_MAX_DEPTH,
        }
    }
}

#[derive(Debug, Error)]
pub enum DecodeError {
    #[error("bad version byte: expected 131, found {found}")]
    BadVersion { found: u8 },
    #[error("unknown ETF tag {tag} at offset {offset}")]
    UnknownTag { tag: u8, offset: usize },
    #[error("inline COMPRESSED (tag 80) refused at offset {offset}")]
    CompressedNotSupported { offset: usize },
    #[error("BIT_BINARY_EXT (tag 77) not supported at offset {offset}")]
    BitBinaryNotSupported { offset: usize },
    #[error("Erlang-runtime term tag {tag} not supported at offset {offset}")]
    ErlangRuntimeTermNotSupported { tag: u8, offset: usize },
    #[error("unexpected EOF at offset {offset}: needed {needed}, available {available}")]
    UnexpectedEof {
        needed: usize,
        available: usize,
        offset: usize,
    },
    #[error("big-int digit count {declared} exceeds ceiling {ceiling} at offset {offset}")]
    BigDigitCeilingExceeded {
        declared: u32,
        ceiling: u32,
        offset: usize,
    },
    #[error("LIST_EXT tail tag {tail_tag} != NIL_EXT at offset {offset}")]
    ImproperList { tail_tag: u8, offset: usize },
    #[error("nesting depth {depth} exceeds max_depth {ceiling} at offset {offset}")]
    MaxDepthExceeded {
        depth: u32,
        ceiling: u32,
        offset: usize,
    },
    #[error("atom UTF-8 validation failed at offset {offset}: {source}")]
    AtomInvalidUtf8 {
        offset: usize,
        #[source]
        source: Utf8Error,
    },
    #[error("FLOAT_EXT legacy ASCII float parse failed at offset {offset}")]
    LegacyFloatParseFailed { offset: usize },
    #[error("{trailing} trailing bytes after the term at offset {offset}")]
    TrailingBytes { trailing: usize, offset: usize },
}

impl DecodeError {
    pub fn kind_str(&self) -> &'static str {
        match self {
            Self::BadVersion { .. } => "bad_version",
            Self::UnknownTag { .. } => "unknown_tag",
            Self::CompressedNotSupported { .. } => "compressed_not_supported",
            Self::BitBinaryNotSupported { .. } => "bit_binary_not_supported",
            Self::ErlangRuntimeTermNotSupported { .. } => "erlang_runtime_term_not_supported",
            Self::UnexpectedEof { .. } => "unexpected_eof",
            Self::BigDigitCeilingExceeded { .. } => "big_digit_ceiling_exceeded",
            Self::ImproperList { .. } => "improper_list",
            Self::MaxDepthExceeded { .. } => "max_depth_exceeded",
            Self::AtomInvalidUtf8 { .. } => "atom_invalid_utf8",
            Self::LegacyFloatParseFailed { .. } => "legacy_float_parse_failed",
            Self::TrailingBytes { .. } => "trailing_bytes",
        }
    }
}

pub(crate) trait Sink {
    type Out;
    type Map;
    type Error: From<DecodeError>;

    fn integer(n: i32) -> Self::Out;
    fn float(f: f64) -> Result<Self::Out, Self::Error>;
    fn atom(name: String) -> Self::Out;
    fn big(sign: bool, digits: &[u8]) -> Result<Self::Out, Self::Error>;
    fn binary(bytes: &[u8]) -> Result<Self::Out, Self::Error>;
    fn tuple(elems: Vec<Self::Out>) -> Self::Out;
    fn list(elems: Vec<Self::Out>) -> Self::Out;
    fn map_begin(capacity: usize) -> Self::Map;
    fn map_insert(map: &mut Self::Map, key: Self::Out, value: Self::Out)
    -> Result<(), Self::Error>;
    fn map_end(map: Self::Map) -> Self::Out;
}

struct TermSink;

impl Sink for TermSink {
    type Out = Term;
    type Map = Vec<(Term, Term)>;
    type Error = DecodeError;

    fn integer(n: i32) -> Term {
        Term::Integer(n)
    }
    fn float(f: f64) -> Result<Term, DecodeError> {
        Ok(Term::Float(f))
    }
    fn atom(name: String) -> Term {
        Term::Atom(name)
    }
    fn big(sign: bool, digits: &[u8]) -> Result<Term, DecodeError> {
        Ok(Term::Big {
            sign,
            digits: digits.to_vec(),
        })
    }
    fn binary(bytes: &[u8]) -> Result<Term, DecodeError> {
        Ok(Term::Binary(bytes.to_vec()))
    }
    fn tuple(elems: Vec<Term>) -> Term {
        Term::Tuple(elems)
    }
    fn list(elems: Vec<Term>) -> Term {
        Term::List(elems)
    }
    fn map_begin(capacity: usize) -> Vec<(Term, Term)> {
        Vec::with_capacity(capacity)
    }
    fn map_insert(map: &mut Vec<(Term, Term)>, key: Term, value: Term) -> Result<(), DecodeError> {
        map.push((key, value));
        Ok(())
    }
    fn map_end(map: Vec<(Term, Term)>) -> Term {
        Term::Map(map)
    }
}

pub fn decode(bytes: &[u8]) -> Result<(Term, usize), DecodeError> {
    decode_with(bytes, &DecodeConfig::default())
}

pub fn decode_with(bytes: &[u8], cfg: &DecodeConfig) -> Result<(Term, usize), DecodeError> {
    decode_root::<TermSink>(bytes, cfg)
}

pub(crate) fn decode_root<S: Sink>(
    bytes: &[u8],
    cfg: &DecodeConfig,
) -> Result<(S::Out, usize), S::Error> {
    let mut reader = Reader::new(bytes, cfg);
    let version = reader.read_u8()?;
    if version != VERSION_BYTE {
        return Err(DecodeError::BadVersion { found: version }.into());
    }
    let term = decode_term::<S>(&mut reader, 0)?;
    Ok((term, reader.offset))
}

pub(crate) fn decode_root_exact<S: Sink>(
    bytes: &[u8],
    cfg: &DecodeConfig,
) -> Result<S::Out, S::Error> {
    let (out, consumed) = decode_root::<S>(bytes, cfg)?;
    if consumed != bytes.len() {
        return Err(DecodeError::TrailingBytes {
            trailing: bytes.len() - consumed,
            offset: consumed,
        }
        .into());
    }
    Ok(out)
}

struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
    max_depth: u32,
    big_digit_ceiling: u32,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8], cfg: &DecodeConfig) -> Self {
        Self {
            bytes,
            offset: 0,
            max_depth: cfg.max_depth.min(MAX_DEPTH_LIMIT),
            big_digit_ceiling: cfg.big_digit_ceiling,
        }
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.offset)
    }

    fn require(&self, n: usize) -> Result<(), DecodeError> {
        if self.remaining() < n {
            Err(DecodeError::UnexpectedEof {
                needed: n,
                available: self.remaining(),
                offset: self.offset,
            })
        } else {
            Ok(())
        }
    }

    fn read_array<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        let mut arr = [0u8; N];
        arr.copy_from_slice(self.read_bytes(N)?);
        Ok(arr)
    }

    fn read_u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.read_array::<1>()?[0])
    }

    fn read_u16_be(&mut self) -> Result<u16, DecodeError> {
        Ok(u16::from_be_bytes(self.read_array()?))
    }

    fn read_u32_be(&mut self) -> Result<u32, DecodeError> {
        Ok(u32::from_be_bytes(self.read_array()?))
    }

    fn read_len_u32(&mut self) -> Result<usize, DecodeError> {
        Ok(self.read_u32_be()? as usize)
    }

    fn read_i32_be(&mut self) -> Result<i32, DecodeError> {
        Ok(i32::from_be_bytes(self.read_array()?))
    }

    fn read_u64_be(&mut self) -> Result<u64, DecodeError> {
        Ok(u64::from_be_bytes(self.read_array()?))
    }

    fn read_bytes(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        self.require(n)?;
        let slice = &self.bytes[self.offset..self.offset + n];
        self.offset += n;
        Ok(slice)
    }
}

fn decode_term<S: Sink>(reader: &mut Reader, depth: u32) -> Result<S::Out, S::Error> {
    if depth > reader.max_depth {
        return Err(DecodeError::MaxDepthExceeded {
            depth,
            ceiling: reader.max_depth,
            offset: reader.offset,
        }
        .into());
    }
    let tag_offset = reader.offset;
    let tag = reader.read_u8()?;
    match tag {
        NEW_FLOAT_EXT => S::float(f64::from_bits(reader.read_u64_be()?)),
        SMALL_INTEGER_EXT => Ok(S::integer(i32::from(reader.read_u8()?))),
        INTEGER_EXT => Ok(S::integer(reader.read_i32_be()?)),
        FLOAT_EXT => S::float(decode_legacy_float(reader, tag_offset)?),
        ATOM_EXT | SMALL_ATOM_EXT | ATOM_UTF8_EXT | SMALL_ATOM_UTF8_EXT => {
            Ok(S::atom(decode_atom(reader, tag)?))
        }
        SMALL_TUPLE_EXT => {
            let arity = usize::from(reader.read_u8()?);
            decode_tuple::<S>(reader, arity, depth)
        }
        LARGE_TUPLE_EXT => {
            let arity = reader.read_len_u32()?;
            decode_tuple::<S>(reader, arity, depth)
        }
        NIL_EXT => Ok(S::list(Vec::new())),
        STRING_EXT => decode_string_ext::<S>(reader),
        LIST_EXT => decode_list::<S>(reader, depth),
        BINARY_EXT => {
            let len = reader.read_len_u32()?;
            S::binary(reader.read_bytes(len)?)
        }
        SMALL_BIG_EXT => {
            let n = u32::from(reader.read_u8()?);
            decode_big::<S>(reader, n, tag_offset)
        }
        LARGE_BIG_EXT => {
            let n = reader.read_u32_be()?;
            decode_big::<S>(reader, n, tag_offset)
        }
        MAP_EXT => decode_map::<S>(reader, depth),
        COMPRESSED => Err(DecodeError::CompressedNotSupported { offset: tag_offset }.into()),
        BIT_BINARY_EXT => Err(DecodeError::BitBinaryNotSupported { offset: tag_offset }.into()),
        REFERENCE_EXT | PORT_EXT | PID_EXT | NEW_FUN_EXT | EXPORT_EXT | NEW_REFERENCE_EXT
        | FUN_EXT => Err(DecodeError::ErlangRuntimeTermNotSupported {
            tag,
            offset: tag_offset,
        }
        .into()),
        _ => Err(DecodeError::UnknownTag {
            tag,
            offset: tag_offset,
        }
        .into()),
    }
}

fn decode_legacy_float(reader: &mut Reader, tag_offset: usize) -> Result<f64, DecodeError> {
    let bytes = reader.read_bytes(31)?;
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    core::str::from_utf8(&bytes[..end])
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .ok_or(DecodeError::LegacyFloatParseFailed { offset: tag_offset })
}

fn decode_atom(reader: &mut Reader, tag: u8) -> Result<String, DecodeError> {
    let len = match tag {
        ATOM_EXT | ATOM_UTF8_EXT => usize::from(reader.read_u16_be()?),
        _ => usize::from(reader.read_u8()?),
    };
    let payload_offset = reader.offset;
    let bytes = reader.read_bytes(len)?;
    if matches!(tag, ATOM_EXT | SMALL_ATOM_EXT) {
        return Ok(bytes.iter().map(|&b| char::from(b)).collect());
    }
    core::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|source| DecodeError::AtomInvalidUtf8 {
            offset: payload_offset,
            source,
        })
}

fn decode_tuple<S: Sink>(
    reader: &mut Reader,
    arity: usize,
    depth: u32,
) -> Result<S::Out, S::Error> {
    reader.require(arity)?;
    let mut elems = Vec::with_capacity(arity.min(MAX_PREALLOC));
    for _ in 0..arity {
        elems.push(decode_term::<S>(reader, depth + 1)?);
    }
    Ok(S::tuple(elems))
}

fn decode_string_ext<S: Sink>(reader: &mut Reader) -> Result<S::Out, S::Error> {
    let len = usize::from(reader.read_u16_be()?);
    let bytes = reader.read_bytes(len)?;
    Ok(S::list(
        bytes.iter().map(|&b| S::integer(i32::from(b))).collect(),
    ))
}

fn decode_list<S: Sink>(reader: &mut Reader, depth: u32) -> Result<S::Out, S::Error> {
    let arity = reader.read_len_u32()?;
    reader.require(arity.saturating_add(1))?;
    let mut elems = Vec::with_capacity(arity.min(MAX_PREALLOC));
    for _ in 0..arity {
        elems.push(decode_term::<S>(reader, depth + 1)?);
    }
    let tail_offset = reader.offset;
    let tail_tag = reader.read_u8()?;
    if tail_tag != NIL_EXT {
        return Err(DecodeError::ImproperList {
            tail_tag,
            offset: tail_offset,
        }
        .into());
    }
    Ok(S::list(elems))
}

fn decode_big<S: Sink>(reader: &mut Reader, n: u32, tag_offset: usize) -> Result<S::Out, S::Error> {
    if n > reader.big_digit_ceiling {
        return Err(DecodeError::BigDigitCeilingExceeded {
            declared: n,
            ceiling: reader.big_digit_ceiling,
            offset: tag_offset,
        }
        .into());
    }
    let n = n as usize;
    reader.require(n.saturating_add(1))?;
    let sign = reader.read_u8()? != 0;
    S::big(sign, reader.read_bytes(n)?)
}

fn decode_map<S: Sink>(reader: &mut Reader, depth: u32) -> Result<S::Out, S::Error> {
    let arity = reader.read_len_u32()?;
    reader.require(arity.saturating_mul(2))?;
    let mut map = S::map_begin(arity.min(MAX_PREALLOC));
    for _ in 0..arity {
        let key = decode_term::<S>(reader, depth + 1)?;
        let value = decode_term::<S>(reader, depth + 1)?;
        S::map_insert(&mut map, key, value)?;
    }
    Ok(S::map_end(map))
}
