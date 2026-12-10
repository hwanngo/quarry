//! Turning driver-specific rows into `quarry_core::QueryResult`.
//!
//! Every connector funnels through here so the agent, the chart validator, the
//! CSV export and the React table all see one shape. Two rules matter:
//!
//! * money keeps exactness — `NUMERIC` becomes a string, never `f64`
//! * a column marked sensitive is masked **here**, before the value can reach
//!   either the model's context or the browser

use quarry_core::result::{Column, ColumnKind, Value};
use quarry_core::{QueryResult, mask};

/// Map a database type name onto the neutral kind. Names are matched
/// case-insensitively and on a prefix, because drivers report `numeric(10,2)`,
/// `VARCHAR(255)` and `timestamp with time zone`.
pub fn kind_of(type_name: &str) -> ColumnKind {
    let t = type_name.to_lowercase();
    let t = t.split(['(', ' ']).next().unwrap_or(&t);
    match t {
        "int2" | "int4" | "int8" | "smallint" | "integer" | "int" | "bigint" | "serial"
        | "bigserial" | "tinyint" | "hugeint" | "ubigint" | "uinteger" | "usmallint"
        | "utinyint" => ColumnKind::Integer,
        "float4" | "float8" | "real" | "double" | "float" => ColumnKind::Float,
        "numeric" | "decimal" | "money" => ColumnKind::Decimal,
        "bool" | "boolean" => ColumnKind::Boolean,
        "date" => ColumnKind::Date,
        "timestamp" | "timestamptz" | "datetime" | "time" | "timetz" | "interval" => {
            ColumnKind::Timestamp
        }
        "json" | "jsonb" | "struct" | "map" | "list" | "array" => ColumnKind::Json,
        "text" | "varchar" | "char" | "bpchar" | "name" | "uuid" | "citext" | "blob" | "bytea"
        | "enum" => ColumnKind::Text,
        _ => ColumnKind::Unknown,
    }
}

/// Mask the values of sensitive columns, in place.
///
/// Called by every connector after building the result and before returning
/// it. Doing it here rather than in the API layer means a sensitive value
/// never enters the model's context either — which is the part that would
/// otherwise leak quietly into a provider's logs.
pub fn mask_sensitive(result: &mut QueryResult, is_sensitive: impl Fn(&str) -> bool) {
    let masked_idx: Vec<usize> = result
        .columns
        .iter()
        .enumerate()
        .filter(|(_, c)| is_sensitive(&c.name))
        .map(|(i, _)| i)
        .collect();
    if masked_idx.is_empty() {
        return;
    }
    for &i in &masked_idx {
        result.columns[i].masked = true;
    }
    for row in &mut result.rows {
        for &i in &masked_idx {
            if let Some(cell) = row.get_mut(i)
                && !cell.is_null()
            {
                *cell = Value::Text(mask::mask_cell(&cell.to_compare_string()));
            }
        }
    }
}

/// Apply the row cap and flag the truncation, so the agent can say the table
/// is partial instead of presenting it as the whole answer.
pub fn truncate_rows(result: &mut QueryResult, row_limit: usize) {
    if result.rows.len() > row_limit {
        result.rows.truncate(row_limit);
        result.truncated = true;
    }
}

pub fn column(name: impl Into<String>, type_name: &str) -> Column {
    Column::new(name, kind_of(type_name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parameterised_type_names_are_recognised() {
        assert_eq!(kind_of("numeric(10,2)"), ColumnKind::Decimal);
        assert_eq!(kind_of("VARCHAR(255)"), ColumnKind::Text);
        assert_eq!(kind_of("timestamp with time zone"), ColumnKind::Timestamp);
        assert_eq!(kind_of("int8"), ColumnKind::Integer);
        assert_eq!(kind_of("something_odd"), ColumnKind::Unknown);
    }

    #[test]
    fn money_is_decimal_so_it_never_goes_through_a_float() {
        assert_eq!(kind_of("numeric"), ColumnKind::Decimal);
        assert_eq!(kind_of("money"), ColumnKind::Decimal);
        assert!(ColumnKind::Decimal.is_numeric());
    }

    #[test]
    fn masking_marks_the_column_and_rewrites_every_value() {
        let mut r = QueryResult {
            columns: vec![column("email", "text"), column("city", "text")],
            rows: vec![
                vec![
                    Value::Text("an@example.com".into()),
                    Value::Text("Hanoi".into()),
                ],
                vec![Value::Null, Value::Text("Hue".into())],
            ],
            truncated: false,
            elapsed_ms: 1,
            sql: None,
        };
        mask_sensitive(&mut r, |c| c == "email");

        assert!(
            r.columns[0].masked,
            "the UI needs to show this column as masked"
        );
        assert!(!r.columns[1].masked);
        assert_eq!(r.rows[0][0], Value::Text("a***@example.com".into()));
        assert_eq!(
            r.rows[0][1],
            Value::Text("Hanoi".into()),
            "other columns untouched"
        );
        assert!(
            r.rows[1][0].is_null(),
            "NULL stays NULL rather than becoming '***'"
        );
    }

    #[test]
    fn truncation_is_flagged_not_silent() {
        let mut r = QueryResult {
            columns: vec![column("n", "int")],
            rows: (0..10).map(|i| vec![Value::Int(i)]).collect(),
            truncated: false,
            elapsed_ms: 0,
            sql: None,
        };
        truncate_rows(&mut r, 3);
        assert_eq!(r.rows.len(), 3);
        assert!(
            r.truncated,
            "the agent must be able to warn the answer is partial"
        );
    }
}
