use super::*;
use crate::isolated_worker::package::{
    learning::{Lookup, MAX_PAIRS_PER_TARGET, PersonalLookup, Record},
    manager::nonce,
};
use std::path::PathBuf;

const WAIT: Duration = Duration::from_secs(10);

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("diyime-adjust-{}", nonce().unwrap()));
        std::fs::create_dir_all(&root).unwrap();
        Self(root)
    }
    fn store(&self) -> PathBuf {
        LearningStore::path_in(&self.0)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn adj(reading: &str, surface: &str, weight: i32, suppressed: bool) -> Adjustment {
    Adjustment {
        reading: reading.into(),
        surface: surface.into(),
        weight,
        suppressed,
    }
}

/// Looks the dictionary up until its adjustments are loaded.
fn ready(
    store: &LearningStore,
    dictionary: &str,
    reading: &str,
    surfaces: &[&str],
) -> Vec<(i32, bool)> {
    for _ in 0..50 {
        if let AdjustLookup::Values(values) =
            store.personal_adjustments(dictionary, reading, surfaces)
        {
            return values;
        }
        assert!(store.flush(WAIT));
    }
    panic!("adjustments of {dictionary} did not load");
}

#[test]
fn adjustments_are_found_from_the_next_lookup_and_zero_removes_them() {
    let folder = Folder::new();
    let store = LearningStore::open(folder.store());
    assert_eq!(
        ready(&store, "個人", "こうすい", &["香水", "洪水"]),
        [(0, false), (0, false)]
    );
    let set = store
        .adjust_set(
            "個人",
            vec![
                adj("こうすい", "香水", 5, false),
                adj("こうすい", "洪水", 0, true),
                // The last value given for the same word wins.
                adj("こうすい", "香水", 7, false),
            ],
            WAIT,
        )
        .unwrap();
    assert_eq!((set.set, set.removed), (2, 0));
    assert_eq!(
        ready(&store, "個人", "こうすい", &["香水", "洪水", "降水"]),
        [(7, false), (0, true), (0, false)]
    );
    // Another dictionary and another reading are separate.
    assert_eq!(ready(&store, "仕事", "こうすい", &["香水"]), [(0, false)]);
    assert_eq!(ready(&store, "個人", "こうしょう", &["香水"]), [(0, false)]);

    let page = store.adjust_list("個人", "", 0, 10, WAIT).unwrap();
    assert_eq!(page.total, 2);
    let page = store.adjust_list("個人", "洪", 0, 10, WAIT).unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.entries[0].adjustment, adj("こうすい", "洪水", 0, true));

    let set = store
        .adjust_set("個人", vec![adj("こうすい", "香水", 0, false)], WAIT)
        .unwrap();
    assert_eq!((set.set, set.removed), (0, 1));
    assert_eq!(
        ready(&store, "個人", "こうすい", &["香水", "洪水"]),
        [(0, false), (0, true)]
    );
    assert_eq!(store.adjust_list("個人", "", 0, 10, WAIT).unwrap().total, 1);
}

#[test]
fn deleting_adjustments_keeps_registered_words_and_learning() {
    let folder = Folder::new();
    let store = LearningStore::open(folder.store());
    store
        .personal_add("個人", vec![Word::new("こうすい", "硬水")], false, WAIT)
        .unwrap();
    // Learning needs its target loaded before a count is queued.
    for _ in 0..50 {
        if matches!(
            store.lookup("main", "こうすい", &["香水"]),
            Lookup::Counts(_)
        ) {
            break;
        }
        assert!(store.flush(WAIT));
    }
    store
        .record(Record {
            id: "c1".into(),
            target: "main".into(),
            reading: "こうすい".into(),
            surface: "香水".into(),
        })
        .unwrap();
    store
        .adjust_set(
            "個人",
            vec![
                adj("こうすい", "硬水", 3, false),
                adj("こうすい", "香水", 0, true),
                adj("こうしょう", "校章", -2, false),
            ],
            WAIT,
        )
        .unwrap();
    assert_eq!(
        store
            .adjust_delete("個人", Some(vec![Word::new("こうしょう", "校章")]), WAIT)
            .unwrap(),
        1
    );
    assert_eq!(store.adjust_list("個人", "", 0, 10, WAIT).unwrap().total, 2);
    assert_eq!(store.adjust_delete("個人", None, WAIT).unwrap(), 2);
    assert_eq!(store.adjust_list("個人", "", 0, 10, WAIT).unwrap().total, 0);
    assert_eq!(
        ready(&store, "個人", "こうすい", &["硬水", "香水"]),
        [(0, false), (0, false)]
    );
    let mut words = PersonalLookup::NotReady;
    for _ in 0..50 {
        words = store.personal_lookup("個人", "こうすい");
        if words != PersonalLookup::NotReady {
            break;
        }
        assert!(store.flush(WAIT));
    }
    assert_eq!(words, PersonalLookup::Words(vec!["硬水".into()]));
    assert_eq!(
        store.lookup("main", "こうすい", &["香水"]),
        Lookup::Counts(vec![1])
    );
}

#[test]
fn a_full_dictionary_refuses_new_adjustments_but_still_changes_existing_ones() {
    let folder = Folder::new();
    let store = LearningStore::open_with_limits(folder.store(), MAX_PAIRS_PER_TARGET, 2);
    store
        .adjust_set(
            "個人",
            vec![adj("あ", "亜", 1, false), adj("い", "伊", 0, true)],
            WAIT,
        )
        .unwrap();
    assert_eq!(
        store.adjust_set("個人", vec![adj("う", "宇", 1, false)], WAIT),
        Err(EditError::Full)
    );
    // All or none: the existing change in the same request is not written either.
    assert_eq!(
        store.adjust_set(
            "個人",
            vec![adj("あ", "亜", 9, false), adj("う", "宇", 1, false)],
            WAIT
        ),
        Err(EditError::Full)
    );
    assert_eq!(ready(&store, "個人", "あ", &["亜"]), [(1, false)]);
    // Changing or removing existing rows is still possible.
    store
        .adjust_set(
            "個人",
            vec![adj("あ", "亜", 9, false), adj("い", "伊", 0, false)],
            WAIT,
        )
        .unwrap();
    assert_eq!(ready(&store, "個人", "あ", &["亜"]), [(9, false)]);
    store
        .adjust_set("個人", vec![adj("う", "宇", -1, false)], WAIT)
        .unwrap();
}

#[test]
fn invalid_adjustments_are_refused_before_queueing() {
    let folder = Folder::new();
    let store = LearningStore::open(folder.store());
    for bad in [
        adj("こうすい", "香水", 1001, false),
        adj("こうすい", "香水", -1001, false),
        adj("コウスイ", "香水", 1, false),
        adj("こう すい", "香水", 1, false),
        adj("こうすい", " 香水", 1, false),
        adj("", "香水", 1, false),
        adj("こうすい", "", 0, true),
    ] {
        assert_eq!(
            store.adjust_set("個人", vec![bad.clone()], WAIT),
            Err(EditError::Invalid),
            "{bad:?}"
        );
    }
    assert_eq!(
        store.adjust_set("個人", vec![], WAIT),
        Err(EditError::Invalid)
    );
    assert_eq!(
        store.adjust_set("", vec![adj("あ", "亜", 1, false)], WAIT),
        Err(EditError::Invalid)
    );
    assert_eq!(
        store.adjust_delete("個人", Some(vec![]), WAIT),
        Err(EditError::Invalid)
    );
    assert_eq!(
        store.adjust_list("個人", "", 0, 0, WAIT),
        Err(EditError::Invalid)
    );
    // The edges of the weight range are accepted.
    store
        .adjust_set(
            "個人",
            vec![adj("あ", "亜", 1000, false), adj("い", "伊", -1000, true)],
            WAIT,
        )
        .unwrap();
}

#[test]
fn a_version_2_store_is_migrated_and_an_edit_in_another_host_reaches_lookups() {
    let folder = Folder::new();
    {
        std::fs::create_dir_all(folder.store().parent().unwrap()).unwrap();
        let connection = sqlite::Connection::open(&folder.store()).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE personal(dictionary TEXT NOT NULL, reading TEXT NOT NULL,
                   surface TEXT NOT NULL, created INTEGER NOT NULL, updated INTEGER NOT NULL,
                   PRIMARY KEY(dictionary, reading, surface)) WITHOUT ROWID;
                 INSERT INTO personal VALUES ('個人', 'こうすい', '硬水', 1, 1);
                 PRAGMA user_version=2;",
            )
            .unwrap();
    }
    let here = LearningStore::open(folder.store());
    assert_eq!(ready(&here, "個人", "こうすい", &["硬水"]), [(0, false)]);
    let other = LearningStore::open(folder.store());
    other
        .adjust_set(
            "個人",
            vec![Adjustment {
                reading: "こうすい".into(),
                surface: "硬水".into(),
                weight: 4,
                suppressed: false,
            }],
            WAIT,
        )
        .unwrap();
    let mut seen = Vec::new();
    for _ in 0..50 {
        seen = ready(&here, "個人", "こうすい", &["硬水"]);
        if seen == [(4, false)] {
            break;
        }
        assert!(here.flush(WAIT));
    }
    assert_eq!(seen, [(4, false)]);
    assert_eq!(
        here.personal_list("個人", "", 0, 10, WAIT).unwrap().total,
        1
    );
    drop((here, other));
    let connection = sqlite::Connection::open(&folder.store()).unwrap();
    assert_eq!(connection.query_i64("PRAGMA user_version").unwrap(), 3);
}

#[test]
fn a_stopped_store_answers_adjustment_requests_with_unavailable() {
    let folder = Folder::new();
    std::fs::create_dir_all(folder.store().parent().unwrap()).unwrap();
    std::fs::write(folder.store(), vec![0x5a_u8; 8192]).unwrap();
    let store = LearningStore::open(folder.store());
    assert!(store.flush(WAIT));
    assert_eq!(
        store.personal_adjustments("個人", "あ", &["亜"]),
        AdjustLookup::Unavailable
    );
    assert_eq!(
        store.adjust_set("個人", vec![adj("あ", "亜", 1, false)], WAIT),
        Err(EditError::Unavailable)
    );
    assert_eq!(
        store.adjust_list("個人", "", 0, 10, WAIT),
        Err(EditError::Unavailable)
    );
    assert_eq!(
        store.adjust_delete("個人", None, WAIT),
        Err(EditError::Unavailable)
    );
}

#[test]
fn span_adjustments_answer_every_reading_with_all_of_its_words() {
    let folder = Folder::new();
    let store = LearningStore::open(folder.store());
    ready(&store, "個人", "きょう", &[]);
    store
        .adjust_set(
            "個人",
            vec![
                adj("きょう", "京", 7, false),
                adj("きょう", "凶", 0, true),
                adj("ときょう", "都響", -3, true),
            ],
            WAIT,
        )
        .unwrap();
    ready(&store, "個人", "きょう", &["京"]);
    assert_eq!(
        store.span_adjustments("個人", &["きょう", "と", "ときょう"]),
        Some(vec![
            vec![("京".into(), 7, false), ("凶".into(), 0, true)]
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect(),
            vec![],
            vec![("都響".into(), -3, true)],
        ])
    );
    // Unloaded and invalid dictionaries answer nothing yet.
    assert_eq!(store.span_adjustments("仕事", &["きょう"]), None);
    assert_eq!(store.span_adjustments(" x", &["きょう"]), None);
}
