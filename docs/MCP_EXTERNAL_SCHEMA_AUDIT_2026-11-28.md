# Connected MCP schema check — 2026-11-28

This check used only the connected NedoNews MCP tool registry and public view metadata. It did not request message rows, transcripts, profile values, or media, and did not perform writes.

## Tool registry

- Connected client exposes **27** NedoNews tools.
- Current local server registry exposes **29** tools.
- The 27 client names are a subset of the server names after normalizing the connector prefix.
- Missing from the connected client: `db.read_text`, `chat.count_word_occurrences`.

## Public views

- Connected `db.list_tables` exposes all **20** views named by the local reviewed manifest; primary keys match.
- All 20 `db.describe_table` responses were fetched and compared to the then-current local manifest by column name, PostgreSQL type, and primary key.
- At that check, the connected public schema lacked the then-local `telegram_messages.has_video_note` and `telegram_messages.has_live_photo` fields; no other column/type/key differences existed at that time.
- Subsequent local work adds a generated `observation_id` as the public primary key for `telegram_profile_identity_observations`, because its old `snapshot_key` contains normalized personal identifiers and is correctly redacted by the MCP sanitizer. The connected server has not been rechecked against or updated to this new schema, so it is now additionally stale on that view's key contract.

The live connector/schema mismatch remains an external deployment/configuration task. It must be resolved in the connector/server owner’s release path; this repository work has not deployed anything.

## Fresh recheck during continuation — 2026-11-29

On 2026-11-29, the connected NedoNews v2 tool definitions surfaced to this session still expose 27 tools, missing `db.read_text` and `chat.count_word_occurrences`. The `chat.get_media` definition still describes only photos and small documents up to 5 MiB. `db.list_tables` returned 20 public views, and fresh `db.describe_table` calls were made for all 20. Local manifest comparison found exactly two schema mismatches:

- `telegram_messages` matches common column names, types, nullability, and primary key, but lacks four local columns: `has_video_note`, `has_live_photo`, `telegram_text_entities`, and `telegram_caption_entities`.
- `telegram_profile_identity_observations` lacks `observation_id` and still uses `(telegram_user_id, snapshot_key)` as its primary key.
- Connected count/search/recent tool schemas omit the local `has_video_note` and `has_live_photo` filters. The connected `voice.list_transcripts` schema accepts no arguments, while the local tool supports `query`, `message_id`, `limit`, and `cursor`.
- The other 18 public-view descriptions matched the local manifest on column names, types, nullability, and primary key.

This recheck requested catalog/schema metadata only; it fetched no message rows, transcripts, or profile values and made no writes. The mismatch is confirmed, but the connected service cannot be updated from this local NedoBot repository checkout.

## Fresh registry/schema recheck — 2026-11-29

A second fresh read-only check used the connected tool definitions and `db.list_tables` / `db.describe_table`. It again exposed **27 tools**, omitting the two local tools `db.read_text` and `chat.count_word_occurrences`. The remote `telegram_messages` description still omits four locally manifested columns: `has_video_note`, `has_live_photo`, `telegram_text_entities`, and `telegram_caption_entities`. The remote `telegram_profile_identity_observations` description still advertises `(telegram_user_id, snapshot_key)` as the primary key; local uses the privacy-safe generated `observation_id` and redacts `snapshot_key` from the public key contract. The connected chat count/recent/search definitions still omit video-note and Live Photo filters, `chat.get_media` still advertises only photos and small documents, and `voice.list_transcripts` still has an empty input schema despite local query/message/limit/cursor support.

The observed connected tool names were: `ask.list_runs`, `chat.count_messages`, `chat.get_media`, `chat.get_message`, `chat.get_message_context`, `chat.get_recent_messages`, `chat.get_reply_thread`, `chat.get_user_interactions`, `chat.get_user_profile`, `chat.resolve_user`, `chat.search_messages`, `chat.search_messages_batch`, `db.aggregate`, `db.count`, `db.describe_table`, `db.fetch_row`, `db.list_tables`, `db.search_text`, `db.select`, `llm.list_generations`, `memory.list_notes`, `moderation.list_spammers`, `notes.list_chat`, `notes.list_user`, `search.list_runs`, `voice.list_transcripts`, and `youtube.get_subtitles`.

This check requested only registry and schema metadata. It fetched no message rows, transcripts, profile values, or media and performed no writes. The registry/schema drift remains outside this repository's control; the external connector/server owner must publish the updated tools and manifest for MCP-03 acceptance.

The local `notes.list_chat` and `notes.list_user` tools were subsequently given optional `limit` and `cursor` inputs plus `has_more`/`next_cursor` outputs, so the connected client's existing empty-input / ID-only note schemas are now stale on pagination as well. This change is local only; the two-instance integration verifies that note pages remain scope-isolated.

## Fresh via-bot projection check — 2026-11-29

A public message ID was selected from the local read-only production snapshot where both `user_id` and `via_bot_id` are present. The connected `chat.get_message` found the same message and preserved `user_id`, but its `message` object omitted `via_bot_id`; the local MCP result includes it and matches both IDs against SQL. No message text or author values were copied into this report. This confirms that the connector's output projection is stale in addition to its stale input/tool schemas.

## Public visibility regression check

The connected client's read-only `chat.count_messages` was called with `user_id=8907803505` and `include_forwards=true`; it returned **0 messages**. `chat.get_recent_messages` for the same author also returned an empty list. In contrast, the local snapshot regression requires a real public message authored by that bot, finds its exact message through literal search and `get_message`, and verifies count against an independent SQL count through the local MCP server. This reconfirms MCP-01 against the actual connected client: the client-facing service is not serving the current local bot-visibility behavior.

The earlier archived voice job ID `129` was also checked through the connected read-only client. It is still `sent` for source message `467854`; the connected `voice.list_transcripts` tool returned the source message in its default page, while connected `chat.get_message` found the message without a `transcription` field. Passing `message_id` and `limit` to `voice.list_transcripts` had no effect because the connector exposes an empty input schema. This confirms the MCP-02 projection and MCP-03 schema-drift regressions on the actual client. Only row identifiers/status and response-shape booleans were retained here; transcript text was not copied into this report.

## Fresh runtime confirmation — 2026-11-29

After the local test tree was extended, the connected runtime was called again read-only with `chat.count_messages(user_id=8907803505, include_forwards=true)`. It still returned `{count: 0, unit: "messages"}`. This is a fresh external-client observation, not a local test result; the local snapshot oracle and local MCP tests remain the evidence for the corrected repository implementation. No message rows or text were requested in this recheck.

## Continuation recheck — 2026-11-29

The connected client was queried again through `db.list_tables`, `db.describe_table(telegram_messages)`, `db.describe_table(telegram_profile_identity_observations)`, and the deployed-bot count call. It still returns the same 20-view catalog, stale message columns and observation primary key described above; the bot count remains zero. Only schema/catalog metadata and the count result were retrieved—no message or transcript rows, text, profile values, or media were fetched. No writes were performed.

## Current session connector manifest observation — 2026-11-29

The connected NedoNews v2 tool manifest surfaced to the current session still contains 27 tool definitions. It does not contain `db.read_text` or `chat.count_word_occurrences`, both present in the local 29-tool router. Its `chat.get_media` description says it returns only photos or small documents up to 5 MiB and explicitly excludes video, audio, and arbitrary files, while this local worktree supports reviewed file-bearing Telegram media kinds and album retrieval. This observation used the connector's registered tool names/descriptions only; no connected data tools were invoked, no rows or media were read, and no writes were made.

This reconfirms the registry/documentation drift but does not prove live call behavior or replace the earlier catalog and schema comparisons. Updating the connected client requires the external connector/server release path and remains outside this checkout.


## Current-session read-only confirmation — 2026-11-29

- Counted the tools actually exposed to this session: **27**. The connected set still omits the local `db.read_text` and `chat.count_word_occurrences` tools.
- `db.list_tables` still returns **20** public views. A fresh `db.describe_table(telegram_messages)` omits the local manifest's `has_video_note`, `has_live_photo`, `telegram_text_entities`, and `telegram_caption_entities` columns. The `telegram_messages` primary key still matches, but its remote column set is older; prior all-view comparison separately found a stale `telegram_profile_identity_observations` primary key.
- A fresh read-only `chat.count_messages` for the known bot ID, with forwards included, again returned **0**. No message, transcript, profile, or media rows were requested, and no write was made.
- This confirms the connector/runtime mismatch on MCP-01 and MCP-03. The connected plugin's deploy/update path is not exposed in this checkout; local changes cannot repair those live-client results.

## Current-session read-only recheck — 2026-11-30

This recheck requested tool definitions and public catalog/schema metadata only, plus one aggregate count. It did not request message rows, transcripts, profile values, or media and made no writes.

- Connected NedoNews v2 exposes **27 tools**; the local MCP router exposes **29**. The missing local tools remain `db.read_text` and `chat.count_word_occurrences`.
- Connected `db.list_tables` returns **20 views** while the current local manifest contains **21**. The connected catalog omits `telegram_poll_options`.
- Fetched `db.describe_table` for all 20 connected views and compared names, PostgreSQL types, nullability, and primary keys against the current local manifest. Common columns match types/nullability. `telegram_messages` lacks 16 current local columns: `has_live_photo`, `has_video_note`, `telegram_caption_entities`, `telegram_poll_allows_multiple_answers`, `telegram_poll_allows_revoting`, `telegram_poll_description`, `telegram_poll_description_entities`, `telegram_poll_has_media`, `telegram_poll_is_anonymous`, `telegram_poll_is_closed`, `telegram_poll_members_only`, `telegram_poll_question`, `telegram_poll_question_entities`, `telegram_poll_total_voter_count`, `telegram_poll_type`, and `telegram_text_entities`. `telegram_profile_identity_observations` still advertises `(telegram_user_id, snapshot_key)` as its primary key; local exposes the privacy-safe `observation_id` instead.
- The current connector definitions still omit the local `has_video_note` / `has_live_photo` filters, retain an empty input schema for `voice.list_transcripts`, and describe `chat.get_media` as photos or small documents only.
- A SQL-only count on the read-only local production-data clone returned **748** visible public messages for the known bot account; the connected `chat.count_messages` call with forwards included returned **0**. No matching messages or text were fetched.

The schema/runtime drift is current and confirmed. Resolving it requires the connected service's release/configuration path, which is not part of this local repository checkout; no deployment was attempted.


## Fresh schema and runtime recheck — 2026-11-30 (updated connected client)

This follow-up used the currently connected read-only NedoNews MCP tools. Outputs retained here are schema differences, aggregate counts, and response-shape booleans only; no message text, transcript text, profile values, or media were copied, and no writes were made.

- The live registry remains **27 tools** versus **29 local**; `db.read_text` and `chat.count_word_occurrences` are still absent. The live catalog remains **20 views** versus **21 local**, omitting `telegram_poll_options`. A fresh comparison of all 20 exposed views found two schema mismatches: `telegram_messages` lacks 16 local columns (the four media/entity fields and 12 poll fields), while `telegram_profile_identity_observations` lacks `observation_id` and still advertises `(telegram_user_id, snapshot_key)` as its primary key. Common columns matched on type and nullability.
- The exposed `chat.count_messages` schema has the standard media filters (`has_photo`, `has_video`, `has_audio`, etc.); those filters are operational: aggregate checks returned different totals for all messages, photo, video, and audio. It still does not declare `has_video_note` or `has_live_photo`. Passing either undeclared field directly returned the unfiltered total, so this is not evidence that those filters are applied.
- `voice.list_transcripts` still advertises an empty input schema, but direct runtime calls with `query`, `message_id`, `limit`, and `cursor` are accepted. A four-word phrase derived only inside the local process from a sent transcript matched its expected source message through `voice.list_transcripts`; the same literal search through `chat.search_messages` returned no row. An impossible message ID returned zero rows. Two one-row cursor pages both returned one row and advertised continuation. No query phrase, row identifier, or transcript content is retained here.
- `chat.get_message` for the same source message still omits a `transcription` field. The connected `chat.count_messages` call for the known bot account still returns zero, while the local read-only production clone's SQL oracle returns 748.

Therefore MCP-02 has improved runtime behavior for transcript filtering and pagination, but its advertised schema and chat projections/search remain stale. MCP-01 and MCP-03 remain externally blocked by connector/runtime publication and are not represented as complete by this repository PR.
