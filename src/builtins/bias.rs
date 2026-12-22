//! 探索用の補正のシステムノード（#425）。定義は [`crate::bias`](diy_ime2_runtime::bias)。
//!
//! 学習と個人辞書の保存先（どちらも Host が入れる）を、読みのすべての区間について
//! メモリー上の写しだけで引く。保存先がない・読み込み中・止まっているときは空の Choice を返し、
//! 変換は止めない。どう使うかは受け取るノードが決める。
use crate::{
    Candidate, ChoiceOption, Packet, TextMeta,
    bias::{
        MAX_BIAS_ITEMS, SEARCH_BIAS_LEARNED_PORT, SEARCH_BIAS_READING_PORT,
        SEARCH_BIAS_SUPPRESSED_PORT, SEARCH_BIAS_WEIGHTS_PORT, bias_sources, reading_spans,
        search_bias_definition,
    },
    node::{CoreError, Inputs, Node, NodeDefinition, OutputValue, Outputs, RunContext},
};
use serde_json::Value;
use std::sync::Arc;

/// 集めた1件：区間の番号、表記、値。
type Item<T> = (usize, String, T);

/// 集めた補正（区間の番号は `reading_spans` の順）。
#[derive(Debug, Default, PartialEq)]
struct Collected {
    learned: Vec<Item<u32>>,
    weights: Vec<Item<i32>>,
    suppressed: Vec<Item<()>>,
}

impl Collected {
    /// 合計を上限までにする。抑制 → 重みの大きさ → 回数の多い順に残す（同じなら区間の順）。
    fn limit(&mut self, max: usize) {
        self.suppressed.truncate(max);
        let mut room = max - self.suppressed.len();
        self.weights.sort_by(|a, b| {
            b.2.unsigned_abs()
                .cmp(&a.2.unsigned_abs())
                .then(a.0.cmp(&b.0))
        });
        self.weights.truncate(room);
        room -= self.weights.len();
        self.learned
            .sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(&b.0)));
        self.learned.truncate(room);
    }
}

fn collect(
    readings: &[&str],
    learned: Option<Vec<Vec<(String, u32)>>>,
    adjustments: Option<Vec<Vec<(String, i32, bool)>>>,
) -> Collected {
    let mut out = Collected::default();
    // 数が合わない答えは照会の失敗と同じに扱う。
    if let Some(rows) = learned.filter(|rows| rows.len() == readings.len()) {
        for (span, row) in rows.into_iter().enumerate() {
            for (surface, count) in row {
                if count > 0 && !surface.is_empty() {
                    out.learned.push((span, surface, count));
                }
            }
        }
    }
    if let Some(rows) = adjustments.filter(|rows| rows.len() == readings.len()) {
        for (span, row) in rows.into_iter().enumerate() {
            for (surface, weight, hidden) in row {
                if surface.is_empty() {
                    continue;
                }
                if hidden {
                    out.suppressed.push((span, surface.clone(), ()));
                }
                if weight != 0 {
                    out.weights.push((span, surface, weight));
                }
            }
        }
    }
    out.limit(MAX_BIAS_ITEMS);
    out
}

fn choice<T>(
    items: Vec<Item<T>>,
    spans: &[(usize, usize, String)],
    score: impl Fn(&T) -> Option<f64>,
) -> OutputValue {
    let options = items
        .into_iter()
        .map(|(span, text, value)| {
            let (start, end, reading) = &spans[span];
            ChoiceOption {
                score: score(&value),
                value: Candidate::Text {
                    text,
                    meta: Some(TextMeta {
                        reading: Some(reading.clone()),
                        source_span: Some([*start, *end]),
                    }),
                },
            }
        })
        .collect();
    OutputValue::Data(Arc::new(Packet::new(Candidate::Choice { options })))
}

/// 「探索用の補正」。
pub struct SearchBias;

impl Node for SearchBias {
    fn definition(&self) -> NodeDefinition {
        search_bias_definition()
    }
    fn validate_config(&self, config: &Value) -> Result<(), CoreError> {
        bias_sources(config).map(|_| ())
    }
    fn execute(
        &self,
        _: RunContext<'_>,
        inputs: &Inputs,
        config: &Value,
    ) -> Result<Outputs, CoreError> {
        let sources = bias_sources(config)?;
        let reading = match inputs.get(SEARCH_BIAS_READING_PORT) {
            Some(OutputValue::Data(packet)) => match &packet.root {
                Candidate::Text { text, .. } => text.clone(),
                _ => String::new(),
            },
            _ => String::new(),
        };
        let spans = reading_spans(&reading);
        let readings: Vec<&str> = spans.iter().map(|(_, _, r)| r.as_str()).collect();
        let (learned, adjustments) = if readings.is_empty() {
            (None, None)
        } else {
            (
                sources
                    .target
                    .as_deref()
                    .zip(super::learn::backend())
                    .and_then(|(target, backend)| backend.spans(target, &readings)),
                sources
                    .dictionary
                    .as_deref()
                    .zip(super::personal::backend())
                    .and_then(|(name, backend)| backend.span_adjustments(name, &readings)),
            )
        };
        let found = collect(&readings, learned, adjustments);
        Ok([
            (
                SEARCH_BIAS_LEARNED_PORT.to_owned(),
                choice(found.learned, &spans, |count| Some(f64::from(*count))),
            ),
            (
                SEARCH_BIAS_WEIGHTS_PORT.to_owned(),
                choice(found.weights, &spans, |weight| Some(f64::from(*weight))),
            ),
            (
                SEARCH_BIAS_SUPPRESSED_PORT.to_owned(),
                choice(found.suppressed, &spans, |_| None),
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
            node_id: "bias",
            input: None,
        }
    }

    fn reading(text: &str) -> Inputs {
        [(
            SEARCH_BIAS_READING_PORT.to_owned(),
            OutputValue::Data(Arc::new(Packet::new(Candidate::Text {
                text: text.into(),
                meta: None,
            }))),
        )]
        .into()
    }

    #[test]
    fn without_a_store_every_output_is_an_empty_choice() {
        let out = SearchBias
            .execute(
                context(),
                &reading("ときょう"),
                &json!({"target": "default"}),
            )
            .unwrap();
        for port in [
            SEARCH_BIAS_LEARNED_PORT,
            SEARCH_BIAS_WEIGHTS_PORT,
            SEARCH_BIAS_SUPPRESSED_PORT,
        ] {
            let Some(OutputValue::Data(packet)) = out.get(port) else {
                panic!("no {port}");
            };
            assert_eq!(packet.root, Candidate::Choice { options: vec![] });
        }
        assert!(
            SearchBias
                .execute(context(), &reading("と"), &json!({}))
                .is_err()
        );
    }

    #[test]
    fn values_keep_their_span_and_reading() {
        let spans = reading_spans("ときょう");
        let readings: Vec<&str> = spans.iter().map(|(_, _, r)| r.as_str()).collect();
        let at = |r: &str| readings.iter().position(|x| *x == r).unwrap();
        let mut learned = vec![Vec::new(); readings.len()];
        learned[at("ときょう")] = vec![("都響".to_owned(), 2)];
        let mut adjust = vec![Vec::new(); readings.len()];
        adjust[at("きょう")] = vec![("凶".to_owned(), -5, true), ("京".to_owned(), 7, false)];
        let found = collect(&readings, Some(learned), Some(adjust));
        assert_eq!(found.learned, [(at("ときょう"), "都響".into(), 2)]);
        assert_eq!(
            found.weights,
            [
                (at("きょう"), "京".into(), 7),
                (at("きょう"), "凶".into(), -5)
            ]
        );
        assert_eq!(found.suppressed, [(at("きょう"), "凶".into(), ())]);
        let OutputValue::Data(packet) = choice(found.learned, &spans, |c| Some(f64::from(*c)))
        else {
            panic!()
        };
        assert_eq!(
            serde_json::to_value(&packet.root).unwrap(),
            json!({"type": "choice", "options": [{"value": {"type": "text", "text": "都響",
                "meta": {"reading": "ときょう", "sourceSpan": [0, 4]}}, "score": 2.0}]})
        );
    }

    #[test]
    fn mismatched_answers_are_ignored_and_the_total_is_limited() {
        let readings = ["あ", "い"];
        let found = collect(&readings, Some(vec![vec![("亜".into(), 1)]]), None);
        assert_eq!(found, Collected::default());
        let mut many = Collected {
            learned: (0..10).map(|i| (0, format!("l{i}"), i)).collect(),
            weights: (0..10).map(|i| (0, format!("w{i}"), i - 5)).collect(),
            suppressed: (0..3).map(|i| (0, format!("s{i}"), ())).collect(),
        };
        many.limit(8);
        assert_eq!(many.suppressed.len(), 3);
        assert_eq!(
            many.weights.iter().map(|w| w.2).collect::<Vec<_>>(),
            [-5, -4, 4, -3, 3]
        );
        assert!(many.learned.is_empty());
        let mut few = Collected {
            learned: vec![(1, "a".into(), 1), (0, "b".into(), 3), (0, "c".into(), 1)],
            ..Collected::default()
        };
        few.limit(2);
        assert_eq!(
            few.learned.iter().map(|l| l.1.as_str()).collect::<Vec<_>>(),
            ["b", "c"]
        );
    }
}
