-- Expose safe poll text and aggregate state without poll IDs, quiz answers,
-- option contributor identities, private JSON, or poll media file references.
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
       ), '[]'::jsonb) as telegram_caption_entities,
       case when jsonb_typeof(m.raw_json -> 'poll') = 'object'
            then m.raw_json #>> '{poll,question}' end as telegram_poll_question,
       case when jsonb_typeof(m.raw_json -> 'poll') = 'object'
            then m.raw_json #>> '{poll,type}' end as telegram_poll_type,
       case when jsonb_typeof(m.raw_json -> 'poll') = 'object'
              and coalesce(m.raw_json #>> '{poll,total_voter_count}', m.raw_json #>> '{poll,total_voters}', '') ~ '^[0-9]+$'
            then coalesce(m.raw_json #>> '{poll,total_voter_count}', m.raw_json #>> '{poll,total_voters}')::bigint end as telegram_poll_total_voter_count,
       case when jsonb_typeof(m.raw_json -> 'poll') = 'object'
              and coalesce(m.raw_json #>> '{poll,is_closed}', m.raw_json #>> '{poll,closed}') in ('true', 'false')
            then coalesce(m.raw_json #>> '{poll,is_closed}', m.raw_json #>> '{poll,closed}')::boolean end as telegram_poll_is_closed,
       case when jsonb_typeof(m.raw_json -> 'poll') = 'object'
              and m.raw_json #>> '{poll,is_anonymous}' in ('true', 'false')
            then (m.raw_json #>> '{poll,is_anonymous}')::boolean end as telegram_poll_is_anonymous,
       case when jsonb_typeof(m.raw_json -> 'poll') = 'object'
              and m.raw_json #>> '{poll,allows_multiple_answers}' in ('true', 'false')
            then (m.raw_json #>> '{poll,allows_multiple_answers}')::boolean end as telegram_poll_allows_multiple_answers,
       case when jsonb_typeof(m.raw_json -> 'poll') = 'object'
            then coalesce((m.raw_json #>> '{poll,allows_revoting}') = 'true', false) end as telegram_poll_allows_revoting,
       case when jsonb_typeof(m.raw_json -> 'poll') = 'object'
            then coalesce((m.raw_json #>> '{poll,members_only}') = 'true', false) end as telegram_poll_members_only,
       case when jsonb_typeof(m.raw_json -> 'poll') = 'object'
            then coalesce(jsonb_typeof(m.raw_json #> '{poll,media}') = 'object', false)
              or coalesce(jsonb_typeof(m.raw_json #> '{poll,explanation_media}') = 'object', false)
              or exists (
                  select 1
                  from jsonb_array_elements(case
                      when jsonb_typeof(m.raw_json #> '{poll,options}') = 'array'
                      then m.raw_json #> '{poll,options}'
                      else '[]'::jsonb
                  end) as poll_option(value)
                  where jsonb_typeof(poll_option.value -> 'media') = 'object'
              ) end as telegram_poll_has_media,
       case when jsonb_typeof(m.raw_json -> 'poll') = 'object'
            then coalesce((
                select jsonb_agg(jsonb_strip_nulls(jsonb_build_object(
                    'type', entity.value ->> 'type',
                    'offset', entity.value -> 'offset',
                    'length', entity.value -> 'length',
                    'custom_emoji_id', entity.value -> 'custom_emoji_id'
                )) order by entity.ordinality)
                from jsonb_array_elements(case
                    when jsonb_typeof(m.raw_json #> '{poll,question_entities}') = 'array'
                    then m.raw_json #> '{poll,question_entities}'
                    else '[]'::jsonb
                end) with ordinality as entity(value, ordinality)
                where entity.value ->> 'type' = 'custom_emoji'
                  and entity.value ->> 'custom_emoji_id' is not null
            ), '[]'::jsonb) end as telegram_poll_question_entities,
       case when jsonb_typeof(m.raw_json -> 'poll') = 'object'
            then m.raw_json #>> '{poll,description}' end as telegram_poll_description,
       case when jsonb_typeof(m.raw_json -> 'poll') = 'object'
            then coalesce((
                select jsonb_agg(jsonb_strip_nulls(jsonb_build_object(
                    'type', entity.value ->> 'type',
                    'offset', entity.value -> 'offset',
                    'length', entity.value -> 'length',
                    'custom_emoji_id', entity.value -> 'custom_emoji_id'
                )) order by entity.ordinality)
                from jsonb_array_elements(case
                    when jsonb_typeof(m.raw_json #> '{poll,description_entities}') = 'array'
                    then m.raw_json #> '{poll,description_entities}'
                    else '[]'::jsonb
                end) with ordinality as entity(value, ordinality)
                where entity.value ->> 'type' = 'custom_emoji'
                  and entity.value ->> 'custom_emoji_id' is not null
            ), '[]'::jsonb) end as telegram_poll_description_entities
from public.telegram_messages m
cross join mcp_private.instance_scope scope
where m.chat_id = scope.discussion_chat_id;

create or replace view mcp_public.telegram_poll_options as
select m.chat_id,
       m.message_id,
       (option.ordinality - 1)::integer as option_index,
       coalesce(option.value ->> 'text', option.value ->> 'option') as option_text,
       case
           when coalesce(option.value ->> 'voter_count', option.value ->> 'voters', '') ~ '^[0-9]+$'
           then coalesce(option.value ->> 'voter_count', option.value ->> 'voters')::bigint
       end as voter_count,
       coalesce((
           select jsonb_agg(jsonb_strip_nulls(jsonb_build_object(
               'type', entity.value ->> 'type',
               'offset', entity.value -> 'offset',
               'length', entity.value -> 'length',
               'custom_emoji_id', entity.value -> 'custom_emoji_id'
           )) order by entity.ordinality)
           from jsonb_array_elements(case
               when jsonb_typeof(option.value -> 'text_entities') = 'array'
               then option.value -> 'text_entities'
               else '[]'::jsonb
           end) with ordinality as entity(value, ordinality)
           where entity.value ->> 'type' = 'custom_emoji'
             and entity.value ->> 'custom_emoji_id' is not null
       ), '[]'::jsonb) as option_text_entities
from public.telegram_messages m
cross join mcp_private.instance_scope scope
cross join lateral jsonb_array_elements(case
    when jsonb_typeof(m.raw_json #> '{poll,options}') = 'array'
    then m.raw_json #> '{poll,options}'
    when jsonb_typeof(m.raw_json #> '{poll,answers}') = 'array'
    then m.raw_json #> '{poll,answers}'
    else '[]'::jsonb
end) with ordinality as option(value, ordinality)
where m.chat_id = scope.discussion_chat_id
  and jsonb_typeof(m.raw_json -> 'poll') = 'object';

do $$
begin
    if exists (select 1 from pg_roles where rolname = 'nedobot_mcp_ro') then
        grant select on mcp_public.telegram_messages to nedobot_mcp_ro;
        grant select on mcp_public.telegram_poll_options to nedobot_mcp_ro;
    end if;
end
$$;
