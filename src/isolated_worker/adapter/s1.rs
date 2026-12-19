//! Host qualification of S1 retained Workers (#109 / #255).
//!
//! Spec: docs/security/wasm-execution-classes-v1.md section 4. The Host binds
//! what it captured and verified itself: the exact Worker/runtime/module
//! hashes, the verified package's implementation identity, the Node
//! definition, the validated configuration snapshot, the execution policy and
//! the approved capabilities. Names, an "official" label, guest claims
//! or a hash supplied from outside never qualify a Node.
//!
//! A qualified resource read uses a pinned consumer and an immutable index
//! prepared for the approved Node instance. Other capabilities keep S0.
use super::*;
use serde::Serialize;

/// Evidence of one qualification. Serialized into Host status for review and
/// measurement records; it is not an authority token and is never read back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct S1Record {
    pub node_id: String,
    pub kind: String,
    pub version: u32,
    /// Verified package + runtime + definition (+ resource/network policy).
    pub implementation: String,
    /// `worker:dll:module` SHA-256 values of the Host-captured bytes.
    pub runtime: String,
    pub module_sha256: String,
    pub config_sha256: String,
    pub fuel_per_call: u64,
    pub wasm_memory_bytes: u64,
    pub walltime_ms: u64,
    pub capabilities: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::isolated_worker) enum S1Capability {
    None,
    ResourceRead,
    Unsupported,
}

/// Why a plan Node keeps the S0 path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct S1Refusal {
    pub node_id: String,
    pub reason: &'static str,
}

/// A qualification bound to the exact prepared Node and configuration of the
/// plan it was made for. Dropped with that plan: a new plan, configuration,
/// permission or catalog state requalifies from scratch.
pub(in crate::isolated_worker) struct Qualified {
    pub record: S1Record,
    pub node: WasmNode,
    pub config: Value,
    pub resource_bytes: u64,
}

/// What the Host observed of one prepared Node.
#[derive(Clone, Copy)]
struct Facts {
    verified_package: bool,
    network: bool,
    resources: bool,
    prepared_resource: bool,
    approved_capability: S1Capability,
    /// The exact configuration was validated by the guest in Host preparation.
    validated_config: bool,
    /// Finite fuel, Wasm memory, wall time and termination grace.
    bounded_policy: bool,
}
/// First reason a Node keeps the S0 path, or `None` when it qualifies.
fn refusal(facts: Facts) -> Option<&'static str> {
    let expected_capability = if facts.prepared_resource {
        S1Capability::ResourceRead
    } else {
        S1Capability::None
    };
    if !facts.verified_package {
        Some("unverified-package")
    } else if facts.network {
        Some("network-capability")
    } else if facts.resources && !facts.prepared_resource {
        Some("resource-capability")
    } else if facts.approved_capability != expected_capability {
        Some("capability-approval")
    } else if !facts.validated_config {
        Some("config-not-validated")
    } else if !facts.bounded_policy {
        Some("policy")
    } else {
        None
    }
}

/// Qualify one Node of an approved plan.
pub(in crate::isolated_worker) fn qualify(
    node_id: &str,
    node: &WasmNode,
    config: &Value,
    approved_capability: S1Capability,
) -> Result<Qualified, &'static str> {
    let dictionary = node.prepared_dictionary(config);
    if let Some(reason) = refusal(Facts {
        verified_package: node.package_identity.is_some(),
        // 推論（#310）も外部の能力として、ネットワークと同じく S1 の対象外にする。
        network: node.network.is_some() || node.has_inference(),
        resources: node.dictionary.is_some(),
        prepared_resource: dictionary.is_some(),
        approved_capability,
        validated_config: node.configs.contains(config),
        bounded_policy: node.artifact.0.policy.supports_range_pipeline(),
    }) {
        return Err(reason);
    }
    let policy = &node.artifact.0.policy;
    let runtime = dictionary
        .as_ref()
        .map_or(&node.artifact, |d| &d.consumer)
        .identity()
        .to_owned();
    let module_sha256 = runtime
        .rsplit(':')
        .next()
        .filter(|hash| hash.len() == 64)
        .ok_or("runtime-identity")?
        .to_owned();
    let implementation = node
        .permission_identity()
        .map_err(|_| "implementation-identity")?;
    let config_sha256 = sha256(&serde_json::to_vec(config).map_err(|_| "config-encoding")?)
        .map_err(|_| "config-encoding")?;
    Ok(Qualified {
        record: S1Record {
            node_id: node_id.to_owned(),
            kind: node.definition.kind.clone(),
            version: node.definition.version,
            implementation,
            runtime,
            module_sha256,
            config_sha256,
            fuel_per_call: policy.fuel_per_call.ok_or("policy")?,
            wasm_memory_bytes: policy.wasm_memory_bytes.ok_or("policy")?,
            walltime_ms: policy.walltime.ok_or("policy")?.as_millis() as u64,
            capabilities: dictionary
                .as_ref()
                .map_or_else(Vec::new, |_| vec!["resourceRead".into()]),
        },
        node: node.clone(),
        config: config.clone(),
        // #498: a shared mapping is not this Host's private memory; it is
        // bounded by the shared index budget instead of the retained bytes.
        resource_bytes: dictionary
            .filter(|d| !d.index.bytes().is_mapped())
            .map_or(0, |d| d.index.bytes().len() as u64),
    })
}

/// Qualify the Nodes of one approved plan, in plan order, up to `max_workers`
/// retained Workers. Every Node not qualified is listed with its reason.
pub(in crate::isolated_worker) fn qualify_plan<'a>(
    nodes: impl IntoIterator<Item = (&'a str, &'a WasmNode, &'a Value, S1Capability)>,
    max_workers: usize,
) -> (Vec<Qualified>, Vec<S1Refusal>) {
    select(
        nodes
            .into_iter()
            .map(|(node_id, node, config, capability)| {
                (node_id, qualify(node_id, node, config, capability))
            }),
        max_workers,
    )
}

/// Keep qualified entries in order up to `max_workers`; refuse the rest.
fn select<'a, T>(
    entries: impl IntoIterator<Item = (&'a str, Result<T, &'static str>)>,
    max_workers: usize,
) -> (Vec<T>, Vec<S1Refusal>) {
    let mut qualified = Vec::new();
    let mut refused = Vec::new();
    for (node_id, entry) in entries {
        match entry {
            Ok(_) if qualified.len() >= max_workers => refused.push(S1Refusal {
                node_id: node_id.to_owned(),
                reason: "worker-capacity",
            }),
            Ok(entry) => qualified.push(entry),
            Err(reason) => refused.push(S1Refusal {
                node_id: node_id.to_owned(),
                reason,
            }),
        }
    }
    (qualified, refused)
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUALIFIED: Facts = Facts {
        verified_package: true,
        network: false,
        resources: false,
        prepared_resource: false,
        approved_capability: S1Capability::None,
        validated_config: true,
        bounded_policy: true,
    };

    #[test]
    fn verified_bounded_nodes_require_matching_approval_and_preparation() {
        assert_eq!(refusal(QUALIFIED), None);
        let dictionary = Facts {
            resources: true,
            prepared_resource: true,
            approved_capability: S1Capability::ResourceRead,
            ..QUALIFIED
        };
        assert_eq!(refusal(dictionary), None);
        let cases = [
            (
                Facts {
                    verified_package: false,
                    ..QUALIFIED
                },
                "unverified-package",
            ),
            (
                Facts {
                    network: true,
                    ..QUALIFIED
                },
                "network-capability",
            ),
            (
                Facts {
                    resources: true,
                    ..QUALIFIED
                },
                "resource-capability",
            ),
            (
                Facts {
                    approved_capability: S1Capability::Unsupported,
                    ..QUALIFIED
                },
                "capability-approval",
            ),
            (
                Facts {
                    approved_capability: S1Capability::Unsupported,
                    ..dictionary
                },
                "capability-approval",
            ),
            (
                Facts {
                    approved_capability: S1Capability::None,
                    ..dictionary
                },
                "capability-approval",
            ),
            (
                Facts {
                    validated_config: false,
                    ..QUALIFIED
                },
                "config-not-validated",
            ),
            (
                Facts {
                    bounded_policy: false,
                    ..QUALIFIED
                },
                "policy",
            ),
        ];
        for (facts, reason) in cases {
            assert_eq!(refusal(facts), Some(reason));
        }
        // An unverified package with capabilities is refused for the package
        // first: no capability check can make it eligible.
        let unverified = Facts {
            verified_package: false,
            network: true,
            resources: true,
            ..QUALIFIED
        };
        assert_eq!(refusal(unverified), Some("unverified-package"));
    }

    #[test]
    fn the_worker_bound_refuses_excess_nodes_in_plan_order() {
        let (kept, refused) = select(
            [
                ("a", Ok(1)),
                ("b", Err("network-capability")),
                ("c", Ok(3)),
                ("d", Ok(4)),
            ],
            2,
        );
        assert_eq!(kept, vec![1, 3]);
        assert_eq!(
            refused,
            vec![
                S1Refusal {
                    node_id: "b".into(),
                    reason: "network-capability"
                },
                S1Refusal {
                    node_id: "d".into(),
                    reason: "worker-capacity"
                },
            ]
        );
        let (kept, refused) = select([("a", Ok(1))], 0);
        assert!(kept.is_empty());
        assert_eq!(refused[0].reason, "worker-capacity");
    }
}
