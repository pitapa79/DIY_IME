//! 手書きの `WireValue` 読み取りを、従来の派生実装（内部タグ付きenum）と比べる。
use super::*;

/// 従来の出力値と Packet の派生実装。受け付ける値と拒む値、読み取った値を比べる参照。
#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "camelCase", deny_unknown_fields)]
enum OldWire {
    Data { packet: OldPacket },
    NoOutput {},
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct OldPacket {
    version: u32,
    root: OldCandidate,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
enum OldCandidate {
    Text {
        text: String,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "non_null"
        )]
        meta: Option<crate::TextMeta>,
    },
    Sequence {
        items: Vec<OldCandidate>,
    },
    Choice {
        options: Vec<OldOption>,
    },
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct OldOption {
    value: OldCandidate,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null"
    )]
    score: Option<f64>,
}

fn non_null<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    match Option::<T>::deserialize(deserializer)? {
        Some(value) => Ok(Some(value)),
        None => Err(de::Error::custom("explicit null")),
    }
}

fn from_text<T: serde::de::DeserializeOwned + Serialize>(text: &str) -> Option<Value> {
    serde_json::from_str::<T>(text)
        .ok()
        .map(|value| serde_json::to_value(value).unwrap())
}

fn from_value<T: serde::de::DeserializeOwned + Serialize>(text: &str) -> Option<Option<Value>> {
    let value = serde_json::from_str::<Value>(text).ok()?;
    Some(
        serde_json::from_value::<T>(value)
            .ok()
            .map(|value| serde_json::to_value(value).unwrap()),
    )
}

fn wire_values() -> Vec<String> {
    let states = [
        "\"data\"",
        "\"noOutput\"",
        "\"Data\"",
        "\"nooutput\"",
        "0",
        "1",
        "2",
        "null",
        "true",
    ];
    let roots = [
        "{\"type\":\"text\",\"text\":\"漢字\"}",
        "{\"type\":\"text\",\"text\":\"a\",\"meta\":{\"reading\":\"かんじ\",\"sourceSpan\":[0,2]}}",
        "{\"type\":\"text\",\"text\":\"a\",\"meta\":null}",
        "{\"type\":\"text\",\"text\":\"a\",\"meta\":{\"reading\":null}}",
        "{\"type\":\"text\",\"text\":\"a\",\"x\":1}",
        "{\"type\":0,\"text\":\"a\"}",
        "{\"type\":1,\"items\":[]}",
        "{\"type\":2,\"options\":[]}",
        "{\"type\":\"sequence\",\"items\":[{\"type\":\"text\",\"text\":\"a\"},{\"type\":1,\"items\":[]}]}",
        "{\"type\":\"choice\",\"options\":[{\"value\":{\"type\":\"text\",\"text\":\"a\"},\"score\":1.5},{\"value\":{\"type\":0,\"text\":\"b\"}}]}",
        "{\"type\":\"choice\",\"options\":[{\"value\":{\"type\":\"text\",\"text\":\"a\"},\"score\":null}]}",
        "{\"type\":\"choice\",\"options\":[[{\"type\":\"text\",\"text\":\"a\"},2]]}",
        "{\"text\":\"a\"}",
        "[\"text\",\"a\"]",
        "{\"type\":\"text\"}",
        "{\"type\":\"other\",\"text\":\"a\"}",
        "null",
    ];
    let packets: Vec<String> = roots
        .iter()
        .flat_map(|root| {
            [
                format!("{{\"version\":1,\"root\":{root}}}"),
                format!("{{\"root\":{root},\"version\":1}}"),
                format!("[1,{root}]"),
            ]
        })
        .chain([
            "{\"version\":1}".to_string(),
            "{\"version\":1,\"root\":{\"type\":\"text\",\"text\":\"a\"},\"x\":0}".to_string(),
            "{\"version\":-1,\"root\":{\"type\":\"text\",\"text\":\"a\"}}".to_string(),
            "null".to_string(),
        ])
        .collect();
    let mut values = Vec::new();
    for state in states {
        values.push(format!("{{\"state\":{state}}}"));
        values.push(format!("{{\"state\":{state},\"other\":1}}"));
        values.push(format!("[{state}]"));
        for packet in &packets {
            values.push(format!("{{\"state\":{state},\"packet\":{packet}}}"));
            values.push(format!("{{\"packet\":{packet},\"state\":{state}}}"));
            values.push(format!("[{state},{packet}]"));
            values.push(format!("[{state},{packet},1]"));
        }
    }
    for packet in &packets[..6] {
        values.push(format!("{{\"packet\":{packet}}}"));
        values.push(format!(
            "{{\"state\":\"data\",\"packet\":{packet},\"packet\":{packet}}}"
        ));
    }
    values.extend(
        [
            "{}",
            "[]",
            "null",
            "\"data\"",
            "{\"state\":\"data\",\"state\":\"data\"}",
        ]
        .map(String::from),
    );
    values
}

#[test]
fn hand_written_reader_accepts_exactly_what_the_derived_reader_accepts() {
    let values = wire_values();
    let mut accepted = 0;
    for value in &values {
        let old = from_text::<OldWire>(value);
        accepted += usize::from(old.is_some());
        assert_eq!(from_text::<WireValue>(value), old, "from bytes: {value}");
        assert_eq!(
            from_value::<WireValue>(value),
            from_value::<OldWire>(value),
            "from Value: {value}"
        );
        // 出力ポートの表の中で読む経路（`outputs` と `retained_outputs`）も比べる。
        let map = format!("{{\"out\":{value}}}");
        let new_map = serde_json::from_str::<UniqueOutputs>(&map)
            .ok()
            .map(|outputs| serde_json::to_value(outputs.0).unwrap());
        let old_map = serde_json::from_str::<BTreeMap<String, OldWire>>(&map)
            .ok()
            .map(|outputs| serde_json::to_value(outputs).unwrap());
        assert_eq!(new_map, old_map, "output map: {value}");
    }
    // 受理側と拒否側の両方を十分に含むことを確かめる。
    assert!(
        accepted > 50 && values.len() - accepted > 1000,
        "{accepted}/{}",
        values.len()
    );
}

#[test]
fn borrowed_input_values_are_written_like_owned_ones() {
    let packets = [
        r#"{"version":1,"root":{"type":"text","text":"漢字","meta":{"reading":"かんじ","sourceSpan":[0,2]}}}"#,
        r#"{"version":1,"root":{"type":"choice","options":[{"value":{"type":"text","text":"a"},"score":1.5},{"value":{"type":"sequence","items":[]}}]}}"#,
    ];
    for text in packets {
        let packet = Packet::from_json(text).unwrap();
        assert_eq!(
            serde_json::to_value(WireRef::Data { packet: &packet }).unwrap(),
            serde_json::to_value(WireValue::Data {
                packet: packet.clone()
            })
            .unwrap()
        );
    }
    assert_eq!(
        serde_json::to_value(WireRef::NoOutput {}).unwrap(),
        serde_json::to_value(WireValue::NoOutput {}).unwrap()
    );
}
