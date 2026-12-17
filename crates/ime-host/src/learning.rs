//! 辞書学習の確定イベント（#414）。
//!
//! 候補一覧を出して確定したときだけ、「この読みでこの表記を選んだ」を1件作る。
//! 作るのは信頼側（TSF と Host の橋渡し）で、ノードやアプリの入力からは作れない。
//! 保存と学習規則は #415・#416 が受け持つ。この型は保存しない。
//! 仕様：docs/dictionary-learning-contract-proposal.md（2026-12-17 承認）。

use crate::{Plan, RouteTable};

/// 学習に使う読みの上限（UTF-16 単位）。これより長い読みは学習しない。
pub const MAX_READING_UTF16: usize = 256;
/// 学習に使う表記の上限（UTF-16 単位）。これより長い候補は学習しない。
pub const MAX_SURFACE_UTF16: usize = 256;

/// 候補一覧を出したときの、学習に使う情報。変換の結果を受け取ったときに作り、
/// 一覧を閉じたら捨てる。確定で一度だけ消費する。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidateOffer {
    /// 候補を出した実行の構成。確定時に構成が変わっていれば記録しない。
    pub plan: Plan,
    /// 候補の読み（グラフの「IME出力」の reading ポート）。
    pub reading: String,
    /// 表示した候補の一覧。
    pub candidates: Vec<String>,
    /// 一覧を開いたときに選ばれていた位置。
    pub initial: usize,
    /// 組成の開始時に決めた枝の表（#412、#473）。学習時に前面アプリを判定し直さない。
    pub routes: Option<RouteTable>,
}

/// 確定した候補1件。保存先・学習規則へ渡す中身（#415・#416）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitEvent {
    pub plan: Plan,
    pub reading: String,
    /// 確定した表記。
    pub surface: String,
    /// 一覧の何番目を確定したか（0 から）。
    pub rank: usize,
    /// 一覧を開いたときの選択から動かしたか。
    pub moved: bool,
    pub routes: Option<RouteTable>,
}

impl CandidateOffer {
    /// 読みと候補が学習に使える形のときだけ作る。
    pub fn new(
        plan: Plan,
        reading: String,
        candidates: Vec<String>,
        initial: usize,
        routes: Option<RouteTable>,
    ) -> Option<Self> {
        (initial < candidates.len() && usable(&reading, MAX_READING_UTF16)).then_some(Self {
            plan,
            reading,
            candidates,
            initial,
            routes,
        })
    }

    /// 一覧の `selected` 番目を確定し、文書に `committed` が残ったときの確定イベント。
    /// 表示した候補と文書の文字列が一致しないときは作らない。
    pub fn commit(self, selected: usize, committed: &str) -> Option<CommitEvent> {
        let surface = self.candidates.get(selected)?;
        if surface != committed || !usable(surface, MAX_SURFACE_UTF16) {
            return None;
        }
        Some(CommitEvent {
            surface: surface.clone(),
            rank: selected,
            moved: selected != self.initial,
            plan: self.plan,
            reading: self.reading,
            routes: self.routes,
        })
    }
}

fn usable(text: &str, limit: usize) -> bool {
    !text.is_empty() && text.encode_utf16().count() <= limit && !text.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;
    use diy_ime2_runtime::execution_control::{DecimalId, SessionEpoch};

    fn plan(version: u64) -> Plan {
        Plan {
            session: SessionEpoch::new("0123456789abcdef0123456789abcdef").unwrap(),
            version: DecimalId::new(version).unwrap(),
        }
    }

    fn offer() -> CandidateOffer {
        CandidateOffer::new(
            plan(1),
            "こうしょう".into(),
            vec!["交渉".into(), "校章".into(), "高尚".into()],
            0,
            None,
        )
        .unwrap()
    }

    #[test]
    fn committing_the_shown_candidate_makes_one_event() {
        let first = offer().commit(0, "交渉").unwrap();
        assert_eq!(
            (
                first.reading.as_str(),
                first.surface.as_str(),
                first.rank,
                first.moved
            ),
            ("こうしょう", "交渉", 0, false)
        );
        let moved = offer().commit(1, "校章").unwrap();
        assert_eq!((moved.rank, moved.moved), (1, true));
        assert_eq!(moved.plan, plan(1));
    }

    #[test]
    fn a_document_that_differs_from_the_candidate_is_not_learned() {
        assert!(offer().commit(1, "交渉").is_none());
        assert!(offer().commit(3, "交渉").is_none());
        assert!(offer().commit(0, "").is_none());
    }

    #[test]
    fn unusable_readings_and_surfaces_are_rejected() {
        let candidates = || vec!["a".to_owned()];
        assert!(CandidateOffer::new(plan(1), String::new(), candidates(), 0, None).is_none());
        assert!(CandidateOffer::new(plan(1), "a\nb".into(), candidates(), 0, None).is_none());
        assert!(
            CandidateOffer::new(
                plan(1),
                "あ".repeat(MAX_READING_UTF16 + 1),
                candidates(),
                0,
                None
            )
            .is_none()
        );
        assert!(CandidateOffer::new(plan(1), "あ".into(), candidates(), 1, None).is_none());
        let long = "字".repeat(MAX_SURFACE_UTF16 + 1);
        let offer = CandidateOffer::new(plan(1), "じ".into(), vec![long.clone()], 0, None).unwrap();
        assert!(offer.commit(0, &long).is_none());
    }
}
