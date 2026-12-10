//! Writing the schema into `schema_entries`.
//!
//! Indexing is idempotent: re-syncing a source upserts each column and deletes
//! the rows for columns that no longer exist, so a renamed column does not
//! linger in the prompt forever. Human-written descriptions are preserved
//! across a re-sync — they are the most valuable content in the table and
//! re-reading a database would otherwise wipe them.

use quarry_core::{
    ErrorCode, LlmProvider, QuarryError, Result, SourceId, TableDescriptor, WorkspaceId,
};
use sqlx::{PgPool, Row};

use crate::EMBEDDING_DIM;

#[derive(Debug, Clone, Copy, Default)]
pub struct SyncReport {
    pub tables: usize,
    pub columns_upserted: usize,
    pub columns_removed: usize,
    pub embedded: usize,
}

#[derive(Debug)]
pub struct SchemaIndexer<'a> {
    pool: &'a PgPool,
    /// Absent in an install with no embedding model; indexing still happens
    /// and search falls back to lexical ranking.
    provider: Option<&'a dyn LlmProvider>,
}

impl<'a> SchemaIndexer<'a> {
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

    /// Text that represents one column to the embedder and to the lexical
    /// scorer. Includes the table name, because "total" alone is meaningless
    /// and "orders total_vnd" is not.
    pub fn embed_text(table: &TableDescriptor, column_index: usize) -> String {
        let c = &table.columns[column_index];
        let mut s = format!("{} {} {}", table.qualified_name(), c.name, c.data_type);
        if let Some(d) = &table.description {
            s.push(' ');
            s.push_str(d);
        }
        if let Some(d) = &c.description {
            s.push(' ');
            s.push_str(d);
        }
        if let Some(r) = &c.references {
            s.push_str(" references ");
            s.push_str(r);
        }
        s
    }

    /// Upsert every column of every table, then drop rows for columns that
    /// have gone.
    pub async fn sync(
        &self,
        workspace_id: WorkspaceId,
        source_id: SourceId,
        tables: &[TableDescriptor],
    ) -> Result<SyncReport> {
        let mut report = SyncReport {
            tables: tables.len(),
            ..Default::default()
        };

        // Embed in one batch per sync rather than per column: a 200-table
        // schema is thousands of columns, and one request per column would be
        // both slow and, on a paid embedder, expensive.
        let mut texts: Vec<String> = Vec::new();
        for t in tables {
            for i in 0..t.columns.len() {
                texts.push(Self::embed_text(t, i));
            }
        }

        let embeddings: Vec<Option<Vec<f32>>> = match self.provider {
            Some(p) if !texts.is_empty() => match p.embed(&texts).await {
                Ok(vectors) => {
                    report.embedded = vectors.len();
                    vectors
                        .into_iter()
                        .map(|v| {
                            // A model returning a different width than the
                            // column would fail every insert; better to index
                            // without vectors and let search fall back.
                            if v.len() == EMBEDDING_DIM {
                                Some(v)
                            } else {
                                None
                            }
                        })
                        .collect()
                }
                Err(e) => {
                    // An embedder being down must not block adding a source.
                    tracing::warn!(error = %e, "embedding failed; indexing without vectors");
                    vec![None; texts.len()]
                }
            },
            _ => vec![None; texts.len()],
        };

        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| QuarryError::new(ErrorCode::Internal).detail(e))?;

        let mut cursor = 0usize;
        let mut seen: Vec<(String, String, String)> = Vec::new();

        for t in tables {
            for c in &t.columns {
                let embedding = embeddings.get(cursor).cloned().flatten();
                cursor += 1;

                sqlx::query(
                    r#"
                    INSERT INTO schema_entries (
                      id, workspace_id, source_id, table_schema, table_name, column_name,
                      data_type, nullable, primary_key, references_to, table_description,
                      description, sensitive, approx_rows, embedding, updated_at
                    )
                    VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15, now())
                    ON CONFLICT (source_id, table_schema, table_name, column_name)
                    DO UPDATE SET
                      data_type     = EXCLUDED.data_type,
                      nullable      = EXCLUDED.nullable,
                      primary_key   = EXCLUDED.primary_key,
                      references_to = EXCLUDED.references_to,
                      table_description = COALESCE(
                        EXCLUDED.table_description, schema_entries.table_description
                      ),
                      -- A description typed by a human is worth more than one
                      -- re-read from the database, so only fill a blank.
                      description   = COALESCE(schema_entries.description, EXCLUDED.description),
                      -- Likewise the sensitive flag: an admin's choice sticks.
                      sensitive     = schema_entries.sensitive OR EXCLUDED.sensitive,
                      approx_rows   = EXCLUDED.approx_rows,
                      embedding     = COALESCE(EXCLUDED.embedding, schema_entries.embedding),
                      updated_at    = now()
                    "#,
                )
                .bind(uuid::Uuid::now_v7())
                .bind(workspace_id.as_uuid())
                .bind(source_id.as_uuid())
                .bind(&t.schema)
                .bind(&t.name)
                .bind(&c.name)
                .bind(&c.data_type)
                .bind(c.nullable)
                .bind(c.primary_key)
                .bind(&c.references)
                .bind(&t.description)
                .bind(&c.description)
                .bind(c.sensitive)
                .bind(t.approx_rows)
                .bind(embedding.map(pgvector::Vector::from))
                .execute(&mut *tx)
                .await
                .map_err(|e| QuarryError::new(ErrorCode::Internal).detail(e))?;

                report.columns_upserted += 1;
                seen.push((t.schema.clone(), t.name.clone(), c.name.clone()));
            }
        }

        // Remove columns that no longer exist. Done inside the same
        // transaction so a failed sync leaves the old index intact rather
        // than a half-deleted one.
        let schemas: Vec<String> = seen.iter().map(|(s, _, _)| s.clone()).collect();
        let names: Vec<String> = seen.iter().map(|(_, t, _)| t.clone()).collect();
        let columns: Vec<String> = seen.iter().map(|(_, _, c)| c.clone()).collect();

        let removed = sqlx::query(
            r#"
            DELETE FROM schema_entries
            WHERE source_id = $1
              AND (table_schema, table_name, column_name) NOT IN (
                SELECT * FROM unnest($2::text[], $3::text[], $4::text[])
              )
            "#,
        )
        .bind(source_id.as_uuid())
        .bind(&schemas)
        .bind(&names)
        .bind(&columns)
        .execute(&mut *tx)
        .await
        .map_err(|e| QuarryError::new(ErrorCode::Internal).detail(e))?;
        report.columns_removed = removed.rows_affected() as usize;

        sqlx::query("UPDATE sources SET schema_synced_at = now(), status = 'ready' WHERE id = $1")
            .bind(source_id.as_uuid())
            .execute(&mut *tx)
            .await
            .map_err(|e| QuarryError::new(ErrorCode::Internal).detail(e))?;

        tx.commit()
            .await
            .map_err(|e| QuarryError::new(ErrorCode::Internal).detail(e))?;

        tracing::info!(
            source_id = %source_id,
            tables = report.tables,
            upserted = report.columns_upserted,
            removed = report.columns_removed,
            embedded = report.embedded,
            "schema indexed"
        );
        Ok(report)
    }

    /// Set or clear a human description. Kept here so the preservation rule in
    /// `sync` has exactly one counterpart that may overwrite it.
    pub async fn set_description(
        &self,
        source_id: SourceId,
        table: &str,
        column: &str,
        description: Option<&str>,
        description_vi: Option<&str>,
    ) -> Result<()> {
        let affected = sqlx::query(
            r#"
            UPDATE schema_entries
               SET description = $4, description_vi = $5, updated_at = now()
             WHERE source_id = $1 AND table_name = $2 AND column_name = $3
            "#,
        )
        .bind(source_id.as_uuid())
        .bind(table)
        .bind(column)
        .bind(description)
        .bind(description_vi)
        .execute(self.pool)
        .await
        .map_err(|e| QuarryError::new(ErrorCode::Internal).detail(e))?;

        if affected.rows_affected() == 0 {
            return Err(QuarryError::new(ErrorCode::NotFound)
                .param("table", table)
                .param("column", column));
        }
        Ok(())
    }

    pub async fn mark_sensitive(
        &self,
        source_id: SourceId,
        table: &str,
        column: &str,
        sensitive: bool,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE schema_entries SET sensitive = $4, updated_at = now() \
             WHERE source_id = $1 AND table_name = $2 AND column_name = $3",
        )
        .bind(source_id.as_uuid())
        .bind(table)
        .bind(column)
        .bind(sensitive)
        .execute(self.pool)
        .await
        .map_err(|e| QuarryError::new(ErrorCode::Internal).detail(e))?;
        Ok(())
    }

    /// Sensitive column names for a source, pushed into the connector so
    /// masking happens at the lowest layer.
    pub async fn sensitive_columns(&self, source_id: SourceId) -> Result<Vec<String>> {
        let rows = sqlx::query(
            "SELECT DISTINCT column_name FROM schema_entries \
             WHERE source_id = $1 AND sensitive",
        )
        .bind(source_id.as_uuid())
        .fetch_all(self.pool)
        .await
        .map_err(|e| QuarryError::new(ErrorCode::Internal).detail(e))?;
        Ok(rows
            .iter()
            .filter_map(|r| r.try_get("column_name").ok())
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quarry_core::ColumnDescriptor;

    fn orders() -> TableDescriptor {
        TableDescriptor {
            schema: "public".into(),
            name: "orders".into(),
            description: Some("One row per order line".into()),
            approx_rows: Some(4267),
            columns: vec![
                ColumnDescriptor {
                    description: Some("Order total in VND".into()),
                    ..ColumnDescriptor::new("total_vnd", "bigint")
                },
                ColumnDescriptor {
                    references: Some("customers.customer_id".into()),
                    ..ColumnDescriptor::new("customer_id", "bigint")
                },
            ],
        }
    }

    #[test]
    fn embed_text_carries_the_table_name_not_just_the_column() {
        // "total" on its own is meaningless; the table is what disambiguates.
        let t = orders();
        let text = SchemaIndexer::embed_text(&t, 0);
        assert!(text.contains("orders"));
        assert!(text.contains("total_vnd"));
        assert!(text.contains("Order total in VND"));
        assert!(text.contains("One row per order line"));
    }

    #[test]
    fn embed_text_includes_the_foreign_key_so_joins_are_discoverable() {
        let t = orders();
        let text = SchemaIndexer::embed_text(&t, 1);
        assert!(
            text.contains("references customers.customer_id"),
            "got {text:?}"
        );
    }
}
