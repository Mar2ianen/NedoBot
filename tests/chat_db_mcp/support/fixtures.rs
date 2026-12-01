use crate::support::environment::E2E_TIMEOUT;
use anyhow::Result;
use anyhow::ensure;
use sqlx::postgres::PgPoolOptions;
use sqlx::query;
use sqlx::query_scalar;
use std::path::PathBuf;
use std::process::Output;
use tg_ai_bot_teloxide::config::Config;

pub(crate) fn to_upper_camel(snake: &str) -> String {
    snake
        .split('_')
        .map(|part| {
            let mut chars = part.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(chars).collect::<String>()
            })
        })
        .collect()
}

pub(crate) fn write_instance_profile(
    directory: &std::path::Path,
    instance_id: &str,
    chat_id: i64,
    source_channel_id: i64,
) -> Result<PathBuf> {
    let example = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("config/llm_profiles.toml.example"),
    )?;
    let instance_replaced =
        example.replace("id = \"nedonews\"", &format!("id = \"{instance_id}\""));
    ensure!(
        instance_replaced != example,
        "example profile instance marker must exist"
    );
    let chat_replaced =
        instance_replaced.replace("id = -1001932061163", &format!("id = {chat_id}"));
    ensure!(
        chat_replaced != instance_replaced,
        "example profile chat marker must exist"
    );
    let profile = chat_replaced.replace(
        "source_channel_id = -1001575496091",
        &format!("source_channel_id = {source_channel_id}"),
    );
    ensure!(
        profile != chat_replaced,
        "example profile source marker must exist"
    );
    let profile = profile
        .replace(
            "agent_profile = \"nedonews_default\"",
            "agent_profile = \"agent_default\"",
        )
        .replace(
            "[agent_profiles.nedonews_default]",
            "[agent_profiles.agent_default]",
        )
        .replace("identity = \"NedoBot\"", "identity = \"Test Agent\"")
        .replace(
            "display_name = \"NedoBot\"",
            "display_name = \"Test Agent\"",
        )
        .replace(
            "community_context = \"НедоNews Chat (разрешена только его история)\"",
            "community_context = \"Synthetic community\"",
        )
        .replace(
            "system_prompt_file = \"builtin:nedonews_ask\"",
            "system_prompt_file = \"agent_prompt.md\"",
        )
        .replace(
            "capability_document_file = \"builtin:nedonews_changelog\"\n",
            "",
        )
        .replace(
            "[agent_profiles.nedonews_default.budgets]",
            "[agent_profiles.agent_default.budgets]",
        )
        .replace(
            "[agent_profiles.nedonews_default.memory]",
            "[agent_profiles.agent_default.memory]",
        );
    std::fs::write(directory.join("agent_prompt.md"), "Synthetic test agent.")?;
    let path = directory.join(format!("{instance_id}_profile.toml"));
    std::fs::write(&path, profile)?;
    Ok(path)
}

pub(crate) fn config_for_instance(
    profile: &PathBuf,
    database: &str,
    manifest: &PathBuf,
) -> Result<Config> {
    unsafe {
        std::env::set_var("LLM_PROFILES_PATH", profile);
        std::env::set_var("ASK_DATABASE_URL", database);
        std::env::set_var("MCP_MANIFEST", manifest);
    }
    let mut config = Config::from_env()?;
    config.ask_db_mcp_command = Some(env!("CARGO_BIN_EXE_chat_db_mcp").to_owned());
    config.ask_db_mcp_args.clear();
    config.ask_db_mcp_env = vec!["ASK_DATABASE_URL".into(), "MCP_MANIFEST".into()];
    config.ask_db_mcp_timeout_sec = E2E_TIMEOUT.as_secs();
    config.youtube_subtitles_enabled = false;
    Ok(config)
}

pub(crate) async fn provision_instance(database: &str, profile: &PathBuf) -> Result<()> {
    let output = provision_instance_to_scope(database, profile, true).await?;
    ensure!(
        output.status.success(),
        "instance provisioning failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

pub(crate) async fn provision_instance_to_scope(
    database: &str,
    profile: &PathBuf,
    confirm: bool,
) -> Result<Output> {
    let mut command =
        tokio::process::Command::new(env!("CARGO_BIN_EXE_provision_mcp_instance_scope"));
    command
        .env("DATABASE_URL", database)
        .env("LLM_PROFILES_PATH", profile);
    if confirm {
        command.arg("--confirm-scope-change");
    }
    Ok(command.output().await?)
}

pub(crate) async fn generate_manifest(
    database: &str,
    profile: &PathBuf,
    output: &std::path::Path,
) -> Result<()> {
    let result = tokio::process::Command::new(env!("CARGO_BIN_EXE_generate_mcp_db_manifest"))
        .arg(output)
        .env("DATABASE_URL", database)
        .env("LLM_PROFILES_PATH", profile)
        .output()
        .await?;
    ensure!(
        result.status.success(),
        "manifest generation failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    ensure!(output.is_file(), "generator must write its output manifest");
    Ok(())
}

pub(crate) struct ScopedInstanceFixture<'a> {
    pub(crate) chat_id: i64,
    pub(crate) source_channel_id: i64,
    pub(crate) message_id: i32,
    pub(crate) user_id: i64,
    pub(crate) marker: &'a str,
    pub(crate) chat_note: &'a str,
    pub(crate) user_note: &'a str,
}

pub(crate) struct ForeignScopeFixture<'a> {
    pub(crate) marker: &'a str,
    pub(crate) message_id: i32,
    pub(crate) user_id: i64,
    pub(crate) interaction_first_user_id: i64,
    pub(crate) interaction_second_user_id: i64,
    pub(crate) chat_note: &'a str,
    pub(crate) user_note: &'a str,
}

pub(crate) struct ChatToolBoundsFixtures {
    pub(crate) message_ids: Vec<i32>,
    pub(crate) lookup_user_ids: Vec<i64>,
    pub(crate) lookup_query: String,
}

pub(crate) async fn seed_voice_status_fixtures(
    database: &str,
    chat_id: i64,
    user_id: i64,
    message_ids: [i32; 2],
    error_sentinel: &str,
) -> Result<()> {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(database)
        .await?;
    query("delete from telegram_messages where chat_id = $1 and message_id in (select message_id from voice_transcription_jobs where chat_id = $1 and file_id = 'fixture-voice-file')")
        .bind(chat_id)
        .execute(&pool)
        .await?;
    query("delete from voice_transcription_jobs where chat_id = $1 and file_id = 'fixture-voice-file'")
        .bind(chat_id)
        .execute(&pool)
        .await?;
    for (message_id, status) in message_ids.into_iter().zip(["pending", "failed"]) {
        query("insert into telegram_messages (chat_id, message_id, user_id, has_voice) values ($1, $2, $3, true)")
            .bind(chat_id)
            .bind(message_id)
            .bind(user_id)
            .execute(&pool)
            .await?;
        let error = (status == "failed").then_some(error_sentinel);
        query("insert into voice_transcription_jobs (chat_id, message_id, user_id, file_id, media_kind, status, error) values ($1, $2, $3, 'fixture-voice-file', 'voice', $4, $5)")
            .bind(chat_id)
            .bind(message_id)
            .bind(user_id)
            .bind(status)
            .bind(error)
            .execute(&pool)
            .await?;
    }
    pool.close().await;
    Ok(())
}

pub(crate) async fn seed_long_voice_fixture(
    database: &str,
    chat_id: i64,
    user_id: i64,
    message_id: i32,
    transcript: &str,
) -> Result<()> {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(database)
        .await?;
    query("delete from telegram_messages where chat_id = $1 and message_id in (select message_id from voice_transcription_jobs where chat_id = $1 and file_id = 'long-voice-fixture')")
        .bind(chat_id)
        .execute(&pool)
        .await?;
    query("delete from voice_transcription_jobs where chat_id = $1 and file_id = 'long-voice-fixture'")
        .bind(chat_id)
        .execute(&pool)
        .await?;
    query("insert into telegram_messages (chat_id, message_id, user_id, text, has_voice) values ($1, $2, $3, 'original voice caption', true)")
        .bind(chat_id)
        .bind(message_id)
        .bind(user_id)
        .execute(&pool)
        .await?;
    query("update telegram_messages set text = 'edited voice caption', edited_at = now() where chat_id = $1 and message_id = $2")
        .bind(chat_id)
        .bind(message_id)
        .execute(&pool)
        .await?;
    query("insert into voice_transcription_jobs (chat_id, message_id, user_id, file_id, media_kind, status, raw_transcript, cleaned_text) values ($1, $2, $3, 'long-voice-fixture', 'voice', 'sent', $4, $4)")
        .bind(chat_id)
        .bind(message_id)
        .bind(user_id)
        .bind(transcript)
        .execute(&pool)
        .await?;
    pool.close().await;
    Ok(())
}

pub(crate) async fn seed_hidden_voice_fixtures(
    database: &str,
    chat_id: i64,
    user_id: i64,
    message_ids: [i32; 2],
    transcript_markers: &[String; 2],
) -> Result<()> {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(database)
        .await?;
    query("delete from telegram_messages where chat_id = $1 and message_id in (select message_id from voice_transcription_jobs where chat_id = $1 and file_id = 'hidden-voice-fixture')")
        .bind(chat_id)
        .execute(&pool)
        .await?;
    query("delete from voice_transcription_jobs where chat_id = $1 and file_id = 'hidden-voice-fixture'")
        .bind(chat_id)
        .execute(&pool)
        .await?;
    for (index, (message_id, transcript)) in
        message_ids.into_iter().zip(transcript_markers).enumerate()
    {
        let insert_sql = match index {
            0 => {
                "insert into telegram_messages (chat_id, message_id, user_id, has_voice, spam_marked_at) values ($1, $2, $3, true, now())"
            }
            _ => {
                "insert into telegram_messages (chat_id, message_id, user_id, has_voice, deleted_by_bot_at) values ($1, $2, $3, true, now())"
            }
        };
        query(insert_sql)
            .bind(chat_id)
            .bind(message_id)
            .bind(user_id)
            .execute(&pool)
            .await?;
        query("insert into voice_transcription_jobs (chat_id, message_id, user_id, file_id, media_kind, status, raw_transcript, cleaned_text) values ($1, $2, $3, 'hidden-voice-fixture', 'voice', 'sent', $4, $4)")
            .bind(chat_id)
            .bind(message_id)
            .bind(user_id)
            .bind(transcript)
            .execute(&pool)
            .await?;
    }
    pool.close().await;
    Ok(())
}

pub(crate) async fn seed_chat_tool_bounds(
    database: &str,
    chat_id: i64,
    user_id: i64,
    second_user_id: i64,
    root_message_id: i32,
) -> Result<ChatToolBoundsFixtures> {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(database)
        .await?;
    // A previous interrupted run may have exited before its explicit cleanup.
    // These exact labels are private to this disposable integration fixture.
    query("delete from telegram_user_profiles where telegram_user_id in (select user_id from telegram_messages where chat_id = $1 and text = 'bounds resolver fixture')")
        .bind(chat_id).execute(&pool).await?;
    query("delete from telegram_messages where chat_id = $1 and text in ('bounds recent fixture', 'bounds thread fixture', 'bounds interaction fixture', 'bounds resolver fixture')")
        .bind(chat_id).execute(&pool).await?;
    let mut message_ids = Vec::new();
    for _ in 0..60 {
        let message_id = unique_message_id();
        query("insert into telegram_messages (chat_id, message_id, user_id, text) values ($1, $2, $3, 'bounds recent fixture')")
            .bind(chat_id).bind(message_id).bind(user_id).execute(&pool).await?;
        message_ids.push(message_id);
    }
    let mut thread_parents = Vec::new();
    for _ in 0..5 {
        let message_id = unique_message_id();
        query("insert into telegram_messages (chat_id, message_id, user_id, text, reply_to_message_id) values ($1, $2, $3, 'bounds thread fixture', $4)")
            .bind(chat_id).bind(message_id).bind(user_id).bind(root_message_id).execute(&pool).await?;
        message_ids.push(message_id);
        thread_parents.push(message_id);
    }
    for parent_message_id in thread_parents {
        for _ in 0..5 {
            let message_id = unique_message_id();
            query("insert into telegram_messages (chat_id, message_id, user_id, text, reply_to_message_id) values ($1, $2, $3, 'bounds thread fixture', $4)")
                .bind(chat_id).bind(message_id).bind(user_id).bind(parent_message_id).execute(&pool).await?;
            message_ids.push(message_id);
        }
    }
    for _ in 0..55 {
        let message_id = unique_message_id();
        query("insert into telegram_messages (chat_id, message_id, user_id, text, reply_to_user_id) values ($1, $2, $3, 'bounds interaction fixture', $4)")
            .bind(chat_id).bind(message_id).bind(user_id).bind(second_user_id).execute(&pool).await?;
        message_ids.push(message_id);
    }
    let lookup_query = format!("bounds-resolve-{}", uuid::Uuid::new_v4());
    let mut lookup_user_ids = Vec::new();
    for _ in 0..12 {
        let lookup_user_id = unique_user_id();
        let message_id = unique_message_id();
        query("insert into telegram_user_profiles (telegram_user_id, first_name) values ($1, $2)")
            .bind(lookup_user_id)
            .bind(&lookup_query)
            .execute(&pool)
            .await?;
        query("insert into telegram_messages (chat_id, message_id, user_id, text) values ($1, $2, $3, 'bounds resolver fixture')")
            .bind(chat_id).bind(message_id).bind(lookup_user_id).execute(&pool).await?;
        lookup_user_ids.push(lookup_user_id);
        message_ids.push(message_id);
    }
    pool.close().await;
    Ok(ChatToolBoundsFixtures {
        message_ids,
        lookup_user_ids,
        lookup_query,
    })
}

pub(crate) async fn seed_instance_data(
    database: &str,
    fixture: ScopedInstanceFixture<'_>,
) -> Result<()> {
    let ScopedInstanceFixture {
        chat_id,
        source_channel_id,
        message_id,
        user_id,
        marker: message,
        chat_note,
        user_note,
    } = fixture;
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(database)
        .await?;
    query("insert into telegram_user_profiles (telegram_user_id, first_name) values ($1, $2)")
        .bind(user_id)
        .bind(message)
        .execute(&pool)
        .await?;
    query("insert into telegram_messages (chat_id, message_id, user_id, text) values ($1, $2, $3, $4)")
        .bind(chat_id)
        .bind(message_id)
        .bind(user_id)
        .bind(message)
        .execute(&pool)
        .await?;
    query("insert into voice_transcription_jobs (chat_id, message_id, user_id, file_id, media_kind, status, raw_transcript, cleaned_text) values ($1, $2, $3, 'fixture-file-id', 'voice', 'sent', $4, $4)")
        .bind(chat_id)
        .bind(message_id)
        .bind(user_id)
        .bind(message)
        .execute(&pool)
        .await?;
    query("insert into telegram_message_url_evidence (chat_id, message_id, parser_version, item_index, kind, source, target_sha256, host, display_hint, privacy_sensitive) values ($1, $2, 2, 0, 'url', 'visible_text', $3, 'example.invalid', $4, true)")
        .bind(chat_id)
        .bind(message_id)
        .bind(format!("{:064x}", user_id as u64))
        .bind(format!("https://example.invalid/{message}"))
        .execute(&pool)
        .await?;
    query("insert into telegram_chat_notes (chat_id, note, created_by_user_id) values ($1, $2, 1)")
        .bind(chat_id)
        .bind(chat_note)
        .execute(&pool)
        .await?;
    query("insert into telegram_user_notes (chat_id, telegram_user_id, note, created_by_user_id) values ($1, $2, $3, 1)")
        .bind(chat_id)
        .bind(user_id)
        .bind(user_note)
        .execute(&pool)
        .await?;
    query("insert into telegram_chat_users (chat_id, telegram_user_id, is_spammer, spam_score) values ($1, $2, true, 99)")
        .bind(chat_id)
        .bind(user_id)
        .execute(&pool)
        .await?;
    query("insert into ask_runs (chat_id, command_message_id, requester_user_id, question, status) values ($1, $2, $3, $4, 'completed')")
        .bind(chat_id)
        .bind(message_id)
        .bind(user_id)
        .bind(format!("ask-run-{message}"))
        .execute(&pool)
        .await?;
    let comment_job_id: i64 = query_scalar("insert into post_comment_jobs (discussion_chat_id, discussion_message_id, source_channel_id, source_message_id, cleaned_post_text, status) values ($1, $2, $3, $4, $5, 'pending') returning id")
        .bind(chat_id)
        .bind(message_id)
        .bind(source_channel_id)
        .bind(message_id)
        .bind(message)
        .fetch_one(&pool)
        .await?;
    query("insert into llm_generations (post_comment_job_id, provider, model, prompt, response, final_html) values ($1, 'fixture', 'scope-test', $2, $2, $2)")
        .bind(comment_job_id)
        .bind(format!("llm-generation-{message}"))
        .execute(&pool)
        .await?;
    query("insert into search_runs (post_comment_job_id, status, queries, results) values ($1, 'completed', jsonb_build_array($2::text), jsonb_build_array(jsonb_build_object('title', $2::text)))")
        .bind(comment_job_id)
        .bind(format!("search-run-{message}"))
        .execute(&pool)
        .await?;
    let embedding = format!("[{}]", vec!["0"; 312].join(","));
    query("insert into post_history_entries (post_comment_job_id, source_channel_id, source_message_id, post_text, bot_comment, summary, embedding, status) values ($1, $2, $3, $4, 'fixture comment', $5, $6::vector(312), 'ready')")
        .bind(comment_job_id)
        .bind(source_channel_id)
        .bind(message_id)
        .bind(message)
        .bind(format!("memory-note-{message}"))
        .bind(embedding)
        .execute(&pool)
        .await?;
    Ok(())
}

pub(crate) async fn seed_cross_scope_interaction(
    database: &str,
    foreign_chat_id: i64,
    author_user_id: i64,
    replied_user_id: i64,
) -> Result<i32> {
    let message_id = unique_message_id();
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(database)
        .await?;
    query("insert into telegram_messages (chat_id, message_id, user_id, text, reply_to_user_id) values ($1, $2, $3, 'cross-scope interaction marker', $4)")
        .bind(foreign_chat_id)
        .bind(message_id)
        .bind(author_user_id)
        .bind(replied_user_id)
        .execute(&pool)
        .await?;
    pool.close().await;
    Ok(message_id)
}

pub(crate) async fn seed_note_page_data(
    database: &str,
    chat_id: i64,
    user_id: i64,
    marker: &str,
) -> Result<()> {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(database)
        .await?;
    for index in 0..20 {
        query("insert into telegram_chat_notes (chat_id, note, created_by_user_id) values ($1, $2, 1)")
            .bind(chat_id)
            .bind(format!("{marker}-chat-note-page-{index:02}"))
            .execute(&pool)
            .await?;
        query("insert into telegram_user_notes (chat_id, telegram_user_id, note, created_by_user_id) values ($1, $2, $3, 1)")
            .bind(chat_id)
            .bind(user_id)
            .bind(format!("{marker}-user-note-page-{index:02}"))
            .execute(&pool)
            .await?;
    }
    pool.close().await;
    Ok(())
}

pub(crate) struct PublicProjectionRegression {
    pub(crate) bot_user_id: i64,
    pub(crate) bot_message_id: i32,
    pub(crate) other_bot_user_id: i64,
    pub(crate) other_bot_message_id: i32,
    pub(crate) via_bot_author_id: i64,
    pub(crate) via_bot_message_id: i32,
    pub(crate) via_bot_reply_author_id: i64,
    pub(crate) voice_message_id: i32,
    pub(crate) sender_chat_message_id: i32,
    pub(crate) missing_profile_message_id: i32,
    pub(crate) auto_forward_message_id: i32,
    pub(crate) manual_forward_user_id: i64,
    pub(crate) manual_forward_message_id: i32,
    pub(crate) spam_user_id: i64,
    pub(crate) spam_message_id: i32,
    pub(crate) deleted_user_id: i64,
    pub(crate) deleted_message_id: i32,
    pub(crate) missing_profile_user_id: i64,
    pub(crate) bot_marker: String,
    pub(crate) other_bot_marker: String,
    pub(crate) via_bot_marker: String,
    pub(crate) transcript_marker: String,
    pub(crate) sender_chat_marker: String,
    pub(crate) missing_profile_marker: String,
    pub(crate) auto_forward_marker: String,
    pub(crate) manual_forward_marker: String,
    pub(crate) spam_marker: String,
    pub(crate) deleted_marker: String,
}

pub(crate) async fn seed_public_message_projection_regression(
    database: &str,
) -> Result<PublicProjectionRegression> {
    let chat_id = -1001932061163_i64;
    let bot_user_id = unique_user_id();
    let bot_message_id = unique_public_fixture_message_id();
    let other_bot_user_id = unique_user_id();
    let other_bot_message_id = unique_public_fixture_message_id();
    let via_bot_author_id = unique_user_id();
    let via_bot_message_id = unique_public_fixture_message_id();
    let via_bot_reply_author_id = unique_user_id();
    let via_bot_reply_message_id = unique_public_fixture_message_id();
    let voice_message_id = unique_public_fixture_message_id();
    let sender_chat_message_id = unique_public_fixture_message_id();
    let missing_profile_user_id = unique_user_id();
    let missing_profile_message_id = unique_public_fixture_message_id();
    let auto_forward_message_id = unique_public_fixture_message_id();
    let manual_forward_user_id = unique_user_id();
    let manual_forward_message_id = unique_public_fixture_message_id();
    let spam_user_id = unique_user_id();
    let spam_message_id = unique_public_fixture_message_id();
    let deleted_user_id = unique_user_id();
    let deleted_message_id = unique_public_fixture_message_id();
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let bot_marker = format!("synthetic bot visibility {nonce}");
    let other_bot_marker = format!("synthetic other bot visibility {nonce}");
    let via_bot_marker = format!("synthetic via bot visibility {nonce}");
    let transcript_marker = format!("synthetic voice transcript {nonce}");
    let sender_chat_marker = format!("synthetic sender chat visibility {nonce}");
    let missing_profile_marker = format!("synthetic missing profile visibility {nonce}");
    let auto_forward_marker = format!("synthetic automatic forward visibility {nonce}");
    let manual_forward_marker = format!("synthetic manual forward visibility {nonce}");
    let spam_marker = format!("hidden spam message {nonce}");
    let deleted_marker = format!("hidden deleted message {nonce}");
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(database)
        .await?;

    query("insert into telegram_user_profiles (telegram_user_id, first_name, is_bot) values ($1, 'synthetic bot', true)")
        .bind(bot_user_id)
        .execute(&pool)
        .await?;
    query("insert into telegram_user_profiles (telegram_user_id, first_name, is_bot) values ($1, 'synthetic second bot', true)")
        .bind(other_bot_user_id)
        .execute(&pool)
        .await?;
    query("insert into telegram_user_profiles (telegram_user_id, first_name, is_bot) values ($1, 'synthetic via-bot author', false)")
        .bind(via_bot_author_id)
        .execute(&pool)
        .await?;
    query("insert into telegram_user_profiles (telegram_user_id, first_name, is_bot) values ($1, 'synthetic via-bot replier', false)")
        .bind(via_bot_reply_author_id)
        .execute(&pool)
        .await?;
    query("insert into telegram_user_profiles (telegram_user_id, first_name, is_bot) values ($1, 'synthetic manual forward author', false)")
        .bind(manual_forward_user_id)
        .execute(&pool)
        .await?;
    query("insert into telegram_messages (chat_id, message_id, user_id, text, via_bot_id) values ($1, $2, $3, $4, $3)")
        .bind(chat_id).bind(bot_message_id).bind(bot_user_id).bind(&bot_marker)
        .execute(&pool).await?;
    query("insert into telegram_messages (chat_id, message_id, user_id, text) values ($1, $2, $3, $4)")
        .bind(chat_id).bind(other_bot_message_id).bind(other_bot_user_id).bind(&other_bot_marker)
        .execute(&pool).await?;
    query("insert into telegram_messages (chat_id, message_id, user_id, via_bot_id, text) values ($1, $2, $3, $4, $5)")
        .bind(chat_id).bind(via_bot_message_id).bind(via_bot_author_id).bind(other_bot_user_id).bind(&via_bot_marker)
        .execute(&pool).await?;
    query("insert into telegram_messages (chat_id, message_id, user_id, text, reply_to_message_id, reply_to_user_id) values ($1, $2, $3, 'synthetic reply to via-bot author', $4, $5)")
        .bind(chat_id).bind(via_bot_reply_message_id).bind(via_bot_reply_author_id).bind(via_bot_message_id).bind(via_bot_author_id)
        .execute(&pool).await?;
    query("insert into telegram_messages (chat_id, message_id, user_id, has_voice) values ($1, $2, $3, true)")
        .bind(chat_id).bind(voice_message_id).bind(bot_user_id)
        .execute(&pool).await?;
    query("insert into voice_transcription_jobs (chat_id, message_id, user_id, file_id, media_kind, status, cleaned_text, raw_transcript) values ($1, $2, $3, 'synthetic-file-id', 'voice', 'sent', $4, $4)")
        .bind(chat_id).bind(voice_message_id).bind(bot_user_id).bind(&transcript_marker)
        .execute(&pool).await?;
    query("insert into telegram_messages (chat_id, message_id, sender_chat_id, text) values ($1, $2, -1007770001, $3)")
        .bind(chat_id).bind(sender_chat_message_id).bind(&sender_chat_marker)
        .execute(&pool).await?;
    query("insert into telegram_messages (chat_id, message_id, user_id, text, reply_to_message_id, reply_to_user_id) values ($1, $2, $3, $4, $5, $6)")
        .bind(chat_id).bind(missing_profile_message_id).bind(missing_profile_user_id).bind(&missing_profile_marker).bind(voice_message_id).bind(bot_user_id)
        .execute(&pool).await?;
    query("insert into telegram_messages (chat_id, message_id, source_channel_id, is_automatic_forward, is_forwarded, text) values ($1, $2, -1003330001, true, true, $3)")
        .bind(chat_id).bind(auto_forward_message_id).bind(&auto_forward_marker)
        .execute(&pool).await?;
    query("insert into telegram_messages (chat_id, message_id, user_id, is_forwarded, text) values ($1, $2, $3, true, $4)")
        .bind(chat_id).bind(manual_forward_message_id).bind(manual_forward_user_id).bind(&manual_forward_marker)
        .execute(&pool).await?;
    query("insert into telegram_messages (chat_id, message_id, user_id, text, spam_marked_at) values ($1, $2, $3, $4, now())")
        .bind(chat_id).bind(spam_message_id).bind(spam_user_id).bind(&spam_marker)
        .execute(&pool).await?;
    query("insert into telegram_messages (chat_id, message_id, user_id, text, deleted_by_bot_at) values ($1, $2, $3, $4, now())")
        .bind(chat_id).bind(deleted_message_id).bind(deleted_user_id).bind(&deleted_marker)
        .execute(&pool).await?;
    pool.close().await;

    Ok(PublicProjectionRegression {
        bot_user_id,
        bot_message_id,
        other_bot_user_id,
        other_bot_message_id,
        via_bot_author_id,
        via_bot_message_id,
        via_bot_reply_author_id,
        voice_message_id,
        sender_chat_message_id,
        missing_profile_message_id,
        auto_forward_message_id,
        manual_forward_user_id,
        manual_forward_message_id,
        spam_user_id,
        spam_message_id,
        deleted_user_id,
        deleted_message_id,
        missing_profile_user_id,
        bot_marker,
        other_bot_marker,
        via_bot_marker,
        transcript_marker,
        sender_chat_marker,
        missing_profile_marker,
        auto_forward_marker,
        manual_forward_marker,
        spam_marker,
        deleted_marker,
    })
}

pub(crate) fn unique_user_id() -> i64 {
    let bytes = uuid::Uuid::new_v4();
    let mut id_bytes = [0_u8; 8];
    id_bytes[1..].copy_from_slice(&bytes.as_bytes()[..7]);
    i64::from_be_bytes(id_bytes).max(1)
}

pub(crate) fn unique_message_id() -> i32 {
    let bytes = uuid::Uuid::new_v4();
    i32::from_be_bytes([
        0,
        bytes.as_bytes()[0],
        bytes.as_bytes()[1],
        bytes.as_bytes()[2],
    ])
    .max(1)
}

pub(crate) fn unique_public_fixture_message_id() -> i32 {
    let bytes = uuid::Uuid::new_v4();
    let offset = u32::from_be_bytes([
        0,
        bytes.as_bytes()[0],
        bytes.as_bytes()[1],
        bytes.as_bytes()[2],
    ]);
    2_000_000_000 + (offset % 100_000_000) as i32
}

pub(crate) async fn restore_example_scope(database: &str) -> Result<()> {
    let example =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("config/llm_profiles.toml.example");
    let output = provision_instance_to_scope(database, &example, true).await?;
    ensure!(
        output.status.success(),
        "cannot restore test DB scope: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}
