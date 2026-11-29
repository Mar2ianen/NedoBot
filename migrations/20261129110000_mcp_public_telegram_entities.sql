-- Expose only formatting/entity positions and custom emoji IDs for ordinary
-- text and captions. Keep text and caption arrays separate: the MCP JSON cell
-- limit applies per column. URLs, mentioned-user objects, and raw Telegram JSON
-- stay private. RichMessage offsets are omitted because flattening changes
-- their coordinate space.
drop view mcp_public.telegram_messages;

create view mcp_public.telegram_messages as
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
       coalesce(jsonb_typeof(m.raw_json -> 'live_photo') = 'object', false) as has_live_photo,
       coalesce((
           select jsonb_agg(
               jsonb_strip_nulls(jsonb_build_object(
                   'type', entity ->> 'type',
                   'offset', entity -> 'offset',
                   'length', entity -> 'length',
                   'custom_emoji_id', case
                       when entity ->> 'type' = 'custom_emoji'
                       then entity -> 'custom_emoji_id'
                   end
               )) order by ordinality
           )
           from jsonb_array_elements(case
               when jsonb_typeof(m.raw_json -> 'entities') = 'array'
               then m.raw_json -> 'entities'
               else '[]'::jsonb
           end) with ordinality as text_entities(entity, ordinality)
           where jsonb_typeof(m.raw_json -> 'rich_message') is distinct from 'object'
             and jsonb_typeof(entity) = 'object'
             and entity ->> 'type' is not null
       ), '[]'::jsonb) as telegram_text_entities,
       coalesce((
           select jsonb_agg(
               jsonb_strip_nulls(jsonb_build_object(
                   'type', entity ->> 'type',
                   'offset', entity -> 'offset',
                   'length', entity -> 'length',
                   'custom_emoji_id', case
                       when entity ->> 'type' = 'custom_emoji'
                       then entity -> 'custom_emoji_id'
                   end
               )) order by ordinality
           )
           from jsonb_array_elements(case
               when jsonb_typeof(m.raw_json -> 'caption_entities') = 'array'
               then m.raw_json -> 'caption_entities'
               else '[]'::jsonb
           end) with ordinality as caption_entities(entity, ordinality)
           where jsonb_typeof(m.raw_json -> 'rich_message') is distinct from 'object'
             and jsonb_typeof(entity) = 'object'
             and entity ->> 'type' is not null
       ), '[]'::jsonb) as telegram_caption_entities
from public.telegram_messages m
cross join mcp_private.instance_scope scope
where m.chat_id = scope.discussion_chat_id;

do $$
begin
    if exists (select 1 from pg_roles where rolname = 'nedobot_mcp_ro') then
        grant select on mcp_public.telegram_messages to nedobot_mcp_ro;
    end if;
end
$$;
