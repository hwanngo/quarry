//! Finding the tables a question is about.
//!
//! Ranking has two modes behind one interface:
//!
//! * **vector** — cosine distance in pgvector, when an embedding model is
//!   configured. The index is HNSW with `vector_cosine_ops`, matching the
//!   `<=>` operator this query uses, so the index is actually used.
//! * **lexical** — bilingual token overlap computed in Rust over the indexed
//!   rows. No model, no network. An air-gapped install still gets retrieval.
//!
//! Scores are per column; tables are ranked by their best column, because a
//! question usually names one column of a table ("revenue") and the agent
//! needs the whole table.

use std::collections::HashMap;

use quarry_core::{
    ColumnDescriptor, ErrorCode, LlmProvider, QuarryError, Result, SourceId, TableDescriptor,
    WorkspaceId,
};
use serde::Serialize;
use sqlx::{PgPool, Row};

use crate::lexical;

/// A candidate table, with the score that got it here.
#[derive(Debug, Clone, Serialize)]
pub struct TableMatch {
    pub source_id: SourceId,
    pub table: TableDescriptor,
    pub score: f32,
    pub how: MatchKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchKind {
    Vector,
    Lexical,
    /// Returned because the schema is small enough to send whole — below the
    /// threshold, retrieval is pure overhead and risks dropping the one table
    /// the question needs.
    WholeSchema,
}

/// A confirmed question/SQL pair, used as a few-shot example.
#[derive(Debug, Clone, Serialize)]
pub struct VerifiedExample {
    pub question: String,
    pub sql: String,
    pub score: f32,
}

/// Below this many tables, send the whole schema: cheaper than being wrong.
const WHOLE_SCHEMA_BELOW: usize = 12;

#[derive(Debug)]
pub struct Retriever<'a> {
    pool: &'a PgPool,
    provider: Option<&'a dyn LlmProvider>,
}

impl<'a> Retriever<'a> {
    pub fn new(pool: &'a PgPool) -> Self {
        Self {
            pool,
            provider: None,
        }
    }

    pub fn with_embeddings(mut self, provider: &'a dyn LlmProvider) -> Self {
        self.provider = Some(provider);
        self
    }

    /// Candidate tables for a question, best first.
    pub async fn search(
        &self,
        workspace_id: WorkspaceId,
        source_id: Option<SourceId>,
        question: &str,
        limit: usize,
    ) -> Result<Vec<TableMatch>> {
        let rows = self.load_entries(workspace_id, source_id).await?;
        if rows.is_empty() {
            return Ok(vec![]);
        }

        let tables = group_into_tables(&rows);

        // A small schema goes in whole. Retrieval on 6 tables can only lose
        // information, and the token cost is trivial.
        if tables.len() <= WHOLE_SCHEMA_BELOW {
            return Ok(tables
                .into_iter()
                .map(|(source_id, table)| TableMatch {
                    source_id,
                    table,
                    score: 1.0,
                    how: MatchKind::WholeSchema,
                })
                .collect());
        }

        // Vector ranking first, if we have an embedder that answers.
        if let Some(provider) = self.provider {
            match provider.embed(&[question.to_string()]).await {
                Ok(v) if v.len() == 1 && v[0].len() == crate::EMBEDDING_DIM => {
                    return self
                        .vector_search(workspace_id, source_id, &v[0], limit)
                        .await;
                }
                Ok(_) => tracing::warn!("embedder returned an unexpected shape; using lexical"),
                Err(e) => tracing::warn!(error = %e, "embedding failed; using lexical"),
            }
        }

        Ok(rank_lexically(question, tables, &rows, limit))
    }

    /// Cosine nearest neighbours, aggregated to tables.
    async fn vector_search(
        &self,
        workspace_id: WorkspaceId,
        source_id: Option<SourceId>,
        query: &[f32],
        limit: usize,
    ) -> Result<Vec<TableMatch>> {
        // `<=>` is cosine distance, matching the HNSW index's
        // vector_cosine_ops. Take more columns than tables wanted, since many
        // hits collapse into the same table.
        let rows = sqlx::query(
            r#"
            SELECT source_id, table_schema, table_name, column_name, data_type,
                   nullable, primary_key, references_to, description, sensitive,
                   approx_rows,
                   1 - (embedding <=> $3) AS similarity
              FROM schema_entries
             WHERE workspace_id = $1
               AND ($2::uuid IS NULL OR source_id = $2)
               AND embedding IS NOT NULL
             ORDER BY embedding <=> $3
             LIMIT $4
            "#,
        )
        .bind(workspace_id.as_uuid())
        .bind(source_id.map(|s| s.as_uuid()))
        .bind(pgvector::Vector::from(query.to_vec()))
        .bind((limit * 12) as i64)
        .fetch_all(self.pool)
        .await
        .map_err(|e| QuarryError::new(ErrorCode::Internal).detail(e))?;

        let mut best: HashMap<(SourceId, String, String), f32> = HashMap::new();
        for r in &rows {
            let key = entry_key(r);
            let sim: f32 = r.try_get::<f64, _>("similarity").unwrap_or(0.0) as f32;
            best.entry(key)
                .and_modify(|s| *s = s.max(sim))
                .or_insert(sim);
        }

        // The ranked columns name the tables; load each table whole, because
        // the model needs every column to write a correct query.
        let mut ranked: Vec<((SourceId, String, String), f32)> = best.into_iter().collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        ranked.truncate(limit);

        let all = self.load_entries(workspace_id, source_id).await?;
        let tables = group_into_tables(&all);
        let mut out = Vec::new();
        for ((sid, schema, name), score) in ranked {
            if let Some((_, table)) = tables
                .iter()
                .find(|(s, t)| *s == sid && t.schema == schema && t.name == name)
            {
                out.push(TableMatch {
                    source_id: sid,
                    table: table.clone(),
                    score,
                    how: MatchKind::Vector,
                });
            }
        }
        Ok(out)
    }

    /// Verified question/SQL pairs that resemble this question.
    ///
    /// These are the strongest signal available: a human has confirmed this
    /// exact shape of question against this exact schema.
    pub async fn similar_verified(
        &self,
        workspace_id: WorkspaceId,
        source_id: Option<SourceId>,
        question: &str,
        limit: usize,
    ) -> Result<Vec<VerifiedExample>> {
        // Vector path when available.
        if let Some(provider) = self.provider
            && let Ok(v) = provider.embed(&[question.to_string()]).await
            && v.first().is_some_and(|e| e.len() == crate::EMBEDDING_DIM)
        {
            let rows = sqlx::query(
                r#"
                SELECT question, sql, 1 - (embedding <=> $3) AS similarity
                  FROM verified_queries
                 WHERE workspace_id = $1
                   AND ($2::uuid IS NULL OR source_id = $2)
                   AND embedding IS NOT NULL
                 ORDER BY embedding <=> $3
                 LIMIT $4
                "#,
            )
            .bind(workspace_id.as_uuid())
            .bind(source_id.map(|s| s.as_uuid()))
            .bind(pgvector::Vector::from(v[0].clone()))
            .bind(limit as i64)
            .fetch_all(self.pool)
            .await
            .map_err(|e| QuarryError::new(ErrorCode::Internal).detail(e))?;

            return Ok(rows
                .iter()
                .map(|r| VerifiedExample {
                    question: r.try_get("question").unwrap_or_default(),
                    sql: r.try_get("sql").unwrap_or_default(),
                    score: r.try_get::<f64, _>("similarity").unwrap_or(0.0) as f32,
                })
                .collect());
        }

        // Lexical path: pull a bounded candidate set and score in Rust.
        let rows = sqlx::query(
            r#"
            SELECT question, sql FROM verified_queries
             WHERE workspace_id = $1 AND ($2::uuid IS NULL OR source_id = $2)
             ORDER BY use_count DESC, created_at DESC
             LIMIT 500
            "#,
        )
        .bind(workspace_id.as_uuid())
        .bind(source_id.map(|s| s.as_uuid()))
        .fetch_all(self.pool)
        .await
        .map_err(|e| QuarryError::new(ErrorCode::Internal).detail(e))?;

        let q = lexical::tokens(question);
        let mut scored: Vec<VerifiedExample> = rows
            .iter()
            .map(|r| {
                let question: String = r.try_get("question").unwrap_or_default();
                VerifiedExample {
                    score: lexical::score(&q, &question),
                    question,
                    sql: r.try_get("sql").unwrap_or_default(),
                }
            })
            // A weak match is worse than none: an irrelevant example steers
            // the model wrong and costs tokens.
            .filter(|e| e.score > 0.25)
            .collect();
        scored.sort_by(|a, b| b.score.total_cmp(&a.score));
        scored.truncate(limit);
        Ok(scored)
    }

    /// Record a confirmed question/SQL pair.
    pub async fn save_verified(
        &self,
        workspace_id: WorkspaceId,
        source_id: SourceId,
        question: &str,
        sql: &str,
        locale: &str,
        verified_by: Option<uuid::Uuid>,
    ) -> Result<()> {
        let embedding = match self.provider {
            Some(p) => p.embed(&[question.to_string()]).await.ok().and_then(|v| {
                v.into_iter()
                    .next()
                    .filter(|e| e.len() == crate::EMBEDDING_DIM)
            }),
            None => None,
        };

        sqlx::query(
            r#"
            INSERT INTO verified_queries
              (id, workspace_id, source_id, question, sql, locale, verified_by, embedding)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8)
            "#,
        )
        .bind(uuid::Uuid::now_v7())
        .bind(workspace_id.as_uuid())
        .bind(source_id.as_uuid())
        .bind(question)
        .bind(sql)
        .bind(locale)
        .bind(verified_by)
        .bind(embedding.map(pgvector::Vector::from))
        .execute(self.pool)
        .await
        .map_err(|e| QuarryError::new(ErrorCode::Internal).detail(e))?;
        Ok(())
    }

    async fn load_entries(
        &self,
        workspace_id: WorkspaceId,
        source_id: Option<SourceId>,
    ) -> Result<Vec<sqlx::postgres::PgRow>> {
        sqlx::query(
            r#"
            SELECT source_id, table_schema, table_name, column_name, data_type,
                   nullable, primary_key, references_to, table_description,
                   description, description_vi, sensitive, approx_rows
              FROM schema_entries
             WHERE workspace_id = $1 AND ($2::uuid IS NULL OR source_id = $2)
             ORDER BY source_id, table_schema, table_name, column_name
            "#,
        )
        .bind(workspace_id.as_uuid())
        .bind(source_id.map(|s| s.as_uuid()))
        .fetch_all(self.pool)
        .await
        .map_err(|e| QuarryError::new(ErrorCode::Internal).detail(e))
    }
}

fn entry_key(r: &sqlx::postgres::PgRow) -> (SourceId, String, String) {
    (
        SourceId::from(r.try_get::<uuid::Uuid, _>("source_id").unwrap_or_default()),
        r.try_get("table_schema").unwrap_or_default(),
        r.try_get("table_name").unwrap_or_default(),
    )
}

/// Column rows back into table descriptors.
fn group_into_tables(rows: &[sqlx::postgres::PgRow]) -> Vec<(SourceId, TableDescriptor)> {
    let mut out: Vec<(SourceId, TableDescriptor)> = Vec::new();
    for r in rows {
        let (source_id, schema, name) = entry_key(r);
        let column = ColumnDescriptor {
            name: r.try_get("column_name").unwrap_or_default(),
            data_type: r.try_get("data_type").unwrap_or_default(),
            nullable: r.try_get("nullable").unwrap_or(true),
            primary_key: r.try_get("primary_key").unwrap_or(false),
            references: r.try_get("references_to").ok().flatten(),
            description: r.try_get("description").ok().flatten(),
            sensitive: r.try_get("sensitive").unwrap_or(false),
        };
        match out.last_mut() {
            Some((sid, t)) if *sid == source_id && t.schema == schema && t.name == name => {
                t.columns.push(column);
            }
            _ => out.push((
                source_id,
                TableDescriptor {
                    schema,
                    name,
                    // The table comment the connector read. Without this the
                    // model loses the one sentence explaining what the table
                    // is for, and a Vietnamese description never matches a
                    // Vietnamese question.
                    description: r.try_get("table_description").ok().flatten(),
                    approx_rows: r.try_get("approx_rows").ok().flatten(),
                    columns: vec![column],
                },
            )),
        }
    }
    out
}

/// Score each table by its best-matching column, then by the table name.
fn rank_lexically(
    question: &str,
    tables: Vec<(SourceId, TableDescriptor)>,
    rows: &[sqlx::postgres::PgRow],
    limit: usize,
) -> Vec<TableMatch> {
    let q = lexical::tokens(question);

    // Bilingual descriptions, keyed by table, so a Vietnamese question can
    // match a Vietnamese description the English one does not carry.
    let mut extra_text: HashMap<(String, String), String> = HashMap::new();
    for r in rows {
        let (_, schema, name) = entry_key(r);
        let entry = extra_text.entry((schema, name)).or_default();
        for field in ["table_description", "description", "description_vi"] {
            if let Ok(Some(d)) = r.try_get::<Option<String>, _>(field) {
                entry.push(' ');
                entry.push_str(&d);
            }
        }
    }

    let mut scored: Vec<TableMatch> = tables
        .into_iter()
        .map(|(source_id, table)| {
            let mut text = table.qualified_name();
            if let Some(d) = &table.description {
                text.push(' ');
                text.push_str(d);
            }
            for c in &table.columns {
                text.push(' ');
                text.push_str(&c.name);
                if let Some(d) = &c.description {
                    text.push(' ');
                    text.push_str(d);
                }
            }
            if let Some(extra) = extra_text.get(&(table.schema.clone(), table.name.clone())) {
                text.push_str(extra);
            }
            // The table name counts twice: a question naming the table is the
            // clearest signal there is.
            let name_score = lexical::score(&q, &table.name);
            let body_score = lexical::score(&q, &text);
            TableMatch {
                source_id,
                score: 0.5 * name_score + 0.5 * body_score,
                table,
                how: MatchKind::Lexical,
            }
        })
        .collect();

    scored.sort_by(|a, b| b.score.total_cmp(&a.score));
    // Drop zero-score tables: sending an unrelated table wastes context and
    // invites the model to join it in for no reason.
    scored.retain(|m| m.score > 0.0);
    scored.truncate(limit);
    scored
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_whole_schema_threshold_covers_the_sample_datasets() {
        // Each sample dataset has three or four tables, so questions against
        // them see the whole schema and retrieval cannot drop the one table
        // the question needed. Ranking is tested against a wider schema in
        // tests/retrieval.rs.
        const { assert!(WHOLE_SCHEMA_BELOW >= 4) };
        assert_eq!(WHOLE_SCHEMA_BELOW, 12);
    }
}
