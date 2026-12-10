//! 処理ノードから呼べるローカル推論の束縛（#310 第4段階、仕様は
//! docs/security/local-inference-proposal.md）。
//!
//! 束縛（どのモデルを、どの上限で使うか）は起動側が固定する。ノードはマニフェストで
//! `inference.use` と束縛名を宣言し、利用者がノードごとに同意してから使える。同意の対象には
//! 束縛名・モデルのSHA-256・モデル設定・上限値を含める。
//!
//! 呼び出しはネットワークと同じ封筒（`{"call":{binding,body,continuation}}`）で、束縛名が
//! このノードの推論の束縛なら推論として扱う。`body` は推論Workerへの要求（verify /
//! generate）のJSONで、応答のJSONを `response` として再開時に渡す。推論Workerは束縛ごとに
//! 1つを常駐させ、要求は1つずつ順に処理する。

use super::{fail, sha256};
use crate::{
    execution_control::CancellationToken,
    isolated_worker::inference::{
        InferenceError, InferenceLaunch, InferencePolicy, InferenceWorker,
    },
    node::CoreError,
};
use diy_ime2_inference::{
    protocol::{Request, Response},
    registry,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InferenceLimits {
    /// 1回の実行（ノードの1回の処理）で呼べる回数。
    pub max_calls: u32,
    /// 1回の要求の大きさの上限（バイト）。
    pub max_request_bytes: usize,
    pub max_continuation_bytes: usize,
    /// 1回の要求の期限。
    pub request_ms: u64,
    /// 1回の実行での推論の合計時間。
    pub budget_ms: u64,
}

impl InferenceLimits {
    fn validate(&self) -> Result<(), CoreError> {
        if self.max_calls == 0
            || self.max_request_bytes == 0
            || self.max_request_bytes > diy_ime2_inference::protocol::MAX_FRAME_BYTES
            || self.max_continuation_bytes == 0
            || self.request_ms == 0
            || self.budget_ms == 0
            || self.request_ms > self.budget_ms
            || Instant::now()
                .checked_add(Duration::from_millis(self.budget_ms))
                .is_none()
        {
            return Err(fail("inference-config", "invalid inference limits"));
        }
        Ok(())
    }
}

/// 起動側が固定する1つの束縛。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InferenceBindingConfig {
    /// 登録済みモデルの SHA-256。
    pub model: String,
    pub threads: u32,
    pub context: u32,
    pub memory_bytes: usize,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InferenceConfiguration {
    pub bindings: BTreeMap<String, InferenceBindingConfig>,
    pub limits: InferenceLimits,
}

/// ホストの起動設定の `inference`。束縛と上限に加え、ホストが決める場所を持つ。
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InferenceHostConfiguration {
    pub bindings: BTreeMap<String, InferenceBindingConfig>,
    pub limits: InferenceLimits,
    pub workspace: PathBuf,
    pub data: PathBuf,
    pub worker: PathBuf,
    pub runtime: PathBuf,
}

impl InferenceHostConfiguration {
    pub fn open(self) -> Result<Arc<InferenceProvider>, CoreError> {
        for path in [&self.workspace, &self.data, &self.worker, &self.runtime] {
            if !path.is_absolute() {
                return Err(fail(
                    "inference-config",
                    "absolute inference paths required",
                ));
            }
        }
        InferenceProvider::open(
            InferenceConfiguration {
                bindings: self.bindings,
                limits: self.limits,
            },
            InferenceHostPaths {
                workspace: self.workspace,
                data: self.data,
                worker: self.worker,
                runtime: self.runtime,
            },
        )
    }
}

/// 推論Workerの起動に使う、ホストが決める場所（設定ファイルからは受け取らない）。
#[derive(Clone, Debug)]
pub struct InferenceHostPaths {
    /// Worker専用キャッシュを作る作業フォルダー（Wasm Workerと同じ）。
    pub workspace: PathBuf,
    /// モデル登録簿のあるデータフォルダー（`<data>/models`）。
    pub data: PathBuf,
    pub worker: PathBuf,
    pub runtime: PathBuf,
}

struct Binding {
    name: String,
    config: InferenceBindingConfig,
    profile: String,
    model_name: String,
    worker: Mutex<Option<InferenceWorker>>,
}

pub struct InferenceProvider {
    paths: InferenceHostPaths,
    bindings: BTreeMap<String, Arc<Binding>>,
    limits: InferenceLimits,
}

impl InferenceProvider {
    /// 設定を検査する。束縛のモデルは登録簿にあり、複製が存在しなければならない。
    /// ここではWorkerを起動しない（最初の呼び出しで起動する）。
    pub fn open(
        config: InferenceConfiguration,
        paths: InferenceHostPaths,
    ) -> Result<Arc<Self>, CoreError> {
        config.limits.validate()?;
        if config.bindings.is_empty() || config.bindings.len() > 8 {
            return Err(fail("inference-config", "invalid inference binding count"));
        }
        let mut bindings = BTreeMap::new();
        for (name, binding) in config.bindings {
            if name.is_empty()
                || name.len() > 64
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            {
                return Err(fail("inference-config", "invalid inference binding name"));
            }
            if !(1..=16).contains(&binding.threads)
                || !(64..=4096).contains(&binding.context)
                || binding.memory_bytes < 64 * 1024 * 1024
            {
                return Err(fail("inference-config", "invalid inference binding policy"));
            }
            let record = registry::find(&paths.data, &binding.model)
                .map_err(|_| fail("inference-config", "model registry unavailable"))?
                .ok_or_else(|| fail("inference-config", "inference model is not registered"))?;
            let copy = registry::model_path(&paths.data, &record.sha256)
                .ok_or_else(|| fail("inference-config", "invalid model hash"))?;
            if !copy.is_file() {
                return Err(fail("inference-config", "registered model copy is missing"));
            }
            bindings.insert(
                name.clone(),
                Arc::new(Binding {
                    name,
                    config: binding,
                    profile: record.profile,
                    model_name: record.name,
                    worker: Mutex::new(None),
                }),
            );
        }
        Ok(Arc::new(Self {
            paths,
            bindings,
            limits: config.limits,
        }))
    }

    pub fn binding_names(&self) -> impl Iterator<Item = &str> {
        self.bindings.keys().map(String::as_str)
    }

    /// ノードが宣言した `inference.use` の束縛を取り込み、同意の対象を作る。
    pub(in crate::isolated_worker) fn capture(
        self: &Arc<Self>,
        capabilities: &[(String, String)],
    ) -> Result<Option<InferencePlans>, CoreError> {
        let declared: BTreeSet<_> = capabilities
            .iter()
            .filter(|(id, _)| id == "inference.use")
            .map(|(_, binding)| binding.clone())
            .collect();
        if declared.is_empty() {
            return Ok(None);
        }
        let mut plans = BTreeMap::new();
        for name in declared {
            let binding = self.bindings.get(&name).ok_or_else(|| {
                fail(
                    "package-capability",
                    "inference binding is not configured by the Host",
                )
            })?;
            plans.insert(name, binding.clone());
        }
        let descriptions: Vec<_> = plans
            .values()
            .map(|binding| self.describe(binding))
            .collect();
        let identity = sha256(
            &serde_json::to_vec(&descriptions)
                .map_err(|_| fail("inference-config", "inference proof encoding failed"))?,
        )?;
        Ok(Some(InferencePlans {
            provider: self.clone(),
            plans,
            identity,
        }))
    }

    fn describe(&self, binding: &Binding) -> InferenceUseDescription {
        InferenceUseDescription {
            binding: binding.name.clone(),
            model: binding.config.model.clone(),
            model_name: binding.model_name.clone(),
            profile: binding.profile.clone(),
            threads: binding.config.threads,
            context: binding.config.context,
            memory_bytes: binding.config.memory_bytes,
            limits: self.limits.clone(),
        }
    }

    fn worker_for<'a>(
        &self,
        binding: &'a Binding,
    ) -> Result<std::sync::MutexGuard<'a, Option<InferenceWorker>>, CoreError> {
        let mut worker = binding.worker.lock().unwrap_or_else(|p| p.into_inner());
        if worker.is_none() {
            let model = registry::model_path(&self.paths.data, &binding.config.model)
                .ok_or_else(|| fail("inference-config", "invalid model hash"))?;
            let started = InferenceWorker::start(
                InferenceLaunch {
                    workspace: &self.paths.workspace,
                    worker: &self.paths.worker,
                    runtime: &self.paths.runtime,
                    model: &model,
                    model_sha256: &binding.config.model,
                    profile: &binding.profile,
                },
                InferencePolicy {
                    memory_bytes: binding.config.memory_bytes,
                    request_timeout: Duration::from_millis(self.limits.request_ms),
                    threads: binding.config.threads,
                    context: binding.config.context,
                    ..InferencePolicy::default()
                },
            )
            .map_err(|_| fail("inference-unavailable", "inference worker did not start"))?;
            *worker = Some(started);
        }
        Ok(worker)
    }
}

/// 同意画面に出す推論の利用の説明。同意の対象（subject）にも含める。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InferenceUseDescription {
    pub binding: String,
    pub model: String,
    pub model_name: String,
    pub profile: String,
    pub threads: u32,
    pub context: u32,
    pub memory_bytes: usize,
    pub limits: InferenceLimits,
}

#[derive(Clone)]
pub(in crate::isolated_worker) struct InferencePlans {
    provider: Arc<InferenceProvider>,
    plans: BTreeMap<String, Arc<Binding>>,
    pub identity: String,
}

impl InferencePlans {
    pub fn descriptions(&self) -> Vec<InferenceUseDescription> {
        self.plans
            .values()
            .map(|binding| self.provider.describe(binding))
            .collect()
    }
    pub fn same_proof(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.provider, &other.provider) && self.identity == other.identity
    }
    pub fn handles(&self, binding: &str) -> bool {
        self.plans.contains_key(binding)
    }
    pub(super) fn execution(&self) -> Result<InferenceExecution<'_>, CoreError> {
        Ok(InferenceExecution {
            plans: self,
            calls: 0,
            deadline: Instant::now()
                .checked_add(Duration::from_millis(self.provider.limits.budget_ms))
                .ok_or_else(|| fail("inference-config", "inference budget unavailable"))?,
        })
    }
}

pub(super) struct InferenceExecution<'a> {
    plans: &'a InferencePlans,
    calls: u32,
    deadline: Instant,
}

impl InferenceExecution<'_> {
    pub fn check(&self, cancel: &CancellationToken) -> Result<(), CoreError> {
        if cancel.is_cancelled() {
            return Err(fail("worker-cancelled", "inference invocation cancelled"));
        }
        if Instant::now() >= self.deadline {
            return Err(fail("inference-deadline", "inference budget exceeded"));
        }
        Ok(())
    }

    pub fn handles(&self, binding: &str) -> bool {
        self.plans.handles(binding)
    }

    /// 1つの推論要求を実行する。取消・期限・同意の撤回は前後で確かめ、遅れて届いた
    /// 結果は返さない。
    pub fn exchange(
        &mut self,
        call: super::wire::NetworkCall,
        cancel: &CancellationToken,
        check: &mut dyn FnMut() -> Result<(), CoreError>,
    ) -> Result<(serde_json::Value, Response), CoreError> {
        self.check(cancel)?;
        check()?;
        let limits = &self.plans.provider.limits;
        let continuation_bytes = serde_json::to_vec(&call.continuation)
            .map_err(|_| fail("worker-reply", "continuation encoding failed"))?
            .len();
        if self.calls >= limits.max_calls
            || continuation_bytes > limits.max_continuation_bytes
            || call.body.len() > limits.max_request_bytes
        {
            return Err(fail("inference-limit", "inference call exceeds limits"));
        }
        let binding = self.plans.plans.get(&call.binding).ok_or_else(|| {
            fail(
                "package-capability",
                "inference binding is not part of this verified proof",
            )
        })?;
        let request: Request = serde_json::from_slice(&call.body)
            .map_err(|_| fail("worker-reply", "invalid inference request"))?;
        request
            .validate()
            .map_err(|_| fail("worker-reply", "invalid inference request"))?;
        self.calls += 1;
        let mut worker = self.plans.provider.worker_for(binding)?;
        self.check(cancel)?;
        check()?;
        let running = worker
            .as_mut()
            .ok_or_else(|| fail("inference-unavailable", "inference worker unavailable"))?;
        let response = match running.request(&request) {
            Ok(response) => response,
            Err(error) => {
                // 期限切れ・通信異常の Worker は終了済み。次の呼び出しで新しく起動する。
                worker.take();
                return Err(match error {
                    InferenceError::Deadline => {
                        fail("inference-deadline", "inference request deadline elapsed")
                    }
                    _ => fail("inference-unavailable", "inference worker failed"),
                });
            }
        };
        drop(worker);
        self.check(cancel)?;
        check()?;
        Ok((call.continuation, response))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> InferenceLimits {
        InferenceLimits {
            max_calls: 4,
            max_request_bytes: 4096,
            max_continuation_bytes: 4096,
            request_ms: 500,
            budget_ms: 2000,
        }
    }

    fn paths(data: PathBuf) -> InferenceHostPaths {
        InferenceHostPaths {
            workspace: PathBuf::from(env!("CARGO_MANIFEST_DIR")),
            data,
            worker: PathBuf::from("worker.exe"),
            runtime: PathBuf::from("runtime"),
        }
    }

    #[test]
    fn limits_and_bindings_are_validated_without_starting_anything() {
        let mut invalid = limits();
        invalid.request_ms = 5000;
        assert!(invalid.validate().is_err());
        assert!(limits().validate().is_ok());
        let data = std::env::temp_dir().join(format!("diy-ime-inference-{}", std::process::id()));
        let binding = InferenceBindingConfig {
            model: "0".repeat(64),
            threads: 4,
            context: 512,
            memory_bytes: 1 << 30,
        };
        let config = |name: &str, binding: InferenceBindingConfig| InferenceConfiguration {
            bindings: [(name.to_string(), binding)].into(),
            limits: limits(),
        };
        // 登録されていないモデルの束縛は開けない。
        assert!(
            InferenceProvider::open(config("zenz", binding.clone()), paths(data.clone())).is_err()
        );
        assert!(
            InferenceProvider::open(config("../bad", binding.clone()), paths(data.clone()))
                .is_err()
        );
        let mut threads = binding.clone();
        threads.threads = 0;
        assert!(InferenceProvider::open(config("zenz", threads), paths(data.clone())).is_err());
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn configuration_json_is_strict() {
        let json = r#"{"bindings":{"zenz":{"model":"00","threads":4,"context":512,"memoryBytes":1073741824}},
            "limits":{"maxCalls":4,"maxRequestBytes":4096,"maxContinuationBytes":4096,"requestMs":500,"budgetMs":2000}}"#;
        assert!(serde_json::from_str::<InferenceConfiguration>(json).is_ok());
        let unknown = json.replace("\"threads\":4", "\"threads\":4,\"gpu\":true");
        assert!(serde_json::from_str::<InferenceConfiguration>(&unknown).is_err());
    }
}
