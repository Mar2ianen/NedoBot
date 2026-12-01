-- Publish only the reviewed media-kind booleans. Raw Telegram JSON remains
-- private; the flags make `has_media` and typed filters match file retrieval.
create or replace view mcp_public.telegram_messages as
select m.id, m.chat_id, m.message_id, m.user_id, m.source_channel_id, m.source_message_id,
       m.is_automatic_forward, m.text, m.reply_to_message_id, m.reply_to_user_id,
       m.sender_chat_id, m.via_bot_id, m.has_photo, m.has_video, m.has_document, m.has_audio,
       m.has_voice, m.has_sticker, m.has_animation, m.has_links, m.created_at, m.updated_at,
       m.edited_at, m.edit_count, m.deleted_by_bot_at, m.deleted_by_bot_reason,
       m.deleted_by_bot_actor_id, m.spam_marked_at, m.spam_reason, m.spam_source,
       m.spam_marked_by_user_id, m.spam_type, m.is_forwarded,
       nullif(coalesce(
           nullif(m.raw_json #>> '{forward_origin,sender_user,username}', ''),
           nullif(concat_ws(' ',
               m.raw_json #>> '{forward_origin,sender_user,first_name}',
               m.raw_json #>> '{forward_origin,sender_user,last_name}'
           ), ''),
           nullif(m.raw_json #>> '{forward_origin,sender_chat,username}', ''),
           nullif(m.raw_json #>> '{forward_origin,sender_chat,title}', ''),
           nullif(m.raw_json #>> '{forward_origin,chat,username}', ''),
           nullif(m.raw_json #>> '{forward_origin,chat,title}', ''),
           nullif(m.raw_json ->> 'forwarded_from', ''),
           nullif(m.raw_json ->> 'forwarded_from_id', '')
       ), '') as forwarded_from,
       coalesce(jsonb_typeof(m.raw_json -> 'video_note') = 'object', false) as has_video_note,
       coalesce(jsonb_typeof(m.raw_json -> 'live_photo') = 'object', false) as has_live_photo
from public.telegram_messages m
cross join mcp_private.instance_scope scope
where m.chat_id = scope.discussion_chat_id;
