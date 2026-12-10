//! Retrieval against a real Postgres with pgvector.
//!
//! Skips without `QUARRY_TEST_DATABASE_URL`. Both ranking modes are exercised:
//! vector search through the HNSW index, and the lexical fallback with no
//! embedder at all.

use std::sync::Arc;

use quarry_core::{ColumnDescriptor, Config, LlmProvider, SourceId, TableDescriptor, WorkspaceId};
use quarry_llm::Gateway;
use quarry_llm::mock::MockModelServer;
use quarry_retrieval::search::MatchKind;
use quarry_retrieval::{Retriever, SchemaIndexer};
use sqlx::AssertSqlSafe;
use sqlx::postgres::{PgPool, PgPoolOptions};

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

/// A fresh workspace row per test, so tests do not see each other's entries.
async fn workspace(pool: &PgPool, slug: &str) -> WorkspaceId {
    let id = WorkspaceId::new();
    sqlx::query("INSERT INTO workspaces (id, name, slug) VALUES ($1, $2, $3)")
        .bind(id.as_uuid())
        .bind(slug)
        .bind(format!("{slug}-{}", id.as_uuid()))
        .execute(pool)
        .await
        .expect("insert workspace");
    id
}

async fn source(pool: &PgPool, ws: WorkspaceId, name: &str) -> SourceId {
    let id = SourceId::new();
    sqlx::query(
        "INSERT INTO sources (id, workspace_id, name, kind, config_encrypted) \
         VALUES ($1, $2, $3, 'postgres', 'x')",
    )
    .bind(id.as_uuid())
    .bind(ws.as_uuid())
    .bind(format!("{name}-{}", id.as_uuid()))
    .execute(pool)
    .await
    .expect("insert source");
    id
}

fn col(name: &str, ty: &str, desc: Option<&str>) -> ColumnDescriptor {
    ColumnDescriptor {
        description: desc.map(str::to_string),
        ..ColumnDescriptor::new(name, ty)
    }
}

/// Enough tables to be past the "send the whole schema" threshold, so ranking
/// is actually exercised.
fn wide_schema() -> Vec<TableDescriptor> {
    let mut tables = vec![
        TableDescriptor {
            schema: "public".into(),
            name: "orders".into(),
            description: Some("One row per order line. Doanh thu theo kênh bán.".into()),
            approx_rows: Some(4267),
            columns: vec![
                col("order_id", "bigint", None),
                col("total_vnd", "bigint", Some("Order revenue in VND")),
                col("channel", "text", Some("Sales channel: web, store or app")),
            ],
        },
        TableDescriptor {
            schema: "public".into(),
            name: "patients".into(),
            description: Some("Pseudonymous patient records".into()),
            approx_rows: Some(520),
            columns: vec![
                col("patient_id", "bigint", None),
                col("birth_year", "bigint", None),
                col("phone", "text", Some("Contact phone")),
            ],
        },
        TableDescriptor {
            schema: "public".into(),
            name: "inventory".into(),
            description: Some("Stock on hand per SKU per warehouse. Tồn kho theo kho.".into()),
            approx_rows: Some(360),
            columns: vec![
                col("sku_id", "bigint", None),
                col("on_hand", "bigint", Some("Units in stock")),
            ],
        },
    ];
    // Filler, so the schema is wide enough that retrieval must choose.
    for i in 0..14 {
        tables.push(TableDescriptor {
            schema: "public".into(),
            name: format!("audit_log_{i}"),
            description: Some("Internal audit trail".into()),
            approx_rows: Some(10),
            columns: vec![col("id", "bigint", None), col("payload", "jsonb", None)],
        });
    }
    tables
}

async fn pool(url: &str) -> PgPool {
    PgPoolOptions::new()
        .max_connections(4)
        .connect(url)
        .await
        .expect("connect")
}

async fn embedding_gateway(mock: &MockModelServer) -> Arc<Gateway> {
    let yaml = serde_json::to_string(&serde_json::json!({
        "models": [{
            "name": "embed", "protocol": "openai",
            "base_url": mock.openai_base_url(), "model": "mock-embed"
        }],
        "routing": {"default": "embed", "embeddings": "embed"},
        "cache": {"enabled": false}
    }))
    .unwrap();
    Arc::new(Gateway::new(Arc::new(Config::from_yaml(&yaml).expect("config"))).expect("gateway"))
}

#[tokio::test]
async fn a_small_schema_is_sent_whole_instead_of_being_filtered() {
    let url = skip_without_db!();
    let pool = pool(&url).await;
    let ws = workspace(&pool, "small").await;
    let src = source(&pool, ws, "s").await;

    let tables = wide_schema().into_iter().take(3).collect::<Vec<_>>();
    SchemaIndexer::new(&pool)
        .sync(ws, src, &tables)
        .await
        .expect("sync");

    let found = Retriever::new(&pool)
        .search(ws, Some(src), "how many orders?", 5)
        .await
        .expect("search");
    assert_eq!(found.len(), 3, "all three tables come back");
    assert!(found.iter().all(|m| m.how == MatchKind::WholeSchema));
}

#[tokio::test]
async fn lexical_ranking_finds_the_right_table_without_any_model() {
    let url = skip_without_db!();
    let pool = pool(&url).await;
    let ws = workspace(&pool, "lexical").await;
    let src = source(&pool, ws, "s").await;
    SchemaIndexer::new(&pool)
        .sync(ws, src, &wide_schema())
        .await
        .expect("sync");

    // No provider at all: this is the air-gapped install with no embedder.
    let found = Retriever::new(&pool)
        .search(ws, Some(src), "revenue by sales channel", 3)
        .await
        .expect("search");

    assert!(!found.is_empty(), "lexical ranking must return something");
    assert_eq!(
        found[0].table.name,
        "orders",
        "got {:?}",
        found.iter().map(|m| &m.table.name).collect::<Vec<_>>()
    );
    assert_eq!(found[0].how, MatchKind::Lexical);
    // The returned table carries every column, because the model needs them
    // all to write a correct query.
    assert_eq!(found[0].table.columns.len(), 3);
}

#[tokio::test]
async fn a_vietnamese_question_finds_the_table_with_a_vietnamese_description() {
    let url = skip_without_db!();
    let pool = pool(&url).await;
    let ws = workspace(&pool, "vi").await;
    let src = source(&pool, ws, "s").await;
    SchemaIndexer::new(&pool)
        .sync(ws, src, &wide_schema())
        .await
        .expect("sync");

    let found = Retriever::new(&pool)
        .search(ws, Some(src), "tồn kho theo kho", 3)
        .await
        .expect("search");
    assert_eq!(found[0].table.name, "inventory");

    // And without tone marks, which is how people actually type.
    let untoned = Retriever::new(&pool)
        .search(ws, Some(src), "ton kho theo kho", 3)
        .await
        .expect("search");
    assert_eq!(untoned[0].table.name, "inventory");
}

#[tokio::test]
async fn vector_ranking_runs_through_pgvector() {
    let url = skip_without_db!();
    let mock = MockModelServer::start().await;
    let gw = embedding_gateway(&mock).await;
    let pool = pool(&url).await;
    let ws = workspace(&pool, "vector").await;
    let src = source(&pool, ws, "s").await;

    let provider: &dyn LlmProvider = gw.as_ref();
    let report = SchemaIndexer::new(&pool)
        .with_embeddings(provider)
        .sync(ws, src, &wide_schema())
        .await
        .expect("sync with embeddings");
    assert!(report.embedded > 0, "vectors were written");

    let found = Retriever::new(&pool)
        .with_embeddings(provider)
        .search(ws, Some(src), "orders channel revenue", 3)
        .await
        .expect("search");

    assert!(!found.is_empty());
    assert_eq!(
        found[0].how,
        MatchKind::Vector,
        "the pgvector path was used"
    );
    // The mock embedder hashes tokens, so shared words land near each other —
    // enough to assert the ranking plumbing, not the semantics.
    assert_eq!(found[0].table.name, "orders");
    assert!(
        found[0].score > 0.0 && found[0].score <= 1.0,
        "score {}",
        found[0].score
    );
}

#[tokio::test]
async fn re_syncing_drops_a_removed_column_and_keeps_a_human_description() {
    let url = skip_without_db!();
    let pool = pool(&url).await;
    let ws = workspace(&pool, "resync").await;
    let src = source(&pool, ws, "s").await;
    let indexer = SchemaIndexer::new(&pool);

    let mut tables = vec![TableDescriptor {
        schema: "public".into(),
        name: "orders".into(),
        description: None,
        approx_rows: Some(10),
        columns: vec![
            col("order_id", "bigint", None),
            col("legacy_code", "text", None),
            col("total_vnd", "bigint", None),
        ],
    }];
    indexer.sync(ws, src, &tables).await.expect("first sync");

    // A human writes a description, which is the most valuable content here.
    indexer
        .set_description(
            src,
            "orders",
            "total_vnd",
            Some("Order revenue, VND"),
            Some("Doanh thu"),
        )
        .await
        .expect("set description");
    indexer
        .mark_sensitive(src, "orders", "order_id", true)
        .await
        .expect("mark");

    // The column is dropped from the real database, then we re-sync.
    tables[0].columns.retain(|c| c.name != "legacy_code");
    let report = indexer.sync(ws, src, &tables).await.expect("second sync");
    assert_eq!(
        report.columns_removed, 1,
        "the dropped column is gone from the index"
    );

    let found = Retriever::new(&pool)
        .search(ws, Some(src), "revenue", 5)
        .await
        .expect("search");
    let orders = &found[0].table;
    assert!(
        !orders.columns.iter().any(|c| c.name == "legacy_code"),
        "a removed column must not linger in the prompt"
    );
    let total = orders
        .columns
        .iter()
        .find(|c| c.name == "total_vnd")
        .expect("total_vnd");
    assert_eq!(
        total.description.as_deref(),
        Some("Order revenue, VND"),
        "re-reading the database must not wipe a human's description"
    );
    assert!(
        orders
            .columns
            .iter()
            .find(|c| c.name == "order_id")
            .unwrap()
            .sensitive,
        "an admin's sensitive flag must survive a re-sync"
    );
    assert_eq!(
        indexer.sensitive_columns(src).await.expect("sensitive"),
        vec!["order_id"]
    );
}

#[tokio::test]
async fn verified_examples_come_back_for_a_similar_question() {
    let url = skip_without_db!();
    let pool = pool(&url).await;
    let ws = workspace(&pool, "verified").await;
    let src = source(&pool, ws, "s").await;
    let r = Retriever::new(&pool);

    r.save_verified(
        ws,
        src,
        "revenue by channel last month",
        "SELECT channel, sum(total_vnd) FROM orders GROUP BY channel",
        "en-US",
        None,
    )
    .await
    .expect("save");
    r.save_verified(
        ws,
        src,
        "how many patients",
        "SELECT count(*) FROM patients",
        "en-US",
        None,
    )
    .await
    .expect("save");

    let found = r
        .similar_verified(ws, Some(src), "revenue by channel this quarter", 3)
        .await
        .expect("search");
    assert!(
        !found.is_empty(),
        "a near-identical question must find its example"
    );
    assert!(
        found[0].sql.contains("GROUP BY channel"),
        "got {:?}",
        found[0]
    );

    // An unrelated question gets nothing rather than a misleading example.
    let none = r
        .similar_verified(ws, Some(src), "what is the weather", 3)
        .await
        .expect("search");
    assert!(
        none.is_empty(),
        "a weak match is worse than no match: {none:?}"
    );
}

#[tokio::test]
async fn indexing_still_succeeds_when_the_embedder_is_down() {
    let url = skip_without_db!();
    let pool = pool(&url).await;
    let ws = workspace(&pool, "embedfail").await;
    let src = source(&pool, ws, "s").await;

    // A gateway pointed at a port with nothing on it.
    let yaml = serde_json::to_string(&serde_json::json!({
        "models": [{"name": "embed", "protocol": "openai",
                    "base_url": "http://127.0.0.1:1/v1", "model": "nope", "timeout_s": 1}],
        "routing": {"default": "embed", "embeddings": "embed"},
        "cache": {"enabled": false}
    }))
    .unwrap();
    let gw = Gateway::new(Arc::new(Config::from_yaml(&yaml).unwrap())).unwrap();
    let provider: &dyn LlmProvider = &gw;

    // Adding a source must not fail because an embedder is unreachable.
    let report = SchemaIndexer::new(&pool)
        .with_embeddings(provider)
        .sync(ws, src, &wide_schema())
        .await
        .expect("sync must succeed without the embedder");
    assert!(report.columns_upserted > 0);

    // And search still works, having fallen back to lexical.
    let found = Retriever::new(&pool)
        .with_embeddings(provider)
        .search(ws, Some(src), "revenue by channel", 3)
        .await
        .expect("search");
    assert_eq!(found[0].table.name, "orders");
    assert_eq!(found[0].how, MatchKind::Lexical);
}

#[tokio::test]
async fn one_workspace_never_sees_another_workspaces_schema() {
    let url = skip_without_db!();
    let pool = pool(&url).await;
    let a = workspace(&pool, "tenant-a").await;
    let b = workspace(&pool, "tenant-b").await;
    let src_a = source(&pool, a, "s").await;
    let src_b = source(&pool, b, "s").await;

    SchemaIndexer::new(&pool)
        .sync(a, src_a, &wide_schema())
        .await
        .expect("sync a");
    SchemaIndexer::new(&pool)
        .sync(
            b,
            src_b,
            &[TableDescriptor {
                schema: "public".into(),
                name: "secret_salaries".into(),
                description: Some("payroll".into()),
                approx_rows: Some(1),
                columns: vec![col("amount", "numeric", None)],
            }],
        )
        .await
        .expect("sync b");

    // Searching workspace A with no source filter must not reach B's tables.
    let found = Retriever::new(&pool)
        .search(a, None, "salaries payroll amount", 10)
        .await
        .expect("search");
    assert!(
        !found.iter().any(|m| m.table.name == "secret_salaries"),
        "tenant isolation broken: {:?}",
        found.iter().map(|m| &m.table.name).collect::<Vec<_>>()
    );
}

/// Keep the import used even when every test above skips.
#[allow(dead_code)]
fn _assert_sql_safe_is_used(_: AssertSqlSafe<String>) {}
