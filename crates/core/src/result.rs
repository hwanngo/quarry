//! A connector-neutral table. Every connector (Postgres, DuckDB, Sheets, REST)
//! converts into this, so `make_chart`, the CSV export and the React table all
//! have exactly one shape to handle.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColumnKind {
    Integer,
    Float,
    /// Exact decimal — money must not round-trip through f64.
    Decimal,
    Boolean,
    Text,
    Date,
    Timestamp,
    Json,
    Unknown,
}

impl ColumnKind {
    /// Columns a chart can put on a value axis.
    pub fn is_numeric(self) -> bool {
        matches!(self, Self::Integer | Self::Float | Self::Decimal)
    }

    /// Columns a chart can use as a time axis.
    pub fn is_temporal(self) -> bool {
        matches!(self, Self::Date | Self::Timestamp)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Column {
    pub name: String,
    pub kind: ColumnKind,
    /// Set when the column is marked sensitive in `schema_entries`; the value
    /// shipped to the model and the UI is masked.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub masked: bool,
}

impl Column {
    pub fn new(name: impl Into<String>, kind: ColumnKind) -> Self {
        Self {
            name: name.into(),
            kind,
            masked: false,
        }
    }
}

/// One cell. Decimals stay strings so exactness survives JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    Json(serde_json::Value),
}

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// Stable rendering used by the eval comparator and CSV export.
    pub fn to_compare_string(&self) -> String {
        match self {
            Value::Null => String::new(),
            Value::Bool(b) => b.to_string(),
            Value::Int(i) => i.to_string(),
            // Normalise float noise so 0.30000000000000004 == 0.3 in evals.
            Value::Float(f) => format!("{:.6}", f)
                .trim_end_matches('0')
                .trim_end_matches('.')
                .to_string(),
            Value::Text(s) => s.trim().to_string(),
            Value::Json(j) => j.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueryResult {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Value>>,
    /// True when the row limit cut the result short. The agent must say so in
    /// its answer rather than present a partial table as complete.
    #[serde(default)]
    pub truncated: bool,
    pub elapsed_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sql: Option<String>,
}

impl QueryResult {
    pub fn empty() -> Self {
        Self {
            columns: vec![],
            rows: vec![],
            truncated: false,
            elapsed_ms: 0,
            sql: None,
        }
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    pub fn column_index(&self, name: &str) -> Option<usize> {
        self.columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(name))
    }

    /// Compact Markdown for the model's context. Large results are cut to
    /// `max_rows`: the model needs the shape, not every row, and a 50k-row
    /// table would blow the context window and the token budget.
    pub fn to_markdown(&self, max_rows: usize) -> String {
        if self.columns.is_empty() {
            return "(no columns)".into();
        }
        let mut out = String::new();
        let header: Vec<&str> = self.columns.iter().map(|c| c.name.as_str()).collect();
        out.push_str(&format!("| {} |\n", header.join(" | ")));
        out.push_str(&format!("|{}|\n", vec!["---"; header.len()].join("|")));

        for row in self.rows.iter().take(max_rows) {
            let cells: Vec<String> = row
                .iter()
                .map(|v| v.to_compare_string().replace('|', "\\|"))
                .collect();
            out.push_str(&format!("| {} |\n", cells.join(" | ")));
        }
        if self.rows.len() > max_rows {
            out.push_str(&format!(
                "\n({} of {} rows shown)\n",
                max_rows,
                self.rows.len()
            ));
        }
        if self.truncated {
            out.push_str("\n(result was truncated by the row limit; totals may be incomplete)\n");
        }
        out
    }

    /// Row-order-insensitive comparison for eval scoring: we grade on the set
    /// of rows the query returned, never on the SQL text.
    pub fn equivalent_to(&self, other: &Self) -> bool {
        if self.columns.len() != other.columns.len() || self.rows.len() != other.rows.len() {
            return false;
        }
        let norm = |r: &Self| {
            let mut v: Vec<Vec<String>> = r
                .rows
                .iter()
                .map(|row| row.iter().map(Value::to_compare_string).collect())
                .collect();
            v.sort();
            v
        };
        norm(self) == norm(other)
    }

    /// Does this result hold every row of `other`, ignoring extra rows and
    /// extra columns?
    ///
    /// Weaker than `equivalent_to` on purpose. An evaluation reference
    /// states what the answer is, not which SELECT list to write, so a
    /// query that computes the reference *and more* — a count beside the
    /// sum, an aging breakdown under the total — is still a correct query.
    /// Demanding the same shape measures whether the agent guessed the
    /// narrowest query, which is not the thing being tested.
    ///
    /// Matching is on whole rows rather than loose cells: a row of the
    /// reference has to appear as a contiguous run of values in some row
    /// here, so a table that merely happens to contain the same numbers
    /// scattered about does not count.
    pub fn contains_rows_of(&self, other: &Self) -> bool {
        let cells = |r: &Self| -> Vec<Vec<String>> {
            r.rows
                .iter()
                .map(|row| row.iter().map(Value::to_compare_string).collect())
                .collect()
        };
        let mine = cells(self);
        other.rows.is_empty() == self.rows.is_empty()
            && cells(other).iter().all(|wanted| {
                mine.iter().any(|row| {
                    wanted.is_empty() || row.windows(wanted.len()).any(|w| w == wanted.as_slice())
                })
            })
    }

    /// The one value this result holds, if it holds exactly one.
    pub fn scalar(&self) -> Option<String> {
        match self.rows.as_slice() {
            [row] => match row.as_slice() {
                [only] => Some(only.to_compare_string()),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn to_csv(&self) -> String {
        let esc = |s: &str| {
            if s.contains([',', '"', '\n']) {
                format!("\"{}\"", s.replace('"', "\"\""))
            } else {
                s.to_string()
            }
        };
        let mut out = self
            .columns
            .iter()
            .map(|c| esc(&c.name))
            .collect::<Vec<_>>()
            .join(",");
        out.push('\n');
        for row in &self.rows {
            out.push_str(
                &row.iter()
                    .map(|v| esc(&v.to_compare_string()))
                    .collect::<Vec<_>>()
                    .join(","),
            );
            out.push('\n');
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result_of(rows: Vec<Vec<Value>>) -> QueryResult {
        QueryResult {
            columns: vec![
                Column::new("city", ColumnKind::Text),
                Column::new("n", ColumnKind::Integer),
            ],
            rows,
            truncated: false,
            elapsed_ms: 1,
            sql: None,
        }
    }

    #[test]
    fn row_order_does_not_change_equivalence() {
        let a = result_of(vec![
            vec![Value::Text("Hanoi".into()), Value::Int(2)],
            vec![Value::Text("Hue".into()), Value::Int(1)],
        ]);
        let b = result_of(vec![
            vec![Value::Text("Hue".into()), Value::Int(1)],
            vec![Value::Text("Hanoi".into()), Value::Int(2)],
        ]);
        assert!(
            a.equivalent_to(&b),
            "eval grades the row set, not the order"
        );
    }

    #[test]
    fn float_noise_does_not_fail_an_eval() {
        assert_eq!(
            Value::Float(0.30000000000000004).to_compare_string(),
            Value::Float(0.3).to_compare_string()
        );
    }

    #[test]
    fn markdown_tells_the_model_it_is_seeing_a_slice() {
        let rows = (0..10)
            .map(|i| vec![Value::Text(format!("c{i}")), Value::Int(i)])
            .collect();
        let md = result_of(rows).to_markdown(3);
        assert!(md.contains("3 of 10 rows shown"));
    }

    #[test]
    fn csv_escapes_separators() {
        let r = result_of(vec![vec![Value::Text("Ha Noi, VN".into()), Value::Int(1)]]);
        assert!(r.to_csv().contains("\"Ha Noi, VN\""));
    }
}
