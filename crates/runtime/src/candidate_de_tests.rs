//! 直接読む実装が、以前の派生実装と同じ入力を受理・拒否し、同じ値を返すことの確認。

use serde::Deserialize;

use crate::{Candidate, ChoiceOption, Packet, TextMeta};

/// 以前の派生実装そのもの。
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
enum Derived {
    Text {
        text: String,
        #[serde(default, deserialize_with = "crate::json::optional_non_null")]
        meta: Option<TextMeta>,
    },
    Sequence {
        items: Vec<Derived>,
    },
    Choice {
        options: Vec<DerivedOption>,
    },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DerivedOption {
    value: Derived,
    #[serde(default, deserialize_with = "crate::json::optional_non_null")]
    score: Option<f64>,
}

fn convert(derived: Derived) -> Candidate {
    match derived {
        Derived::Text { text, meta } => Candidate::Text { text, meta },
        Derived::Sequence { items } => Candidate::Sequence {
            items: items.into_iter().map(convert).collect(),
        },
        Derived::Choice { options } => Candidate::Choice {
            options: options
                .into_iter()
                .map(|option| ChoiceOption {
                    value: convert(option.value),
                    score: option.score,
                })
                .collect(),
        },
    }
}

fn assert_same(json: &str) -> bool {
    let old = serde_json::from_str::<Derived>(json).map(convert);
    let new = serde_json::from_str::<Candidate>(json);
    match (&old, &new) {
        (Ok(old), Ok(new)) => assert_eq!(old, new, "{json}"),
        (Err(_), Err(_)) => {}
        _ => panic!("{json}\nold: {old:?}\nnew: {new:?}"),
    }
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(json) {
        let old = serde_json::from_value::<Derived>(value.clone()).map(convert);
        let new = serde_json::from_value::<Candidate>(value);
        match (&old, &new) {
            (Ok(old), Ok(new)) => assert_eq!(old, new, "value {json}"),
            (Err(_), Err(_)) => {}
            _ => panic!("value {json}\nold: {old:?}\nnew: {new:?}"),
        }
    }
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
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn scalar(rng: &mut Rng) -> String {
    match rng.below(12) {
        0 => "null".into(),
        1 => "true".into(),
        2 => "-3".into(),
        3 => "7".into(),
        4 => "1.5".into(),
        5 => "\"\"".into(),
        6 => "\"あ\\u3044\"".into(),
        7 => "[]".into(),
        8 => "{}".into(),
        9 => "[0, 2]".into(),
        10 => "1e400".into(),
        _ => "\"x\"".into(),
    }
}

fn tag(rng: &mut Rng, kind: u64) -> String {
    match rng.below(14) {
        0 => scalar(rng),
        1 => format!("{kind}"),
        2 => "\"Text\"".into(),
        3 => "\"\\u0074ext\"".into(),
        _ => ["\"text\"", "\"sequence\"", "\"choice\""][kind as usize].into(),
    }
}

fn meta(rng: &mut Rng) -> String {
    match rng.below(10) {
        0 => scalar(rng),
        1 => "[\"よみ\", [1, 3]]".into(),
        2 => "[\"よみ\"]".into(),
        3 => "{\"reading\": null}".into(),
        4 => "{\"source_span\": [0, 1]}".into(),
        5 => "{\"sourceSpan\": [0, 1, 2]}".into(),
        6 => "{\"reading\": \"よみ\", \"reading\": \"x\"}".into(),
        _ => "{\"reading\": \"よみ\", \"sourceSpan\": [0, 2]}".into(),
    }
}

fn option(rng: &mut Rng, depth: u32) -> String {
    match rng.below(12) {
        0 => scalar(rng),
        1 => format!("[{}, 2.5]", candidate(rng, depth + 1)),
        2 => format!(
            "{{\"value\": {}, \"score\": null}}",
            candidate(rng, depth + 1)
        ),
        3 => format!("{{\"value\": {}, \"extra\": 1}}", candidate(rng, depth + 1)),
        4 => format!(
            "{{\"score\": -1, \"value\": {}}}",
            candidate(rng, depth + 1)
        ),
        _ => format!(
            "{{\"value\": {}, \"score\": {}}}",
            candidate(rng, depth + 1),
            rng.below(9)
        ),
    }
}

fn list(rng: &mut Rng, depth: u32, item: fn(&mut Rng, u32) -> String) -> String {
    if rng.below(12) == 0 {
        return scalar(rng);
    }
    let count = if depth > 3 { 0 } else { rng.below(4) };
    let items: Vec<String> = (0..count).map(|_| item(rng, depth)).collect();
    format!("[{}]", items.join(", "))
}

fn value_for(rng: &mut Rng, key: &str, depth: u32) -> String {
    match key {
        "type" => {
            let kind = rng.below(3);
            tag(rng, kind)
        }
        "text" => match rng.below(6) {
            0 => scalar(rng),
            _ => "\"か\\\"な\"".into(),
        },
        "meta" => meta(rng),
        "items" => list(rng, depth, candidate),
        "options" => list(rng, depth, option),
        _ => scalar(rng),
    }
}

fn candidate(rng: &mut Rng, depth: u32) -> String {
    if depth > 5 || rng.below(25) == 0 {
        return scalar(rng);
    }
    let kind = rng.below(3);
    let keys: &[&str] = match kind {
        0 => &["text", "meta"],
        1 => &["items"],
        _ => &["options"],
    };
    if rng.below(5) == 0 {
        // 先頭をタグとする配列形式。
        let mut parts = vec![tag(rng, kind)];
        let take = match rng.below(6) {
            0 => 0,
            1 => keys.len() + 1,
            _ => keys.len().min(1 + rng.below(keys.len() as u64) as usize),
        };
        for index in 0..take {
            let key = keys.get(index).copied().unwrap_or("other");
            parts.push(value_for(rng, key, depth));
        }
        if rng.below(10) == 0 {
            parts.truncate(rng.below(parts.len() as u64 + 1) as usize);
        }
        return format!("[{}]", parts.join(", "));
    }
    let mut fields = vec![("type", tag(rng, kind))];
    for key in keys {
        if *key == "meta" && rng.below(2) == 0 {
            continue;
        }
        fields.push((key, value_for(rng, key, depth)));
    }
    for _ in 0..rng.below(3) {
        match rng.below(10) {
            0 => fields.retain(|_| rng.below(4) != 0),
            1 | 2 => {
                let key = ["type", "text", "meta", "items", "options", "value", "x"]
                    [rng.below(7) as usize];
                fields.push((key, value_for(rng, key, depth)));
            }
            3 => {
                if let Some(field) = fields.first().cloned() {
                    fields.push(field);
                }
            }
            _ => {}
        }
    }
    // フィールドの順序を入れ替え、タグが後ろに来る場合も試します。
    for index in (1..fields.len()).rev() {
        let other = rng.below(index as u64 + 1) as usize;
        fields.swap(index, other);
    }
    let body: Vec<String> = fields
        .iter()
        .map(|(key, value)| format!("\"{key}\": {value}"))
        .collect();
    format!("{{{}}}", body.join(", "))
}

#[test]
fn random_inputs_are_accepted_and_rejected_like_the_derived_implementation() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut accepted = 0;
    let total = 30_000;
    for _ in 0..total {
        let json = candidate(&mut rng, 0);
        accepted += usize::from(assert_same(&json));
    }
    assert!(accepted > total / 10, "accepted {accepted}");
    assert!(accepted < total * 9 / 10, "accepted {accepted}");
}

#[test]
fn fixed_inputs_are_accepted_and_rejected_like_the_derived_implementation() {
    let cases = [
        r#"{"type":"text","text":"a"}"#,
        r#"{"text":"a","type":"text"}"#,
        r#"{"type":"text","text":"a","meta":{"reading":"r","sourceSpan":[0,1]}}"#,
        r#"{"type":"text","text":"a","meta":null}"#,
        r#"{"type":"text","text":"a","meta":{}}"#,
        r#"{"type":"text"}"#,
        r#"{"text":"a"}"#,
        r#"{"type":"text","type":"text","text":"a"}"#,
        r#"{"type":"text","text":"a","text":"b"}"#,
        r#"{"type":"text","text":"a","items":[]}"#,
        r#"{"type":"sequence","items":[]}"#,
        r#"{"type":"sequence","items":[],"meta":null}"#,
        r#"{"type":"choice","options":[]}"#,
        r#"{"type":"choice","options":[{"value":{"type":"text","text":"a"}}]}"#,
        r#"{"type":"choice","options":[{"value":{"type":"text","text":"a"},"score":null}]}"#,
        r#"{"type":"choice","options":[{"value":{"type":"text","text":"a"},"score":3}]}"#,
        r#"{"type":"choice","options":[[{"type":"text","text":"a"},3]]}"#,
        r#"{"type":0,"text":"a"}"#,
        r#"{"type":"Text","text":"a"}"#,
        r#"{"type":null,"text":"a"}"#,
        r#"{"t\u0079pe":"text","text":"a"}"#,
        r#"["text","a"]"#,
        r#"["text","a",{"reading":"r"}]"#,
        r#"["text","a",null]"#,
        r#"["text","a",{},1]"#,
        r#"["text"]"#,
        r#"[]"#,
        r#"["sequence",[]]"#,
        r#"["sequence",[],1]"#,
        r#"["choice",[]]"#,
        r#"[0,"a"]"#,
        r#""text""#,
        r#"null"#,
        r#"{}"#,
    ];
    for json in cases {
        assert_same(json);
    }
}

#[test]
fn deep_nesting_is_limited_like_the_derived_implementation() {
    for depth in [1, 30, 60, 62, 63, 64, 65, 100, 200] {
        let mut json = String::from(r#"{"type":"text","text":"a"}"#);
        for level in 0..depth {
            json = if level % 2 == 0 {
                format!(r#"{{"type":"sequence","items":[{json}]}}"#)
            } else {
                format!(r#"{{"type":"choice","options":[{{"value":{json}}}]}}"#)
            };
        }
        assert_same(&json);
        let packet = format!(r#"{{"version":1,"root":{json}}}"#);
        assert_eq!(
            Packet::from_json(&packet).is_ok(),
            depth < crate::MAX_JSON_CANDIDATE_DEPTH,
            "depth {depth}"
        );
    }
}
