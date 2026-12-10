# Quarry — project tasks.
#
# `just` with no arguments lists everything. Recipes that need a database
# or a model server say so in their own comment rather than failing with a
# connection error ten seconds in.

set shell := ["bash", "-uc"]

TEST_DB := env("QUARRY_TEST_DATABASE_URL", "postgres://quarry:quarry@localhost:55432/quarry")
PG_CONTAINER := "quarry-pg-test"
PG_PORT := "55432"

[private]
default:
    @just --list --unsorted

# ---------------------------------------------------------------- develop

# Everything CI runs, in CI's order. Run this before pushing.
check: fmt-check lint test web-check
    @echo "all checks passed"

# Compile every crate and target without running anything.
build:
    cargo build --workspace --all-targets

fmt:
    cargo fmt --all
    cd web && npx prettier --write src

fmt-check:
    cargo fmt --all --check

# Clippy with warnings as errors, over tests and benches too.
lint:
    cargo clippy --workspace --all-targets --all-features -- -D warnings

# The Rust suite. Needs Postgres: `just db-up` first, or the tests that
# need it skip themselves and say so.
[doc("Run the Rust suite (needs Postgres: `just db-up`)")]
test *ARGS:
    QUARRY_TEST_DATABASE_URL="{{TEST_DB}}" cargo test --workspace --all-features {{ARGS}}

# One crate, or one test by name: `just test-one quarry-llm cli_protocol`
test-one CRATE *ARGS:
    QUARRY_TEST_DATABASE_URL="{{TEST_DB}}" cargo test -p {{CRATE}} {{ARGS}}

# The API server, reading ./config.yaml.
run *ARGS:
    QUARRY_LOG="${QUARRY_LOG:-info}" cargo run -p quarry-api {{ARGS}}

# ---------------------------------------------------------------- database

# Postgres with pgvector, on a port that cannot collide with a local one.
[doc("Start Postgres with pgvector on 55432")]
db-up:
    #!/usr/bin/env bash
    set -euo pipefail
    if docker ps --format '{{{{.Names}}}}' | grep -qx '{{PG_CONTAINER}}'; then
        echo "{{PG_CONTAINER}} already running"; exit 0
    fi
    docker rm -f '{{PG_CONTAINER}}' >/dev/null 2>&1 || true
    docker run -d --name '{{PG_CONTAINER}}' \
        -e POSTGRES_USER=quarry -e POSTGRES_PASSWORD=quarry -e POSTGRES_DB=quarry \
        -p '{{PG_PORT}}:5432' pgvector/pgvector:pg17 >/dev/null
    printf 'waiting for postgres'
    for _ in $(seq 60); do
        if docker exec '{{PG_CONTAINER}}' pg_isready -U quarry -q 2>/dev/null; then
            echo " ready on {{PG_PORT}}"; exit 0
        fi
        printf '.'; sleep 1
    done
    echo " timed out"; exit 1

db-down:
    -docker rm -f '{{PG_CONTAINER}}'

# Drop every table and re-apply the migrations from nothing. Needed after
# editing a migration, because sqlx refuses a changed checksum.
[doc("Drop the schema so migrations re-apply from nothing")]
db-reset: db-up
    docker exec '{{PG_CONTAINER}}' psql -U quarry -d quarry \
        -c 'DROP SCHEMA public CASCADE; CREATE SCHEMA public;'
    @echo "schema dropped; the next run applies the migrations"

db-shell:
    docker exec -it '{{PG_CONTAINER}}' psql -U quarry -d quarry

# ---------------------------------------------------------------- web

web-install:
    cd web && pnpm install

web-dev:
    cd web && npx vite --port "${PORT:-5173}"

web-check:
    cd web && npx tsc -b --force && npx vitest run

web-build:
    cd web && npx vite build

# ---------------------------------------------------------------- models

# What each configured model is, and whether it answers.
#
# A model is a protocol plus an endpoint: for `openai` and `anthropic` that
# is a URL, and for `cli` it is a program on this host.
[doc("List configured models and whether each answers")]
models CONFIG="config.yaml":
    cargo run -q -p quarry-llm --example models -- '{{CONFIG}}'

[doc("Ask one configured model, as the gateway would")]
model-ask MODEL *QUESTION:
    QUARRY_LOG=quarry_llm=debug cargo run -q -p quarry-llm --example ask -- \
        --model '{{MODEL}}' {{QUESTION}}

# Does `claude` work with nothing but the variables Quarry will pass it?
#
# This is the failure that wastes the most time: a command that answers in
# your shell and fails as a service, because the gateway clears the
# environment down to `cli.env`. Here it fails the same way, in one line.
[doc("Check a CLI model with only the variables Quarry passes")]
cli-doctor:
    #!/usr/bin/env bash
    set -uo pipefail
    for cmd in claude codex; do
        if command -v "$cmd" >/dev/null; then
            echo "$cmd: $("$cmd" --version 2>&1 | head -1)"
        else
            echo "$cmd: not installed"
        fi
    done
    if ! command -v claude >/dev/null; then exit 0; fi
    echo
    echo "--- claude, given only PATH HOME USER ---"
    printf 'User: Reply with exactly: PONG\n\nAssistant:' \
      | env -i PATH="$PATH" HOME="$HOME" USER="$USER" \
        claude -p --output-format json --model haiku 2>&1 \
      | python3 -I "$PWD/scripts/cli_doctor_report.py"

# ---------------------------------------------------------------- evaluation

# The whole suite. Needs a model server; takes hours on a local one.
eval *ARGS:
    cargo run --release --bin quarry-eval -- {{ARGS}}

# A few cases by id, for checking a change without waiting for 135.
eval-case CASES *ARGS:
    cargo run --release --bin quarry-eval -- --case '{{CASES}}' {{ARGS}}

# Regenerate the sample datasets and prove they did not change, which is
# what CI checks.
[doc("Regenerate the sample datasets and prove they match")]
datasets-verify:
    #!/usr/bin/env bash
    set -euo pipefail
    out=$(mktemp -d)
    python3 scripts/gen_datasets.py --out "$out"
    python3 scripts/gen_seed_sql.py --datasets "$out"
    if diff -r evals/datasets "$out" >/dev/null; then
        echo "datasets reproduce exactly"
    else
        echo "datasets differ from their generator:"; diff -r evals/datasets "$out" || true; exit 1
    fi

# ---------------------------------------------------------------- deploy

docker-build TAG="quarry:local":
    docker build -t '{{TAG}}' .

# One container with its database, as compose defines it.
up:
    docker compose up -d --build

down:
    docker compose down

logs *ARGS:
    docker compose logs -f {{ARGS}}

# Runs the hook the way Quarry does — no shell, one JSON object on stdin,
# one verdict on stdout — so this finds out that a hook is not executable,
# or needs an interpreter the service does not have on its PATH, before it
# starts denying every question in production. Exits non-zero on a denial,
# so it can also sit in a deployment check.
[doc("Run one guardrail hook by hand: just hook-try SCRIPT question|sql|answer [SUBJECT]")]
hook-try SCRIPT STAGE *SUBJECT:
    @python3 scripts/hook_try.py {{SCRIPT}} {{STAGE}} {{quote(SUBJECT)}}
