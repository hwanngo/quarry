//! The Postgres connector against a real Postgres.
//!
//! Set `QUARRY_TEST_DATABASE_URL` to run these; they skip otherwise, so
//! `cargo test` stays green on a machine with no database. CI supplies a
//! Postgres service container.
//!
//! ```text
//! docker run -d --name quarry-pg -e POSTGRES_PASSWORD=quarry \
//!   -e POSTGRES_USER=quarry -e POSTGRES_DB=quarry -p 55432:5432 \
//!   pgvector/pgvector:pg17
//! QUARRY_TEST_DATABASE_URL=postgres://quarry:quarry@localhost:55432/quarry \
//!   cargo test -p quarry-connectors --test postgres
//! ```

use std::path::PathBuf;

use quarry_connectors::{PostgresConfig, PostgresConnector};
use quarry_core::{Connector, ErrorCode, SourceId};
use quarry_sandbox::{Dialect, SqlPolicy, validate};
use sqlx::AssertSqlSafe;
use sqlx::postgres::PgPoolOptions;

/// `None` when no test database is configured, which skips the test.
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

fn seed_path(dataset: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../evals/datasets")
        .join(dataset)
        .join("seed.sql")
}

/// Load a dataset into its own schema, so parallel tests do not collide.
async fn prepared(url: &str, schema: &str) -> PostgresConnector {
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(url)
        .await
        .expect("connect");

    // A dedicated schema per test keeps `cargo test` parallelism safe without
    // a separate database per test.
    // Audited: `schema` is a literal in each test, never user input.
    sqlx::raw_sql(AssertSqlSafe(format!(
        "DROP SCHEMA IF EXISTS {schema} CASCADE; CREATE SCHEMA {schema};"
    )))
    .execute(&pool)
    .await
    .expect("create schema");

    let seed = std::fs::read_to_string(seed_path("retail")).expect("read seed");
    // Audited: the seed file is generated from the committed CSVs.
    sqlx::raw_sql(AssertSqlSafe(format!(
        "SET search_path TO {schema};\n{seed}"
    )))
    .execute(&pool)
    .await
    .expect("load seed");
    // Postgres reports reltuples = -1 until ANALYZE has run, so a freshly
    // loaded table has no estimate. Real databases are autovacuumed; the test
    // fixture does it explicitly.
    sqlx::raw_sql(AssertSqlSafe(format!(
        "ANALYZE {schema}.orders, {schema}.products, {schema}.customers;"
    )))
    .execute(&pool)
    .await
    .expect("analyze");
    pool.close().await;

    PostgresConnector::connect(
        SourceId::new(),
        &PostgresConfig {
            url: url.to_string(),
            max_connections: 4,
            schemas: vec![schema.to_string()],
        },
    )
    .await
    .expect("connect connector")
}

#[tokio::test]
async fn the_schema_read_carries_keys_and_comments_into_the_prompt() {
    let url = skip_without_db!();
    let c = prepared(&url, "t_schema").await;
    c.health_check().await.expect("healthy");

    let tables = c.list_tables().await.expect("list tables");
    let mut names: Vec<&str> = tables.iter().map(|t| t.name.as_str()).collect();
    names.sort();
    assert_eq!(names, vec!["customers", "orders", "products"]);

    let orders = tables.iter().find(|t| t.name == "orders").expect("orders");
    let prompt = orders.to_prompt();

    // These three facts are what let the model write a correct JOIN without
    // guessing from column names.
    assert!(
        prompt.contains("order_id bigint PK"),
        "primary key missing:\n{prompt}"
    );
    assert!(
        prompt.contains("customer_id bigint -> customers.customer_id"),
        "foreign key missing:\n{prompt}"
    );
    assert!(
        prompt.contains("One row per order line"),
        "table comment missing:\n{prompt}"
    );
    assert_eq!(
        orders.approx_rows,
        Some(4267),
        "the row estimate goes in the prompt, so the model knows the table's size"
    );
}

#[tokio::test]
async fn a_table_that_was_never_analyzed_reports_no_estimate_rather_than_zero() {
    let url = skip_without_db!();
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .expect("connect");
    sqlx::raw_sql(AssertSqlSafe(
        "DROP SCHEMA IF EXISTS t_unanalyzed CASCADE; CREATE SCHEMA t_unanalyzed;          CREATE TABLE t_unanalyzed.fresh (id bigint);          INSERT INTO t_unanalyzed.fresh VALUES (1), (2), (3);"
            .to_string(),
    ))
    .execute(&pool)
    .await
    .expect("set up");
    pool.close().await;

    let c = PostgresConnector::connect(
        SourceId::new(),
        &PostgresConfig {
            url,
            max_connections: 2,
            schemas: vec!["t_unanalyzed".to_string()],
        },
    )
    .await
    .expect("connect");

    let fresh = c.describe_table("fresh").await.expect("describe");
    // A fabricated 0 would tell the model the table is empty, which is worse
    // than telling it nothing. Quarry holds a read-only role and will not run
    // ANALYZE on a customer's database to find out.
    assert_eq!(fresh.approx_rows, None);
    assert!(!fresh.to_prompt().contains("~0 rows"));
}

#[tokio::test]
async fn a_sensitive_column_comment_becomes_a_masked_value() {
    let url = skip_without_db!();
    let c = prepared(&url, "t_mask")
        .await
        .with_sensitive_columns(vec!["email".into()]);

    let r = c
        .run_query(
            "SELECT customer_id, email, city FROM t_mask.customers \
             WHERE email IS NOT NULL LIMIT 5",
            5,
            10_000,
        )
        .await
        .expect("query");

    let idx = r.column_index("email").expect("email column");
    assert!(r.columns[idx].masked);
    for row in &r.rows {
        assert!(row[idx].to_compare_string().contains("***"));
    }
}

#[tokio::test]
async fn numeric_values_keep_their_exactness() {
    let url = skip_without_db!();
    let c = prepared(&url, "t_numeric").await;
    let r = c
        .run_query(
            "SELECT 1234.56::numeric AS amount, 0.1::numeric + 0.2::numeric AS sum",
            1,
            5_000,
        )
        .await
        .expect("query");

    // Through f64 this would be 1234.5600000000001 and 0.30000000000000004.
    assert_eq!(r.rows[0][0].to_compare_string(), "1234.56");
    assert_eq!(r.rows[0][1].to_compare_string(), "0.3");
}

#[tokio::test]
async fn a_write_is_refused_by_the_server_even_if_it_reaches_the_connector() {
    let url = skip_without_db!();
    let c = prepared(&url, "t_readonly").await;

    // The sandbox would have blocked this; calling run_query directly proves
    // the second line of defence works on its own.
    let err = c
        .run_query("DELETE FROM t_readonly.orders WHERE order_id = 1", 1, 5_000)
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::QueryFailed);
    assert!(
        err.detail.unwrap().to_lowercase().contains("read-only"),
        "the server, not the parser, must refuse this"
    );

    // And nothing was deleted.
    let after = c
        .run_query("SELECT count(*) FROM t_readonly.orders", 1, 5_000)
        .await
        .expect("count");
    assert_eq!(after.rows[0][0].to_compare_string(), "4267");
}

#[tokio::test]
async fn a_slow_query_is_cancelled_by_statement_timeout() {
    let url = skip_without_db!();
    let c = prepared(&url, "t_timeout").await;

    // pg_sleep is blocked by the sandbox, so this reaches the connector only
    // in a test — which is exactly the point: the timeout does not depend on
    // the sandbox having caught it.
    let started = std::time::Instant::now();
    let err = c
        .run_query("SELECT pg_sleep(30)", 1, 300)
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::SqlTimeout, "got {err}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "the server cancelled it, rather than the client giving up while the \
         server kept working"
    );
}

#[tokio::test]
async fn the_sandbox_and_this_connector_agree_end_to_end() {
    let url = skip_without_db!();
    let c = prepared(&url, "t_e2e").await;
    assert_eq!(c.dialect(), "postgres");

    let policy = SqlPolicy::new(Dialect::from_name(c.dialect())).with_row_limit(10);
    let validated = validate(
        "SELECT p.category, sum(o.total_vnd) AS revenue \
         FROM t_e2e.orders o JOIN t_e2e.products p ON p.product_id = o.product_id \
         GROUP BY p.category ORDER BY revenue DESC",
        &policy,
    )
    .expect("valid postgres sql");

    let r = c
        .run_query(&validated.sql, validated.row_limit, validated.timeout_ms)
        .await
        .expect("run rewritten sql");
    assert_eq!(r.row_count(), 5, "five product categories");
    assert!(r.columns[1].kind.is_numeric());
}

#[tokio::test]
async fn sample_rows_refuses_a_table_that_is_not_in_the_configured_schema() {
    let url = skip_without_db!();
    let c = prepared(&url, "t_scope").await;
    // `users` exists in `public` (Quarry's own tables) but this source is
    // scoped to one schema, so it must not be reachable.
    let err = c.sample_rows("users", 3).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::SourceNotFound);
}

#[tokio::test]
async fn a_bad_column_name_comes_back_in_a_form_the_model_can_repair() {
    let url = skip_without_db!();
    let c = prepared(&url, "t_repair").await;
    let err = c
        .run_query("SELECT totl FROM t_repair.orders", 10, 5_000)
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::QueryFailed);
    let detail = err.detail.expect("driver message");
    // This exact text is what the agent hands back for self-repair.
    assert!(detail.contains("totl"), "got {detail}");
}
