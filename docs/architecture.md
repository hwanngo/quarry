# Architecture

Nine crates. The boundaries are drawn so that each one can be wrong on its own
and tested without the others.

```
quarry-core        types, traits, errors, config          (no I/O)
  ├── quarry-llm        model gateway: two protocols, streaming, cache
  ├── quarry-sandbox    SQL guardrails on the AST
  ├── quarry-connectors postgres · files · sheets · rest
  ├── quarry-retrieval  schema index on pgvector
  ├── quarry-agent      the loop and the tools
  ├── quarry-api        HTTP, SSE, auth, tenancy
  ├── quarry-mcp        the same tools over stdio JSON-RPC
  └── quarry-eval       the question set and the scorer
```

## Why these boundaries

**`core` does no I/O.** It holds the types everything else agrees on, and
nothing it holds can fail in an interesting way. That makes it the one crate
that never needs a mock.

**`sandbox` does not know what a database is.** It takes SQL and a policy and
returns rewritten SQL or an error. No connection, no async, no network. That
is why it has 60+ unit tests that run in milliseconds and why its tests are
the ones to read first.

**`llm` does not know what an agent is.** It takes a `ChatRequest` and returns
a `ChatResponse`. The agent's loop lives entirely in `agent`.

**`agent` does not know what HTTP is.** It emits `AgentEvent` on an mpsc
channel. `api` turns those into SSE frames and `mcp` ignores them. Neither of
those two crates can change how the agent behaves.

**`mcp` exists because the tools are the valuable part.** Giving an MCP client
raw database access would be a different and much worse product; giving it
these tools means every guardrail applies to it too.

## The model gateway

A model is a **protocol plus a base URL**, never a vendor name:

```yaml
models:
  - name: fast
    protocol: openai        # or anthropic
    base_url: http://localhost:11435/v1
    model: qwen2.5-coder-7b
```

`protocol` says how to shape the request. `base_url` says where to send it.
llama.cpp, vLLM, Ollama, OpenRouter, Together and OpenAI all speak the first
protocol, so they are all the same code path and none of them is special.

A vendor enum would have meant a new variant for every endpoint that speaks a
protocol Quarry already handles — and a user who cannot point it at the
endpoint on their own network.

### Routing

The small model handles most questions. The large one takes over when:

- the question is phrased analytically (`why`, `compare`, `trend`, `vì sao`,
  `so sánh`, `xu hướng`)
- retrieval returned many tables, so the schema alone is large
- the small model's context window cannot hold the prompt

Every run records which model it used and why, and the UI shows the reason in
words. `fast · the usual model` and `smart · the question looks analytical`
are different facts and a user deserves to see which one applied.

## Retrieval

A production schema does not fit in a prompt, so the relevant tables are found
first.

Each table becomes one document: its name, its description, its columns and
their types, and any annotation an administrator added. Embedded into pgvector
with an HNSW index on cosine distance.

**With a lexical fallback**, which matters more than it sounds. Vietnamese is
frequently typed without diacritics — `doanh thu` as `doanh thu`, but also
`khach hang` for `khách hàng`. A pure vector search over a model that was not
trained on that habit misses them. The fallback strips tone marks on both
sides before matching, so it does not.

## The agent loop

```
  retrieve the relevant tables
  route to a model
  ┌──→ call the model with the tools it may use
  │    ├─ it answered                      → done
  │    ├─ it called a read tool            → run it through the sandbox, feed back
  │    ├─ it called a write tool           → stop, record a pending action, done
  │                                          (only when outputs.targets is set;
  │                                           empty by default, so no write
  │                                           tool is offered at all)
  │    └─ the tool failed                  → feed the error back, let it repair
  └────┘
  bounded by: max steps · token budget · wall clock · repeated-failure count
```

Four bounds, because they fail differently. Steps catch a loop. The token
budget catches a context that grows every turn. The wall clock catches a
provider that accepts the connection and then goes quiet — it bounds the
**whole run**, not the gaps between steps, because a bound checked only
between steps cannot stop a step that never ends. The repeated-failure count
catches the model retrying the same broken query with a different alias.

### Tool errors are not run errors

A failing query is handed back to the model as a tool result, with the message
the database gave. That is how a missing column becomes a corrected query
instead of an apology. Three identical failures end the run, because by then
the model is not repairing anything.

## The tenant boundary

Workspace scoping is in the **middleware**, not in each handler. A handler
receives an `AuthedUser` that already carries a verified `workspace_id`, and
every query binds it.

A handler that forgets a `WHERE workspace_id = $1` leaks another company's
data. The way to not have that bug is to make it impossible to write the
handler without the value in hand, rather than to remember.

## Errors

42 stable codes with machine-readable parameters:

```rust
QuarryError::new(ErrorCode::SqlTableNotAllowed)
    .param("table", "payroll")
    .param("allowed", "orders, customers, products")
```

The backend never builds a user-facing sentence. The frontend has a dictionary
per locale, and a test reads `crates/core/src/error.rs` and fails if any code
is missing from either language.

A backend that formats English prose cannot be translated without touching
Rust, and the translations drift the moment someone adds a code.

**The parameters have to travel the whole way**, or the arrangement breaks at
its last step: the UI holds "Table {table} is not allowed" and has nothing to
put in it. They ride the agent's events, land in `agent_runs.error_params`
and `agent_steps.error_params`, and come back out on the run and each of its
steps — so the history screen builds the same sentence the live trace did.
One renderer draws both, which is only possible if both get the same
material.
