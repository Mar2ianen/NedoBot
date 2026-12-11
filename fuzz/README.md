# Bounded coverage-guided fuzzing

This is an independent cargo-fuzz workspace, never a production dependency.
Its `Cargo.lock` is separate from the production workspace and should be reviewed
when dependencies change. Keep the teloxide-url pin in sync with the root
workspace.

Run in a disposable environment without production tokens or database access.
Targets (all pure, no DB/network; synthetic inputs only):

| Target | Surface | Oracle |
|---|---|---|
| `stored_message` | `<-> stored Message` JSON | roundtrip equality + bounded deterministic URL targets |
| `qr_image` | `nedobot_qr::scan_image` | `MAX_CODES`/`MAX_PAYLOAD_BYTES` bounds |
| `url_parse` | `teloxide_url::find_urls/find/utf16_range` | span validity (sorted, char boundaries, `text[span]==value`), independent UTF-16 oracle |
| `emoji_analysis` | emoji/grapheme analysis | UTF-8/UTF-16 ranges vs independent oracle |
| `mcp_jsonrpc` | RMCP JSON-RPC decode | roundtrip idempotence |
| `mcp_tool_args` | MCP tool input structs | canonical JSON roundtrip |
| `mcp_db_validation` | DB validators | invariants + stable error codes |
| `mcp_chat_validation` | chat tool selectors | limits/clamps, stable error codes |
| `mcp_semantic_validation` | semantic/youtube selectors | limits/clamps, stable error codes |
| `mcp_http` | Streamable HTTP body (`fuzz_streamable_http_body`) | status < 600 |
| `callback_data` | report/spam_review/risk-captcha callback parsers | builder roundtrip, cross-prefix rejection, bounds |
| `manual_command` | manual-moderation command/duration parsing | structural invariants (batch/limit/duration/target normalization) |

```sh
for target in url_parse callback_data manual_command; do
  mkdir -p "target/fuzz-inputs/$target"
  cp -a "fuzz/seeds/$target/." "target/fuzz-inputs/$target/"
done
cargo +nightly fuzz run stored_message -- -max_total_time=60 -max_len=65536 -rss_limit_mb=2048 -timeout=10
cargo +nightly fuzz run qr_image -- -max_total_time=60 -max_len=262144 -rss_limit_mb=2048 -timeout=10
cargo +nightly fuzz run url_parse target/fuzz-inputs/url_parse -- -max_total_time=60 -max_len=16384 -rss_limit_mb=2048 -timeout=10
cargo +nightly fuzz run emoji_analysis -- -max_total_time=60 -max_len=1048576 -rss_limit_mb=2048 -timeout=10
cargo +nightly fuzz run callback_data target/fuzz-inputs/callback_data -- -max_total_time=60 -max_len=4096 -rss_limit_mb=2048 -timeout=10
cargo +nightly fuzz run manual_command target/fuzz-inputs/manual_command -- -max_total_time=60 -max_len=4096 -rss_limit_mb=2048 -timeout=10
```

Seed discipline (mirrors teloxide-fork): curated synthetic seeds live in
`fuzz/seeds/<target>/`, kept separate from the minimised corpus in
`fuzz/corpus/` so corpus minimisation (`cmin`) cannot eat them.
CI copies seeds to a disposable `target/fuzz-inputs/<target>/` directory
before running: libFuzzer appends new corpus entries to its corpus dir,
and the tracked seeds must never grow from a run. Seed the
image corpus with synthetic QR fixtures, not screenshots of real chats.
Keep minimized synthetic failures and replay commands. Do not upload private
payloads. Targets are not evidence of an executed sanitizer run.
On failure, local reproducers land in `fuzz/artifacts/`.
