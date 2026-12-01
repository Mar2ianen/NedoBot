//! Transport-neutral DTOs and the reviewed read-model scope.

use serde::{Deserialize, Serialize};
use sqlx::{
    FromRow,
    types::chrono::{DateTime, Utc},
};

pub const MAX_CHAT_MEDIA_PAGE_SIZE: usize = 4;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChatReadScope {
    pub(crate) instance_id: String,
    pub(crate) discussion_chat_id: i64,
    pub(crate) source_channel_id: Option<i64>,
}

impl ChatReadScope {
    pub fn new(
        instance_id: impl Into<String>,
        discussion_chat_id: i64,
        source_channel_id: Option<i64>,
    ) -> anyhow::Result<Self> {
        let instance_id = instance_id.into();
        anyhow::ensure!(
            !instance_id.trim().is_empty(),
            "MCP instance id must not be empty"
        );
        anyhow::ensure!(
            discussion_chat_id != 0,
            "MCP discussion chat id must not be zero"
        );
        anyhow::ensure!(
            source_channel_id.is_none_or(|chat_id| chat_id != 0 && chat_id != discussion_chat_id),
            "MCP source channel id must be non-zero and differ from the discussion chat id"
        );
        Ok(Self {
            instance_id,
            discussion_chat_id,
            source_channel_id,
        })
    }

    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    pub fn discussion_chat_id(&self) -> i64 {
        self.discussion_chat_id
    }

    pub fn source_channel_id(&self) -> Option<i64> {
        self.source_channel_id
    }
}

pub const CHAT_EMBEDDING_URL_ENV: &str = "ASK_CHAT_EMBEDDING_URL";
pub const CHAT_EMBEDDING_MODEL_ENV: &str = "ASK_CHAT_EMBEDDING_MODEL";
pub const CHAT_EMBEDDING_TIMEOUT_ENV: &str = "ASK_CHAT_EMBEDDING_TIMEOUT_SEC";
pub const CHAT_EMBEDDING_QUERY_PREFIX_ENV: &str = "ASK_CHAT_EMBEDDING_QUERY_PREFIX";

/// Session advisory lock shared by running MCP servers and taken exclusively
/// by scope provisioning. Its value is also used by the additive DB migration.
pub const MCP_INSTANCE_SCOPE_LOCK_KEY: i64 = 5_567_381_882_901_844_037;

#[derive(Clone, Debug)]
pub struct SemanticSearchConfig {
    pub embedding_url: String,
    pub embedding_model: String,
    pub timeout_sec: u64,
    pub query_prefix: String,
}

/// Telegram file metadata for a bounded public-chat media attachment.
/// This DTO stays inside the MCP server and is never serialized to public tools.
#[derive(Clone, Debug, Eq, PartialEq, FromRow)]
pub struct ChatMediaAttachment {
    pub message_id: i32,
    pub media_kind: String,
    pub file_id: String,
    pub file_size: Option<i64>,
    pub file_name: Option<String>,
    pub mime_type: Option<String>,
}

/// A bounded page of private attachment metadata for one public message/album.
#[derive(Clone, Debug)]
pub struct ChatMediaPage {
    pub attachments: Vec<ChatMediaAttachment>,
    pub total_count: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum MessageMatch {
    Hybrid,
    FullText,
    AnyTerms,
    Literal,
    WholeWord,
}

impl MessageMatch {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::Hybrid => "hybrid",
            Self::FullText => "full_text",
            Self::AnyTerms => "any_terms",
            Self::Literal => "literal",
            Self::WholeWord => "whole_word",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum MessageSort {
    Relevance,
    Newest,
    Oldest,
}

impl MessageSort {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::Relevance => "relevance",
            Self::Newest => "newest",
            Self::Oldest => "oldest",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct MessageSearchRequest {
    pub query: String,
    pub user_id: Option<i64>,
    pub date_from: Option<DateTime<Utc>>,
    pub date_to: Option<DateTime<Utc>>,
    pub reply_to_message_id: Option<i32>,
    pub is_automatic_forward: Option<bool>,
    pub is_forwarded: Option<bool>,
    pub has_reply: Option<bool>,
    pub has_links: Option<bool>,
    pub has_media: Option<bool>,
    pub has_photo: Option<bool>,
    pub has_video: Option<bool>,
    pub has_document: Option<bool>,
    pub has_audio: Option<bool>,
    pub has_voice: Option<bool>,
    pub has_sticker: Option<bool>,
    pub has_animation: Option<bool>,
    pub has_video_note: Option<bool>,
    pub has_live_photo: Option<bool>,
    pub match_mode: MessageMatch,
    pub sort: MessageSort,
    pub limit: i64,
    /// Zero-based page offset. The transport validates and bounds it before
    /// constructing this request.
    pub offset: i64,
    pub include_forwards: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct MessageSearchPage {
    pub messages: Vec<ChatMessage>,
    pub total_count: i64,
    pub has_more: bool,
    pub next_offset: Option<i64>,
    pub scan_limit_reached: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ChatMessage {
    pub message_id: i32,
    pub user_id: Option<i64>,
    /// Bot that sent this message on behalf of the author, if Telegram supplied one.
    pub via_bot_id: Option<i64>,
    /// Явное имя автора для модели; `user_id` остаётся стабильным ключом.
    pub author_name: String,
    /// Совместимый alias `author_name` для существующих потребителей.
    pub author: String,
    pub author_url: Option<String>,
    pub is_forwarded: bool,
    pub forwarded_from: Option<String>,
    pub text: String,
    /// Sanitized first page of typed Telegram RichMessage blocks, when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rich_message: Option<serde_json::Value>,
    /// Safe attachment-kind flags from the reviewed public message projection.
    pub media: ChatMediaFlags,
    /// Latest delivered voice transcription, kept separate from Telegram text.
    pub transcription: Option<String>,
    pub reply_to_message_id: Option<i32>,
    pub created_at: String,
    pub relevance: i32,
    pub source_id: String,
    pub message_url: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct ChatMediaFlags {
    pub photo: bool,
    pub video: bool,
    pub document: bool,
    pub audio: bool,
    pub voice: bool,
    pub sticker: bool,
    pub animation: bool,
    pub video_note: bool,
    pub live_photo: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ChatInteraction {
    pub message: ChatMessage,
    pub replied_to: Option<ChatMessage>,
}

#[derive(Clone, Debug)]
pub struct RecentMessagesRequest {
    pub user_id: Option<i64>,
    pub date_from: Option<DateTime<Utc>>,
    pub date_to: Option<DateTime<Utc>>,
    pub is_automatic_forward: Option<bool>,
    pub is_forwarded: Option<bool>,
    pub has_reply: Option<bool>,
    pub has_links: Option<bool>,
    pub has_media: Option<bool>,
    pub has_photo: Option<bool>,
    pub has_video: Option<bool>,
    pub has_document: Option<bool>,
    pub has_audio: Option<bool>,
    pub has_voice: Option<bool>,
    pub has_sticker: Option<bool>,
    pub has_animation: Option<bool>,
    pub has_video_note: Option<bool>,
    pub has_live_photo: Option<bool>,
    pub sort: MessageSort,
    pub limit: i64,
    pub include_forwards: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, sqlx::FromRow)]
pub struct ChatUserProfile {
    pub telegram_user_id: i64,
    pub username: Option<String>,
    pub display_name: String,
    pub author_url: Option<String>,
    pub bio: Option<String>,
    pub is_bot: bool,
    pub is_premium: Option<bool>,
    pub language_code: Option<String>,
    pub message_count: i64,
    pub message_rank: i64,
    pub reply_count: i64,
    pub link_count: i64,
    pub media_count: i64,
    pub first_seen_at: Option<String>,
    pub last_seen_at: Option<String>,
    pub member_status: Option<String>,
    pub is_admin: bool,
    pub admin_title: Option<String>,
    pub is_present: Option<bool>,
}

#[cfg(test)]
mod scope_tests {
    use super::ChatReadScope;

    #[test]
    fn scope_rejects_invalid_ids_and_blank_instance_names() {
        assert!(ChatReadScope::new("", -1001, None).is_err());
        assert!(ChatReadScope::new("test", 0, None).is_err());
        assert!(ChatReadScope::new("test", -1001, Some(0)).is_err());
        assert!(ChatReadScope::new("test", -1001, Some(-1001)).is_err());
    }

    #[test]
    fn scope_accepts_chat_without_source_channel() {
        let scope = ChatReadScope::new("community_a", -2001, None).unwrap();
        assert_eq!(scope.instance_id, "community_a");
        assert_eq!(scope.discussion_chat_id, -2001);
        assert_eq!(scope.source_channel_id, None);
    }
}

#[cfg(test)]
mod response_schema_tests {
    use std::collections::BTreeSet;

    use super::{ChatInteraction, ChatMediaFlags, ChatMessage, ChatUserProfile};
    use serde_json::{Value, json};

    fn keys(value: &Value) -> BTreeSet<&str> {
        value
            .as_object()
            .expect("serialized DTO must be an object")
            .keys()
            .map(String::as_str)
            .collect()
    }

    fn message(rich_message: Option<Value>) -> ChatMessage {
        ChatMessage {
            message_id: 7,
            user_id: Some(42),
            via_bot_id: Some(99),
            author_name: "Author".to_owned(),
            author: "Author".to_owned(),
            author_url: Some("https://t.me/author".to_owned()),
            is_forwarded: false,
            forwarded_from: None,
            text: "hello".to_owned(),
            rich_message,
            media: ChatMediaFlags {
                photo: true,
                video: false,
                document: false,
                audio: false,
                voice: false,
                sticker: false,
                animation: false,
                video_note: false,
                live_photo: false,
            },
            transcription: None,
            reply_to_message_id: Some(3),
            created_at: "2026-11-29T00:00:00Z".to_owned(),
            relevance: 1000,
            source_id: "nedonews:-1001932061163:7".to_owned(),
            message_url: Some("https://t.me/c/1932061163/7".to_owned()),
        }
    }

    #[test]
    fn chat_message_and_media_flags_serialize_the_complete_contract() {
        let without_rich = serde_json::to_value(message(None)).unwrap();
        assert_eq!(
            keys(&without_rich),
            BTreeSet::from([
                "author",
                "author_name",
                "author_url",
                "created_at",
                "forwarded_from",
                "is_forwarded",
                "media",
                "message_id",
                "message_url",
                "relevance",
                "reply_to_message_id",
                "source_id",
                "text",
                "transcription",
                "user_id",
                "via_bot_id",
            ])
        );
        let media = &without_rich["media"];
        assert_eq!(
            keys(media),
            BTreeSet::from([
                "animation",
                "audio",
                "document",
                "live_photo",
                "photo",
                "sticker",
                "video",
                "video_note",
                "voice",
            ])
        );
        assert!(media.as_object().unwrap().values().all(Value::is_boolean));

        let with_rich = serde_json::to_value(message(Some(json!({"blocks": []})))).unwrap();
        assert_eq!(with_rich["rich_message"], json!({"blocks": []}));
        assert_eq!(keys(&with_rich).len(), keys(&without_rich).len() + 1);
        for (field, expected_type) in [
            ("message_id", "integer"),
            ("user_id", "integer_or_null"),
            ("via_bot_id", "integer_or_null"),
            ("author_name", "string"),
            ("author", "string"),
            ("author_url", "string_or_null"),
            ("is_forwarded", "boolean"),
            ("forwarded_from", "string_or_null"),
            ("text", "string"),
            ("transcription", "string_or_null"),
            ("reply_to_message_id", "integer_or_null"),
            ("created_at", "string"),
            ("relevance", "integer"),
            ("source_id", "string"),
            ("message_url", "string_or_null"),
        ] {
            let value = &without_rich[field];
            let valid = match expected_type {
                "integer" => value.as_i64().is_some(),
                "integer_or_null" => value.is_null() || value.as_i64().is_some(),
                "string" => value.is_string(),
                "string_or_null" => value.is_null() || value.is_string(),
                "boolean" => value.is_boolean(),
                _ => unreachable!(),
            };
            assert!(valid, "ChatMessage.{field} has the wrong JSON type");
        }
    }

    #[test]
    fn chat_interaction_serializes_both_message_slots() {
        let value = serde_json::to_value(ChatInteraction {
            message: message(None),
            replied_to: Some(message(None)),
        })
        .unwrap();
        assert_eq!(keys(&value), BTreeSet::from(["message", "replied_to"]));
        assert!(value["message"].is_object());
        assert!(value["replied_to"].is_object());
    }

    #[test]
    fn user_profile_serializes_every_public_field_with_expected_types() {
        let profile = ChatUserProfile {
            telegram_user_id: 42,
            username: Some("author".to_owned()),
            display_name: "Author".to_owned(),
            author_url: Some("https://t.me/author".to_owned()),
            bio: None,
            is_bot: false,
            is_premium: Some(true),
            language_code: Some("ru".to_owned()),
            message_count: 10,
            message_rank: 2,
            reply_count: 3,
            link_count: 4,
            media_count: 5,
            first_seen_at: Some("2026-01-01T00:00:00Z".to_owned()),
            last_seen_at: None,
            member_status: Some("member".to_owned()),
            is_admin: false,
            admin_title: None,
            is_present: Some(true),
        };
        let value = serde_json::to_value(profile).unwrap();
        assert_eq!(
            keys(&value),
            BTreeSet::from([
                "admin_title",
                "author_url",
                "bio",
                "display_name",
                "first_seen_at",
                "is_admin",
                "is_bot",
                "is_premium",
                "is_present",
                "language_code",
                "last_seen_at",
                "link_count",
                "media_count",
                "member_status",
                "message_count",
                "message_rank",
                "reply_count",
                "telegram_user_id",
                "username",
            ])
        );
        for field in [
            "telegram_user_id",
            "message_count",
            "message_rank",
            "reply_count",
            "link_count",
            "media_count",
        ] {
            assert!(value[field].as_i64().is_some(), "{field} must be integer");
        }
        for field in ["is_bot", "is_admin"] {
            assert!(value[field].is_boolean(), "{field} must be boolean");
        }
        for field in [
            "username",
            "author_url",
            "bio",
            "is_premium",
            "language_code",
            "first_seen_at",
            "last_seen_at",
            "member_status",
            "admin_title",
            "is_present",
        ] {
            assert!(
                value[field].is_null() || value[field].is_string() || value[field].is_boolean(),
                "{field} must use its nullable scalar type"
            );
        }
    }
}
