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

## A model can be a command, not a URL

`protocol: cli` makes the model a program on this host. Quarry writes the
prompt to its stdin and reads the answer from its stdout.

```yaml
models:
  - name: claude-cli
    protocol: cli
    model: haiku
    tool_support: json_prompt
    context_window: 200000
    max_output_tokens: 8192
    timeout_s: 180
    cli:
      command: claude
      args: ["-p", "--output-format", "json", "--model", "{model}"]
      format: claude_json
      env: ["PATH", "HOME", "USER"]
```

**Why it exists is credentials, not transport.** A CLI that is already
signed in can answer with no API key anywhere in Quarry's environment,
which is the one thing the HTTP protocols cannot do.

**What it costs.** No token streaming — a `-p` run returns once, at the end,
so the answer appears all at once instead of arriving word by word. No
native tool calling, so `tool_support` must be `json_prompt`; `native` is
refused at load time rather than failing on the first step of every run. A
process spawn per call. And a large fixed prompt: `claude -p` loads its own
system prompt and tool definitions, so a one-line question measured 28,614
input tokens here against about 40 for the same question over HTTP. On a
subscription that is included; billed per token it is not.

### Formats

| `format` | What it reads | Gives you |
|---|---|---|
| `claude_json` | Claude Code's `--output-format json` | answer, real token counts, the cost the CLI reports, the model that ran |
| `text` | everything on stdout | answer only; tokens are estimated |

`text` works with any program. `codex exec` is one: without `--json` it
sends progress to stderr and prints only the final message to stdout. There
is deliberately no `codex_json` — the event schema is not stable across the
sources that document it, and a parser written from a blog post about a
tool nobody ran is a liability dressed as a feature.

Nothing reports tokens on the `text` path, so usage is estimated at four
bytes per token. Reporting zero would be worse: zero reads as free
everywhere downstream, and a wrong zero in a budget is how a spend limit
stops limiting.

### What confines the command

A model backend that spawns a process is the most dangerous thing in this
codebase. Three things meet in it: a prompt carrying the user's business
data, an environment carrying the database password and the signing key,
and a command that may be a coding agent with a network connection.

- **No shell.** The program is executed directly, so shell syntax in a
  question is text. `; rm -rf /` in a question is a string that reaches a
  model and nothing else.
- **The prompt goes on stdin, never in an argument.** Arguments are
  world-readable through `ps`, and a question beginning with `--` would be
  read as a flag.
- **The environment is cleared,** then `cli.env` names what goes back.
  `DATABASE_URL`, `QUARRY_JWT_SECRET` and `QUARRY_ENCRYPTION_KEY` are
  refused even if you list them: the config fails to load, because a typo
  in an allowlist should not be enough to send a decryption key to a
  hosted API.
- **A temporary working directory,** not the server's. Point a coding agent
  at the deployment's own checkout and it can edit what started it.
- **`timeout_s` kills the process,** and `cli.max_output_bytes` caps
  stdout, so a program that never stops printing cannot take the server's
  memory with it.
- **`offline_only` needs `cli.local: true`.** A command runs on this host;
  what it does with the prompt afterwards is not visible from here, so it
  has to say so. `claude -p` reaches an API and must not satisfy a promise
  that no data leaves the machine.

Only `{model}` is interpolated into the arguments, and only from config.
Nothing a user typed and nothing a model produced ever becomes an argument.

### In a container

```yaml
      docker:
        image: quarry/claude-cli:1
        network: bridge      # `none` cuts off any CLI that calls an API
        memory: 512m
        cpus: "1.0"
        read_only: true      # the default
        mounts: ["/opt/creds:/creds:ro"]
```

The allowlisted variables are passed as `-e NAME`, which forwards the value
from Quarry's own environment — never `-e NAME=value`, which would write
the key into a command line that `ps` can read.

Worth knowing before reaching for this: **isolation and the reason to use a
CLI pull against each other.** The point is usually a credential in
`~/.claude` rather than in an environment variable, and mounting that into
a container hands the container your login. If all you have is an API key,
`protocol: openai` or `anthropic` is simpler and safer.

### Checking one

```bash
just models        # what is configured, and whether each answers
just cli-doctor    # run the CLI with only the variables Quarry passes
just model-ask claude-cli "how many orders are there?"
```

`just cli-doctor` is for the failure that wastes the most time: a command
that answers in your shell and fails as a service, because the gateway
hands it a cleared environment. `claude` finds its credentials through
`USER` and exits 1 saying "Not logged in" without it, with nothing on
stderr — so the exit code alone tells you nothing. Quarry reports both
streams for exactly this reason.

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
