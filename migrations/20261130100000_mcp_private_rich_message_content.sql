-- Keep original RichMessage objects private; the MCP read model projects the
-- typed tree through an explicit allowlist before returning it to clients.
create or replace view mcp_private.telegram_rich_messages as
select message.chat_id,
       message.message_id,
       message.raw_json -> 'rich_message' as rich_message
from public.telegram_messages message
cross join mcp_private.instance_scope scope
where scope.scope_key = true
  and message.chat_id = scope.discussion_chat_id
  and message.deleted_by_bot_at is null
  and message.spam_marked_at is null
  and (message.user_id is not null or message.sender_chat_id is not null)
  and jsonb_typeof(message.raw_json -> 'rich_message') = 'object';

revoke all on mcp_private.telegram_rich_messages from public;

do $$
begin
    if exists (select 1 from pg_roles where rolname = 'nedobot_mcp_ro') then
        execute 'grant usage on schema mcp_private to nedobot_mcp_ro';
        execute 'grant select on mcp_private.telegram_rich_messages to nedobot_mcp_ro';
    end if;
end $$;
