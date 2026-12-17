#![allow(
    unsafe_code,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss
)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::fmt::Write;

use serde_json::{Map, Number, Value, json};
use ug_erlpack::{Term, decode, encode_value_into, json_to_etf, json_to_etf_into};

thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    static ALLOCS: Cell<usize> = const { Cell::new(0) };
}

struct CountingAllocator;

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.try_with(Cell::get).unwrap_or(false) {
            ALLOCS.with(|c| c.set(c.get() + 1));
        }
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if COUNTING.try_with(Cell::get).unwrap_or(false) {
            ALLOCS.with(|c| c.set(c.get() + 1));
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

// today's path: parse into a value, then encode the value
fn through_value(json: &[u8]) -> Vec<u8> {
    let value: Value = serde_json::from_slice(json).expect("valid json");
    let mut out = Vec::new();
    encode_value_into(&value, &mut out).expect("encodes");
    out
}

fn assert_same_bytes(json: &[u8]) {
    let streamed = json_to_etf(json).expect("transcodes");
    assert_eq!(
        streamed,
        through_value(json),
        "transcode differs from encode_value for {}",
        String::from_utf8_lossy(json)
    );
}

fn framed(inner: &[u8]) -> Term {
    let mut bytes = vec![131];
    bytes.extend_from_slice(inner);
    let (term, used) = decode(&bytes).expect("decodes");
    assert_eq!(used, bytes.len(), "no trailing bytes");
    term
}

// maps compared as sets of entries: erlang maps and the client's objects have no order
fn canonical(term: Term) -> Term {
    match term {
        Term::Map(entries) => {
            let mut entries: Vec<(Term, Term)> = entries
                .into_iter()
                .map(|(k, v)| (canonical(k), canonical(v)))
                .collect();
            entries.sort_by(|a, b| format!("{:?}", a.0).cmp(&format!("{:?}", b.0)));
            Term::Map(entries)
        }
        Term::List(items) => Term::List(items.into_iter().map(canonical).collect()),
        Term::Tuple(items) => Term::Tuple(items.into_iter().map(canonical).collect()),
        other => other,
    }
}

#[test]
fn numbers_take_the_tags_of_encode_value_at_every_boundary() {
    let cases = [
        "0",
        "1",
        "255",
        "256",
        "-1",
        "-255",
        "-256",
        "2147483647",
        "2147483648",
        "-2147483648",
        "-2147483649",
        "4294967295",
        "4294967296",
        "9007199254740993",
        "9223372036854775807",
        "9223372036854775808",
        "18446744073709551615",
        "-9223372036854775808",
        "18446744073709551616",
        "1.0",
        "-0.0",
        "-0",
        "0.5",
        "1e3",
        "1E-7",
        "123456789.123456789",
        "1.7976931348623157e308",
        "5e-324",
        "1e19",
        "-1e19",
    ];
    for case in cases {
        assert_same_bytes(case.as_bytes());
    }
}

#[test]
fn snowflakes_stay_binaries_and_numeric_ids_stay_big_integers() {
    let json = br#"{"id":"1285515828145422338","n":1285515828145422338}"#;
    assert_same_bytes(json);
    let term = framed(&json_to_etf(json).expect("transcodes"));
    let Term::Map(entries) = term else {
        panic!("map")
    };
    assert_eq!(entries[0].1, Term::Binary(b"1285515828145422338".to_vec()));
    assert!(matches!(entries[1].1, Term::Big { sign: false, .. }));
}

#[test]
fn null_true_false_are_atoms_and_absent_keys_stay_absent() {
    let json = br#"{"a":null,"b":true,"c":false}"#;
    assert_same_bytes(json);
    let term = framed(&json_to_etf(json).expect("transcodes"));
    assert_eq!(
        term,
        Term::Map(vec![
            (Term::Binary(b"a".to_vec()), Term::Atom("nil".into())),
            (Term::Binary(b"b".to_vec()), Term::Atom("true".into())),
            (Term::Binary(b"c".to_vec()), Term::Atom("false".into())),
        ])
    );
}

#[test]
fn empty_containers_strings_with_escapes_and_whitespace() {
    for json in [
        "[]",
        "{}",
        "[[]]",
        "{\"a\":{}}",
        "[{},[],null]",
        "\"\"",
        "\"a\\\"b\\\\c\\n\\u00e9\\ud83d\\ude00\"",
        " { \"\\u0041\" : \"x\" , \"k\" : [ 1 , 2 ] } ",
        "\"日本語\"",
        "[1,[2,[3,[4,[5]]]]]",
    ] {
        assert_same_bytes(json.as_bytes());
    }
}

#[test]
fn key_order_of_the_text_is_kept_and_terms_match_the_value_path() {
    let json = br#"{"z":1,"a":{"y":[1,{"q":2,"b":3}],"c":null},"m":"x"}"#;
    let streamed = framed(&json_to_etf(json).expect("transcodes"));
    let Term::Map(entries) = &streamed else {
        panic!("map")
    };
    assert_eq!(entries[0].0, Term::Binary(b"z".to_vec()));
    assert_eq!(canonical(streamed), canonical(framed(&through_value(json))));
}

#[test]
fn a_repeated_key_gives_one_entry_with_the_last_value_in_the_first_place() {
    assert_same_bytes(br#"{"a":1,"a":2}"#);
    let json = br#"{"a":1,"b":{"x":[1,2],"y":0,"x":{"q":"long value"}},"c":null,"a":"last","b":7,"b":8}"#;
    let streamed = framed(&json_to_etf(json).expect("transcodes"));
    let Term::Map(entries) = &streamed else {
        panic!("map")
    };
    let keys: Vec<_> = entries.iter().map(|(key, _)| key.clone()).collect();
    assert_eq!(
        keys,
        vec![
            Term::Binary(b"a".to_vec()),
            Term::Binary(b"b".to_vec()),
            Term::Binary(b"c".to_vec())
        ]
    );
    assert_eq!(canonical(streamed), canonical(framed(&through_value(json))));
}

#[test]
fn a_map_past_the_inline_key_slots_still_keeps_one_entry_per_key() {
    let mut text = String::from("{");
    for i in 0..80 {
        write!(text, "\"k{i}\":{i},").expect("write");
    }
    for i in (0..80).step_by(7) {
        write!(text, "\"k{i}\":\"again {i}\",").expect("write");
    }
    text.push_str("\"k79\":[1,{\"z\":1,\"z\":2}]}");
    let streamed = framed(&json_to_etf(text.as_bytes()).expect("transcodes"));
    let Term::Map(entries) = &streamed else {
        panic!("map")
    };
    assert_eq!(entries.len(), 80);
    assert_eq!(canonical(streamed), canonical(framed(&through_value(text.as_bytes()))));
}

#[test]
fn invalid_or_trailing_input_is_an_error() {
    for bad in [
        "",
        "{",
        "[1,]",
        "{\"a\"}",
        "1 2",
        "nul",
        "{\"a\":1}x",
        "\"\\q\"",
        "1e400",
    ] {
        assert!(json_to_etf(bad.as_bytes()).is_err(), "accepted {bad:?}");
    }
}

#[test]
fn appends_to_the_buffer_it_is_given() {
    let mut out = vec![1, 2, 3];
    json_to_etf_into(b"[1]", &mut out).expect("transcodes");
    assert_eq!(&out[..3], &[1, 2, 3]);
    assert_eq!(framed(&out[3..]), Term::List(vec![Term::Integer(1)]));
}

#[test]
fn an_escape_free_body_transcodes_without_allocating() {
    let json = serde_json::to_vec(&json!({
        "id": "1285515828145422338", "content": "hello there", "mentions": [], "tts": false,
        "author": {"id": "1", "username": "a", "avatar": null}, "nonce": 12345, "flags": 0,
        "embeds": [{"type": "rich", "fields": [{"name": "n", "value": "v"}]}], "x": 1.5
    }))
    .expect("serializes");
    let mut out = Vec::with_capacity(json.len() * 2);
    COUNTING.with(|c| c.set(true));
    ALLOCS.with(|c| c.set(0));
    let result = json_to_etf_into(&json, &mut out);
    COUNTING.with(|c| c.set(false));
    result.expect("transcodes");
    assert_eq!(ALLOCS.with(Cell::get), 0, "allocations in one transcode");
    assert_eq!(out, through_value(&json));
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

const EDGES: [i64; 14] = [
    0,
    1,
    255,
    256,
    -1,
    -256,
    i32::MAX as i64,
    i32::MAX as i64 + 1,
    i32::MIN as i64,
    i32::MIN as i64 - 1,
    i64::MAX,
    i64::MIN,
    1 << 53,
    -(1 << 53),
];

fn random_string(rng: &mut Rng) -> String {
    let alphabet = [
        'a', 'Z', '0', ' ', '"', '\\', '\n', '\t', '\u{1}', 'é', '日', '😀', '/', '\u{7f}',
    ];
    let len = rng.below(12);
    (0..len)
        .map(|_| alphabet[rng.below(alphabet.len() as u64) as usize])
        .collect()
}

fn random_number(rng: &mut Rng) -> Number {
    match rng.below(6) {
        0 => Number::from(EDGES[rng.below(EDGES.len() as u64) as usize]),
        1 => Number::from(rng.next()),
        2 => Number::from(rng.next() as i64),
        3 => Number::from(rng.below(300)),
        4 => Number::from_f64((rng.next() as i64) as f64 / 1e6).unwrap_or_else(|| Number::from(0)),
        _ => Number::from_f64(f64::from_bits(rng.next() >> 2)).unwrap_or_else(|| Number::from(7)),
    }
}

fn random_value(rng: &mut Rng, depth: u32) -> Value {
    let leaf = depth >= 5 || rng.below(3) == 0;
    match if leaf { rng.below(5) } else { 5 + rng.below(2) } {
        0 => Value::Null,
        1 => Value::Bool(rng.below(2) == 0),
        2 => Value::Number(random_number(rng)),
        3 | 4 => Value::String(random_string(rng)),
        5 => Value::Array(
            (0..rng.below(6))
                .map(|_| random_value(rng, depth + 1))
                .collect(),
        ),
        _ => {
            let mut map = Map::new();
            for _ in 0..rng.below(6) {
                map.insert(random_string(rng), random_value(rng, depth + 1));
            }
            Value::Object(map)
        }
    }
}

#[test]
fn random_json_transcodes_to_the_bytes_of_encode_value() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for case in 0..20_000 {
        let value = random_value(&mut rng, 0);
        let text = if case % 3 == 0 {
            serde_json::to_vec_pretty(&value)
        } else {
            serde_json::to_vec(&value)
        }
        .expect("serializes");
        assert_same_bytes(&text);
    }
}
