-- Only publish transcript jobs whose source message is still public.
create or replace view mcp_public.voice_transcription_jobs as
select id, chat_id, message_id, user_id, file_unique_id, media_kind, duration_sec,
       file_size, mime_type, status, null::text as error, asr_provider, asr_model,
       cleanup_provider, cleanup_model, raw_transcript, cleaned_text, render_mode,
       chapters_json, segments_json, final_html, created_at, updated_at
from public.voice_transcription_jobs job
where job.chat_id = (select discussion_chat_id
                     from mcp_private.instance_scope
                     where scope_key = true)
  and exists (
      select 1
      from public.telegram_messages message
      where message.chat_id = job.chat_id
        and message.message_id = job.message_id
        and message.deleted_by_bot_at is null
        and message.spam_marked_at is null
        and (message.user_id is not null or message.sender_chat_id is not null)
  );
