-- Фаза 3 teloxide-moderation: sender-chat операции переезжают из
-- manual_sender_chat_operations в общий ledger (batches/actions/operations).
-- Старая таблица остаётся read-only архивом; новые sender-операции пишутся
-- только в общий журнал. См. docs/TELOXIDE_MODERATION_CANDIDATES.md (Фаза 3).

alter table manual_moderation_actions
    add column target_kind text not null default 'user'
        check (target_kind in ('user', 'sender_chat'));
alter table manual_moderation_operations
    add column target_kind text not null default 'user'
        check (target_kind in ('user', 'sender_chat')),
    add column reconciled_at timestamptz,
    add column reconciled_by bigint check (reconciled_by > 0),
    add column resolution text check (resolution in ('applied', 'not_applied')),
    add column reconciliation_note text;
alter table manual_moderation_events
    add column target_kind text not null default 'user'
        check (target_kind in ('user', 'sender_chat'));

alter table manual_moderation_actions
    drop constraint if exists manual_moderation_actions_action_check;
alter table manual_moderation_actions
    add constraint manual_moderation_actions_action_check
        check (action in ('mute', 'ban', 'warn', 'auto_mute', 'unban'));

drop index if exists manual_moderation_one_inflight_action_idx;
drop index if exists manual_moderation_one_applied_restriction_idx;
drop index if exists manual_moderation_one_inflight_operation_idx;

create unique index manual_moderation_one_inflight_action_idx
    on manual_moderation_actions (chat_id, target_kind, target_user_id)
    where status in ('pending', 'processing');
create unique index manual_moderation_one_applied_restriction_idx
    on manual_moderation_actions (chat_id, target_kind, target_user_id)
    where status = 'applied' and action in ('mute', 'ban', 'auto_mute');
create unique index manual_moderation_one_inflight_operation_idx
    on manual_moderation_operations (chat_id, target_kind, target_user_id)
    where status in ('pending', 'processing');

-- Backfill: батч на каждую историческую команду канала. Уникальность
-- (chat_id, source_message_id) не конфликтует с пользовательскими
-- батчами: reserve-протокол гарантировал непересечение множеств команд.
-- Каждый шаг — отдельный statement: строки, вставленные data-modifying
-- CTE, не видны главному запросу того же statement (один снимок).
insert into manual_moderation_batches
    (chat_id, actor_user_id, source_message_id, command, created_at, status, result_text)
select chat_id, actor_user_id, command_message_id, action, created_at, 'completed', null
from manual_sender_chat_operations
on conflict (chat_id, source_message_id) do nothing;

insert into manual_moderation_actions
    (batch_id, chat_id, target_user_id, target_kind, actor_user_id, action, reason,
     status, created_at, expires_at, automatic)
select b.id, s.chat_id, s.sender_chat_id, 'sender_chat', s.actor_user_id, s.action,
       s.reason,
       case
           when s.status = 'succeeded' and s.action = 'ban' and (
               exists (select 1 from manual_sender_chat_operations later
                       where later.chat_id = s.chat_id
                         and later.sender_chat_id = s.sender_chat_id
                         and later.id > s.id
                         and later.status = 'succeeded'
                         and later.action = 'unban')
           ) then 'revoked'
           when s.status = 'succeeded' and s.action = 'ban' and (
               exists (select 1 from manual_sender_chat_operations later
                       where later.chat_id = s.chat_id
                         and later.sender_chat_id = s.sender_chat_id
                         and later.id > s.id
                         and later.status = 'succeeded'
                         and later.action = 'ban')
           ) then 'superseded'
           when s.status = 'succeeded' then 'applied'
           when s.status = 'failed' then 'failed'
           when s.status = 'unknown' then 'unknown'
           else 'processing'
       end,
       s.created_at, null, false
from manual_sender_chat_operations s
join manual_moderation_batches b
  on b.chat_id = s.chat_id and b.source_message_id = s.command_message_id
left join manual_moderation_actions existing
  on existing.batch_id = b.id and existing.target_kind = 'sender_chat'
where existing.id is null;

insert into manual_moderation_operations
    (batch_id, action_id, chat_id, target_user_id, target_kind, actor_user_id,
     operation_kind, status, created_at, updated_at,
     reconciled_at, reconciled_by, resolution, reconciliation_note)
select a.batch_id, a.id, s.chat_id, s.sender_chat_id, 'sender_chat', s.actor_user_id,
       'apply',
       case s.status
           when 'started' then 'processing'
           when 'unknown' then 'unknown'
           when 'succeeded' then 'succeeded'
           else 'failed'
       end,
       s.created_at, coalesce(s.completed_at, s.created_at),
       s.reconciled_at, s.reconciled_by, s.resolution, s.reconciliation_note
from manual_sender_chat_operations s
join manual_moderation_batches b
  on b.chat_id = s.chat_id and b.source_message_id = s.command_message_id
join manual_moderation_actions a
  on a.batch_id = b.id and a.target_kind = 'sender_chat' and a.target_user_id = s.sender_chat_id;

insert into manual_moderation_events
    (batch_id, action_id, chat_id, target_user_id, target_kind, actor_user_id, event, reason, details, created_at)
select a.batch_id, a.id, s.chat_id, s.sender_chat_id, 'sender_chat', s.actor_user_id,
       case s.status
           when 'started' then 'requested'
           when 'unknown' then 'unknown'
           when 'succeeded' then 'applied'
           else 'failed'
       end,
       s.reason, 'backfilled from manual_sender_chat_operations', coalesce(s.completed_at, s.created_at)
from manual_sender_chat_operations s
join manual_moderation_batches b
  on b.chat_id = s.chat_id and b.source_message_id = s.command_message_id
join manual_moderation_actions a
  on a.batch_id = b.id and a.target_kind = 'sender_chat';
