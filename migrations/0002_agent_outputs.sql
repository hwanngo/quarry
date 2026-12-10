-- Where an approved write lands.
--
-- Quarry's own table, deliberately not the customer's warehouse. The Postgres
-- connector runs `SET default_transaction_read_only = on` on every connection
-- and that stays true: the promise that Quarry never writes to the data it
-- reads is the one this project is actually arguing, and a second writable
-- pool would have traded it for a prettier demo.
--
-- What this makes reachable is the approval path itself — propose, stop, a
-- person decides, then and only then a row exists. That path was built and
-- tested and had no destination, so no run could ever produce a pending
-- action.
CREATE TABLE agent_outputs (
    id            uuid PRIMARY KEY,
    workspace_id  uuid        NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    -- Which run proposed it and which approval let it through. Both, because
    -- "who approved this row" is the first question anyone will ask of it, and
    -- an output that cannot be traced to a decision is worse than none.
    run_id        uuid        NOT NULL REFERENCES agent_runs(id) ON DELETE CASCADE,
    action_id     uuid        NOT NULL REFERENCES pending_actions(id) ON DELETE CASCADE,
    -- The allowlisted destination name, not a table name: nothing here lets a
    -- target choose where it is written.
    target        text        NOT NULL,
    -- One row of the append, as proposed. jsonb rather than columns because
    -- the shape belongs to the operator's destination, not to Quarry.
    row_data      jsonb       NOT NULL,
    created_at    timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX agent_outputs_workspace_target_idx
    ON agent_outputs (workspace_id, target, created_at DESC);
CREATE INDEX agent_outputs_action_idx ON agent_outputs (action_id);
