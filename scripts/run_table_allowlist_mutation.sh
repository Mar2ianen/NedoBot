#!/bin/sh
set -eu

# The generated cargo-mutants replacement for table() is unviable because
# CatalogTable intentionally has no Default. This mutation bypasses the name
# lookup by falling back to a reviewed table and must be caught by its test.
file=src/features/chat_read_api/query.rs
run_id="$(date -u +%Y%m%dT%H%M%SZ)-$$"
backup="target/query-table-allowlist-${run_id}.bak"
log="target/mutants/mcp-table-allowlist-semantic-${run_id}.log"

mkdir -p target/mutants
if [ -e "$backup" ]; then
    echo "refusing to overwrite existing mutation backup: $backup" >&2
    exit 2
fi
cp "$file" "$backup"
restore() {
    cp "$backup" "$file"
    rm -f "$backup"
}
trap restore EXIT INT TERM

python3 - "$file" <<'PY'
import pathlib
import sys

path = pathlib.Path(sys.argv[1])
source = path.read_text(encoding="utf-8")
before = "        .get(name)\n        .ok_or_else(|| anyhow::anyhow!(\"unknown table\"))"
after = "        .get(name)\n        .or_else(|| catalog.tables.values().next())\n        .ok_or_else(|| anyhow::anyhow!(\"unknown table\"))"
if source.count(before) != 1:
    raise SystemExit("table allowlist lookup marker is missing or ambiguous")
path.write_text(source.replace(before, after), encoding="utf-8")
PY

if cargo test --locked --lib generic_queries_reject_tables_outside_reviewed_catalog >"$log" 2>&1; then
    echo "error: table allowlist bypass survived its regression test" >&2
    tail -25 "$log" >&2
    exit 1
fi

if ! grep -q 'test result: FAILED' "$log"; then
    echo "error: table allowlist mutation did not reach a failing assertion" >&2
    tail -35 "$log" >&2
    exit 2
fi

echo "table allowlist bypass mutation was killed by its regression test"
