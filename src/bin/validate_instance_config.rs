//! Проверяет production-профиль и наличие секретов без внешних запросов и записи в БД.
//!
//! С `--plan <desired.toml> <observed.toml>` дополнительно печатает
//! детерминированный GitOps-план (изменения desired vs observed,
//! отсутствующие секреты по именам, MCP scope drift). План ничего не
//! применяет и не печатает значений секретов.

use std::path::Path;

use tg_ai_bot_teloxide::{
    config::Config,
    config_plan::{DesiredConfig, ObservedConfig, SecretsPresence, plan, required_secret_names},
};

fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();
    let args: Vec<String> = std::env::args().skip(1).collect();
    anyhow::ensure!(
        args.is_empty() || args.first().map(String::as_str) == Some("--plan"),
        "usage: validate_instance_config [--plan <desired.toml> <observed.toml>]"
    );
    if args.first().map(String::as_str) == Some("--plan") {
        anyhow::ensure!(
            args.len() == 3,
            "usage: validate_instance_config --plan <desired.toml> <observed.toml>"
        );
        return print_plan(Path::new(&args[1]), Path::new(&args[2]));
    }
    let config = Config::from_env()?;
    config.validate_runtime_secrets()?;
    println!("instance configuration is valid");
    Ok(())
}

fn print_plan(desired_path: &Path, observed_path: &Path) -> anyhow::Result<()> {
    // Read each document once: the validated profile and the diffed
    // document must be the same bytes (no TOCTOU between reads).
    let desired_text = std::fs::read_to_string(desired_path)?;
    let desired = DesiredConfig::from_toml_str(&desired_text)?;
    let desired_document = toml::Value::Table(desired_text.parse::<toml::Table>()?);
    let observed_text = std::fs::read_to_string(observed_path)?;
    let observed_document = toml::Value::Table(observed_text.parse::<toml::Table>()?);
    let observed_scope = match DesiredConfig::from_toml_str(&observed_text) {
        Ok(observed_desired) => match observed_desired.mcp_scope() {
            Ok(scope) => Some(scope),
            Err(error) => {
                eprintln!("observed mcp scope unavailable: {error}");
                None
            }
        },
        Err(error) => {
            eprintln!("observed mcp scope unavailable: cannot parse observed profile: {error}");
            None
        }
    };
    let required = required_secret_names(&desired);
    let presence = SecretsPresence::from_env(&required);
    let observed = ObservedConfig {
        document: Some(observed_document),
        secrets_present: required
            .iter()
            .filter(|name| presence.contains(name))
            .cloned()
            .collect(),
        mcp_scope: observed_scope,
    };
    let plan = plan(&desired, &desired_document, &observed)?;
    if plan.changes.is_empty() {
        println!("plan: no changes");
    } else {
        for change in &plan.changes {
            println!(
                "change {}: {} -> {}",
                change.path,
                change.before.as_deref().unwrap_or("<absent>"),
                change.after.as_deref().unwrap_or("<absent>")
            );
        }
    }
    for name in &plan.missing_secrets {
        println!("missing secret env: {name}");
    }
    if let Some(drift) = &plan.scope_drift {
        println!(
            "mcp scope drift (manual gate): desired instance={} discussion_chat_id={} source_channel_id={:?}, observed instance={} discussion_chat_id={} source_channel_id={:?}",
            drift.desired.instance_id,
            drift.desired.discussion_chat_id,
            drift.desired.source_channel_id,
            drift.observed.instance_id,
            drift.observed.discussion_chat_id,
            drift.observed.source_channel_id,
        );
    }
    Ok(())
}
