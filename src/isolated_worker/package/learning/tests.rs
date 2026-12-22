use super::*;
use crate::isolated_worker::package::manager::nonce;

const WAIT: Duration = Duration::from_secs(10);

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("diyime-learning-{}", nonce().unwrap()));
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

fn record(id: &str, target: &str, reading: &str, surface: &str) -> Record {
    Record {
        id: id.into(),
        target: target.into(),
        reading: reading.into(),
        surface: surface.into(),
    }
}

/// Looks the target up until it is loaded.
fn ready(store: &LearningStore, target: &str, reading: &str, surfaces: &[&str]) -> Vec<u32> {
    for _ in 0..50 {
        if let Lookup::Counts(counts) = store.lookup(target, reading, surfaces) {
            return counts;
        }
        assert!(store.flush(WAIT));
    }
    panic!("target {target} did not load");
}

fn pairs(store: &LearningStore, target: &str) -> Vec<(String, String, u32)> {
    snapshot(store, target)
        .into_iter()
        .map(|((reading, surface), count)| (reading, surface, count))
        .collect()
}

#[test]
fn counts_become_visible_after_the_store_thread_writes_them() {
    let folder = Folder::new();
    let store = LearningStore::open(folder.store());
    // Unknown target: nothing to write against yet, and lookup starts loading it.
    assert_eq!(
        store.record(record("c1", "main", "こうしょう", "校章")),
        Err(Refused::NotLoaded)
    );
    assert_eq!(
        ready(&store, "main", "こうしょう", &["交渉", "校章"]),
        [0, 0]
    );
    assert_eq!(store.available(), Some(true));
    store
        .record(record("c1", "main", "こうしょう", "校章"))
        .unwrap();
    store
        .record(record("c2", "main", "こうしょう", "校章"))
        .unwrap();
    assert!(store.flush(WAIT));
    assert_eq!(
        store.lookup("main", "こうしょう", &["交渉", "校章"]),
        Lookup::Counts(vec![0, 2])
    );
    // Other readings and targets are separate.
    assert_eq!(ready(&store, "main", "こうそう", &["校章"]), [0]);
    assert_eq!(ready(&store, "other", "こうしょう", &["校章"]), [0]);
    drop(store);
    // Kept on disk for the next Host.
    let again = LearningStore::open(folder.store());
    assert_eq!(ready(&again, "main", "こうしょう", &["校章"]), [2]);
}

#[test]
fn the_same_commit_is_counted_once_even_from_another_host() {
    let folder = Folder::new();
    let first = LearningStore::open(folder.store());
    let second = LearningStore::open(folder.store());
    ready(&first, "main", "かんじ", &["漢字"]);
    ready(&second, "main", "かんじ", &["漢字"]);
    first
        .record(record("same", "main", "かんじ", "漢字"))
        .unwrap();
    first
        .record(record("same", "main", "かんじ", "漢字"))
        .unwrap();
    assert!(first.flush(WAIT));
    second
        .record(record("same", "main", "かんじ", "漢字"))
        .unwrap();
    assert!(second.flush(WAIT));
    assert_eq!(ready(&first, "main", "かんじ", &["漢字"]), [1]);
    // The second Host sees the first Host's write from a later lookup.
    second.lookup("main", "かんじ", &["漢字"]);
    assert!(second.flush(WAIT));
    assert_eq!(ready(&second, "main", "かんじ", &["漢字"]), [1]);
}

#[test]
fn erased_learning_does_not_come_back_from_queued_or_other_host_writes() {
    let folder = Folder::new();
    let first = LearningStore::open(folder.store());
    let second = LearningStore::open(folder.store());
    ready(&first, "main", "きしゃ", &["記者"]);
    ready(&second, "main", "きしゃ", &["記者"]);
    first
        .record(record("a1", "main", "きしゃ", "記者"))
        .unwrap();
    assert!(first.flush(WAIT));
    // Queued in the other Host before the erase reaches the file.
    let generation = second.memory.lock().unwrap().targets["main"].generation;
    first.erase("main", WAIT).unwrap();
    second
        .jobs
        .send(Job::Write(
            record("b1", "main", "きしゃ", "汽車"),
            generation,
        ))
        .unwrap();
    assert!(second.flush(WAIT));
    // Queued here after the erase was requested but captured before it ran.
    first
        .record(record("a2", "main", "きしゃ", "記者"))
        .unwrap();
    assert!(first.flush(WAIT));
    assert_eq!(ready(&first, "main", "きしゃ", &["記者", "汽車"]), [1, 0]);
    // The record queued after the erase counts; the other Host's stale one does not.
    first.erase("main", WAIT).unwrap();
    let before = first.memory.lock().unwrap().targets["main"].generation;
    first
        .jobs
        .send(Job::Write(
            record("a3", "main", "きしゃ", "記者"),
            before - 1,
        ))
        .unwrap();
    assert!(first.flush(WAIT));
    assert_eq!(ready(&first, "main", "きしゃ", &["記者", "汽車"]), [0, 0]);
    second.lookup("main", "きしゃ", &["記者"]);
    assert!(second.flush(WAIT));
    assert_eq!(ready(&second, "main", "きしゃ", &["記者", "汽車"]), [0, 0]);
    drop((first, second));
    let reopened = LearningStore::open(folder.store());
    assert_eq!(
        ready(&reopened, "main", "きしゃ", &["記者", "汽車"]),
        [0, 0]
    );
    // Erasing one target leaves the others.
    assert!(pairs(&reopened, "main").is_empty());
}

#[test]
fn each_target_keeps_only_the_most_recently_used_pairs() {
    let folder = Folder::new();
    let store = LearningStore::open_with_limit(folder.store(), 3);
    ready(&store, "main", "あ", &["亜"]);
    ready(&store, "keep", "あ", &["亜"]);
    store.record(record("k", "keep", "あ", "亜")).unwrap();
    for (index, surface) in ["一", "二", "三", "四"].iter().enumerate() {
        store
            .record(record(&format!("m{index}"), "main", "あ", surface))
            .unwrap();
        assert!(store.flush(WAIT));
    }
    let kept: Vec<String> = pairs(&store, "main")
        .into_iter()
        .map(|(_, surface, _)| surface)
        .collect();
    assert_eq!(kept.len(), 3);
    assert!(!kept.contains(&"一".to_owned()), "{kept:?}");
    // Using an old pair again makes it recent.
    store.record(record("again", "main", "あ", "二")).unwrap();
    store.record(record("m5", "main", "あ", "五")).unwrap();
    assert!(store.flush(WAIT));
    let mut kept: Vec<String> = pairs(&store, "main")
        .into_iter()
        .map(|(_, surface, _)| surface)
        .collect();
    kept.sort();
    let mut expected = vec!["二".to_owned(), "四".to_owned(), "五".to_owned()];
    expected.sort();
    assert_eq!(kept, expected);
    assert_eq!(pairs(&store, "keep").len(), 1);
}

#[test]
fn old_commit_ids_are_forgotten_after_the_retention_period() {
    let folder = Folder::new();
    let store = LearningStore::open(folder.store());
    ready(&store, "main", "い", &["胃"]);
    store.record(record("old", "main", "い", "胃")).unwrap();
    assert!(store.flush(WAIT));
    store
        .jobs
        .send(Job::Prune(now() + COMMIT_ID_DAYS * 24 * 60 * 60 + 1))
        .unwrap();
    store.record(record("old", "main", "い", "胃")).unwrap();
    assert!(store.flush(WAIT));
    assert_eq!(ready(&store, "main", "い", &["胃"]), [2]);
}

#[test]
fn a_damaged_or_newer_store_turns_learning_off_without_touching_it() {
    let folder = Folder::new();
    std::fs::create_dir_all(folder.store().parent().unwrap()).unwrap();
    let garbage = vec![0x5a_u8; 8192];
    std::fs::write(folder.store(), &garbage).unwrap();
    let store = LearningStore::open(folder.store());
    assert!(store.flush(WAIT));
    assert_eq!(store.available(), Some(false));
    assert_eq!(store.lookup("main", "う", &["鵜"]), Lookup::Unavailable);
    assert_eq!(
        store.record(record("x", "main", "う", "鵜")),
        Err(Refused::Unavailable)
    );
    assert!(store.erase("main", WAIT).is_err());
    drop(store);
    assert_eq!(std::fs::read(folder.store()).unwrap(), garbage);

    let newer = Folder::new();
    {
        std::fs::create_dir_all(newer.store().parent().unwrap()).unwrap();
        let connection = sqlite::Connection::open(&newer.store()).unwrap();
        connection.execute_batch("PRAGMA user_version=4;").unwrap();
    }
    let store = LearningStore::open(newer.store());
    assert!(store.flush(WAIT));
    assert_eq!(store.available(), Some(false));
}

#[test]
fn invalid_names_and_texts_are_refused_before_queueing() {
    let folder = Folder::new();
    let store = LearningStore::open(folder.store());
    ready(&store, "main", "え", &["絵"]);
    let long = "あ".repeat(MAX_TEXT_UTF16 + 1);
    for bad in [
        record("", "main", "え", "絵"),
        record("id with space", "main", "え", "絵"),
        record("i", "", "え", "絵"),
        record("i", &"t".repeat(MAX_TARGET_CHARS + 1), "え", "絵"),
        record("i", "main", "", "絵"),
        record("i", "main", "え\n", "絵"),
        record("i", "main", "え", &long),
    ] {
        assert_eq!(store.record(bad), Err(Refused::Invalid));
    }
    assert!(valid_target("学習先 1"));
    assert!(!valid_target("a\tb"));
    assert_eq!(store.lookup("main", "", &["絵"]), Lookup::Counts(vec![0]));
}

#[test]
fn two_hosts_writing_at_once_lose_no_counts() {
    let folder = Folder::new();
    let first = LearningStore::open(folder.store());
    let second = LearningStore::open(folder.store());
    ready(&first, "main", "おなじ", &["同じ"]);
    ready(&second, "main", "おなじ", &["同じ"]);
    let writers: Vec<_> = [("a", first.clone()), ("b", second.clone())]
        .into_iter()
        .map(|(prefix, store)| {
            thread::spawn(move || {
                for index in 0..150 {
                    while store.record(record(
                        &format!("{prefix}{index}"),
                        "main",
                        "おなじ",
                        "同じ",
                    )) == Err(Refused::Full)
                    {
                        thread::sleep(Duration::from_millis(1));
                    }
                }
                assert!(store.flush(WAIT));
            })
        })
        .collect();
    for writer in writers {
        writer.join().unwrap();
    }
    drop((first, second));
    let reopened = LearningStore::open(folder.store());
    assert_eq!(ready(&reopened, "main", "おなじ", &["同じ"]), [300]);
}

const CHILD: &str = "DIYIME_LEARNING_KILLED_WRITER";

/// Helper for the forced-termination test: writes until killed.
#[test]
#[ignore = "run only as the child of a_killed_writer_leaves_a_usable_store"]
fn killed_writer_child() {
    let Some(path) = std::env::var_os(CHILD) else {
        return;
    };
    let store = LearningStore::open(PathBuf::from(path));
    ready(&store, "main", "きょうせい", &["強制"]);
    for index in 0.. {
        let _ = store.record(record(&format!("k{index}"), "main", "きょうせい", "強制"));
        if index % 32 == 0 {
            store.flush(WAIT);
            if index == 64 {
                // Tell the parent that writes have reached the file.
                println!("written");
            }
        }
    }
}

#[test]
fn a_killed_writer_leaves_a_usable_store() {
    let folder = Folder::new();
    for round in 0..3 {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "isolated_worker::package::learning::tests::killed_writer_child",
                "--ignored",
                "--nocapture",
            ])
            .env(CHILD, folder.store())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut lines =
            std::io::BufRead::lines(std::io::BufReader::new(child.stdout.take().unwrap()));
        assert!(
            lines.any(|line| line.is_ok_and(|line| line.contains("written"))),
            "the child never wrote"
        );
        // Kill it at a different point of its write loop each round.
        thread::sleep(Duration::from_millis(5 + 40 * round));
        child.kill().unwrap();
        child.wait().unwrap();
        let store = LearningStore::open(folder.store());
        let counts = ready(&store, "main", "きょうせい", &["強制"]);
        assert_eq!(store.available(), Some(true));
        assert!(counts[0] > 0, "round {round}: nothing was kept");
        // Still writable after the crash.
        store
            .record(record(
                &format!("after{round}"),
                "main",
                "きょうせい",
                "強制",
            ))
            .unwrap();
        assert!(store.flush(WAIT));
        assert_eq!(
            store.lookup("main", "きょうせい", &["強制"]),
            Lookup::Counts(vec![counts[0] + 1])
        );
    }
}

/// 照会は打鍵ごとの変換に入る（#416）。学習先が上限近くまで埋まっていても、
/// 照会はメモリーの写しだけを読み、ディスクを待たない。
#[test]
fn a_lookup_on_a_full_target_stays_fast() {
    let folder = Folder::new();
    let store = LearningStore::open(folder.store());
    assert_eq!(ready(&store, "main", "よみ", &["x"]), [0]);
    // 1,000 読み × 10 表記 = 10,000 組（上限）。
    for reading in 0..1000 {
        for surface in 0..10 {
            let id = format!("f{reading}-{surface}");
            let reading = format!("よみ{reading}");
            let surface = format!("表記{surface}");
            while store
                .record(record(&id, "main", &reading, &surface))
                .is_err()
            {
                assert!(store.flush(WAIT));
            }
        }
    }
    assert!(store.flush(WAIT));
    let few: Vec<String> = (0..10).map(|index| format!("表記{index}")).collect();
    let many: Vec<String> = (0..1024)
        .map(|index| format!("表記{}", index % 13))
        .collect();
    for (surfaces, bound_us) in [(&few, 2_000u128), (&many, 20_000)] {
        let surfaces: Vec<&str> = surfaces.iter().map(String::as_str).collect();
        let mut times = Vec::new();
        for round in 0..200 {
            let reading = format!("よみ{}", round * 7 % 1000);
            let started = Instant::now();
            let Lookup::Counts(counts) = store.lookup("main", &reading, &surfaces) else {
                panic!("target unloaded");
            };
            times.push(started.elapsed().as_micros());
            assert_eq!(counts[0], 1);
        }
        times.sort_unstable();
        let (p50, p95) = (times[times.len() / 2], times[times.len() * 95 / 100]);
        eprintln!(
            "lookup of {} surfaces: P50 {p50}us, P95 {p95}us",
            surfaces.len()
        );
        // デバッグビルドでも十分に短いこと（リリースの値は文書に記録）。
        assert!(p95 < bound_us, "P95 {p95}us");
    }
}

// ---- Personal dictionary (#418) ----

/// Looks a reading up until the dictionary is loaded.
fn words(store: &LearningStore, dictionary: &str, reading: &str) -> Vec<String> {
    for _ in 0..50 {
        if let PersonalLookup::Words(words) = store.personal_lookup(dictionary, reading) {
            return words;
        }
        assert!(store.flush(WAIT));
    }
    panic!("dictionary {dictionary} did not load");
}

fn w(reading: &str, surface: &str) -> Word {
    Word::new(reading, surface)
}

#[test]
fn registered_words_are_found_from_the_next_lookup_and_can_be_edited() {
    let folder = Folder::new();
    let store = LearningStore::open(folder.store());
    assert_eq!(words(&store, "個人", "ぴたぱ"), Vec::<String>::new());
    let added = store
        .personal_add(
            "個人",
            vec![
                w("ぴたぱ", "ピタパ"),
                w("ぴたぱ", "pitapa"),
                w("ぴたぱ", "ピタパ"),
            ],
            false,
            WAIT,
        )
        .unwrap();
    assert_eq!((added.added, added.existing), (2, 0));
    // The edit updated the in-memory copy before answering.
    assert_eq!(words(&store, "個人", "ぴたぱ"), ["pitapa", "ピタパ"]);
    // Another dictionary is separate.
    assert_eq!(words(&store, "仕事", "ぴたぱ"), Vec::<String>::new());

    // Adding again reports what already exists; a dry run changes nothing.
    let dry = store
        .personal_add(
            "個人",
            vec![w("ぴたぱ", "ピタパ"), w("きょう", "今日")],
            true,
            WAIT,
        )
        .unwrap();
    assert_eq!((dry.added, dry.existing), (1, 1));
    assert_eq!(words(&store, "個人", "きょう"), Vec::<String>::new());

    // Update is a replace in one step; to an existing word or from a missing one is refused.
    store
        .personal_update("個人", w("ぴたぱ", "pitapa"), w("ぴたぱ", "PITAPA"), WAIT)
        .unwrap();
    assert_eq!(
        store.personal_update("個人", w("ぴたぱ", "PITAPA"), w("ぴたぱ", "ピタパ"), WAIT),
        Err(EditError::Exists)
    );
    assert_eq!(
        store.personal_update("個人", w("ない", "無"), w("ない", "無い"), WAIT),
        Err(EditError::Missing)
    );
    let mut found = words(&store, "個人", "ぴたぱ");
    found.sort();
    assert_eq!(found, ["PITAPA", "ピタパ"]);

    // List and search are bounded and paged.
    let page = store.personal_list("個人", "", 0, 1, WAIT).unwrap();
    assert_eq!((page.total, page.entries.len()), (2, 1));
    let page = store.personal_list("個人", "PITA", 0, 50, WAIT).unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.entries[0].surface, "PITAPA");
    // Search text is literal (no LIKE wildcards).
    assert_eq!(
        store.personal_list("個人", "%", 0, 50, WAIT).unwrap().total,
        0
    );
    assert_eq!(
        store.personal_list("個人", "", 0, MAX_LIST_ROWS + 1, WAIT),
        Err(EditError::Invalid)
    );

    assert_eq!(
        store
            .personal_delete("個人", vec![w("ぴたぱ", "PITAPA"), w("ない", "無")], WAIT)
            .unwrap(),
        1
    );
    assert_eq!(words(&store, "個人", "ぴたぱ"), ["ピタパ"]);

    // Kept on disk: a new store (another Host) sees the same words.
    drop(store);
    let again = LearningStore::open(folder.store());
    assert_eq!(words(&again, "個人", "ぴたぱ"), ["ピタパ"]);
}

#[test]
fn an_edit_in_another_host_reaches_lookups_here() {
    let folder = Folder::new();
    let ime = LearningStore::open(folder.store());
    let editor = LearningStore::open(folder.store());
    assert_eq!(words(&ime, "個人", "かな"), Vec::<String>::new());
    editor
        .personal_add("個人", vec![w("かな", "仮名")], false, WAIT)
        .unwrap();
    for _ in 0..50 {
        // Each lookup queues a refresh that notices the other connection's write.
        if words(&ime, "個人", "かな") == ["仮名"] {
            return;
        }
        assert!(ime.flush(WAIT));
    }
    panic!("the other Host's edit was not seen");
}

#[test]
fn a_full_dictionary_refuses_more_words_without_deleting_any() {
    let folder = Folder::new();
    let store = LearningStore::open_with_limits(folder.store(), MAX_PAIRS_PER_TARGET, 3);
    store
        .personal_add("個人", vec![w("あ", "亜"), w("い", "伊")], false, WAIT)
        .unwrap();
    // Two new words would make four: nothing is added.
    assert_eq!(
        store.personal_add("個人", vec![w("う", "宇"), w("え", "絵")], false, WAIT),
        Err(EditError::Full)
    );
    assert_eq!(
        store.personal_list("個人", "", 0, 10, WAIT).unwrap().total,
        2
    );
    // Existing words do not count as new.
    store
        .personal_add("個人", vec![w("あ", "亜"), w("う", "宇")], false, WAIT)
        .unwrap();
    assert_eq!(
        store.personal_list("個人", "", 0, 10, WAIT).unwrap().total,
        3
    );
}

#[test]
fn invalid_personal_words_are_refused() {
    let folder = Folder::new();
    let store = LearningStore::open(folder.store());
    for bad in [
        w("", "空"),
        w(" よみ", "読み"),
        w("よみ", ""),
        w("よみ", "読\nみ"),
        w(&"あ".repeat(65), "長"),
        w("漢字", "漢字"),
        w("カナ", "カナ"),
        w("よ み", "読み"),
        w("よみ", &"x".repeat(257)),
    ] {
        assert_eq!(
            store.personal_add("個人", vec![bad.clone()], false, WAIT),
            Err(EditError::Invalid),
            "{bad:?}"
        );
    }
    assert_eq!(
        store.personal_add("", vec![w("よみ", "読み")], false, WAIT),
        Err(EditError::Invalid)
    );
    assert_eq!(
        store.personal_add("個人", Vec::new(), false, WAIT),
        Err(EditError::Invalid)
    );
}

#[test]
fn a_version_1_store_is_migrated_and_keeps_its_learning() {
    let folder = Folder::new();
    {
        std::fs::create_dir_all(folder.store().parent().unwrap()).unwrap();
        let connection = sqlite::Connection::open(&folder.store()).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE targets(target TEXT PRIMARY KEY NOT NULL,
                   generation INTEGER NOT NULL) WITHOUT ROWID;
                 CREATE TABLE pairs(target TEXT NOT NULL, reading TEXT NOT NULL,
                   surface TEXT NOT NULL, count INTEGER NOT NULL, last_used INTEGER NOT NULL,
                   touched INTEGER NOT NULL,
                   PRIMARY KEY(target, reading, surface)) WITHOUT ROWID;
                 CREATE INDEX pairs_age ON pairs(target, touched);
                 CREATE TABLE commits(id TEXT PRIMARY KEY NOT NULL,
                   at INTEGER NOT NULL) WITHOUT ROWID;
                 INSERT INTO pairs VALUES ('main', 'こうすい', '香水', 4, 1, 1);
                 PRAGMA user_version=1;",
            )
            .unwrap();
    }
    let store = LearningStore::open(folder.store());
    assert_eq!(ready(&store, "main", "こうすい", &["香水"]), [4]);
    store
        .personal_add("個人", vec![w("こうすい", "抗水")], false, WAIT)
        .unwrap();
    assert_eq!(words(&store, "個人", "こうすい"), ["抗水"]);
    drop(store);
    let connection = sqlite::Connection::open(&folder.store()).unwrap();
    assert_eq!(connection.query_i64("PRAGMA user_version").unwrap(), 3);
}

#[test]
fn a_stopped_store_answers_editor_requests_with_unavailable() {
    let folder = Folder::new();
    std::fs::create_dir_all(folder.store().parent().unwrap()).unwrap();
    std::fs::write(folder.store(), vec![0x5a_u8; 8192]).unwrap();
    let store = LearningStore::open(folder.store());
    assert!(store.flush(WAIT));
    assert_eq!(
        store.personal_lookup("個人", "あ"),
        PersonalLookup::Unavailable
    );
    assert_eq!(
        store.personal_add("個人", vec![w("あ", "亜")], false, WAIT),
        Err(EditError::Unavailable)
    );
    assert_eq!(
        store.personal_list("個人", "", 0, 10, WAIT),
        Err(EditError::Unavailable)
    );
}

#[test]
fn spans_answer_every_reading_with_all_of_its_counts() {
    let folder = Folder::new();
    let store = LearningStore::open(folder.store());
    ready(&store, "main", "ときょう", &[]);
    for (id, reading, surface) in [
        ("s1", "ときょう", "都響"),
        ("s2", "ときょう", "都響"),
        ("s3", "ときょう", "と今日"),
        ("s4", "きょう", "今日"),
    ] {
        store.record(record(id, "main", reading, surface)).unwrap();
    }
    assert!(store.flush(WAIT));
    ready(&store, "main", "ときょう", &["都響"]);
    assert_eq!(
        store.spans("main", &["ときょう", "と", "きょう"]),
        Some(vec![
            vec![("都響".into(), 2), ("と今日".into(), 1)],
            vec![],
            vec![("今日".into(), 1)],
        ])
    );
    assert_eq!(store.spans("other", &["と"]), None);
}
