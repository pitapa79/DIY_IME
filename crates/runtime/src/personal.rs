//! 個人辞書のシステムノード（#418）。
//!
//! 「個人辞書の照会」(`personal.lookup`)：読み（Text）を受け取り、利用者がエディタで登録した
//! その読みの表記を Choice で返す（score なし、登録の古い順）。保存先は信頼側の Host だけが持ち、
//! 照会はメモリー上の写しだけを読む。登録・編集・削除はエディタの接続からだけ行う。
use serde::Deserialize;
use serde_json::{Value, json};

use crate::node::{CoreError, InputPort, NodeDefinition, Port, RootConstraint};

pub const PERSONAL_LOOKUP_KIND: &str = "personal.lookup";
/// 入力：読み（Text）。
pub const PERSONAL_LOOKUP_READING_PORT: &str = "reading";
/// 出力：登録済みの表記（Choice、各選択肢は Text で score なし）。
pub const PERSONAL_LOOKUP_OUT_PORT: &str = "out";
/// 設定を省いたときの個人辞書の名前。
pub const DEFAULT_DICTIONARY: &str = "個人";

pub fn is_personal_kind(kind: &str) -> bool {
    kind == PERSONAL_LOOKUP_KIND
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DictionaryConfig {
    dictionary: String,
}

/// 設定 `{"dictionary": "<名前>"}` を検査して名前を返す。名前の規則は学習先と同じ。
pub fn personal_dictionary(config: &Value) -> Result<String, CoreError> {
    let config: DictionaryConfig = serde_json::from_value(config.clone()).map_err(|_| {
        CoreError::new(
            "invalid-config",
            "personal dictionary config must be {\"dictionary\": name}",
        )
    })?;
    if !crate::learning::valid_target(&config.dictionary) {
        return Err(CoreError::new(
            "invalid-config",
            "personal dictionary name must be 1-64 characters without surrounding spaces or controls",
        ));
    }
    Ok(config.dictionary)
}

pub fn personal_lookup_definition() -> NodeDefinition {
    let mut definition = NodeDefinition::new(
        PERSONAL_LOOKUP_KIND,
        1,
        vec![InputPort::required(
            Port::packet(PERSONAL_LOOKUP_READING_PORT).with_root(RootConstraint::Text),
        )],
        vec![
            Port::packet(PERSONAL_LOOKUP_OUT_PORT)
                .with_language("ja")
                .with_root(RootConstraint::Choice),
        ],
    );
    definition.config_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["dictionary"],
        "properties": {"dictionary": {
            "type": "string",
            "minLength": 1,
            "maxLength": crate::learning::MAX_TARGET_CHARS
        }}
    });
    definition.default_config = json!({"dictionary": DEFAULT_DICTIONARY});
    definition
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictionary_names_are_checked() {
        assert_eq!(
            personal_dictionary(&personal_lookup_definition().default_config).unwrap(),
            DEFAULT_DICTIONARY
        );
        assert_eq!(
            personal_dictionary(&json!({"dictionary": "仕事 2"})).unwrap(),
            "仕事 2"
        );
        for bad in [
            json!({}),
            json!({"dictionary": ""}),
            json!({"dictionary": "a "}),
            json!({"dictionary": "a\tb"}),
            json!({"dictionary": "x".repeat(65)}),
            json!({"dictionary": "a", "target": "b"}),
            json!({"target": "a"}),
        ] {
            assert!(personal_dictionary(&bad).is_err(), "{bad}");
        }
    }
}
