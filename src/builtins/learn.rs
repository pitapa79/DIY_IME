//! 辞書学習のシステムノード（#404、#415）。定義とつなぎ方の規則は
//! [`crate::learning`](diy_ime2_runtime::learning) にある。
//!
//! 保存先は信頼側の Host だけが持つ。ここでは Host が入れる [`LearningBackend`] を通して
//! 照会し、確定の実行の中身は Host が [`begin_commit`] で渡す。どちらもなければ学習しない
//! （照会は空の Choice、確定入力は実行を誤りで止める）。
use crate::{
    Candidate, ChoiceOption, Packet, TextMeta,
    learning::{
        LEARN_COMMIT_MOVED_PORT, LEARN_COMMIT_OUT_PORT, LEARN_COMMIT_RANK_PORT,
        LEARN_LOOKUP_CANDIDATES_PORT, LEARN_LOOKUP_OUT_PORT, LEARN_LOOKUP_READING_PORT,
        learn_commit_definition, learn_lookup_definition, learn_store_definition, learning_target,
    },
    node::{CoreError, Inputs, Node, NodeDefinition, OutputValue, Outputs, RunContext},
};
use diy_ime2_runtime::route::ROUTE_DEFAULT_PORT;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

/// 照会できる候補の数の上限。
pub const MAX_LOOKUP_SURFACES: usize = 1024;

/// Host の保存先への照会。メモリー上の写しだけを読み、ディスクを待たない。
pub trait LearningBackend: Send + Sync {
    /// `surfaces` それぞれの回数（同じ順）。学習できないときは `None`。
    fn lookup(&self, target: &str, reading: &str, surfaces: &[&str]) -> Option<Vec<u32>>;
    /// 各読みに保存されたすべての（表記、回数）（#425、探索用の補正）。学習できないときは `None`。
    fn spans(&self, _target: &str, _readings: &[&str]) -> Option<Vec<Vec<(String, u32)>>> {
        None
    }
}

static BACKEND: OnceLock<Arc<dyn LearningBackend>> = OnceLock::new();

/// 入っている保存先（探索用の補正が読む）。
pub(crate) fn backend() -> Option<&'static Arc<dyn LearningBackend>> {
    BACKEND.get()
}

/// プロセスに1つの保存先を入れる。2回目以降は無視して `false`。
pub fn install_backend(backend: Arc<dyn LearningBackend>) -> bool {
    BACKEND.set(backend).is_ok()
}

/// 確定の実行に渡す、確認済みの確定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitData {
    /// 候補を出した構成。この版の確定の実行でだけ使う。
    pub plan_version: u64,
    pub reading: String,
    pub surface: String,
    pub rank: usize,
    pub moved: bool,
    /// 組成を始めたときに決めた分岐ごとの枝（#473）。確定の実行の「アプリで分岐」が読む。
    /// 確定のときに前面のアプリを判定し直さない。`None` ならすべて既定の枝。
    pub routes: Option<BTreeMap<String, String>>,
}

static PENDING: Mutex<Option<CommitData>> = Mutex::new(None);
static COMMIT_RUN: Mutex<()> = Mutex::new(());

fn pending() -> MutexGuard<'static, Option<CommitData>> {
    PENDING.lock().unwrap_or_else(|p| p.into_inner())
}

/// 確定の実行の間だけ中身を渡す。確定の実行は1つずつ（落とすと消える）。
pub struct CommitScope {
    _serial: MutexGuard<'static, ()>,
}

impl Drop for CommitScope {
    fn drop(&mut self) {
        *pending() = None;
    }
}

/// 信頼側の Host だけが呼ぶ。確定の実行を始める前に中身を置く。
pub fn begin_commit(data: CommitData) -> CommitScope {
    let serial = COMMIT_RUN.lock().unwrap_or_else(|p| p.into_inner());
    *pending() = Some(data);
    CommitScope { _serial: serial }
}

/// 確定の実行の中で、分岐 `node` に選ばれた枝（#473）。確定の実行でなければ `None`。
/// 表にない分岐は既定の枝。
pub(crate) fn commit_route(plan_version: u64, node: &str) -> Option<String> {
    pending()
        .as_ref()
        .filter(|commit| commit.plan_version == plan_version)
        .map(|commit| {
            commit
                .routes
                .as_ref()
                .and_then(|routes| routes.get(node).cloned())
                .unwrap_or_else(|| ROUTE_DEFAULT_PORT.to_owned())
        })
}

/// 確定の実行の中の、分岐ごとの枝の表（#473）。
pub(crate) fn commit_routes(plan_version: u64) -> Option<BTreeMap<String, String>> {
    pending()
        .as_ref()
        .filter(|commit| commit.plan_version == plan_version)
        .and_then(|commit| commit.routes.clone())
}

fn text(text: String, reading: Option<String>) -> OutputValue {
    OutputValue::Data(Arc::new(Packet::new(Candidate::Text {
        text,
        meta: reading.map(|reading| TextMeta {
            reading: Some(reading),
            source_span: None,
        }),
    })))
}

/// 「確定入力」。確定の実行でだけ、確定した表記（読み付き）・順位・選択を動かしたかを出す。
pub struct LearnCommit;

impl Node for LearnCommit {
    fn definition(&self) -> NodeDefinition {
        learn_commit_definition()
    }
    fn execute(
        &self,
        context: RunContext<'_>,
        _: &Inputs,
        config: &Value,
    ) -> Result<Outputs, CoreError> {
        self.validate_config(config)?;
        let commit = pending()
            .clone()
            .filter(|commit| commit.plan_version == context.plan_version)
            .ok_or_else(|| {
                CoreError::new(
                    "learning-commit-missing",
                    "the commit input runs only for a confirmed commit",
                )
            })?;
        Ok([
            (
                LEARN_COMMIT_OUT_PORT.to_owned(),
                text(commit.surface, Some(commit.reading)),
            ),
            (
                LEARN_COMMIT_RANK_PORT.to_owned(),
                text(commit.rank.to_string(), None),
            ),
            (
                LEARN_COMMIT_MOVED_PORT.to_owned(),
                text(commit.moved.to_string(), None),
            ),
        ]
        .into())
    }
}

/// 「学習先」。実行されない終端。Host が確定の実行で接続元の値を読んで保存する。
pub struct LearnStore;

impl Node for LearnStore {
    fn definition(&self) -> NodeDefinition {
        learn_store_definition()
    }
    fn validate_config(&self, config: &Value) -> Result<(), CoreError> {
        learning_target(config).map(|_| ())
    }
    fn execute(&self, _: RunContext<'_>, _: &Inputs, config: &Value) -> Result<Outputs, CoreError> {
        self.validate_config(config)?;
        Ok(Outputs::new())
    }
}

/// 候補1つの文字列（Text、または Text の Sequence を連結したもの）。
fn flat(candidate: &Candidate) -> Option<String> {
    match candidate {
        Candidate::Text { text, .. } => Some(text.clone()),
        Candidate::Sequence { items } => items.iter().map(flat).collect(),
        Candidate::Choice { .. } => None,
    }
}

/// 今の候補の文字列。重複は最初の1つだけ。
pub fn candidate_surfaces(packet: &Packet) -> Vec<String> {
    let all: Vec<String> = match &packet.root {
        Candidate::Choice { options } => options
            .iter()
            .filter_map(|option| flat(&option.value))
            .collect(),
        other => flat(other).into_iter().collect(),
    };
    let mut surfaces: Vec<String> = Vec::new();
    for surface in all {
        if surfaces.len() == MAX_LOOKUP_SURFACES {
            break;
        }
        if !surface.is_empty() && !surfaces.contains(&surface) {
            surfaces.push(surface);
        }
    }
    surfaces
}

fn packet(inputs: &Inputs, port: &str) -> Option<Arc<Packet>> {
    match inputs.get(port) {
        Some(OutputValue::Data(packet)) => Some(packet.clone()),
        _ => None,
    }
}

/// 「学習の照会」。今の候補のうち、保存済みの表記だけを回数付きで返す（Choice、score が回数）。
pub struct LearnLookup;

impl Node for LearnLookup {
    fn definition(&self) -> NodeDefinition {
        learn_lookup_definition()
    }
    fn validate_config(&self, config: &Value) -> Result<(), CoreError> {
        learning_target(config).map(|_| ())
    }
    fn execute(
        &self,
        _: RunContext<'_>,
        inputs: &Inputs,
        config: &Value,
    ) -> Result<Outputs, CoreError> {
        let target = learning_target(config)?;
        let reading =
            packet(inputs, LEARN_LOOKUP_READING_PORT).and_then(|reading| match &reading.root {
                Candidate::Text { text, .. } if !text.is_empty() => Some(text.clone()),
                _ => None,
            });
        let surfaces = packet(inputs, LEARN_LOOKUP_CANDIDATES_PORT)
            .map(|candidates| candidate_surfaces(&candidates))
            .unwrap_or_default();
        let mut options = Vec::new();
        if let (Some(reading), Some(backend)) = (reading, BACKEND.get())
            && !surfaces.is_empty()
        {
            let asked: Vec<&str> = surfaces.iter().map(String::as_str).collect();
            if let Some(counts) = backend.lookup(&target, &reading, &asked)
                && counts.len() == asked.len()
            {
                for (surface, count) in surfaces.into_iter().zip(counts) {
                    if count > 0 {
                        options.push(ChoiceOption {
                            value: Candidate::Text {
                                text: surface,
                                meta: None,
                            },
                            score: Some(f64::from(count)),
                        });
                    }
                }
            }
        }
        Ok([(
            LEARN_LOOKUP_OUT_PORT.to_owned(),
            OutputValue::Data(Arc::new(Packet::new(Candidate::Choice { options }))),
        )]
        .into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(plan_version: u64) -> RunContext<'static> {
        RunContext {
            run_id: 1,
            plan_version,
            node_id: "node",
            input: None,
        }
    }

    fn value(candidate: Candidate) -> OutputValue {
        OutputValue::Data(Arc::new(Packet::new(candidate)))
    }

    fn choice(texts: &[&str]) -> Candidate {
        Candidate::Choice {
            options: texts
                .iter()
                .map(|text| ChoiceOption {
                    value: Candidate::Text {
                        text: (*text).into(),
                        meta: None,
                    },
                    score: None,
                })
                .collect(),
        }
    }

    #[test]
    fn the_commit_input_runs_only_inside_a_commit_of_the_same_plan() {
        let config = serde_json::json!({});
        assert_eq!(
            LearnCommit
                .execute(context(3), &Inputs::new(), &config)
                .unwrap_err()
                .code,
            "learning-commit-missing"
        );
        {
            let _scope = begin_commit(CommitData {
                plan_version: 3,
                reading: "こうしょう".into(),
                surface: "校章".into(),
                rank: 2,
                moved: true,
                routes: None,
            });
            let outputs = LearnCommit
                .execute(context(3), &Inputs::new(), &config)
                .unwrap();
            assert_eq!(
                outputs[LEARN_COMMIT_OUT_PORT],
                text("校章".into(), Some("こうしょう".into()))
            );
            assert_eq!(outputs[LEARN_COMMIT_RANK_PORT], text("2".into(), None));
            assert_eq!(outputs[LEARN_COMMIT_MOVED_PORT], text("true".into(), None));
            // Another plan version is not this commit.
            assert!(
                LearnCommit
                    .execute(context(4), &Inputs::new(), &config)
                    .is_err()
            );
        }
        assert!(
            LearnCommit
                .execute(context(3), &Inputs::new(), &config)
                .is_err()
        );
    }

    #[test]
    fn candidate_surfaces_flatten_sequences_and_drop_duplicates() {
        let packet = Packet::new(Candidate::Choice {
            options: vec![
                ChoiceOption {
                    value: Candidate::Sequence {
                        items: vec![
                            Candidate::Text {
                                text: "交".into(),
                                meta: None,
                            },
                            Candidate::Text {
                                text: "渉".into(),
                                meta: None,
                            },
                        ],
                    },
                    score: Some(1.0),
                },
                ChoiceOption {
                    value: Candidate::Text {
                        text: "交渉".into(),
                        meta: None,
                    },
                    score: None,
                },
                ChoiceOption {
                    value: choice(&["x"]),
                    score: None,
                },
                ChoiceOption {
                    value: Candidate::Text {
                        text: "校章".into(),
                        meta: None,
                    },
                    score: None,
                },
            ],
        });
        assert_eq!(candidate_surfaces(&packet), ["交渉", "校章"]);
        assert_eq!(
            candidate_surfaces(&Packet::new(Candidate::Text {
                text: "一つ".into(),
                meta: None
            })),
            ["一つ"]
        );
    }

    #[test]
    fn lookup_without_a_backend_answers_no_counts() {
        if BACKEND.get().is_some() {
            return;
        }
        let inputs: Inputs = [
            (
                LEARN_LOOKUP_CANDIDATES_PORT.to_owned(),
                value(choice(&["交渉", "校章"])),
            ),
            (
                LEARN_LOOKUP_READING_PORT.to_owned(),
                value(Candidate::Text {
                    text: "こうしょう".into(),
                    meta: None,
                }),
            ),
        ]
        .into();
        let outputs = LearnLookup
            .execute(context(1), &inputs, &serde_json::json!({"target":"main"}))
            .unwrap();
        assert_eq!(outputs[LEARN_LOOKUP_OUT_PORT], value(choice(&[])));
        assert!(
            LearnLookup
                .execute(context(1), &inputs, &serde_json::json!({"target":""}))
                .is_err()
        );
    }
}
