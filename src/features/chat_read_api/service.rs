use sqlx::types::chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool};

use super::types::{
    ChatInteraction, ChatMediaAttachment, ChatMediaFlags, ChatMediaPage, ChatMessage,
    ChatUserProfile, MAX_CHAT_MEDIA_PAGE_SIZE, MessageMatch, MessageSearchPage,
    MessageSearchRequest, RecentMessagesRequest, SemanticSearchConfig,
};

use crate::features::memory::embedding::{
    CHAT_EMBEDDING_DIMENSIONS, embed_chat_query_at, pgvector_literal_for_dimensions,
};

const MAX_QUERY_CHARS: usize = 240;
pub(crate) const MAX_RESULT_LIMIT: i64 = 50;
pub(crate) const MAX_SEARCH_OFFSET: i64 = 10_000;
const MAX_CONTEXT_MESSAGES: i64 = 5;

fn bounded_context_window(value: i64) -> i32 {
    value.clamp(0, MAX_CONTEXT_MESSAGES) as i32
}

#[cfg(feature = "mcp-http-fuzz")]
pub fn fuzz_bounded_context_window(value: i64) -> i32 {
    bounded_context_window(value)
}
const MAX_MESSAGE_PREVIEW_CHARS: usize = 4_096;
// Семантические кандидаты — приблизительная подсказка, а не второй полный
// набор совпадений. Слабые cosine-совпадения не должны раздувать total_count.
const MAX_SEMANTIC_CANDIDATES: i64 = 1_000;
const MIN_SEMANTIC_RELEVANCE: f32 = 0.60;
const SEMANTIC_HNSW_EF_SEARCH: &str = "200";
const SEMANTIC_HNSW_ITERATIVE_SCAN: &str = "strict_order";

pub async fn message_media(
    pool: &PgPool,
    chat_id: i64,
    message_id: i32,
) -> anyhow::Result<Vec<ChatMediaAttachment>> {
    let target_group = sqlx::query_scalar::<_, Option<String>>(
        "select media_group_id from mcp_private.telegram_media where chat_id = $1 and message_id = $2 limit 1",
    )
    .bind(chat_id)
    .bind(message_id)
    .fetch_optional(pool)
    .await?;
    let Some(target_group) = target_group else {
        return Ok(Vec::new());
    };

    let message_ids = if let Some(media_group_id) = target_group {
        sqlx::query_scalar::<_, i32>(
            "select message_id from mcp_private.telegram_media_group_members where chat_id = $1 and media_group_id = $2 order by message_id",
        )
        .bind(chat_id)
        .bind(media_group_id)
        .fetch_all(pool)
        .await?
    } else {
        vec![message_id]
    };
    if message_ids.is_empty() {
        return Ok(Vec::new());
    }

    Ok(sqlx::query_as::<_, ChatMediaAttachment>(
        r#"
        select media.message_id, media.media_kind, media.file_id,
               media.file_size, media.file_name, media.mime_type
        from unnest($2::integer[]) as selected(message_id)
        cross join lateral mcp_private.telegram_media_for_message($1, selected.message_id) media
        order by media.message_id,
                 case media.media_kind when 'photo' then 0 else 1 end,
                 media.media_kind
        "#,
    )
    .bind(chat_id)
    .bind(message_ids)
    .fetch_all(pool)
    .await?)
}

pub async fn message_media_page(
    pool: &PgPool,
    chat_id: i64,
    message_id: i32,
    offset: i64,
    limit: i64,
) -> anyhow::Result<ChatMediaPage> {
    anyhow::ensure!(offset >= 0, "media page offset must be non-negative");
    anyhow::ensure!(
        (1..=MAX_CHAT_MEDIA_PAGE_SIZE as i64).contains(&limit),
        "media page limit must be between 1 and {MAX_CHAT_MEDIA_PAGE_SIZE}"
    );
    let target_group = sqlx::query_scalar::<_, Option<String>>(
        "select media_group_id from mcp_private.telegram_media where chat_id = $1 and message_id = $2 limit 1",
    )
    .bind(chat_id)
    .bind(message_id)
    .fetch_optional(pool)
    .await?;
    let Some(target_group) = target_group else {
        return Ok(ChatMediaPage {
            attachments: Vec::new(),
            total_count: 0,
        });
    };

    let (total_count, attachments) = if let Some(media_group_id) = target_group {
        let total_count = sqlx::query_scalar::<_, i64>(
            r#"
            select count(*)::bigint
            from mcp_private.telegram_media_group_members members
            cross join lateral mcp_private.telegram_media_for_message($1, members.message_id) media
            where members.chat_id = $1 and members.media_group_id = $2
            "#,
        )
        .bind(chat_id)
        .bind(&media_group_id)
        .fetch_one(pool)
        .await?;
        let attachments = sqlx::query_as::<_, ChatMediaAttachment>(
            r#"
            select media.message_id, media.media_kind, media.file_id,
                   media.file_size, media.file_name, media.mime_type
            from mcp_private.telegram_media_group_members members
            cross join lateral mcp_private.telegram_media_for_message($1, members.message_id) media
            where members.chat_id = $1 and members.media_group_id = $2
            order by media.message_id,
                     case media.media_kind when 'photo' then 0 else 1 end,
                     media.media_kind
            limit $3 offset $4
            "#,
        )
        .bind(chat_id)
        .bind(media_group_id)
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await?;
        (total_count, attachments)
    } else {
        let total_count = sqlx::query_scalar::<_, i64>(
            "select count(*)::bigint from mcp_private.telegram_media_for_message($1, $2)",
        )
        .bind(chat_id)
        .bind(message_id)
        .fetch_one(pool)
        .await?;
        let attachments = sqlx::query_as::<_, ChatMediaAttachment>(
            r#"
            select message_id, media_kind, file_id, file_size, file_name, mime_type
            from mcp_private.telegram_media_for_message($1, $2)
            order by case media_kind when 'photo' then 0 else 1 end, media_kind
            limit $3 offset $4
            "#,
        )
        .bind(chat_id)
        .bind(message_id)
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await?;
        (total_count, attachments)
    };

    Ok(ChatMediaPage {
        attachments,
        total_count,
    })
}

#[derive(FromRow)]
struct MessageRow {
    message_id: i32,
    user_id: Option<i64>,
    via_bot_id: Option<i64>,
    author: String,
    author_username: Option<String>,
    is_forwarded: bool,
    forwarded_from: Option<String>,
    text: String,
    has_photo: bool,
    has_video: bool,
    has_document: bool,
    has_audio: bool,
    has_voice: bool,
    has_sticker: bool,
    has_animation: bool,
    has_video_note: bool,
    has_live_photo: bool,
    #[sqlx(default)]
    transcription: Option<String>,
    reply_to_message_id: Option<i32>,
    created_at: DateTime<Utc>,
    relevance: f32,
}

#[derive(FromRow)]
struct SearchPageRow {
    message_id: Option<i32>,
    user_id: Option<i64>,
    via_bot_id: Option<i64>,
    author: Option<String>,
    author_username: Option<String>,
    is_forwarded: Option<bool>,
    forwarded_from: Option<String>,
    text: Option<String>,
    has_photo: Option<bool>,
    has_video: Option<bool>,
    has_document: Option<bool>,
    has_audio: Option<bool>,
    has_voice: Option<bool>,
    has_sticker: Option<bool>,
    has_animation: Option<bool>,
    has_video_note: Option<bool>,
    has_live_photo: Option<bool>,
    transcription: Option<String>,
    reply_to_message_id: Option<i32>,
    created_at: Option<DateTime<Utc>>,
    relevance: Option<f32>,
    total_count: i64,
}

#[derive(FromRow)]
struct InteractionRow {
    message_id: i32,
    user_id: Option<i64>,
    via_bot_id: Option<i64>,
    author: String,
    author_username: Option<String>,
    is_forwarded: bool,
    forwarded_from: Option<String>,
    text: String,
    has_photo: bool,
    has_video: bool,
    has_document: bool,
    has_audio: bool,
    has_voice: bool,
    has_sticker: bool,
    has_animation: bool,
    has_video_note: bool,
    has_live_photo: bool,
    transcription: Option<String>,
    reply_to_message_id: Option<i32>,
    created_at: DateTime<Utc>,
    replied_to_message_id: Option<i32>,
    replied_to_user_id: Option<i64>,
    replied_to_via_bot_id: Option<i64>,
    replied_to_author: Option<String>,
    replied_to_username: Option<String>,
    replied_to_is_forwarded: Option<bool>,
    replied_to_forwarded_from: Option<String>,
    replied_to_text: Option<String>,
    replied_to_has_photo: Option<bool>,
    replied_to_has_video: Option<bool>,
    replied_to_has_document: Option<bool>,
    replied_to_has_audio: Option<bool>,
    replied_to_has_voice: Option<bool>,
    replied_to_has_sticker: Option<bool>,
    replied_to_has_animation: Option<bool>,
    replied_to_has_video_note: Option<bool>,
    replied_to_has_live_photo: Option<bool>,
    replied_to_transcription: Option<String>,
    replied_to_created_at: Option<DateTime<Utc>>,
}

pub async fn search_messages(
    pool: &PgPool,
    chat_id: i64,
    request: &MessageSearchRequest,
) -> anyhow::Result<MessageSearchPage> {
    search_messages_with_semantic(pool, chat_id, request, None).await
}

pub async fn search_messages_with_semantic(
    pool: &PgPool,
    chat_id: i64,
    request: &MessageSearchRequest,
    semantic_config: Option<&SemanticSearchConfig>,
) -> anyhow::Result<MessageSearchPage> {
    let query = normalized_query(&request.query)?;
    let ts_query = full_text_query(&query, &request.match_mode);
    let whole_word_pattern = whole_word_pattern(&query);
    let query_embedding = query_embedding(semantic_config, request, &query).await?;
    let query_embedding = query_embedding.as_deref();
    let mut transaction = pool.begin().await?;
    if query_embedding.is_some() {
        sqlx::query(
            "select set_config('hnsw.ef_search', $1, true), set_config('hnsw.iterative_scan', $2, true)",
        )
            .bind(SEMANTIC_HNSW_EF_SEARCH)
            .bind(SEMANTIC_HNSW_ITERATIVE_SCAN)
            .execute(&mut *transaction)
            .await?;
    }
    let rows = sqlx::query_as::<_, SearchPageRow>(
        r#"
        with semantic_candidates as materialized (
            select
                e.chat_id,
                e.message_id,
                greatest(
                    1.0 - (e.embedding <=> $26::vector),
                    0.0
                )::real as semantic_relevance
            from telegram_message_embeddings_gemma2 e
            join mcp_public.telegram_messages m
              on m.chat_id = e.chat_id
             and m.message_id = e.message_id
            where e.chat_id = $1
              and e.status = 'ready'
              and e.embedding_model = $27
              and $26 is not null
              and m.text is not null
              and m.deleted_by_bot_at is null
              and m.spam_marked_at is null
              and (
                  m.user_id is not null
                  or m.sender_chat_id is not null
                  or ($21::boolean and (
                      coalesce(m.is_forwarded, false)
                      or coalesce(m.is_automatic_forward, false)
                  ))
              )
              and ($21::boolean or not (
                  coalesce(m.is_forwarded, false)
                  or coalesce(m.is_automatic_forward, false)
              ))
              and ($5::bigint is null or m.user_id = $5)
              and ($6::timestamptz is null or m.created_at >= $6)
              and ($7::timestamptz is null or m.created_at <= $7)
              and ($8::integer is null or m.reply_to_message_id = $8)
              and ($9::boolean is null or m.has_links = $9)
              and (
                  $10::boolean is null
                  or (m.has_photo or m.has_video or m.has_document or m.has_audio
                      or m.has_voice or m.has_sticker or m.has_animation
                      or m.has_video_note or m.has_live_photo) = $10
              )
              and ($11::boolean is null or m.has_photo = $11)
              and ($12::boolean is null or m.has_video = $12)
              and ($13::boolean is null or m.has_document = $13)
              and ($14::boolean is null or m.has_audio = $14)
              and ($15::boolean is null or m.has_voice = $15)
              and ($16::boolean is null or m.has_sticker = $16)
              and ($17::boolean is null or m.has_animation = $17)
              and ($30::boolean is null or m.has_video_note = $30)
              and ($31::boolean is null or m.has_live_photo = $31)
              and ($23::boolean is null or m.is_automatic_forward = $23)
              and ($24::boolean is null or (m.reply_to_message_id is not null) = $24)
              and ($25::boolean is null or m.is_forwarded = $25)
            order by e.embedding <=> $26::vector
            limit $28
        ),
        candidate_ids as materialized (
            select
                m.chat_id,
                m.message_id
            from mcp_public.telegram_messages m
            left join mcp_public.voice_transcription_jobs transcript
              on transcript.chat_id = m.chat_id
             and transcript.message_id = m.message_id
             and transcript.status = 'sent'
            where m.chat_id = $1
              and (m.text is not null or transcript.cleaned_text is not null)
              and m.deleted_by_bot_at is null
              and m.spam_marked_at is null
              and (
                  m.user_id is not null
                  or m.sender_chat_id is not null
                  or ($21::boolean and (
                      coalesce(m.is_forwarded, false)
                      or coalesce(m.is_automatic_forward, false)
                  ))
              )
              and ($21::boolean or not (
                  coalesce(m.is_forwarded, false)
                  or coalesce(m.is_automatic_forward, false)
              ))
              and ($5::bigint is null or m.user_id = $5)
              and ($6::timestamptz is null or m.created_at >= $6)
              and ($7::timestamptz is null or m.created_at <= $7)
              and ($8::integer is null or m.reply_to_message_id = $8)
              and ($9::boolean is null or m.has_links = $9)
              and (
                  $10::boolean is null
                  or (m.has_photo or m.has_video or m.has_document or m.has_audio
                      or m.has_voice or m.has_sticker or m.has_animation
                      or m.has_video_note or m.has_live_photo) = $10
              )
              and ($11::boolean is null or m.has_photo = $11)
              and ($12::boolean is null or m.has_video = $12)
              and ($13::boolean is null or m.has_document = $13)
              and ($14::boolean is null or m.has_audio = $14)
              and ($15::boolean is null or m.has_voice = $15)
              and ($16::boolean is null or m.has_sticker = $16)
              and ($17::boolean is null or m.has_animation = $17)
              and ($30::boolean is null or m.has_video_note = $30)
              and ($31::boolean is null or m.has_live_photo = $31)
              and ($23::boolean is null or m.is_automatic_forward = $23)
              and ($24::boolean is null or (m.reply_to_message_id is not null) = $24)
              and ($25::boolean is null or m.is_forwarded = $25)
              and (
                  ($20 in ('hybrid', 'full_text', 'any_terms') and (
                       to_tsvector('russian', concat_ws(' ', m.text, transcript.cleaned_text)) @@ websearch_to_tsquery('russian', $2)
                    or to_tsvector('simple', concat_ws(' ', m.text, transcript.cleaned_text)) @@ websearch_to_tsquery('simple', $2)
                  ))
                  or ($20 = 'hybrid' and lower($3) <% lower(concat_ws(' ', m.text, transcript.cleaned_text)))
                  or ($20 = 'literal' and position(lower($3) in lower(concat_ws(' ', m.text, transcript.cleaned_text))) > 0)
                  or ($20 = 'whole_word' and concat_ws(' ', m.text, transcript.cleaned_text) ~* $4)
              )
            union
            select
                semantic.chat_id,
                semantic.message_id
            from semantic_candidates semantic
            where semantic.semantic_relevance >= $29
        ),
        matched as materialized (
            select
                m.message_id,
                m.user_id,
                m.via_bot_id,
                coalesce(nullif(concat_ws(' ', p.first_name, p.last_name), ''),
                         nullif(p.username, ''),
                         'Неизвестный пользователь') as author,
                nullif(p.username, '') as author_username,
                m.is_forwarded,
                m.forwarded_from,
                m.text,
                coalesce(m.has_photo, false) as has_photo,
                coalesce(m.has_video, false) as has_video,
                coalesce(m.has_document, false) as has_document,
                coalesce(m.has_audio, false) as has_audio,
                coalesce(m.has_voice, false) as has_voice,
                coalesce(m.has_sticker, false) as has_sticker,
                coalesce(m.has_animation, false) as has_animation,
                coalesce(m.has_video_note, false) as has_video_note,
                coalesce(m.has_live_photo, false) as has_live_photo,
                transcript.cleaned_text as transcription,
                m.reply_to_message_id,
               m.created_at,
                (
                    case
                        when $20 = 'hybrid' and $26 is not null then
                            least(greatest(
                                ts_rank_cd(to_tsvector('russian', concat_ws(' ', m.text, transcript.cleaned_text)), websearch_to_tsquery('russian', $2)),
                                ts_rank_cd(to_tsvector('simple', concat_ws(' ', m.text, transcript.cleaned_text)), websearch_to_tsquery('simple', $2))
                            ), 1.0) * 0.45
                        when $20 in ('full_text', 'any_terms') then greatest(
                            ts_rank_cd(to_tsvector('russian', concat_ws(' ', m.text, transcript.cleaned_text)), websearch_to_tsquery('russian', $2)),
                            ts_rank_cd(to_tsvector('simple', concat_ws(' ', m.text, transcript.cleaned_text)), websearch_to_tsquery('simple', $2))
                        )
                        when $20 = 'literal' and position(lower($3) in lower(concat_ws(' ', m.text, transcript.cleaned_text))) > 0 then 1.0
                        when $20 = 'whole_word' and concat_ws(' ', m.text, transcript.cleaned_text) ~* $4 then 1.0
                        else 0.0
                    end
                    + case when $20 = 'hybrid' and lower($3) <% lower(concat_ws(' ', m.text, transcript.cleaned_text))
                           then greatest(word_similarity(lower($3), lower(concat_ws(' ', m.text, transcript.cleaned_text))) - 0.6, 0.0) *
                                case when $26 is not null then 0.10 else 0.25 end
                           else 0.0
                      end
                    + case when $20 = 'hybrid'
                                and $26 is not null
                           then coalesce(semantic.semantic_relevance, 0.0) * 0.55
                           else 0.0
                      end
                )::real as relevance
            from candidate_ids candidate
            join mcp_public.telegram_messages m
              on m.chat_id = candidate.chat_id
             and m.message_id = candidate.message_id
            left join mcp_public.telegram_user_profiles p on p.telegram_user_id = m.user_id
            left join mcp_public.voice_transcription_jobs transcript
              on transcript.chat_id = m.chat_id
             and transcript.message_id = m.message_id
             and transcript.status = 'sent'
            left join semantic_candidates semantic
              on semantic.chat_id = m.chat_id
             and semantic.message_id = m.message_id
        )
        select
            page.message_id,
            page.user_id,
            page.via_bot_id,
            page.author,
            page.author_username,
            page.is_forwarded,
            page.forwarded_from,
            page.text,
            page.has_photo,
            page.has_video,
            page.has_document,
            page.has_audio,
            page.has_voice,
            page.has_sticker,
            page.has_animation,
            page.has_video_note,
            page.has_live_photo,
            page.transcription,
            page.reply_to_message_id,
            page.created_at,
            page.relevance,
            total.total_count
        from (
            select count(*)::bigint as total_count
            from matched
        ) total
        left join lateral (
            select
                selected.*,
                row_number() over (
                    order by
                        case when $18 = 'newest' then selected.created_at end desc,
                        case when $18 = 'oldest' then selected.created_at end asc,
                        selected.relevance desc,
                        selected.created_at desc,
                        selected.message_id desc
                ) as page_position
            from (
                select *
                from matched
                order by
                    case when $18 = 'newest' then created_at end desc,
                    case when $18 = 'oldest' then created_at end asc,
                    relevance desc,
                    created_at desc,
                    message_id desc
                limit $19
                offset $22
            ) selected
        ) page on true
        order by page.page_position
        "#,
    )
    .bind(chat_id)
    .bind(&ts_query)
    .bind(&query)
    .bind(&whole_word_pattern)
    .bind(request.user_id)
    .bind(request.date_from)
    .bind(request.date_to)
    .bind(request.reply_to_message_id)
    .bind(request.has_links)
    .bind(request.has_media)
    .bind(request.has_photo)
    .bind(request.has_video)
    .bind(request.has_document)
    .bind(request.has_audio)
    .bind(request.has_voice)
    .bind(request.has_sticker)
    .bind(request.has_animation)
    .bind(request.sort.as_str())
    .bind(request.limit.clamp(1, MAX_RESULT_LIMIT))
    .bind(request.match_mode.as_str())
    .bind(request.include_forwards)
    .bind(request.offset.clamp(0, MAX_SEARCH_OFFSET))
    .bind(request.is_automatic_forward)
    .bind(request.has_reply)
    .bind(request.is_forwarded)
    .bind(query_embedding)
    .bind(
        semantic_config
            .map(|config| config.embedding_model.as_str())
            .unwrap_or_default(),
    )
    .bind(MAX_SEMANTIC_CANDIDATES)
    .bind(MIN_SEMANTIC_RELEVANCE)
    .bind(request.has_video_note)
    .bind(request.has_live_photo)
    .fetch_all(&mut *transaction)
    .await?;
    transaction.commit().await?;

    let (total_count, messages) = map_search_page_rows(chat_id, rows);
    let offset = request.offset.clamp(0, MAX_SEARCH_OFFSET);
    let (has_more, next_offset, scan_limit_reached) =
        page_metadata(total_count, offset, messages.len());
    Ok(MessageSearchPage {
        has_more,
        messages,
        total_count,
        next_offset,
        scan_limit_reached,
    })
}

async fn query_embedding(
    semantic_config: Option<&SemanticSearchConfig>,
    request: &MessageSearchRequest,
    query: &str,
) -> anyhow::Result<Option<String>> {
    if query.is_empty() || !matches!(request.match_mode, MessageMatch::Hybrid) {
        return Ok(None);
    }
    let Some(config) = semantic_config else {
        return Ok(None);
    };

    match embed_chat_query_at(
        &config.embedding_url,
        config.timeout_sec,
        &config.embedding_model,
        &config.query_prefix,
        query,
    )
    .await
    {
        Ok(embedding) => {
            match pgvector_literal_for_dimensions(&embedding, CHAT_EMBEDDING_DIMENSIONS) {
                Ok(literal) => Ok(Some(literal)),
                Err(error) => {
                    tracing::warn!(%error, "semantic chat query vector is invalid; continuing with lexical search");
                    Ok(None)
                }
            }
        }
        Err(error) => {
            tracing::warn!(%error, "semantic chat query failed; continuing with lexical search");
            Ok(None)
        }
    }
}

pub async fn count_messages(
    pool: &PgPool,
    chat_id: i64,
    request: &MessageSearchRequest,
) -> anyhow::Result<i64> {
    let query = if request.query.trim().is_empty() {
        String::new()
    } else {
        normalized_query(&request.query)?
    };
    let ts_query = full_text_query(&query, &request.match_mode);
    let whole_word_pattern = whole_word_pattern(&query);
    Ok(count_matching_messages(
        pool,
        chat_id,
        request,
        &ts_query,
        &query,
        &whole_word_pattern,
        false,
    )
    .await?
    .0)
}

/// Scope и фильтры общие со счётчиком сообщений; regex строится из escaped текста.
pub async fn count_word_occurrences(
    pool: &PgPool,
    chat_id: i64,
    request: &MessageSearchRequest,
) -> anyhow::Result<(i64, i64)> {
    anyhow::ensure!(
        request.match_mode == MessageMatch::WholeWord,
        "word count requires whole_word mode"
    );
    let query = normalized_query(&request.query)?;
    count_matching_messages(
        pool,
        chat_id,
        request,
        &full_text_query(&query, &request.match_mode),
        &query,
        &whole_word_pattern(&query),
        true,
    )
    .await
}

async fn count_matching_messages(
    pool: &PgPool,
    chat_id: i64,
    request: &MessageSearchRequest,
    ts_query: &str,
    query: &str,
    whole_word_pattern: &str,
    count_occurrences: bool,
) -> anyhow::Result<(i64, i64)> {
    sqlx::query_as::<_, (i64, i64)>(
        r#"
        select count(*)::bigint,
               coalesce(sum(case when $23 then regexp_count(concat_ws(' ', m.text, transcript.cleaned_text), $4, 1, 'i') else 0 end), 0)::bigint
        from mcp_public.telegram_messages m
        left join mcp_public.voice_transcription_jobs transcript
          on transcript.chat_id = m.chat_id
         and transcript.message_id = m.message_id
         and transcript.status = 'sent'
        where m.chat_id = $1
          and ($3 = '' or m.text is not null or transcript.cleaned_text is not null)
          and m.deleted_by_bot_at is null
          and m.spam_marked_at is null
          and (
              m.user_id is not null
              or m.sender_chat_id is not null
              or ($19::boolean and (
                  coalesce(m.is_forwarded, false)
                  or coalesce(m.is_automatic_forward, false)
              ))
          )
          and ($19::boolean or not (
              coalesce(m.is_forwarded, false)
              or coalesce(m.is_automatic_forward, false)
          ))
          and ($5::bigint is null or m.user_id = $5)
          and ($6::timestamptz is null or m.created_at >= $6)
          and ($7::timestamptz is null or m.created_at <= $7)
          and ($8::integer is null or m.reply_to_message_id = $8)
          and ($9::boolean is null or m.has_links = $9)
          and (
              $10::boolean is null
                  or (m.has_photo or m.has_video or m.has_document or m.has_audio
                      or m.has_voice or m.has_sticker or m.has_animation
                      or m.has_video_note or m.has_live_photo) = $10
          )
          and ($11::boolean is null or m.has_photo = $11)
          and ($12::boolean is null or m.has_video = $12)
          and ($13::boolean is null or m.has_document = $13)
          and ($14::boolean is null or m.has_audio = $14)
          and ($15::boolean is null or m.has_voice = $15)
          and ($16::boolean is null or m.has_sticker = $16)
          and ($17::boolean is null or m.has_animation = $17)
          and ($24::boolean is null or m.has_video_note = $24)
          and ($25::boolean is null or m.has_live_photo = $25)
          and ($20::boolean is null or m.is_automatic_forward = $20)
          and ($21::boolean is null or (m.reply_to_message_id is not null) = $21)
          and ($22::boolean is null or m.is_forwarded = $22)
          and (
              $3 = ''
              or ($18 in ('hybrid', 'full_text', 'any_terms') and (
                   to_tsvector('russian', concat_ws(' ', m.text, transcript.cleaned_text)) @@ websearch_to_tsquery('russian', $2)
                or to_tsvector('simple', concat_ws(' ', m.text, transcript.cleaned_text)) @@ websearch_to_tsquery('simple', $2)
              ))
              or ($18 = 'hybrid' and lower($3) <% lower(concat_ws(' ', m.text, transcript.cleaned_text)))
              or ($18 = 'literal' and position(lower($3) in lower(concat_ws(' ', m.text, transcript.cleaned_text))) > 0)
              or ($18 = 'whole_word' and concat_ws(' ', m.text, transcript.cleaned_text) ~* $4)
          )
        "#,
    )
    .bind(chat_id)
    .bind(ts_query)
    .bind(query)
    .bind(whole_word_pattern)
    .bind(request.user_id)
    .bind(request.date_from)
    .bind(request.date_to)
    .bind(request.reply_to_message_id)
    .bind(request.has_links)
    .bind(request.has_media)
    .bind(request.has_photo)
    .bind(request.has_video)
    .bind(request.has_document)
    .bind(request.has_audio)
    .bind(request.has_voice)
    .bind(request.has_sticker)
    .bind(request.has_animation)
    .bind(request.match_mode.as_str())
    .bind(request.include_forwards)
    .bind(request.is_automatic_forward)
    .bind(request.has_reply)
    .bind(request.is_forwarded)
    .bind(count_occurrences)
    .bind(request.has_video_note)
    .bind(request.has_live_photo)
    .fetch_one(pool)
    .await
    .map_err(Into::into)
}

pub async fn recent_messages(
    pool: &PgPool,
    chat_id: i64,
    request: &RecentMessagesRequest,
) -> anyhow::Result<Vec<ChatMessage>> {
    let rows = sqlx::query_as::<_, MessageRow>(
        r#"
        select m.message_id, m.user_id,
               m.via_bot_id,
               coalesce(nullif(concat_ws(' ', p.first_name, p.last_name), ''), nullif(p.username, ''), 'Неизвестный пользователь') as author,
               nullif(p.username, '') as author_username,
               m.is_forwarded,
               m.forwarded_from,
               coalesce(m.text, '[медиа без текста]') as text,
               coalesce(m.has_photo, false) as has_photo,
               coalesce(m.has_video, false) as has_video,
               coalesce(m.has_document, false) as has_document,
               coalesce(m.has_audio, false) as has_audio,
               coalesce(m.has_voice, false) as has_voice,
               coalesce(m.has_sticker, false) as has_sticker,
               coalesce(m.has_animation, false) as has_animation,
               coalesce(m.has_video_note, false) as has_video_note,
               coalesce(m.has_live_photo, false) as has_live_photo,
               transcript.cleaned_text as transcription,
               m.reply_to_message_id, m.created_at, 0::real as relevance
        from mcp_public.telegram_messages m
        left join mcp_public.telegram_user_profiles p on p.telegram_user_id = m.user_id
        left join mcp_public.voice_transcription_jobs transcript
          on transcript.chat_id = m.chat_id
         and transcript.message_id = m.message_id
         and transcript.status = 'sent'
        where m.chat_id = $1
          and m.deleted_by_bot_at is null
          and m.spam_marked_at is null
          and (
              m.user_id is not null
              or m.sender_chat_id is not null
              or ($16::boolean and (
                  coalesce(m.is_forwarded, false)
                  or coalesce(m.is_automatic_forward, false)
              ))
          )
          and ($16::boolean or not (
              coalesce(m.is_forwarded, false)
              or coalesce(m.is_automatic_forward, false)
          ))
          and ($2::bigint is null or m.user_id = $2)
          and ($3::timestamptz is null or m.created_at >= $3)
          and ($4::timestamptz is null or m.created_at <= $4)
          and ($5::boolean is null or m.has_links = $5)
          and ($6::boolean is null or (m.has_photo or m.has_video or m.has_document or m.has_audio or m.has_voice or m.has_sticker or m.has_animation or m.has_video_note or m.has_live_photo) = $6)
          and ($7::boolean is null or m.has_photo = $7)
          and ($8::boolean is null or m.has_video = $8)
          and ($9::boolean is null or m.has_document = $9)
          and ($10::boolean is null or m.has_audio = $10)
          and ($11::boolean is null or m.has_voice = $11)
          and ($12::boolean is null or m.has_sticker = $12)
          and ($13::boolean is null or m.has_animation = $13)
          and ($20::boolean is null or m.has_video_note = $20)
          and ($21::boolean is null or m.has_live_photo = $21)
          and ($17::boolean is null or m.is_automatic_forward = $17)
          and ($18::boolean is null or (m.reply_to_message_id is not null) = $18)
          and ($19::boolean is null or m.is_forwarded = $19)
        order by
            case when $14 = 'oldest' then m.created_at end asc,
            case when $14 <> 'oldest' then m.created_at end desc,
            case when $14 = 'oldest' then m.message_id end asc,
            m.message_id desc
        limit $15
        "#,
    )
    .bind(chat_id)
    .bind(request.user_id)
    .bind(request.date_from)
    .bind(request.date_to)
    .bind(request.has_links)
    .bind(request.has_media)
    .bind(request.has_photo)
    .bind(request.has_video)
    .bind(request.has_document)
    .bind(request.has_audio)
    .bind(request.has_voice)
    .bind(request.has_sticker)
    .bind(request.has_animation)
    .bind(request.sort.as_str())
    .bind(request.limit.clamp(1, MAX_RESULT_LIMIT))
    .bind(request.include_forwards)
    .bind(request.is_automatic_forward)
    .bind(request.has_reply)
    .bind(request.is_forwarded)
    .bind(request.has_video_note)
    .bind(request.has_live_photo)
    .fetch_all(pool)
    .await?;
    Ok(map_rows(chat_id, rows))
}

pub async fn message_context(
    pool: &PgPool,
    chat_id: i64,
    message_id: i32,
    before: i64,
    after: i64,
) -> anyhow::Result<Vec<ChatMessage>> {
    let rows = sqlx::query_as::<_, MessageRow>(
        r#"
        select
            m.message_id,
            m.user_id,
            m.via_bot_id,
            coalesce(nullif(concat_ws(' ', p.first_name, p.last_name), ''),
                     nullif(p.username, ''),
                     'Неизвестный пользователь') as author,
            nullif(p.username, '') as author_username,
            m.is_forwarded,
            m.forwarded_from,
            coalesce(m.text, '[медиа без текста]') as text,
            coalesce(m.has_photo, false) as has_photo,
            coalesce(m.has_video, false) as has_video,
            coalesce(m.has_document, false) as has_document,
            coalesce(m.has_audio, false) as has_audio,
            coalesce(m.has_voice, false) as has_voice,
            coalesce(m.has_sticker, false) as has_sticker,
            coalesce(m.has_animation, false) as has_animation,
            coalesce(m.has_video_note, false) as has_video_note,
            coalesce(m.has_live_photo, false) as has_live_photo,
            transcript.cleaned_text as transcription,
            m.reply_to_message_id,
            m.created_at,
            0::real as relevance
        from mcp_public.telegram_messages m
        left join mcp_public.telegram_user_profiles p on p.telegram_user_id = m.user_id
        left join mcp_public.voice_transcription_jobs transcript
          on transcript.chat_id = m.chat_id
         and transcript.message_id = m.message_id
         and transcript.status = 'sent'
        where m.chat_id = $1
          and m.deleted_by_bot_at is null
          and m.spam_marked_at is null
          and m.message_id between $2 - $3 and $2 + $4
        order by m.message_id asc
        "#,
    )
    .bind(chat_id)
    .bind(message_id)
    .bind(bounded_context_window(before))
    .bind(bounded_context_window(after))
    .fetch_all(pool)
    .await?;

    Ok(map_rows(chat_id, rows))
}

pub async fn reply_thread(
    pool: &PgPool,
    chat_id: i64,
    message_id: i32,
) -> anyhow::Result<Vec<ChatMessage>> {
    let rows = sqlx::query_as::<_, MessageRow>(r#"
        with recursive ancestors as (
            select m.message_id, m.user_id, m.via_bot_id, m.text, m.reply_to_message_id, m.created_at,
                   m.is_forwarded, m.forwarded_from,
                   coalesce(m.has_photo, false) as has_photo,
                   coalesce(m.has_video, false) as has_video,
                   coalesce(m.has_document, false) as has_document,
                   coalesce(m.has_audio, false) as has_audio,
                   coalesce(m.has_voice, false) as has_voice,
                   coalesce(m.has_sticker, false) as has_sticker,
                   coalesce(m.has_animation, false) as has_animation,
                   coalesce(m.has_video_note, false) as has_video_note,
                   coalesce(m.has_live_photo, false) as has_live_photo,
                   0 as depth
            from mcp_public.telegram_messages m
            where m.chat_id = $1 and m.message_id = $2 and m.deleted_by_bot_at is null and m.spam_marked_at is null
            union all
            select parent.message_id, parent.user_id, parent.via_bot_id, parent.text, parent.reply_to_message_id,
                   parent.created_at, parent.is_forwarded, parent.forwarded_from,
                   coalesce(parent.has_photo, false), coalesce(parent.has_video, false),
                   coalesce(parent.has_document, false), coalesce(parent.has_audio, false),
                   coalesce(parent.has_voice, false), coalesce(parent.has_sticker, false),
                   coalesce(parent.has_animation, false), coalesce(parent.has_video_note, false),
                   coalesce(parent.has_live_photo, false), ancestors.depth + 1
            from mcp_public.telegram_messages parent join ancestors on ancestors.reply_to_message_id = parent.message_id
            where parent.chat_id = $1 and ancestors.depth < 5 and parent.deleted_by_bot_at is null and parent.spam_marked_at is null
        ), descendants as (
            select m.message_id, m.user_id, m.via_bot_id, m.text, m.reply_to_message_id, m.created_at,
                   m.is_forwarded, m.forwarded_from,
                   coalesce(m.has_photo, false) as has_photo,
                   coalesce(m.has_video, false) as has_video,
                   coalesce(m.has_document, false) as has_document,
                   coalesce(m.has_audio, false) as has_audio,
                   coalesce(m.has_voice, false) as has_voice,
                   coalesce(m.has_sticker, false) as has_sticker,
                   coalesce(m.has_animation, false) as has_animation,
                   coalesce(m.has_video_note, false) as has_video_note,
                   coalesce(m.has_live_photo, false) as has_live_photo,
                   0 as depth
            from mcp_public.telegram_messages m
            where m.chat_id = $1 and m.message_id = $2 and m.deleted_by_bot_at is null and m.spam_marked_at is null
            union all
            select child.message_id, child.user_id, child.via_bot_id, child.text, child.reply_to_message_id,
                   child.created_at, child.is_forwarded, child.forwarded_from,
                   coalesce(child.has_photo, false), coalesce(child.has_video, false),
                   coalesce(child.has_document, false), coalesce(child.has_audio, false),
                   coalesce(child.has_voice, false), coalesce(child.has_sticker, false),
                   coalesce(child.has_animation, false), coalesce(child.has_video_note, false),
                   coalesce(child.has_live_photo, false), descendants.depth + 1
            from descendants
            join lateral (
                select candidate.message_id, candidate.user_id, candidate.via_bot_id, candidate.text,
                       candidate.reply_to_message_id, candidate.created_at,
                       candidate.is_forwarded, candidate.forwarded_from,
                       candidate.has_photo, candidate.has_video, candidate.has_document,
                       candidate.has_audio, candidate.has_voice, candidate.has_sticker,
                       candidate.has_animation, candidate.has_video_note, candidate.has_live_photo
                from mcp_public.telegram_messages candidate
                where candidate.chat_id = $1
                  and candidate.reply_to_message_id = descendants.message_id
                  and candidate.deleted_by_bot_at is null
                  and candidate.spam_marked_at is null
                order by candidate.created_at asc, candidate.message_id asc
                limit 5
            ) child on true
            where descendants.depth < 3
        ), thread as (
            select message_id, user_id, via_bot_id, text, reply_to_message_id, created_at,
                   is_forwarded, forwarded_from, has_photo, has_video, has_document,
                   has_audio, has_voice, has_sticker, has_animation, has_video_note,
                   has_live_photo from ancestors
            union
            select message_id, user_id, via_bot_id, text, reply_to_message_id, created_at,
                   is_forwarded, forwarded_from, has_photo, has_video, has_document,
                   has_audio, has_voice, has_sticker, has_animation, has_video_note,
                   has_live_photo from descendants
        )
        select thread.message_id, thread.user_id, thread.via_bot_id, coalesce(nullif(concat_ws(' ', p.first_name, p.last_name), ''), nullif(p.username, ''), 'Неизвестный пользователь') as author,
               nullif(p.username, '') as author_username,
               thread.is_forwarded,
               thread.forwarded_from,
               coalesce(thread.text, '[медиа без текста]') as text,
               thread.has_photo,
               thread.has_video,
               thread.has_document,
               thread.has_audio,
               thread.has_voice,
               thread.has_sticker,
               thread.has_animation,
               thread.has_video_note,
               thread.has_live_photo,
               transcript.cleaned_text as transcription,
               thread.reply_to_message_id, thread.created_at, 0::real as relevance
        from thread
        left join mcp_public.telegram_user_profiles p on p.telegram_user_id = thread.user_id
        left join mcp_public.voice_transcription_jobs transcript
          on transcript.chat_id = $1
         and transcript.message_id = thread.message_id
         and transcript.status = 'sent'
        order by thread.created_at asc, thread.message_id asc
        limit 20
    "#).bind(chat_id).bind(message_id).fetch_all(pool).await?;
    Ok(map_rows(chat_id, rows))
}

pub async fn user_interactions(
    pool: &PgPool,
    chat_id: i64,
    first_user_id: i64,
    second_user_id: i64,
    limit: i64,
) -> anyhow::Result<Vec<ChatInteraction>> {
    let rows = sqlx::query_as::<_, InteractionRow>(
        r#"
        select m.message_id, m.user_id,
               m.via_bot_id,
               coalesce(nullif(concat_ws(' ', p.first_name, p.last_name), ''),
                        nullif(p.username, ''), 'Неизвестный пользователь') as author,
               nullif(p.username, '') as author_username,
               m.is_forwarded,
               m.forwarded_from,
               coalesce(m.text, '[медиа без текста]') as text,
               coalesce(m.has_photo, false) as has_photo,
               coalesce(m.has_video, false) as has_video,
               coalesce(m.has_document, false) as has_document,
               coalesce(m.has_audio, false) as has_audio,
               coalesce(m.has_voice, false) as has_voice,
               coalesce(m.has_sticker, false) as has_sticker,
               coalesce(m.has_animation, false) as has_animation,
               coalesce(m.has_video_note, false) as has_video_note,
               coalesce(m.has_live_photo, false) as has_live_photo,
               message_transcript.cleaned_text as transcription,
               m.reply_to_message_id, m.created_at,
               replied.message_id as replied_to_message_id,
               replied.user_id as replied_to_user_id,
               replied.via_bot_id as replied_to_via_bot_id,
               coalesce(nullif(concat_ws(' ', replied_profile.first_name, replied_profile.last_name), ''),
                        nullif(replied_profile.username, ''), 'Неизвестный пользователь') as replied_to_author,
               nullif(replied_profile.username, '') as replied_to_username,
               replied.is_forwarded as replied_to_is_forwarded,
               replied.forwarded_from as replied_to_forwarded_from,
               coalesce(replied.text, '[медиа без текста]') as replied_to_text,
               replied.has_photo as replied_to_has_photo,
               replied.has_video as replied_to_has_video,
               replied.has_document as replied_to_has_document,
               replied.has_audio as replied_to_has_audio,
               replied.has_voice as replied_to_has_voice,
               replied.has_sticker as replied_to_has_sticker,
               replied.has_animation as replied_to_has_animation,
               replied.has_video_note as replied_to_has_video_note,
               replied.has_live_photo as replied_to_has_live_photo,
               replied_transcript.cleaned_text as replied_to_transcription,
               replied.created_at as replied_to_created_at
        from mcp_public.telegram_messages m
        left join mcp_public.telegram_user_profiles p on p.telegram_user_id = m.user_id
        left join mcp_public.voice_transcription_jobs message_transcript
          on message_transcript.chat_id = m.chat_id
         and message_transcript.message_id = m.message_id
         and message_transcript.status = 'sent'
        left join mcp_public.telegram_messages replied
          on replied.chat_id = m.chat_id and replied.message_id = m.reply_to_message_id
        left join mcp_public.telegram_user_profiles replied_profile on replied_profile.telegram_user_id = replied.user_id
        left join mcp_public.voice_transcription_jobs replied_transcript
          on replied_transcript.chat_id = replied.chat_id
         and replied_transcript.message_id = replied.message_id
         and replied_transcript.status = 'sent'
        where m.chat_id = $1
          and m.deleted_by_bot_at is null
          and m.spam_marked_at is null
          and ((m.user_id = $2 and m.reply_to_user_id = $3)
            or (m.user_id = $3 and m.reply_to_user_id = $2))
        order by m.created_at desc, m.message_id desc
        limit $4
        "#,
    )
    .bind(chat_id)
    .bind(first_user_id)
    .bind(second_user_id)
    .bind(limit.clamp(1, MAX_RESULT_LIMIT))
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let author_name = row.author;
            let message = ChatMessage {
                source_id: source_id(row.message_id),
                message_url: message_url(chat_id, row.message_id),
                relevance: 0,
                message_id: row.message_id,
                user_id: row.user_id,
                via_bot_id: row.via_bot_id,
                author_name: author_name.clone(),
                author: author_name,
                author_url: author_url(row.author_username.as_deref()),
                is_forwarded: row.is_forwarded,
                forwarded_from: row.forwarded_from,
                text: first_chars(&row.text, MAX_MESSAGE_PREVIEW_CHARS),
                rich_message: None,
                media: media_flags([
                    Some(row.has_photo),
                    Some(row.has_video),
                    Some(row.has_document),
                    Some(row.has_audio),
                    Some(row.has_voice),
                    Some(row.has_sticker),
                    Some(row.has_animation),
                    Some(row.has_video_note),
                    Some(row.has_live_photo),
                ]),
                transcription: row
                    .transcription
                    .map(|text| first_chars(&text, MAX_MESSAGE_PREVIEW_CHARS)),
                reply_to_message_id: row.reply_to_message_id,
                created_at: row.created_at.to_rfc3339(),
            };
            let replied_to = row.replied_to_message_id.map(|message_id| {
                let author_name = row
                    .replied_to_author
                    .unwrap_or_else(|| "Неизвестный пользователь".to_string());
                ChatMessage {
                    source_id: source_id(message_id),
                    message_url: message_url(chat_id, message_id),
                    relevance: 0,
                    message_id,
                    user_id: row.replied_to_user_id,
                    via_bot_id: row.replied_to_via_bot_id,
                    author_name: author_name.clone(),
                    author: author_name,
                    author_url: author_url(row.replied_to_username.as_deref()),
                    is_forwarded: row.replied_to_is_forwarded.unwrap_or(false),
                    forwarded_from: row.replied_to_forwarded_from,
                    text: first_chars(
                        row.replied_to_text
                            .as_deref()
                            .unwrap_or("[медиа без текста]"),
                        MAX_MESSAGE_PREVIEW_CHARS,
                    ),
                    rich_message: None,
                    media: media_flags([
                        row.replied_to_has_photo,
                        row.replied_to_has_video,
                        row.replied_to_has_document,
                        row.replied_to_has_audio,
                        row.replied_to_has_voice,
                        row.replied_to_has_sticker,
                        row.replied_to_has_animation,
                        row.replied_to_has_video_note,
                        row.replied_to_has_live_photo,
                    ]),
                    transcription: row
                        .replied_to_transcription
                        .map(|text| first_chars(&text, MAX_MESSAGE_PREVIEW_CHARS)),
                    reply_to_message_id: None,
                    created_at: row
                        .replied_to_created_at
                        .map(|value| value.to_rfc3339())
                        .unwrap_or_default(),
                }
            });
            ChatInteraction {
                message,
                replied_to,
            }
        })
        .collect())
}

pub async fn user_profile(
    pool: &PgPool,
    chat_id: i64,
    telegram_user_id: i64,
) -> anyhow::Result<Option<ChatUserProfile>> {
    let mut profile = sqlx::query_as::<_, ChatUserProfile>(
        r#"
        select p.telegram_user_id, nullif(p.username, '') as username,
               coalesce(nullif(concat_ws(' ', p.first_name, p.last_name), ''), nullif(p.username, ''), 'Неизвестный пользователь') as display_name,
               null::text as author_url, nullif(p.bio, '') as bio, p.is_bot, p.is_premium, p.language_code,
               coalesce(cu.message_count, 0) as message_count, coalesce(cu.reply_count, 0) as reply_count,
               1 + (
                   select count(*)
                   from mcp_public.telegram_chat_users ranked
                   left join mcp_public.telegram_user_profiles ranked_profile
                     on ranked_profile.telegram_user_id = ranked.telegram_user_id
                   where ranked.chat_id = $1
                     and not coalesce(ranked_profile.is_bot, false)
                     and ranked.message_count > coalesce(cu.message_count, 0)
               ) as message_rank,
               coalesce(cu.link_count, 0) as link_count, coalesce(cu.media_count, 0) as media_count,
               cu.first_seen_at::text as first_seen_at, cu.last_seen_at::text as last_seen_at,
               cu.member_status, coalesce(cu.is_admin, false) as is_admin,
               member_snapshot.admin_title,
               cu.is_present
        from mcp_public.telegram_user_profiles p
        left join mcp_public.telegram_chat_users cu on cu.chat_id = $1 and cu.telegram_user_id = p.telegram_user_id
        left join mcp_public.telegram_chat_member_snapshots member_snapshot
          on member_snapshot.chat_id = $1 and member_snapshot.telegram_user_id = p.telegram_user_id
        where p.telegram_user_id = $2
          and exists (select 1 from mcp_public.telegram_messages m where m.chat_id = $1 and m.user_id = p.telegram_user_id)
        "#,
    )
    .bind(chat_id)
    .bind(telegram_user_id)
    .fetch_optional(pool)
    .await?;
    if let Some(profile) = profile.as_mut() {
        profile.author_url = author_url(profile.username.as_deref());
    }
    Ok(profile)
}

fn full_text_query(query: &str, mode: &MessageMatch) -> String {
    if matches!(mode, MessageMatch::AnyTerms) {
        query
            .split_whitespace()
            .map(|term| term.to_owned())
            .collect::<Vec<_>>()
            .join(" OR ")
    } else {
        query.to_owned()
    }
}

fn whole_word_pattern(query: &str) -> String {
    format!(
        r"(?i)(?<![[:alnum:]_]){}(?![[:alnum:]_])",
        regex_escape(query)
    )
}

fn page_metadata(total_count: i64, offset: i64, message_count: usize) -> (bool, Option<i64>, bool) {
    let offset = offset.clamp(0, MAX_SEARCH_OFFSET);
    let page_end = offset + message_count as i64;
    let has_more = total_count > page_end;
    let scan_limit_reached = has_more && page_end > MAX_SEARCH_OFFSET;
    let next_offset = (has_more && page_end <= MAX_SEARCH_OFFSET).then_some(page_end);
    (has_more, next_offset, scan_limit_reached)
}

fn regex_escape(value: &str) -> String {
    value
        .chars()
        .flat_map(|character| {
            if r"\.^$|()[]{}*+?".contains(character) {
                vec!['\\', character]
            } else {
                vec![character]
            }
        })
        .collect()
}

fn map_search_page_rows(chat_id: i64, rows: Vec<SearchPageRow>) -> (i64, Vec<ChatMessage>) {
    let total_count = rows.first().map_or(0, |row| row.total_count);
    let messages = rows
        .into_iter()
        .filter_map(|row| {
            let author_name = row.author?;
            Some(ChatMessage {
                source_id: source_id(row.message_id?),
                message_url: message_url(chat_id, row.message_id?),
                relevance: (row.relevance? * 1000.0).round() as i32,
                message_id: row.message_id?,
                user_id: row.user_id,
                via_bot_id: row.via_bot_id,
                author_name: author_name.clone(),
                author: author_name,
                author_url: author_url(row.author_username.as_deref()),
                is_forwarded: row.is_forwarded.unwrap_or(false),
                forwarded_from: row.forwarded_from,
                text: first_chars(
                    row.text.as_deref().unwrap_or("[медиа без текста]"),
                    MAX_MESSAGE_PREVIEW_CHARS,
                ),
                rich_message: None,
                media: media_flags([
                    row.has_photo,
                    row.has_video,
                    row.has_document,
                    row.has_audio,
                    row.has_voice,
                    row.has_sticker,
                    row.has_animation,
                    row.has_video_note,
                    row.has_live_photo,
                ]),
                transcription: row
                    .transcription
                    .map(|text| first_chars(&text, MAX_MESSAGE_PREVIEW_CHARS)),
                reply_to_message_id: row.reply_to_message_id,
                created_at: row.created_at?.to_rfc3339(),
            })
        })
        .collect();
    (total_count, messages)
}

fn map_rows(chat_id: i64, rows: Vec<MessageRow>) -> Vec<ChatMessage> {
    rows.into_iter()
        .map(|row| {
            let author_name = row.author;
            ChatMessage {
                source_id: source_id(row.message_id),
                message_url: message_url(chat_id, row.message_id),
                relevance: (row.relevance * 1000.0).round() as i32,
                message_id: row.message_id,
                user_id: row.user_id,
                via_bot_id: row.via_bot_id,
                author_name: author_name.clone(),
                author: author_name,
                author_url: author_url(row.author_username.as_deref()),
                is_forwarded: row.is_forwarded,
                forwarded_from: row.forwarded_from,
                text: first_chars(&row.text, MAX_MESSAGE_PREVIEW_CHARS),
                rich_message: None,
                media: media_flags([
                    Some(row.has_photo),
                    Some(row.has_video),
                    Some(row.has_document),
                    Some(row.has_audio),
                    Some(row.has_voice),
                    Some(row.has_sticker),
                    Some(row.has_animation),
                    Some(row.has_video_note),
                    Some(row.has_live_photo),
                ]),
                transcription: row
                    .transcription
                    .map(|text| first_chars(&text, MAX_MESSAGE_PREVIEW_CHARS)),
                reply_to_message_id: row.reply_to_message_id,
                created_at: row.created_at.to_rfc3339(),
            }
        })
        .collect()
}

pub fn source_id(message_id: i32) -> String {
    format!("chat:{message_id}")
}

fn media_flags(
    [
        photo,
        video,
        document,
        audio,
        voice,
        sticker,
        animation,
        video_note,
        live_photo,
    ]: [Option<bool>; 9],
) -> ChatMediaFlags {
    ChatMediaFlags {
        photo: photo.unwrap_or(false),
        video: video.unwrap_or(false),
        document: document.unwrap_or(false),
        audio: audio.unwrap_or(false),
        voice: voice.unwrap_or(false),
        sticker: sticker.unwrap_or(false),
        animation: animation.unwrap_or(false),
        video_note: video_note.unwrap_or(false),
        live_photo: live_photo.unwrap_or(false),
    }
}

pub fn message_url(chat_id: i64, message_id: i32) -> Option<String> {
    let internal_id = chat_id.to_string().strip_prefix("-100")?.to_string();
    Some(format!("https://t.me/c/{internal_id}/{message_id}"))
}

fn author_url(username: Option<&str>) -> Option<String> {
    let username = username?.trim();
    let valid = (5..=32).contains(&username.len())
        && username
            .bytes()
            .all(|character| character.is_ascii_alphanumeric() || character == b'_');
    valid.then(|| format!("https://t.me/{username}"))
}

fn normalized_query(query: &str) -> anyhow::Result<String> {
    let query = query.split_whitespace().collect::<Vec<_>>().join(" ");
    if query.is_empty() {
        anyhow::bail!("message search query must not be empty");
    }
    Ok(first_chars(&query, MAX_QUERY_CHARS))
}

fn first_chars(text: &str, limit: usize) -> String {
    let mut chars = text.chars();
    let truncated: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        let visible_limit = limit.saturating_sub(1);
        let visible: String = truncated.chars().take(visible_limit).collect();
        format!("{visible}…")
    } else {
        truncated
    }
}

#[cfg(test)]
mod transcription_preview_tests {
    use super::{MAX_MESSAGE_PREVIEW_CHARS, first_chars};

    #[test]
    fn transcription_preview_caps_unicode_and_marks_truncation() {
        let text = format!("{}конец", "я".repeat(MAX_MESSAGE_PREVIEW_CHARS));
        let preview = first_chars(&text, MAX_MESSAGE_PREVIEW_CHARS);

        assert_eq!(preview.chars().count(), MAX_MESSAGE_PREVIEW_CHARS);
        assert!(preview.ends_with('…'));
        assert!(!preview.contains("конец"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_context_window_clamps_negative_and_extreme_values() {
        for (input, expected) in [
            (i64::MIN, 0),
            (-1, 0),
            (0, 0),
            (1, 1),
            (MAX_CONTEXT_MESSAGES, MAX_CONTEXT_MESSAGES as i32),
            (MAX_CONTEXT_MESSAGES + 1, MAX_CONTEXT_MESSAGES as i32),
            (i64::MAX, MAX_CONTEXT_MESSAGES as i32),
        ] {
            assert_eq!(bounded_context_window(input), expected);
        }
    }

    #[test]
    fn message_url_accepts_supergroup_id() {
        assert_eq!(
            message_url(-1001932061163, 42).as_deref(),
            Some("https://t.me/c/1932061163/42")
        );
    }

    #[test]
    fn message_url_rejects_non_supergroup_id() {
        assert_eq!(message_url(-12345, 42), None);
    }

    #[test]
    fn author_url_accepts_telegram_username() {
        assert_eq!(
            author_url(Some("pasha_3060")),
            Some("https://t.me/pasha_3060".to_string())
        );
    }

    #[test]
    fn author_url_rejects_unsafe_username() {
        assert_eq!(author_url(Some("pasha/3060")), None);
    }

    #[test]
    fn normalizes_and_limits_query() {
        assert_eq!(normalized_query("  Rust   MCP ").unwrap(), "Rust MCP");
        assert!(normalized_query(&"x ".repeat(400)).unwrap().chars().count() <= MAX_QUERY_CHARS);
    }

    #[test]
    fn rejects_empty_query() {
        assert!(normalized_query(" \n ").is_err());
    }

    #[test]
    fn any_terms_builds_or_query_for_alternatives() {
        assert_eq!(
            full_text_query("броня защита", &MessageMatch::AnyTerms),
            "броня OR защита"
        );
        assert_eq!(
            full_text_query("броня защита", &MessageMatch::FullText),
            "броня защита"
        );
    }

    #[test]
    fn whole_word_pattern_escapes_regex_metacharacters() {
        let pattern = whole_word_pattern("Rust 1.85");
        assert!(pattern.contains(r"Rust 1\.85"));
        assert!(pattern.starts_with(r"(?i)(?<![[:alnum:]_])"));
    }

    #[test]
    fn page_metadata_preserves_empty_page_count_and_scan_ceiling() {
        assert_eq!(page_metadata(3, 3, 0), (false, None, false));
        assert_eq!(page_metadata(4, 4, 0), (false, None, false));
        assert_eq!(
            page_metadata(10_001, 9_950, 50),
            (true, Some(10_000), false)
        );
        assert_eq!(page_metadata(10_002, 10_000, 1), (true, None, true));
        assert_eq!(page_metadata(3, 0, 1), (true, Some(1), false));
    }

    #[test]
    fn chat_read_mapping_keeps_author_page_and_transcript_fields() {
        let created_at = Utc::now();
        assert_eq!(page_metadata(3, 3, 0), (false, None, false));
        assert_eq!(page_metadata(10_000, 10_000, 0), (false, None, false));
        assert_eq!(
            page_metadata(10_001, 10_000, 0),
            (true, Some(10_000), false)
        );
        assert_eq!(page_metadata(10_001, 10_000, 1), (false, None, false));
        assert_eq!(page_metadata(10_002, 10_000, 1), (true, None, true));
        let (total_count, messages) = map_search_page_rows(
            -1001932061163,
            vec![SearchPageRow {
                message_id: Some(42),
                user_id: Some(7),
                via_bot_id: Some(99),
                author: Some("Voice sender".to_owned()),
                author_username: None,
                is_forwarded: Some(false),
                forwarded_from: None,
                text: None,
                has_photo: Some(false),
                has_video: Some(false),
                has_document: Some(false),
                has_audio: Some(false),
                has_voice: Some(false),
                has_sticker: Some(false),
                has_animation: Some(false),
                has_video_note: Some(false),
                has_live_photo: Some(false),
                transcription: Some("распознанная речь".to_owned()),
                reply_to_message_id: None,
                created_at: Some(created_at),
                relevance: Some(0.42),
                total_count: 1,
            }],
        );

        assert_eq!(total_count, 1);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].message_id, 42);
        assert_eq!(messages[0].user_id, Some(7));
        assert_eq!(messages[0].via_bot_id, Some(99));
        assert_eq!(messages[0].relevance, 420);
        assert_eq!(messages[0].text, "[медиа без текста]");
        assert_eq!(
            messages[0].transcription.as_deref(),
            Some("распознанная речь")
        );

        let recent = map_rows(
            -1001932061163,
            vec![MessageRow {
                message_id: 43,
                user_id: Some(8),
                via_bot_id: Some(100),
                author: "User".to_owned(),
                author_username: None,
                is_forwarded: false,
                forwarded_from: None,
                text: "via bot".to_owned(),
                has_photo: false,
                has_video: false,
                has_document: false,
                has_audio: false,
                has_voice: false,
                has_sticker: false,
                has_animation: false,
                has_video_note: false,
                has_live_photo: false,
                transcription: None,
                reply_to_message_id: None,
                created_at,
                relevance: 0.75,
            }],
        );
        assert_eq!(recent[0].user_id, Some(8));
        assert_eq!(recent[0].via_bot_id, Some(100));
        assert_eq!(recent[0].relevance, 750);
    }
}
