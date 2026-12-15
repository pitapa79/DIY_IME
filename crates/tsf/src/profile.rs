use std::{
    ffi::OsString,
    fs::OpenOptions,
    io::{self, Read},
    os::windows::{
        ffi::OsStringExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

use diy_ime2_ime_host::external::GraphSelection;
use diy_ime2_runtime::graph::{Endpoint, Graph};
use serde::Deserialize;
use windows::Win32::{
    Foundation::HANDLE,
    Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT},
    System::Com::CoTaskMemFree,
    UI::Shell::{FOLDERID_LocalAppData, KF_FLAG_DEFAULT, SHGetKnownFolderPath},
};

use crate::keymap::{Command, Key, Keymap};

const MAX_PROFILE_BYTES: u64 = 1024 * 1024;

pub(crate) struct SavedProfile {
    pub(crate) selection: GraphSelection,
    pub(crate) keymap: Keymap,
}

/// 版1: 確定文字列・候補の出口をグラフの外で指定していた旧形式。読み込みだけ互換維持する。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileDocumentV1 {
    graph: Graph,
    text: Endpoint,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    candidates: Option<Endpoint>,
    keys: Bindings,
}

/// 版2: 出口はグラフ内のIME出力ノードへの接続で表す（設計思想 9）。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileDocumentV2 {
    graph: serde_json::Value,
    keys: Bindings,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bindings {
    preedit: Vec<Binding>,
    candidates: Vec<Binding>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    key: Key,
    command: Command,
}

fn invalid_profile() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid saved IME profile")
}

pub(crate) fn load() -> io::Result<(PathBuf, Option<SavedProfile>)> {
    let local_data = unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_DEFAULT, HANDLE::default())
            .map_err(io::Error::other)?;
        let directory = OsString::from_wide(path.as_wide());
        CoTaskMemFree(Some(path.0.cast()));
        PathBuf::from(directory)
    };
    load_from(local_data.join("DIY_IME2"))
}

pub(crate) fn load_from(root: PathBuf) -> io::Result<(PathBuf, Option<SavedProfile>)> {
    if !root.is_absolute() {
        return Err(invalid_profile());
    }
    let saved = read(&root.join("ime-profile.json"))?;
    Ok((root, saved))
}

fn read(path: &Path) -> io::Result<Option<SavedProfile>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || metadata.len() > MAX_PROFILE_BYTES
    {
        return Err(invalid_profile());
    }
    let mut bytes = Vec::new();
    file.take(MAX_PROFILE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PROFILE_BYTES {
        return Err(invalid_profile());
    }
    decode(&bytes).map(Some)
}

fn decode(bytes: &[u8]) -> io::Result<SavedProfile> {
    diy_ime2_runtime::unique_json::check(bytes).map_err(|_| invalid_profile())?;
    let mut value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| invalid_profile())?;
    let version = value
        .as_object_mut()
        .and_then(|object| object.remove("version"))
        .and_then(|version| version.as_u64())
        .ok_or_else(invalid_profile)?;
    let (selection, keys) = match version {
        1 => {
            let document: ProfileDocumentV1 =
                serde_json::from_value(value).map_err(|_| invalid_profile())?;
            let contains_port_node = |endpoint: &Endpoint| {
                !endpoint.port.trim().is_empty()
                    && document
                        .graph
                        .nodes
                        .iter()
                        .any(|node| node.id == endpoint.node)
            };
            if document.graph.version != 1
                || !contains_port_node(&document.text)
                || document.candidates.as_ref().is_some_and(|endpoint| {
                    endpoint == &document.text || !contains_port_node(endpoint)
                })
            {
                return Err(invalid_profile());
            }
            (
                GraphSelection {
                    original: None,
                    ui: Default::default(),
                    segments: None,
                    graph: document.graph,
                    text: document.text,
                    candidates: document.candidates,
                    preedit: None,
                },
                document.keys,
            )
        }
        2 => {
            let document: ProfileDocumentV2 =
                serde_json::from_value(value).map_err(|_| invalid_profile())?;
            let selection =
                GraphSelection::from_document(document.graph).ok_or_else(invalid_profile)?;
            (selection, document.keys)
        }
        _ => return Err(invalid_profile()),
    };
    let bindings = |entries: Vec<Binding>| {
        entries
            .into_iter()
            .map(|entry| (entry.key, entry.command))
            .collect()
    };
    let keymap = Keymap::new(bindings(keys.preedit), bindings(keys.candidates))
        .ok_or_else(invalid_profile)?;
    Ok(SavedProfile { selection, keymap })
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn document() -> Value {
        json!({
            "version": 1,
            "graph": {
                "version": 1,
                "nodes": [{"id": "input", "kind": "input.text", "version": 1}],
                "edges": []
            },
            "text": {"node": "input", "port": "out"},
            "candidates": null,
            "keys": {
                "preedit": [{"key": "up", "command": "convert"}],
                "candidates": [{"key": "down", "command": "nextCandidate"}]
            }
        })
    }

    #[test]
    fn saved_editor_fields_decode_together() {
        let profile = decode(document().to_string().as_bytes()).unwrap();
        assert_eq!(profile.selection.text, Endpoint::new("input", "out"));
        assert!(profile.selection.candidates.is_none());
        assert_eq!(
            profile.keymap.command(Key::Up, false),
            Some(Command::Convert)
        );
        assert_eq!(
            profile.keymap.command(Key::Down, true),
            Some(Command::NextCandidate)
        );
    }

    fn document_v2(nodes: Value, edges: Value) -> Value {
        json!({
            "version": 2,
            "graph": {"version": 1, "nodes": nodes, "edges": edges},
            "keys": {"preedit": [], "candidates": []}
        })
    }

    #[test]
    fn version_two_takes_outputs_from_the_ime_output_node() {
        let nodes = json!([
            {"id": "input", "kind": "input.text", "version": 1},
            {"id": "dictionary", "kind": "text.dictionary-exact", "version": 1},
            {"id": "ime", "kind": "ime.output", "version": 1}
        ]);
        let edges = json!([
            {"from": {"node": "input", "port": "out"}, "to": {"node": "dictionary", "port": "in"}},
            {"from": {"node": "dictionary", "port": "text"}, "to": {"node": "ime", "port": "text"}},
            {"from": {"node": "dictionary", "port": "out"}, "to": {"node": "ime", "port": "candidates"}}
        ]);
        let profile = decode(document_v2(nodes, edges).to_string().as_bytes()).unwrap();
        assert_eq!(profile.selection.text, Endpoint::new("dictionary", "text"));
        assert_eq!(
            profile.selection.candidates,
            Some(Endpoint::new("dictionary", "out"))
        );
    }

    #[test]
    fn version_two_requires_one_connected_ime_output_node() {
        let input = json!({"id": "input", "kind": "input.text", "version": 1});
        let ime = |id: &str| json!({"id": id, "kind": "ime.output", "version": 1});
        let to = |node: &str, port: &str| json!({"from": {"node": "input", "port": "out"}, "to": {"node": node, "port": port}});
        for (nodes, edges) in [
            (json!([input]), json!([])),
            (json!([input, ime("ime")]), json!([])),
            (json!([input, ime("ime")]), json!([to("ime", "candidates")])),
            (
                json!([input, ime("a"), ime("b")]),
                json!([to("a", "text"), to("b", "text")]),
            ),
            (
                json!([input, ime("ime")]),
                json!([to("ime", "text"), to("ime", "candidates")]),
            ),
        ] {
            let rejected = document_v2(nodes, edges);
            assert!(
                decode(rejected.to_string().as_bytes()).is_err(),
                "{rejected}"
            );
        }
    }

    #[test]
    fn wired_profiles_keep_every_declaration_in_the_host_request() {
        let single: Value = serde_json::from_str(include_str!(
            "../../../tests/contracts/dictionary_resource_graph.json"
        ))
        .unwrap();
        let set: Value = serde_json::from_str(include_str!(
            "../../../tests/contracts/dictionary_set_search.json"
        ))
        .unwrap();
        for (mut graph, source) in [(single["F01"].clone(), "a"), (set, "merge")] {
            graph["nodes"]
                .as_array_mut()
                .unwrap()
                .push(json!({"id":"ime","kind":"ime.output","version":1}));
            for (node, port) in [("kana", "text"), (source, "candidates")] {
                graph["edges"].as_array_mut().unwrap().push(
                    json!({"from":{"node":node,"port":"out"},"to":{"node":"ime","port":port}}),
                );
            }
            let mut saved = document_v2(json!([]), json!([]));
            saved["graph"] = graph.clone();
            let request = decode(saved.to_string().as_bytes())
                .unwrap()
                .selection
                .prepare_request()
                .unwrap();
            assert_eq!(request, json!({"method":"prepare","graph":graph}));
            for name in ["resourceEdges", "resources", "resourceInputs"] {
                let mut broken = saved.clone();
                broken["graph"].as_object_mut().unwrap().remove(name);
                assert!(decode(broken.to_string().as_bytes()).is_err());
            }
            let ambiguous =
                saved
                    .to_string()
                    .replacen("\"resources\":", "\"resources\":[],\"resources\":", 1);
            assert!(decode(ambiguous.as_bytes()).is_err());
            saved["graph"]["version"] = json!(1);
            assert!(decode(saved.to_string().as_bytes()).is_err());
        }
    }

    #[test]
    fn invalid_saved_profiles_are_rejected() {
        let mut absent_candidates = document();
        absent_candidates
            .as_object_mut()
            .unwrap()
            .remove("candidates");
        let mut unsupported = document();
        unsupported["version"] = json!(3);
        let mut outside_endpoints_in_v2 = document();
        outside_endpoints_in_v2["version"] = json!(2);
        let mut executable = document();
        executable["executable"] = json!("outside.exe");
        let mut key_conflict = document();
        key_conflict["keys"]["preedit"] = json!([
            {"key": "up", "command": "convert"}, {"key": "up", "command": "commit"}
        ]);
        for rejected in [
            absent_candidates,
            unsupported,
            outside_endpoints_in_v2,
            executable,
            key_conflict,
        ] {
            assert!(
                decode(rejected.to_string().as_bytes()).is_err(),
                "{rejected}"
            );
        }
    }

    #[test]
    fn reload_reads_new_snapshot_and_removal_selects_default() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "diy-ime-profile-{}-{unique}.json",
            std::process::id()
        ));
        let contents = document().to_string();
        let first = read(&path).unwrap();
        assert!(first.is_none());
        std::fs::write(&path, contents).unwrap();
        let active = read(&path).unwrap().unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(read(&path).unwrap().is_none());
        assert_eq!(
            active.keymap.command(Key::Up, false),
            Some(Command::Convert)
        );
    }
}
