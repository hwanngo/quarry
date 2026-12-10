//! `make_chart`: the model picks a chart type and columns; Quarry validates
//! the choice against the real result and the browser draws it.
//!
//! The model never emits ECharts config. A hallucinated column name in raw
//! chart JSON renders an empty chart with no error; validated here, it comes
//! back as a message the model can fix.

use std::sync::Arc;

use async_trait::async_trait;
use quarry_core::chart::{ChartKind, ValueFormat};
use quarry_core::{ChartSpec, ErrorCode, QuarryError, Result, Tool, ToolContext, ToolOutput};
use schemars::JsonSchema;
use serde::Deserialize;

use super::sql::SqlToolContext;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct MakeChartArgs {
    /// Chart type.
    pub kind: ChartKind,
    /// Title shown above the chart.
    pub title: String,
    /// Column for the category or time axis. Not needed for `metric`.
    #[serde(default)]
    pub x: Option<String>,
    /// Numeric column(s) to plot.
    #[serde(default)]
    pub y: Vec<String>,
    /// Column to split into multiple series.
    #[serde(default)]
    pub series_by: Option<String>,
    /// How to format values: `number`, `currency`, `percent` or `compact`.
    #[serde(default)]
    pub value_format: ValueFormat,
    #[serde(default)]
    pub stacked: Option<bool>,
    #[serde(default)]
    pub x_label: Option<String>,
    #[serde(default)]
    pub y_label: Option<String>,
}

#[derive(Debug)]
pub struct MakeChart {
    ctx: Arc<SqlToolContext>,
}

impl MakeChart {
    pub fn new(ctx: Arc<SqlToolContext>) -> Self {
        Self { ctx }
    }
}

#[async_trait]
impl Tool for MakeChart {
    fn name(&self) -> &str {
        "make_chart"
    }

    fn description(&self) -> String {
        "Chart the result of the last run_sql call. Name the chart type and \
         which columns to use; the column names must exist in that result. \
         Use `currency` value_format for money and `metric` for a single \
         headline number."
            .into()
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::to_value(schemars::schema_for!(MakeChartArgs)).unwrap_or_default()
    }

    async fn call(&self, args: serde_json::Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let args: MakeChartArgs = serde_json::from_value(args)
            .map_err(|e| QuarryError::new(ErrorCode::ToolInputInvalid).detail(e))?;

        let Some(result) = self.ctx.last_result().await else {
            return Err(QuarryError::new(ErrorCode::ToolInputInvalid)
                .detail("there is no query result to chart yet; call run_sql first"));
        };

        let spec = ChartSpec {
            kind: args.kind,
            x: args.x,
            y: args.y,
            series_by: args.series_by,
            title: args.title,
            x_label: args.x_label,
            y_label: args.y_label,
            value_format: args.value_format,
            stacked: args.stacked,
        };

        // Rejected specs come back as a fixable message rather than a blank
        // chart in the browser.
        spec.validate_against(&result)?;

        Ok(ToolOutput {
            content: format!(
                "Chart ready: a {:?} chart titled {:?}. It is already shown to \
                 the user; do not describe the chart, just state the finding.",
                spec.kind, spec.title
            ),
            result: None,
            chart: Some(spec),
            meta: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quarry_core::QueryResult;
    use quarry_core::result::{Column, ColumnKind, Value};
    use quarry_sandbox::{Dialect, SqlPolicy};

    fn ctx_with_result() -> Arc<SqlToolContext> {
        Arc::new(SqlToolContext::new(
            Arc::new(super::super::sql::tests_support::NullConnector),
            SqlPolicy::new(Dialect::Postgres),
            50,
        ))
    }

    fn tool_ctx() -> ToolContext {
        ToolContext {
            workspace_id: quarry_core::WorkspaceId::new(),
            run_id: quarry_core::RunId::new(),
            locale: "en-US".into(),
            row_limit: 1000,
            timeout_ms: 5000,
        }
    }

    #[tokio::test]
    async fn charting_before_any_query_tells_the_model_what_to_do_first() {
        let t = MakeChart::new(ctx_with_result());
        let err = t
            .call(
                serde_json::json!({"kind": "bar", "title": "x", "y": ["a"]}),
                &tool_ctx(),
            )
            .await
            .unwrap_err();
        assert!(err.detail.unwrap().contains("call run_sql first"));
    }

    #[tokio::test]
    async fn a_column_that_is_not_in_the_result_is_refused_with_the_real_list() {
        let ctx = ctx_with_result();
        ctx.set_last_result(QueryResult {
            columns: vec![
                Column::new("category", ColumnKind::Text),
                Column::new("revenue", ColumnKind::Decimal),
            ],
            rows: vec![vec![Value::Text("Snack".into()), Value::Int(10)]],
            truncated: false,
            elapsed_ms: 1,
            sql: None,
        })
        .await;

        let t = MakeChart::new(ctx);
        let err = t
            .call(
                serde_json::json!({"kind": "bar", "title": "t", "x": "category", "y": ["profit"]}),
                &tool_ctx(),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::ToolInputInvalid);
        assert!(
            err.detail.unwrap().contains("revenue"),
            "the model is told what exists"
        );
    }

    #[tokio::test]
    async fn a_valid_spec_rides_the_output_and_the_model_is_told_not_to_narrate() {
        let ctx = ctx_with_result();
        ctx.set_last_result(QueryResult {
            columns: vec![
                Column::new("category", ColumnKind::Text),
                Column::new("revenue", ColumnKind::Decimal),
            ],
            rows: vec![vec![Value::Text("Snack".into()), Value::Int(10)]],
            truncated: false,
            elapsed_ms: 1,
            sql: None,
        })
        .await;

        let out = MakeChart::new(ctx)
            .call(
                serde_json::json!({
                    "kind": "bar", "title": "Revenue by category",
                    "x": "category", "y": ["revenue"], "value_format": "currency"
                }),
                &tool_ctx(),
            )
            .await
            .expect("valid spec");

        let spec = out.chart.expect("chart rides the output");
        assert_eq!(spec.value_format, ValueFormat::Currency);
        assert!(out.content.contains("do not describe the chart"));
    }

    #[test]
    fn the_schema_offers_the_model_the_chart_kinds_as_an_enum() {
        let s = serde_json::to_value(schemars::schema_for!(MakeChartArgs)).unwrap();
        let text = s.to_string();
        // Enumerated, so the model cannot invent "donut3d".
        assert!(text.contains("horizontal_bar"));
        assert!(text.contains("metric"));
    }
}
