#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
test_name="mcp::tools::youtube_subtitles::tests::isolated_provider_subprocess_cannot_reach_private_metadata_address"
unit_file="$repo_root/deploy/nedonews-mcp/nedonews-mcp.service"

for denied_network in 169.254.0.0/16 fe80::/10 fd00:ec2::254/128; do
    if ! rg -Fqx "IPAddressDeny=$denied_network" "$unit_file"; then
        echo "production MCP systemd unit must deny $denied_network" >&2
        exit 1
    fi
done

if ! command -v bwrap >/dev/null 2>&1; then
    echo "bwrap is required to run the provider egress test in a network namespace" >&2
    exit 2
fi

cd "$repo_root"
test_output="$(CARGO_BUILD_JOBS=1 cargo test --lib "$test_name" -- --ignored --exact --list 2>&1)"
printf '%s\n' "$test_output"
test_binary="$(printf '%s\n' "$test_output" | sed -n 's/^     Running unittests .* (\(.*\))$/\1/p' | head -n 1)"

if [[ -z "$test_binary" || ! -x "$test_binary" ]]; then
    echo "could not locate the compiled Rust test binary" >&2
    exit 2
fi

exec bwrap \
    --die-with-parent \
    --unshare-net \
    --ro-bind / / \
    --bind /tmp /tmp \
    --dev /dev \
    --proc /proc \
    --setenv TMPDIR /tmp \
    "$test_binary" "$test_name" --ignored --exact --nocapture
