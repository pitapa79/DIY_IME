use super::check;
use serde::{
    Deserialize,
    de::{self, MapAccess, SeqAccess, Visitor},
};
use std::{collections::BTreeSet, fmt};

// The check before borrowed keys, kept to compare every generated document.
struct Reference;
impl<'de> Deserialize<'de> for Reference {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Unique;
        impl<'de> Visitor<'de> for Unique {
            type Value = Reference;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("unambiguous JSON")
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(Reference)
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(Reference)
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(Reference)
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(Reference)
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(Reference)
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(Reference)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<Reference>()?.is_some() {}
                Ok(Reference)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut keys = BTreeSet::new();
                while let Some(key) = map.next_key::<String>()? {
                    if !keys.insert(key) {
                        return Err(de::Error::custom("ambiguous JSON"));
                    }
                    map.next_value::<Reference>()?;
                }
                Ok(Reference)
            }
        }
        deserializer.deserialize_any(Unique)
    }
}

fn reference(bytes: &[u8]) -> serde_json::Result<()> {
    serde_json::from_slice::<Reference>(bytes).map(|_| ())
}

fn same(bytes: &[u8]) -> bool {
    let new = check(bytes);
    let old = reference(bytes);
    assert_eq!(
        new.as_ref().map_err(ToString::to_string),
        old.as_ref().map_err(ToString::to_string),
        "{}",
        String::from_utf8_lossy(bytes)
    );
    new.is_ok()
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

// Spellings of a few key texts, with and without escapes, so that equal keys
// can arrive written differently.
const KEYS: &[&[&str]] = &[
    &["a", "\\u0061"],
    &["b", "\\u0062"],
    &["\u{3042}", "\\u3042"],
    &["\u{1f600}", "\\ud83d\\ude00"],
    &["a\"b", "a\\u0022b"],
    &["", ""],
    &["type", "t\\u0079pe"],
];

fn key(rng: &mut Rng, out: &mut String, spread: usize) {
    if rng.below(3) == 0 {
        let spellings = KEYS[rng.below(KEYS.len())];
        out.push('"');
        out.push_str(spellings[rng.below(spellings.len())]);
        out.push('"');
    } else {
        out.push_str(&format!("\"k{}\"", rng.below(spread)));
    }
}

fn value(rng: &mut Rng, out: &mut String, depth: usize) {
    match if depth > 3 {
        rng.below(4)
    } else {
        rng.below(7)
    } {
        0 => out.push_str("null"),
        1 => out.push_str(&rng.below(1000).to_string()),
        2 => out.push_str("\"text\\n\""),
        3 => out.push_str("true"),
        4 | 5 => {
            let len = match rng.below(3) {
                0 => rng.below(4),
                1 => rng.below(20),
                _ => rng.below(60),
            };
            let spread = len * 4 + 1;
            out.push('{');
            for index in 0..len {
                if index > 0 {
                    out.push(',');
                }
                key(rng, out, spread);
                out.push(':');
                value(rng, out, depth + 1);
            }
            out.push('}');
        }
        _ => {
            out.push('[');
            for index in 0..rng.below(5) {
                if index > 0 {
                    out.push(',');
                }
                value(rng, out, depth + 1);
            }
            out.push(']');
        }
    }
}

#[test]
fn generated_documents_match_the_previous_check() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let (mut accepted, mut rejected) = (0, 0);
    for _ in 0..4000 {
        let mut text = String::new();
        value(&mut rng, &mut text, 0);
        if same(text.as_bytes()) {
            accepted += 1;
        } else {
            rejected += 1;
        }
    }
    assert!(accepted > 1000 && rejected > 500, "{accepted} {rejected}");
}

#[test]
fn duplicates_are_found_on_both_sides_of_the_list_limit() {
    for count in [1, 2, 15, 16, 17, 18, 40] {
        let mut keys: Vec<String> = (0..count).map(|index| format!("\"k{index}\":0")).collect();
        let unique = format!("{{{}}}", keys.join(","));
        assert!(same(unique.as_bytes()), "{unique}");
        for repeat in 0..count {
            keys.push(format!("\"k{repeat}\":1"));
            let text = format!("{{{}}}", keys.join(","));
            assert!(!same(text.as_bytes()), "{text}");
            keys.pop();
            keys.push(format!("\"\\u006b{repeat}\":1"));
            let text = format!("{{{}}}", keys.join(","));
            assert!(!same(text.as_bytes()), "{text}");
            keys.pop();
        }
    }
}

#[test]
fn malformed_and_escaped_input_matches_the_previous_check() {
    for text in [
        r#"{"a":1,"\u0061":2}"#,
        r#"{"\u0061":1,"a":2}"#,
        r#"{"a\u0000":1,"a":2}"#,
        r#"{"\ud800":1}"#,
        r#"{"a":1,}"#,
        r#"{"a" 1}"#,
        r#"{1:2}"#,
        r#"{"a":{"a":{"a":1}},"b":[{"a":1,"a":2}]}"#,
        "{\"a\":1} trailing",
        "",
        "[",
        "\"\\u0061\"",
    ] {
        same(text.as_bytes());
    }
    same(&[b'{', b'"', 0xff, b'"', b':', b'1', b'}']);
    let deep = format!("{}{}", "[".repeat(200), "]".repeat(200));
    same(deep.as_bytes());
}
