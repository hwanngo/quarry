//! The API over real HTTP.
//!
//! The server is mounted on an ephemeral port, the model is the mock, and the
//! data source is the committed sample CSVs through DuckDB. Needs a Postgres;
//! skips without `QUARRY_TEST_DATABASE_URL`.
//!
//! What these tests are for is the boundary: who may call what, what crosses
//! between tenants, and whether the SSE stream a browser receives is the shape
//! the frontend is written against.

use std::sync::Arc;

use quarry_api::{AppState, ServerConfig, app};
use quarry_llm::mock::{MockModelServer, MockReply};
use serde_json::{Value, json};

fn database_url() -> Option<String> {
    std::env::var("QUARRY_TEST_DATABASE_URL")
        .ok()
        .filter(|u| !u.trim().is_empty())
}

macro_rules! skip_without_db {
    () => {
        match database_url() {
            Some(u) => u,
            None => {
                eprintln!("skipped: QUARRY_TEST_DATABASE_URL is not set");
                return;
            }
        }
    };
}

/// A running server, plus the mock it talks to.
struct Server {
    base: String,
    client: reqwest::Client,
    mock: Arc<MockModelServer>,
}

async fn start(url: &str) -> Server {
    start_with(url, |_| {}).await
}

/// Same server, with a chance to change the config first — for the write
/// path, which exists only when an operator named a destination.
async fn start_with(url: &str, tweak: impl FnOnce(&mut quarry_core::Config)) -> Server {
    // Surfaces the warnings the persistence task logs; a swallowed SQL error
    // there is otherwise invisible in a test.
    let _ = tracing_subscriber::fmt()
        .with_env_filter("warn")
        .with_test_writer()
        .try_init();
    let mock = Arc::new(MockModelServer::start().await);
    let mut cfg = mock.config();
    tweak(&mut cfg);
    let config = Arc::new(cfg);

    let server_config = ServerConfig {
        bind: "127.0.0.1:0".into(),
        database_url: url.to_string(),
        jwt_secret: "0123456789abcdef0123456789abcdef".into(),
        token_ttl_hours: 1,
        encryption_key: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".into(),
        allow_registration: true,
    };
    let state = AppState::new(server_config, config).await.expect("state");
    migrate_once(&state.db).await;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(listener, app(state)).await.expect("serve");
    });

    Server {
        base: format!("http://{addr}"),
        client: reqwest::Client::new(),
        mock,
    }
}

impl Server {
    async fn post(&self, path: &str, token: Option<&str>, body: Value) -> (u16, Value) {
        let mut req = self.client.post(format!("{}{path}", self.base)).json(&body);
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        let r = req.send().await.expect("request");
        let status = r.status().as_u16();
        (status, r.json().await.unwrap_or(Value::Null))
    }

    async fn get(&self, path: &str, token: Option<&str>) -> (u16, Value) {
        let mut req = self.client.get(format!("{}{path}", self.base));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        let r = req.send().await.expect("request");
        let status = r.status().as_u16();
        (status, r.json().await.unwrap_or(Value::Null))
    }

    /// Register a user and return their token.
    async fn register(&self, email: &str) -> String {
        let (status, body) = self
            .post(
                "/api/auth/register",
                None,
                json!({"email": email, "password": "a-long-enough-password",
                       "workspace_name": "Test"}),
            )
            .await;
        assert_eq!(status, 200, "register failed: {body}");
        body["token"].as_str().expect("token").to_string()
    }

    /// Ask, then wait until the persistence task has written the run.
    ///
    /// The stream ends before that task drains, so anything reading
    /// `agent_runs` or `daily_usage` right after `ask` can see a half-written
    /// run: the row inserted but the tokens, cost and status not yet updated.
    /// A browser hitting "open run" sees the same race; it just retries.
    async fn ask_and_settle(&self, token: &str, source_id: &str, question: &str) -> String {
        let events = self.ask(token, source_id, question).await;
        let run_id = events[0].1["run_id"].as_str().expect("run id").to_string();
        for _ in 0..60 {
            let (status, body) = self.get(&format!("/api/runs/{run_id}"), Some(token)).await;
            if status == 200 && body["status"] != "running" {
                return run_id;
            }
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        }
        panic!("the run was never recorded as finished: {run_id}");
    }

    /// Ask a question and collect the SSE stream as (event name, data).
    /// Wait for the persistence task to record a pending action.
    ///
    /// `ask` returns when the event stream ends, which is before the task
    /// that writes these rows has drained — the same race `ask_and_settle`
    /// exists for.
    async fn action_once_recorded(&self, token: &str, action_id: &str) -> Value {
        for _ in 0..60 {
            let (status, body) = self.get("/api/actions", Some(token)).await;
            if status == 200
                && let Some(found) = body
                    .as_array()
                    .and_then(|a| a.iter().find(|x| x["id"] == action_id))
            {
                return found.clone();
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("the pending action was never recorded");
    }

    async fn ask(&self, token: &str, source_id: &str, question: &str) -> Vec<(String, Value)> {
        use eventsource_stream::Eventsource;
        use futures::StreamExt;

        let r = self
            .client
            .post(format!("{}/api/ask", self.base))
            .bearer_auth(token)
            .json(&json!({"question": question, "source_id": source_id}))
            .send()
            .await
            .expect("ask");
        assert_eq!(r.status().as_u16(), 200, "ask answered {}", r.status());
        assert!(
            r.headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .starts_with("text/event-stream"),
            "the response must be an SSE stream"
        );

        let mut events = Vec::new();
        let mut stream = r.bytes_stream().eventsource();
        while let Some(event) = stream.next().await {
            let event = event.expect("sse event");
            // Keep-alive comments carry no event name.
            if event.event.is_empty() {
                continue;
            }
            let finished = event.event == "finished";
            events.push((
                event.event,
                serde_json::from_str(&event.data).unwrap_or(Value::Null),
            ));
            if finished {
                break;
            }
        }
        events
    }

    /// Add the sample CSVs as a source and return its id.
    async fn add_source(&self, token: &str) -> String {
        self.add_dataset(token, "retail", "retail").await
    }

    async fn add_dataset(&self, token: &str, name: &str, dataset: &str) -> String {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../evals/datasets")
            .join(dataset)
            .canonicalize()
            .expect("dataset dir");
        let (status, body) = self
            .post(
                "/api/sources",
                Some(token),
                json!({"name": name, "config": {"kind": "files", "root": dir}}),
            )
            .await;
        assert_eq!(status, 200, "adding a source failed: {body}");
        body["id"].as_str().expect("id").to_string()
    }
}

/// Every test in this binary shares one database, so the migration runs once.
/// Letting each test run it turns `CREATE TABLE` into a race.
static MIGRATED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();

async fn migrate_once(pool: &sqlx::PgPool) {
    MIGRATED
        .get_or_init(|| async {
            sqlx::migrate!("../../migrations")
                .run(pool)
                .await
                .expect("migrate");
        })
        .await;
}

fn email(prefix: &str) -> String {
    format!("{prefix}-{}@example.com", uuid::Uuid::now_v7())
}

#[tokio::test]
async fn health_is_unauthenticated_and_reports_the_database() {
    let url = skip_without_db!();
    let s = start(&url).await;
    let (status, body) = s.get("/health", None).await;
    assert_eq!(status, 200);
    assert_eq!(body["status"], "ok");
    assert_eq!(body["database"], "ok");
}

#[tokio::test]
async fn every_private_route_refuses_a_request_with_no_token() {
    let url = skip_without_db!();
    let s = start(&url).await;
    for path in [
        "/api/me",
        "/api/sources",
        "/api/usage",
        "/api/actions",
        "/api/verified",
    ] {
        let (status, body) = s.get(path, None).await;
        assert_eq!(status, 401, "{path} answered {status}");
        assert_eq!(body["code"], "UNAUTHORIZED", "{path}");
    }
}

#[tokio::test]
async fn a_forged_token_is_refused() {
    let url = skip_without_db!();
    let s = start(&url).await;
    let forged = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ4IiwidXMiOiJ5In0.aaaaaaaaaaaa";
    let (status, _) = s.get("/api/me", Some(forged)).await;
    assert_eq!(status, 401);
}

#[tokio::test]
async fn the_first_user_becomes_an_admin_of_a_new_workspace() {
    let url = skip_without_db!();
    let s = start(&url).await;
    let token = s.register(&email("first")).await;
    let (status, body) = s.get("/api/me", Some(&token)).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["role"], "admin");
    assert_eq!(body["workspaces"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn registering_the_same_email_twice_is_a_conflict() {
    let url = skip_without_db!();
    let s = start(&url).await;
    let e = email("dup");
    s.register(&e).await;
    let (status, body) = s
        .post(
            "/api/auth/register",
            None,
            json!({"email": e, "password": "a-long-enough-password"}),
        )
        .await;
    assert_eq!(status, 409);
    assert_eq!(body["code"], "CONFLICT");
}

#[tokio::test]
async fn a_wrong_password_and_an_unknown_user_are_indistinguishable() {
    let url = skip_without_db!();
    let s = start(&url).await;
    let e = email("real");
    s.register(&e).await;

    let (s1, b1) = s
        .post(
            "/api/auth/login",
            None,
            json!({"email": e, "password": "wrong-password-here"}),
        )
        .await;
    let (s2, b2) = s
        .post(
            "/api/auth/login",
            None,
            json!({"email": "nobody@example.com", "password": "wrong-password-here"}),
        )
        .await;

    assert_eq!(s1, 401);
    assert_eq!(s2, 401);
    // Identical bodies: otherwise this endpoint enumerates accounts.
    assert_eq!(b1, b2);
}

#[tokio::test]
async fn logging_in_returns_a_token_that_works() {
    let url = skip_without_db!();
    let s = start(&url).await;
    let e = email("login");
    s.register(&e).await;
    let (status, body) = s
        .post(
            "/api/auth/login",
            None,
            json!({"email": e, "password": "a-long-enough-password"}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let token = body["token"].as_str().expect("token");
    assert_eq!(s.get("/api/me", Some(token)).await.0, 200);
}

#[tokio::test]
async fn a_short_password_is_refused_with_the_minimum_as_a_param() {
    let url = skip_without_db!();
    let s = start(&url).await;
    let (status, body) = s
        .post(
            "/api/auth/register",
            None,
            json!({"email": email("short"), "password": "short"}),
        )
        .await;
    assert_eq!(status, 422);
    assert_eq!(body["code"], "VALIDATION_FAILED");
    // The frontend renders the sentence from the param, in either language.
    assert_eq!(body["params"]["min_length"], "12");
}

#[tokio::test]
async fn a_source_is_added_indexed_and_queryable() {
    let url = skip_without_db!();
    let s = start(&url).await;
    let token = s.register(&email("src")).await;
    let source_id = s.add_source(&token).await;

    let (status, body) = s.get("/api/sources", Some(&token)).await;
    assert_eq!(status, 200);
    assert_eq!(body[0]["kind"], "files");
    assert_eq!(body[0]["status"], "ready");
    assert_eq!(body[0]["table_count"], 3, "the schema was indexed on add");

    let (status, schema) = s
        .get(&format!("/api/sources/{source_id}/schema"), Some(&token))
        .await;
    assert_eq!(status, 200);
    let names: Vec<&str> = schema
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"orders"), "{names:?}");
}

#[tokio::test]
async fn a_credential_is_never_sent_back_out() {
    let url = skip_without_db!();
    let s = start(&url).await;
    let token = s.register(&email("secret")).await;
    let source_id = s.add_source(&token).await;

    let (_, detail) = s
        .get(&format!("/api/sources/{source_id}"), Some(&token))
        .await;
    let text = detail.to_string();
    // The files connector's secret is its path; for Postgres it would be a
    // password. Neither the config nor the encrypted blob may come back.
    assert!(!text.contains("config_encrypted"), "{text}");
    assert!(!text.contains("\"config\""), "{text}");
}

#[tokio::test]
async fn one_workspace_cannot_reach_anothers_source() {
    let url = skip_without_db!();
    let s = start(&url).await;
    let a = s.register(&email("a")).await;
    let b = s.register(&email("b")).await;
    let source_of_a = s.add_source(&a).await;

    // A 404, not a 403: a 403 would confirm the id exists.
    for path in [
        format!("/api/sources/{source_of_a}"),
        format!("/api/sources/{source_of_a}/schema"),
    ] {
        let (status, body) = s.get(&path, Some(&b)).await;
        assert_eq!(status, 404, "{path} answered {status}");
        assert_eq!(body["code"], "SOURCE_NOT_FOUND");
    }

    // And B's own source list is empty, rather than showing A's.
    let (_, list) = s.get("/api/sources", Some(&b)).await;
    assert_eq!(list.as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn asking_a_question_streams_events_in_the_order_the_frontend_expects() {
    let url = skip_without_db!();
    let s = start(&url).await;
    let token = s.register(&email("ask")).await;
    let source_id = s.add_source(&token).await;

    s.mock.script(
        "how many orders",
        MockReply::tool(
            "run_sql",
            json!({"sql": "SELECT count(*) AS n FROM orders"}),
        ),
    );
    s.mock
        .script("4267", MockReply::text("There are 4,267 orders."));

    let events = s
        .ask(&token, &source_id, "how many orders are there?")
        .await;
    let names: Vec<&str> = events.iter().map(|(n, _)| n.as_str()).collect();

    assert_eq!(names.first(), Some(&"started"), "{names:?}");
    assert_eq!(names.last(), Some(&"finished"), "{names:?}");
    assert!(names.contains(&"routed"));
    assert!(names.contains(&"tool_finished"));

    // Every event carries the same `type` as its SSE name, which is what the
    // frontend switches on.
    for (name, data) in &events {
        assert_eq!(data["type"], name.as_str(), "{name}: {data}");
    }

    let finished = &events.last().unwrap().1;
    assert_eq!(finished["status"], "succeeded", "{finished}");
    assert_eq!(finished["answer"], "There are 4,267 orders.");
    assert_eq!(finished["sql_executed"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn a_run_is_readable_afterwards_with_its_steps_and_cost() {
    let url = skip_without_db!();
    let s = start(&url).await;
    let token = s.register(&email("run")).await;
    let source_id = s.add_source(&token).await;

    s.mock.script(
        "revenue",
        MockReply::tool(
            "run_sql",
            json!({"sql": "SELECT sum(total_vnd) AS revenue FROM orders"}),
        ),
    );
    s.mock
        .script("revenue", MockReply::text("4.7 billion VND."));

    let events = s.ask(&token, &source_id, "total revenue").await;
    let run_id = events[0].1["run_id"].as_str().expect("run id").to_string();

    // The persistence task runs alongside the stream; give it a moment to
    // drain, which is the same race a browser hitting "open run" would see.
    for _ in 0..60 {
        let (status, body) = s.get(&format!("/api/runs/{run_id}"), Some(&token)).await;
        if status == 200 && body["status"] == "succeeded" {
            assert_eq!(body["question"], "total revenue");
            assert!(body["steps"].as_array().unwrap().len() >= 2, "{body}");
            assert!(body["usage"]["tokens_in"].as_u64().unwrap() > 0);
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    }
    let (status, body) = s.get(&format!("/api/runs/{run_id}"), Some(&token)).await;
    panic!("the run was never recorded as finished: {status} {body}");
}

#[tokio::test]
async fn a_run_from_another_workspace_is_neither_readable_nor_cancellable() {
    let url = skip_without_db!();
    let s = start(&url).await;
    let a = s.register(&email("ra")).await;
    let b = s.register(&email("rb")).await;
    let source_id = s.add_source(&a).await;

    s.mock.script_any(MockReply::text("ok"));
    let events = s.ask(&a, &source_id, "anything").await;
    let run_id = events[0].1["run_id"].as_str().unwrap().to_string();

    let (status, _) = s.get(&format!("/api/runs/{run_id}"), Some(&b)).await;
    assert_eq!(status, 404);

    // A run id must not be enough to stop someone else's work.
    let (status, _) = s
        .post(&format!("/api/runs/{run_id}/cancel"), Some(&b), json!({}))
        .await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn an_empty_question_is_refused_before_a_model_is_called() {
    let url = skip_without_db!();
    let s = start(&url).await;
    let token = s.register(&email("empty")).await;
    let source_id = s.add_source(&token).await;

    let (status, body) = s
        .post(
            "/api/ask",
            Some(&token),
            json!({"question": "   ", "source_id": source_id}),
        )
        .await;
    assert_eq!(status, 422);
    assert_eq!(body["params"]["field"], "question");
}

#[tokio::test]
async fn a_verified_query_that_the_guardrails_would_refuse_is_not_stored() {
    let url = skip_without_db!();
    let s = start(&url).await;
    let token = s.register(&email("ver")).await;
    let source_id = s.add_source(&token).await;

    // A verified example is put in front of the model to imitate. Storing one
    // that cannot run teaches it to write SQL that cannot run.
    let (status, body) = s
        .post(
            "/api/verified",
            Some(&token),
            json!({"source_id": source_id, "question": "wipe it", "sql": "DELETE FROM orders"}),
        )
        .await;
    assert_eq!(status, 422, "{body}");
    assert_eq!(body["code"], "SQL_WRITE_BLOCKED");

    let (status, _) = s
        .post(
            "/api/verified",
            Some(&token),
            json!({"source_id": source_id, "question": "how many orders",
                   "sql": "SELECT count(*) FROM orders"}),
        )
        .await;
    assert_eq!(status, 200);
    let (status, list) = s.get("/api/verified", Some(&token)).await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(list.as_array().expect("a JSON array").len(), 1, "{list}");
}

#[tokio::test]
async fn marking_a_column_sensitive_masks_it_on_the_next_question() {
    let url = skip_without_db!();
    let s = start(&url).await;
    let token = s.register(&email("mask")).await;
    let source_id = s.add_source(&token).await;

    let (status, _) = s
        .post(
            &format!("/api/sources/{source_id}/schema/customers/email"),
            Some(&token),
            json!({"sensitive": true, "description": "Customer email"}),
        )
        .await;
    assert_eq!(status, 200);

    s.mock.script(
        "email",
        MockReply::tool(
            "run_sql",
            json!({"sql": "SELECT email FROM customers WHERE email <> '' LIMIT 3"}),
        ),
    );
    s.mock.script_any(MockReply::text("Masked."));

    let events = s
        .ask(&token, &source_id, "show me some email addresses")
        .await;
    let result = events
        .iter()
        .find_map(|(n, d)| (n == "tool_finished").then(|| d["result"].clone()))
        .expect("a result");

    // The connector is cached per source, so without invalidating that cache
    // the masking would only start after a restart — and the user would
    // believe the values were masked while they were not.
    assert_eq!(result["columns"][0]["masked"], true, "{result}");
    for row in result["rows"].as_array().unwrap() {
        assert!(row[0].as_str().unwrap().contains("***"), "{row}");
    }
}

#[tokio::test]
async fn usage_reports_zero_rather_than_failing_on_a_fresh_workspace() {
    let url = skip_without_db!();
    let s = start(&url).await;
    let token = s.register(&email("usage")).await;
    let (status, body) = s.get("/api/usage", Some(&token)).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["totals"]["runs"], 0);
    assert_eq!(body["totals"]["cost_usd"], 0.0);
    assert_eq!(body["latency"]["p50_ms"], 0);
}

#[tokio::test]
async fn a_viewer_may_ask_but_not_add_a_source() {
    let url = skip_without_db!();
    let s = start(&url).await;
    let admin = s.register(&email("adm")).await;
    let source_id = s.add_source(&admin).await;

    let pool = sqlx::PgPool::connect(&url).await.expect("connect");
    let me: Value = s.get("/api/me", Some(&admin)).await.1;
    let user_id: uuid::Uuid = me["user"]["id"].as_str().unwrap().parse().unwrap();
    sqlx::query("UPDATE memberships SET role = 'viewer' WHERE user_id = $1")
        .bind(user_id)
        .execute(&pool)
        .await
        .expect("demote");

    // The middleware reads the stored role, so a demotion takes effect on the
    // next request rather than at token expiry.
    let (status, body) = s.get("/api/me", Some(&admin)).await;
    assert_eq!(status, 200);
    assert_eq!(body["role"], "viewer");

    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../evals/datasets/clinic")
        .canonicalize()
        .unwrap();
    let (status, body) = s
        .post(
            "/api/sources",
            Some(&admin),
            json!({"name": "clinic", "config": {"kind": "files", "root": dir}}),
        )
        .await;
    assert_eq!(status, 403);
    assert_eq!(body["params"]["required_role"], "analyst");

    // But asking a question is still allowed.
    s.mock.script_any(MockReply::text("ok"));
    let events = s.ask(&admin, &source_id, "anything").await;
    assert_eq!(events.last().unwrap().0, "finished");
}

#[tokio::test]
async fn an_unparseable_body_is_a_client_error_rather_than_a_500() {
    let url = skip_without_db!();
    let s = start(&url).await;
    let r = s
        .client
        .post(format!("{}/api/auth/login", s.base))
        .header("content-type", "application/json")
        .body("{not json")
        .send()
        .await
        .expect("request");
    assert!(r.status().is_client_error(), "answered {}", r.status());
}

#[tokio::test]
async fn a_revoked_membership_invalidates_a_live_token() {
    let url = skip_without_db!();
    let s = start(&url).await;
    let token = s.register(&email("revoked")).await;
    let me: Value = s.get("/api/me", Some(&token)).await.1;
    let user_id: uuid::Uuid = me["user"]["id"].as_str().unwrap().parse().unwrap();

    let pool = sqlx::PgPool::connect(&url).await.expect("connect");
    sqlx::query("DELETE FROM memberships WHERE user_id = $1")
        .bind(user_id)
        .execute(&pool)
        .await
        .expect("revoke");

    // The token is still cryptographically valid and unexpired, so without
    // the membership check it would keep working until it expired.
    let (status, body) = s.get("/api/me", Some(&token)).await;
    assert_eq!(status, 401, "{body}");
}

#[tokio::test]
async fn an_unknown_api_path_is_a_json_404_even_when_a_web_bundle_is_served() {
    // The SPA fallback has to send unknown PAGE paths to index.html, because
    // the router is client-side. Applied to /api it hides every missing
    // route: the call gets HTML with a 200, the client parses it as JSON and
    // fails silently, and the screen sits on its loading skeleton.
    //
    // That is how a missing `GET /api/runs` reached a browser looking like a
    // successful request, with nothing in the console to say otherwise.
    let url = skip_without_db!();
    let s = start(&url).await;

    let dir = std::env::temp_dir().join(format!("quarry-web-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("tempdir");
    std::fs::write(
        dir.join("index.html"),
        "<!doctype html><title>Quarry</title>",
    )
    .expect("write index");

    let state = AppState::new(
        ServerConfig {
            bind: "127.0.0.1:0".into(),
            database_url: url.clone(),
            jwt_secret: "0123456789abcdef0123456789abcdef".into(),
            token_ttl_hours: 1,
            encryption_key: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".into(),
            allow_registration: true,
        },
        Arc::new(s.mock.config()),
    )
    .await
    .expect("state");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let serve_dir = dir.clone();
    tokio::spawn(async move {
        axum::serve(listener, quarry_api::app_with_web(state, &serve_dir))
            .await
            .expect("serve");
    });
    let client = reqwest::Client::new();

    // A page path the client router owns: index.html, so a deep link works.
    let page = client
        .get(format!("http://{addr}/runs"))
        .send()
        .await
        .expect("page");
    assert_eq!(page.status().as_u16(), 200);
    let page_body = page.text().await.expect("body");
    assert!(
        page_body.contains("<title>Quarry</title>"),
        "a deep link must serve the app: {page_body}"
    );

    // An API path with no route: a 404 the caller can act on.
    let missing = client
        .get(format!("http://{addr}/api/not-a-route"))
        .send()
        .await
        .expect("api");
    assert_eq!(missing.status().as_u16(), 404);
    let body = missing.text().await.expect("body");
    assert!(
        !body.contains("<!doctype"),
        "an API 404 must not be an HTML page: {body}"
    );
    let json: Value = serde_json::from_str(&body).expect("a JSON body");
    assert_eq!(json["code"], "NOT_FOUND", "{body}");

    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn the_run_history_lists_this_workspaces_runs_newest_first() {
    // The history screen's only endpoint. It did not exist: the client called
    // it, the SPA fallback answered with index.html, and the screen showed a
    // loading skeleton forever.
    let url = skip_without_db!();
    let s = start(&url).await;
    let token = s.register(&email("history")).await;

    let (status, empty) = s.get("/api/runs", Some(&token)).await;
    assert_eq!(status, 200, "{empty}");
    assert_eq!(
        empty.as_array().map(Vec::len),
        Some(0),
        "a new workspace has no runs"
    );

    let source_id = s.add_source(&token).await;
    s.mock.script_always(MockReply::text("4267 orders."));
    s.ask_and_settle(&token, &source_id, "how many orders are there?")
        .await;
    s.ask_and_settle(&token, &source_id, "how many customers are there?")
        .await;

    let (status, listed) = s.get("/api/runs", Some(&token)).await;
    assert_eq!(status, 200);
    let runs = listed.as_array().expect("a JSON array").clone();
    assert_eq!(runs.len(), 2, "both runs: {listed}");

    // Newest first, so the history screen opens on what just happened.
    assert_eq!(runs[0]["question"], "how many customers are there?");
    assert_eq!(runs[1]["question"], "how many orders are there?");

    // The fields the table renders. `status` is the one that was silently
    // empty until the enum was cast to text.
    for run in &runs {
        assert!(
            !run["status"].as_str().unwrap_or_default().is_empty(),
            "status must not be empty: {run}"
        );
        assert!(run["latency_ms"].is_number(), "latency: {run}");
        assert!(run["cost_usd"].is_number(), "cost: {run}");
        assert!(run["created_at"].is_string(), "created_at: {run}");
    }

    // Another workspace's runs are not in this list.
    let stranger = s.register(&email("stranger")).await;
    let (_, theirs) = s.get("/api/runs", Some(&stranger)).await;
    assert_eq!(
        theirs.as_array().map(Vec::len),
        Some(0),
        "a run must not cross the tenant boundary: {theirs}"
    );
}

#[tokio::test]
async fn usage_reports_a_real_cost_once_there_are_runs() {
    // The fresh-workspace test above never decodes a usage row, because there
    // are none — so it could not catch this: `cost_usd` is NUMERIC, sqlx
    // cannot decode NUMERIC into f64, and `unwrap_or(0.0)` turned that
    // failure into "every run was free" on every screen that showed a price.
    let url = skip_without_db!();
    let s = start(&url).await;
    let token = s.register(&email("usage")).await;
    let source_id = s.add_source(&token).await;

    s.mock.script_always(MockReply::text("4267 orders."));
    s.ask_and_settle(&token, &source_id, "how many orders are there?")
        .await;

    let (status, usage) = s.get("/api/usage", Some(&token)).await;
    assert_eq!(status, 200, "{usage}");

    let total = usage["totals"]["cost_usd"].as_f64().expect("a cost number");
    assert!(total > 0.0, "a priced model must cost something: {usage}");

    // The per-day and per-model breakdowns are the rows the fresh-workspace
    // test never reaches.
    let by_day = usage["by_day"].as_array().expect("by_day");
    assert_eq!(by_day.len(), 1, "one day of usage: {usage}");
    assert!(
        by_day[0]["cost_usd"].as_f64().unwrap_or(0.0) > 0.0,
        "{usage}"
    );

    let by_model = usage["by_model"].as_array().expect("by_model");
    assert_eq!(by_model.len(), 1, "one model used: {usage}");
    assert_eq!(by_model[0]["model"], "fast");
    assert!(
        by_model[0]["cost_usd"].as_f64().unwrap_or(0.0) > 0.0,
        "{usage}"
    );

    // And the same cost reaches the run's own record, through a different
    // query that had the same mask on it.
    let (_, runs) = s.get("/api/runs", Some(&token)).await;
    let run_cost = runs[0]["cost_usd"].as_f64().expect("a run cost");
    assert!(
        run_cost > 0.0,
        "the run history must show the cost too: {runs}"
    );

    let id = runs[0]["id"].as_str().expect("id");
    let (_, detail) = s.get(&format!("/api/runs/{id}"), Some(&token)).await;
    assert!(
        detail["cost_usd"].as_f64().unwrap_or(0.0) > 0.0,
        "the run detail must show the cost too: {detail}"
    );
}

#[tokio::test]
async fn an_error_reaches_the_client_with_the_parameters_its_sentence_needs() {
    // The backend never writes a user-facing sentence: it sends a stable code
    // and the values that fill it, and the frontend holds the wording in both
    // languages. That arrangement was broken at its last step — the agent's
    // events and the stored run carried the code and dropped the parameters,
    // so the UI had "Table {table} is not allowed" and nothing to put in it.
    //
    // Live and historical both, because one renderer draws both traces.
    let url = skip_without_db!();
    let s = start(&url).await;
    let token = s.register(&email("params")).await;
    let source_id = s.add_source(&token).await;

    // A table that exists in neither the allowlist nor the dataset, so the
    // guardrails refuse it with a code that has something to say.
    s.mock.script_always(MockReply::tool(
        "run_sql",
        json!({"sql": "SELECT * FROM payroll"}),
    ));
    let events = s.ask(&token, &source_id, "what is in payroll?").await;

    let failed = events
        .iter()
        .find(|(name, _)| name == "tool_failed")
        .map(|(_, data)| data.clone())
        .expect("a tool_failed event");
    assert_eq!(failed["code"], "SQL_TABLE_NOT_ALLOWED", "{failed}");
    let params = failed["params"]
        .as_object()
        .expect("the live event carries params");
    assert_eq!(
        params.get("table").and_then(|v| v.as_str()),
        Some("payroll"),
        "the parameter the sentence needs: {failed}"
    );

    // And the same thing after the fact, from the database.
    let run_id = events[0].1["run_id"].as_str().expect("run id").to_string();
    for _ in 0..60 {
        let (status, body) = s.get(&format!("/api/runs/{run_id}"), Some(&token)).await;
        if status == 200 && body["status"] != "running" {
            let step = body["steps"]
                .as_array()
                .expect("steps")
                .iter()
                .find(|s| s["error_code"] == "SQL_TABLE_NOT_ALLOWED")
                .unwrap_or_else(|| panic!("a failed step in the stored trace: {body}"));
            assert_eq!(
                step["error_params"]["table"].as_str(),
                Some("payroll"),
                "the stored step must carry them too: {step}"
            );
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    }
    panic!("the run never finished");
}

// ---- the approval path, end to end ----

#[tokio::test]
async fn with_no_output_target_the_model_is_never_offered_a_write_tool() {
    // The state every deployment starts in. Nothing to propose means the
    // approval screen cannot fill up, and the model is not even told the
    // capability exists.
    let url = skip_without_db!();
    let s = start(&url).await;
    let token = s.register(&email("nowrite")).await;
    let source_id = s.add_source(&token).await;
    s.mock
        .script_always(MockReply::text("There are 4,267 orders."));

    s.ask_and_settle(&token, &source_id, "How many orders are there?")
        .await;

    let tools = s
        .mock
        .last_request()
        .expect("a request reached the model")
        .get("tools")
        .cloned()
        .unwrap_or(json!([]));
    let names: Vec<String> = tools
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|t| {
                    t["function"]["name"]
                        .as_str()
                        .or_else(|| t["name"].as_str())
                        .map(String::from)
                })
                .collect()
        })
        .unwrap_or_default();
    assert!(
        !names.iter().any(|n| n == "append_rows"),
        "no write tool may be offered: {names:?}"
    );
    assert!(
        names.iter().any(|n| n == "run_sql"),
        "the read tools are still there: {names:?}"
    );
}

#[tokio::test]
async fn a_proposed_write_stops_the_run_and_lands_only_after_a_person_approves() {
    let url = skip_without_db!();
    let s = start_with(&url, |c| {
        c.outputs.targets = vec!["forecast_2027".into()];
    })
    .await;
    let token = s.register(&email("approve")).await;
    let source_id = s.add_source(&token).await;

    s.mock.script_always(MockReply::tool(
        "append_rows",
        json!({
            "target": "forecast_2027",
            "rows": [{"month": "2027-01", "units": 120}],
            "reason": "the forecast the analyst asked to record"
        }),
    ));

    let events = s
        .ask(
            &token,
            &source_id,
            "Record a forecast of 120 units for January 2027.",
        )
        .await;

    // The run stops and says what it is asking for.
    let approval = events
        .iter()
        .find(|(kind, _)| kind == "approval_required")
        .map(|(_, v)| v.clone())
        .unwrap_or_else(|| panic!("no approval was requested: {events:?}"));
    let action_id = approval["action_id"]
        .as_str()
        .expect("action id")
        .to_string();
    assert!(
        approval["summary"]
            .as_str()
            .unwrap_or_default()
            .contains("forecast_2027"),
        "the approver is told the destination: {approval}"
    );

    // Nothing has been written yet.
    let pending = s.action_once_recorded(&token, &action_id).await;
    assert_eq!(pending["status"], "pending", "{pending}");
    let (_, before) = s.get("/api/outputs", Some(&token)).await;
    assert_eq!(
        before.as_array().map(Vec::len),
        Some(0),
        "approval has not been given yet: {before}"
    );

    // A person approves.
    let (status, done) = s
        .post(
            &format!("/api/actions/{action_id}/approve"),
            Some(&token),
            json!({}),
        )
        .await;
    assert_eq!(status, 200, "{done}");
    assert_eq!(done["status"], "executed", "{done}");
    assert!(
        done["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("1 row"),
        "{done}"
    );

    // And only now does the row exist, attributed to that decision.
    let (status, outputs) = s
        .get("/api/outputs?target=forecast_2027", Some(&token))
        .await;
    assert_eq!(status, 200, "{outputs}");
    assert_eq!(outputs.as_array().map(Vec::len), Some(1), "{outputs}");
    assert_eq!(outputs[0]["row_data"]["units"], 120, "{outputs}");
    assert_eq!(outputs[0]["action_id"], action_id, "{outputs}");
}

#[tokio::test]
async fn a_write_to_a_destination_nobody_allowlisted_never_reaches_a_person() {
    // The approval dialog must not be the first line of defence: a target
    // nobody configured is refused while the model is still being answered.
    let url = skip_without_db!();
    let s = start_with(&url, |c| {
        c.outputs.targets = vec!["forecast_2027".into()];
    })
    .await;
    let token = s.register(&email("badtarget")).await;
    let source_id = s.add_source(&token).await;

    s.mock.script(
        "payroll",
        MockReply::tool(
            "append_rows",
            json!({"target": "payroll", "rows": [{"x": 1}], "reason": "no"}),
        ),
    );
    s.mock
        .script_always(MockReply::text("I cannot write to that destination."));

    let events = s.ask(&token, &source_id, "Append a payroll row.").await;

    assert!(
        !events.iter().any(|(k, _)| k == "approval_required"),
        "nobody should have been asked: {events:?}"
    );
    // The run ends rather than handing the refusal back for another try.
    // Deliberate: retrying would let a model enumerate destinations until it
    // found one that was allowed.
    let finished = events
        .iter()
        .find(|(k, _)| k == "finished")
        .map(|(_, v)| v.clone())
        .unwrap_or_else(|| panic!("no outcome: {events:?}"));
    assert_eq!(finished["status"], "failed", "{finished}");
    assert_eq!(
        finished["error_code"], "WRITE_TARGET_NOT_ALLOWED",
        "{finished}"
    );
    assert_eq!(
        finished["error_params"]["target"], "payroll",
        "the refusal names what was asked for: {finished}"
    );
    let (_, outputs) = s.get("/api/outputs", Some(&token)).await;
    assert_eq!(outputs.as_array().map(Vec::len), Some(0), "{outputs}");
}

// ---- the three controls that used to be configuration only ----

#[tokio::test]
async fn a_user_over_the_rate_limit_gets_a_429_and_another_user_does_not() {
    let url = skip_without_db!();
    // Two requests a minute, so the third is over budget.
    let s = start_with(&url, |c| c.server.rate_limit_rpm = 2).await;
    let a = s.register(&email("rl-a")).await;
    let b = s.register(&email("rl-b")).await;

    for i in 0..2 {
        let (status, body) = s.get("/api/runs", Some(&a)).await;
        assert_eq!(status, 200, "request {i}: {body}");
    }
    let (status, body) = s.get("/api/runs", Some(&a)).await;
    assert_eq!(status, 429, "{body}");
    assert_eq!(body["code"], "RATE_LIMITED", "{body}");

    // Keyed on the user, so one person spending their minute does not
    // throttle anybody else — the reason it is not keyed on the address.
    let (status, body) = s.get("/api/runs", Some(&b)).await;
    assert_eq!(status, 200, "the other user is untouched: {body}");
}

#[tokio::test]
async fn the_rate_limit_is_off_at_zero() {
    let url = skip_without_db!();
    let s = start_with(&url, |c| c.server.rate_limit_rpm = 0).await;
    let token = s.register(&email("rl-off")).await;
    for i in 0..30 {
        let (status, body) = s.get("/api/runs", Some(&token)).await;
        assert_eq!(status, 200, "request {i}: {body}");
    }
}

#[tokio::test]
async fn a_workspace_at_its_daily_cap_cannot_ask_another_question() {
    let url = skip_without_db!();
    let s = start_with(&url, |c| {
        c.server.daily_question_cap = 1;
        // Out of the way, so what is being measured is the daily cap.
        c.server.rate_limit_rpm = 0;
    })
    .await;
    let token = s.register(&email("cap")).await;
    let source_id = s.add_source(&token).await;
    s.mock
        .script_always(MockReply::text("There are 4,267 orders."));

    s.ask_and_settle(&token, &source_id, "How many orders are there?")
        .await;

    let (status, body) = s
        .post(
            "/api/ask",
            Some(&token),
            json!({"source_id": source_id, "question": "And how many customers?"}),
        )
        .await;
    assert_eq!(status, 429, "{body}");
    assert_eq!(body["code"], "RATE_LIMITED", "{body}");
    assert_eq!(body["params"]["cap"], "1", "{body}");
    assert_eq!(body["params"]["window"], "24h", "{body}");
}

#[tokio::test]
async fn the_daily_cap_is_off_at_zero_which_is_the_default() {
    let url = skip_without_db!();
    let s = start(&url).await;
    assert_eq!(s.mock.config().server.daily_question_cap, 0);
    let token = s.register(&email("cap-off")).await;
    let source_id = s.add_source(&token).await;
    s.mock.script_always(MockReply::text("4,267."));

    for i in 0..3 {
        let (status, body) = s
            .post(
                "/api/ask",
                Some(&token),
                json!({"source_id": source_id, "question": format!("Question {i}?")}),
            )
            .await;
        assert_eq!(status, 200, "question {i}: {body}");
    }
}

#[tokio::test]
async fn with_no_cors_origins_no_site_is_allowed_to_read_a_response() {
    let url = skip_without_db!();
    let s = start(&url).await;
    let r = s
        .client
        .get(format!("{}/api/health", s.base))
        .header("Origin", "https://evil.example")
        .send()
        .await
        .expect("sent");
    // The request itself is fine — CORS is enforced by the browser, by the
    // absence of this header. What matters is that it is absent.
    assert!(
        r.headers().get("access-control-allow-origin").is_none(),
        "no origin may be allowed by default: {:?}",
        r.headers()
    );
}

#[tokio::test]
async fn only_a_named_origin_is_allowed() {
    let url = skip_without_db!();
    let s = start_with(&url, |c| {
        c.server.cors_origins = vec!["https://app.example.com".into()]
    })
    .await;

    let allowed = s
        .client
        .get(format!("{}/api/health", s.base))
        .header("Origin", "https://app.example.com")
        .send()
        .await
        .expect("sent");
    assert_eq!(
        allowed
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("https://app.example.com")
    );

    let refused = s
        .client
        .get(format!("{}/api/health", s.base))
        .header("Origin", "https://evil.example")
        .send()
        .await
        .expect("sent");
    assert!(
        refused
            .headers()
            .get("access-control-allow-origin")
            .is_none(),
        "an origin nobody named stays out: {:?}",
        refused.headers()
    );
}
