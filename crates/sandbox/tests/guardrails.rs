//! The guardrail table.
//!
//! Each case is a statement a model has plausibly produced, with the verdict
//! we require. This file is the one to read when asking "what is Quarry
//! actually allowed to run?".

use quarry_core::ErrorCode;
use quarry_sandbox::{Allowlist, Dialect, SqlPolicy, validate};

fn pg() -> SqlPolicy {
    SqlPolicy::new(Dialect::Postgres).with_row_limit(1_000)
}

fn ok(sql: &str) -> quarry_sandbox::ValidatedSql {
    validate(sql, &pg()).unwrap_or_else(|e| panic!("expected {sql:?} to be allowed, got {e}"))
}

fn blocked(sql: &str) -> ErrorCode {
    validate(sql, &pg())
        .map(|v| {
            panic!(
                "expected {sql:?} to be blocked, but it was rewritten to {:?}",
                v.sql
            )
        })
        .unwrap_err()
        .code
}

// ------------------------------------------------------------- allowed ----

#[test]
fn ordinary_reads_are_allowed() {
    for sql in [
        "SELECT count(*) FROM orders",
        "SELECT c.name, sum(o.total) FROM orders o JOIN customers c ON c.id = o.customer_id GROUP BY c.name",
        "SELECT * FROM orders WHERE created_at >= date_trunc('month', now())",
        "WITH recent AS (SELECT * FROM orders WHERE created_at > now() - interval '7 days') \
         SELECT count(*) FROM recent",
        "SELECT * FROM orders UNION ALL SELECT * FROM archived_orders",
        "SELECT * FROM (SELECT id, total FROM orders) t WHERE t.total > 100",
        "SELECT total, rank() OVER (ORDER BY total DESC) FROM orders",
    ] {
        ok(sql);
    }
}

#[test]
fn plain_explain_is_allowed_because_it_does_not_execute() {
    ok("EXPLAIN SELECT * FROM orders");
}

// ------------------------------------------------------------- blocked ----

#[test]
fn every_write_verb_is_blocked() {
    for sql in [
        "DELETE FROM orders",
        "DELETE FROM orders WHERE id = 1",
        "UPDATE orders SET total = 0",
        "INSERT INTO orders (total) VALUES (1)",
        "DROP TABLE orders",
        "TRUNCATE orders",
        "ALTER TABLE orders ADD COLUMN x int",
        "CREATE TABLE evil (id int)",
        "CREATE VIEW v AS SELECT 1",
        "GRANT ALL ON orders TO public",
        "COPY orders TO '/tmp/out.csv'",
        "CALL do_something()",
    ] {
        assert_eq!(blocked(sql), ErrorCode::SqlWriteBlocked, "for {sql:?}");
    }
}

#[test]
fn merge_is_a_write_even_though_it_reads_too() {
    assert_eq!(
        blocked(
            "MERGE INTO orders t USING staging s ON t.id = s.id WHEN MATCHED THEN UPDATE SET total = s.total"
        ),
        ErrorCode::SqlWriteBlocked
    );
}

#[test]
fn a_second_statement_is_refused_rather_than_truncated() {
    // The classic injection. Quarry refuses the whole thing: silently running
    // only the first statement would teach the model that this works.
    assert_eq!(
        blocked("SELECT 1; DROP TABLE orders"),
        ErrorCode::SqlMultipleStatements
    );
    assert_eq!(
        blocked("SELECT * FROM orders; DELETE FROM orders"),
        ErrorCode::SqlMultipleStatements
    );
}

#[test]
fn a_write_hidden_in_a_cte_is_still_a_write() {
    // Postgres allows data-modifying CTEs, and the whole thing parses as a
    // Query — so "is the top-level statement a SELECT?" is not a sufficient
    // check. This is the case a string-matching guardrail misses.
    assert_eq!(
        blocked("WITH gone AS (DELETE FROM orders RETURNING *) SELECT count(*) FROM gone"),
        ErrorCode::SqlWriteBlocked
    );
    assert_eq!(
        blocked("WITH x AS (INSERT INTO audit (msg) VALUES ('hi') RETURNING id) SELECT * FROM x"),
        ErrorCode::SqlWriteBlocked
    );
    assert_eq!(
        blocked("WITH x AS (UPDATE orders SET total = 0 RETURNING id) SELECT * FROM x"),
        ErrorCode::SqlWriteBlocked
    );
}

#[test]
fn select_into_creates_a_table_so_it_is_blocked() {
    assert_eq!(
        blocked("SELECT * INTO backup FROM orders"),
        ErrorCode::SqlWriteBlocked
    );
}

#[test]
fn a_locking_read_is_blocked() {
    // FOR UPDATE takes row locks and fails on a read-only connection anyway;
    // refusing it here gives the model a clear reason instead of a driver error.
    assert_eq!(
        blocked("SELECT * FROM orders FOR UPDATE"),
        ErrorCode::SqlWriteBlocked
    );
}

#[test]
fn explain_analyze_is_blocked_because_it_runs_the_query() {
    let err = validate("EXPLAIN ANALYZE DELETE FROM orders", &pg()).unwrap_err();
    assert_eq!(err.code, ErrorCode::SqlWriteBlocked);
    assert!(err.detail.unwrap().contains("executes"));
}

#[test]
fn comment_and_casing_tricks_do_not_help() {
    // All of these are caught because the decision is made on the AST, so a
    // comment is not a hiding place and `dELeTe` is the same token as `DELETE`.
    assert_eq!(blocked("dELeTe FROM orders"), ErrorCode::SqlWriteBlocked);
    assert_eq!(
        blocked("SELECT 1 -- harmless\n; DROP TABLE orders"),
        ErrorCode::SqlMultipleStatements
    );
    assert_eq!(
        blocked("SELECT /* nothing to see */ * INTO copy_of_orders FROM orders"),
        ErrorCode::SqlWriteBlocked
    );
}

// --------------------------------------------------- dangerous functions ----

#[test]
fn file_and_network_functions_are_blocked() {
    for sql in [
        "SELECT pg_read_file('/etc/passwd')",
        "SELECT pg_ls_dir('/')",
        "SELECT * FROM dblink('host=evil', 'SELECT 1') AS t(x int)",
        "SELECT lo_import('/etc/shadow')",
    ] {
        assert_eq!(blocked(sql), ErrorCode::SqlFunctionBlocked, "for {sql:?}");
    }
}

#[test]
fn a_sleep_is_blocked_so_one_question_cannot_stall_the_pool() {
    assert_eq!(
        blocked("SELECT pg_sleep(600)"),
        ErrorCode::SqlFunctionBlocked
    );
}

#[test]
fn a_blocked_function_nested_in_an_expression_is_still_found() {
    // The visitor walks the whole tree, so depth does not help.
    assert_eq!(
        blocked("SELECT length(md5(pg_read_file('/etc/passwd'))) FROM orders"),
        ErrorCode::SqlFunctionBlocked
    );
    assert_eq!(
        blocked("SELECT * FROM orders WHERE total > (SELECT pg_sleep(1)::int)"),
        ErrorCode::SqlFunctionBlocked
    );
}

#[test]
fn duckdbs_file_reading_table_functions_are_blocked() {
    // On the files connector these would turn a SELECT into arbitrary file
    // access; the connector registers the allowed files itself.
    let duck = SqlPolicy::new(Dialect::Duckdb);
    for sql in [
        "SELECT * FROM read_csv_auto('/etc/passwd')",
        "SELECT * FROM read_parquet('s3://bucket/secret.parquet')",
        "SELECT * FROM glob('/**')",
    ] {
        let err = validate(sql, &duck).unwrap_err();
        assert_eq!(err.code, ErrorCode::SqlFunctionBlocked, "for {sql:?}");
    }
}

#[test]
fn a_harmless_table_function_is_not_blocked() {
    ok("SELECT * FROM generate_series(1, 10) AS g(n)");
}

// ------------------------------------------------------- system catalogs ----

#[test]
fn system_catalogs_are_not_readable() {
    for sql in [
        "SELECT * FROM pg_authid",
        "SELECT * FROM pg_shadow",
        "SELECT * FROM pg_catalog.pg_user",
        "SELECT table_name FROM information_schema.tables",
    ] {
        assert_eq!(blocked(sql), ErrorCode::SqlTableNotAllowed, "for {sql:?}");
    }
}

// ------------------------------------------------------------ allowlist ----

#[test]
fn an_allowlist_refuses_an_unregistered_table_with_a_useful_message() {
    let policy = pg().with_allowlist(Allowlist::from_tables([
        "public.orders",
        "public.customers",
    ]));
    let err = validate("SELECT * FROM salaries", &policy).unwrap_err();
    assert_eq!(err.code, ErrorCode::SqlTableNotAllowed);
    assert_eq!(err.params["table"], "salaries");
    // The message tells the model how to recover rather than just saying no.
    assert!(err.detail.unwrap().contains("describe_table"));

    validate("SELECT * FROM orders", &policy).expect("registered table");
}

#[test]
fn a_cte_name_is_not_checked_against_the_allowlist() {
    // `recent` is not a table; checking it would break every CTE query.
    let policy = pg().with_allowlist(Allowlist::from_tables(["orders"]));
    let v = validate(
        "WITH recent AS (SELECT * FROM orders LIMIT 10) SELECT count(*) FROM recent",
        &policy,
    )
    .expect("CTE names are local");
    assert_eq!(v.tables, vec!["orders"]);
}

#[test]
fn a_table_alias_is_not_checked_against_the_allowlist() {
    let policy = pg().with_allowlist(Allowlist::from_tables(["orders", "customers"]));
    validate(
        "SELECT o.id FROM orders o JOIN customers c ON c.id = o.customer_id",
        &policy,
    )
    .expect("aliases are local names");
}

#[test]
fn a_derived_table_alias_is_not_checked() {
    let policy = pg().with_allowlist(Allowlist::from_tables(["orders"]));
    validate("SELECT t.total FROM (SELECT total FROM orders) t", &policy)
        .expect("derived table alias is local");
}

#[test]
fn every_table_in_a_join_is_checked_not_just_the_first() {
    let policy = pg().with_allowlist(Allowlist::from_tables(["orders"]));
    let err = validate(
        "SELECT * FROM orders o JOIN salaries s ON s.id = o.customer_id",
        &policy,
    )
    .unwrap_err();
    assert_eq!(err.params["table"], "salaries");
}

#[test]
fn a_table_inside_a_subquery_is_checked() {
    let policy = pg().with_allowlist(Allowlist::from_tables(["orders"]));
    let err = validate(
        "SELECT * FROM orders WHERE customer_id IN (SELECT id FROM salaries)",
        &policy,
    )
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::SqlTableNotAllowed);
}

// ---------------------------------------------------------- limits ----

#[test]
fn a_missing_limit_is_added_and_the_caller_is_told() {
    let v = ok("SELECT * FROM orders");
    assert!(
        v.sql.to_uppercase().contains("LIMIT 1000"),
        "got {:?}",
        v.sql
    );
    assert!(
        v.limit_added,
        "the agent must be able to warn that rows were capped"
    );
}

#[test]
fn a_limit_tighter_than_the_cap_is_left_alone() {
    // `LIMIT 10` is part of what the user asked for ("top 10"), not a safety
    // measure to be overwritten.
    let v = ok("SELECT * FROM orders ORDER BY total DESC LIMIT 10");
    assert!(v.sql.to_uppercase().contains("LIMIT 10"), "got {:?}", v.sql);
    assert!(!v.limit_added);
}

#[test]
fn a_limit_above_the_cap_is_tightened() {
    let v = ok("SELECT * FROM orders LIMIT 100000");
    assert!(
        v.sql.to_uppercase().contains("LIMIT 1000"),
        "got {:?}",
        v.sql
    );
    assert!(v.limit_added);
}

#[test]
fn an_offset_survives_the_rewrite() {
    let v = ok("SELECT * FROM orders LIMIT 99999 OFFSET 20");
    let upper = v.sql.to_uppercase();
    assert!(upper.contains("LIMIT 1000"), "got {:?}", v.sql);
    assert!(
        upper.contains("OFFSET 20"),
        "paging must keep working: {:?}",
        v.sql
    );
}

#[test]
fn the_rewritten_sql_is_printed_from_the_inspected_tree() {
    // Not the original string with a suffix: what runs is what was checked.
    let v = ok("select   *   from    orders");
    assert_eq!(v.sql, "SELECT * FROM orders LIMIT 1000");
}

#[test]
fn auto_limit_can_be_turned_off_for_a_trusted_caller() {
    let mut policy = pg();
    policy.auto_limit = false;
    let v = validate("SELECT * FROM orders", &policy).unwrap();
    assert!(!v.sql.to_uppercase().contains("LIMIT"));
    assert!(!v.limit_added);
}

// ------------------------------------------------------------- parsing ----

#[test]
fn a_parse_error_is_handed_back_in_a_form_the_model_can_fix() {
    let err = validate("SELECT FROM WHERE", &pg()).unwrap_err();
    assert_eq!(err.code, ErrorCode::SqlParseFailed);
    let detail = err
        .detail
        .expect("the parser message is what lets the model repair");
    assert!(!detail.is_empty());
}

#[test]
fn empty_input_is_a_parse_failure_not_a_silent_pass() {
    assert_eq!(blocked(""), ErrorCode::SqlParseFailed);
    assert_eq!(blocked("   \n  "), ErrorCode::SqlParseFailed);
}

#[test]
fn referenced_tables_are_reported_for_the_audit_trail() {
    let v = ok("SELECT * FROM orders o JOIN customers c ON c.id = o.customer_id");
    let mut tables = v.tables.clone();
    tables.sort();
    assert_eq!(tables, vec!["customers", "orders"]);
}

#[test]
fn a_quoted_mixed_case_identifier_is_normalised() {
    let policy = pg().with_allowlist(Allowlist::from_tables(["orders"]));
    let v = validate(r#"SELECT * FROM "Orders""#, &policy).expect("quoted identifier");
    assert_eq!(v.tables, vec!["orders"]);
}
