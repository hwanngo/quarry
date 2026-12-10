# Configuration

Two places, split by one rule: **`config.yaml` is committable, the environment
is not.** Anything that would be a leak in a git repository has no field in
the file.

## config.yaml

```yaml
models:
  - name: fast
    protocol: openai              # openai | anthropic
    base_url: http://localhost:11435/v1
    model: qwen2.5-coder-7b
    api_key_env: LOCAL_KEY        # the NAME of a variable, never a key
    timeout_s: 600                # a cold model loads weights first
    max_tokens: 4096
    price_in_per_mtok: 0.0        # for the cost column; 0 for local
    price_out_per_mtok: 0.0

  - name: smart
    protocol: openai
    base_url: http://localhost:11435/v1
    model: qwen2.5-72b
    timeout_s: 600

routing:
  default: fast
  hard_questions: smart           # analytical phrasing, many tables
  embeddings: fast

cache:
  enabled: true
  ttl_s: 3600
  max_entries: 1000

limits:
  max_steps: 12                   # a loop ends here
  token_budget: 120000            # a context that grows every turn ends here
  wall_clock_s: 180               # the whole run, not the gaps between steps
  sql_row_limit: 5000
  sql_timeout_ms: 15000
  max_repeated_failures: 3
```

### `protocol`, not a vendor name

`protocol` says how to shape the request; `base_url` says where to send it.
llama.cpp, vLLM, Ollama, OpenRouter, Together and OpenAI all speak the first
one, so they are the same code path. There is no list of supported providers
to be absent from.

### The four limits are four different failures

| | catches |
|---|---|
| `max_steps` | the model looping between two tools |
| `token_budget` | a context that grows every turn until it is expensive |
| `wall_clock_s` | a provider that accepts the connection and goes quiet |
| `max_repeated_failures` | the same broken query retried with a new alias |

`wall_clock_s` bounds the **whole run**. A bound checked only between steps
cannot stop a step that never ends, which is what a wedged model server looks
like from the inside.

### `max_output_tokens` on a reasoning model

A reasoning model's thinking and its answer share one allowance. Set it to a
value that fits the answer and the model can spend all of it thinking, then
return an empty `content` — which Quarry reports as `MODEL_SAID_NOTHING`
rather than as a successful blank answer, naming the model and the finish
reason so the fix is obvious.

The fix is to raise this. 4096 is ample for the answer and not for the
thinking; the sample config uses 16384 for the reasoning model and leaves the
other one lower.

### `timeout_s` is the provider's budget, not the run's

600 seconds looks absurd next to a 180-second wall clock. It is the HTTP
client's patience with a **cold** model that has to load tens of gigabytes of
weights before its first token. The run's own bound is what protects the user;
this one only stops the socket waiting forever.

## The environment

| Variable | Required | What |
|---|---|---|
| `DATABASE_URL` | yes | Quarry's own Postgres — runs, approvals, the schema index |
| `QUARRY_JWT_SECRET` | yes | 32+ random bytes. No default: a default signing key is one everybody has |
| `QUARRY_ENCRYPTION_KEY` | yes | base64 of exactly 32 bytes, for source credentials |
| `QUARRY_BIND` | no | default `0.0.0.0:8080` |
| `QUARRY_CONFIG` | no | default `config.yaml` |
| `QUARRY_WEB_DIR` | no | default `web/dist`; the API runs alone if it is not there |
| `QUARRY_ALLOW_REGISTRATION` | no | default `true`; set `false` once the team has accounts |
| `QUARRY_LOG` | no | default `info`; takes a `RUST_LOG` filter |

```bash
export QUARRY_JWT_SECRET="$(openssl rand -hex 32)"
export QUARRY_ENCRYPTION_KEY="$(openssl rand -base64 32)"
```

**Rotating `QUARRY_ENCRYPTION_KEY` makes existing source credentials
unreadable.** They are encrypted with it, not derived from it. Re-enter them
after a rotation; nothing else is affected.

## Sources

Configured in the UI, not in this file, because they carry credentials and a
source is per workspace. The shape, as the API takes it:

```json
{"name": "Analytics", "config": {"kind": "postgres", "url": "postgres://readonly@db/analytics"}}
{"name": "Exports",   "config": {"kind": "files", "root": "/data/retail"}}
```

`kind` lives **inside** `config` and tags it. One place, so a request cannot
claim to be a Postgres source while carrying a files configuration.

### Give Quarry a read-only database user

The guardrails stop a write before it is sent. A read-only grant stops one
that gets sent anyway — through a bug in Quarry, or a connector that does not
go through the sandbox at all. Two independent controls, which is the point:

```sql
CREATE USER quarry_ro WITH PASSWORD '...';
GRANT CONNECT ON DATABASE analytics TO quarry_ro;
GRANT USAGE ON SCHEMA public TO quarry_ro;
GRANT SELECT ON ALL TABLES IN SCHEMA public TO quarry_ro;
```

If you use the approval workflow for writes, that path needs its own user with
the narrower grants those writes require — not this one.
