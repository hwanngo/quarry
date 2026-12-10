//! The validator.
//!
//! Every decision is made on the parsed AST. The checks, in order:
//!
//! 1. it parses at all (a parse failure is handed back to the model verbatim)
//! 2. exactly one statement — `; DROP TABLE` is two
//! 3. the statement is a read: `SELECT`, or `EXPLAIN`/`WITH` over a read
//! 4. no write hidden inside a CTE (`WITH x AS (DELETE … RETURNING *)`)
//! 5. no `SELECT … INTO`, no `FOR UPDATE` lock
//! 6. no blocked function anywhere in the tree
//! 7. every referenced relation is on the workspace allowlist (CTE names and
//!    aliases are not relations and are excluded)
//! 8. a `LIMIT` is present, or one is added
//!
//! The rewritten SQL is produced by printing the AST back out, so what runs is
//! what was inspected — not the original string with a suffix glued on.

use std::collections::HashSet;
use std::ops::ControlFlow;

use quarry_core::{ErrorCode, QuarryError, Result};
use sqlparser::ast::{
    Expr, LimitClause, Query, SetExpr, Statement, TableFactor, Value, ValueWithSpan, Visit, Visitor,
};
use sqlparser::parser::Parser;

use crate::policy::{BLOCKED_FUNCTIONS, SqlPolicy};

/// SQL that passed every check, plus what we learned on the way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedSql {
    /// What to execute. May differ from the input: a `LIMIT` is added when the
    /// model omitted one.
    pub sql: String,
    /// Relations the query reads, lower-cased. Recorded on the step so a run
    /// can be audited for which tables it touched.
    pub tables: Vec<String>,
    /// `true` when the sandbox added the `LIMIT`. The agent tells the user, so
    /// a capped result is never presented as a complete one.
    pub limit_added: bool,
    pub row_limit: usize,
    pub timeout_ms: u64,
}

/// Validate and, if needed, rewrite one statement.
pub fn validate(sql: &str, policy: &SqlPolicy) -> Result<ValidatedSql> {
    let dialect = policy.dialect.parser();
    let mut statements = Parser::parse_sql(dialect.as_ref(), sql).map_err(|e| {
        // The message goes back to the model, which repairs its own SQL from
        // it far more often than not.
        QuarryError::new(ErrorCode::SqlParseFailed).detail(e.to_string())
    })?;

    if statements.is_empty() {
        return Err(QuarryError::new(ErrorCode::SqlParseFailed).detail("no statement found"));
    }
    if statements.len() > 1 {
        // `SELECT 1; DROP TABLE orders` is the oldest trick there is.
        return Err(QuarryError::new(ErrorCode::SqlMultipleStatements)
            .param("count", statements.len())
            .detail("send exactly one statement"));
    }

    let statement = statements.remove(0);

    if policy.enforce_select_only {
        ensure_read_only(&statement)?;
    }

    let mut inspector = Inspector::default();
    let _ = statement.visit(&mut inspector);
    if let Some(err) = inspector.error {
        return Err(err);
    }

    // CTE names and table aliases are not relations and must not be checked
    // against the allowlist — `WITH recent AS (...) SELECT * FROM recent`
    // references `recent`, which exists only inside the query.
    let tables: Vec<String> = inspector
        .relations
        .iter()
        .filter(|t| !inspector.local_names.contains(&bare(t)))
        .cloned()
        .collect();

    if !policy.allowlist.is_unrestricted() {
        for t in &tables {
            if !policy.allowlist.allows_table(t) {
                return Err(QuarryError::new(ErrorCode::SqlTableNotAllowed)
                    .param("table", t)
                    .detail(format!(
                        "table '{t}' is not registered for this workspace; \
                         call list_sources or describe_table to see what is"
                    )));
            }
        }
    }

    // Reject system catalogs even without an allowlist: a question about
    // business data never needs pg_authid, and reading it leaks role names
    // and password hashes.
    for t in &tables {
        let b = bare(t);
        if b.starts_with("pg_")
            || t.starts_with("pg_catalog.")
            || t.starts_with("information_schema.")
        {
            return Err(QuarryError::new(ErrorCode::SqlTableNotAllowed)
                .param("table", t)
                .detail("system catalogs are not readable; use describe_table instead"));
        }
    }

    let (statement, limit_added) = apply_limit(statement, policy);

    Ok(ValidatedSql {
        sql: statement.to_string(),
        tables,
        limit_added,
        row_limit: policy.row_limit,
        timeout_ms: policy.timeout_ms,
    })
}

fn bare(name: &str) -> String {
    name.rsplit_once('.')
        .map_or(name, |(_, b)| b)
        .to_lowercase()
}

/// Only reads. `EXPLAIN` is allowed because it is how the agent checks a plan
/// before running an expensive query; `EXPLAIN ANALYZE` is not, because it
/// executes the statement.
fn ensure_read_only(statement: &Statement) -> Result<()> {
    match statement {
        Statement::Query(q) => ensure_query_is_read_only(q),
        Statement::Explain {
            analyze, statement, ..
        } => {
            if *analyze {
                return Err(QuarryError::new(ErrorCode::SqlWriteBlocked)
                    .param("statement", "EXPLAIN ANALYZE")
                    .detail("EXPLAIN ANALYZE executes the query; use plain EXPLAIN"));
            }
            ensure_read_only(statement)
        }
        other => {
            let kind = statement_kind(other);
            Err(QuarryError::new(ErrorCode::SqlWriteBlocked)
                .param("statement", kind)
                .detail(format!(
                    "only read-only SELECT statements are allowed; got {kind}"
                )))
        }
    }
}

fn ensure_query_is_read_only(q: &Query) -> Result<()> {
    // Postgres allows data-modifying CTEs. They parse as a `Query` whose
    // `with` holds an INSERT/UPDATE/DELETE, so a naive "is it a Query?" check
    // would wave a write straight through.
    if let Some(with) = &q.with {
        for cte in &with.cte_tables {
            ensure_query_is_read_only(&cte.query)?;
        }
    }
    if !q.locks.is_empty() {
        return Err(QuarryError::new(ErrorCode::SqlWriteBlocked)
            .param("statement", "FOR UPDATE")
            .detail("locking clauses are not allowed on a read-only connection"));
    }
    ensure_set_expr_is_read_only(&q.body)
}

fn ensure_set_expr_is_read_only(body: &SetExpr) -> Result<()> {
    match body {
        SetExpr::Select(select) => {
            if select.into.is_some() {
                return Err(QuarryError::new(ErrorCode::SqlWriteBlocked)
                    .param("statement", "SELECT INTO")
                    .detail("SELECT ... INTO creates a table"));
            }
            Ok(())
        }
        SetExpr::Query(q) => ensure_query_is_read_only(q),
        SetExpr::SetOperation { left, right, .. } => {
            ensure_set_expr_is_read_only(left)?;
            ensure_set_expr_is_read_only(right)
        }
        SetExpr::Values(_) | SetExpr::Table(_) => Ok(()),
        SetExpr::Insert(_) | SetExpr::Update(_) | SetExpr::Delete(_) | SetExpr::Merge(_) => {
            Err(QuarryError::new(ErrorCode::SqlWriteBlocked)
                .param("statement", "DML in CTE")
                .detail("a data-modifying statement is not allowed, including inside a CTE"))
        }
    }
}

fn statement_kind(s: &Statement) -> &'static str {
    match s {
        Statement::Insert(_) => "INSERT",
        Statement::Update { .. } => "UPDATE",
        Statement::Delete(_) => "DELETE",
        Statement::Drop { .. } => "DROP",
        Statement::Truncate { .. } => "TRUNCATE",
        Statement::AlterTable { .. } => "ALTER TABLE",
        Statement::CreateTable(_) => "CREATE TABLE",
        Statement::CreateView { .. } => "CREATE VIEW",
        Statement::CreateFunction(_) => "CREATE FUNCTION",
        Statement::Grant { .. } => "GRANT",
        Statement::Revoke { .. } => "REVOKE",
        Statement::Copy { .. } => "COPY",
        Statement::Call(_) => "CALL",
        Statement::Set(_) => "SET",
        Statement::Commit { .. } | Statement::Rollback { .. } => "transaction control",
        _ => "a non-SELECT statement",
    }
}

/// Collects relations, local names and blocked functions in one pass.
#[derive(Debug, Default)]
struct Inspector {
    relations: Vec<String>,
    /// CTE names and table aliases: identifiers that are not real relations.
    local_names: HashSet<String>,
    error: Option<QuarryError>,
}

impl Visitor for Inspector {
    type Break = ();

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
        if let Some(with) = &query.with {
            for cte in &with.cte_tables {
                self.local_names.insert(cte.alias.name.value.to_lowercase());
            }
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_table_factor(&mut self, tf: &TableFactor) -> ControlFlow<()> {
        match tf {
            TableFactor::Table {
                name, alias, args, ..
            } => {
                let full = name
                    .0
                    .iter()
                    .map(|p| p.to_string().trim_matches('"').to_lowercase())
                    .collect::<Vec<_>>()
                    .join(".");
                // A table-valued function in FROM position (`read_csv(...)`,
                // `generate_series(...)`): check it as a function, not a table.
                if args.is_some() {
                    self.check_function_name(&bare(&full));
                } else {
                    self.relations.push(full);
                }
                if let Some(a) = alias {
                    self.local_names.insert(a.name.value.to_lowercase());
                }
            }
            TableFactor::Derived { alias: Some(a), .. }
            | TableFactor::NestedJoin { alias: Some(a), .. } => {
                self.local_names.insert(a.name.value.to_lowercase());
            }
            _ => {}
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
        if let Expr::Function(f) = expr {
            let name = f
                .name
                .0
                .last()
                .map(|p| p.to_string().trim_matches('"').to_lowercase())
                .unwrap_or_default();
            // Nested calls such as `length(pg_read_file(…))` are reached by
            // the visitor's own recursion into the argument expressions.
            self.check_function_name(&name);
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_value(&mut self, value: &ValueWithSpan) -> ControlFlow<()> {
        // A literal holding SQL is data, not a statement — we do not try to
        // parse it. But `pg_sleep` reached through a cast of a string literal
        // (`'pg_sleep(10)'::regprocedure`) is worth catching.
        if let Value::SingleQuotedString(s) = &value.value {
            let lowered = s.to_lowercase();
            if lowered.contains("::regprocedure") || lowered.contains("::regproc") {
                self.error.get_or_insert_with(|| {
                    QuarryError::new(ErrorCode::SqlFunctionBlocked)
                        .param("function", "regproc cast")
                        .detail("casting a string to regproc can invoke a function")
                });
            }
        }
        ControlFlow::Continue(())
    }
}

impl Inspector {
    fn check_function_name(&mut self, name: &str) {
        if BLOCKED_FUNCTIONS.contains(&name) {
            self.error.get_or_insert_with(|| {
                QuarryError::new(ErrorCode::SqlFunctionBlocked)
                    .param("function", name)
                    .detail(format!(
                        "function '{name}' is not allowed; it can read files, \
                         reach the network, or stall the server"
                    ))
            });
        }
    }
}

/// Add `LIMIT` when there is none, or tighten one that is above the cap.
fn apply_limit(statement: Statement, policy: &SqlPolicy) -> (Statement, bool) {
    if !policy.auto_limit {
        return (statement, false);
    }
    let Statement::Query(mut query) = statement else {
        // EXPLAIN returns a handful of rows; nothing to cap.
        return (statement, false);
    };

    let existing = match &query.limit_clause {
        Some(LimitClause::LimitOffset {
            limit: Some(expr), ..
        }) => literal_u64(expr),
        Some(LimitClause::OffsetCommaLimit { limit, .. }) => literal_u64(limit),
        _ => None,
    };

    match existing {
        // The model already asked for fewer rows than the cap: leave it alone,
        // its `LIMIT 10` is part of the answer's meaning.
        Some(n) if n <= policy.row_limit as u64 => (Statement::Query(query), false),
        // Above the cap, or a non-literal expression: replace it.
        _ => {
            let had_some = query.limit_clause.is_some();
            query.limit_clause = Some(LimitClause::LimitOffset {
                limit: Some(Expr::value(Value::Number(
                    policy.row_limit.to_string(),
                    false,
                ))),
                offset: match query.limit_clause.take() {
                    Some(LimitClause::LimitOffset { offset, .. }) => offset,
                    _ => None,
                },
                limit_by: vec![],
            });
            (
                Statement::Query(query),
                !had_some || existing.is_none() || existing.unwrap_or(0) > policy.row_limit as u64,
            )
        }
    }
}

fn literal_u64(expr: &Expr) -> Option<u64> {
    match expr {
        Expr::Value(v) => match &v.value {
            Value::Number(n, _) => n.parse().ok(),
            _ => None,
        },
        _ => None,
    }
}
