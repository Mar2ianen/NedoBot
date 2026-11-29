-- Keep file identifiers behind the private boundary while exposing bounded
-- retrieval for the common Bot API file-bearing message types.
create or replace view mcp_private.telegram_media as
with scoped_messages as not materialized (
    select m.*
    from public.telegram_messages m
    where m.chat_id = (
        select scope.discussion_chat_id
        from mcp_private.instance_scope scope
        where scope.scope_key = true
    )
      and m.deleted_by_bot_at is null
      and m.spam_marked_at is null
),
poll_media_payloads as not materialized (
    select m.chat_id,
           m.message_id,
           'poll'::text as media_prefix,
           m.raw_json #> '{poll,media}' as payload
    from scoped_messages m
    where jsonb_typeof(m.raw_json #> '{poll,media}') = 'object'

    union all

    select m.chat_id,
           m.message_id,
           'poll_option_' || (option.ordinality - 1)::text,
           option.value -> 'media'
    from scoped_messages m
    cross join lateral jsonb_array_elements(case
        when jsonb_typeof(m.raw_json #> '{poll,options}') = 'array'
        then m.raw_json #> '{poll,options}'
        else '[]'::jsonb
    end) with ordinality as option(value, ordinality)
    where jsonb_typeof(option.value -> 'media') = 'object'
),
media_files as (
    select m.chat_id,
           m.message_id,
           'photo'::text as media_kind,
           photo.value ->> 'file_id' as file_id,
           case
               when (photo.value ->> 'file_size') ~ '^[0-9]{1,18}$'
                   then (photo.value ->> 'file_size')::bigint
               else null
           end as file_size,
           null::text as file_name,
           'image/jpeg'::text as mime_type
    from scoped_messages m
    cross join lateral (
        select item.value
        from jsonb_array_elements(
            case when jsonb_typeof(m.raw_json -> 'photo') = 'array'
                 then m.raw_json -> 'photo' else '[]'::jsonb end
        ) with ordinality as item(value, ordinality)
        order by item.ordinality desc
        limit 1
    ) as photo
    where m.has_photo

    union all

    select m.chat_id, m.message_id, 'document'::text,
           m.raw_json #>> '{document,file_id}',
           case when (m.raw_json #>> '{document,file_size}') ~ '^[0-9]{1,18}$'
                then (m.raw_json #>> '{document,file_size}')::bigint end,
           nullif(m.raw_json #>> '{document,file_name}', ''),
           nullif(m.raw_json #>> '{document,mime_type}', '')
    from scoped_messages m
    where m.has_document

    union all

    select m.chat_id, m.message_id, 'video'::text,
           m.raw_json #>> '{video,file_id}',
           case when (m.raw_json #>> '{video,file_size}') ~ '^[0-9]{1,18}$'
                then (m.raw_json #>> '{video,file_size}')::bigint end,
           nullif(m.raw_json #>> '{video,file_name}', ''),
           coalesce(nullif(m.raw_json #>> '{video,mime_type}', ''), 'video/mp4')
    from scoped_messages m
    where m.has_video

    union all

    select m.chat_id, m.message_id, 'audio'::text,
           m.raw_json #>> '{audio,file_id}',
           case when (m.raw_json #>> '{audio,file_size}') ~ '^[0-9]{1,18}$'
                then (m.raw_json #>> '{audio,file_size}')::bigint end,
           nullif(m.raw_json #>> '{audio,file_name}', ''),
           coalesce(nullif(m.raw_json #>> '{audio,mime_type}', ''), 'audio/mpeg')
    from scoped_messages m
    where m.has_audio

    union all

    select m.chat_id, m.message_id, 'voice'::text,
           m.raw_json #>> '{voice,file_id}',
           case when (m.raw_json #>> '{voice,file_size}') ~ '^[0-9]{1,18}$'
                then (m.raw_json #>> '{voice,file_size}')::bigint end,
           null::text,
           coalesce(nullif(m.raw_json #>> '{voice,mime_type}', ''), 'audio/ogg')
    from scoped_messages m
    where m.has_voice

    union all

    select m.chat_id, m.message_id, 'animation'::text,
           m.raw_json #>> '{animation,file_id}',
           case when (m.raw_json #>> '{animation,file_size}') ~ '^[0-9]{1,18}$'
                then (m.raw_json #>> '{animation,file_size}')::bigint end,
           nullif(m.raw_json #>> '{animation,file_name}', ''),
           coalesce(nullif(m.raw_json #>> '{animation,mime_type}', ''), 'video/mp4')
    from scoped_messages m
    where m.has_animation

    union all

    select m.chat_id, m.message_id, 'video_note'::text,
           m.raw_json #>> '{video_note,file_id}',
           case when (m.raw_json #>> '{video_note,file_size}') ~ '^[0-9]{1,18}$'
                then (m.raw_json #>> '{video_note,file_size}')::bigint end,
           null::text,
           'video/mp4'::text
    from scoped_messages m
    where jsonb_typeof(m.raw_json -> 'video_note') = 'object'

    union all

    select m.chat_id, m.message_id, 'live_photo'::text,
           m.raw_json #>> '{live_photo,file_id}',
           case when (m.raw_json #>> '{live_photo,file_size}') ~ '^[0-9]{1,18}$'
                then (m.raw_json #>> '{live_photo,file_size}')::bigint end,
           null::text,
           coalesce(nullif(m.raw_json #>> '{live_photo,mime_type}', ''), 'video/mp4')
    from scoped_messages m
    where jsonb_typeof(m.raw_json -> 'live_photo') = 'object'

    union all

    select m.chat_id, m.message_id, 'live_photo_photo'::text,
           photo.value ->> 'file_id',
           case when (photo.value ->> 'file_size') ~ '^[0-9]{1,18}$'
                then (photo.value ->> 'file_size')::bigint end,
           null::text,
           'image/jpeg'::text
    from scoped_messages m
    cross join lateral (
        select item.value
        from jsonb_array_elements(
            case when jsonb_typeof(m.raw_json #> '{live_photo,photo}') = 'array'
                 then m.raw_json #> '{live_photo,photo}' else '[]'::jsonb end
        ) with ordinality as item(value, ordinality)
        order by item.ordinality desc
        limit 1
    ) as photo
    where jsonb_typeof(m.raw_json -> 'live_photo') = 'object'

    union all

    select m.chat_id, m.message_id, 'sticker'::text,
           m.raw_json #>> '{sticker,file_id}',
           case when (m.raw_json #>> '{sticker,file_size}') ~ '^[0-9]{1,18}$'
                then (m.raw_json #>> '{sticker,file_size}')::bigint end,
           null::text,
           case
               when m.raw_json #>> '{sticker,is_video}' = 'true' then 'video/webm'
               when m.raw_json #>> '{sticker,is_animated}' = 'true' then 'application/x-tgsticker'
               else 'image/webp'
           end
    from scoped_messages m
    where m.has_sticker

    union all

    select payload.chat_id,
           payload.message_id,
           payload.media_prefix || '_photo',
           photo.value ->> 'file_id',
           case when (photo.value ->> 'file_size') ~ '^[0-9]{1,18}$'
                then (photo.value ->> 'file_size')::bigint end,
           null::text,
           'image/jpeg'::text
    from poll_media_payloads payload
    cross join lateral (
        select item.value
        from jsonb_array_elements(case
            when jsonb_typeof(payload.payload -> 'photo') = 'array'
            then payload.payload -> 'photo'
            else '[]'::jsonb
        end) with ordinality as item(value, ordinality)
        order by item.ordinality desc
        limit 1
    ) photo
    where jsonb_typeof(payload.payload -> 'photo') = 'array'

    union all

    select payload.chat_id,
           payload.message_id,
           payload.media_prefix || '_' || file.kind,
           file.value ->> 'file_id',
           case when (file.value ->> 'file_size') ~ '^[0-9]{1,18}$'
                then (file.value ->> 'file_size')::bigint end,
           nullif(file.value ->> 'file_name', ''),
           coalesce(
               nullif(file.value ->> 'mime_type', ''),
               case file.kind
                   when 'video' then 'video/mp4'
                   when 'audio' then 'audio/mpeg'
                   when 'animation' then 'video/mp4'
                   when 'sticker' then case
                       when file.value ->> 'is_video' = 'true' then 'video/webm'
                       when file.value ->> 'is_animated' = 'true' then 'application/x-tgsticker'
                       else 'image/webp'
                   end
                   else 'application/octet-stream'
               end
           )
    from poll_media_payloads payload
    cross join lateral (values
        ('animation'::text, payload.payload -> 'animation'),
        ('audio'::text, payload.payload -> 'audio'),
        ('document'::text, payload.payload -> 'document'),
        ('sticker'::text, payload.payload -> 'sticker'),
        ('video'::text, payload.payload -> 'video')
    ) as file(kind, value)
    where jsonb_typeof(file.value) = 'object'

    union all

    select payload.chat_id,
           payload.message_id,
           payload.media_prefix || '_live_photo',
           live.value ->> 'file_id',
           case when (live.value ->> 'file_size') ~ '^[0-9]{1,18}$'
                then (live.value ->> 'file_size')::bigint end,
           null::text,
           coalesce(nullif(live.value ->> 'mime_type', ''), 'video/mp4')
    from poll_media_payloads payload
    cross join lateral (select payload.payload -> 'live_photo' as value) live
    where jsonb_typeof(live.value) = 'object'

    union all

    select payload.chat_id,
           payload.message_id,
           payload.media_prefix || '_live_photo_photo',
           photo.value ->> 'file_id',
           case when (photo.value ->> 'file_size') ~ '^[0-9]{1,18}$'
                then (photo.value ->> 'file_size')::bigint end,
           null::text,
           'image/jpeg'::text
    from poll_media_payloads payload
    cross join lateral (
        select item.value
        from jsonb_array_elements(case
            when jsonb_typeof(payload.payload #> '{live_photo,photo}') = 'array'
            then payload.payload #> '{live_photo,photo}'
            else '[]'::jsonb
        end) with ordinality as item(value, ordinality)
        order by item.ordinality desc
        limit 1
    ) photo
    where jsonb_typeof(payload.payload #> '{live_photo,photo}') = 'array'
)
select media_files.chat_id,
       media_files.message_id,
       media_files.media_kind,
       media_files.file_id,
       media_files.file_size,
       media_files.file_name,
       media_files.mime_type,
       scoped_messages.raw_json ->> 'media_group_id' as media_group_id
from media_files
join scoped_messages using (chat_id, message_id)
where nullif(btrim(media_files.file_id), '') is not null;

revoke all on mcp_private.telegram_media from public;

do $$
begin
    if exists (select 1 from pg_roles where rolname = 'nedobot_mcp_ro') then
        execute 'grant usage on schema mcp_private to nedobot_mcp_ro';
        execute 'grant select on mcp_private.telegram_media to nedobot_mcp_ro';
    end if;
end $$;
