#!/bin/sh
# Gamma pilot (second mutator, A/B against cargo-mutants on the same oracle).
# Scope mirrors teloxide-fork mutation-gamma.yml: one file, relational
# mutators only, whole test binaries, pinned cargo-gamma 0.9.0.
# Nightly/manual only — runs on its own CI runner, i.e. a separate
# CPU/time budget from the cargo-mutants group for the same file.
set -eu

if ! cargo gamma --version >/dev/null 2>&1; then
    echo "install cargo-gamma 0.9.0 before running gamma mutations" >&2
    exit 2
fi

export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"

# Target note: entities.rs (the cargo-mutants telegram-entity-offsets file)
# has ZERO relational mutants (`cargo gamma list mutants` verified) — its
# UTF-16 logic lives in the pinned teloxide dependency. The pilot therefore
# targets manual_moderation/types.rs, whose relational population (bounds
# checks in parse_command/parse_targets) is judged by the generated_
# property tests. A/B counterpart: cargo-mutants group
# manual-moderation-parsing in scripts/run_targeted_mutations.sh.
cargo gamma run --no-config -p tg_ai_bot_teloxide \
    --file src/features/manual_moderation/types.rs \
    --mutators relational \
    --test-package tg_ai_bot_teloxide \
    --test-lib \
    --whole-test-binaries \
    --jobs 2 \
    --minimum-test-timeout 240 \
    --cargo-test-arg=manual_moderation::types::tests
