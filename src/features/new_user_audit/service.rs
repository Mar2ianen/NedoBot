use anyhow::Context;
use serde_json::Value;
use sqlx::{PgPool, Row};
use teloxide::prelude::Bot;

use crate::config::Config;
use crate::features::jobs::claim::CasResult;
use crate::features::memory::embedding::{embed_classification_text, pgvector_literal};
use crate::features::new_user_audit::deterministic::{self, CampaignMatch};
use crate::features::new_user_audit::local_cascade;
use crate::features::new_user_audit::prompt::{build_input, output_schema, system_prompt};
use crate::features::new_user_audit::repo::{
    NewUserAuditJob, NewUserAuditOutcome, claim_next_new_user_audit_job,
    finalize_new_user_audit_job, is_transient_sqlx_error, mark_new_user_audit_failed,
    mark_new_user_audit_materialization_retry, mark_new_user_audit_materialization_stale,
    mark_new_user_audit_retry, materialize_new_user_audit_job,
};
use crate::features::new_user_audit::scoring::{spam_similarity, template_match_count};
use crate::features::user_profiles::avatar::cache_profile_avatar;
use crate::llm::service::{GenerateTextOptions, generate_text_checked};
use crate::llm::types::{LlmTransportError, StructuredOutput};
use teloxide_antispam::assessment::NewUserAuditAssessment;
use teloxide_antispam::scoring::{
    FirstMessageScoreContext, is_rkn_vpn_restriction_context, score_assessment,
};

// Значения попадают в supporting/strong bands teloxide_antispam (0.78/0.88)
// после сравнения raw cosine с отдельно откалиброванными порогами энкодера.
const CALIBRATED_SPAM_SIMILARITY_SUPPORTING_VALUE: f64 = 0.8;
const CALIBRATED_SPAM_SIMILARITY_STRONG_VALUE: f64 = 0.9;

/// Обрабатывает одну готовую unified-audit job.
///
/// Снимок в job уже является каноническим входом: worker не читает профиль,
/// не скачивает аватар и не меняет модерационные оценки.
pub async fn process_next_new_user_audit_job(
    bot: &Bot,
    pool: &PgPool,
    config: &Config,
) -> anyhow::Result<bool> {
    let Some(job) = claim_next_new_user_audit_job(pool).await? else {
        return Ok(false);
    };

    process_job(bot, pool, config, &job).await;
    Ok(true)
}

async fn process_job(bot: &Bot, pool: &PgPool, config: &Config, job: &NewUserAuditJob) {
    if job.is_materialization_replay {
        match materialize_stored_assessment(pool, config, job).await {
            Ok(Some(score)) => {
                if let Err(error) = crate::features::auto_moderation::maybe_enforce_audit(
                    bot, pool, config, job, score,
                )
                .await
                {
                    tracing::warn!(
                        job_id = job.id,
                        %error,
                        "auto moderation enforcement failed"
                    );
                }
            }
            Ok(None) => {}
            Err(error) => {
                if let Some(sqlx::Error::Database(database_error)) =
                    error.downcast_ref::<sqlx::Error>()
                {
                    tracing::warn!(
                        job_id = job.id,
                        sqlstate = ?database_error.code(),
                        constraint = ?database_error.constraint(),
                        "new user audit materialization hit a database error"
                    );
                }
                let failure = classify_materialization_failure(&error);
                let (result, error_kind) = match failure {
                    MaterializationFailure::Retry { error_kind } => (
                        mark_new_user_audit_materialization_retry(pool, job, error_kind).await,
                        error_kind,
                    ),
                    MaterializationFailure::Stale { error_kind } => (
                        mark_new_user_audit_materialization_stale(pool, job, error_kind).await,
                        error_kind,
                    ),
                };
                log_materialization_failure(result, job, error_kind);
                return;
            }
        }
        return;
    }
    let result = generate_and_finalize(bot, pool, config, job).await;
    let Err(error) = result else { return };

    let failure = classify_audit_failure(&error);
    let result = match failure {
        AuditFailure::Retry { error_kind } => {
            mark_new_user_audit_retry(pool, job, error_kind, None).await
        }
        AuditFailure::Terminal { error_kind } => {
            mark_new_user_audit_failed(pool, job, error_kind).await
        }
    };

    match result {
        Ok(CasResult::Applied) => match failure {
            AuditFailure::Retry { error_kind } => tracing::warn!(
                job_id = job.id,
                error_kind,
                "new user audit job failed and was scheduled for retry"
            ),
            AuditFailure::Terminal { error_kind } => tracing::warn!(
                job_id = job.id,
                error_kind,
                "new user audit job failed permanently"
            ),
        },
        Ok(CasResult::LeaseLost) => {
            tracing::warn!(
                job_id = job.id,
                attempts = job.attempts,
                "new user audit failure ignored because its lease was reclaimed"
            );
        }
        Ok(CasResult::Stale) => tracing::warn!(
            job_id = job.id,
            "new user audit failure state became stale before persistence"
        ),
        Err(_) => {
            tracing::warn!(
                job_id = job.id,
                "failed to persist new user audit failure state"
            );
        }
    }
}

async fn materialize_stored_assessment(
    pool: &PgPool,
    config: &Config,
    job: &NewUserAuditJob,
) -> anyhow::Result<Option<i32>> {
    let assessment_json = job
        .assessment_json
        .as_ref()
        .context("materialization replay requires stored assessment")?;
    let assessment = parse_stored_assessment(job, assessment_json)
        .map_err(|error| MalformedStoredAssessment(error.to_string()))?;
    if let Some(evidence) = local_cascade::metadata(assessment_json)?
        && evidence.applied
    {
        return materialize_local_review(pool, config, job, &evidence).await;
    }
    let (baseline_score, baseline_signals) = load_baseline_component(pool, job).await?;
    let (mut first_message_context, reputation_inputs) =
        load_first_message_score_context(pool, config, job, &assessment).await?;
    let provisional = score_assessment(
        baseline_score,
        baseline_signals.clone(),
        &assessment,
        first_message_context.clone(),
        job.review_threshold,
    );
    // Second pass folds the reputation head in: its audit_risk feature is the
    // pre-reputation total, exactly the quantity training snapshots hold.
    // Reputation is a small supporting slot, never decisive.
    if let Some((probability, version, calibration)) = score_reputation(
        config,
        job,
        &first_message_context,
        &reputation_inputs,
        provisional.final_score(),
    ) {
        first_message_context.reputation_probability = Some(probability);
        first_message_context.reputation_model_version = Some(version);
        first_message_context.reputation_calibration = Some(calibration);
    }
    let mut components = score_assessment(
        baseline_score,
        baseline_signals,
        &assessment,
        first_message_context,
        job.review_threshold,
    );
    let deterministic_campaign = deterministic_campaign_for_job(pool, config, job).await?;
    if let Some(campaign) = deterministic_campaign.as_ref() {
        if let Some(signals) = components.first_message_signals.as_array_mut() {
            signals.push(campaign.score_signal());
        }
        components.first_message_score = if campaign.auto_ban_eligible {
            100
        } else {
            // Low-confidence campaign matches are persisted for review without
            // claiming spam or reaching the automatic-ban threshold.
            job.review_threshold.min(
                config
                    .community
                    .moderation
                    .enforce_ban_threshold
                    .saturating_sub(1),
            )
        };
    }
    let deterministic_spam_label = deterministic_campaign
        .as_ref()
        .filter(|campaign| campaign.auto_ban_eligible)
        .map(|campaign| crate::features::labels::SpamLabel {
            subtype: campaign.subtype.to_string(),
            source: crate::features::labels::LabelSource::System,
            reason: campaign.reason.to_string(),
            evidence: serde_json::json!({
                "rule": campaign.rule,
                "rule_version": deterministic::RULE_VERSION,
                "score": components.final_score(),
                "snapshot_hash": job.snapshot_hash,
            }),
            operator_id: None,
        });
    // CAS — слабый внешний сигнал: положительный вердикт добавляет не более
    // EXTERNAL_SCORE_CAP, unknown/clean ничего не меняют. Проверка выполняется
    // для каждого аудита, а не только при наличии первого сообщения: рецидивист
    // из глобального banlist опознаётся и по пустому профилю.
    if config.community.moderation.cas_enabled {
        let verdict = teloxide_antispam::external::check_cas(
            job.telegram_user_id,
            std::time::Duration::from_secs(config.community.moderation.cas_timeout_sec),
        )
        .await;
        let (score, signals) = teloxide_antispam::external::external_component(verdict);
        components.apply_external(score, signals);
    }
    let finalized = materialize_new_user_audit_job(
        pool,
        job,
        &components,
        &config.rag_embedding_model,
        deterministic_spam_label.as_ref(),
    )
    .await?;
    if finalized != CasResult::Applied {
        tracing::warn!(
            job_id = job.id,
            attempts = job.attempts,
            result = ?finalized,
            "new user audit materialization was not applied"
        );
        return Ok(None);
    }
    Ok(Some(components.final_score()))
}

/// Локальная ветка создаёт только review candidate: не скачивает аватар,
/// не вызывает embedding/LLM/CAS и не меняет уже известные компоненты профиля.
async fn materialize_local_review(
    pool: &PgPool,
    config: &Config,
    job: &NewUserAuditJob,
    stored: &local_cascade::LocalEvidence,
) -> anyhow::Result<Option<i32>> {
    let is_current: bool = sqlx::query_scalar("select exists(select 1 from telegram_new_user_profile_audits where chat_id=$1 and telegram_user_id=$2 and unified_audit_snapshot_hash=$3 and unified_audit_generation=$4)")
        .bind(job.chat_id).bind(job.telegram_user_id).bind(&job.snapshot_hash).bind(job.audit_generation)
        .fetch_one(pool).await?;
    if !is_current {
        mark_new_user_audit_materialization_stale(pool, job, "snapshot_stale").await?;
        return Ok(None);
    }
    let current = local_cascade::evaluate_job(pool, config, job).await?;
    let Some(current) = current.filter(|e| e.applied && e.text_hash == stored.text_hash) else {
        crate::features::new_user_audit::repo::restart_revoked_local_assessment(pool, job).await?;
        return Ok(None);
    };
    let row=sqlx::query("select risk_baseline_score,risk_baseline_signals,risk_avatar_score,risk_avatar_signals,risk_personal_channel_score,risk_personal_channel_signals,risk_external_score,risk_external_signals from telegram_new_user_profile_audits where chat_id=$1 and telegram_user_id=$2")
        .bind(job.chat_id).bind(job.telegram_user_id).fetch_one(pool).await?;
    let mut components = teloxide_antispam::scoring::ScoreComponents {
        baseline_score: row.get("risk_baseline_score"),
        baseline_signals: row.get("risk_baseline_signals"),
        first_message_score: 0,
        first_message_signals: serde_json::json!([{
            "class":"local_cascade","label":local_cascade::REVIEW_LABEL,
            "reason":"Локальные текстовые признаки требуют ручной проверки.",
            "auto_ban_eligible":false,"evidence":current
        }]),
        avatar_score: row.get("risk_avatar_score"),
        avatar_signals: row.get("risk_avatar_signals"),
        personal_channel_score: row.get("risk_personal_channel_score"),
        personal_channel_signals: row.get("risk_personal_channel_signals"),
        external_score: row.get("risk_external_score"),
        external_signals: row.get("risk_external_signals"),
        review_threshold: job.review_threshold,
        first_message_embedding: None,
    };
    components.first_message_score = (job.review_threshold - components.final_score()).max(0);
    materialize_new_user_audit_job(pool, job, &components, &config.rag_embedding_model, None)
        .await?;
    // Возврат None запрещает переход в enforcement даже при высоком baseline.
    Ok(None)
}

fn log_materialization_failure(
    result: anyhow::Result<CasResult>,
    job: &NewUserAuditJob,
    error_kind: &str,
) {
    match result {
        Ok(CasResult::Applied) => tracing::warn!(
            job_id = job.id,
            error_kind,
            "stored audit assessment was not materialized"
        ),
        Ok(CasResult::LeaseLost) => {
            tracing::warn!(job_id = job.id, "stale materialization failure ignored")
        }
        Ok(CasResult::Stale) => {
            tracing::warn!(job_id = job.id, "materialization snapshot is stale")
        }
        Err(_) => tracing::warn!(
            job_id = job.id,
            "failed to persist materialization failure state"
        ),
    }
}

async fn generate_and_finalize(
    bot: &Bot,
    pool: &PgPool,
    config: &Config,
    job: &NewUserAuditJob,
) -> anyhow::Result<()> {
    if let Some(campaign) = deterministic_campaign_for_job(pool, config, job).await? {
        let has_first_message_input = has_first_message_input(&job.input_json);
        let assessment = campaign.assessment(has_first_message_input);
        let assessment_text = serde_json::to_string(&assessment)?;
        NewUserAuditAssessment::parse_for_modalities(
            &assessment_text,
            false,
            has_first_message_input,
        )?;
        let outcome = NewUserAuditOutcome {
            assessment_json: &assessment,
            provider: "deterministic_rules",
            model: deterministic::RULE_VERSION,
        };
        let finalized = finalize_new_user_audit_job(pool, job, outcome).await?;
        if finalized == CasResult::LeaseLost {
            tracing::warn!(
                job_id = job.id,
                attempts = job.attempts,
                "deterministic spam assessment lost its generation lease before finalization"
            );
        } else {
            tracing::info!(
                chat_id = job.chat_id,
                user_id = job.telegram_user_id,
                rule = campaign.rule,
                "new-user audit used deterministic spam fast path; LLM skipped"
            );
        }
        return Ok(());
    }

    let local_evidence = local_cascade::evaluate_job(pool, config, job).await?;
    if let Some(evidence) = local_evidence.as_ref().filter(|e| e.applied) {
        let assessment = local_cascade::review_assessment(evidence);
        parse_stored_assessment(job, &assessment)?;
        let finalized = finalize_new_user_audit_job(
            pool,
            job,
            NewUserAuditOutcome {
                assessment_json: &assessment,
                provider: "local_cascade",
                model: local_cascade::VERSION,
            },
        )
        .await?;
        if finalized == CasResult::Applied {
            tracing::info!(
                job_id = job.id,
                reason = evidence.reason,
                template_authors = evidence.template_authors,
                "new-user audit used local review cascade; LLM skipped"
            );
        }
        return Ok(());
    }

    let image_base64 = load_avatar_input(bot, config, job).await?;
    let has_avatar_input = image_base64.is_some();
    let mut input_json = job.input_json.clone();
    // Новое слабое наблюдение хранится для review/replay, но не подталкивает
    // прежнего generative judge к санкциям и не меняет его входные evidence.
    if let Some(object) = input_json.as_object_mut() {
        object.remove("work_contact_review");
    }
    if let Some(profile) = input_json.get_mut("profile").and_then(Value::as_object_mut) {
        profile.insert(
            "avatar_image_available".to_string(),
            Value::Bool(has_avatar_input),
        );
    }
    let prompt = build_input(&input_json)?;
    let has_first_message_input = has_first_message_input(&input_json);
    let output_validator = move |output: &str| {
        NewUserAuditAssessment::parse_for_modalities(
            output,
            has_avatar_input,
            has_first_message_input,
        )
        .map(|_| ())
    };
    let generation = generate_text_checked(
        config,
        GenerateTextOptions {
            route: "new_user_audit",
            system_prompt: Some(system_prompt()),
            prompt: &prompt,
            image_base64: image_base64.as_deref(),
            temperature: 0.0,
            num_predict: config.new_user_audit_max_tokens,
            output_validator: Some(&output_validator),
            structured_output: Some(StructuredOutput {
                name: "new_user_audit_assessment",
                schema: output_schema(),
            }),
        },
    )
    .await?;

    NewUserAuditAssessment::parse_for_modalities(
        &generation.content,
        has_avatar_input,
        has_first_message_input,
    )?;
    let mut assessment_json: Value = serde_json::from_str(&generation.content)?;
    if let Some(evidence) = local_evidence {
        assessment_json
            .as_object_mut()
            .context("assessment must be an object")?
            .insert(
                local_cascade::METADATA_KEY.into(),
                serde_json::to_value(evidence)?,
            );
    }
    let outcome = NewUserAuditOutcome {
        assessment_json: &assessment_json,
        provider: &generation.provider,
        model: &generation.model,
    };
    let finalized = finalize_new_user_audit_job(pool, job, outcome).await?;
    if finalized == CasResult::LeaseLost {
        tracing::warn!(
            job_id = job.id,
            attempts = job.attempts,
            "new user audit lease was reclaimed before finalization"
        );
    }
    Ok(())
}

async fn deterministic_campaign_for_job(
    pool: &PgPool,
    config: &Config,
    job: &NewUserAuditJob,
) -> anyhow::Result<Option<CampaignMatch>> {
    if !config.community.moderation.enabled
        || !crate::features::ingest::is_managed_chat(config, job.chat_id)
        || !crate::features::ingest::managed_chat_allows(config, job.chat_id, |chat| {
            chat.moderation
        })
    {
        return Ok(None);
    }
    if let Some(rule) = job.input_json.get("deterministic_campaign_rule") {
        return Ok(rule.as_str().and_then(|rule| {
            deterministic::CampaignMatch::from_stored_evidence(
                rule,
                job.input_json.get("deterministic_campaign_evidence"),
            )
            .filter(CampaignMatch::can_short_circuit_audit)
        }));
    }
    let row = sqlx::query(
        r#"select first_message_text, message_count, first_seen_at,
                  personal_channel_has_adult_links
           from telegram_new_user_profile_audits
           where chat_id = $1 and telegram_user_id = $2
             and unified_audit_snapshot_hash = $3"#,
    )
    .bind(job.chat_id)
    .bind(job.telegram_user_id)
    .bind(&job.snapshot_hash)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let first_message = has_first_message_input(&job.input_json)
        .then(|| row.get::<Option<String>, _>("first_message_text"))
        .flatten();
    let first_seen_at = row.get::<Option<chrono::DateTime<chrono::Utc>>, _>("first_seen_at");
    let chat_age_seconds =
        first_seen_at.map(|seen| chrono::Utc::now().signed_duration_since(seen).num_seconds());
    Ok(deterministic::classify(
        first_message.as_deref(),
        row.get("message_count"),
        chat_age_seconds,
        row.get("personal_channel_has_adult_links"),
    )
    .filter(CampaignMatch::can_short_circuit_audit))
}

/// Валидирует сохранённый результат перед materialization replay.
///
/// Stored assessment уже прошёл modality validation на generation boundary.
/// Поэтому исторический Telegram file ID не используется для восстановления
/// факта реально скачанного изображения: старый ID может остаться в job, даже
/// если generation продолжила работу в text-only режиме.
fn parse_stored_assessment(
    job: &NewUserAuditJob,
    assessment_json: &Value,
) -> anyhow::Result<NewUserAuditAssessment> {
    local_cascade::metadata(assessment_json)?;
    let mut payload = assessment_json.clone();
    if let Some(object) = payload.as_object_mut() {
        object.remove(local_cascade::METADATA_KEY);
    }
    let assessment = NewUserAuditAssessment::parse_stored(&serde_json::to_string(&payload)?)?;

    if has_first_message_input(&job.input_json) && assessment.first_message_assessment.is_none() {
        anyhow::bail!(
            "first_message_assessment must be present when stored input has a first message"
        );
    }
    if !has_first_message_input(&job.input_json) && assessment.first_message_assessment.is_some() {
        anyhow::bail!(
            "first_message_assessment must be null when stored input has no first message"
        );
    }

    let has_avatar_metadata = job.avatar_file_id.is_some() || job.avatar_file_unique_id.is_some();
    if !has_avatar_metadata && assessment.avatar_observation.is_some() {
        anyhow::bail!("stored avatar observation has no corresponding avatar metadata");
    }

    Ok(assessment)
}

fn has_first_message_input(input_json: &Value) -> bool {
    input_json["text"]["first_message_preview"]
        .as_str()
        .is_some_and(|text| !text.trim().is_empty())
}

async fn load_first_message_score_context(
    pool: &PgPool,
    config: &Config,
    job: &NewUserAuditJob,
    assessment: &NewUserAuditAssessment,
) -> anyhow::Result<(FirstMessageScoreContext, ReputationInputs)> {
    let personal_channel_content = job.input_json["personal_channel"]["recent_content_preview"]
        .as_str()
        .filter(|content| !content.trim().is_empty())
        .map(str::to_owned);
    if assessment.first_message_assessment.is_none() {
        return Ok((
            FirstMessageScoreContext {
                personal_channel_content,
                ..Default::default()
            },
            ReputationInputs::default(),
        ));
    }
    let row = sqlx::query(
        "select first_message_id, first_message_text, first_name_feminine_pattern, message_count, link_count, max_normalized_message_reuse_count, account_seen_age_sec from telegram_new_user_profile_audits where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(job.chat_id)
    .bind(job.telegram_user_id)
    .fetch_one(pool)
    .await?;
    let reputation_inputs = ReputationInputs {
        message_count: row.get::<i64, _>("message_count"),
        link_count: row.get::<i64, _>("link_count"),
        dup_reuse: row
            .get::<Option<i64>, _>("max_normalized_message_reuse_count")
            .unwrap_or(0),
        account_age_sec: row
            .get::<Option<i64>, _>("account_seen_age_sec")
            .unwrap_or(0),
        ..Default::default()
    };
    let Some(text) = row.get::<Option<String>, _>("first_message_text") else {
        return Ok((
            FirstMessageScoreContext {
                personal_channel_content,
                ..Default::default()
            },
            reputation_inputs,
        ));
    };
    if text.trim().is_empty() {
        return Ok((
            FirstMessageScoreContext {
                personal_channel_content,
                ..Default::default()
            },
            reputation_inputs,
        ));
    }
    let mut reputation_inputs = reputation_inputs;
    reputation_inputs.is_command = text.trim_start().starts_with('/');
    reputation_inputs.has_text = true;
    let embedding = best_effort_first_message_embedding(
        embed_classification_text(config, &text).await,
        job.chat_id,
        job.telegram_user_id,
    );
    let reply_context = first_message_reply_context(&job.input_json);
    let linear_spam_probability = config
        .linear_spam_model
        .as_ref()
        .map(|model| teloxide_antispam::logreg::spam_probability(model, &text));
    let (
        embedding_spam_probability,
        embedding_model_version,
        embedding_head_version,
        embedding_calibration,
    ) = embedding
        .as_ref()
        .map(|(embedding, _)| load_embedding_spam_signal(config, embedding))
        .unwrap_or_default();
    let spam_similarity = match embedding.as_ref() {
        Some((_, embedding_literal)) => {
            load_calibrated_spam_similarity(pool, config, job.telegram_user_id, embedding_literal)
                .await?
        }
        None => None,
    };
    let context = FirstMessageScoreContext {
        template_matches: template_match_count(pool, job.chat_id, job.telegram_user_id, &text)
            .await?,
        spam_similarity,
        feminine_profile_name: row.get("first_name_feminine_pattern"),
        rkn_vpn_restriction_context: is_rkn_vpn_restriction_context(reply_context),
        personal_channel_content,
        // Персист корпуса для будущих similarity-проверок выполняется
        // в materialize через ScoreComponents.first_message_embedding.
        embedding: embedding.map(|(_, embedding_literal)| embedding_literal),
        linear_spam_probability,
        linear_spam_model_version: config
            .linear_spam_model
            .as_ref()
            .map(|model| model.version.clone()),
        text_observations: Some(teloxide_antispam::preprocess::prepare_text(&text).flags),
        linear_spam_calibration: config
            .linear_spam_model
            .as_ref()
            .map(|model| model.calibration.clone()),
        embedding_spam_probability,
        embedding_model_version,
        embedding_head_version,
        embedding_calibration,
        // Category heads have no trained weights yet; the embedding head is
        // configured explicitly and stays a supporting signal.
        ..Default::default()
    };
    let behavior = load_behavior_signals(pool, job.chat_id, job.telegram_user_id).await;
    if let Some(behavior) = behavior {
        reputation_inputs.active_days = behavior.active_days;
        reputation_inputs.received = behavior.received;
        reputation_inputs.behavior_available = true;
    }
    Ok((context, reputation_inputs))
}

fn best_effort_first_message_embedding(
    result: anyhow::Result<Vec<f32>>,
    chat_id: i64,
    user_id: i64,
) -> Option<(Vec<f32>, String)> {
    match result.and_then(|embedding| {
        let literal = pgvector_literal(&embedding)?;
        Ok((embedding, literal))
    }) {
        Ok(embedding) => Some(embedding),
        Err(_) => {
            tracing::warn!(
                chat_id,
                user_id,
                "first-message embedding unavailable; continuing text-based risk scoring"
            );
            None
        }
    }
}

async fn load_calibrated_spam_similarity(
    pool: &PgPool,
    config: &Config,
    candidate_user_id: i64,
    embedding: &str,
) -> anyhow::Result<Option<f64>> {
    let (Some(supporting_threshold), Some(strong_threshold)) = (
        config.embedding_spam_similarity_supporting_threshold,
        config.embedding_spam_similarity_strong_threshold,
    ) else {
        return Ok(None);
    };
    let Some(raw_similarity) = spam_similarity(
        pool,
        candidate_user_id,
        embedding,
        &config.rag_embedding_model,
    )
    .await?
    else {
        return Ok(None);
    };
    if raw_similarity >= strong_threshold {
        Ok(Some(CALIBRATED_SPAM_SIMILARITY_STRONG_VALUE))
    } else if raw_similarity >= supporting_threshold {
        Ok(Some(CALIBRATED_SPAM_SIMILARITY_SUPPORTING_VALUE))
    } else {
        Ok(None)
    }
}

/// Point-in-time behavior for the reputation head. Best-effort: any failure
/// disables reputation for this audit instead of failing it.
#[derive(Debug, Clone, Default)]
struct ReputationInputs {
    has_text: bool,
    behavior_available: bool,
    message_count: i64,
    link_count: i64,
    dup_reuse: i64,
    account_age_sec: i64,
    active_days: i64,
    received: Vec<(String, i64)>,
    /// Bot commands (`/cmd`) carry no spam evidence; training drops them.
    is_command: bool,
}

struct BehaviorSignals {
    active_days: i64,
    received: Vec<(String, i64)>,
}

async fn load_behavior_signals(
    pool: &PgPool,
    chat_id: i64,
    user_id: i64,
) -> Option<BehaviorSignals> {
    let active_days: Option<i64> = sqlx::query_scalar(
        "select count(distinct date_trunc('day', created_at)) from telegram_messages where chat_id = $1 and user_id = $2",
    )
    .bind(chat_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .ok()?;
    let rows: Vec<(String, i64)> = sqlx::query_as(
        r#"
        select je.emoji, count(*)::bigint
        from telegram_message_reactions r
        join telegram_messages m on m.chat_id = r.chat_id and m.message_id = r.message_id
        join jsonb_to_recordset(r.new_reactions) as je(emoji text) on true
        where m.chat_id = $1 and m.user_id = $2 and je.emoji is not null
        group by je.emoji
        "#,
    )
    .bind(chat_id)
    .bind(user_id)
    .fetch_all(pool)
    .await
    .ok()?;
    Some(BehaviorSignals {
        active_days: active_days.unwrap_or(0),
        received: rows,
    })
}

/// Builds the 12 reputation features in artifact order and scores the head.
/// Commands (`/cmd`) and missing heads/models are silent `None`: no evidence,
/// never an audit failure.
fn score_reputation(
    config: &Config,
    job: &NewUserAuditJob,
    context: &FirstMessageScoreContext,
    inputs: &ReputationInputs,
    provisional_score: i32,
) -> Option<(f64, String, teloxide_statistics::reputation::Calibration)> {
    let head = config.reputation_model.as_ref()?;
    if inputs.is_command || !inputs.behavior_available {
        return None;
    }
    let id_model = config.moderation_risk_profile()?.telegram_id.as_ref()?;
    let id_prior =
        teloxide_antispam::signals::telegram_id_spam_probability(job.telegram_user_id, id_model);
    let values = reputation_feature_values(context, inputs, id_prior, provisional_score);
    let values = head
        .features
        .iter()
        .map(|feature| {
            REPUTATION_FEATURE_NAMES
                .iter()
                .position(|name| name == feature)
                .map(|index| values[index])
        })
        .collect::<Option<Vec<_>>>()?;
    let probability = head.score(&values)?;
    Some((probability, head.version.clone(), head.calibration.clone()))
}

fn reputation_feature_values(
    context: &FirstMessageScoreContext,
    inputs: &ReputationInputs,
    id_prior: f64,
    provisional_score: i32,
) -> [f64; 12] {
    let mut pos = 0u64;
    let mut neg = 0u64;
    let mut total = 0u64;
    for (emoji, count) in &inputs.received {
        let count = (*count).max(0) as u64;
        total += count;
        match teloxide_statistics::sentiment::classify(emoji) {
            teloxide_statistics::sentiment::ReactionSentiment::Positive => pos += count,
            teloxide_statistics::sentiment::ReactionSentiment::Negative => neg += count,
            _ => {}
        }
    }
    let decisive = pos + neg;
    let positivity = if decisive > 0 {
        pos as f64 / decisive as f64
    } else {
        0.5
    };
    [
        id_prior,
        f64::from(provisional_score.clamp(0, 100)) / 100.0,
        (inputs.message_count.max(0) as f64 + 1.0).ln(),
        (inputs.active_days.max(0) as f64 + 1.0).ln(),
        inputs.link_count.max(0) as f64 / inputs.message_count.max(1) as f64,
        (inputs.dup_reuse.max(0) as f64 + 1.0).ln(),
        positivity,
        neg as f64 / total.max(1) as f64,
        (inputs.account_age_sec.max(0) as f64 / 86_400.0 + 1.0).ln(),
        context.embedding_spam_probability.unwrap_or(0.5),
        context.linear_spam_probability.unwrap_or(0.5),
        f64::from(inputs.has_text),
    ]
}

pub(crate) const REPUTATION_FEATURE_NAMES: [&str; 12] = [
    "id_prior",
    "audit_risk",
    "message_count_log",
    "active_days_log",
    "link_ratio",
    "dup_reuse_log",
    "positivity",
    "negativity_received",
    "account_age_days_log",
    "text_gemma_prob",
    "text_tfidf_prob",
    "has_text",
];

/// Scores the current Gemma 2 classification vector with its matching head.
fn load_embedding_spam_signal(
    config: &Config,
    embedding: &[f32],
) -> (
    Option<f64>,
    Option<String>,
    Option<String>,
    Option<teloxide_antispam::calibration::LinearScoreCalibration>,
) {
    let Some(head) = config.embedding_spam_model.as_ref() else {
        return (None, None, None, None);
    };
    if head.embedding_model != config.rag_embedding_model {
        return (None, None, None, None);
    }
    let Some(classifier_embedding) = embedding.get(..head.dim) else {
        return (None, None, None, None);
    };
    let probability = head.spam_probability(classifier_embedding);
    if probability.is_none() {
        tracing::warn!(
            model = %head.embedding_model,
            "embedding spam vector rejected by head"
        );
    }
    (
        probability,
        Some(head.embedding_model.clone()),
        Some(head.version.clone()),
        Some(head.calibration.clone()),
    )
}

fn first_message_reply_context(input_json: &Value) -> &str {
    input_json["text"]["first_message_reply_context_preview"]
        .as_str()
        .unwrap_or_default()
}

async fn load_baseline_component(
    pool: &PgPool,
    job: &NewUserAuditJob,
) -> anyhow::Result<(i32, Value)> {
    let row = sqlx::query(
        "select risk_baseline_score, risk_baseline_signals from telegram_new_user_profile_audits where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(job.chat_id)
    .bind(job.telegram_user_id)
    .fetch_one(pool)
    .await?;
    Ok((
        row.get("risk_baseline_score"),
        row.get("risk_baseline_signals"),
    ))
}

async fn load_avatar_input(
    bot: &Bot,
    config: &Config,
    job: &NewUserAuditJob,
) -> anyhow::Result<Option<String>> {
    let cached = match cache_profile_avatar(
        bot,
        &config.static_files_dir,
        job.telegram_user_id,
        job.avatar_file_id.as_deref(),
        job.avatar_file_unique_id.as_deref(),
    )
    .await
    {
        Ok(cached) => cached,
        // Telegram may have discarded an old file reference. This is an expected
        // text-only audit state, not a reason to burn the whole retry budget.
        Err(error)
            if error
                .downcast_ref::<teloxide::RequestError>()
                .is_some_and(|error| matches!(error, teloxide::RequestError::Api(_))) =>
        {
            tracing::info!(
                job_id = job.id,
                "unified audit avatar is unavailable; continuing without image"
            );
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let Some(cached) = cached else {
        return Ok(None);
    };
    Ok(Some(cached.base64().await?))
}

#[derive(Debug)]
struct MalformedStoredAssessment(String);

impl std::fmt::Display for MalformedStoredAssessment {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "malformed stored assessment: {}", self.0)
    }
}

impl std::error::Error for MalformedStoredAssessment {}

#[derive(Clone, Copy)]
enum MaterializationFailure {
    Retry { error_kind: &'static str },
    Stale { error_kind: &'static str },
}

fn classify_materialization_failure(error: &anyhow::Error) -> MaterializationFailure {
    if error.downcast_ref::<MalformedStoredAssessment>().is_some() {
        return MaterializationFailure::Stale {
            error_kind: "malformed_assessment",
        };
    }
    if let Some(sql_error) = error.downcast_ref::<sqlx::Error>() {
        return if is_transient_sqlx_error(sql_error) {
            MaterializationFailure::Retry {
                error_kind: "sql_transient",
            }
        } else {
            MaterializationFailure::Stale {
                error_kind: "sql_permanent",
            }
        };
    }
    if error.downcast_ref::<reqwest::Error>().is_some() {
        return MaterializationFailure::Retry {
            error_kind: "embedding_transient",
        };
    }
    MaterializationFailure::Retry {
        error_kind: "materialization_transient",
    }
}

#[derive(Clone, Copy)]
enum AuditFailure {
    Retry { error_kind: &'static str },
    Terminal { error_kind: &'static str },
}

fn classify_audit_failure(error: &anyhow::Error) -> AuditFailure {
    match error.downcast_ref::<LlmTransportError>() {
        Some(LlmTransportError::HttpStatus(400)) => AuditFailure::Terminal {
            error_kind: "http_400",
        },
        Some(LlmTransportError::HttpStatus(401)) => AuditFailure::Terminal {
            error_kind: "http_401",
        },
        Some(LlmTransportError::HttpStatus(403)) => AuditFailure::Terminal {
            error_kind: "http_403",
        },
        Some(LlmTransportError::HttpStatus(404)) => AuditFailure::Terminal {
            error_kind: "http_404",
        },
        Some(LlmTransportError::HttpStatus(408)) => AuditFailure::Retry {
            error_kind: "http_408",
        },
        Some(LlmTransportError::HttpStatus(422)) => AuditFailure::Terminal {
            error_kind: "http_422",
        },
        Some(LlmTransportError::HttpStatus(429)) => AuditFailure::Retry {
            error_kind: "http_429",
        },
        Some(LlmTransportError::HttpStatus(status)) if (500..=599).contains(status) => {
            AuditFailure::Retry {
                error_kind: "http_5xx",
            }
        }
        Some(LlmTransportError::HttpStatus(status)) if (400..=499).contains(status) => {
            AuditFailure::Terminal {
                error_kind: "http_4xx",
            }
        }
        Some(
            LlmTransportError::Timeout
            | LlmTransportError::HttpStatus(_)
            | LlmTransportError::EmptyResponse
            | LlmTransportError::InvalidResponse
            | LlmTransportError::StructuredOutputRejected,
        ) => AuditFailure::Retry {
            error_kind: "transient",
        },
        Some(LlmTransportError::UnsupportedFeature) => AuditFailure::Terminal {
            error_kind: "unsupported_feature",
        },
        Some(LlmTransportError::Configuration) => AuditFailure::Terminal {
            error_kind: "configuration",
        },
        None if error
            .downcast_ref::<reqwest::Error>()
            .is_some_and(reqwest::Error::is_timeout) =>
        {
            AuditFailure::Retry {
                error_kind: "timeout",
            }
        }
        None => AuditFailure::Terminal {
            error_kind: "validation_failed",
        },
    }
}

use crate::features::jobs::policy::EXTERNAL_ANALYSIS_POLL;
use crate::features::jobs::worker::{
    PollOutcome, WorkerId, WorkerSpec, WorkerSupervisor, run_poll_worker,
};

pub fn spawn_worker(
    supervisor: &mut WorkerSupervisor,
    bot: teloxide::prelude::Bot,
    pool: sqlx::PgPool,
    config: std::sync::Arc<crate::config::Config>,
) {
    supervisor.spawn(WorkerId::NewUserAudit, move |shutdown| async move {
        run_poll_worker(
            WorkerSpec::new(WorkerId::NewUserAudit, EXTERNAL_ANALYSIS_POLL),
            shutdown,
            || async {
                match process_next_new_user_audit_job(&bot, &pool, &config).await {
                    Ok(true) => PollOutcome::Processed,
                    Ok(false) => PollOutcome::Idle,
                    Err(_) => PollOutcome::Failed("claim_or_process_failed"),
                }
            },
        )
        .await;
    });
}

#[cfg(test)]
mod tests {
    use proptest::{
        prelude::*,
        test_runner::{Config, RngSeed, TestRunner},
    };

    use teloxide_antispam::scoring::ScoreComponents;

    use super::*;

    #[test]
    fn generated_component_scores_match_independent_clamp_and_threshold_oracle() {
        let seed = std::env::var("NEDOBOT_PROPTEST_SEED")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(0x11_01_02_03_04_05_06_07);
        let strategy = (
            -20_i32..=120,
            -20_i32..=120,
            -20_i32..=120,
            -20_i32..=120,
            -20_i32..=40,
            -20_i32..=120,
        );
        let mut runner = TestRunner::new(Config {
            cases: 256,
            rng_seed: RngSeed::Fixed(seed),
            failure_persistence: None,
            ..Config::default()
        });
        runner.run(&strategy, |(baseline, first_message, avatar, channel, external, threshold)| {
            let components = ScoreComponents {
                baseline_score: baseline,
                baseline_signals: Value::Array(Vec::new()),
                first_message_score: first_message,
                first_message_signals: Value::Array(Vec::new()),
                avatar_score: avatar,
                avatar_signals: Value::Array(Vec::new()),
                personal_channel_score: channel,
                personal_channel_signals: Value::Array(Vec::new()),
                external_score: external,
                external_signals: Value::Array(Vec::new()),
                review_threshold: threshold,
                first_message_embedding: None,
            };

            // Independent contract: clamp each source separately, cap external
            // reputation at 12, saturate the total at 100, then apply 70/40 bands.
            let expected_score = (baseline.clamp(0, 100)
                + first_message.clamp(0, 100)
                + avatar.clamp(0, 100)
                + channel.clamp(0, 100)
                + external.clamp(0, 12))
                .clamp(0, 100);
            prop_assert_eq!(components.final_score(), expected_score);
            let threshold = threshold.clamp(0, 100);
            let expected_level = if expected_score >= threshold {
                "high"
            } else if expected_score >= 40 {
                "medium"
            } else {
                "low"
            };
            prop_assert_eq!(components.final_level(), expected_level);
            Ok(())
        }).unwrap_or_else(|error| panic!(
            "case_id=audit-score-components seed={seed} sha={} replay=sh scripts/replay_quality_case.sh audit-score-components {seed}: {error}",
            std::env::var("NEDOBOT_TEST_SHA").unwrap_or_else(|_| "local-unpinned".to_owned())
        ));
    }

    #[test]
    fn reputation_gemma_tfidf_and_has_text_follow_the_artifact_contract() {
        let context = FirstMessageScoreContext {
            embedding_spam_probability: Some(0.1),
            linear_spam_probability: Some(0.95),
            ..Default::default()
        };
        let inputs = ReputationInputs {
            has_text: true,
            behavior_available: true,
            ..Default::default()
        };
        let values = reputation_feature_values(&context, &inputs, 0.7, 40);
        assert_eq!(REPUTATION_FEATURE_NAMES[9], "text_gemma_prob");
        assert_eq!(values[9], 0.1);
        assert_eq!(REPUTATION_FEATURE_NAMES[10], "text_tfidf_prob");
        assert_eq!(values[10], 0.95);
        assert_eq!(values[11], 1.0);
        assert_eq!(
            reputation_feature_values(&context, &ReputationInputs::default(), 0.7, 40)[11],
            0.0
        );
    }
    use serde_json::json;

    fn job_with_input(input_json: Value) -> NewUserAuditJob {
        NewUserAuditJob {
            id: 1,
            chat_id: 1,
            telegram_user_id: 1,
            snapshot_hash: "snapshot".to_string(),
            prompt_version: "prompt".to_string(),
            input_json,
            avatar_file_id: None,
            avatar_file_unique_id: None,
            review_threshold: 70,
            assessment_json: None,
            status: crate::features::new_user_audit::repo::NewUserAuditStatus::Succeeded,
            materialization_status:
                crate::features::new_user_audit::repo::MaterializationStatus::Processing,
            attempts: 1,
            generation_fence: 1,
            materialization_attempts: 1,
            materialization_fence: 1,
            audit_generation: 0,
            is_materialization_replay: true,
        }
    }

    fn assessment_without_first_message() -> Value {
        json!({
            "avatar_observation": null,
            "first_message_assessment": null,
            "profile_assessment": {
                "risk_patterns": ["no_material_risk_pattern"],
                "evidence": [],
                "contradictions": ["Нет независимых признаков."],
                "review_priority": "low",
                "confidence": 0.5,
                "summary": "Оснований для проверки нет."
            }
        })
    }

    #[test]
    fn unavailable_embedding_does_not_block_evidence_backed_first_message_scoring() {
        let embedding = best_effort_first_message_embedding(
            Err(anyhow::anyhow!("embedding service unavailable")),
            -1001748745317,
            8692711426,
        );
        assert!(embedding.is_none());

        let assessment = NewUserAuditAssessment::parse(
            r#"{
                "avatar_observation": null,
                "first_message_assessment": {
                    "relation_to_chat": "off_topic",
                    "direct_dm_offer": true,
                    "offtopic_promo": true,
                    "template_campaign": true,
                    "self_reference_grammar": "none_or_unclear",
                    "profile_name_grammar_relation": "not_applicable",
                    "risk_markers": ["paid_easy_task_offer", "direct_messages"],
                    "evidence": [
                        {"marker": "paid_easy_task_offer", "quote": "Доход за день"},
                        {"marker": "direct_messages", "quote": "Пиши в личку"}
                    ],
                    "summary": "Предложение заработка с переходом в личные сообщения.",
                    "confidence": 0.95
                },
                "profile_assessment": {
                    "risk_patterns": ["no_material_risk_pattern"],
                    "evidence": [],
                    "contradictions": [],
                    "review_priority": "high",
                    "confidence": 0.9,
                    "summary": "Текстовый профиль не меняет оценку сообщения."
                }
            }"#,
        )
        .expect("assessment must satisfy the stored contract");
        let score = score_assessment(
            70,
            json!([]),
            &assessment,
            FirstMessageScoreContext::default(),
            70,
        );

        assert_eq!(score.first_message_score, 30);
        assert_eq!(score.final_score(), 100);
        assert!(score.first_message_embedding.is_none());
    }

    #[test]
    fn first_message_reply_context_comes_from_the_job_snapshot() {
        let job = job_with_input(json!({
            "text": {
                "first_message_reply_context_preview":
                    "Как настроить VPN для обхода блокировок?"
            }
        }));

        let reply_context = first_message_reply_context(&job.input_json);

        assert_eq!(reply_context, "Как настроить VPN для обхода блокировок?");
        assert!(is_rkn_vpn_restriction_context(reply_context));
    }

    #[test]
    fn stored_replay_requires_first_message_assessment_when_job_input_has_first_message() {
        let job = job_with_input(json!({
            "text": { "first_message_preview": "Здравствуйте, предлагаю заработок" }
        }));
        let error = parse_stored_assessment(&job, &assessment_without_first_message())
            .expect_err("stored replay must honor first-message input")
            .to_string();

        assert!(error.contains("first_message_assessment must be present"));
    }

    #[test]
    fn stored_replay_rejects_first_message_assessment_without_job_input() {
        let job = job_with_input(json!({ "text": { "first_message_preview": null } }));
        let mut assessment = assessment_without_first_message();
        assessment["first_message_assessment"] = json!({
            "relation_to_chat": "on_topic",
            "direct_dm_offer": false,
            "offtopic_promo": false,
            "template_campaign": false,
            "self_reference_grammar": "none_or_unclear",
            "profile_name_grammar_relation": "not_applicable",
            "risk_markers": [],
            "evidence": [],
            "summary": "Контекста первого сообщения нет.",
            "confidence": 0.8
        });

        let error = parse_stored_assessment(&job, &assessment)
            .expect_err("stored replay must reject an assessment without first-message input")
            .to_string();

        assert!(error.contains("first_message_assessment must be null"));
    }

    #[test]
    fn stored_replay_rejects_avatar_observation_without_avatar_input() {
        let job = job_with_input(json!({ "text": { "first_message_preview": null } }));
        let mut assessment = assessment_without_first_message();
        assessment["avatar_observation"] = json!({
            "primary_class": "ordinary_personal",
            "personal_photo_probability": 0.9,
            "secondary_classes": [],
            "face_visibility": "clear",
            "adult_level": "none",
            "visual_motifs": ["лицо"],
            "description": "Фотография человека.",
            "confidence": 0.8
        });

        let error = parse_stored_assessment(&job, &assessment)
            .expect_err("stored avatar observation requires avatar input")
            .to_string();

        assert!(error.contains("stored avatar observation has no corresponding avatar metadata"));
    }

    #[test]
    fn stored_replay_accepts_text_only_assessment_with_stale_avatar_id() {
        let mut job = job_with_input(json!({ "text": { "first_message_preview": null } }));
        job.avatar_file_id = Some("stale-file-id".to_string());

        let assessment = parse_stored_assessment(&job, &assessment_without_first_message())
            .expect("stored text-only assessment must survive replay");

        assert_eq!(assessment.avatar_observation, None);
    }
}
