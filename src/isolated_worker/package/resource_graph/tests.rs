use super::*;
use crate::isolated_worker::{adapter::DictionaryBindingConfig, package::PackageLimits};
use std::{path::PathBuf, sync::Arc};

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
