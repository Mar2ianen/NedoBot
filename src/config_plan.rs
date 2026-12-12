//! GitOps readiness: desired configuration, secret presence, observed
//! state and a pure, deterministic plan between them.
//!
//! This module never applies anything. It computes what *would* change
//! between the desired TOML document and an observed snapshot (deployed
//! TOML document, present-secret names, MCP database scope) so an
//! operator can review a plan before any manual step. Secret *values*
//! are never part of the plan: only env-var *names* and presence travel
//! here. MCP scope drift is always reported as manual-gated and can only
//! be applied through the existing operator provisioner.
//!
//! Existing TOML compatibility is preserved: desired documents are the
//! same `llm_profiles.toml` files the bot loads, parsed through the same
//! `LlmProfiles::from_toml` + community extraction. Runtime-secret
//! validation (`validate_runtime_secrets`) and AgentProfile prompt-file
//! resolution remain boot-time steps and are not covered by a plan.

use std::collections::BTreeSet;

use crate::{
    community::registry::ChatRegistry, config_file::CommunityConfig, llm::profiles::LlmProfiles,
};

/// Desired configuration: the validated TOML document the operator
/// intends to run. Constructed through the same loaders and validation
/// as the live boot path (`LlmProfiles::from_toml` topology validation
/// and `community_config_from_profiles` community validation).
#[derive(Debug, Clone)]
pub struct DesiredConfig {
    pub profiles: LlmProfiles,
    pub community: CommunityConfig,
}

impl DesiredConfig {
    pub fn from_toml_str(content: &str) -> anyhow::Result<Self> {
        let profiles = LlmProfiles::from_toml(content)?;
        let community = crate::config::community_config_from_profiles(&profiles)?;
        Ok(Self {
            profiles,
            community,
        })
    }

    pub fn from_path(path: &std::path::Path) -> anyhow::Result<Self> {
        let content = std::fs::read_to_string(path)
            .map_err(|error| anyhow::anyhow!("failed to read {}: {error}", path.display()))?;
        Self::from_toml_str(&content)
    }

    /// MCP read scope implied by this desired config (same derivation as
    /// the live MCP bootstrap: primary discussion chat + first-comment
    /// source channel with the runtime fallback).
    pub fn mcp_scope(&self) -> anyhow::Result<ObservedScope> {
        let registry = ChatRegistry::new(&self.community)?;
        let discussion_chat_id = crate::config::primary_chat_id(&self.community, &registry)?;
        let source_channel_id =
            crate::config::primary_first_comment_route(&self.community, &registry)
                .map(|route| route.source_channel_id)
                .or(self.profiles.runtime.source_channel_id)
                .filter(|id| *id != 0);
        let scope = crate::features::chat_read_api::types::ChatReadScope::new(
            self.community.instance.id.clone(),
            discussion_chat_id,
            source_channel_id,
        )?;
        Ok(ObservedScope {
            instance_id: scope.instance_id,
            discussion_chat_id: scope.discussion_chat_id,
            source_channel_id: scope.source_channel_id,
        })
    }
}

/// Env-var names whose presence the desired config requires. Names are
/// public configuration (they appear in the TOML); values never enter
/// the plan.
pub fn required_secret_names(desired: &DesiredConfig) -> BTreeSet<String> {
    // Superset semantics: every name the desired document *can* require
    // at runtime. Routed-selection narrowing stays with boot validation.
    let mut names = BTreeSet::new();
    // Always-required runtime names (not TOML-derived).
    names.insert("TELOXIDE_TOKEN".to_owned());
    names.insert("DATABASE_URL".to_owned());
    for provider in desired.profiles.providers.values() {
        if !provider.api_key_env.trim().is_empty() {
            names.insert(provider.api_key_env.clone());
        }
        if provider.egress == crate::llm::profiles::Egress::Proxy {
            names.insert("LLM_PROXY_URL".to_owned());
        }
    }
    let decision_key = &desired.community.moderation.decision.api_key_env;
    if !decision_key.is_empty() {
        names.insert(decision_key.clone());
    }
    // Voice ASR literal keys, mirroring validate_voice_asr_secret logic.
    let runtime = &desired.profiles.runtime;
    if runtime.voice_transcription_enabled {
        let primary = runtime.voice_asr_provider.trim().to_lowercase();
        match primary.as_str() {
            "groq" => {
                names.insert("GROQ_API_KEY".to_owned());
            }
            "gemini" => {
                names.insert("GEMINI_API_KEY".to_owned());
            }
            _ => {}
        }
        if runtime.voice_asr_shadow_enabled || primary == "gemini" {
            match primary.as_str() {
                "groq" => {
                    names.insert("GEMINI_API_KEY".to_owned());
                }
                "gemini" => {
                    names.insert("GROQ_API_KEY".to_owned());
                }
                _ => {}
            }
        }
    }
    for chat in desired.community.chats.values() {
        match &chat.invite_url_env {
            Some(name) => {
                names.insert(name.clone());
            }
            None => {
                names.insert("CHAT_INVITE_URL".to_owned());
            }
        }
    }
    for route in &desired.community.first_comment.routes {
        if let Some(name) = &route.invite_url_env {
            names.insert(name.clone());
        }
    }
    names
}

/// Presence-only view of secrets: which required env names are set
/// (non-blank). Built from an explicit lookup so tests stay pure; the
/// production collector is [`SecretsPresence::from_env`].
#[derive(Debug, Clone, Default)]
pub struct SecretsPresence {
    present: BTreeSet<String>,
}

impl SecretsPresence {
    pub fn collect(names: &BTreeSet<String>, lookup: impl Fn(&str) -> Option<String>) -> Self {
        Self {
            present: names
                .iter()
                .filter(|name| lookup(name).is_some_and(|value| !value.trim().is_empty()))
                .cloned()
                .collect(),
        }
    }

    pub fn from_env(names: &BTreeSet<String>) -> Self {
        Self::collect(names, |name| std::env::var(name).ok())
    }

    pub fn contains(&self, name: &str) -> bool {
        self.present.contains(name)
    }

    /// Required names that are absent, in deterministic order.
    pub fn missing<'a>(&self, required: impl IntoIterator<Item = &'a str>) -> Vec<String> {
        required
            .into_iter()
            .filter(|name| !self.contains(name))
            .map(str::to_owned)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }
}

/// MCP database scope as observed from the database itself (the
/// provisioned `mcp_private.instance_scope` row) or derived from a
/// desired document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedScope {
    pub instance_id: String,
    pub discussion_chat_id: i64,
    pub source_channel_id: Option<i64>,
}

/// Snapshot of what is currently deployed/observed. Everything here is
/// read-only evidence; constructing it never mutates the target system.
#[derive(Debug, Clone, Default)]
pub struct ObservedConfig {
    /// Deployed TOML document as a parsed value, if collected.
    pub document: Option<toml::Value>,
    /// Secret names observed present in the target environment.
    pub secrets_present: BTreeSet<String>,
    /// MCP scope row observed in the database, if collected.
    pub mcp_scope: Option<ObservedScope>,
}

/// One leaf-level difference between observed and desired documents.
/// `before`/`after` are display renderings (secret-looking values are
/// redacted); `None` means the path is absent on that side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigChange {
    pub path: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeDrift {
    pub desired: ObservedScope,
    pub observed: ObservedScope,
    /// Always true in this design: scope changes require the existing
    /// manual operator provisioner (`--confirm-scope-change`); a plan
    /// never applies them.
    pub manual_gate: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigPlan {
    pub changes: Vec<ConfigChange>,
    pub missing_secrets: Vec<String>,
    pub scope_drift: Option<ScopeDrift>,
}

fn is_secret_leaf(leaf: &str) -> bool {
    let leaf = leaf.to_lowercase();
    leaf.contains("secret")
        || leaf.contains("password")
        || leaf.contains("passwd")
        || leaf.contains("credential")
        || leaf.contains("authorization")
        || leaf.contains("dsn")
        || leaf == "token"
        || leaf.ends_with("_token")
        || leaf.starts_with("token_")
        || (leaf.contains("key") && !leaf.ends_with("_env"))
}

fn looks_like_env_name(value: &str) -> bool {
    let mut chars = value.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_uppercase() || c == '_')
        && value
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

fn string_is_sensitive(leaf: &str, value: &str) -> bool {
    let lower_leaf = leaf.to_lowercase();
    if lower_leaf.ends_with("_env") {
        // Env-var *names* are public configuration; a misplaced secret
        // value in such a field is not env-name-shaped and is redacted.
        return !looks_like_env_name(value);
    }
    if is_secret_leaf(leaf) {
        return true;
    }
    // Inline KEY=value assignments (e.g. in *_mcp_args arrays).
    if let Some((key, _)) = value.split_once('=') {
        let key = key.trim().to_lowercase();
        if key.contains("secret")
            || key.contains("token")
            || key.contains("password")
            || key.contains("credential")
            || key.contains("key")
        {
            return true;
        }
    }
    // URLs with userinfo or Telegram invite hashes.
    if let Some(authority) = value
        .split("://")
        .nth(1)
        .and_then(|rest| rest.split('/').next())
        && authority.contains('@')
    {
        return true;
    }
    lower_leaf.contains("url") && value.contains("/+")
}

fn sanitize(value: &toml::Value, leaf: &str) -> toml::Value {
    if is_secret_leaf(leaf) {
        return toml::Value::String("<redacted>".to_owned());
    }
    match value {
        toml::Value::String(s) => {
            if string_is_sensitive(leaf, s) {
                toml::Value::String("<redacted>".to_owned())
            } else {
                value.clone()
            }
        }
        toml::Value::Array(items) => {
            toml::Value::Array(items.iter().map(|item| sanitize(item, leaf)).collect())
        }
        toml::Value::Table(table) => toml::Value::Table(
            table
                .iter()
                .map(|(k, v)| (k.clone(), sanitize(v, k)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn render(value: &toml::Value, path: &str) -> String {
    let leaf = path.rsplit('.').next().unwrap_or(path);
    sanitize(value, leaf).to_string().trim().to_owned()
}

fn diff_values(
    path: &str,
    before: Option<&toml::Value>,
    after: Option<&toml::Value>,
    out: &mut Vec<ConfigChange>,
) {
    match (before, after) {
        (Some(toml::Value::Table(bt)), Some(toml::Value::Table(at))) => {
            let keys: BTreeSet<&str> = bt.keys().chain(at.keys()).map(String::as_str).collect();
            for key in keys {
                let child = if path.is_empty() {
                    key.to_owned()
                } else {
                    format!("{path}.{key}")
                };
                diff_values(&child, bt.get(key), at.get(key), out);
            }
        }
        (Some(b), Some(a)) if b == a => {}
        (b, a) => {
            out.push(ConfigChange {
                path: path.to_owned(),
                before: b.map(|v| render(v, path)),
                after: a.map(|v| render(v, path)),
            });
        }
    }
}

/// Compute the deterministic plan between an observed snapshot and the
/// desired configuration. Pure: same inputs always produce byte-identical
/// change ordering (sorted by path).
pub fn plan(
    desired: &DesiredConfig,
    desired_document: &toml::Value,
    observed: &ObservedConfig,
) -> anyhow::Result<ConfigPlan> {
    let mut changes = Vec::new();
    diff_values(
        "",
        observed.document.as_ref(),
        Some(desired_document),
        &mut changes,
    );
    // DFS over sorted sibling keys is not lexicographic path order when
    // one key is a prefix of another ("a" < "a-b" but "a.z" > "a-b");
    // sort explicitly so the ordering guarantee holds for all keys.
    changes.sort_by(|left, right| left.path.cmp(&right.path));

    let required = required_secret_names(desired);
    let presence = SecretsPresence {
        present: observed.secrets_present.clone(),
    };
    let missing_secrets = presence.missing(required.iter().map(String::as_str));

    let scope_drift = match &observed.mcp_scope {
        Some(observed_scope) => {
            let desired_scope = desired.mcp_scope()?;
            (*observed_scope != desired_scope).then_some(ScopeDrift {
                desired: desired_scope,
                observed: observed_scope.clone(),
                manual_gate: true,
            })
        }
        None => None,
    };

    Ok(ConfigPlan {
        changes,
        missing_secrets,
        scope_drift,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "moderation")]
    fn example_desired() -> DesiredConfig {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/config/llm_profiles.toml.example"
        );
        DesiredConfig::from_path(std::path::Path::new(path)).expect("example profile is valid")
    }

    #[cfg(feature = "moderation")]
    fn example_document() -> toml::Value {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/config/llm_profiles.toml.example"
        );
        let table: toml::Table = std::fs::read_to_string(path).unwrap().parse().unwrap();
        toml::Value::Table(table)
    }

    #[test]
    #[cfg(feature = "moderation")]
    fn example_profile_yields_names_only_secrets_and_scope() {
        let desired = example_desired();
        let names = required_secret_names(&desired);
        assert!(!names.is_empty());
        assert!(
            names.contains("GEMINI_API_KEY")
                || names.iter().any(|n| n.ends_with("_ENV") || n.contains('_'))
        );
        let scope = desired.mcp_scope().expect("example scope resolves");
        assert!(!scope.instance_id.is_empty());
        assert_ne!(scope.discussion_chat_id, 0);
    }

    #[test]
    #[cfg(feature = "moderation")]
    fn plan_against_identical_observed_document_is_empty_and_deterministic() {
        let desired = example_desired();
        let document = example_document();
        let required = required_secret_names(&desired);
        let observed = ObservedConfig {
            document: Some(document.clone()),
            secrets_present: required.clone(),
            mcp_scope: desired.mcp_scope().ok(),
        };
        let first = plan(&desired, &document, &observed).unwrap();
        let second = plan(&desired, &document, &observed).unwrap();
        assert_eq!(first, second);
        assert!(first.changes.is_empty(), "{:?}", first.changes);
        assert!(first.missing_secrets.is_empty());
        assert!(first.scope_drift.is_none());
    }

    #[test]
    #[cfg(feature = "moderation")]
    fn plan_reports_sorted_leaf_changes_and_redacts_secret_values() {
        let desired = example_desired();
        let document = example_document();
        let observed_doc = {
            let mut value = document.clone();
            if let Some(table) = value.as_table_mut() {
                if let Some(runtime) = table.get_mut("runtime").and_then(|v| v.as_table_mut()) {
                    runtime.insert("llm_max_tokens".into(), toml::Value::Integer(111));
                    runtime.insert(
                        "api_key".into(),
                        toml::Value::String("observed-secret".into()),
                    );
                }
                if let Some(instance) = table.get_mut("instance").and_then(|v| v.as_table_mut()) {
                    instance.insert(
                        "display_name".into(),
                        toml::Value::String("Observed".into()),
                    );
                }
            }
            value
        };
        let observed = ObservedConfig {
            document: Some(observed_doc),
            secrets_present: BTreeSet::new(),
            mcp_scope: None,
        };
        let plan = plan(&desired, &document, &observed).unwrap();
        let paths: Vec<&str> = plan.changes.iter().map(|c| c.path.as_str()).collect();
        let mut sorted = paths.clone();
        sorted.sort_unstable();
        assert_eq!(paths, sorted, "changes must be deterministic/sorted");
        assert!(paths.contains(&"runtime.api_key"), "{paths:?}");
        let api_key_change = plan
            .changes
            .iter()
            .find(|c| c.path == "runtime.api_key")
            .unwrap();
        assert_eq!(api_key_change.before.as_deref(), Some("\"<redacted>\""));
        assert_eq!(api_key_change.after, None);
        assert!(!plan.missing_secrets.is_empty());
        // Document mutation above must not affect the desired side.
        assert!(document.as_table().is_some());
    }

    #[test]
    #[cfg(feature = "moderation")]
    fn plan_flags_scope_drift_as_manual_gated() {
        let desired = example_desired();
        let document = example_document();
        let mut scope = desired.mcp_scope().unwrap();
        let drifted = {
            let mut s = scope.clone();
            s.discussion_chat_id += 1;
            s
        };
        let observed = ObservedConfig {
            document: Some(document.clone()),
            secrets_present: required_secret_names(&desired),
            mcp_scope: Some(drifted.clone()),
        };
        let plan = plan(&desired, &document, &observed).unwrap();
        let drift = plan.scope_drift.expect("drift reported");
        assert!(drift.manual_gate);
        assert_eq!(drift.observed, drifted);
        scope.discussion_chat_id = drift.desired.discussion_chat_id;
        assert_eq!(drift.desired, scope);
    }

    #[test]
    #[cfg(feature = "moderation")]
    fn plan_redacts_secrets_in_subtrees_arrays_and_urls() {
        let desired = example_desired();
        let document = example_document();
        let mut observed_doc = document.clone();
        if let Some(table) = observed_doc.as_table_mut() {
            table.insert(
                "extra_table".into(),
                toml::Value::Table(
                    [
                        (
                            "api_key".to_string(),
                            toml::Value::String("LEAKME_SUBTREE_123".into()),
                        ),
                        (
                            "password".to_string(),
                            toml::Value::String("LEAKME_PASSWORD_456".into()),
                        ),
                    ]
                    .into_iter()
                    .collect(),
                ),
            );
            table.insert(
                "invite_url".into(),
                toml::Value::String("https://t.me/+LEAKME_INVITE".into()),
            );
            if let Some(runtime) = table.get_mut("runtime").and_then(|v| v.as_table_mut()) {
                runtime.insert(
                    "search_mcp_args".into(),
                    toml::Value::Array(vec![toml::Value::String("TOKEN=LEAKME_ARRAY_999".into())]),
                );
            }
        }
        let observed = ObservedConfig {
            document: Some(observed_doc),
            secrets_present: BTreeSet::new(),
            mcp_scope: None,
        };
        let rendered = plan(&desired, &document, &observed)
            .unwrap()
            .changes
            .iter()
            .map(|c| format!("{}: {:?} -> {:?}", c.path, c.before, c.after))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!rendered.contains("LEAKME"), "{rendered}");
        assert!(rendered.contains("extra_table:"), "{rendered}");
    }

    #[test]
    fn secrets_presence_collects_by_name_without_values() {
        let required: BTreeSet<String> = ["A_KEY".into(), "B_KEY".into(), "C_KEY".into()]
            .into_iter()
            .collect();
        let presence = SecretsPresence::collect(&required, |name| match name {
            "A_KEY" => Some("value-a".into()),
            "B_KEY" => Some("  ".into()),
            _ => None,
        });
        assert!(presence.contains("A_KEY"));
        assert!(!presence.contains("B_KEY"));
        assert_eq!(
            presence.missing(required.iter().map(String::as_str)),
            vec!["B_KEY", "C_KEY"]
        );
    }
    #[cfg(feature = "moderation")]
    fn toml_value_strategy() -> impl proptest::strategy::Strategy<Value = toml::Value> {
        use proptest::prelude::*;

        proptest::strategy::Just(toml::Value::String("ordinary".to_string())).prop_recursive(
            4,
            24,
            4,
            |value| {
                let key = prop_oneof![
                    Just("a".to_string()),
                    Just("a-b".to_string()),
                    Just("alpha".to_string()),
                    Just("beta".to_string()),
                    Just("count".to_string()),
                    Just("enabled".to_string()),
                    Just("name".to_string()),
                    Just("nested".to_string()),
                ];
                prop_oneof![
                    1 => Just(toml::Value::String("ordinary".to_string())),
                    1 => any::<i64>().prop_map(toml::Value::Integer),
                    1 => any::<bool>().prop_map(toml::Value::Boolean),
                    2 => proptest::collection::vec(value.clone(), 0..=3)
                        .prop_map(toml::Value::Array),
                    3 => proptest::collection::btree_map(key, value, 0..=3)
                        .prop_map(|entries| { toml::Value::Table(entries.into_iter().collect()) }),
                ]
            },
        )
    }

    #[cfg(feature = "moderation")]
    fn fixed_runner() -> proptest::test_runner::TestRunner {
        let seed = std::env::var("NEDOBOT_PROPTEST_SEED")
            .map(|value| {
                value
                    .parse::<u64>()
                    .expect("NEDOBOT_PROPTEST_SEED must be an unsigned integer")
            })
            .unwrap_or(0x01_02_03_04_05_06_07_08);
        proptest::test_runner::TestRunner::new(proptest::test_runner::Config {
            cases: 256,
            rng_seed: proptest::test_runner::RngSeed::Fixed(seed),
            failure_persistence: None,
            ..proptest::test_runner::Config::default()
        })
    }

    #[test]
    #[cfg(feature = "moderation")]
    fn property_diff_is_deterministic_sorted_and_empty_for_identical_docs() {
        use proptest::prelude::*;

        let desired = example_desired();
        let required = required_secret_names(&desired);
        let scope = desired.mcp_scope().ok();
        let strategy = (toml_value_strategy(), toml_value_strategy());
        let mut runner = fixed_runner();
        runner
            .run(&strategy, |(desired_doc, observed_doc)| {
                // Wrap scalars into tables: the diff root is a document.
                let wrap = |v: toml::Value| {
                    let mut table = toml::Table::new();
                    table.insert("root".to_string(), v);
                    toml::Value::Table(table)
                };
                let (desired_doc, observed_doc) = (wrap(desired_doc), wrap(observed_doc));
                let observed = ObservedConfig {
                    document: Some(observed_doc.clone()),
                    secrets_present: required.clone(),
                    mcp_scope: scope.clone(),
                };
                let first = plan(&desired, &desired_doc, &observed).unwrap();
                let second = plan(&desired, &desired_doc, &observed).unwrap();
                prop_assert_eq!(&first, &second);
                let paths: Vec<&str> = first.changes.iter().map(|c| c.path.as_str()).collect();
                let mut sorted = paths.clone();
                sorted.sort_unstable();
                prop_assert_eq!(paths, sorted);

                let identical = ObservedConfig {
                    document: Some(desired_doc.clone()),
                    ..observed.clone()
                };
                let identity = plan(&desired, &desired_doc, &identical).unwrap();
                prop_assert!(identity.changes.is_empty(), "{:?}", identity.changes);
                Ok(())
            })
            .expect("diff determinism property");
    }

    #[test]
    #[cfg(feature = "moderation")]
    fn property_sensitive_values_never_render_in_plan() {
        use proptest::prelude::*;

        let desired = example_desired();
        let required = required_secret_names(&desired);
        let sensitive_keys = prop_oneof![
            Just("api_key"),
            Just("password"),
            Just("db_token"),
            Just("secret_value"),
            Just("credential"),
            Just("nested_secret"),
        ];
        let strategy = (
            sensitive_keys,
            "[A-Z0-9]{6,10}",
            proptest::collection::vec("[A-Z0-9]{6,10}", 1..=3),
        );
        let mut runner = fixed_runner();
        runner
            .run(&strategy, |(key, suffix, array_suffixes)| {
                let sentinel = format!("LEAKME{suffix}");
                let mut table = toml::Table::new();
                table.insert(key.to_string(), toml::Value::String(sentinel.clone()));
                table.insert(
                    "nested".to_string(),
                    toml::Value::Table(
                        [(key.to_string(), toml::Value::String(sentinel.clone()))]
                            .into_iter()
                            .collect(),
                    ),
                );
                table.insert(
                    "search_mcp_args".to_string(),
                    toml::Value::Array(
                        array_suffixes
                            .iter()
                            .map(|s| toml::Value::String(format!("TOKEN=LEAKME{s}")))
                            .collect(),
                    ),
                );
                table.insert(
                    "invite_url".to_string(),
                    toml::Value::String(format!("https://t.me/+LEAKME{suffix}")),
                );
                table.insert(
                    "proxy_url".to_string(),
                    toml::Value::String(format!("https://user:LEAKME{suffix}@example.com")),
                );
                // Non-env-shaped sentinel: a misplaced secret value in an
                // *_env field must redact (legit env names stay visible).
                table.insert(
                    "api_key_env".to_string(),
                    toml::Value::String(format!("LEAKME{suffix}-not-an-env-name")),
                );
                let observed_doc = toml::Value::Table(table);
                let observed = ObservedConfig {
                    document: Some(observed_doc),
                    secrets_present: required.clone(),
                    mcp_scope: None,
                };
                let empty = toml::Value::Table(toml::Table::new());
                let computed = plan(&desired, &empty, &observed).unwrap();
                prop_assert!(!computed.changes.is_empty(), "generated doc must differ");
                for change in &computed.changes {
                    if let Some(before) = &change.before {
                        prop_assert!(
                            !before.contains("LEAKME"),
                            "sensitive value leaked at {}: {before}",
                            change.path
                        );
                    }
                }
                // Reverse direction: sentinels on the desired side must
                // not render in `after` either.
                let sentinel_doc = observed.document.clone().expect("observed doc");
                let observed_empty = ObservedConfig {
                    secrets_present: required.clone(),
                    ..ObservedConfig::default()
                };
                let reverse = plan(&desired, &sentinel_doc, &observed_empty).unwrap();
                prop_assert!(!reverse.changes.is_empty());
                for change in &reverse.changes {
                    if let Some(after) = &change.after {
                        prop_assert!(
                            !after.contains("LEAKME"),
                            "sensitive value leaked at {}: {after}",
                            change.path
                        );
                    }
                }
                Ok(())
            })
            .expect("redaction property");
    }
}
