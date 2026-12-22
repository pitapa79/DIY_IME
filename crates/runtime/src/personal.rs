//! 個人辞書のシステムノード（#418）。
//!
//! 「個人辞書の照会」(`personal.lookup`)：読み（Text）を受け取り、利用者がエディタで登録した
//! その読みの表記を Choice で返す（score なし、登録の古い順）。保存先は信頼側の Host だけが持ち、
//! 照会はメモリー上の写しだけを読む。登録・編集・削除はエディタの接続からだけ行う。
//!
//! 「個人辞書の調整」(`personal.adjust`、#419)：今の候補と読みを受け取り、その候補のうち
//! 利用者が重みを付けた表記（`weights`、score が重み）と「出さない」にした表記（`suppressed`）を
//! Choice で返す。適用は後段の並べ替えノード（experimental.learning-rerank）の役目で、
//! 本体はスコアの尺度を決めない。照会の許可は `personal.lookup` と同じ「個人辞書を読む」。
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

pub const PERSONAL_ADJUST_KIND: &str = "personal.adjust";
/// 入力：今の候補（何でもよい。Text の表記だけを見る）。
pub const PERSONAL_ADJUST_CANDIDATES_PORT: &str = "candidates";
/// 入力：読み（Text）。
pub const PERSONAL_ADJUST_READING_PORT: &str = "reading";
/// 出力：重みのある表記（Choice、score が重み、0 は出さない）。
pub const PERSONAL_ADJUST_WEIGHTS_PORT: &str = "weights";
/// 出力：出さない表記（Choice、score なし）。
pub const PERSONAL_ADJUST_SUPPRESSED_PORT: &str = "suppressed";
/// 重みの範囲（両端を含む）。
pub const MIN_WEIGHT: i32 = -1000;
pub const MAX_WEIGHT: i32 = 1000;

/// 個人辞書を読むシステムノード（照会・調整）。許可「個人辞書を読む」の対象。
pub fn is_personal_kind(kind: &str) -> bool {
    kind == PERSONAL_LOOKUP_KIND || kind == PERSONAL_ADJUST_KIND
}

/// 個人辞書を読むノードなら、その辞書の名前（照会・調整、#425 の探索用の補正）。
/// 読まないノード（補正で個人辞書を指定しないものを含む）は `None`。`config` がなければ既定の設定。
pub fn read_dictionary(kind: &str, config: Option<&Value>) -> Option<Result<String, CoreError>> {
    if is_personal_kind(kind) {
        let default = json!({"dictionary": DEFAULT_DICTIONARY});
        return Some(personal_dictionary(config.unwrap_or(&default)));
    }
    if kind == crate::bias::SEARCH_BIAS_KIND {
        let default = crate::bias::search_bias_definition().default_config;
        return match crate::bias::bias_sources(config.unwrap_or(&default)) {
            Ok(sources) => sources.dictionary.map(Ok),
            Err(error) => Some(Err(error)),
        };
    }
    None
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

fn dictionary_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["dictionary"],
        "properties": {"dictionary": {
            "type": "string",
            "minLength": 1,
            "maxLength": crate::learning::MAX_TARGET_CHARS
        }}
    })
}

pub fn personal_adjust_definition() -> NodeDefinition {
    let choice = |id| {
        Port::packet(id)
            .with_language("ja")
            .with_root(RootConstraint::Choice)
    };
    let mut definition = NodeDefinition::new(
        PERSONAL_ADJUST_KIND,
        1,
        vec![
            InputPort::required(Port::packet(PERSONAL_ADJUST_CANDIDATES_PORT)),
            InputPort::required(
                Port::packet(PERSONAL_ADJUST_READING_PORT).with_root(RootConstraint::Text),
            ),
        ],
        vec![
            choice(PERSONAL_ADJUST_WEIGHTS_PORT),
            choice(PERSONAL_ADJUST_SUPPRESSED_PORT),
        ],
    );
    definition.config_schema = dictionary_schema();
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

    #[test]
    fn adjust_reads_the_same_dictionary_config_as_lookup() {
        let adjust = personal_adjust_definition();
        let lookup = personal_lookup_definition();
        assert_eq!(adjust.config_schema, lookup.config_schema);
        assert_eq!(adjust.default_config, lookup.default_config);
        assert!(is_personal_kind(PERSONAL_ADJUST_KIND));
        assert!(is_personal_kind(PERSONAL_LOOKUP_KIND));
        assert!(!is_personal_kind("learn.lookup"));
    }
}
