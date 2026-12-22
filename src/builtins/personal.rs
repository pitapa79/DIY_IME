//! 個人辞書のシステムノード（#418）。定義は [`crate::personal`](diy_ime2_runtime::personal)。
//!
//! 保存先は信頼側の Host だけが持ち、[`PersonalBackend`] を通して照会する。
//! 保存先がない・読み込み中のときは空の Choice を返す（変換は止めない）。
//! 「個人辞書の調整」（#419）も同じ保存先から、今の候補に限った重み・出さない語を返す。
use crate::{
    Candidate, ChoiceOption, Packet,
    node::{CoreError, Inputs, Node, NodeDefinition, OutputValue, Outputs, RunContext},
    personal::{
        PERSONAL_ADJUST_CANDIDATES_PORT, PERSONAL_ADJUST_READING_PORT,
        PERSONAL_ADJUST_SUPPRESSED_PORT, PERSONAL_ADJUST_WEIGHTS_PORT, PERSONAL_LOOKUP_OUT_PORT,
        PERSONAL_LOOKUP_READING_PORT, personal_adjust_definition, personal_dictionary,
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
    /// `surfaces` それぞれの（重み、出さないか）（#419）。照会できないときは `None`。
    fn adjustments(
        &self,
        _dictionary: &str,
        _reading: &str,
        _surfaces: &[&str],
    ) -> Option<Vec<(i32, bool)>> {
        None
    }
    /// 各読みに付けたすべての（表記、重み、出さないか）（#425、探索用の補正）。
    fn span_adjustments(
        &self,
        _dictionary: &str,
        _readings: &[&str],
    ) -> Option<Vec<Vec<(String, i32, bool)>>> {
        None
    }
}

static BACKEND: OnceLock<Arc<dyn PersonalBackend>> = OnceLock::new();

/// 入っている保存先（探索用の補正が読む）。
pub(crate) fn backend() -> Option<&'static Arc<dyn PersonalBackend>> {
    BACKEND.get()
}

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

fn text_input(inputs: &Inputs, port: &str) -> Option<String> {
    match inputs.get(port) {
        Some(OutputValue::Data(packet)) => match &packet.root {
            Candidate::Text { text, .. } if !text.is_empty() => Some(text.clone()),
            _ => None,
        },
        _ => None,
    }
}

fn choice(options: Vec<ChoiceOption>) -> OutputValue {
    OutputValue::Data(Arc::new(Packet::new(Candidate::Choice { options })))
}

/// 表記と（重み、出さないか）から、重みの Choice と出さない語の Choice を作る。
/// 数が合わないときは何も返さない（照会の失敗と同じ）。
fn split_adjustments(
    surfaces: Vec<String>,
    values: Vec<(i32, bool)>,
) -> (Vec<ChoiceOption>, Vec<ChoiceOption>) {
    let (mut weights, mut suppressed) = (Vec::new(), Vec::new());
    if surfaces.len() != values.len() {
        return (weights, suppressed);
    }
    let text = |text: String| Candidate::Text { text, meta: None };
    for (surface, (weight, hidden)) in surfaces.into_iter().zip(values) {
        if hidden {
            suppressed.push(ChoiceOption {
                value: text(surface.clone()),
                score: None,
            });
        }
        if weight != 0 {
            weights.push(ChoiceOption {
                value: text(surface),
                score: Some(f64::from(weight)),
            });
        }
    }
    (weights, suppressed)
}

/// 「個人辞書の調整」（#419）。今の候補のうち、重みのある表記（score が重み）と
/// 出さない表記を返す。並べ方は決めない（後段の並べ替えノードが適用する）。
pub struct PersonalAdjust;

impl Node for PersonalAdjust {
    fn definition(&self) -> NodeDefinition {
        personal_adjust_definition()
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
        let reading = text_input(inputs, PERSONAL_ADJUST_READING_PORT);
        let surfaces = match inputs.get(PERSONAL_ADJUST_CANDIDATES_PORT) {
            Some(OutputValue::Data(packet)) => crate::builtins::learn::candidate_surfaces(packet),
            _ => Vec::new(),
        };
        let mut values = Vec::new();
        if let (Some(reading), Some(backend)) = (reading, BACKEND.get())
            && !surfaces.is_empty()
        {
            let asked: Vec<&str> = surfaces.iter().map(String::as_str).collect();
            values = backend
                .adjustments(&dictionary, &reading, &asked)
                .unwrap_or_default();
        }
        let (weights, suppressed) = split_adjustments(surfaces, values);
        Ok([
            (PERSONAL_ADJUST_WEIGHTS_PORT.to_owned(), choice(weights)),
            (
                PERSONAL_ADJUST_SUPPRESSED_PORT.to_owned(),
                choice(suppressed),
            ),
        ]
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

    fn candidates(texts: &[&str]) -> OutputValue {
        choice(
            texts
                .iter()
                .map(|text| ChoiceOption {
                    value: Candidate::Text {
                        text: (*text).into(),
                        meta: None,
                    },
                    score: Some(1.0),
                })
                .collect(),
        )
    }

    #[test]
    fn without_a_store_the_adjustment_answers_two_empty_choices() {
        let inputs: Inputs = [
            (
                PERSONAL_ADJUST_READING_PORT.to_owned(),
                OutputValue::Data(Arc::new(Packet::new(Candidate::Text {
                    text: "こうすい".into(),
                    meta: None,
                }))),
            ),
            (
                PERSONAL_ADJUST_CANDIDATES_PORT.to_owned(),
                candidates(&["香水", "洪水"]),
            ),
        ]
        .into();
        let out = PersonalAdjust
            .execute(context(), &inputs, &json!({"dictionary": "個人"}))
            .unwrap();
        for port in [
            PERSONAL_ADJUST_WEIGHTS_PORT,
            PERSONAL_ADJUST_SUPPRESSED_PORT,
        ] {
            let Some(OutputValue::Data(packet)) = out.get(port) else {
                panic!("no {port}");
            };
            assert_eq!(packet.root, Candidate::Choice { options: vec![] });
        }
        assert!(
            PersonalAdjust
                .execute(context(), &inputs, &json!({"dictionary": " x"}))
                .is_err()
        );
    }

    #[test]
    fn adjustments_become_weights_and_hidden_words() {
        let (weights, suppressed) = split_adjustments(
            vec!["香水".into(), "洪水".into(), "降水".into(), "硬水".into()],
            vec![(5, false), (0, true), (0, false), (-2, true)],
        );
        let texts = |options: &[ChoiceOption]| -> Vec<(String, Option<f64>)> {
            options
                .iter()
                .map(|o| match &o.value {
                    Candidate::Text { text, .. } => (text.clone(), o.score),
                    _ => panic!("not text"),
                })
                .collect()
        };
        assert_eq!(
            texts(&weights),
            [("香水".into(), Some(5.0)), ("硬水".into(), Some(-2.0))]
        );
        assert_eq!(
            texts(&suppressed),
            [("洪水".into(), None), ("硬水".into(), None)]
        );
        // A mismatched answer is treated like a failed lookup.
        let (weights, suppressed) = split_adjustments(vec!["香水".into()], vec![]);
        assert!(weights.is_empty() && suppressed.is_empty());
    }
}
