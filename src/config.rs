#[derive(Clone)]
#[allow(dead_code)]
pub struct SearchMcpTools {
    pub web: String,
    pub github: String,
    pub reddit: String,
}

const DEFAULT_COMMENT_BLOCKED_SOURCE_DOMAINS: &[&str] = &[
    "meduza.io",
    "theins.ru",
    "tvrain.tv",
    "novayagazeta.eu",
    "zona.media",
    "istories.media",
    "holod.media",
    "verstka.media",
    "proekt.media",
    "thebell.io",
    "currenttime.tv",
    "svoboda.org",
    "severreal.org",
    "ridl.io",
    "doxa.team",
    "7x7-journal.ru",
    "paperpaper.ru",
];

use crate::community::ChatRegistry;
use crate::config_file::{CommunityConfig, RiskProfile, TelegramIdRiskModel};
#[cfg(feature = "ask")]
use crate::features::ask::profile::AgentProfile;
use crate::features::chat_read_api::types::ChatReadScope;
use crate::llm::profiles::{Egress, LlmProfiles, RouteRequirements};

const DEFAULT_LLM_PROFILES_PATH: &str = "config/llm_profiles.toml.example";

#[derive(Clone)]
#[allow(dead_code)]
pub struct Config {
    pub community: CommunityConfig,
    pub chat_registry: ChatRegistry,
    pub flood_shadow_enabled: bool,
    pub source_channel_id: i64,
    pub discussion_chat_id: i64,
    pub render_timezone: String,
    pub stats_locale: String,
    pub chat_invite_url: String,
    pub chat_invite_label: String,
    pub post_signature_marker: String,
    pub post_signature_aliases: Vec<String>,
    pub llm_profiles_path: Option<String>,
    pub llm_profiles: Option<LlmProfiles>,
    #[cfg(feature = "ask")]
    pub agent_profile: Option<AgentProfile>,
    pub llm_temperature: f32,
    pub llm_max_tokens: u32,
    pub llm_proxy_url: Option<String>,
    pub memory_llm_temperature: f32,
    pub memory_llm_max_tokens: u32,
    pub rag_enabled: bool,
    pub rag_embedding_url: String,
    pub rag_embedding_model: String,
    pub rag_embedding_timeout_sec: u64,
    pub embedding_spam_similarity_supporting_threshold: Option<f64>,
    pub embedding_spam_similarity_strong_threshold: Option<f64>,
    pub rag_top_k: usize,
    pub rag_min_similarity: f32,
    pub rag_temporal_half_life_days: f32,
    pub chat_retrieval_embeddings_enabled: bool,
    pub chat_retrieval_embedding_url: String,
    pub chat_retrieval_embedding_model: String,
    pub chat_retrieval_embedding_timeout_sec: u64,
    pub chat_retrieval_embedding_query_prefix: String,
    pub chat_retrieval_embedding_document_prefix: String,
    pub chat_retrieval_embedding_batch_size: usize,
    pub chat_retrieval_embedding_poll_sec: u64,
    pub chat_retrieval_shadow_enabled: bool,
    pub chat_retrieval_evidence_enabled: bool,
    pub chat_retrieval_evidence_min_score: f64,
    pub chat_retrieval_window_days: i64,
    pub chat_retrieval_half_life_days: f64,
    pub search_enabled: bool,
    pub search_extract_temperature: f32,
    pub search_extract_max_tokens: u32,
    pub search_mcp_command: Option<String>,
    pub search_mcp_args: Vec<String>,
    pub search_mcp_env: Vec<String>,
    pub search_mcp_timeout_sec: u64,
    pub search_query_timeout_sec: u64,
    pub search_mcp_tools: SearchMcpTools,
    pub search_mcp_fetch_tool: Option<String>,
    pub search_fetch_top_n: usize,
    pub search_fetch_max_chars: usize,
    pub youtube_subtitles_enabled: bool,
    pub youtube_subtitles_command: Option<String>,
    pub youtube_subtitles_languages: Vec<String>,
    pub youtube_subtitles_timeout_sec: u64,
    pub youtube_subtitles_max_chars: usize,
    pub youtube_subtitles_max_videos: usize,
    pub comment_blocked_source_domains: Vec<String>,
    pub comment_blocked_terms: Vec<String>,
    pub search_github_mcp_command: Option<String>,
    pub search_github_mcp_args: Vec<String>,
    pub search_github_mcp_env: Vec<String>,
    pub search_github_mcp_tools: Vec<String>,
    pub groq_api_key: String,
    pub new_user_audit_enabled: bool,
    pub avatar_embeddings_enabled: bool,
    pub new_user_audit_max_tokens: u32,
    pub linear_spam_model: Option<std::sync::Arc<teloxide_antispam::logreg::LinearSpamModel>>,
    pub embedding_spam_model:
        Option<std::sync::Arc<teloxide_antispam::embedding::EmbeddingSpamModel>>,
    pub reputation_model: Option<std::sync::Arc<teloxide_statistics::reputation::ReputationModel>>,
    pub gemini_thinking_budget: u32,
    pub owner_telegram_id: Option<i64>,
    pub send_owner_preview: bool,
    pub ask_enabled: bool,
    pub ask_allow_chat_admins: bool,
    pub ask_private_user_ids: Vec<i64>,
    pub ask_llm_temperature: f32,
    pub ask_llm_max_tokens: u32,
    pub ask_max_steps: usize,
    pub ask_action_timeout_sec: u64,
    pub ask_total_timeout_sec: u64,
    pub ask_max_concurrency: usize,
    pub ask_db_mcp_command: Option<String>,
    pub ask_db_mcp_args: Vec<String>,
    pub ask_db_mcp_env: Vec<String>,
    pub ask_db_mcp_timeout_sec: u64,
    pub ask_python_sandbox_enabled: bool,
    pub ask_python_sandbox_image: Option<String>,
    pub profile_refresh_concurrency: usize,
    pub comment_custom_emoji_id: Option<String>,
    pub first_comment_max_image_mb: u32,
    pub tech_custom_emoji_id: Option<String>,
    pub amd_custom_emoji_id: Option<String>,
    pub radeon_custom_emoji_id: Option<String>,
    pub ryzen_custom_emoji_id: Option<String>,
    pub voice: VoiceConfig,
    pub public_base_url: Option<String>,
    pub static_files_dir: String,
}

#[derive(Clone)]
pub struct VoiceConfig {
    pub enabled: bool,
    pub auto_transcribe: bool,
    pub max_duration_sec: u32,
    pub max_file_mb: u32,
    pub short_text_max_chars: usize,
    pub language: String,
    pub asr_provider: String,
    pub asr_model: String,
    pub asr_shadow_enabled: bool,
    pub asr_shadow_model: String,
    pub asr_temperature: f32,
    pub cleanup_temperature: f32,
    pub cleanup_max_tokens: u32,
    pub render_expandable_chapters: bool,
    pub send_full_file: bool,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            auto_transcribe: false,
            max_duration_sec: 600,
            max_file_mb: 20,
            short_text_max_chars: 400,
            language: "ru".to_string(),
            asr_provider: "gemini".to_string(),
            asr_model: "gemini-3.5-transcribe".to_string(),
            asr_shadow_enabled: false,
            asr_shadow_model: "whisper-large-v3-turbo".to_string(),
            asr_temperature: 0.0,
            cleanup_temperature: 0.2,
            cleanup_max_tokens: 1800,
            render_expandable_chapters: true,
            send_full_file: true,
        }
    }
}

impl Config {
    /// The reviewed primary MCP scope is always derived from validated community
    /// configuration, never from MCP tool arguments.
    pub fn mcp_read_scope(&self) -> anyhow::Result<ChatReadScope> {
        ChatReadScope::new(
            self.community.instance.id.clone(),
            self.discussion_chat_id,
            (self.source_channel_id != 0).then_some(self.source_channel_id),
        )
    }

    #[cfg(feature = "ask")]
    pub fn ask_agent_route(&self) -> &str {
        self.agent_profile
            .as_ref()
            .map_or("ask", |profile| profile.model_route.as_str())
    }

    /// The MCP database currently exposes only the configured primary chat.
    /// Reject any other managed chat before starting retrieval.
    pub fn mcp_read_scope_for_chat(&self, requested_chat_id: i64) -> anyhow::Result<ChatReadScope> {
        let scope = self.mcp_read_scope()?;
        anyhow::ensure!(
            requested_chat_id == scope.discussion_chat_id(),
            "MCP read-model scope is configured for the primary chat only; /ask retrieval is not enabled for this secondary chat"
        );
        Ok(scope)
    }

    pub fn chat_by_id(&self, chat_id: i64) -> Option<crate::community::ChatRef<'_>> {
        self.chat_registry.chat_by_id(&self.community, chat_id)
    }

    pub fn chat_by_key(&self, key: &str) -> Option<crate::community::ChatRef<'_>> {
        self.chat_registry.chat_by_key(&self.community, key)
    }

    pub fn managed_chat_ids(&self) -> impl Iterator<Item = i64> + '_ {
        self.chat_registry.managed_chat_ids()
    }

    pub fn chat_allows(
        &self,
        chat_id: i64,
        feature: fn(&crate::config_file::ChatConfig) -> bool,
    ) -> bool {
        self.chat_by_id(chat_id)
            .is_some_and(|chat| feature(chat.config))
    }

    #[cfg(feature = "manual-moderation")]
    pub fn manual_moderation_enabled_for_chat(&self, chat_id: i64) -> bool {
        self.community.manual_moderation.enabled
            && self.chat_allows(chat_id, |chat| chat.manual_moderation)
    }

    pub fn moderation_risk_profile(&self) -> Option<&RiskProfile> {
        self.community
            .risk_profiles
            .get(self.community.moderation.risk_profile.trim())
    }

    pub fn reviewer_user_ids(&self) -> &[i64] {
        &self.community.moderation.reviewer_user_ids
    }

    pub fn chat_invite_url_for_chat(&self, chat_id: i64) -> Option<String> {
        let chat = self.chat_by_id(chat_id)?;
        chat.config
            .invite_url_env
            .as_deref()
            .and_then(env_optional)
            .or_else(|| {
                (chat.config.id == self.discussion_chat_id)
                    .then(|| self.chat_invite_url.clone())
                    .filter(|value| !value.trim().is_empty())
            })
    }

    pub fn chat_invite_label_for_chat(&self, chat_id: i64) -> Option<String> {
        let chat = self.chat_by_id(chat_id)?;
        chat.config
            .invite_label
            .clone()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| {
                (chat.config.id == self.discussion_chat_id)
                    .then(|| self.chat_invite_label.clone())
                    .filter(|value| !value.trim().is_empty())
            })
    }

    pub fn first_comment_invite_url(
        &self,
        discussion_chat_id: i64,
        source_channel_id: i64,
    ) -> Option<String> {
        self.first_comment_route(discussion_chat_id, source_channel_id)
            .and_then(|route| route.invite_url_env.as_deref().and_then(env_optional))
            .or_else(|| self.chat_invite_url_for_chat(discussion_chat_id))
            .or_else(|| env_optional("CHAT_INVITE_URL"))
    }

    pub fn first_comment_route(
        &self,
        discussion_chat_id: i64,
        source_channel_id: i64,
    ) -> Option<&crate::config_file::FirstCommentRoute> {
        self.first_comment_route_for_chat(discussion_chat_id)
            .find(|route| route.source_channel_id == source_channel_id)
    }

    pub fn first_comment_render_config(
        &self,
        discussion_chat_id: i64,
        source_channel_id: i64,
    ) -> Self {
        let mut scoped = self.clone();
        if let Some(url) = self.first_comment_invite_url(discussion_chat_id, source_channel_id) {
            scoped.chat_invite_url = url;
        }
        if let Some(route) = self.first_comment_route(discussion_chat_id, source_channel_id) {
            if !route.invite_label.trim().is_empty() {
                scoped.chat_invite_label = route.invite_label.clone();
            }
            scoped.post_signature_marker = route.post_signature_marker.clone();
            scoped.post_signature_aliases = route
                .post_signature_aliases
                .iter()
                .filter(|value| !value.trim().is_empty())
                .cloned()
                .collect();
        } else if let Some(label) = self.chat_invite_label_for_chat(discussion_chat_id) {
            scoped.chat_invite_label = label;
        }
        scoped
    }

    fn first_comment_invite_url_for_route(
        &self,
        route: &crate::config_file::FirstCommentRoute,
    ) -> Option<String> {
        route
            .invite_url_env
            .as_deref()
            .and_then(env_optional)
            .or_else(|| {
                self.chat_by_key(&route.discussion_chat)
                    .and_then(|chat| self.chat_invite_url_for_chat(chat.config.id))
            })
            .or_else(|| env_optional("CHAT_INVITE_URL"))
    }

    pub fn first_comment_route_for_chat(
        &self,
        chat_id: i64,
    ) -> impl Iterator<Item = &crate::config_file::FirstCommentRoute> {
        let chat_key = self.chat_by_id(chat_id).map(|chat| chat.key);
        self.community
            .first_comment
            .routes
            .iter()
            .filter(move |route| chat_key.as_deref() == Some(route.discussion_chat.as_str()))
    }

    pub fn from_env() -> anyhow::Result<Self> {
        let llm_profiles_path = env_optional("LLM_PROFILES_PATH")
            .or_else(|| Some(DEFAULT_LLM_PROFILES_PATH.to_string()));
        let llm_profiles = llm_profiles_path
            .as_deref()
            .map(LlmProfiles::from_path)
            .transpose()?;
        let runtime = llm_profiles
            .as_ref()
            .map(|profiles| profiles.runtime.clone())
            .ok_or_else(|| anyhow::anyhow!("LLM profile runtime settings are not configured"))?;
        let profiles = llm_profiles
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("LLM profiles are not configured"))?;
        let community = community_config_from_profiles(profiles)?;
        #[cfg(feature = "ask")]
        let agent_profile = if community.ask.agent_profile.is_some()
            || community.ask.enabled
            || runtime.ask_enabled
        {
            Some(AgentProfile::resolve(
                profiles,
                llm_profiles_path
                    .as_deref()
                    .expect("profile path is configured when profiles loaded"),
                &community.instance.id,
                community.ask.agent_profile.as_deref(),
            )?)
        } else {
            None
        };
        let chat_registry = ChatRegistry::new(&community)?;
        let primary_chat_id = primary_chat_id(&community, &chat_registry)?;
        let first_comment_route = primary_first_comment_route(&community, &chat_registry);
        let source_channel_id = first_comment_route
            .map(|route| route.source_channel_id)
            .or(runtime.source_channel_id)
            .unwrap_or_default();
        let chat_invite_label = first_comment_route
            .map(|route| route.invite_label.clone())
            .filter(|value| !value.trim().is_empty())
            .or(runtime.chat_invite_label)
            .unwrap_or_default();
        let post_signature_marker = first_comment_route
            .map(|route| route.post_signature_marker.clone())
            .filter(|value| !value.trim().is_empty())
            .or(runtime.post_signature_marker)
            .unwrap_or_default();
        let post_signature_aliases = first_comment_route
            .map(|route| {
                route
                    .post_signature_aliases
                    .iter()
                    .filter(|value| !value.trim().is_empty())
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let primary_chat = chat_registry
            .chat_by_id(&community, primary_chat_id)
            .ok_or_else(|| anyhow::anyhow!("primary community chat is not registered"))?;
        let chat_invite_url = primary_chat
            .config
            .invite_url_env
            .as_deref()
            .and_then(env_optional)
            .or_else(|| {
                first_comment_route
                    .and_then(|route| route.invite_url_env.as_deref())
                    .and_then(env_optional)
            })
            .or_else(|| env_optional("CHAT_INVITE_URL"))
            .unwrap_or_default();
        let moderation_section_present = profiles.moderation.is_some();
        let ask_section_present = profiles.ask.is_some();
        let voice_section_present = profiles.voice.is_some();
        let telegram_section_present = profiles.telegram.is_some();
        let community_voice_enabled = community.voice.enabled;
        let community_ask_enabled = community.ask.enabled;
        let community_timezone = community.instance.timezone.clone();
        let community_owner_id = community.telegram.owners.first().copied();
        let community_moderation_enabled = community.moderation.enabled;

        let mut config = Self {
            community,
            chat_registry,
            flood_shadow_enabled: env_bool("FLOOD_SHADOW_ENABLED", false)?,
            source_channel_id,
            discussion_chat_id: primary_chat_id,
            render_timezone: community_timezone,
            stats_locale: runtime.stats_locale.clone(),
            chat_invite_url,
            chat_invite_label,
            post_signature_marker,
            post_signature_aliases,
            llm_profiles_path,
            llm_profiles,
            #[cfg(feature = "ask")]
            agent_profile,
            llm_temperature: runtime.llm_temperature,
            llm_max_tokens: runtime.llm_max_tokens,
            llm_proxy_url: env_optional("LLM_PROXY_URL"),
            memory_llm_temperature: runtime.memory_llm_temperature,
            memory_llm_max_tokens: runtime.memory_llm_max_tokens,
            rag_enabled: runtime.rag_enabled,
            rag_embedding_url: runtime.rag_embedding_url,
            rag_embedding_model: runtime.rag_embedding_model,
            rag_embedding_timeout_sec: runtime.rag_embedding_timeout_sec,
            embedding_spam_similarity_supporting_threshold: runtime
                .embedding_spam_similarity_supporting_threshold,
            embedding_spam_similarity_strong_threshold: runtime
                .embedding_spam_similarity_strong_threshold,
            rag_top_k: runtime.rag_top_k,
            rag_min_similarity: runtime.rag_min_similarity,
            rag_temporal_half_life_days: runtime.rag_temporal_half_life_days,
            chat_retrieval_embeddings_enabled: runtime.chat_retrieval_embeddings_enabled,
            chat_retrieval_embedding_url: runtime.chat_retrieval_embedding_url,
            chat_retrieval_embedding_model: runtime.chat_retrieval_embedding_model,
            chat_retrieval_embedding_timeout_sec: runtime.chat_retrieval_embedding_timeout_sec,
            chat_retrieval_embedding_query_prefix: runtime.chat_retrieval_embedding_query_prefix,
            chat_retrieval_embedding_document_prefix: runtime
                .chat_retrieval_embedding_document_prefix,
            chat_retrieval_embedding_batch_size: runtime.chat_retrieval_embedding_batch_size,
            chat_retrieval_embedding_poll_sec: runtime.chat_retrieval_embedding_poll_sec,
            chat_retrieval_shadow_enabled: runtime.chat_retrieval_shadow_enabled,
            chat_retrieval_evidence_enabled: runtime.chat_retrieval_evidence_enabled,
            chat_retrieval_evidence_min_score: runtime.chat_retrieval_evidence_min_score,
            chat_retrieval_window_days: runtime.chat_retrieval_window_days,
            chat_retrieval_half_life_days: runtime.chat_retrieval_half_life_days,
            search_enabled: runtime.search_enabled,
            search_extract_temperature: runtime.search_extract_temperature,
            search_extract_max_tokens: runtime.search_extract_max_tokens,
            search_mcp_command: runtime.search_mcp_command,
            search_mcp_args: runtime.search_mcp_args,
            search_mcp_env: runtime.search_mcp_env,
            search_mcp_timeout_sec: runtime.search_mcp_timeout_sec,
            search_query_timeout_sec: runtime.search_query_timeout_sec,
            search_mcp_tools: SearchMcpTools {
                web: runtime.search_mcp_tool_web,
                github: runtime.search_mcp_tool_github,
                reddit: runtime.search_mcp_tool_reddit,
            },
            search_mcp_fetch_tool: runtime.search_mcp_tool_fetch,
            search_fetch_top_n: runtime.search_fetch_top_n,
            search_fetch_max_chars: runtime.search_fetch_max_chars,
            youtube_subtitles_enabled: runtime.youtube_subtitles_enabled,
            youtube_subtitles_command: runtime.youtube_subtitles_command,
            youtube_subtitles_languages: runtime.youtube_subtitles_languages,
            youtube_subtitles_timeout_sec: runtime.youtube_subtitles_timeout_sec,
            youtube_subtitles_max_chars: runtime.youtube_subtitles_max_chars,
            youtube_subtitles_max_videos: runtime.youtube_subtitles_max_videos,
            comment_blocked_source_domains: if runtime.comment_blocked_source_domains.is_empty() {
                DEFAULT_COMMENT_BLOCKED_SOURCE_DOMAINS
                    .iter()
                    .map(ToString::to_string)
                    .collect()
            } else {
                runtime.comment_blocked_source_domains
            },
            comment_blocked_terms: runtime.comment_blocked_terms,
            search_github_mcp_command: runtime.search_github_mcp_command,
            search_github_mcp_args: runtime.search_github_mcp_args,
            search_github_mcp_env: runtime.search_github_mcp_env,
            search_github_mcp_tools: runtime.search_github_mcp_tools,
            groq_api_key: env_or("GROQ_API_KEY", ""),
            new_user_audit_enabled: if moderation_section_present {
                community_moderation_enabled
            } else {
                runtime.new_user_audit_enabled
            },
            avatar_embeddings_enabled: runtime.avatar_embeddings_enabled,
            new_user_audit_max_tokens: runtime.new_user_audit_max_tokens,
            gemini_thinking_budget: runtime.gemini_thinking_budget,
            owner_telegram_id: if telegram_section_present {
                community_owner_id
            } else {
                runtime.owner_telegram_id
            },
            send_owner_preview: runtime.send_owner_preview,
            ask_enabled: if ask_section_present {
                community_ask_enabled
            } else {
                runtime.ask_enabled
            },
            ask_allow_chat_admins: runtime.ask_allow_chat_admins,
            ask_private_user_ids: runtime.ask_private_user_ids,
            ask_llm_temperature: runtime.ask_llm_temperature,
            ask_llm_max_tokens: runtime.ask_llm_max_tokens,
            ask_max_steps: runtime.ask_max_steps,
            ask_action_timeout_sec: runtime.ask_action_timeout_sec,
            ask_total_timeout_sec: runtime.ask_total_timeout_sec,
            ask_max_concurrency: runtime.ask_max_concurrency,
            ask_db_mcp_command: runtime.ask_db_mcp_command,
            ask_db_mcp_args: runtime.ask_db_mcp_args,
            ask_db_mcp_env: runtime.ask_db_mcp_env,
            ask_db_mcp_timeout_sec: runtime.ask_db_mcp_timeout_sec,
            ask_python_sandbox_enabled: runtime.ask_python_sandbox_enabled,
            ask_python_sandbox_image: runtime.ask_python_sandbox_image,
            profile_refresh_concurrency: runtime.profile_refresh_concurrency,
            comment_custom_emoji_id: runtime.comment_custom_emoji_id,
            first_comment_max_image_mb: runtime.first_comment_max_image_mb,
            tech_custom_emoji_id: runtime.tech_custom_emoji_id,
            amd_custom_emoji_id: runtime.amd_custom_emoji_id,
            radeon_custom_emoji_id: runtime.radeon_custom_emoji_id,
            ryzen_custom_emoji_id: runtime.ryzen_custom_emoji_id,
            voice: VoiceConfig {
                enabled: if voice_section_present {
                    community_voice_enabled
                } else {
                    runtime.voice_transcription_enabled
                },
                auto_transcribe: runtime.voice_auto_transcribe,
                max_duration_sec: runtime.voice_max_duration_sec,
                max_file_mb: runtime.voice_max_file_mb,
                short_text_max_chars: runtime.voice_short_text_max_chars,
                language: runtime.voice_language,
                asr_provider: runtime.voice_asr_provider,
                asr_model: runtime.voice_asr_model,
                asr_shadow_enabled: runtime.voice_asr_shadow_enabled,
                asr_shadow_model: runtime.voice_asr_shadow_model,
                asr_temperature: runtime.voice_asr_temperature,
                cleanup_temperature: runtime.voice_cleanup_temperature,
                cleanup_max_tokens: runtime.voice_cleanup_max_tokens,
                render_expandable_chapters: runtime.voice_render_expandable_chapters,
                send_full_file: runtime.voice_send_full_file,
            },
            public_base_url: runtime.public_base_url,
            static_files_dir: runtime.static_files_dir,
            linear_spam_model: None,
            embedding_spam_model: None,
            reputation_model: None,
        };
        if config.community.moderation.linear_spam_enabled {
            let path = config
                .community
                .moderation
                .linear_spam_model_path
                .as_deref()
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "moderation.linear_spam_enabled=true requires linear_spam_model_path"
                    )
                })?;
            let json = std::fs::read_to_string(path)
                .map_err(|error| anyhow::anyhow!("cannot read nn spam model {path:?}: {error}"))?;
            let model = teloxide_antispam::logreg::load_model(&json)
                .map_err(|error| anyhow::anyhow!("cannot parse nn spam model {path:?}: {error}"))?;
            tracing::info!(
                version = model.version.as_str(),
                calibration_version = model.calibration.version.as_str(),
                supporting_threshold = model.calibration.supporting_threshold,
                strong_threshold = model.calibration.strong_threshold,
                path,
                "loaded linear spam model"
            );
            config.linear_spam_model = Some(std::sync::Arc::new(model));
        }
        if config.community.moderation.embedding_spam_enabled {
            let path = config
                .community
                .moderation
                .embedding_spam_model_path
                .as_deref()
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "moderation.embedding_spam_enabled=true requires embedding_spam_model_path"
                    )
                })?;
            let json = std::fs::read_to_string(path).map_err(|error| {
                anyhow::anyhow!("cannot read embedding spam model {path:?}: {error}")
            })?;
            let model =
                teloxide_antispam::embedding::EmbeddingSpamModel::load(&json).map_err(|error| {
                    anyhow::anyhow!("cannot parse embedding spam model {path:?}: {error}")
                })?;
            tracing::info!(
                version = model.version.as_str(),
                embedding_model = model.embedding_model.as_str(),
                dim = model.dim,
                calibration_version = model.calibration.version.as_str(),
                supporting_threshold = model.calibration.supporting_threshold,
                strong_threshold = model.calibration.strong_threshold,
                path,
                "loaded embedding spam model"
            );
            config.embedding_spam_model = Some(std::sync::Arc::new(model));
        }
        #[cfg(not(feature = "moderation"))]
        if config.community.moderation.reputation_enabled {
            anyhow::bail!("moderation.reputation_enabled requires cargo feature moderation");
        }
        #[cfg(feature = "moderation")]
        if config.community.moderation.reputation_enabled {
            let path = config
                .community
                .moderation
                .reputation_model_path
                .as_deref()
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "moderation.reputation_enabled=true requires reputation_model_path"
                    )
                })?;
            let json = std::fs::read_to_string(path).map_err(|error| {
                anyhow::anyhow!("cannot read reputation model {path:?}: {error}")
            })?;
            let model =
                teloxide_statistics::reputation::ReputationModel::load(&json).map_err(|error| {
                    anyhow::anyhow!("cannot parse reputation model {path:?}: {error}")
                })?;
            let supported = crate::features::new_user_audit::service::REPUTATION_FEATURE_NAMES;
            anyhow::ensure!(
                model
                    .features
                    .iter()
                    .all(|feature| supported.contains(&feature.as_str())),
                "reputation model contains unsupported features"
            );
            tracing::info!(
                version = model.version.as_str(),
                features = ?model.features,
                calibration_version = model.calibration.version.as_str(),
                supporting_threshold = model.calibration.supporting_threshold,
                strong_threshold = model.calibration.strong_threshold,
                path,
                "loaded reputation model"
            );
            config.reputation_model = Some(std::sync::Arc::new(model));
        }
        Ok(config)
    }

    pub fn validate_runtime_secrets(&self) -> anyhow::Result<()> {
        let mut errors = Vec::new();
        if self.community.moderation.decision.enabled
            && std::env::var(&self.community.moderation.decision.api_key_env)
                .map_or(true, |value| value.trim().is_empty())
        {
            errors.push("decision enabled but its API key is missing".to_owned());
        }

        if let Err(error) = validate_community_config(&self.community, &self.chat_registry) {
            errors.push(error.to_string());
        }

        if self.community.first_comment.enabled
            && self
                .community
                .first_comment
                .routes
                .iter()
                .any(|route| self.first_comment_invite_url_for_route(route).is_none())
        {
            errors.push(
                "first_comment.enabled=true requires an invite URL environment variable on every route/chat"
                    .to_string(),
            );
        }
        #[cfg(feature = "ask")]
        if self.ask_enabled {
            let missing_ask_chat_invites = self
                .community
                .chats
                .iter()
                .filter(|(_, chat)| chat.ask)
                .filter(|(_, chat)| self.chat_invite_url_for_chat(chat.id).is_none())
                .map(|(key, _)| key.as_str())
                .collect::<Vec<_>>();
            if !missing_ask_chat_invites.is_empty() {
                errors.push(format!(
                    "ask.enabled=true requires an invite URL for every ask chat: {}",
                    missing_ask_chat_invites.join(", ")
                ));
            }

            if let Some(default_chat_key) = self.community.ask.default_chat.as_deref() {
                match self.chat_by_key(default_chat_key) {
                    None => errors.push(format!(
                        "ask.default_chat references unknown chat {default_chat_key:?}"
                    )),
                    Some(chat)
                        if self.chat_invite_url_for_chat(chat.config.id).is_none()
                            && !missing_ask_chat_invites.contains(&default_chat_key) =>
                    {
                        errors.push(format!(
                            "ask.enabled=true requires an invite URL for ask.default_chat {default_chat_key:?}"
                        ));
                    }
                    Some(_) => {}
                }
            }
        }
        if self.ask_enabled && !cfg!(feature = "ask") {
            errors.push("ASK_ENABLED=true but binary lacks cargo feature ask".to_string());
        }
        let gateway = &self.community.ask.gateway;
        if gateway.mention_enabled
            || gateway.reply_to_bot_enabled
            || gateway.private_messages_enabled
        {
            #[cfg(feature = "ask")]
            let missing_agent_profile = self.agent_profile.is_none();
            #[cfg(not(feature = "ask"))]
            let missing_agent_profile = true;
            if !self.ask_enabled || missing_agent_profile {
                errors.push(
                    "ask.gateway requires ask.enabled=true and a valid AgentProfile".to_string(),
                );
            }
            if !self.community.chats.values().any(|chat| chat.ask) {
                errors
                    .push("ask.gateway requires at least one ask-enabled managed chat".to_string());
            }
            if gateway.private_messages_enabled
                && (self.community.ask.default_chat.is_none()
                    || self.ask_private_user_ids.is_empty())
            {
                errors.push("ask.gateway.private_messages_enabled requires ask.default_chat and an explicit private user allowlist".to_string());
            }
        }
        if self.voice.enabled && !cfg!(feature = "voice") {
            errors.push(
                "voice transcription is enabled but binary lacks cargo feature voice".to_string(),
            );
        }
        if self.flood_shadow_enabled && !cfg!(feature = "flood") {
            errors
                .push("FLOOD_SHADOW_ENABLED=true but binary lacks cargo feature flood".to_string());
        }
        if self.new_user_audit_enabled && !cfg!(feature = "moderation") {
            errors.push(
                "new-user moderation is enabled but binary lacks cargo feature moderation"
                    .to_string(),
            );
        }
        if self.community.moderation.local_cascade.mode
            != crate::config_file::LocalCascadeMode::Disabled
            && !self.new_user_audit_enabled
        {
            errors.push("local_cascade requires new_user_audit_enabled=true".to_owned());
        }
        if self.community.moderation.captcha_enabled && !self.new_user_audit_enabled {
            errors.push(
                "moderation.captcha_enabled=true requires new_user_audit_enabled=true".to_string(),
            );
        }

        if let Err(error) = teloxide::utils::time::TimeContext::from_name(&self.render_timezone) {
            errors.push(format!("invalid RENDER_TIMEZONE: {error}"));
        }
        if self.stats_locale != "ru" && self.stats_locale != "en" {
            errors.push("stats_locale must be \"ru\" or \"en\"".to_string());
        }

        if self.llm_profiles.is_some() {
            self.validate_profile_routes(&mut errors);
        } else {
            errors.push("LLM_PROFILES_PATH must configure authoritative LLM routes".to_string());
        }

        #[cfg(feature = "ask")]
        if let Some(profile) = &self.agent_profile {
            let compiled_tools = crate::features::ask::mcp_client::compiled_agent_tool_names();
            for tool in &profile.tool_allowlist {
                if !compiled_tools.iter().any(|compiled| compiled == tool) {
                    errors.push(format!(
                        "agent profile {:?} requests tool {tool:?} outside the compiled /ask policy",
                        profile.key
                    ));
                }
            }
        }

        if self.search_enabled {
            validate_search_config(&mut errors, self);
        }
        if self.youtube_subtitles_enabled {
            validate_youtube_subtitles_config(&mut errors, self);
        }

        if self.voice.enabled {
            validate_voice_asr_secret(&mut errors, self);
            // Gemini audio ASR не принимает video notes; для них используется
            // настроенный Groq media fallback даже без сравнительного shadow.
            if self.voice.asr_shadow_enabled
                || self
                    .voice
                    .asr_provider
                    .trim()
                    .eq_ignore_ascii_case("gemini")
            {
                validate_voice_asr_shadow_secret(&mut errors, self);
            }
        }

        if self.rag_enabled {
            self.validate_rag_retrieval_config(&mut errors);
        }
        self.validate_chat_retrieval_config(&mut errors);

        if self.new_user_audit_enabled {
            require_positive(
                &mut errors,
                "NEW_USER_AUDIT_MAX_TOKENS",
                self.new_user_audit_max_tokens,
            );
            self.validate_embedding_config(&mut errors);
        }
        if self.avatar_embeddings_enabled {
            if !self.new_user_audit_enabled {
                errors.push(
                    "avatar_embeddings_enabled=true requires new_user_audit_enabled=true"
                        .to_string(),
                );
            }
            self.validate_embedding_config(&mut errors);
        }
        match (
            self.embedding_spam_similarity_supporting_threshold,
            self.embedding_spam_similarity_strong_threshold,
        ) {
            (None, None) => {}
            (Some(supporting), Some(strong))
                if supporting.is_finite()
                    && strong.is_finite()
                    && (0.0..=1.0).contains(&supporting)
                    && (supporting..=1.0).contains(&strong) => {}
            _ => errors.push(
                "embedding spam similarity thresholds must both be set, finite, within 0..=1, and strong must be >= supporting".to_string(),
            ),
        }
        if (self
            .embedding_spam_similarity_supporting_threshold
            .is_some()
            || self.embedding_spam_similarity_strong_threshold.is_some())
            && !self.new_user_audit_enabled
        {
            errors.push(
                "embedding spam similarity thresholds require new_user_audit_enabled=true"
                    .to_string(),
            );
        }
        if self.profile_refresh_concurrency == 0 {
            errors.push("PROFILE_REFRESH_CONCURRENCY must be greater than 0".to_string());
        }

        #[cfg(feature = "ask")]
        if self.ask_enabled {
            if self.owner_telegram_id.is_none() {
                errors.push("ASK_ENABLED=true requires OWNER_TELEGRAM_ID".to_string());
            }
            if self.ask_max_steps == 0 {
                errors.push("ASK_MAX_STEPS must be greater than 0".to_string());
            }
            if self.ask_action_timeout_sec == 0 {
                errors.push("ASK_ACTION_TIMEOUT_SEC must be greater than 0".to_string());
            }
            if self.ask_total_timeout_sec == 0 {
                errors.push("ASK_TOTAL_TIMEOUT_SEC must be greater than 0".to_string());
            }
            if self.ask_max_concurrency == 0 {
                errors.push("ASK_MAX_CONCURRENCY must be greater than 0".to_string());
            }
            if self.ask_db_mcp_command.is_none() {
                // In-process MCP is the alternative to the stdio child:
                // it reads the same ASK_DATABASE_URL/MCP_MANIFEST env
                // contracts directly in this process.
                let in_process_env_ready = ["ASK_DATABASE_URL", "MCP_MANIFEST"]
                    .iter()
                    .all(|name| std::env::var(name).is_ok_and(|v| !v.trim().is_empty()));
                if !in_process_env_ready {
                    errors.push(
                        "ASK_ENABLED=true requires ASK_DB_MCP_COMMAND or in-process ASK_DATABASE_URL+MCP_MANIFEST"
                            .to_string(),
                    );
                }
            }
            if self.ask_db_mcp_timeout_sec == 0 {
                errors.push("ASK_DB_MCP_TIMEOUT_SEC must be greater than 0".to_string());
            }
        }
        if self.ask_python_sandbox_enabled {
            if !self.ask_enabled {
                errors
                    .push("ask_python_sandbox_enabled=true requires ask_enabled=true".to_string());
            }
            if self
                .ask_python_sandbox_image
                .as_deref()
                .is_none_or(|image| !is_immutable_image_id(image))
            {
                errors.push(
                    "ask_python_sandbox_enabled=true requires ask_python_sandbox_image=sha256:<64 hex digits>".to_string(),
                );
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            anyhow::bail!(
                "invalid runtime secret configuration:\n- {}",
                errors.join("\n- ")
            )
        }
    }

    fn validate_profile_routes(&self, errors: &mut Vec<String>) {
        let Some(profiles) = self.llm_profiles.as_ref() else {
            return;
        };
        let mut routes = Vec::new();
        if self.community.first_comment.enabled {
            routes.extend([
                (
                    "first_comment",
                    RouteRequirements {
                        requires_system_prompt: true,
                        num_predict: Some(self.llm_max_tokens),
                        ..RouteRequirements::default()
                    },
                ),
                (
                    "first_comment",
                    RouteRequirements {
                        requires_images: true,
                        requires_system_prompt: true,
                        num_predict: Some(self.llm_max_tokens),
                        ..RouteRequirements::default()
                    },
                ),
            ]);
        }
        if self.rag_enabled {
            routes.push((
                "memory",
                RouteRequirements {
                    requires_system_prompt: true,
                    num_predict: Some(self.memory_llm_max_tokens),
                    ..RouteRequirements::default()
                },
            ));
        }
        if self.voice.enabled {
            routes.push((
                "voice_cleanup",
                RouteRequirements {
                    requires_system_prompt: true,
                    num_predict: Some(self.voice.cleanup_max_tokens),
                    ..RouteRequirements::default()
                },
            ));
        }
        if self.search_enabled {
            routes.push((
                "search_extract",
                RouteRequirements {
                    requires_system_prompt: true,
                    num_predict: Some(self.search_extract_max_tokens),
                    ..RouteRequirements::default()
                },
            ));
        }
        if self.new_user_audit_enabled {
            for requires_images in [false, true] {
                routes.push((
                    "new_user_audit",
                    RouteRequirements {
                        requires_images,
                        requires_system_prompt: true,
                        // Runtime допускает json_schema, json_object и prompt_only:
                        // окончательный контракт контролирует Rust validator.
                        num_predict: Some(self.new_user_audit_max_tokens),
                        ..RouteRequirements::default()
                    },
                ));
            }
        }
        #[cfg(feature = "ask")]
        if self.ask_enabled {
            for requires_images in [false, true] {
                routes.push((
                    self.ask_agent_route(),
                    RouteRequirements {
                        requires_images,
                        requires_tools: true,
                        requires_system_prompt: true,
                        ..RouteRequirements::default()
                    },
                ));
            }
        }

        let mut required_secrets = std::collections::BTreeMap::new();
        let mut required_proxy_providers = std::collections::BTreeMap::new();
        for (route, requirements) in routes {
            match profiles.resolve_route(route, &requirements) {
                Ok(resolved) => {
                    for selection in resolved.selections {
                        required_secrets
                            .entry(selection.provider.api_key_env.as_str())
                            .or_insert((selection.provider_key, route));
                        if selection.provider.egress == Egress::Proxy {
                            required_proxy_providers
                                .entry(selection.provider_key)
                                .or_insert(route);
                        }
                    }
                }
                Err(error) => {
                    errors.push(format!("LLM profile route {route:?} is invalid: {error}"))
                }
            }
        }
        for (api_key_env, (provider_key, route)) in required_secrets {
            let configured = std::env::var(api_key_env).is_ok_and(|value| !value.trim().is_empty());
            if !configured {
                errors.push(format!(
                    "LLM profile route {route:?} requires non-empty {api_key_env} for provider {provider_key:?}"
                ));
            }
        }
        if self
            .llm_proxy_url
            .as_deref()
            .is_none_or(|value| value.trim().is_empty())
        {
            for (provider_key, route) in required_proxy_providers {
                errors.push(format!(
                    "LLM profile route {route:?} selects proxy egress for provider {provider_key:?}, but LLM_PROXY_URL is not configured"
                ));
            }
        }
    }

    fn validate_rag_retrieval_config(&self, errors: &mut Vec<String>) {
        self.validate_embedding_config(errors);
        require_positive(errors, "RAG_TOP_K", self.rag_top_k);
        require_in_unit_interval(errors, "RAG_MIN_SIMILARITY", self.rag_min_similarity);
        require_positive(
            errors,
            "RAG_TEMPORAL_HALF_LIFE_DAYS",
            self.rag_temporal_half_life_days,
        );
    }

    fn validate_chat_retrieval_config(&self, errors: &mut Vec<String>) {
        if self.chat_retrieval_evidence_enabled && !self.chat_retrieval_shadow_enabled {
            errors.push(
                "CHAT_RETRIEVAL_EVIDENCE_ENABLED=true requires CHAT_RETRIEVAL_SHADOW_ENABLED=true"
                    .to_string(),
            );
        }
        if self.chat_retrieval_shadow_enabled && !self.chat_retrieval_embeddings_enabled {
            errors.push(
                "CHAT_RETRIEVAL_SHADOW_ENABLED=true requires CHAT_RETRIEVAL_EMBEDDINGS_ENABLED=true"
                    .to_string(),
            );
        }
        if !self.chat_retrieval_embeddings_enabled {
            return;
        }

        require_http_url(
            errors,
            "CHAT_RETRIEVAL_EMBEDDING_URL",
            &self.chat_retrieval_embedding_url,
        );
        require_non_empty(
            errors,
            "CHAT_RETRIEVAL_EMBEDDING_MODEL",
            &self.chat_retrieval_embedding_model,
        );
        if self.chat_retrieval_embedding_model
            != crate::features::memory::embedding::EMBEDDINGGEMMA2_MODEL_ID
        {
            errors.push(format!(
                "CHAT_RETRIEVAL_EMBEDDING_MODEL must match the pinned encoder {:?}",
                crate::features::memory::embedding::EMBEDDINGGEMMA2_MODEL_ID
            ));
        }
        require_positive(
            errors,
            "CHAT_RETRIEVAL_EMBEDDING_TIMEOUT_SEC",
            self.chat_retrieval_embedding_timeout_sec,
        );
        require_non_empty(
            errors,
            "CHAT_RETRIEVAL_EMBEDDING_QUERY_PREFIX",
            &self.chat_retrieval_embedding_query_prefix,
        );
        require_non_empty(
            errors,
            "CHAT_RETRIEVAL_EMBEDDING_DOCUMENT_PREFIX",
            &self.chat_retrieval_embedding_document_prefix,
        );
        require_positive(
            errors,
            "CHAT_RETRIEVAL_EMBEDDING_BATCH_SIZE",
            self.chat_retrieval_embedding_batch_size,
        );
        require_positive(
            errors,
            "CHAT_RETRIEVAL_EMBEDDING_POLL_SEC",
            self.chat_retrieval_embedding_poll_sec,
        );
        require_positive(
            errors,
            "CHAT_RETRIEVAL_WINDOW_DAYS",
            self.chat_retrieval_window_days,
        );
        require_positive(
            errors,
            "CHAT_RETRIEVAL_HALF_LIFE_DAYS",
            self.chat_retrieval_half_life_days,
        );
    }

    fn validate_embedding_config(&self, errors: &mut Vec<String>) {
        require_http_url(errors, "RAG_EMBEDDING_URL", &self.rag_embedding_url);
        require_non_empty(errors, "RAG_EMBEDDING_MODEL", &self.rag_embedding_model);
        if self.rag_embedding_model != crate::features::memory::embedding::EMBEDDINGGEMMA2_MODEL_ID
        {
            errors.push(format!(
                "RAG_EMBEDDING_MODEL must match the pinned encoder {:?}",
                crate::features::memory::embedding::EMBEDDINGGEMMA2_MODEL_ID
            ));
        }
        require_positive(
            errors,
            "RAG_EMBEDDING_TIMEOUT_SEC",
            self.rag_embedding_timeout_sec,
        );
    }
}

#[derive(Clone, Debug)]
pub struct McpInstanceSettings {
    pub scope: ChatReadScope,
    pub public_enabled: bool,
}

/// Loads only non-secret MCP/community settings from the selected profile.
/// The HTTP MCP process uses this instead of loading bot tokens or API keys.
pub fn load_mcp_instance_settings(profile_path: &str) -> anyhow::Result<McpInstanceSettings> {
    let profiles = LlmProfiles::from_path(profile_path)?;
    let community = community_config_from_profiles(&profiles)?;
    let registry = ChatRegistry::new(&community)?;
    let discussion_chat_id = primary_chat_id(&community, &registry)?;
    let source_channel_id = primary_first_comment_route(&community, &registry)
        .map(|route| route.source_channel_id)
        .or(profiles.runtime.source_channel_id)
        .filter(|id| *id != 0);
    let scope = ChatReadScope::new(
        community.instance.id.clone(),
        discussion_chat_id,
        source_channel_id,
    )?;
    Ok(McpInstanceSettings {
        scope,
        public_enabled: community.public_mcp.enabled,
    })
}

fn is_immutable_image_id(value: &str) -> bool {
    let Some(digest) = value.strip_prefix("sha256:") else {
        return false;
    };
    digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn require_non_empty(errors: &mut Vec<String>, key: &str, value: &str) {
    if value.trim().is_empty() {
        errors.push(format!("{key} must not be empty"));
    }
}

fn require_http_url(errors: &mut Vec<String>, key: &str, value: &str) {
    if value.trim().is_empty() {
        errors.push(format!("{key} must not be empty"));
        return;
    }
    let valid = reqwest::Url::parse(value)
        .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some());
    if !valid {
        errors.push(format!("{key} must be an absolute HTTP(S) URL"));
    }
}

fn require_positive<T>(errors: &mut Vec<String>, key: &str, value: T)
where
    T: PartialOrd + From<u8>,
{
    if value <= T::from(0) {
        errors.push(format!("{key} must be greater than 0"));
    }
}

fn require_in_unit_interval(errors: &mut Vec<String>, key: &str, value: f32) {
    if !(0.0..=1.0).contains(&value) {
        errors.push(format!("{key} must be between 0 and 1"));
    }
}

fn validate_search_config(errors: &mut Vec<String>, config: &Config) {
    if config.search_mcp_command.is_none() {
        errors.push("SEARCH_ENABLED=true requires non-empty SEARCH_MCP_COMMAND".to_string());
    }

    if config.search_mcp_timeout_sec == 0 {
        errors.push("SEARCH_MCP_TIMEOUT_SEC must be greater than 0".to_string());
    }

    if config.search_query_timeout_sec == 0 {
        errors.push("SEARCH_QUERY_TIMEOUT_SEC must be greater than 0".to_string());
    }

    if config.search_fetch_max_chars == 0 {
        errors.push("SEARCH_FETCH_MAX_CHARS must be greater than 0".to_string());
    }
}

pub const YOUTUBE_SUBTITLES_MAX_TIMEOUT_SEC: u64 = 120;
pub const YOUTUBE_SUBTITLES_MIN_PAGE_CHARS: usize = 256;
pub const YOUTUBE_SUBTITLES_MAX_PAGE_CHARS: usize = 50_000;
pub const YOUTUBE_SUBTITLES_MAX_VIDEOS: usize = 5;

pub(crate) fn youtube_language_selectors_are_valid(value: &str) -> bool {
    !value.trim().is_empty()
        && value.split(',').all(|language| {
            !language.is_empty()
                && language
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'*' | b'-'))
        })
}

fn validate_youtube_subtitles_config(errors: &mut Vec<String>, config: &Config) {
    match config.youtube_subtitles_command.as_deref() {
        None | Some("") => errors.push(
            "YOUTUBE_SUBTITLES_ENABLED=true requires non-empty YOUTUBE_SUBTITLES_COMMAND"
                .to_string(),
        ),
        Some(command) if command.trim().is_empty() => errors.push(
            "YOUTUBE_SUBTITLES_ENABLED=true requires non-empty YOUTUBE_SUBTITLES_COMMAND"
                .to_string(),
        ),
        Some(command) if !command_is_available(command) => errors.push(format!(
            "YOUTUBE_SUBTITLES_COMMAND={command} was not found on PATH"
        )),
        Some(_) => {}
    }
    if config.youtube_subtitles_languages.is_empty()
        || config
            .youtube_subtitles_languages
            .iter()
            .any(|language| language.trim().is_empty())
    {
        errors.push(
            "YOUTUBE_SUBTITLES_LANGUAGES must contain at least one non-empty language selector"
                .to_string(),
        );
    }
    if !(1..=YOUTUBE_SUBTITLES_MAX_TIMEOUT_SEC).contains(&config.youtube_subtitles_timeout_sec) {
        errors.push("YOUTUBE_SUBTITLES_TIMEOUT_SEC must be in 1..=120".to_string());
    }
    if !(YOUTUBE_SUBTITLES_MIN_PAGE_CHARS..=YOUTUBE_SUBTITLES_MAX_PAGE_CHARS)
        .contains(&config.youtube_subtitles_max_chars)
    {
        errors.push("YOUTUBE_SUBTITLES_MAX_CHARS must be in 256..=50000".to_string());
    }
    if !(1..=YOUTUBE_SUBTITLES_MAX_VIDEOS).contains(&config.youtube_subtitles_max_videos) {
        errors.push("YOUTUBE_SUBTITLES_MAX_VIDEOS must be in 1..=5".to_string());
    }
    if !youtube_language_selectors_are_valid(&config.youtube_subtitles_languages.join(",")) {
        errors.push("YOUTUBE_SUBTITLES_LANGUAGES contains invalid selectors".to_string());
    }
}

fn command_is_available(command: &str) -> bool {
    let path = std::path::Path::new(command);
    if command.contains(std::path::MAIN_SEPARATOR) {
        return path.is_file();
    }

    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
        .any(|directory| directory.join(command).is_file())
}

fn validate_voice_asr_secret(errors: &mut Vec<String>, config: &Config) {
    match config.voice.asr_provider.trim().to_lowercase().as_str() {
        "groq" => require_secret(
            errors,
            "GROQ_API_KEY",
            &config.groq_api_key,
            "VOICE_ASR_PROVIDER=groq",
        ),
        "gemini" => {
            require_secret_from_environment(errors, "GEMINI_API_KEY", "VOICE_ASR_PROVIDER=gemini")
        }
        provider => errors.push(format!(
            "VOICE_ASR_PROVIDER={provider} is unsupported; supported providers: groq, gemini"
        )),
    }
    if config.voice.asr_model.trim().is_empty() {
        errors.push("VOICE_ASR_MODEL must not be empty".to_string());
    }
}

fn validate_voice_asr_shadow_secret(errors: &mut Vec<String>, config: &Config) {
    let shadow_provider = match config.voice.asr_provider.trim().to_lowercase().as_str() {
        "groq" => "gemini",
        "gemini" => "groq",
        _ => return,
    };
    match shadow_provider {
        "groq" => require_secret(
            errors,
            "GROQ_API_KEY",
            &config.groq_api_key,
            "VOICE_ASR_SHADOW_PROVIDER=groq",
        ),
        "gemini" => require_secret_from_environment(
            errors,
            "GEMINI_API_KEY",
            "VOICE_ASR_SHADOW_PROVIDER=gemini",
        ),
        _ => unreachable!("shadow provider is derived from the supported primary providers"),
    }
    if config.voice.asr_shadow_model.trim().is_empty() {
        errors.push("VOICE_ASR_SHADOW_MODEL must not be empty".to_string());
    }
}

fn require_secret(errors: &mut Vec<String>, key: &str, value: &str, context: &str) {
    if value.trim().is_empty() {
        errors.push(format!("{context} requires non-empty {key}"));
    }
}

fn require_secret_from_environment(errors: &mut Vec<String>, key: &str, context: &str) {
    if !std::env::var(key).is_ok_and(|value| !value.trim().is_empty()) {
        errors.push(format!("{context} requires non-empty {key}"));
    }
}

fn parse_bool(key: &str, value: &str) -> anyhow::Result<bool> {
    match value {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => anyhow::bail!("{key} must be true, false, 1, or 0"),
    }
}

#[cfg(test)]
fn env_parse<T>(key: &str, default: T, expected: &str) -> anyhow::Result<T>
where
    T: std::str::FromStr,
{
    let Some(value) = env_value(key) else {
        return Ok(default);
    };
    parse_env_value(key, &value, expected)
}

#[cfg(test)]
fn env_value(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_string())
}

#[cfg(test)]
fn parse_env_value<T>(key: &str, value: &str, expected: &str) -> anyhow::Result<T>
where
    T: std::str::FromStr,
{
    value
        .parse()
        .map_err(|_| anyhow::anyhow!("{key} must be {expected}"))
}

pub(crate) fn community_config_from_profiles(
    profiles: &LlmProfiles,
) -> anyhow::Result<CommunityConfig> {
    let instance = profiles
        .instance
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing required [instance] community configuration"))?;
    let telegram = profiles
        .telegram
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing required [telegram] community configuration"))?;
    let chats = profiles
        .chats
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing required [chats.*] community configuration"))?;
    if chats.is_empty() {
        anyhow::bail!("community configuration must define at least one managed chat");
    }

    let community = CommunityConfig {
        instance,
        telegram,
        chats,
        moderation: profiles.moderation.clone().unwrap_or_default(),
        manual_moderation: profiles.manual_moderation.clone().unwrap_or_default(),
        spam_reputation: profiles.spam_reputation.clone().unwrap_or_default(),
        voice: profiles.voice.clone().unwrap_or_default(),
        ask: profiles.ask.clone().unwrap_or_default(),
        first_comment: profiles.first_comment.clone().unwrap_or_default(),
        public_mcp: profiles.public_mcp.clone().unwrap_or_default(),
        risk_profiles: profiles.risk_profiles.clone(),
    };
    let registry = ChatRegistry::new(&community)?;
    validate_community_config(&community, &registry)?;
    Ok(community)
}

fn validate_community_config(
    community: &CommunityConfig,
    registry: &ChatRegistry,
) -> anyhow::Result<()> {
    if community.instance.id.trim().is_empty() {
        anyhow::bail!("instance.id must not be empty");
    }
    if community.instance.display_name.trim().is_empty() {
        anyhow::bail!("instance.display_name must not be empty");
    }
    if community.instance.timezone.trim().is_empty() {
        anyhow::bail!("instance.timezone must not be empty");
    }
    let manual_moderation_chat_enabled =
        community.chats.values().any(|chat| chat.manual_moderation);
    for (key, chat) in &community.chats {
        if (chat.moderation_delete_target_message || chat.moderation_delete_command_message)
            && !chat.manual_moderation
        {
            anyhow::bail!(
                "chats.{key} moderation message deletion requires manual_moderation=true"
            );
        }
    }
    if community.manual_moderation.enabled {
        require_compiled_feature("manual-moderation", cfg!(feature = "manual-moderation"))?;
        if !manual_moderation_chat_enabled {
            anyhow::bail!(
                "manual_moderation.enabled=true requires at least one chat with manual_moderation=true"
            );
        }
    } else if manual_moderation_chat_enabled {
        anyhow::bail!("chats.*.manual_moderation=true requires manual_moderation.enabled=true");
    }
    if community.moderation.enabled {
        require_compiled_feature("moderation", cfg!(feature = "moderation"))?;
        let profile_name = community.moderation.risk_profile.trim();
        if profile_name.is_empty() {
            anyhow::bail!("moderation.enabled=true requires moderation.risk_profile");
        }
        let profile = community
            .risk_profiles
            .get(profile_name)
            .ok_or_else(|| anyhow::anyhow!("unknown moderation risk profile {profile_name:?}"))?;
        validate_risk_profile(profile_name, profile)?;
        let review_chat = community.moderation.review_chat.as_deref().ok_or_else(|| {
            anyhow::anyhow!("moderation.enabled=true requires moderation.review_chat")
        })?;
        let review_chat = registry
            .chat_by_key(community, review_chat)
            .ok_or_else(|| anyhow::anyhow!("moderation.review_chat references unknown chat"))?;
        if !review_chat.config.review_destination {
            anyhow::bail!("moderation.review_chat must point to a review_destination chat");
        }
        if community.moderation.reviewer_user_ids.is_empty() {
            anyhow::bail!("moderation.enabled=true requires reviewer_user_ids");
        }
    }
    if community.moderation.cas_enabled && !(1..=30).contains(&community.moderation.cas_timeout_sec)
    {
        anyhow::bail!("moderation.cas_timeout_sec must be between 1 and 30");
    }
    if community.moderation.enforce_enabled {
        if !community.moderation.enabled {
            anyhow::bail!("moderation.enforce_enabled=true requires moderation.enabled=true");
        }
        if !(50..=100).contains(&community.moderation.enforce_ban_threshold) {
            anyhow::bail!("moderation.enforce_ban_threshold must be between 50 and 100");
        }
    }
    if community.moderation.captcha_enabled {
        if !(50..=100).contains(&community.moderation.captcha_threshold) {
            anyhow::bail!("moderation.captcha_threshold must be between 50 and 100");
        }
        if !(60..=86_400).contains(&community.moderation.captcha_ttl_sec) {
            anyhow::bail!("moderation.captcha_ttl_sec must be between 60 and 86400");
        }
        require_compiled_feature("moderation", cfg!(feature = "moderation"))?;
        if !community.moderation.enabled {
            anyhow::bail!("moderation.captcha_enabled=true requires moderation.enabled=true");
        }
        if !community.chats.values().any(|chat| chat.moderation) {
            anyhow::bail!(
                "moderation.captcha_enabled=true requires at least one chat with moderation=true"
            );
        }
    }
    if community.moderation.qr_evidence_enabled {
        require_compiled_feature("moderation", cfg!(feature = "moderation"))?;
        anyhow::ensure!(
            community
                .chats
                .values()
                .any(|chat| chat.ingest && chat.moderation),
            "moderation.qr_evidence_enabled requires an ingested moderation chat"
        );
    }
    if community.moderation.url_feed_enabled {
        require_compiled_feature("moderation", cfg!(feature = "moderation"))?;
        anyhow::ensure!(
            community.moderation.enabled
                && community
                    .chats
                    .values()
                    .any(|chat| chat.ingest && chat.moderation),
            "moderation.url_feed_enabled requires moderation and an ingested moderation chat"
        );
        anyhow::ensure!(
            (3_600..=86_400).contains(&community.moderation.url_feed_refresh_seconds),
            "moderation.url_feed_refresh_seconds must be between 3600 and 86400"
        );
        anyhow::ensure!(
            (3_600..=30 * 24 * 60 * 60).contains(&community.moderation.url_feed_max_age_seconds),
            "moderation.url_feed_max_age_seconds must be between 3600 and 2592000"
        );
    }
    community.moderation.decision.validate()?;
    for topic in &community.moderation.decision.post_topics {
        anyhow::ensure!(
            community
                .chats
                .values()
                .any(|c| c.id == topic.discussion_chat_id && c.ingest && c.moderation),
            "decision post topic must target a configured moderation chat"
        );
    }
    if community.moderation.decision.enabled {
        anyhow::ensure!(
            cfg!(feature = "moderation") && community.moderation.enabled,
            "decision requires moderation module and moderation.enabled=true"
        );
        anyhow::ensure!(
            community
                .chats
                .values()
                .any(|chat| chat.ingest && chat.moderation),
            "decision requires an ingested moderation chat"
        );
    }
    if community.moderation.decision.mode == crate::config_file::DecisionMode::ScoreCaptcha {
        anyhow::ensure!(
            community.moderation.decision.enabled && community.moderation.captcha_enabled,
            "decision score_captcha requires enabled Decision and risk captcha"
        );
    }
    community.moderation.local_cascade.validate()?;
    if community.moderation.local_cascade.mode != crate::config_file::LocalCascadeMode::Disabled {
        anyhow::ensure!(
            community.moderation.enabled,
            "local_cascade requires moderation"
        );
    }
    if community.moderation.linear_spam_enabled {
        let path = community
            .moderation
            .linear_spam_model_path
            .as_deref()
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "moderation.linear_spam_enabled=true requires linear_spam_model_path"
                )
            })?;
        if !std::path::Path::new(path).is_absolute() {
            anyhow::bail!("moderation.linear_spam_model_path must be an absolute path");
        }
    }
    if community.moderation.embedding_spam_enabled {
        let path = community
            .moderation
            .embedding_spam_model_path
            .as_deref()
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "moderation.embedding_spam_enabled=true requires embedding_spam_model_path"
                )
            })?;
        if !std::path::Path::new(path).is_absolute() {
            anyhow::bail!("moderation.embedding_spam_model_path must be an absolute path");
        }
    }
    if community.moderation.reputation_enabled {
        let path = community
            .moderation
            .reputation_model_path
            .as_deref()
            .ok_or_else(|| {
                anyhow::anyhow!("moderation.reputation_enabled=true requires reputation_model_path")
            })?;
        if !std::path::Path::new(path).is_absolute() {
            anyhow::bail!("moderation.reputation_model_path must be an absolute path");
        }
    }

    if community.spam_reputation.enabled
        && community
            .spam_reputation
            .sqlite_path
            .as_deref()
            .is_none_or(|path| path.trim().is_empty())
    {
        anyhow::bail!("spam_reputation.enabled=true requires sqlite_path");
    }
    if community.spam_reputation.enabled {
        let path = community
            .spam_reputation
            .sqlite_path
            .as_deref()
            .expect("enabled spam reputation config was checked above");
        if !std::path::Path::new(path).is_absolute() {
            anyhow::bail!("spam_reputation.sqlite_path must be an absolute path");
        }
        require_compiled_feature("spam-sync", cfg!(feature = "spam-sync"))?;
    }

    if community.first_comment.enabled {
        require_compiled_feature("auto-comment", cfg!(feature = "auto-comment"))?;
        if community.first_comment.routes.is_empty() {
            anyhow::bail!("first_comment.enabled=true requires at least one route");
        }
        let mut source_channels = std::collections::BTreeSet::new();
        for route in &community.first_comment.routes {
            if !source_channels.insert(route.source_channel_id) {
                anyhow::bail!("first_comment routes must use unique source_channel_id values");
            }
            let chat = registry
                .chat_by_key(community, &route.discussion_chat)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "first_comment route references unknown discussion chat {:?}",
                        route.discussion_chat
                    )
                })?;
            if !chat.config.ingest {
                anyhow::bail!("first_comment discussion chat must have ingest=true");
            }
        }
    }

    if community.voice.enabled
        && !community.chats.values().any(|chat| chat.voice)
        && !community.voice.private_enabled
    {
        anyhow::bail!(
            "voice.enabled=true requires a voice-enabled managed chat or private_enabled"
        );
    }
    if community.voice.enabled {
        require_compiled_feature("voice", cfg!(feature = "voice"))?;
    }
    if community.ask.enabled && !community.chats.values().any(|chat| chat.ask) {
        anyhow::bail!("ask.enabled=true requires at least one ask-enabled managed chat");
    }
    if community.ask.enabled {
        require_compiled_feature("ask", cfg!(feature = "ask"))?;
    }
    if community.public_mcp.enabled {
        require_compiled_feature("public-mcp", cfg!(feature = "public-mcp"))?;
    }
    Ok(())
}

fn require_compiled_feature(name: &str, enabled: bool) -> anyhow::Result<()> {
    if !enabled {
        anyhow::bail!(
            "community feature {name:?} is enabled in config but missing from this binary"
        );
    }
    Ok(())
}

fn validate_risk_profile(name: &str, profile: &RiskProfile) -> anyhow::Result<()> {
    if profile.old_user_message_threshold < 0 {
        anyhow::bail!("risk profile {name:?} has a negative old_user_message_threshold");
    }
    if !(0..=100).contains(&profile.review_threshold) {
        anyhow::bail!("risk profile {name:?} review_threshold must be between 0 and 100");
    }
    if let Some(model) = &profile.telegram_id {
        validate_telegram_id_model(name, model)?;
    }
    if let Some(time) = &profile.telegram_id_time {
        anyhow::ensure!(
            profile.telegram_id.is_some(),
            "risk profile {name:?} time adjustment requires telegram_id"
        );
        anyhow::ensure!(
            time.midpoint_billion_per_day.is_finite()
                && (0.0..=0.01).contains(&time.midpoint_billion_per_day)
                && !time.version.trim().is_empty(),
            "risk profile {name:?} has invalid telegram_id_time"
        );
    }
    Ok(())
}

fn validate_telegram_id_model(name: &str, model: &TelegramIdRiskModel) -> anyhow::Result<()> {
    if !model.floor.is_finite()
        || !model.ceil.is_finite()
        || !model.k.is_finite()
        || !model.midpoint_billion.is_finite()
        || model.floor < 0.0
        || model.ceil > 1.0
        || model.floor >= model.ceil
        || model.k <= 0.0
        || model.midpoint_billion <= 0.0
        || model.version.trim().is_empty()
    {
        anyhow::bail!("risk profile {name:?} has an invalid telegram_id model");
    }
    Ok(())
}

pub(crate) fn primary_chat_id(
    community: &CommunityConfig,
    registry: &ChatRegistry,
) -> anyhow::Result<i64> {
    if let Some(route) = primary_first_comment_route(community, registry) {
        return registry
            .chat_by_key(community, &route.discussion_chat)
            .map(|chat| chat.config.id)
            .ok_or_else(|| anyhow::anyhow!("first_comment route references an unknown chat"));
    }
    community
        .chats
        .values()
        .find(|chat| chat.ingest)
        .or_else(|| community.chats.values().next())
        .map(|chat| chat.id)
        .ok_or_else(|| anyhow::anyhow!("community must define a managed chat"))
}

pub(crate) fn primary_first_comment_route<'a>(
    community: &'a CommunityConfig,
    registry: &'a ChatRegistry,
) -> Option<&'a crate::config_file::FirstCommentRoute> {
    community.first_comment.routes.iter().find(|route| {
        registry
            .chat_by_key(community, &route.discussion_chat)
            .is_some()
    })
}

fn env_optional(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn env_bool(key: &str, default: bool) -> anyhow::Result<bool> {
    match env_optional(key) {
        None => Ok(default),
        Some(value) => parse_bool(key, &value),
    }
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

#[cfg(test)]
pub(crate) fn test_community_config() -> (CommunityConfig, ChatRegistry) {
    use std::collections::BTreeMap;

    use crate::config_file::{
        AskConfig, ChatConfig, FirstCommentConfig, InstanceConfig, ManualModerationConfig,
        ModerationConfig, PublicMcpConfig, SpamReputationConfig, TelegramConfig, UnknownChatPolicy,
        VoiceConfig,
    };

    let community = CommunityConfig {
        instance: InstanceConfig {
            id: "test".to_string(),
            display_name: "Test community".to_string(),
            timezone: "Europe/Moscow".to_string(),
        },
        telegram: TelegramConfig {
            unknown_chat_policy: UnknownChatPolicy::Ignore,
            owners: vec![],
        },
        chats: BTreeMap::from([(
            "main".to_string(),
            ChatConfig {
                id: -1002,
                ingest: true,
                delete_join_leave_messages: false,
                ephemeral_command_replies: false,
                welcome_message: None,
                farewell_message: None,
                moderation: true,
                manual_moderation: false,
                moderation_delete_target_message: false,
                moderation_delete_command_message: false,
                stats: true,
                voice: cfg!(feature = "voice"),
                ask: cfg!(feature = "ask"),
                reports: false,
                review_destination: true,
                invite_url_env: Some("CHAT_INVITE_URL".to_string()),
                invite_label: Some("чате".to_string()),
            },
        )]),
        moderation: ModerationConfig::default(),
        manual_moderation: ManualModerationConfig::default(),
        spam_reputation: SpamReputationConfig::default(),
        voice: VoiceConfig {
            enabled: false,
            private_enabled: false,
        },
        ask: AskConfig::default(),
        first_comment: FirstCommentConfig::default(),
        public_mcp: PublicMcpConfig::default(),
        risk_profiles: BTreeMap::new(),
    };
    let registry = ChatRegistry::new(&community).expect("test community must be valid");
    (community, registry)
}

#[cfg(test)]
pub(crate) fn test_config() -> Config {
    tests::config()
}

#[cfg(test)]
mod tests {
    use std::{
        ffi::OsString,
        sync::{LazyLock, Mutex},
    };

    use super::*;

    static ENV_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

    #[test]
    #[cfg(feature = "moderation")]
    fn risk_captcha_is_disabled_by_default_and_validates_its_threshold() {
        let moderation = toml::from_str::<crate::config_file::ModerationConfig>("")
            .expect("omitted captcha settings must deserialize to safe defaults");
        assert!(!moderation.captcha_enabled);
        assert!(!moderation.qr_evidence_enabled);
        assert!(moderation.captcha_dry_run);
        assert_eq!(moderation.captcha_threshold, 70);
        assert_eq!(moderation.captcha_ttl_sec, 600);

        let (mut community, registry) = test_community_config();
        community.moderation.captcha_enabled = true;
        community.moderation.captcha_threshold = 101;
        let error = validate_community_config(&community, &registry)
            .unwrap_err()
            .to_string();
        assert!(error.contains("captcha_threshold must be between 50 and 100"));

        community.moderation.captcha_threshold = 70;
        community.moderation.captcha_ttl_sec = 30;
        community.moderation.enabled = true;
        community.moderation.risk_profile = "test".to_string();
        community.moderation.review_chat = Some("main".to_string());
        community.moderation.reviewer_user_ids = vec![1];
        community.risk_profiles.insert(
            "test".to_string(),
            crate::config_file::RiskProfile {
                version: "test".to_string(),
                old_user_message_threshold: 5,
                review_threshold: 70,
                telegram_id: None,
                telegram_id_time: None,
            },
        );
        let error = validate_community_config(&community, &registry)
            .unwrap_err()
            .to_string();
        assert!(error.contains("captcha_ttl_sec must be between 60 and 86400"));
    }

    #[test]
    fn ingress_scope_accepts_only_registered_chats_and_respects_the_ingest_gate() {
        let mut config = config();
        let chat_id = -1002;
        let unknown_chat_id = -1003;

        assert!(crate::features::ingest::is_managed_chat(&config, chat_id));
        assert!(crate::features::ingest::managed_chat_allows(
            &config,
            chat_id,
            |chat| chat.ingest
        ));
        assert!(!crate::features::ingest::is_managed_chat(
            &config,
            unknown_chat_id
        ));
        assert!(!crate::features::ingest::managed_chat_allows(
            &config,
            unknown_chat_id,
            |chat| chat.ingest
        ));

        config
            .community
            .chats
            .get_mut("main")
            .expect("fixture registers its primary chat")
            .ingest = false;

        assert!(crate::features::ingest::is_managed_chat(&config, chat_id));
        assert!(!crate::features::ingest::managed_chat_allows(
            &config,
            chat_id,
            |chat| chat.ingest
        ));
    }

    #[test]
    #[cfg(all(
        feature = "moderation",
        feature = "voice",
        feature = "ask",
        feature = "auto-comment",
        feature = "spam-sync",
        feature = "public-mcp"
    ))]
    fn committed_production_profile_has_valid_community_config() {
        let profiles = LlmProfiles::from_toml(include_str!(
            "../config/llm_profiles.toml.production.example"
        ))
        .unwrap();

        let community = community_config_from_profiles(&profiles).unwrap();
        assert!(
            community.chats.get("main").unwrap().reports,
            "the primary profile explicitly enables /report"
        );
    }

    #[test]
    #[cfg(all(
        feature = "auto-comment",
        feature = "ask",
        feature = "voice",
        feature = "moderation",
        feature = "public-mcp"
    ))]
    fn mcp_scope_and_public_gate_come_from_selected_community_profile() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/config/llm_profiles.toml.example"
        );
        let settings = load_mcp_instance_settings(path).unwrap();
        assert_eq!(settings.scope.instance_id, "nedonews");
        assert_eq!(settings.scope.discussion_chat_id, -1001932061163);
        assert_eq!(settings.scope.source_channel_id, Some(-1001575496091));
        assert!(!settings.public_enabled);

        let production_path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/config/llm_profiles.toml.production.example"
        );
        assert!(
            load_mcp_instance_settings(production_path)
                .unwrap()
                .public_enabled
        );
    }

    #[test]
    fn mcp_ask_scope_accepts_primary_and_rejects_secondary_managed_chat() {
        let mut config = config();
        let mut community = config.community.clone();
        let mut secondary = community.chats["main"].clone();
        secondary.id = -1003;
        community.chats.insert("secondary".into(), secondary);
        config.chat_registry = ChatRegistry::new(&community).unwrap();
        config.community = community;

        assert_eq!(
            config
                .mcp_read_scope_for_chat(config.discussion_chat_id)
                .unwrap()
                .discussion_chat_id(),
            config.discussion_chat_id
        );
        let error = config
            .mcp_read_scope_for_chat(-1003)
            .unwrap_err()
            .to_string();
        assert!(error.contains("secondary chat"));
    }

    #[test]
    fn manual_moderation_requires_global_and_chat_gates_and_compiled_feature() {
        let (mut community, registry) = test_community_config();
        community.chats.get_mut("main").unwrap().manual_moderation = true;
        let error = validate_community_config(&community, &registry)
            .unwrap_err()
            .to_string();
        assert!(error.contains("manual_moderation.enabled=true"));

        community.manual_moderation.enabled = true;
        let result = validate_community_config(&community, &registry);
        if cfg!(feature = "manual-moderation") {
            assert!(result.is_ok());
        } else {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("missing from this binary")
            );
        }
    }

    #[test]
    fn moderation_message_deletion_requires_manual_moderation_for_the_chat() {
        let (mut community, registry) = test_community_config();
        community
            .chats
            .get_mut("main")
            .unwrap()
            .moderation_delete_command_message = true;

        let error = validate_community_config(&community, &registry)
            .unwrap_err()
            .to_string();

        assert!(error.contains("moderation message deletion requires manual_moderation=true"));
    }

    #[test]
    fn committed_production_profile_routes_multimodal_audits_to_ollama_prompt_only() {
        let profiles = LlmProfiles::from_toml(include_str!(
            "../config/llm_profiles.toml.production.example"
        ))
        .unwrap();

        assert_eq!(profiles.routes["new_user_audit"].models, ["ollama_audit"]);
        assert!(profiles.models["ollama_audit"].capabilities.supports_images);
        assert_eq!(
            profiles.models["ollama_audit"]
                .capabilities
                .structured_output,
            crate::llm::profiles::StructuredOutputMode::PromptOnly
        );
    }

    #[test]
    fn reports_are_opt_in_for_other_community_profiles() {
        let chat: crate::config_file::ChatConfig = toml::from_str("id = -1001748745317").unwrap();
        assert!(!chat.reports);
    }

    struct EnvVarGuard {
        key: &'static str,
        original_value: Option<OsString>,
    }

    impl EnvVarGuard {
        fn unset(key: &'static str) -> Self {
            let original_value = std::env::var_os(key);
            unsafe { std::env::remove_var(key) };
            Self {
                key,
                original_value,
            }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.original_value {
                    Some(value) => std::env::set_var(self.key, value),
                    None => std::env::remove_var(self.key),
                }
            }
        }
    }

    pub(super) fn config() -> Config {
        Config {
            community: test_community_config().0,
            chat_registry: test_community_config().1,
            flood_shadow_enabled: false,
            source_channel_id: -1001,
            discussion_chat_id: -1002,
            render_timezone: "Europe/Moscow".to_string(),
            stats_locale: "ru".to_string(),
            chat_invite_url: "https://t.me/example".to_string(),
            chat_invite_label: "чат".to_string(),
            post_signature_marker: "marker".to_string(),
            post_signature_aliases: Vec::new(),
            llm_profiles_path: None,
            llm_profiles: None,
            #[cfg(feature = "ask")]
            agent_profile: None,
            llm_temperature: 0.35,
            llm_max_tokens: 90,
            llm_proxy_url: None,
            memory_llm_temperature: 0.2,
            memory_llm_max_tokens: 220,
            rag_enabled: false,
            rag_embedding_url: "http://127.0.0.1:8788".to_string(),
            rag_embedding_model:
                "onnx-community/embeddinggemma-2-ONNX@daa72c51243991dfcaf9f9137d2c573d8f7790c0:q4"
                    .to_string(),
            rag_embedding_timeout_sec: 10,
            embedding_spam_similarity_supporting_threshold: None,
            embedding_spam_similarity_strong_threshold: None,
            rag_top_k: 6,
            rag_min_similarity: 0.55,
            rag_temporal_half_life_days: 180.0,
            chat_retrieval_embeddings_enabled: false,
            chat_retrieval_embedding_url: "http://127.0.0.1:8788".to_string(),
            chat_retrieval_embedding_model:
                "onnx-community/embeddinggemma-2-ONNX@daa72c51243991dfcaf9f9137d2c573d8f7790c0:q4"
                    .to_string(),
            chat_retrieval_embedding_timeout_sec: 30,
            chat_retrieval_embedding_query_prefix: "task: search result | query: ".to_string(),
            chat_retrieval_embedding_document_prefix: "title: none | text: ".to_string(),
            chat_retrieval_embedding_batch_size: 16,
            chat_retrieval_embedding_poll_sec: 5,
            chat_retrieval_shadow_enabled: false,
            chat_retrieval_evidence_enabled: false,
            chat_retrieval_evidence_min_score: 2.0,
            chat_retrieval_window_days: 30,
            chat_retrieval_half_life_days: 7.0,
            search_enabled: false,
            search_extract_temperature: 0.1,
            search_extract_max_tokens: 700,
            search_mcp_command: None,
            search_mcp_args: Vec::new(),
            search_mcp_env: Vec::new(),
            search_mcp_timeout_sec: 8,
            search_query_timeout_sec: 8,
            search_mcp_tools: SearchMcpTools {
                web: "web_search".to_string(),
                github: "github_search".to_string(),
                reddit: "reddit_search".to_string(),
            },
            search_mcp_fetch_tool: Some("web_fetch_exa".to_string()),
            search_fetch_top_n: 2,
            search_fetch_max_chars: 6000,
            youtube_subtitles_enabled: false,
            youtube_subtitles_command: Some("yt-dlp".to_string()),
            youtube_subtitles_languages: vec![
                "ru".to_string(),
                "ru.*".to_string(),
                "en".to_string(),
                "en.*".to_string(),
            ],
            youtube_subtitles_timeout_sec: 15,
            youtube_subtitles_max_chars: 12_000,
            youtube_subtitles_max_videos: 2,
            comment_blocked_source_domains: vec![
                "meduza.io".to_string(),
                "theins.ru".to_string(),
                "currenttime.tv".to_string(),
            ],
            comment_blocked_terms: Vec::new(),
            search_github_mcp_command: None,
            search_github_mcp_args: Vec::new(),
            search_github_mcp_env: vec![
                "PATH".to_string(),
                "HOME".to_string(),
                "GITHUB_PERSONAL_ACCESS_TOKEN".to_string(),
            ],
            search_github_mcp_tools: vec!["search_issues".to_string(), "search_code".to_string()],
            groq_api_key: String::new(),
            new_user_audit_enabled: false,
            avatar_embeddings_enabled: false,
            new_user_audit_max_tokens: 900,
            linear_spam_model: None,
            embedding_spam_model: None,
            reputation_model: None,
            gemini_thinking_budget: 1024,
            owner_telegram_id: None,
            send_owner_preview: false,
            ask_enabled: false,
            ask_allow_chat_admins: true,
            ask_private_user_ids: Vec::new(),
            ask_llm_temperature: 0.2,
            ask_llm_max_tokens: 1800,
            ask_max_steps: 5,
            ask_action_timeout_sec: 45,
            ask_total_timeout_sec: 180,
            ask_max_concurrency: 1,
            ask_db_mcp_command: None,
            ask_db_mcp_args: Vec::new(),
            ask_db_mcp_env: vec!["ASK_DATABASE_URL".to_string(), "MCP_MANIFEST".to_string()],
            ask_db_mcp_timeout_sec: 8,
            ask_python_sandbox_enabled: false,
            ask_python_sandbox_image: None,
            profile_refresh_concurrency: 4,
            comment_custom_emoji_id: None,
            first_comment_max_image_mb: 10,
            tech_custom_emoji_id: None,
            amd_custom_emoji_id: None,
            radeon_custom_emoji_id: None,
            ryzen_custom_emoji_id: None,
            voice: VoiceConfig {
                asr_shadow_enabled: true,
                ..VoiceConfig::default()
            },
            public_base_url: None,
            static_files_dir: "/tmp/tg-ai-bot-static".to_string(),
        }
    }

    #[tokio::test]
    async fn app_state_clones_share_the_same_runtime_config_allocation() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://test:test@127.0.0.1:5432/test")
            .expect("synthetic PostgreSQL URL must parse without connecting");
        let state = crate::state::AppState::new(pool, config());
        let cloned_state = state.clone();

        assert!(std::sync::Arc::ptr_eq(&state.config, &cloned_state.config));
        assert_eq!(
            state.config.community.instance.id,
            cloned_state.config.community.instance.id
        );
    }

    #[test]
    #[cfg(all(feature = "ask", feature = "auto-comment"))]
    fn from_env_defaults_ask_db_mcp_env_to_database_url_and_manifest() {
        let _env_lock = ENV_LOCK
            .lock()
            .expect("environment test lock must not be poisoned");
        let _ask_db_mcp_env = EnvVarGuard::unset("ASK_DB_MCP_ENV");

        let config =
            Config::from_env().expect("configuration must parse with default MCP environment");

        assert_eq!(config.ask_db_mcp_env, ["ASK_DATABASE_URL", "MCP_MANIFEST"]);
        assert_eq!(config.source_channel_id, -1001575496091);
        assert_eq!(config.discussion_chat_id, -1001932061163);
        assert_eq!(config.chat_invite_label, "чате");
        assert_eq!(config.llm_temperature, 0.35);
        assert_eq!(config.llm_max_tokens, 140);
        assert_eq!(config.owner_telegram_id, Some(5939287960));
    }

    #[test]
    #[cfg(feature = "auto-comment")]
    fn runtime_settings_defaults_to_disabled_audit_and_reject_invalid_values() {
        let config = Config::from_env().expect("configuration must parse without audit flag");
        assert!(!config.new_user_audit_enabled);
        assert_eq!(config.new_user_audit_max_tokens, 900);

        let error = toml::from_str::<crate::config_file::RuntimeSettings>(
            "new_user_audit_enabled = 'enabled'",
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("invalid type"));

        let error = toml::from_str::<crate::config_file::RuntimeSettings>(
            "new_user_audit_max_tokens = 'many'",
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("invalid type"));
    }

    #[test]
    fn community_scope_is_required_for_a_runnable_profile() {
        let content = include_str!("../config/llm_profiles.toml.example");
        let legacy_only = content
            .split("[instance]")
            .next()
            .expect("example must contain instance section");
        let profiles = LlmProfiles::from_toml(legacy_only).expect("LLM profile should parse");
        let error = community_config_from_profiles(&profiles)
            .unwrap_err()
            .to_string();
        assert!(error.contains("missing required [instance]"));
    }

    #[test]
    fn invalid_render_timezone_is_rejected_at_startup_validation() {
        let mut config = config();
        config.render_timezone = "Not/A_TimeZone".to_string();

        let error = config.validate_runtime_secrets().unwrap_err().to_string();
        assert!(error.contains("invalid RENDER_TIMEZONE"));
    }

    #[test]
    fn unknown_stats_locale_is_rejected_at_startup_validation() {
        let mut config = config();
        config.stats_locale = "de".to_string();

        let error = config.validate_runtime_secrets().unwrap_err().to_string();
        assert!(error.contains("stats_locale"));
    }

    #[test]
    fn reputation_enabled_without_model_path_is_rejected() {
        let (mut community, registry) = test_community_config();
        community.moderation.reputation_enabled = true;
        community.moderation.reputation_model_path = None;

        let error = validate_community_config(&community, &registry)
            .unwrap_err()
            .to_string();
        assert!(error.contains("reputation_model_path"));
    }

    #[test]
    fn enabled_new_user_audit_rejects_zero_output_budget() {
        let mut config = config();
        config.new_user_audit_enabled = true;
        config.new_user_audit_max_tokens = 0;

        let error = config.validate_runtime_secrets().unwrap_err().to_string();
        assert!(error.contains("NEW_USER_AUDIT_MAX_TOKENS must be greater than 0"));
    }

    #[test]
    fn strict_bool_parser_accepts_documented_values_and_rejects_invalid_input() {
        assert!(parse_bool("VOICE_AUTO_TRANSCRIBE", "true").unwrap());
        assert!(parse_bool("VOICE_AUTO_TRANSCRIBE", "1").unwrap());
        assert!(!parse_bool("VOICE_AUTO_TRANSCRIBE", "false").unwrap());
        assert!(!parse_bool("VOICE_AUTO_TRANSCRIBE", "0").unwrap());

        let error = parse_bool("VOICE_AUTO_TRANSCRIBE", "TRUE")
            .unwrap_err()
            .to_string();
        assert!(error.contains("VOICE_AUTO_TRANSCRIBE"));
    }

    #[test]
    fn flood_shadow_runtime_flag_requires_the_opt_in_cargo_feature() {
        let mut config = config();
        config.flood_shadow_enabled = true;
        let error = config.validate_runtime_secrets().unwrap_err().to_string();

        if cfg!(feature = "flood") {
            assert!(!error.contains("FLOOD_SHADOW_ENABLED=true"));
        } else {
            assert!(error.contains("FLOOD_SHADOW_ENABLED=true"));
        }
    }

    #[test]
    fn scalar_env_parser_uses_default_only_when_variable_is_absent() {
        const TEST_KEY: &str = "UNSET_CONFIG_TEST_VALUE";
        assert!(std::env::var_os(TEST_KEY).is_none());
        assert_eq!(env_parse(TEST_KEY, 42_u64, "a test number").unwrap(), 42);

        let error = parse_env_value::<u64>(
            "RAG_EMBEDDING_TIMEOUT_SEC",
            "ten",
            "a non-negative 64-bit integer",
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("RAG_EMBEDDING_TIMEOUT_SEC"));
    }

    #[test]
    fn profile_mode_validates_route_fallback_secret_environment_names() {
        let _lock = ENV_LOCK.lock().unwrap();
        let primary = EnvVarGuard::unset("PROFILE_PRIMARY_TEST_KEY");
        let fallback = EnvVarGuard::unset("PROFILE_FALLBACK_TEST_KEY");
        let mut config = config();
        config.community.first_comment.enabled = true;
        config
            .community
            .first_comment
            .routes
            .push(crate::config_file::FirstCommentRoute {
                source_channel_id: -1001,
                discussion_chat: "main".to_string(),
                post_signature_marker: "marker".to_string(),
                post_signature_aliases: Vec::new(),
                blocked_post_terms: Vec::new(),
                invite_label: "чате".to_string(),
                invite_url_env: None,
                prompt_profile: None,
            });
        config.llm_profiles = Some(
            LlmProfiles::from_toml(
                r#"
[providers.primary]
driver = "openai_compatible"
base_url = "https://primary.example/v1"
api_key_env = "PROFILE_PRIMARY_TEST_KEY"
[providers.fallback]
driver = "openai_compatible"
base_url = "https://fallback.example/v1"
api_key_env = "PROFILE_FALLBACK_TEST_KEY"

[models.primary]
provider = "primary"
model = "primary-model"
[models.primary.capabilities]
supports_images = true
supports_tools = false
supports_system_prompt = true
structured_output = "json_schema"
context_window_tokens = 4096
max_output_tokens = 256
request_timeout_sec = 5
thinking = "none"

[models.fallback]
provider = "fallback"
model = "fallback-model"
[models.fallback.capabilities]
supports_images = false
supports_tools = false
supports_system_prompt = true
structured_output = "prompt_only"
context_window_tokens = 4096
max_output_tokens = 256
request_timeout_sec = 5
thinking = "none"

[routes.first_comment]
models = ["primary", "fallback"]

[runtime]
"#,
            )
            .unwrap(),
        );

        let error = config.validate_runtime_secrets().unwrap_err().to_string();

        assert!(error.contains("PROFILE_PRIMARY_TEST_KEY"));
        assert!(error.contains("PROFILE_FALLBACK_TEST_KEY"));
        drop(primary);
        drop(fallback);
    }

    #[test]
    fn profile_mode_keeps_voice_asr_secret_validation() {
        let _lock = ENV_LOCK.lock().unwrap();
        let gemini = EnvVarGuard::unset("GEMINI_API_KEY");
        let ollama = EnvVarGuard::unset("OLLAMA_API_KEY");
        let groq = EnvVarGuard::unset("GROQ_API_KEY");
        let cerebras = EnvVarGuard::unset("CEREBRAS_API_KEY");
        unsafe {
            std::env::set_var("OLLAMA_API_KEY", "test-key");
            std::env::set_var("CEREBRAS_API_KEY", "test-key");
        }
        let mut config = config();
        config.llm_profiles = Some(
            LlmProfiles::from_toml(include_str!("../config/llm_profiles.toml.example")).unwrap(),
        );
        config.voice.enabled = true;
        config.voice.auto_transcribe = true;

        let error = config.validate_runtime_secrets().unwrap_err().to_string();

        assert!(error.contains("VOICE_ASR_PROVIDER=gemini requires non-empty GEMINI_API_KEY"));
        drop(gemini);
        drop(ollama);
        drop(groq);
        drop(cerebras);
    }

    #[test]
    fn profile_mode_uses_route_profiles_for_memory() {
        let _lock = ENV_LOCK.lock().unwrap();
        let gemini = EnvVarGuard::unset("GEMINI_API_KEY");
        let ollama = EnvVarGuard::unset("OLLAMA_API_KEY");
        unsafe {
            std::env::set_var("GEMINI_API_KEY", "test-key");
            std::env::set_var("OLLAMA_API_KEY", "test-key");
        }
        let mut config = config();
        config.llm_profiles = Some(
            LlmProfiles::from_toml(include_str!("../config/llm_profiles.toml.example")).unwrap(),
        );
        config.rag_enabled = true;

        config.validate_runtime_secrets().unwrap();

        drop(gemini);
        drop(ollama);
    }

    #[test]
    fn enabled_voice_pipeline_requires_asr_key() {
        let _lock = ENV_LOCK.lock().unwrap();
        let gemini = EnvVarGuard::unset("GEMINI_API_KEY");
        let mut config = config();
        config.voice.enabled = true;
        config.voice.auto_transcribe = true;

        let err = config.validate_runtime_secrets().unwrap_err().to_string();

        assert!(err.contains("VOICE_ASR_PROVIDER=gemini requires non-empty GEMINI_API_KEY"));
        drop(gemini);
    }

    #[test]
    fn enabled_gemini_voice_shadow_requires_groq_key() {
        let _lock = ENV_LOCK.lock().unwrap();
        let gemini = EnvVarGuard::unset("GEMINI_API_KEY");
        let groq = EnvVarGuard::unset("GROQ_API_KEY");
        unsafe { std::env::set_var("GEMINI_API_KEY", "test-key") };
        let mut config = config();
        config.voice.enabled = true;
        config.voice.asr_shadow_enabled = true;

        let err = config.validate_runtime_secrets().unwrap_err().to_string();

        assert!(err.contains("VOICE_ASR_SHADOW_PROVIDER=groq requires non-empty GROQ_API_KEY"));
        drop(gemini);
        drop(groq);
    }

    #[test]
    fn enabled_groq_voice_shadow_requires_gemini_key() {
        let _lock = ENV_LOCK.lock().unwrap();
        let gemini = EnvVarGuard::unset("GEMINI_API_KEY");
        let groq = EnvVarGuard::unset("GROQ_API_KEY");
        unsafe {
            std::env::set_var("GROQ_API_KEY", "test-key");
        }
        let mut config = config();
        config.voice.enabled = true;
        config.voice.asr_provider = "groq".to_string();
        config.voice.asr_model = "whisper-large-v3-turbo".to_string();
        config.voice.asr_shadow_model = "gemini-3.5-transcribe".to_string();

        let err = config.validate_runtime_secrets().unwrap_err().to_string();

        assert!(err.contains("VOICE_ASR_SHADOW_PROVIDER=gemini requires non-empty GEMINI_API_KEY"));
        drop(gemini);
        drop(groq);
    }

    #[test]
    fn missing_profiles_are_rejected_before_runtime() {
        let config = config();

        let error = config.validate_runtime_secrets().unwrap_err().to_string();

        assert!(error.contains("LLM_PROFILES_PATH must configure authoritative LLM routes"));
    }

    #[test]
    fn enabled_rag_validates_retrieval_limits() {
        let mut config = config();
        config.rag_enabled = true;
        config.rag_top_k = 0;
        config.rag_min_similarity = 1.5;
        config.rag_temporal_half_life_days = 0.0;

        let error = config.validate_runtime_secrets().unwrap_err().to_string();

        assert!(error.contains("RAG_TOP_K"));
        assert!(error.contains("RAG_MIN_SIMILARITY"));
        assert!(error.contains("RAG_TEMPORAL_HALF_LIFE_DAYS"));
    }

    #[test]
    fn enabled_new_user_audit_requires_its_embedding_config() {
        let mut config = config();
        config.new_user_audit_enabled = true;
        config.rag_embedding_url.clear();

        let error = config.validate_runtime_secrets().unwrap_err().to_string();

        assert!(error.contains("RAG_EMBEDDING_URL must not be empty"));
    }

    #[test]
    fn enabled_new_user_audit_requires_image_capable_json_schema_profile_route() {
        let _lock = ENV_LOCK.lock().unwrap();
        let gemini = EnvVarGuard::unset("GEMINI_API_KEY");
        unsafe { std::env::set_var("GEMINI_API_KEY", "test-key") };

        let mut config = config();
        config.llm_profiles = Some(
            LlmProfiles::from_toml(
                r#"
[providers.test]
driver = "openai_compatible"
base_url = "https://test.example/v1"
api_key_env = "GEMINI_API_KEY"

[models.text_only]
provider = "test"
model = "test-model"
[models.text_only.capabilities]
supports_images = false
supports_tools = false
supports_system_prompt = true
structured_output = "json_schema"
context_window_tokens = 4096
max_output_tokens = 256
request_timeout_sec = 5
thinking = "none"

[routes.first_comment]
models = ["text_only"]
[routes.new_user_audit]
models = ["text_only"]

[runtime]
"#,
            )
            .unwrap(),
        );
        config.new_user_audit_enabled = true;

        let error = config.validate_runtime_secrets().unwrap_err().to_string();

        assert!(error.contains("LLM profile route \"new_user_audit\" is invalid"));
        assert!(error.contains("requires images"));
        drop(gemini);
    }

    #[test]
    fn new_user_audit_profile_validation_requires_prompt_only_fallback_secret() {
        let _lock = ENV_LOCK.lock().unwrap();
        let primary = EnvVarGuard::unset("TEST_AUDIT_PRIMARY_KEY");
        let fallback = EnvVarGuard::unset("TEST_AUDIT_FALLBACK_KEY");
        unsafe { std::env::set_var("TEST_AUDIT_PRIMARY_KEY", "test-key") };

        let mut config = config();
        config.llm_profiles = Some(
            LlmProfiles::from_toml(
                r#"
[providers.primary]
driver = "openai_compatible"
base_url = "https://primary.example/v1"
api_key_env = "TEST_AUDIT_PRIMARY_KEY"
[providers.fallback]
driver = "openai_compatible"
base_url = "https://fallback.example/v1"
api_key_env = "TEST_AUDIT_FALLBACK_KEY"

[models.primary]
provider = "primary"
model = "primary-model"
[models.primary.capabilities]
supports_images = true
supports_tools = false
supports_system_prompt = true
structured_output = "json_schema"
context_window_tokens = 4096
max_output_tokens = 1024
request_timeout_sec = 5
thinking = "none"

[models.fallback]
provider = "fallback"
model = "fallback-model"
[models.fallback.capabilities]
supports_images = true
supports_tools = false
supports_system_prompt = true
structured_output = "prompt_only"
context_window_tokens = 4096
max_output_tokens = 1024
request_timeout_sec = 5
thinking = "none"

[routes.first_comment]
models = ["primary"]
[routes.new_user_audit]
models = ["primary", "fallback"]

[runtime]
"#,
            )
            .unwrap(),
        );
        config.new_user_audit_enabled = true;

        let error = config.validate_runtime_secrets().unwrap_err().to_string();
        assert!(error.contains("TEST_AUDIT_FALLBACK_KEY"));
        drop(primary);
        drop(fallback);
    }

    #[test]
    fn shadow_retrieval_requires_embedding_ingestion_and_chat_embedding_config() {
        let mut config = config();
        config.chat_retrieval_shadow_enabled = true;

        let error = config.validate_runtime_secrets().unwrap_err().to_string();

        assert!(error.contains(
            "CHAT_RETRIEVAL_SHADOW_ENABLED=true requires CHAT_RETRIEVAL_EMBEDDINGS_ENABLED=true"
        ));
        assert!(!error.contains("RAG_EMBEDDING_URL must not be empty"));

        config.chat_retrieval_embeddings_enabled = true;
        config.chat_retrieval_embedding_url.clear();
        let error = config.validate_runtime_secrets().unwrap_err().to_string();
        assert!(error.contains("CHAT_RETRIEVAL_EMBEDDING_URL must not be empty"));
    }

    #[test]
    fn chat_retrieval_evidence_requires_shadow_retrieval() {
        let mut config = config();
        config.chat_retrieval_evidence_enabled = true;

        let error = config.validate_runtime_secrets().unwrap_err().to_string();

        assert!(error.contains(
            "CHAT_RETRIEVAL_EVIDENCE_ENABLED=true requires CHAT_RETRIEVAL_SHADOW_ENABLED=true"
        ));
    }

    #[test]
    fn embedding_ingestion_requires_an_absolute_http_endpoint() {
        let mut config = config();
        config.chat_retrieval_embeddings_enabled = true;
        config.chat_retrieval_embedding_url = "not a URL".to_string();

        let error = config.validate_runtime_secrets().unwrap_err().to_string();

        assert!(error.contains("CHAT_RETRIEVAL_EMBEDDING_URL must be an absolute HTTP(S) URL"));
    }

    #[test]
    fn disabled_search_does_not_validate_mcp_command() {
        let mut config = config();
        config.search_enabled = false;
        config.search_mcp_command = None;
        config.search_mcp_timeout_sec = 0;

        let error = config.validate_runtime_secrets().unwrap_err().to_string();

        assert!(error.contains("LLM_PROFILES_PATH"));
        assert!(!error.contains("SEARCH_ENABLED=true requires"));
    }

    #[test]
    fn enabled_search_requires_mcp_command_and_timeout() {
        let mut config = config();
        config.search_enabled = true;
        config.search_mcp_command = None;
        config.search_mcp_timeout_sec = 0;

        let err = config.validate_runtime_secrets().unwrap_err().to_string();

        assert!(err.contains("SEARCH_ENABLED=true requires non-empty SEARCH_MCP_COMMAND"));
        assert!(err.contains("SEARCH_MCP_TIMEOUT_SEC must be greater than 0"));
    }

    #[test]
    fn enabled_youtube_subtitles_requires_usable_runtime_settings() {
        let mut config = config();
        config.youtube_subtitles_enabled = true;
        config.youtube_subtitles_command = None;
        config.youtube_subtitles_languages.clear();
        config.youtube_subtitles_timeout_sec = 0;
        config.youtube_subtitles_max_chars = 0;
        config.youtube_subtitles_max_videos = 0;

        let err = config.validate_runtime_secrets().unwrap_err().to_string();

        assert!(err.contains("YOUTUBE_SUBTITLES_ENABLED=true requires"));
        assert!(err.contains("YOUTUBE_SUBTITLES_LANGUAGES"));
        assert!(err.contains("YOUTUBE_SUBTITLES_TIMEOUT_SEC must be in 1..=120"));
        assert!(err.contains("YOUTUBE_SUBTITLES_MAX_CHARS must be in 256..=50000"));
        assert!(err.contains("YOUTUBE_SUBTITLES_MAX_VIDEOS must be in 1..=5"));
    }

    #[test]
    #[cfg(feature = "ask")]
    fn enabled_ask_requires_owner_model_and_mcp_command() {
        // The in-process alternative reads these names from the process
        // environment; isolate the test from deployment-like envs.
        let _lock = ENV_LOCK.lock().unwrap();
        let _ask_db_url = EnvVarGuard::unset("ASK_DATABASE_URL");
        let _mcp_manifest = EnvVarGuard::unset("MCP_MANIFEST");
        let mut config = config();
        config.ask_enabled = true;
        config.ask_db_mcp_command = None;

        let err = config.validate_runtime_secrets().unwrap_err().to_string();

        assert!(err.contains("ASK_ENABLED=true requires OWNER_TELEGRAM_ID"));
        assert!(err.contains("LLM_PROFILES_PATH must configure authoritative LLM routes"));
        assert!(err.contains("ASK_ENABLED=true requires ASK_DB_MCP_COMMAND or in-process"));
    }

    #[test]
    fn python_sandbox_requires_ask_and_an_immutable_image_id() {
        let mut config = config();
        config.ask_python_sandbox_enabled = true;
        config.ask_python_sandbox_image = Some("python:3.13-slim".to_string());

        let error = config.validate_runtime_secrets().unwrap_err().to_string();

        assert!(error.contains("ask_python_sandbox_enabled=true requires ask_enabled=true"));
        assert!(error.contains("ask_python_sandbox_image=sha256:<64 hex digits>"));

        config.ask_enabled = true;
        config.ask_python_sandbox_image = Some(format!("sha256:{}", "a".repeat(64)));
        let error = config.validate_runtime_secrets().unwrap_err().to_string();
        assert!(!error.contains("ask_python_sandbox_enabled=true requires ask_enabled=true"));
        assert!(!error.contains("ask_python_sandbox_image=sha256:<64 hex digits>"));
    }

    #[test]
    fn group_only_ask_does_not_require_default_chat() {
        let mut config = config();
        config.ask_enabled = true;
        config.owner_telegram_id = Some(5939287960);
        config.ask_db_mcp_command = Some("ask-mcp".to_string());

        let error = config.validate_runtime_secrets().unwrap_err().to_string();

        assert!(!error.contains("ask.default_chat"));
    }

    #[test]
    #[cfg(feature = "ask")]
    fn ask_validates_invites_for_every_ask_chat() {
        let mut config = config();
        config.ask_enabled = true;
        config.owner_telegram_id = Some(5939287960);
        config.ask_db_mcp_command = Some("ask-mcp".to_string());
        config.community.chats.insert(
            "gravel".to_string(),
            crate::config_file::ChatConfig {
                id: -1003,
                ingest: true,
                delete_join_leave_messages: false,
                ephemeral_command_replies: false,
                welcome_message: None,
                farewell_message: None,
                moderation: false,
                manual_moderation: false,
                moderation_delete_target_message: false,
                moderation_delete_command_message: false,
                stats: false,
                voice: false,
                ask: true,
                reports: false,
                review_destination: false,
                invite_url_env: None,
                invite_label: None,
            },
        );
        config.chat_registry = ChatRegistry::new(&config.community).unwrap();

        let error = config.validate_runtime_secrets().unwrap_err().to_string();

        assert!(error.contains("every ask chat"));
        assert!(error.contains("gravel"));
    }

    #[cfg(feature = "spam-sync")]
    #[test]
    fn spam_reputation_requires_an_absolute_sqlite_path() {
        let mut config = config();
        config.community.spam_reputation.enabled = true;
        config.community.spam_reputation.sqlite_path = Some("var/spammers.sqlite".to_string());

        let error = config.validate_runtime_secrets().unwrap_err().to_string();

        assert!(error.contains("spam_reputation.sqlite_path must be an absolute path"));
    }
}

#[cfg(test)]
mod telegram_id_time_tests {
    use super::*;

    #[test]
    fn temporal_id_settings_require_a_model_and_valid_forward_drift() {
        let base = r#"version="synthetic"
[telegram_id]
floor=0.0
ceil=1.0
k=2.0
midpoint_billion=8.0
version="synthetic-id"
"#;
        for (drift, valid) in [
            ("0.001", true),
            ("0.0", true),
            ("-0.001", false),
            ("0.02", false),
            ("nan", false),
        ] {
            let source = format!(
                "{base}\n[telegram_id_time]\nreference_date=\"2026-01-01\"\nmidpoint_billion_per_day={drift}\nversion=\"synthetic-time\"\n"
            );
            let profile: RiskProfile = toml::from_str(&source).unwrap();
            assert_eq!(
                validate_risk_profile("synthetic", &profile).is_ok(),
                valid,
                "{drift}"
            );
        }
        let missing:RiskProfile=toml::from_str("[telegram_id_time]\nreference_date=\"2026-01-01\"\nmidpoint_billion_per_day=0.001\nversion=\"synthetic\"").unwrap();
        assert!(validate_risk_profile("synthetic", &missing).is_err());
        let fixed: RiskProfile = toml::from_str(base).unwrap();
        assert!(fixed.telegram_id_time.is_none());
        assert!(validate_risk_profile("synthetic", &fixed).is_ok());
    }
}
