use super::*;
use crate::isolated_worker::{adapter::DictionaryBindingConfig, package::PackageLimits};
use std::{path::PathBuf, sync::Arc};

#[test]
fn search_group_binds_by_port_and_fails_closed() {
    let original: Value = serde_json::from_str(include_str!(
        "../../../../tests/contracts/dictionary_set_search.json"
    ))
    .unwrap();
    let check = |g: &Value| -> Result<Vec<(String, String)>, CoreError> {
        let document = GraphDocument::from_json(&g.to_string())?;
        let Format::Wired(w) = &document.0 else {
            unreachable!()
        };
        let bindings = w.connections()?;
        assert_eq!(bindings.counts["merge"], 2);
        Ok(bindings
            .files
            .into_iter()
            .map(|(id, f)| (id.to_owned(), f.id.clone()))
            .collect())
    };
    let mut g = original.clone();
    g["edges"].as_array_mut().unwrap().reverse();
    assert_eq!(
        check(&g).unwrap(),
        [("a".into(), "G".into()), ("b".into(), "S".into())]
    );
    for (pointer, value) in [
        ("/nodes/4/version", json!(2)),
        ("/edges/2/from/node", json!("input")),
        ("/edges/4/to/port", json!("a")),
        ("/resourceEdges/2/from/port", json!("bad")),
        ("/resourceInputs/1/node", json!("kana")),
    ] {
        let mut g = original.clone();
        *g.pointer_mut(pointer).unwrap() = value;
        assert!(check(&g).is_err(), "{pointer}");
    }
    let mut g = original.clone();
    g["edges"].as_array_mut().unwrap().pop();
    assert!(check(&g).is_err());
    let mut g = original;
    g["nodes"][2]["config"] = json!({"path":"other.tsv"});
    assert!(check(&g).is_err());
}

#[test]
fn automatic_exact_group_expands_only_selected_members_without_changing_document() {
    let mut graph = sets_fixture();
    graph["nodes"] = json!([
        {"id":"input","kind":"input.text","version":1},
        {"id":"merge","kind":"experimental.dictionary-exact-merge","version":1,"config":{"search":"exact"}}
    ]);
    graph["edges"] =
        json!([{"from":{"node":"input","port":"out"},"to":{"node":"merge","port":"in"}}]);
    graph["resourceInputs"] = json!([{"node":"merge","port":"dictionary"}]);
    graph["resourceEdges"].as_array_mut().unwrap().push(
        json!({"from":{"node":"choice","port":"out"},"to":{"node":"merge","port":"dictionary"}}),
    );
    let verify = |g: &Value, expected: &[&str]| {
        let source = g.to_string();
        let doc = GraphDocument::from_json(&source).unwrap();
        assert_eq!(doc.to_json().unwrap(), source);
        let Format::Wired(w) = &doc.0 else {
            unreachable!()
        };
        let bindings = w.connections().unwrap();
        assert_eq!(bindings.counts["merge"], expected.len());
        assert_eq!(w.nodes.len(), 2 + expected.len());
        assert_eq!(w.edges.len(), 2 * expected.len());
        assert_eq!(
            bindings
                .files
                .values()
                .map(|f| f.id.as_str())
                .collect::<Vec<_>>(),
            expected
        );
    };
    verify(&graph, &["G", "M", "E"]);
    let select = graph["resourceSets"]
        .as_array()
        .unwrap()
        .iter()
        .position(|s| s["id"] == "choice")
        .unwrap();
    graph["resourceSets"][select]["selected"] = json!("slot1");
    verify(&graph, &["G", "S"]);
    let mut collision = graph.clone();
    collision["nodes"]
        .as_array_mut()
        .unwrap()
        .push(json!({"kind":"input.text","version":1,"id":"merge__exact_a"}));
    assert!(GraphDocument::from_json(&collision.to_string()).is_err());
    for port in ["a", "b", "other"] {
        let mut invalid = graph.clone();
        invalid["edges"][0]["to"]["port"] = json!(port);
        assert!(GraphDocument::from_json(&invalid.to_string()).is_err());
    }
    let mut mixed = graph.clone();
    mixed["edges"]
        .as_array_mut()
        .unwrap()
        .push(graph["edges"][0].clone());
    assert!(GraphDocument::from_json(&mixed.to_string()).is_err());
}

fn lattice_fixture() -> Value {
    serde_json::from_str(include_str!(
        "../../../../tests/contracts/dictionary_set_lattice.json"
    ))
    .unwrap()
}

#[test]
fn a_role_set_becomes_one_ordered_lattice_configuration() {
    let graph = lattice_fixture();
    let config = |g: &Value| -> Result<Value, CoreError> {
        let document = GraphDocument::from_json(&g.to_string())?;
        assert_eq!(
            serde_json::from_str::<Value>(&document.to_json()?).unwrap(),
            *g
        );
        let Format::Wired(w) = &document.0 else {
            unreachable!()
        };
        let bindings = w.connections()?;
        assert!(bindings.files.is_empty() && bindings.counts.is_empty());
        Ok(search::lattice_config(&bindings.lattices["convert"]))
    };
    assert_eq!(
        config(&graph).unwrap(),
        json!({"sources":[
            {"path":"mozc/dictionary00.txt","role":"words"},
            {"path":"mozc/connection.txt","role":"connection"},
            {"path":"mozc/id.def","role":"posNames"},
            {"path":"game.tsv","role":"list"}
        ]})
    );
    // More than four files are allowed only for a set that declares roles.
    let mut many = graph.clone();
    for i in 4..=16 {
        let (id, slot) = (format!("w{i}"), format!("slot{i}"));
        many["resources"].as_array_mut().unwrap().push(
            json!({"id":id,"kind":"dictionary.file","version":1,"reference":format!("{id}.txt")}),
        );
        many["resourceSets"][0]["slots"]
            .as_array_mut()
            .unwrap()
            .push(json!(slot));
        many["resourceSets"][0]["roles"][&slot] = json!("words");
        many["resourceEdges"]
            .as_array_mut()
            .unwrap()
            .push(json!({"from":{"node":id,"port":"out"},"to":{"node":"mozc","port":slot}}));
    }
    // 16 in the base set and one more word list exceed the limit.
    assert_eq!(config(&many).unwrap_err().code, "set-limit");
    many["resources"].as_array_mut().unwrap().pop();
    many["resourceSets"][0]["slots"]
        .as_array_mut()
        .unwrap()
        .pop();
    many["resourceSets"][0]["roles"]
        .as_object_mut()
        .unwrap()
        .remove("slot16");
    many["resourceEdges"].as_array_mut().unwrap().pop();
    assert_eq!(
        config(&many).unwrap()["sources"].as_array().unwrap().len(),
        16
    );
}

#[test]
fn roles_are_complete_and_never_reach_another_consumer() {
    let reject = |g: &Value, code: &str| {
        let result = GraphDocument::from_json(&g.to_string()).and_then(|d| match &d.0 {
            Format::Wired(w) => w.connections().map(drop),
            Format::Legacy(_) => unreachable!(),
        });
        assert_eq!(result.unwrap_err().code, code);
    };
    for (pointer, value, code) in [
        (
            "/resourceSets/0/roles/slot2",
            json!("words"),
            "missing-set-role",
        ),
        (
            "/resourceSets/0/roles/slot3",
            json!("list"),
            "missing-set-role",
        ),
        ("/resourceSets/0/roles/slot2", json!("other"), "graph-json"),
        ("/resourceSets/0/roles", json!({}), "invalid-set-role"),
        (
            "/resourceSets/0/roles",
            json!({"slot1":"words"}),
            "invalid-set-role",
        ),
        (
            "/resourceSets/0/slots/2",
            json!("slot03"),
            "invalid-set-slots",
        ),
        // The outer slot that holds a set must not rename its members' roles.
        (
            "/resourceSets/1/roles",
            json!({"slot1":"words","slot2":"list"}),
            "invalid-set-role",
        ),
    ] {
        let mut g = lattice_fixture();
        *g.pointer_mut(pointer).unwrap() = value;
        reject(&g, code);
    }
    let mut plain = lattice_fixture();
    for set in plain["resourceSets"].as_array_mut().unwrap() {
        set.as_object_mut().unwrap().remove("roles");
    }
    reject(&plain, "missing-set-role");
    let mut merge = lattice_fixture();
    merge["nodes"][2]["kind"] = json!("experimental.dictionary-exact-merge");
    reject(&merge, "unsupported-set-role");
    let mut configured = lattice_fixture();
    configured["nodes"][2]["config"] = json!({"sources":[]});
    reject(&configured, "resource-config-conflict");
}

fn sets_fixture() -> Value {
    serde_json::from_str(include_str!(
        "../../../../tests/contracts/dictionary_sets.json"
    ))
    .unwrap()
}

#[test]
fn ordered_sets_are_frozen_metadata_and_never_grants() {
    with_catalog(|packages, bindings| {
        let mut g = sets_fixture();
        let first = GraphDocument::from_json(&g.to_string()).unwrap();
        let review = first.review(packages, bindings).unwrap();
        assert!(review.inputs().is_empty());
        assert!(review.export_v1().is_err());
        assert_eq!(
            serde_json::from_str::<Value>(&first.to_json().unwrap()).unwrap(),
            g
        );
        let orders = first.set_orders().unwrap();
        assert_eq!(orders["game"], ["G", "S"]);
        assert_eq!(orders["choice"], ["G", "M", "E"]);
        g["resourceEdges"].as_array_mut().unwrap().reverse();
        g["resourceSets"][0]["selected"] = json!("slot1");
        g["resourceSets"][1]["slots"] = json!(["slot2", "slot1"]);
        let next = GraphDocument::from_json(&g.to_string()).unwrap();
        assert_eq!(next.set_orders().unwrap()["choice"], ["S", "G"]);
        assert_eq!(orders["choice"], ["G", "M", "E"]);
        // Selecting a different option never hides a broken dependency.
        g["resourceEdges"][2]["from"]["node"] = json!("M");
        assert!(GraphDocument::from_json(&g.to_string()).is_err());
    });
}

#[test]
fn invalid_sets_fail_before_any_read_or_worker() {
    with_catalog(|packages, bindings| {
        let reject = |g: Value, code: &str| {
            let err = GraphDocument::from_json(&g.to_string())
                .and_then(|d| d.review(packages, bindings).map(drop))
                .unwrap_err();
            assert_eq!(err.code, code);
        };
        for (pointer, value, code) in [
            ("/version", json!(2), "graph-json"),
            (
                "/resourceSets/0/selected",
                json!("slot3"),
                "invalid-selection",
            ),
            (
                "/resourceSets/0/slots/1",
                json!("slot1"),
                "invalid-set-slots",
            ),
            ("/resourceSets/1/version", json!(2), "resource-kind"),
            ("/resourceSets/1/id", json!("G"), "duplicate-id"),
            ("/resourceEdges/0/from/node", json!("G"), "set-input-type"),
            (
                "/resourceEdges/0/from/node",
                json!("game"),
                "duplicate-choice",
            ),
            ("/resourceEdges/2/from/node", json!("work"), "cycle"),
            ("/resourceEdges/2/from/node", json!("G"), "duplicate-member"),
            ("/resources/2/reference", json!("G.tsv"), "duplicate-member"),
            (
                "/resourceEdges/0/to/port",
                json!("slot1"),
                "duplicate-resource",
            ),
        ] {
            let mut g = sets_fixture();
            *g.pointer_mut(pointer).unwrap() = value;
            reject(g, code);
        }
        let mut g = sets_fixture();
        g["resourceEdges"].as_array_mut().unwrap().pop();
        reject(g, "missing-resource");
        let mut g = sets_fixture();
        g["nodes"] = fixtures()["F01"]["nodes"].take();
        g["edges"] = fixtures()["F01"]["edges"].take();
        g["resourceInputs"] = json!([{"node":"a","port":"dictionary"}]);
        g["resourceEdges"].as_array_mut().unwrap().push(
            json!({"from":{"node":"choice","port":"out"},"to":{"node":"a","port":"dictionary"}}),
        );
        reject(g, "unsupported-set-consumer");
        let mut g = sets_fixture();
        g["resources"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"T","kind":"dictionary.file","version":1,"reference":"T.tsv"}));
        g["resourceSets"][2]["slots"] = json!(["slot1", "slot2", "slot3", "slot4"]);
        for (file, slot) in [("T", "slot3"), ("S", "slot4")] {
            g["resourceEdges"]
                .as_array_mut()
                .unwrap()
                .push(json!({"from":{"node":file,"port":"out"},"to":{"node":"work","port":slot}}));
        }
        reject(g, "set-limit");
        let mut g = sets_fixture();
        for i in 0..8 {
            let id = format!("nested{i}");
            let from = if i == 0 {
                "game".to_owned()
            } else {
                format!("nested{}", i - 1)
            };
            g["resourceSets"]
                .as_array_mut()
                .unwrap()
                .push(json!({"id":id,"kind":"dictionary.set","version":1,"slots":["slot1"]}));
            g["resourceEdges"]
                .as_array_mut()
                .unwrap()
                .push(json!({"from":{"node":from,"port":"out"},"to":{"node":id,"port":"slot1"}}));
        }
        reject(g, "set-depth");
    });
}

fn fixtures() -> Value {
    serde_json::from_str(include_str!(
        "../../../../tests/contracts/dictionary_resource_graph.json"
    ))
    .unwrap()
}
fn provider(pointer: &str, ranked: Option<&str>) -> Arc<DictionaryBindings> {
    // Deliberately contains no shared/words.tsv. Only the provider root exists.
    DictionaryBindings::open(BTreeMap::from([(
        SLOT.to_owned(),
        DictionaryBindingConfig {
            root: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/contracts"),
            reference_pointer: pointer.into(),
            max_file_bytes: 1024,
            max_total_bytes: 2048,
            max_files: 2,
            budget_ms: 5000,
            ranked_dictionary: ranked.map(str::to_owned),
            reference_list: false,
        },
    )]))
    .unwrap()
}
fn package(kind: &str) -> Package {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(format!("distribution/official/packages/{kind}.diynode"));
    Package::parse(std::fs::read(path).unwrap(), &PackageLimits::default()).unwrap()
}
fn with_catalog(test: impl FnOnce(&BTreeMap<String, &Package>, &DictionaryBindings)) {
    let kana = package("text.romaji-to-hiragana");
    let exact = package(EXACT);
    let packages = BTreeMap::from([
        ("kana".into(), &kana),
        ("a".into(), &exact),
        ("b".into(), &exact),
    ]);
    use crate::isolated_worker::{DICTIONARY_READS, WORKER_STARTS};
    let bindings = provider("/path", None);
    let before = (DICTIONARY_READS.get(), WORKER_STARTS.get());
    test(&packages, &bindings);
    assert_eq!(before, (DICTIONARY_READS.get(), WORKER_STARTS.get()));
}

#[test]
fn shared_cases_reject_before_activation() {
    with_catalog(|packages, bindings| {
        let cases = fixtures();
        for case in cases["rejections"].as_array().unwrap() {
            let mut g = cases["F01"].clone();
            for (key, v) in case["replace"].as_object().unwrap() {
                g[key] = v.clone();
            }
            if let Some(key) = case["omit"].as_str() {
                g.as_object_mut().unwrap().remove(key);
            }
            let result = GraphDocument::from_json(&g.to_string())
                .and_then(|d| d.review(packages, bindings).map(drop));
            let err = result.expect_err("accepted invalid wiring");
            assert_eq!(err.code, case["error"], "{}", case["id"]);
            assert!(!err.message.contains("other.tsv"));
        }
    });
}

#[test]
fn fan_out_and_mixed_legacy_round_trips() {
    with_catalog(|packages, bindings| {
        let mut g = fixtures()["F01"].take();
        for case in ["F01", "F02", "F03"] {
            if case == "F02" {
                g["resourceInputs"].as_array_mut().unwrap().pop();
                g["resourceEdges"].as_array_mut().unwrap().pop();
                g["nodes"][3]["config"] = json!({"path":"other.tsv"});
            }
            if case == "F03" {
                g["nodes"][3].as_object_mut().unwrap().remove("config");
            }
            let raw = g.to_string();
            assert!(Graph::from_json(&raw).is_err());
            let doc = GraphDocument::from_json(&raw).unwrap();
            let review = doc.review(packages, bindings).unwrap();
            let saved = review.source().to_json().unwrap();
            assert_eq!(serde_json::from_str::<Value>(&saved).unwrap(), g);
            let inputs = review.inputs();
            assert_eq!(inputs.len(), if case == "F01" { 2 } else { 1 });
            for (i, input) in inputs.iter().enumerate() {
                assert_eq!(input.declaration, "g");
                assert_eq!(input.consumer, Endpoint::new(["a", "b"][i], SLOT));
                assert_eq!(input.package_digest, packages["a"].digest());
                assert_eq!(input.policy_sha256.len(), 64);
            }
            let exported = review.export_v1().unwrap();
            let legacy = Graph::from_json(&exported).unwrap();
            assert_eq!(legacy.version, 1);
            assert_eq!(legacy.nodes.len(), 4);
            assert_eq!(serde_json::to_value(&legacy.edges).unwrap(), g["edges"]);
            let path = Some(json!({"path":"shared/words.tsv"}));
            assert_eq!(legacy.nodes[2].config, path);
            assert_eq!(
                legacy.nodes[3].config,
                match case {
                    "F01" => path,
                    "F02" => Some(json!({"path":"other.tsv"})),
                    _ => None,
                }
            );
            assert_eq!(
                GraphDocument::from_json(&saved)
                    .unwrap()
                    .review(packages, bindings)
                    .unwrap()
                    .export_v1()
                    .unwrap(),
                exported
            );
        }
    });
}

#[test]
fn legacy_preserves_explicit_and_omitted_configs() {
    for input in [
        include_str!("../../../../examples/graphs/dictionary-exact.json"),
        include_str!("../../../../examples/graphs/official-dictionary.json"),
    ] {
        let doc = GraphDocument::from_json(input).unwrap();
        assert_eq!(
            doc.to_json().unwrap(),
            Graph::from_json(input).unwrap().to_json().unwrap()
        );
    }
}

#[test]
fn no_implicit_grant_substitution_or_lossy_export() {
    with_catalog(|packages, bindings| {
        let mut g = fixtures()["F01"].take();
        let doc = GraphDocument::from_json(&g.to_string()).unwrap();
        let mut wrong = packages.clone();
        wrong.insert("b".into(), packages["kana"]);
        for (catalog, provider) in [
            (&wrong, bindings),
            (packages, &*provider("/other", None)),
            (packages, &DictionaryBindings::default()),
        ] {
            assert_eq!(
                doc.review(catalog, provider).err().unwrap().code,
                "unsupported-binding"
            );
        }
        g["resources"][0]["reference"] = json!("dictionary.tsv");
        let doc = GraphDocument::from_json(&g.to_string()).unwrap();
        assert_eq!(
            doc.review(packages, &provider("/path", Some("ranked.diydict")))
                .err()
                .unwrap()
                .code,
            "resource-substitution"
        );
        g["resources"].as_array_mut().unwrap().push(
            json!({"id":"unused","kind":"dictionary.file","version":1,"reference":"unused.tsv"}),
        );
        let doc = GraphDocument::from_json(&g.to_string()).unwrap();
        let review = doc.review(packages, bindings).unwrap();
        assert_eq!(review.inputs().len(), 2);
        assert_eq!(review.export_v1().unwrap_err().code, "unused-resource");
    });
}

#[test]
fn strict_syntax_and_reference_limits() {
    let mut g = fixtures()["F01"].take();
    let raw = g.to_string();
    for text in [
        raw.replace("\"version\":2", r#""version":2,"vers\u0069on":2"#),
        raw.replace("\"id\":\"g\"", r#""id":"g","unknown":null"#),
        raw.replace("\"id\":\"g\"", r#""id":null"#),
        raw.replace("\"version\":2", "\"version\":3"),
        raw.replace("\"id\":\"a\"", r#""id":"a","config":{"x":1,"x":2}"#),
    ] {
        assert_ne!(text, raw);
        assert!(GraphDocument::from_json(&text).is_err());
    }
    for path in [
        "",
        "C:/absolute",
        "..",
        "NUL.txt",
        "bad\\name",
        &"x".repeat(4097),
    ] {
        g["resources"][0]["reference"] = json!(path);
        let doc = GraphDocument::from_json(&g.to_string()).unwrap();
        assert_eq!(
            doc.review(&BTreeMap::new(), &DictionaryBindings::default())
                .err()
                .unwrap()
                .code,
            "invalid-reference"
        );
    }
}

#[test]
fn same_kind_with_an_unpinned_digest_is_not_an_official_consumer() {
    with_catalog(|packages, bindings| {
        let mut m = packages["b"].manifest().clone();
        let module = b"\0asm\x01\0\0\0";
        m.module_sha256 = super::super::module_sha256(module).unwrap();
        let copy = Package::encode(m, module, &PackageLimits::default()).unwrap();
        let mut catalog = packages.clone();
        catalog.insert("b".into(), &copy);
        let doc = GraphDocument::from_json(&fixtures()["F01"].to_string()).unwrap();
        assert_eq!(
            doc.review(&catalog, bindings).err().unwrap().code,
            "unsupported-binding"
        );
    });
}

#[test]
fn bound_untrusted_documents_before_resolution() {
    let mut g = fixtures()["F01"].take();
    let oversized = " ".repeat(MAX_BYTES + 1);
    assert_eq!(
        GraphDocument::from_json(&oversized).err().unwrap().code,
        "graph-limit"
    );
    g["resourceEdges"] = Value::Array(vec![g["resourceEdges"][0].clone(); MAX_EDGES]);
    assert_eq!(
        GraphDocument::from_json(&g.to_string()).err().unwrap().code,
        "graph-limit"
    );
}
