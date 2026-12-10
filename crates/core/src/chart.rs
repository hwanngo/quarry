//! Chart specs. The model names a chart type and which columns to use; it does
//! not write ECharts JSON. Quarry validates the choice against the real result
//! columns and the React side turns it into an ECharts option.
//!
//! Letting the model emit raw ECharts config would mean shipping unvalidated
//! model output into the browser — and a hallucinated column name would render
//! an empty chart with no error.

use serde::{Deserialize, Serialize};

use crate::error::{ErrorCode, QuarryError, Result};
use crate::result::QueryResult;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChartKind {
    Bar,
    HorizontalBar,
    Line,
    Area,
    Pie,
    Scatter,
    /// Single big number.
    Metric,
    Table,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ChartSpec {
    pub kind: ChartKind,
    /// Column for the category or time axis. Omitted for `metric`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<String>,
    /// One or more numeric columns to plot.
    #[serde(default)]
    pub y: Vec<String>,
    /// Optional column to split into multiple series.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series_by: Option<String>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y_label: Option<String>,
    /// Format hint the UI uses with `Intl.NumberFormat`.
    #[serde(default)]
    pub value_format: ValueFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stacked: Option<bool>,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ValueFormat {
    #[default]
    Number,
    Currency,
    Percent,
    Compact,
}

impl ChartSpec {
    /// Reject a spec that names columns the result does not have, or puts a
    /// text column on a value axis. Returning an error here is what lets the
    /// agent hand the mistake back to the model for one repair attempt.
    pub fn validate_against(&self, result: &QueryResult) -> Result<()> {
        let missing = |name: &str| {
            QuarryError::new(ErrorCode::ToolInputInvalid)
                .param("column", name)
                .detail(format!(
                    "column '{name}' is not in the result; available: {}",
                    result
                        .columns
                        .iter()
                        .map(|c| c.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
        };

        if self.kind == ChartKind::Metric {
            // A metric needs exactly one numeric column and nothing else.
            let Some(first) = self.y.first() else {
                return Err(QuarryError::new(ErrorCode::ToolInputInvalid)
                    .detail("metric chart needs one column in `y`"));
            };
            let idx = result.column_index(first).ok_or_else(|| missing(first))?;
            if !result.columns[idx].kind.is_numeric() {
                return Err(QuarryError::new(ErrorCode::ToolInputInvalid)
                    .param("column", first)
                    .detail("metric needs a numeric column"));
            }
            return Ok(());
        }

        if self.kind != ChartKind::Table {
            if let Some(x) = &self.x {
                result.column_index(x).ok_or_else(|| missing(x))?;
            } else {
                return Err(QuarryError::new(ErrorCode::ToolInputInvalid)
                    .detail("`x` is required for this chart kind"));
            }
            if self.y.is_empty() {
                return Err(QuarryError::new(ErrorCode::ToolInputInvalid)
                    .detail("at least one `y` column is required"));
            }
            for y in &self.y {
                let idx = result.column_index(y).ok_or_else(|| missing(y))?;
                if !result.columns[idx].kind.is_numeric() {
                    return Err(QuarryError::new(ErrorCode::ToolInputInvalid)
                        .param("column", y)
                        .detail(format!(
                            "'{y}' is {:?}, not numeric; a value axis needs a number",
                            result.columns[idx].kind
                        )));
                }
            }
        }

        if let Some(s) = &self.series_by {
            result.column_index(s).ok_or_else(|| missing(s))?;
        }
        Ok(())
    }

    /// Reasonable default when the model asks for a chart without saying which.
    /// One temporal column plus one number is a line; one category plus one
    /// number is a bar; a single numeric row is a metric; anything else a table.
    pub fn suggest(result: &QueryResult, title: impl Into<String>) -> Self {
        let title = title.into();
        let numeric: Vec<&str> = result
            .columns
            .iter()
            .filter(|c| c.kind.is_numeric() && !c.masked)
            .map(|c| c.name.as_str())
            .collect();
        let temporal = result.columns.iter().find(|c| c.kind.is_temporal());
        let categorical = result
            .columns
            .iter()
            .find(|c| matches!(c.kind, crate::result::ColumnKind::Text) && !c.masked);

        match (result.row_count(), temporal, categorical, numeric.first()) {
            (1, _, _, Some(y)) if result.columns.len() <= 2 => Self {
                kind: ChartKind::Metric,
                x: None,
                y: vec![(*y).to_string()],
                series_by: None,
                title,
                x_label: None,
                y_label: None,
                value_format: ValueFormat::Number,
                stacked: None,
            },
            (_, Some(t), _, Some(_)) => Self {
                kind: ChartKind::Line,
                x: Some(t.name.clone()),
                y: numeric.iter().map(|s| s.to_string()).collect(),
                series_by: None,
                title,
                x_label: None,
                y_label: None,
                value_format: ValueFormat::Number,
                stacked: None,
            },
            (n, None, Some(c), Some(_)) if n <= 40 => Self {
                kind: ChartKind::Bar,
                x: Some(c.name.clone()),
                y: numeric.iter().map(|s| s.to_string()).collect(),
                series_by: None,
                title,
                x_label: None,
                y_label: None,
                value_format: ValueFormat::Number,
                stacked: None,
            },
            _ => Self {
                kind: ChartKind::Table,
                x: None,
                y: vec![],
                series_by: None,
                title,
                x_label: None,
                y_label: None,
                value_format: ValueFormat::Number,
                stacked: None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::result::{Column, ColumnKind, Value};

    fn sales() -> QueryResult {
        QueryResult {
            columns: vec![
                Column::new("month", ColumnKind::Date),
                Column::new("revenue", ColumnKind::Decimal),
            ],
            rows: vec![
                vec![Value::Text("2026-01".into()), Value::Int(100)],
                vec![Value::Text("2026-02".into()), Value::Int(140)],
            ],
            truncated: false,
            elapsed_ms: 2,
            sql: None,
        }
    }

    #[test]
    fn hallucinated_column_is_rejected_with_the_real_list() {
        let spec = ChartSpec {
            kind: ChartKind::Bar,
            x: Some("month".into()),
            y: vec!["profit".into()],
            series_by: None,
            title: "t".into(),
            x_label: None,
            y_label: None,
            value_format: ValueFormat::Number,
            stacked: None,
        };
        let err = spec.validate_against(&sales()).unwrap_err();
        assert_eq!(err.code, ErrorCode::ToolInputInvalid);
        // The detail is what we hand back to the model to let it self-repair.
        assert!(err.detail.unwrap().contains("revenue"));
    }

    #[test]
    fn text_column_cannot_be_a_value_axis() {
        let r = QueryResult {
            columns: vec![
                Column::new("city", ColumnKind::Text),
                Column::new("note", ColumnKind::Text),
            ],
            rows: vec![],
            truncated: false,
            elapsed_ms: 0,
            sql: None,
        };
        let spec = ChartSpec {
            kind: ChartKind::Bar,
            x: Some("city".into()),
            y: vec!["note".into()],
            series_by: None,
            title: "t".into(),
            x_label: None,
            y_label: None,
            value_format: ValueFormat::Number,
            stacked: None,
        };
        assert!(spec.validate_against(&r).is_err());
    }

    #[test]
    fn a_date_column_suggests_a_line() {
        assert_eq!(
            ChartSpec::suggest(&sales(), "Revenue").kind,
            ChartKind::Line
        );
    }

    #[test]
    fn a_single_number_suggests_a_metric() {
        let r = QueryResult {
            columns: vec![Column::new("total", ColumnKind::Integer)],
            rows: vec![vec![Value::Int(42)]],
            truncated: false,
            elapsed_ms: 0,
            sql: None,
        };
        assert_eq!(ChartSpec::suggest(&r, "Total").kind, ChartKind::Metric);
    }
}
