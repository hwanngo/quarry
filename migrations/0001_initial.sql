-- Quarry's own metadata database. Separate from every customer data source:
-- nothing here is ever queried by the agent's SQL tools.
--
-- Every tenant-scoped table carries workspace_id from the start. Retrofitting
-- multi-tenancy later means touching every query and every index, so it is
-- cheaper to carry it from the first migration even for a single-tenant
-- install.

CREATE EXTENSION IF NOT EXISTS vector;

-- ------------------------------------------------------------- tenancy ----

CREATE TABLE workspaces (
    id          uuid PRIMARY KEY,
    name        text        NOT NULL,
    slug        text        NOT NULL UNIQUE,
    settings    jsonb       NOT NULL DEFAULT '{}'::jsonb,
    created_at  timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE users (
    id             uuid PRIMARY KEY,
    email          text        NOT NULL UNIQUE,
    -- Argon2id PHC string. NULL for a user who signs in via SSO only.
    password_hash  text,
    display_name   text        NOT NULL DEFAULT '',
    locale         text        NOT NULL DEFAULT 'en-US',
    created_at     timestamptz NOT NULL DEFAULT now(),
    last_seen_at   timestamptz
);

CREATE TYPE member_role AS ENUM ('admin', 'analyst', 'viewer');

CREATE TABLE memberships (
    user_id       uuid        NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    workspace_id  uuid        NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    role          member_role NOT NULL DEFAULT 'analyst',
    created_at    timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, workspace_id)
);

CREATE INDEX memberships_workspace_idx ON memberships (workspace_id);

-- ------------------------------------------------------------- sources ----

CREATE TYPE source_status AS ENUM ('pending', 'ready', 'error', 'disabled');

CREATE TABLE sources (
    id                uuid PRIMARY KEY,
    workspace_id      uuid          NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    name              text          NOT NULL,
    kind              text          NOT NULL,
    -- AES-256-GCM: nonce || ciphertext, base64. The key comes from
    -- QUARRY_ENCRYPTION_KEY and is never stored in this database, so a dump
    -- of it does not hand over a customer's database credentials.
    config_encrypted  text          NOT NULL,
    status            source_status NOT NULL DEFAULT 'pending',
    status_detail     text,
    created_at        timestamptz   NOT NULL DEFAULT now(),
    schema_synced_at  timestamptz,
    UNIQUE (workspace_id, name)
);

CREATE INDEX sources_workspace_idx ON sources (workspace_id);

-- One row per column. Carries the retrieval embedding, the description the
-- model reads, and the sensitive flag the connector masks on.
CREATE TABLE schema_entries (
    id            uuid PRIMARY KEY,
    workspace_id  uuid    NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    source_id     uuid    NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    table_schema  text    NOT NULL DEFAULT '',
    table_name    text    NOT NULL,
    column_name   text    NOT NULL,
    data_type     text    NOT NULL DEFAULT '',
    nullable      boolean NOT NULL DEFAULT true,
    primary_key   boolean NOT NULL DEFAULT false,
    references_to text,
    -- The table's own comment, repeated on each of its column rows. One table
    -- per row would normalise it, but retrieval reads column rows and needs
    -- the table's description in the same read; the duplication costs a few
    -- bytes and saves a join on the hot path.
    table_description text,
    -- Bilingual by design: table and column names are usually English while
    -- the questions are often Vietnamese.
    description   text,
    description_vi text,
    sensitive     boolean NOT NULL DEFAULT false,
    approx_rows   bigint,
    -- 384 dims matches the small multilingual embedders and the mock embedder
    -- used in CI. Changing this needs a migration and a re-index.
    embedding     vector(384),
    updated_at    timestamptz NOT NULL DEFAULT now(),
    UNIQUE (source_id, table_schema, table_name, column_name)
);

CREATE INDEX schema_entries_source_idx ON schema_entries (source_id);
CREATE INDEX schema_entries_table_idx  ON schema_entries (workspace_id, table_name);
-- Cosine distance, matching what the retrieval query uses.
CREATE INDEX schema_entries_embedding_idx
    ON schema_entries USING hnsw (embedding vector_cosine_ops);

-- ---------------------------------------------------- conversations/runs ----

CREATE TABLE conversations (
    id            uuid PRIMARY KEY,
    workspace_id  uuid        NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    -- A conversation is about one source. Switching source starts a new
    -- thread, because the schema in the prompt would otherwise change
    -- underneath the history.
    source_id     uuid        NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    user_id       uuid        NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    title         text        NOT NULL DEFAULT '',
    locale        text        NOT NULL DEFAULT 'en-US',
    created_at    timestamptz NOT NULL DEFAULT now(),
    updated_at    timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX conversations_workspace_idx ON conversations (workspace_id, updated_at DESC);

CREATE TYPE run_status AS ENUM (
    'running', 'succeeded', 'failed', 'cancelled',
    'awaiting_approval', 'step_limit', 'budget_exceeded'
);

-- One row per question answered end to end. The cost dashboard and the eval
-- report both read from here.
CREATE TABLE agent_runs (
    id               uuid PRIMARY KEY,
    workspace_id     uuid       NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    conversation_id  uuid       NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
    source_id        uuid       NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    user_id          uuid       NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    question         text       NOT NULL,
    locale           text       NOT NULL DEFAULT 'en-US',
    -- Empty until the router has chosen, which happens after the row exists:
    -- the row is written before the first event so a client that reconnects
    -- always finds something.
    model            text       NOT NULL DEFAULT '',
    routing_reason   text       NOT NULL DEFAULT 'default',
    status           run_status NOT NULL DEFAULT 'running',
    -- Stable error code plus params, so the frontend localises the message.
    error_code       text,
    error_params     jsonb,
    -- Technical text for the trace and for handing a driver message back to
    -- the model. Never shown to the user as the error.
    error_detail     text,
    answer           text,
    -- The statements actually run, in order. Shown under the answer so the
    -- user can check the reasoning rather than trust it.
    sql_executed     text[]     NOT NULL DEFAULT '{}',
    steps            integer    NOT NULL DEFAULT 0,
    tokens_in        bigint     NOT NULL DEFAULT 0,
    tokens_out       bigint     NOT NULL DEFAULT 0,
    tokens_cached    bigint     NOT NULL DEFAULT 0,
    cost_usd         numeric(12, 6) NOT NULL DEFAULT 0,
    latency_ms       bigint     NOT NULL DEFAULT 0,
    created_at       timestamptz NOT NULL DEFAULT now(),
    finished_at      timestamptz
);

CREATE INDEX agent_runs_conversation_idx ON agent_runs (conversation_id, created_at);
-- The cost/latency dashboard filters by workspace and day.
CREATE INDEX agent_runs_workspace_time_idx ON agent_runs (workspace_id, created_at DESC);

CREATE TYPE step_kind AS ENUM (
    'retrieval', 'routing', 'model_call', 'tool_call', 'tool_error',
    'approval_wait', 'answer', 'error'
);

CREATE TABLE agent_steps (
    id           uuid PRIMARY KEY,
    run_id       uuid      NOT NULL REFERENCES agent_runs(id) ON DELETE CASCADE,
    seq          integer   NOT NULL,
    kind         step_kind NOT NULL,
    tool         text,
    input        jsonb,
    output       jsonb,
    -- Same arrangement as agent_runs: a stable code plus its parameters, so
    -- the history screen can build the same sentence the live trace did.
    error_code   text,
    error_params jsonb,
    error_detail text,
    tokens_in    bigint    NOT NULL DEFAULT 0,
    tokens_out   bigint    NOT NULL DEFAULT 0,
    cost_usd     numeric(12, 6) NOT NULL DEFAULT 0,
    duration_ms  bigint    NOT NULL DEFAULT 0,
    created_at   timestamptz NOT NULL DEFAULT now(),
    UNIQUE (run_id, seq)
);

CREATE INDEX agent_steps_run_idx ON agent_steps (run_id, seq);

-- ---------------------------------------------------- approvals/feedback ----

CREATE TYPE action_status AS ENUM ('pending', 'approved', 'rejected', 'executed', 'failed', 'expired');

-- A write tool parks here and the agent pauses until a human decides.
CREATE TABLE pending_actions (
    id            uuid PRIMARY KEY,
    workspace_id  uuid          NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    run_id        uuid          NOT NULL REFERENCES agent_runs(id) ON DELETE CASCADE,
    tool          text          NOT NULL,
    payload       jsonb         NOT NULL,
    -- What the user is shown when deciding. Written at creation time so the
    -- decision screen never has to re-ask the model what it was about to do.
    summary       text          NOT NULL DEFAULT '',
    status        action_status NOT NULL DEFAULT 'pending',
    decided_by    uuid REFERENCES users(id) ON DELETE SET NULL,
    decided_at    timestamptz,
    -- Why it failed, if it did. An approved-but-not-executed action must be
    -- distinguishable from an executed one, or an operator reading this table
    -- would believe a write happened.
    error_code    text,
    result        text,
    created_at    timestamptz   NOT NULL DEFAULT now(),
    expires_at    timestamptz   NOT NULL DEFAULT now() + interval '24 hours'
);

CREATE INDEX pending_actions_pending_idx
    ON pending_actions (workspace_id, status) WHERE status = 'pending';
CREATE INDEX pending_actions_run_idx ON pending_actions (run_id);

CREATE TYPE verdict AS ENUM ('good', 'bad');

CREATE TABLE feedback (
    id           uuid PRIMARY KEY,
    workspace_id uuid    NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    run_id       uuid    NOT NULL REFERENCES agent_runs(id) ON DELETE CASCADE,
    user_id      uuid    NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    verdict      verdict NOT NULL,
    comment      text,
    -- The SQL the user says it should have been. This is the most valuable
    -- feedback there is, so it gets a column rather than being buried in the
    -- comment.
    corrected_sql text,
    created_at   timestamptz NOT NULL DEFAULT now(),
    UNIQUE (run_id, user_id)
);

CREATE INDEX feedback_workspace_idx ON feedback (workspace_id, verdict);

-- A question whose SQL a human confirmed. Used as few-shot context by
-- retrieval, which is the cheapest accuracy win available.
CREATE TABLE verified_queries (
    id           uuid PRIMARY KEY,
    workspace_id uuid NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    source_id    uuid NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    question     text NOT NULL,
    sql          text NOT NULL,
    locale       text NOT NULL DEFAULT 'en-US',
    verified_by  uuid REFERENCES users(id) ON DELETE SET NULL,
    embedding    vector(384),
    use_count    integer NOT NULL DEFAULT 0,
    created_at   timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX verified_queries_source_idx ON verified_queries (source_id);
CREATE INDEX verified_queries_embedding_idx
    ON verified_queries USING hnsw (embedding vector_cosine_ops);

-- ---------------------------------------------------------------- cache ----

-- Shared across replicas and surviving restarts, unlike the in-process cache
-- in the gateway. The gateway consults both.
CREATE TABLE llm_cache (
    prompt_hash text        PRIMARY KEY,
    model       text        NOT NULL,
    response    jsonb       NOT NULL,
    tokens_in   bigint      NOT NULL DEFAULT 0,
    tokens_out  bigint      NOT NULL DEFAULT 0,
    hits        integer     NOT NULL DEFAULT 0,
    created_at  timestamptz NOT NULL DEFAULT now(),
    expires_at  timestamptz NOT NULL
);

CREATE INDEX llm_cache_expiry_idx ON llm_cache (expires_at);

-- Daily rollup per workspace and model. A table rather than an in-memory
-- counter, so the demo's cap survives a restart and is shared across
-- replicas, and so the cost page is one cheap query rather than a scan of
-- every run.
--
-- Broken down by model because that is the decision it informs: whether the
-- cheap model is handling enough of the traffic.
CREATE TABLE daily_usage (
    workspace_id uuid   NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    day          date   NOT NULL,
    model        text   NOT NULL DEFAULT '',
    runs         integer NOT NULL DEFAULT 0,
    tokens_in    bigint  NOT NULL DEFAULT 0,
    tokens_out   bigint  NOT NULL DEFAULT 0,
    cost_usd     numeric(12, 6) NOT NULL DEFAULT 0,
    PRIMARY KEY (workspace_id, day, model)
);
