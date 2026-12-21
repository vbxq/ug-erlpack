#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use serde_json::{Value, json};
use ug_erlpack::{
    ConvertError, DecodeConfig, DecodeError, DecodeValueError, MAX_DEPTH_LIMIT, Term, decode,
    decode_value, decode_with, encode_value, to_value,
};

thread_local! {
    static TRACKING: Cell<bool> = const { Cell::new(false) };
    static LIVE: Cell<usize> = const { Cell::new(0) };
    static PEAK: Cell<usize> = const { Cell::new(0) };
}

struct PeakAllocator;

fn track_alloc(size: usize) {
    if TRACKING.try_with(Cell::get).unwrap_or(false) {
        LIVE.with(|live| {
            let now = live.get() + size;
            live.set(now);
            PEAK.with(|peak| peak.set(peak.get().max(now)));
        });
    }
}

fn track_dealloc(size: usize) {
    if TRACKING.try_with(Cell::get).unwrap_or(false) {
        LIVE.with(|live| live.set(live.get().saturating_sub(size)));
    }
}

unsafe impl GlobalAlloc for PeakAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        track_alloc(layout.size());
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        track_dealloc(layout.size());
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        track_dealloc(layout.size());
        track_alloc(new_size);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOC: PeakAllocator = PeakAllocator;

fn peak_bytes_during<T>(f: impl FnOnce() -> T) -> (T, usize) {
    LIVE.with(|l| l.set(0));
    PEAK.with(|p| p.set(0));
    TRACKING.with(|t| t.set(true));
    let out = f();
    TRACKING.with(|t| t.set(false));
    (out, PEAK.with(Cell::get))
}

const FRAME: usize = 64 * 1024;

fn nested_lists_then_nils(levels: usize, arity: impl Fn(usize) -> u32) -> Vec<u8> {
    let mut buf = vec![131u8];
    for _ in 0..levels {
        buf.push(108);
        let remaining = FRAME - buf.len() - 4;
        buf.extend_from_slice(&arity(remaining).to_be_bytes());
    }
    buf.resize(FRAME, 106);
    buf
}

#[test]
fn nested_lists_claiming_huge_arity_allocate_nothing_big() {
    let payload = nested_lists_then_nils(32, |_| u32::MAX);
    let (result, peak) = peak_bytes_during(|| decode(&payload));
    let err = result.expect_err("an arity larger than the input must be refused");
    assert_eq!(err.kind_str(), "unexpected_eof");
    assert!(
        peak < 64 * 1024,
        "peak allocation {peak} bytes for a 64 KiB frame"
    );
}

#[test]
fn nested_lists_with_plausible_arity_do_not_multiply_reservations() {
    let payload = nested_lists_then_nils(32, |remaining| u32::try_from(remaining - 1).unwrap());
    let (result, peak) = peak_bytes_during(|| decode(&payload));
    assert!(result.is_err());
    assert!(
        peak < 8 * 1024 * 1024,
        "peak allocation {peak} bytes for a 64 KiB frame"
    );
}

#[test]
fn map_arity_larger_than_input_is_refused_before_decoding() {
    let mut payload = vec![131u8, 116];
    payload.extend_from_slice(&1000u32.to_be_bytes());
    payload.extend(std::iter::repeat_n(106u8, 1000));
    let err = decode(&payload).expect_err("1000 entries cannot fit in 1000 bytes");
    match err {
        DecodeError::UnexpectedEof { needed, offset, .. } => {
            assert_eq!(needed, 2000);
            assert_eq!(offset, 6);
        }
        other => panic!("expected UnexpectedEof, got {other:?}"),
    }
}

#[test]
fn tuple_arity_larger_than_input_is_refused_before_decoding() {
    let mut payload = vec![131u8, 105];
    payload.extend_from_slice(&u32::MAX.to_be_bytes());
    payload.push(106);
    let err = decode(&payload).expect_err("arity cannot fit");
    assert_eq!(err.kind_str(), "unexpected_eof");
}

fn big_list(count: usize, digits: usize) -> Vec<u8> {
    let mut buf = vec![131u8, 108];
    buf.extend_from_slice(&u32::try_from(count).unwrap().to_be_bytes());
    for _ in 0..count {
        buf.push(110);
        buf.push(u8::try_from(digits).unwrap());
        buf.push(0);
        buf.extend(std::iter::repeat_n(0xffu8, digits));
    }
    buf.push(106);
    buf
}

#[test]
fn default_config_refuses_bigs_wider_than_eight_bytes() {
    let err = decode(&big_list(1, 9)).expect_err("a 9 byte big is wider than a snowflake");
    assert_eq!(err.kind_str(), "big_digit_ceiling_exceeded");
    let err = decode_value(&big_list(1, 9)).expect_err("same through the value decoder");
    assert_eq!(err.kind_str(), "big_digit_ceiling_exceeded");
}

#[test]
fn wide_bigs_never_reach_a_decimal_conversion() {
    let cfg = DecodeConfig::default().with_big_digit_ceiling(64);
    let (term, _) = decode_with(&big_list(1, 64), &cfg).expect("ceiling raised to 64");
    let err = to_value(&term).expect_err("a 64 byte big has no JSON form");
    assert!(
        matches!(err, ConvertError::BigTooLarge { digit_count: 64 }),
        "got {err:?}"
    );
}

#[test]
fn big_with_high_zero_bytes_still_converts() {
    let mut digits = vec![1u8, 2, 3];
    digits.extend(std::iter::repeat_n(0u8, 20));
    let value = to_value(&Term::Big {
        sign: false,
        digits,
    })
    .expect("only three significant bytes");
    assert_eq!(value, json!(0x0003_0201));
}

#[test]
fn negative_big_beyond_i64_converts_to_a_string() {
    let value = to_value(&Term::Big {
        sign: true,
        digits: vec![0xff; 8],
    })
    .expect("fits in eight bytes");
    assert_eq!(value, json!("-18446744073709551615"));
    let value = to_value(&Term::Big {
        sign: true,
        digits: 0x8000_0000_0000_0000u64.to_le_bytes().to_vec(),
    })
    .expect("i64::MIN");
    assert_eq!(value, json!(i64::MIN));
}

#[test]
fn decode_value_refuses_trailing_bytes() {
    let err = decode_value(&[131, 97, 42, 0xff]).expect_err("one byte after the term");
    match err {
        DecodeValueError::Decode(DecodeError::TrailingBytes { trailing, offset }) => {
            assert_eq!(trailing, 1);
            assert_eq!(offset, 3);
        }
        other => panic!("expected TrailingBytes, got {other:?}"),
    }
}

fn map_with_duplicate_op() -> Vec<u8> {
    let mut buf = vec![131u8, 116, 0, 0, 0, 2];
    for op in [1u8, 2] {
        buf.extend_from_slice(&[109, 0, 0, 0, 2, b'o', b'p', 97, op]);
    }
    buf
}

#[test]
fn duplicate_map_keys_are_refused() {
    let err = decode_value(&map_with_duplicate_op()).expect_err("op twice");
    assert_eq!(err.kind_str(), "duplicate_map_key");
    let (term, _) = decode(&map_with_duplicate_op()).expect("term level keeps both entries");
    let err = to_value(&term).expect_err("op twice");
    assert!(matches!(err, ConvertError::DuplicateMapKey), "got {err:?}");
}

#[test]
fn atom_and_binary_spelling_of_one_key_are_duplicates() {
    let mut buf = vec![131u8, 116, 0, 0, 0, 2];
    buf.extend_from_slice(&[119, 1, b'd', 97, 1]);
    buf.extend_from_slice(&[109, 0, 0, 0, 1, b'd', 97, 2]);
    let err = decode_value(&buf).expect_err("d twice");
    assert_eq!(err.kind_str(), "duplicate_map_key");
}

fn nested_tuples(depth: usize) -> Vec<u8> {
    let mut buf = vec![131u8];
    for _ in 0..depth {
        buf.extend_from_slice(&[104, 1]);
    }
    buf.extend_from_slice(&[97, 0]);
    buf
}

#[test]
fn max_depth_cannot_be_raised_past_the_hard_limit() {
    assert_eq!(
        DecodeConfig::default().with_max_depth(u32::MAX).max_depth,
        MAX_DEPTH_LIMIT
    );
    let cfg = DecodeConfig {
        big_digit_ceiling: 8,
        max_depth: u32::MAX,
    };
    let err = decode_with(&nested_tuples(200_000), &cfg)
        .expect_err("a raw config must not reopen unbounded recursion");
    assert!(
        matches!(err, DecodeError::MaxDepthExceeded { ceiling, .. } if ceiling == MAX_DEPTH_LIMIT),
        "got {err:?}"
    );
}

fn samples() -> Vec<Value> {
    vec![
        json!(null),
        json!(true),
        json!(-1),
        json!(255),
        json!(70_000),
        json!(1_234_567_890_123_456_789_u64),
        json!(-9_000_000_000_i64),
        json!(1.5),
        json!("héllo"),
        json!([]),
        json!([1, [2, [3, {}]], "x"]),
        json!({"op": 2, "d": {"token": "t", "properties": {"os": "linux"}, "intents": 513}}),
    ]
}

#[test]
fn decode_value_matches_decode_then_to_value() {
    for v in samples() {
        let bytes = encode_value(&v).expect("encode");
        let direct = decode_value(&bytes).expect("decode_value");
        let (term, _) = decode(&bytes).expect("decode");
        assert_eq!(direct, to_value(&term).expect("to_value"), "for {v}");
        assert_eq!(direct, v);
    }
}

#[test]
fn decode_value_reads_string_ext_atoms_and_tuples() {
    let bytes = [
        131u8, 104, 3, 107, 0, 2, 7, 8, 115, 3, b'n', b'i', b'l', 100, 0, 2, b'o', b'k',
    ];
    assert_eq!(
        decode_value(&bytes).expect("decode"),
        json!([[7, 8], null, "ok"])
    );
}
