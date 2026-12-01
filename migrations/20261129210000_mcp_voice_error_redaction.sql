-- Keep transcription status visible to MCP while withholding internal worker
-- diagnostics from the public read model.
create or replace view mcp_public.voice_transcription_jobs as
select id, chat_id, message_id, user_id, file_unique_id, media_kind, duration_sec,
       file_size, mime_type, status, null::text as error, asr_provider, asr_model,
       cleanup_provider, cleanup_model, raw_transcript, cleaned_text, render_mode,
       chapters_json, segments_json, final_html, created_at, updated_at
from public.voice_transcription_jobs
where chat_id = (select discussion_chat_id
                 from mcp_private.instance_scope
                 where scope_key = true);
