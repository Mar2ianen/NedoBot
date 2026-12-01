-- Resolve album members without expanding every media union for every request.
create index if not exists telegram_messages_mcp_media_group_idx
    on public.telegram_messages (chat_id, (raw_json ->> 'media_group_id'), message_id)
    where raw_json ->> 'media_group_id' is not null
      and deleted_by_bot_at is null
      and spam_marked_at is null;

create or replace view mcp_private.telegram_media_group_members as
select message.chat_id,
       message.message_id,
       message.raw_json ->> 'media_group_id' as media_group_id
from public.telegram_messages message
cross join mcp_private.instance_scope scope
where message.chat_id = scope.discussion_chat_id
  and message.deleted_by_bot_at is null
  and message.spam_marked_at is null
  and message.raw_json ->> 'media_group_id' is not null;

revoke all on mcp_private.telegram_media_group_members from public;

do $$
begin
    if exists (select 1 from pg_roles where rolname = 'nedobot_mcp_ro') then
        execute 'grant usage on schema mcp_private to nedobot_mcp_ro';
        execute 'grant select on mcp_private.telegram_media_group_members to nedobot_mcp_ro';
    end if;
end $$;
