-- Keep media resolution on an exact message key. The public media view is a
-- union over message rows; allowing the planner to decorrelate a lateral view
-- lookup can expand that union across the whole transcript for every request.
create or replace function mcp_private.telegram_media_for_message(
    requested_chat_id bigint,
    requested_message_id integer
)
returns table (
    message_id integer,
    media_kind text,
    file_id text,
    file_size bigint,
    file_name text,
    mime_type text
)
language plpgsql
stable
security invoker
set search_path = pg_catalog, mcp_private
as $$
begin
    return query
    select media.message_id,
           media.media_kind,
           media.file_id,
           media.file_size,
           media.file_name,
           media.mime_type
    from mcp_private.telegram_media media
    where media.chat_id = requested_chat_id
      and media.message_id = requested_message_id;
end;
$$;

revoke all on function mcp_private.telegram_media_for_message(bigint, integer) from public;

do $$
begin
    if exists (select 1 from pg_roles where rolname = 'nedobot_mcp_ro') then
        execute 'grant usage on schema mcp_private to nedobot_mcp_ro';
        execute 'grant execute on function mcp_private.telegram_media_for_message(bigint, integer) to nedobot_mcp_ro';
    end if;
end $$;
