use sqlx::{PgPool, query, query_as, query_scalar};
use tg_ai_bot_teloxide::{
    config::Config,
    db::telegram::{save_edited_telegram_message, save_telegram_message},
    telegram::entities::MessageRevision,
};

const MESSAGE_ID: i32 = 9_410_001;
const JOIN_MESSAGE_ID: i32 = MESSAGE_ID + 1;
const VIDEO_NOTE_MESSAGE_ID: i32 = MESSAGE_ID + 2;
const LIVE_PHOTO_MESSAGE_ID: i32 = MESSAGE_ID + 3;
const POLL_MESSAGE_ID: i32 = MESSAGE_ID + 11;
const PRIVATE_CONTENT_FIRST_MESSAGE_ID: i32 = MESSAGE_ID + 12;
const PRIVATE_CONTENT_LAST_MESSAGE_ID: i32 = MESSAGE_ID + 17;
const RICH_MESSAGE_ID: i32 = MESSAGE_ID + 18;
const ALBUM_FIRST_MESSAGE_ID: i32 = MESSAGE_ID + 19;
const ALBUM_LAST_MESSAGE_ID: i32 = MESSAGE_ID + 20;
const STANDARD_MEDIA_MESSAGE_IDS: [i32; 7] = [
    MESSAGE_ID + 4,
    MESSAGE_ID + 5,
    MESSAGE_ID + 6,
    MESSAGE_ID + 7,
    MESSAGE_ID + 8,
    MESSAGE_ID + 9,
    MESSAGE_ID + 10,
];
const USER_ID: i64 = 9_410_001;
const BOT_ID: i64 = 9_410_002;
const JOINED_USER_ID: i64 = 9_410_003;

#[derive(Debug, PartialEq, sqlx::FromRow)]
struct PollProjection {
    telegram_poll_question: Option<String>,
    telegram_poll_type: Option<String>,
    telegram_poll_total_voter_count: Option<i64>,
    telegram_poll_is_closed: Option<bool>,
    telegram_poll_question_entities: serde_json::Value,
    telegram_poll_description: Option<String>,
    telegram_poll_description_entities: serde_json::Value,
}

pub async fn assert_message_persistence_effects(pool: &PgPool) {
    let mut config = Config::from_env().expect("test community config must parse");
    let chat_id = config
        .community
        .chats
        .values()
        .next()
        .expect("test community has a managed chat")
        .id;
    config.chat_retrieval_embeddings_enabled = true;
    config.community.moderation.qr_evidence_enabled = false;

    cleanup(pool, chat_id).await;

    let original = message(
        chat_id,
        MESSAGE_ID,
        USER_ID,
        "open",
        Some("https://example.org/hidden"),
    );
    let first = save_telegram_message(pool, &original, &config)
        .await
        .expect("first delivery must persist");
    assert!(first.inserted);
    assert_eq!(first.message.chat_id, chat_id);
    assert_eq!(first.message.message_id, MESSAGE_ID);
    assert_eq!(first.revision, MessageRevision::Original);

    let duplicate = save_telegram_message(pool, &original, &config)
        .await
        .expect("duplicate update must be safely upserted");
    assert!(!duplicate.inserted);
    assert_eq!(duplicate.message, first.message);
    assert_eq!(duplicate.revision, first.revision);

    let message_count: i64 = query_scalar(
        "select message_count from telegram_chat_users where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(chat_id)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("activity counter must be materialized");
    assert_eq!(
        message_count, 1,
        "duplicate delivery must not increment activity twice"
    );

    let embedding_count: i64 = query_scalar(
        "select count(*) from telegram_message_embeddings_gemma2 where chat_id = $1 and message_id = $2",
    )
    .bind(chat_id)
    .bind(MESSAGE_ID)
    .fetch_one(pool)
    .await
    .expect("embedding queue must be queryable");
    assert_eq!(
        embedding_count, 1,
        "duplicate delivery must enqueue one embedding"
    );

    let evidence_count: i64 = query_scalar(
        "select count(*) from telegram_message_url_evidence where chat_id = $1 and message_id = $2",
    )
    .bind(chat_id)
    .bind(MESSAGE_ID)
    .fetch_one(pool)
    .await
    .expect("URL evidence must be queryable");
    assert_eq!(
        evidence_count, 1,
        "hidden text-link target must be materialized"
    );

    let edited: teloxide::types::Message = serde_json::from_value(serde_json::json!({
        "message_id": MESSAGE_ID,
        "date": 1_700_000_000,
        "edit_date": 1_700_000_100,
        "chat": {"id": chat_id, "type": "supergroup"},
        "from": {"id": USER_ID, "is_bot": false, "first_name": "Synthetic user"},
        "text": "edited without a link"
    }))
    .expect("edited synthetic Telegram message must deserialize");
    let edit = save_edited_telegram_message(pool, &edited, &config)
        .await
        .expect("edit must update the persisted projection");
    assert!(!edit.inserted);
    assert_eq!(
        edit.revision,
        MessageRevision::Edited {
            edit_date_unix: Some(1_700_000_100)
        }
    );

    let evidence_after_edit: i64 = query_scalar(
        "select count(*) from telegram_message_url_evidence where chat_id = $1 and message_id = $2",
    )
    .bind(chat_id)
    .bind(MESSAGE_ID)
    .fetch_one(pool)
    .await
    .expect("edited URL evidence must be queryable");
    assert_eq!(
        evidence_after_edit, 0,
        "editing away a link must clear stale evidence"
    );

    let (edit_count, stored_text): (i32, Option<String>) = query_as(
        "select edit_count, text from telegram_messages where chat_id = $1 and message_id = $2",
    )
    .bind(chat_id)
    .bind(MESSAGE_ID)
    .fetch_one(pool)
    .await
    .expect("edited message row must remain available");
    assert_eq!(edit_count, 1);
    assert_eq!(stored_text.as_deref(), Some("edited without a link"));

    let membership_event = membership_message(chat_id);
    save_telegram_message(pool, &membership_event, &config)
        .await
        .expect("new-member service message must persist");
    let joined: bool = query_scalar(
        "select membership_first_confirmed_at is not null from telegram_chat_users where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(chat_id)
    .bind(JOINED_USER_ID)
    .fetch_one(pool)
    .await
    .expect("service-message membership evidence must exist");
    assert!(joined);

    for message in [video_note_message(chat_id), live_photo_message(chat_id)] {
        save_telegram_message(pool, &message, &config)
            .await
            .expect("file-bearing Bot API message must persist");
    }
    let poll = poll_message(chat_id);
    save_telegram_message(pool, &poll, &config)
        .await
        .expect("poll message must persist");
    let poll_projection: PollProjection = query_as(
        "select telegram_poll_question, telegram_poll_type, telegram_poll_total_voter_count, telegram_poll_is_closed, telegram_poll_question_entities, telegram_poll_description, telegram_poll_description_entities from mcp_public.telegram_messages where chat_id = $1 and message_id = $2",
    )
    .bind(chat_id)
    .bind(POLL_MESSAGE_ID)
    .fetch_one(pool)
    .await
    .expect("safe Poll aggregate projection must be queryable");
    assert_eq!(
        poll_projection,
        PollProjection {
            telegram_poll_question: Some("Disposable ✨".to_owned()),
            telegram_poll_type: Some("quiz".to_owned()),
            telegram_poll_total_voter_count: Some(5),
            telegram_poll_is_closed: Some(true),
            telegram_poll_question_entities: serde_json::json!([{"type":"custom_emoji","offset":11,"length":2,"custom_emoji_id":"question-emoji-id"}]),
            telegram_poll_description: Some("Details ✨".to_owned()),
            telegram_poll_description_entities: serde_json::json!([{"type":"custom_emoji","offset":8,"length":2,"custom_emoji_id":"description-emoji-id"}])
        }
    );
    let poll_options: Vec<(i32, String, Option<i64>, serde_json::Value)> = query_as(
        "select option_index, option_text, voter_count, option_text_entities from mcp_public.telegram_poll_options where chat_id = $1 and message_id = $2 order by option_index",
    )
    .bind(chat_id)
    .bind(POLL_MESSAGE_ID)
    .fetch_all(pool)
    .await
    .expect("safe Poll option projection must be queryable");
    assert_eq!(
        poll_options,
        vec![
            (
                0,
                "First ✨".to_owned(),
                Some(2),
                serde_json::json!([{"type":"custom_emoji","offset":6,"length":2,"custom_emoji_id":"option-emoji-id"}])
            ),
            (
                1,
                "Second option".to_owned(),
                Some(3),
                serde_json::json!([])
            ),
        ]
    );
    let poll_media: Vec<(String, String, Option<i64>, Option<String>)> = query_as(
        "select media_kind, file_id, file_size, mime_type from mcp_private.telegram_media where chat_id = $1 and message_id = $2 order by media_kind",
    )
    .bind(chat_id)
    .bind(POLL_MESSAGE_ID)
    .fetch_all(pool)
    .await
    .expect("Poll media file metadata must remain behind the private boundary");
    assert_eq!(
        poll_media,
        vec![
            (
                "poll_option_0_photo".to_owned(),
                "poll-option-photo-file".to_owned(),
                Some(1536),
                Some("image/jpeg".to_owned()),
            ),
            (
                "poll_option_1_video".to_owned(),
                "poll-option-video-file".to_owned(),
                Some(5120),
                Some("video/mp4".to_owned()),
            ),
            (
                "poll_photo".to_owned(),
                "poll-photo-file".to_owned(),
                Some(3072),
                Some("image/jpeg".to_owned()),
            ),
        ]
    );
    let private_poll_fields: (Option<String>, Option<i64>, Option<String>) = query_as(
        "select raw_json #>> '{poll,id}', (raw_json #>> '{poll,correct_option_id}')::bigint, raw_json #>> '{poll,explanation}' from telegram_messages where chat_id = $1 and message_id = $2",
    )
    .bind(chat_id)
    .bind(POLL_MESSAGE_ID)
    .fetch_one(pool)
    .await
    .expect("private raw Poll payload must remain available to internal processing");
    assert_eq!(
        private_poll_fields,
        (
            Some("private-poll-id".to_owned()),
            Some(1),
            Some("private quiz explanation".to_owned())
        )
    );
    for message in standard_media_messages(chat_id) {
        save_telegram_message(pool, &message, &config)
            .await
            .expect("standard file-bearing Bot API message must persist");
    }
    let photo_raw: serde_json::Value = query_scalar(
        "select raw_json from telegram_messages where chat_id = $1 and message_id = $2",
    )
    .bind(chat_id)
    .bind(STANDARD_MEDIA_MESSAGE_IDS[0])
    .fetch_one(pool)
    .await
    .expect("photo caption entity payload must persist internally");
    assert_eq!(photo_raw["caption"], "Photo ✨");
    assert_eq!(
        photo_raw["caption_entities"][0]["custom_emoji_id"],
        "typed-caption-emoji-id"
    );
    let (public_caption, public_entities): (
        Option<String>,
        sqlx::types::Json<serde_json::Value>,
    ) = query_as(
        "select text, telegram_caption_entities from mcp_public.telegram_messages where chat_id = $1 and message_id = $2",
    )
    .bind(chat_id)
    .bind(STANDARD_MEDIA_MESSAGE_IDS[0])
    .fetch_one(pool)
    .await
    .expect("safe caption entity projection must be queryable");
    assert_eq!(public_caption.as_deref(), Some("Photo ✨"));
    assert_eq!(
        public_entities.0,
        serde_json::json!([{
            "type": "custom_emoji",
            "offset": 6,
            "length": 1,
            "custom_emoji_id": "typed-caption-emoji-id"
        }])
    );
    for message in private_content_messages(chat_id) {
        save_telegram_message(pool, &message, &config)
            .await
            .expect("privacy-sensitive structured Bot API content must persist privately");
    }
    let rich_message = rich_message(chat_id);
    save_telegram_message(pool, &rich_message, &config)
        .await
        .expect("RichMessage payload must persist through typed Bot API ingestion");
    let rich_raw: serde_json::Value = query_scalar(
        "select raw_json from telegram_messages where chat_id = $1 and message_id = $2",
    )
    .bind(chat_id)
    .bind(RICH_MESSAGE_ID)
    .fetch_one(pool)
    .await
    .expect("RichMessage raw payload must remain internally available");
    assert_eq!(
        rich_raw["rich_message"]["blocks"][0]["text"],
        "Rich ingest paragraph"
    );
    assert_eq!(
        rich_raw["rich_message"]["blocks"][1]["photo"][0]["file_id"],
        "ingest-rich-photo-file"
    );
    assert_eq!(
        rich_raw["rich_message"]["blocks"][2],
        serde_json::json!({"type":"future_block","opaque":"ingest-future-rich-block"})
    );
    let rich_public_text: Option<String> = query_scalar(
        "select text from mcp_public.telegram_messages where chat_id = $1 and message_id = $2",
    )
    .bind(chat_id)
    .bind(RICH_MESSAGE_ID)
    .fetch_one(pool)
    .await
    .expect("RichMessage flattened public text must be queryable");
    assert_eq!(rich_public_text.as_deref(), Some("Rich ingest paragraph"));

    for (message_id, file_id) in [
        (ALBUM_FIRST_MESSAGE_ID, "ingest-album-photo-first"),
        (ALBUM_LAST_MESSAGE_ID, "ingest-album-photo-last"),
    ] {
        let album_message = album_photo_message(chat_id, message_id, file_id);
        save_telegram_message(pool, &album_message, &config)
            .await
            .expect("each typed media-group Message must persist independently");
    }
    let album_files: Vec<(i32, String, String)> = query_as(
        "select message_id, media_kind, file_id from mcp_private.telegram_media where chat_id = $1 and media_group_id = 'typed-ingress-album-fixture' order by message_id",
    )
    .bind(chat_id)
    .fetch_all(pool)
    .await
    .expect("private media projection must retain every ingested album member");
    assert_eq!(
        album_files,
        vec![
            (
                ALBUM_FIRST_MESSAGE_ID,
                "photo".to_owned(),
                "ingest-album-photo-first".to_owned()
            ),
            (
                ALBUM_LAST_MESSAGE_ID,
                "photo".to_owned(),
                "ingest-album-photo-last".to_owned()
            ),
        ]
    );
    let private_payloads: Vec<(i32, serde_json::Value)> = query_as(
        "select message_id, raw_json from telegram_messages where chat_id = $1 and message_id between $2 and $3 order by message_id",
    )
    .bind(chat_id)
    .bind(PRIVATE_CONTENT_FIRST_MESSAGE_ID)
    .bind(PRIVATE_CONTENT_LAST_MESSAGE_ID)
    .fetch_all(pool)
    .await
    .expect("privacy-sensitive message payloads must be available internally");
    assert_eq!(private_payloads.len(), 6);
    for (index, ((message_id, raw_json), expected_kind)) in private_payloads
        .iter()
        .zip([
            "contact",
            "location",
            "venue",
            "dice",
            "game",
            "link_preview_options",
        ])
        .enumerate()
    {
        assert!(raw_json[expected_kind].is_object());
        assert_eq!(*message_id, PRIVATE_CONTENT_FIRST_MESSAGE_ID + index as i32);
    }
    let public_private_content: Vec<sqlx::types::Json<serde_json::Value>> = query_scalar(
        "select to_jsonb(public_row) from mcp_public.telegram_messages public_row where chat_id = $1 and message_id between $2 and $3 order by message_id",
    )
    .bind(chat_id)
    .bind(PRIVATE_CONTENT_FIRST_MESSAGE_ID)
    .bind(PRIVATE_CONTENT_LAST_MESSAGE_ID)
    .fetch_all(pool)
    .await
    .expect("public generic rows must be queryable without raw structured payloads");
    assert_eq!(public_private_content.len(), 6);
    let public_serialized = serde_json::to_string(&public_private_content)
        .expect("public generic projection must serialize");
    for private_marker in [
        "test-private-phone-number",
        "test-private-contact-vcard",
        "test-private-location",
        "89.654321",
        "179.123456",
        "test-private-venue",
        "test-private-dice",
        "test-private-game",
        "test-private-game-file-id",
        "https://private-preview.example/secret",
        "contact",
        "location",
        "venue",
        "dice",
        "game",
        "link_preview_options",
        "raw_json",
    ] {
        assert!(
            !public_serialized.contains(private_marker),
            "sensitive or unprojected message field leaked through the public view: {private_marker}"
        );
    }
    let (video_note_raw, live_photo_raw): (bool, bool) = query_as(
        "select bool_or(message_id = $2 and jsonb_typeof(raw_json -> 'video_note') = 'object'), bool_or(message_id = $3 and jsonb_typeof(raw_json -> 'live_photo') = 'object') from telegram_messages where chat_id = $1 and message_id in ($2, $3)",
    )
    .bind(chat_id)
    .bind(VIDEO_NOTE_MESSAGE_ID)
    .bind(LIVE_PHOTO_MESSAGE_ID)
    .fetch_one(pool)
    .await
    .expect("media payloads must remain in private raw JSON");
    assert!(
        video_note_raw,
        "video_note must survive ingest serialization"
    );
    assert!(
        live_photo_raw,
        "live_photo must survive ingest serialization"
    );

    let video_note_media: Vec<(String, String)> = query_as(
        "select media_kind, file_id from mcp_private.telegram_media where chat_id = $1 and message_id = $2 order by media_kind",
    )
    .bind(chat_id)
    .bind(VIDEO_NOTE_MESSAGE_ID)
    .fetch_all(pool)
    .await
    .expect("video-note retrieval projection must be queryable");
    assert_eq!(
        video_note_media,
        vec![("video_note".to_owned(), "video-note-file".to_owned())]
    );
    let live_photo_media: Vec<(String, String)> = query_as(
        "select media_kind, file_id from mcp_private.telegram_media where chat_id = $1 and message_id = $2 order by media_kind",
    )
    .bind(chat_id)
    .bind(LIVE_PHOTO_MESSAGE_ID)
    .fetch_all(pool)
    .await
    .expect("live-photo retrieval projection must be queryable");
    assert_eq!(
        live_photo_media,
        vec![
            ("live_photo".to_owned(), "live-photo-video".to_owned()),
            ("live_photo_photo".to_owned(), "live-photo-large".to_owned()),
        ]
    );

    let expected_media = [
        (STANDARD_MEDIA_MESSAGE_IDS[0], "photo", "photo-file"),
        (STANDARD_MEDIA_MESSAGE_IDS[1], "video", "video-file"),
        (STANDARD_MEDIA_MESSAGE_IDS[2], "document", "document-file"),
        (STANDARD_MEDIA_MESSAGE_IDS[3], "audio", "audio-file"),
        (STANDARD_MEDIA_MESSAGE_IDS[4], "voice", "voice-file"),
        (STANDARD_MEDIA_MESSAGE_IDS[5], "sticker", "sticker-file"),
        (STANDARD_MEDIA_MESSAGE_IDS[6], "animation", "animation-file"),
    ];
    for (message_id, expected_kind, expected_file_id) in expected_media {
        let media: Vec<(String, String)> = query_as(
            "select media_kind, file_id from mcp_private.telegram_media where chat_id = $1 and message_id = $2",
        )
        .bind(chat_id)
        .bind(message_id)
        .fetch_all(pool)
        .await
        .expect("standard media projection must be queryable");
        assert_eq!(
            media,
            vec![(expected_kind.to_owned(), expected_file_id.to_owned())],
            "{} must survive typed ingest and private media projection",
            expected_kind
        );
    }

    cleanup(pool, chat_id).await;
}

fn message(
    chat_id: i64,
    message_id: i32,
    user_id: i64,
    label: &str,
    target: Option<&str>,
) -> teloxide::types::Message {
    let mut value = serde_json::json!({
        "message_id": message_id,
        "date": 1_700_000_000,
        "chat": {"id": chat_id, "type": "supergroup"},
        "from": {"id": user_id, "is_bot": false, "first_name": "Synthetic user"},
        "text": label
    });
    if let Some(target) = target {
        value["entities"] = serde_json::json!([{
            "type": "text_link", "offset": 0, "length": label.encode_utf16().count(), "url": target
        }]);
    }
    serde_json::from_value(value).expect("synthetic Telegram message must deserialize")
}

fn membership_message(chat_id: i64) -> teloxide::types::Message {
    serde_json::from_value(serde_json::json!({
        "message_id": JOIN_MESSAGE_ID,
        "date": 1_700_000_010,
        "chat": {"id": chat_id, "type": "supergroup"},
        "from": {"id": BOT_ID, "is_bot": true, "first_name": "Synthetic bot"},
        "new_chat_members": [{"id": JOINED_USER_ID, "is_bot": false, "first_name": "New synthetic user"}]
    }))
    .expect("synthetic member-service Telegram message must deserialize")
}

fn video_note_message(chat_id: i64) -> teloxide::types::Message {
    serde_json::from_value(serde_json::json!({
        "message_id": VIDEO_NOTE_MESSAGE_ID,
        "date": 1_700_000_020,
        "chat": {"id": chat_id, "type": "supergroup"},
        "from": {"id": USER_ID, "is_bot": false, "first_name": "Synthetic user"},
        "video_note": {
            "file_id": "video-note-file",
            "file_unique_id": "video-note-unique",
            "length": 240,
            "duration": 12,
            "file_size": 1024
        }
    }))
    .expect("video-note Bot API message must deserialize")
}

fn rich_message(chat_id: i64) -> teloxide::types::Message {
    serde_json::from_value(serde_json::json!({
        "message_id": RICH_MESSAGE_ID,
        "date": 1_700_000_040,
        "chat": {"id": chat_id, "type": "supergroup"},
        "from": {"id": USER_ID, "is_bot": false, "first_name": "Synthetic user"},
        "rich_message": {"blocks": [
            {"type":"paragraph","text":"Rich ingest paragraph"},
            {"type":"photo","photo":[{"file_id":"ingest-rich-photo-file","file_unique_id":"ingest-rich-photo-unique","width":320,"height":240,"file_size":2048}]},
            {"type":"future_block","opaque":"ingest-future-rich-block"}
        ]}
    }))
    .expect("RichMessage Bot API payload must deserialize")
}

fn album_photo_message(chat_id: i64, message_id: i32, file_id: &str) -> teloxide::types::Message {
    serde_json::from_value(serde_json::json!({
        "message_id": message_id,
        "date": 1_700_000_050,
        "chat": {"id": chat_id, "type": "supergroup"},
        "from": {"id": USER_ID, "is_bot": false, "first_name": "Synthetic user"},
        "media_group_id": "typed-ingress-album-fixture",
        "photo": [{"file_id":file_id,"file_unique_id":format!("{file_id}-unique"),"width":320,"height":240,"file_size":1024}]
    }))
    .expect("album member Bot API message must deserialize")
}

fn live_photo_message(chat_id: i64) -> teloxide::types::Message {
    serde_json::from_value(serde_json::json!({
        "message_id": LIVE_PHOTO_MESSAGE_ID,
        "date": 1_700_000_030,
        "chat": {"id": chat_id, "type": "supergroup"},
        "from": {"id": USER_ID, "is_bot": false, "first_name": "Synthetic user"},
        "live_photo": {
            "file_id": "live-photo-video",
            "file_unique_id": "live-photo-video-unique",
            "width": 640,
            "height": 480,
            "duration": 2,
            "mime_type": "video/mp4",
            "file_size": 2048,
            "photo": [
                {"file_id": "live-photo-small", "file_unique_id": "live-photo-small-unique", "width": 100, "height": 75, "file_size": 256},
                {"file_id": "live-photo-large", "file_unique_id": "live-photo-large-unique", "width": 640, "height": 480, "file_size": 4096}
            ]
        }
    }))
    .expect("live-photo Bot API message must deserialize")
}

fn poll_message(chat_id: i64) -> teloxide::types::Message {
    serde_json::from_value(serde_json::json!({
        "message_id": POLL_MESSAGE_ID,
        "date": 1_700_000_035,
        "chat": {"id": chat_id, "type": "supergroup"},
        "from": {"id": USER_ID, "is_bot": false, "first_name": "Synthetic user"},
        "poll": {
            "id": "private-poll-id",
            "question": "Disposable ✨",
            "question_entities": [{"type":"custom_emoji","offset":11,"length":2,"custom_emoji_id":"question-emoji-id"}],
            "description": "Details ✨",
            "description_entities": [{"type":"custom_emoji","offset":8,"length":2,"custom_emoji_id":"description-emoji-id"}],
            "options": [
                {"text": "First ✨", "text_entities": [{"type":"custom_emoji","offset":6,"length":2,"custom_emoji_id":"option-emoji-id"}], "voter_count": 2, "persistent_id": "private-option-id", "added_by_user": {"id": USER_ID, "is_bot": false, "first_name": "Private option author"}, "media": {"photo": [{"file_id":"poll-option-photo-file","file_unique_id":"poll-option-photo-unique","width":320,"height":240,"file_size":1536}]}},
                {"text": "Second option", "voter_count": 3, "media": {"video": {"file_id":"poll-option-video-file","file_unique_id":"poll-option-video-unique","width":320,"height":240,"duration":8,"mime_type":"video/mp4","file_size":5120}}}
            ],
            "is_closed": true,
            "total_voter_count": 5,
            "is_anonymous": false,
            "type": "quiz",
            "allows_multiple_answers": false,
            "correct_option_id": 1,
            "explanation": "private quiz explanation",
            "media": {
                "photo": [{
                    "file_id": "poll-photo-file",
                    "file_unique_id": "poll-photo-unique",
                    "width": 640,
                    "height": 480,
                    "file_size": 3072
                }]
            },
            "allows_revoting": true,
            "members_only": true
        }
    }))
    .expect("Poll Bot API message must deserialize")
}

fn private_content_messages(chat_id: i64) -> [teloxide::types::Message; 6] {
    let envelope = |message_id| {
        serde_json::json!({
            "message_id": message_id,
            "date": 1_700_000_045,
            "chat": {"id": chat_id, "type": "supergroup"},
            "from": {"id": USER_ID, "is_bot": false, "first_name": "Synthetic user"}
        })
    };
    let mut contact = envelope(PRIVATE_CONTENT_FIRST_MESSAGE_ID);
    contact["contact"] = serde_json::json!({
        "phone_number": "+19990000001",
        "first_name": "Private contact",
        "vcard": "BEGIN:VCARD\nFN:test-private-contact-vcard\nEND:VCARD"
    });
    let mut location = envelope(PRIVATE_CONTENT_FIRST_MESSAGE_ID + 1);
    location["location"] = serde_json::json!({
        "longitude": 179.123456,
        "latitude": 89.654321,
        "horizontal_accuracy": 3.5
    });
    let mut venue = envelope(PRIVATE_CONTENT_FIRST_MESSAGE_ID + 2);
    venue["venue"] = serde_json::json!({
        "location": {"longitude": 10.123456, "latitude": 20.654321},
        "title": "test-private-venue",
        "address": "test-private-venue-address"
    });
    let mut dice = envelope(PRIVATE_CONTENT_FIRST_MESSAGE_ID + 3);
    dice["dice"] = serde_json::json!({"emoji": "🎰", "value": 64});
    let mut game = envelope(PRIVATE_CONTENT_FIRST_MESSAGE_ID + 4);
    game["game"] = serde_json::json!({
        "title": "test-private-game",
        "description": "test-private-game-description",
        "photo": [{
            "file_id": "test-private-game-file-id",
            "file_unique_id": "test-private-game-file-unique-id",
            "width": 320,
            "height": 240,
            "file_size": 1024
        }]
    });
    let mut link_preview = envelope(PRIVATE_CONTENT_FIRST_MESSAGE_ID + 5);
    link_preview["text"] = serde_json::json!("Visible preview message");
    link_preview["link_preview_options"] = serde_json::json!({
        "url": "https://private-preview.example/secret",
        "show_above_text": true
    });
    [contact, location, venue, dice, game, link_preview].map(|value| {
        serde_json::from_value(value).expect("privacy-sensitive message variant must deserialize")
    })
}

fn standard_media_messages(chat_id: i64) -> [teloxide::types::Message; 7] {
    let envelope = |message_id| {
        serde_json::json!({
            "message_id": message_id,
            "date": 1_700_000_040,
            "chat": {"id": chat_id, "type": "supergroup"},
            "from": {"id": USER_ID, "is_bot": false, "first_name": "Synthetic user"}
        })
    };
    let mut photo = envelope(STANDARD_MEDIA_MESSAGE_IDS[0]);
    photo["caption"] = serde_json::json!("Photo ✨");
    photo["caption_entities"] = serde_json::json!([{
        "type": "custom_emoji",
        "offset": 6,
        "length": 1,
        "custom_emoji_id": "typed-caption-emoji-id"
    }]);
    photo["photo"] = serde_json::json!([{
        "file_id": "photo-file", "file_unique_id": "photo-unique", "width": 640, "height": 480, "file_size": 1024
    }]);
    let mut video = envelope(STANDARD_MEDIA_MESSAGE_IDS[1]);
    video["video"] = serde_json::json!({
        "file_id": "video-file", "file_unique_id": "video-unique", "width": 640, "height": 480, "duration": 12, "mime_type": "video/mp4", "file_size": 2048
    });
    let mut document = envelope(STANDARD_MEDIA_MESSAGE_IDS[2]);
    document["document"] = serde_json::json!({
        "file_id": "document-file", "file_unique_id": "document-unique", "file_name": "report.pdf", "mime_type": "application/pdf", "file_size": 4096
    });
    let mut audio = envelope(STANDARD_MEDIA_MESSAGE_IDS[3]);
    audio["audio"] = serde_json::json!({
        "file_id": "audio-file", "file_unique_id": "audio-unique", "duration": 20, "file_name": "track.mp3", "mime_type": "audio/mpeg", "file_size": 8192
    });
    let mut voice = envelope(STANDARD_MEDIA_MESSAGE_IDS[4]);
    voice["voice"] = serde_json::json!({
        "file_id": "voice-file", "file_unique_id": "voice-unique", "duration": 8, "mime_type": "audio/ogg", "file_size": 2048
    });
    let mut sticker = envelope(STANDARD_MEDIA_MESSAGE_IDS[5]);
    sticker["sticker"] = serde_json::json!({
        "file_id": "sticker-file", "file_unique_id": "sticker-unique", "type": "regular", "width": 512, "height": 512, "is_animated": false, "is_video": false, "file_size": 1024
    });
    let mut animation = envelope(STANDARD_MEDIA_MESSAGE_IDS[6]);
    animation["animation"] = serde_json::json!({
        "file_id": "animation-file", "file_unique_id": "animation-unique", "width": 320, "height": 240, "duration": 3, "mime_type": "video/mp4", "file_size": 1536
    });
    [photo, video, document, audio, voice, sticker, animation].map(|value| {
        serde_json::from_value(value).expect("standard media Bot API message must deserialize")
    })
}

async fn cleanup(pool: &PgPool, chat_id: i64) {
    query("delete from telegram_message_embeddings_gemma2 where chat_id = $1 and message_id between $2 and $3")
        .bind(chat_id).bind(MESSAGE_ID).bind(ALBUM_LAST_MESSAGE_ID).execute(pool).await.unwrap();
    query("delete from telegram_messages where chat_id = $1 and message_id between $2 and $3")
        .bind(chat_id)
        .bind(MESSAGE_ID)
        .bind(ALBUM_LAST_MESSAGE_ID)
        .execute(pool)
        .await
        .unwrap();
    query("delete from telegram_chat_users where chat_id = $1 and telegram_user_id = any($2)")
        .bind(chat_id)
        .bind(vec![USER_ID, BOT_ID, JOINED_USER_ID])
        .execute(pool)
        .await
        .unwrap();
    query("delete from telegram_user_profiles where telegram_user_id = any($1)")
        .bind(vec![USER_ID, BOT_ID, JOINED_USER_ID])
        .execute(pool)
        .await
        .unwrap();
}
