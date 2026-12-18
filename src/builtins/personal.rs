//! 個人辞書のシステムノード（#418）。定義は [`crate::personal`](diy_ime2_runtime::personal)。
//!
//! 保存先は信頼側の Host だけが持ち、[`PersonalBackend`] を通して照会する。
//! 保存先がない・読み込み中のときは空の Choice を返す（変換は止めない）。
use crate::{
    Candidate, ChoiceOption, Packet,
    node::{CoreError, Inputs, Node, NodeDefinition, OutputValue, Outputs, RunContext},
    personal::{
        PERSONAL_LOOKUP_OUT_PORT, PERSONAL_LOOKUP_READING_PORT, personal_dictionary,
        personal_lookup_definition,
    },
};
use serde_json::Value;
use std::sync::{Arc, OnceLock};

/// 1回の照会で返す表記の上限。
pub const MAX_PERSONAL_WORDS: usize = 256;

/// Host の個人辞書への照会。メモリー上の写しだけを読み、ディスクを待たない。
pub trait PersonalBackend: Send + Sync {
    /// `reading` に登録された表記（登録の古い順）。照会できないときは `None`。
    fn words(&self, dictionary: &str, reading: &str) -> Option<Vec<String>>;
}

static BACKEND: OnceLock<Arc<dyn PersonalBackend>> = OnceLock::new();

/// プロセスに1つの保存先を入れる。2回目以降は無視して `false`。
pub fn install_personal_backend(backend: Arc<dyn PersonalBackend>) -> bool {
    BACKEND.set(backend).is_ok()
}

/// 「個人辞書の照会」。
pub struct PersonalLookup;

impl Node for PersonalLookup {
    fn definition(&self) -> NodeDefinition {
        personal_lookup_definition()
    }
    fn validate_config(&self, config: &Value) -> Result<(), CoreError> {
        personal_dictionary(config).map(|_| ())
    }
    fn execute(
        &self,
        _: RunContext<'_>,
        inputs: &Inputs,
        config: &Value,
    ) -> Result<Outputs, CoreError> {
        let dictionary = personal_dictionary(config)?;
        let reading = match inputs.get(PERSONAL_LOOKUP_READING_PORT) {
            Some(OutputValue::Data(packet)) => match &packet.root {
                Candidate::Text { text, .. } if !text.is_empty() => Some(text.clone()),
                _ => None,
            },
            _ => None,
        };
        let words = reading
            .zip(BACKEND.get())
            .and_then(|(reading, backend)| backend.words(&dictionary, &reading))
            .unwrap_or_default();
        let options = words
            .into_iter()
            .take(MAX_PERSONAL_WORDS)
            .map(|text| ChoiceOption {
                value: Candidate::Text { text, meta: None },
                score: None,
            })
            .collect();
        Ok([(
            PERSONAL_LOOKUP_OUT_PORT.to_owned(),
            OutputValue::Data(Arc::new(Packet::new(Candidate::Choice { options }))),
        )]
        .into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn context() -> RunContext<'static> {
        RunContext {
            run_id: 1,
            plan_version: 1,
            node_id: "node",
            input: None,
        }
    }

    #[test]
    fn without_a_store_the_lookup_answers_an_empty_choice() {
        let inputs: Inputs = [(
            PERSONAL_LOOKUP_READING_PORT.to_owned(),
            OutputValue::Data(Arc::new(Packet::new(Candidate::Text {
                text: "ぴたぱ".into(),
                meta: None,
            }))),
        )]
        .into();
        let out = PersonalLookup
            .execute(context(), &inputs, &json!({"dictionary": "個人"}))
            .unwrap();
        let Some(OutputValue::Data(packet)) = out.get(PERSONAL_LOOKUP_OUT_PORT) else {
            panic!("no output");
        };
        assert_eq!(packet.root, Candidate::Choice { options: vec![] });
        assert!(
            PersonalLookup
                .execute(context(), &inputs, &json!({"dictionary": ""}))
                .is_err()
        );
    }
}
