// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shape detection for the categorical bar chart beside an aggregate
//! result, and the group columns the exact table offers a search on.

#![cfg_attr(
    not(target_arch = "wasm32"),
    allow(
        dead_code,
        reason = "components/cat_chart.rs and pages/search.rs call these on wasm32; the native binary's main only prints a message, so on native only the unit tests use them"
    )
)]

use std::collections::HashSet;

use crate::result_actions::passes_names_through;
use crate::results_layout::cell_text;
use trawl_api::value::{QueryResult, Value};
use trawl_core::ast::{PipeStage, Spanned, StatsStage};
use trawl_core::projection::agg_output_name;
use trawl_core::schema::{TIME, catalog_key};

/// A `stats <metric> by <field>` result the categorical chart can draw:
/// one group column, one numeric metric column, and the scale to draw
/// the bars against.
#[derive(Debug, Clone, PartialEq)]
pub struct CatShape {
    pub group: usize,
    pub metric: usize,
    pub group_name: String,
    pub metric_name: String,
    /// Whether any value is negative, which makes the track two-sided.
    pub signed: bool,
    pub max_abs: f64,
}

impl CatShape {
    /// Bar length for one metric value, as a percentage of the track.
    #[must_use]
    pub fn percent(&self, value: &Value) -> f64 {
        let Some(v) = numeric(value) else {
            return 0.0;
        };
        if self.max_abs <= 0.0 {
            return 0.0;
        }
        let full = if self.signed { 50.0 } else { 100.0 };
        v.abs() / self.max_abs * full
    }

    /// One bar's label: the row's group cell as the exact table beside the
    /// chart prints it, decided by the group column's type ([`cell_text`]),
    /// so a timestamp group reads in the same short form in both. `None`
    /// when the row has no such cell.
    #[must_use]
    pub fn group_label(&self, result: &QueryResult, row: &[Value]) -> Option<String> {
        let ty = result.columns.get(self.group).map(|column| &column.ty);
        Some(cell_text(ty, row.get(self.group)?))
    }
}

/// `None` is the common answer and not a failure: the exact table is the
/// accessible representation and renders alone. A chart is offered only
/// for the one shape it can draw honestly — a single grouped field, a
/// single generated metric, and cells that are all numbers or nulls.
#[must_use]
pub fn detect(query: &str, result: &QueryResult) -> Option<CatShape> {
    let stats = last_stats(query)?;
    if stats.group_by.len() != 1 || stats.aggregations.len() != 1 || result.columns.len() != 2 {
        return None;
    }
    if result.rows.is_empty() {
        return None;
    }
    let names: Vec<&str> = result.columns.iter().map(|c| c.name.as_str()).collect();
    // Two columns of the same name cannot be told apart, and guessing
    // which one the reader means is how a chart ends up labelled with
    // the wrong field.
    if names[0] == names[1] {
        return None;
    }
    // `by STATUS` groups the catalog's `status`, and the response names
    // the column as the catalog does; fold both sides, as `group_columns`
    // does, so the two never disagree about which column is the group.
    let group = names
        .iter()
        .position(|n| catalog_key(n) == catalog_key(&stats.group_by[0]))?;
    let metric = 1 - group;

    let mut signed = false;
    let mut max_abs = 0.0_f64;
    for row in &result.rows {
        if row.len() != result.columns.len() {
            return None;
        }
        let cell = &row[metric];
        if matches!(cell, Value::Null) {
            continue;
        }
        let Some(v) = numeric(cell) else {
            // A string, boolean or list in the metric column: not a
            // magnitude, so there is no bar to draw for it.
            return None;
        };
        if v < 0.0 {
            signed = true;
        }
        if v.is_finite() {
            max_abs = max_abs.max(v.abs());
        }
    }

    Some(CatShape {
        group,
        metric,
        group_name: names[group].to_owned(),
        metric_name: names[metric].to_owned(),
        signed,
        max_abs,
    })
}

/// Indices of the result columns the query actually grouped by AND can
/// still be searched for. Being grouped by is not enough on its own: a
/// search prepends `<field>="<value>"` BEFORE the first pipe, so the name
/// has to be one the corpus holds at that point.
#[must_use]
pub fn group_columns(query: &str, columns: &[String]) -> Vec<usize> {
    let Ok(ast) = trawl_core::parser::parse(query) else {
        return Vec::new();
    };
    let Some((at, stats)) = final_stats(&ast.pipeline) else {
        return Vec::new();
    };
    let Some(minted) = minted_before(&ast.pipeline[..at]) else {
        return Vec::new();
    };
    // `by HOST` groups the catalog's `host`, and the response names the
    // column as the catalog does, so both sides fold before they meet.
    // A trailing `table` or `drop` may have removed a group column, so
    // only the columns the response still carries are offered.
    columns
        .iter()
        .enumerate()
        .filter(|(_, name)| {
            stats
                .group_by
                .iter()
                .any(|g| catalog_key(g) == catalog_key(name))
        })
        .filter(|(_, name)| !minted.contains(&catalog_key(name)))
        .map(|(i, _)| i)
        .collect()
}

/// Names fold through [`catalog_key`], so a `stats count() as Total`
/// disqualifies a later group by `total`: the two are one column.
fn minted_before(stages: &[Spanned<PipeStage>]) -> Option<HashSet<String>> {
    fn mint(set: &mut HashSet<String>, name: &str) {
        set.insert(catalog_key(name));
    }
    let mut minted = HashSet::new();
    for stage in stages {
        if passes_names_through(&stage.node) {
            continue;
        }
        match &stage.node {
            PipeStage::Stats(s) => {
                for agg in &s.aggregations {
                    mint(&mut minted, &agg_output_name(agg));
                }
            }
            PipeStage::EventStats(s) => {
                for agg in &s.aggregations {
                    mint(&mut minted, &agg_output_name(agg));
                }
            }
            PipeStage::Timechart(t) => {
                mint(&mut minted, TIME);
                for agg in &t.aggregations {
                    mint(&mut minted, &agg_output_name(agg));
                }
            }
            // `top`/`rare` desugar to a frequency column they always
            // spell `count` and can never rename.
            PipeStage::Top(_) | PipeStage::Rare(_) => mint(&mut minted, "count"),
            PipeStage::Let(l) => {
                for (name, _) in &l.assignments {
                    mint(&mut minted, name);
                }
            }
            // The new name of a rename is the computed one; the old name
            // is gone from the output either way.
            PipeStage::Rename(r) => {
                for (_, to) in &r.renames {
                    mint(&mut minted, to);
                }
            }
            // `extract`, `pivot` and `from saved` mint names only the data
            // knows. Pass-through stages were skipped above, so this arm
            // holds nothing else; it fails closed, so a stage nobody
            // classified here can never vouch for a name.
            _ => return None,
        }
    }
    Some(minted)
}

/// The query's final `stats` stage, if nothing after it changes what the
/// columns mean.
fn last_stats(query: &str) -> Option<StatsStage> {
    let ast = trawl_core::parser::parse(query).ok()?;
    final_stats(&ast.pipeline).map(|(_, stats)| stats.clone())
}

fn final_stats(pipeline: &[Spanned<PipeStage>]) -> Option<(usize, &StatsStage)> {
    let at = pipeline
        .iter()
        .rposition(|stage| !passes_names_through(&stage.node))?;
    match &pipeline[at].node {
        PipeStage::Stats(stats) => Some((at, stats)),
        _ => None,
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "a bar length a few hundred pixels wide cannot move by a pixel when an integer past 2^53 loses its low bits"
)]
fn numeric(value: &Value) -> Option<f64> {
    match value {
        // Bar length is a ratio a few hundred pixels wide, so losing the
        // low bits of an i64 past 2^53 cannot move a bar by a pixel.
        Value::Integer(i) => Some(*i as f64),
        Value::UInt(u) => Some(*u as f64),
        Value::Float(f) => Some(*f),
        _ => None,
    }
}

#[cfg(test)]
#[test]
fn scale_is_taken_from_the_fetched_result() {
    use trawl_api::value::Column;

    let query = "* | stats count() by status";
    let columns = vec![
        Column::new("status", trawl_api::value::ColumnType::String),
        Column::new("count", trawl_api::value::ColumnType::Integer),
    ];
    // 60 groups, the largest on row 55 — past the first page, which is
    // exactly the row a page-scoped scale would never see.
    let rows: Vec<Vec<Value>> = (0..60)
        .map(|i| {
            vec![
                Value::String(format!("{}", 200 + i)),
                Value::Integer(if i == 55 { 900 } else { 9 }),
            ]
        })
        .collect();
    let whole = QueryResult {
        columns: columns.clone(),
        rows: rows.clone(),
    };
    let first_page = QueryResult {
        columns,
        rows: rows[..50].to_vec(),
    };

    let shape = detect(query, &whole).expect("a stats-by result with one numeric metric");
    assert!((shape.max_abs - 900.0).abs() < 1e-9);

    let row_0 = shape.percent(&rows[0][shape.metric]);
    let row_55 = shape.percent(&rows[55][shape.metric]);
    assert!((row_0 - 1.0).abs() < 1e-9, "row 0 is 9 of 900: {row_0}");
    assert!((row_55 - 100.0).abs() < 1e-9, "row 55 fills the track");

    let page_shape = detect(query, &first_page).expect("the page is a stats-by result too");
    assert!((page_shape.max_abs - 9.0).abs() < 1e-9);
    let page_row_0 = page_shape.percent(&rows[0][page_shape.metric]);
    assert!((page_row_0 - 100.0).abs() < 1e-9, "{page_row_0}");
    assert!((page_row_0 - row_0).abs() > 1.0, "{page_row_0} vs {row_0}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use trawl_api::value::{Column, ColumnType};

    const BY_STATUS: &str = "* | stats count() by status";
    /// The "rank services by errors" quick-start query.
    const RANKED: &str =
        "_severity>=error | stats count() as errors by service | sort -errors | head 10";

    /// An empty answer only counts as a refusal when the query parsed:
    /// a syntax error withholds the same way and would prove nothing.
    fn withheld(query: &str, columns: &[String]) -> bool {
        assert!(
            trawl_core::parser::parse(query).is_ok(),
            "the query must parse: {query}"
        );
        group_columns(query, columns).is_empty()
    }

    /// Each column typed by the cells it holds, as a server would.
    fn result(names: &[&str], rows: Vec<Vec<Value>>) -> QueryResult {
        let columns = names
            .iter()
            .enumerate()
            .map(|(idx, n)| {
                let mut fold = trawl_api::value::TypeFold::new();
                for row in &rows {
                    if let Some(cell) = row.get(idx) {
                        fold.observe_value(cell);
                    }
                }
                Column::new(
                    *n,
                    fold.finish()
                        .unwrap_or(trawl_api::value::ColumnType::String),
                )
            })
            .collect();
        QueryResult { columns, rows }
    }

    fn int_rows() -> Vec<Vec<Value>> {
        vec![
            vec![Value::String("200".into()), Value::Integer(940)],
            vec![Value::String("404".into()), Value::Integer(150)],
        ]
    }

    #[test]
    fn detect_reads_the_grouped_field_and_its_metric() {
        let shape = detect(BY_STATUS, &result(&["status", "count"], int_rows())).unwrap();
        assert_eq!(shape.group, 0);
        assert_eq!(shape.metric, 1);
        assert_eq!(shape.group_name, "status");
        assert_eq!(shape.metric_name, "count");
        assert!(!shape.signed);
        assert!((shape.max_abs - 940.0).abs() < f64::EPSILON);
    }

    #[test]
    fn detect_folds_the_group_name_like_the_catalog() {
        let shape = detect(
            "* | stats count() by STATUS",
            &result(&["status", "count"], int_rows()),
        )
        .unwrap();
        assert_eq!(
            shape.group, 0,
            "the grouping key folds to the column the response carries"
        );
        assert_eq!(shape.group_name, "status");
    }

    #[test]
    fn detect_finds_the_group_whichever_column_it_is() {
        // The emitter is free to order the columns; the group is named
        // by the query, never by position.
        let shape = detect(
            BY_STATUS,
            &result(
                &["count", "status"],
                vec![vec![Value::Integer(12), Value::String("500".into())]],
            ),
        )
        .unwrap();
        assert_eq!(shape.group, 1);
        assert_eq!(shape.metric, 0);
    }

    #[test]
    fn detect_accepts_an_aliased_metric() {
        let shape = detect(
            "* | stats count() as n by status",
            &result(&["status", "n"], int_rows()),
        )
        .unwrap();
        assert_eq!(shape.metric_name, "n");
    }

    #[test]
    fn detect_tolerates_null_metrics() {
        let shape = detect(
            BY_STATUS,
            &result(
                &["status", "count"],
                vec![
                    vec![Value::String("200".into()), Value::Integer(940)],
                    vec![Value::String("301".into()), Value::Null],
                ],
            ),
        )
        .unwrap();
        assert!((shape.max_abs - 940.0).abs() < f64::EPSILON);
        assert!((shape.percent(&Value::Null) - 0.0).abs() < f64::EPSILON);
    }

    #[test]
    fn detect_marks_a_negative_column_signed_and_halves_the_track() {
        let shape = detect(
            BY_STATUS,
            &result(
                &["status", "count"],
                vec![
                    vec![Value::String("200".into()), Value::Integer(940)],
                    vec![Value::String("503".into()), Value::Integer(-940)],
                ],
            ),
        )
        .unwrap();
        assert!(shape.signed);
        assert!((shape.percent(&Value::Integer(-940)) - 50.0).abs() < f64::EPSILON);
    }

    #[test]
    fn detect_handles_an_all_zero_column_without_dividing_by_it() {
        let shape = detect(
            BY_STATUS,
            &result(
                &["status", "count"],
                vec![
                    vec![Value::String("200".into()), Value::Integer(0)],
                    vec![Value::String("404".into()), Value::Integer(0)],
                ],
            ),
        )
        .unwrap();
        assert!((shape.max_abs - 0.0).abs() < f64::EPSILON);
        assert!((shape.percent(&Value::Integer(0)) - 0.0).abs() < f64::EPSILON);
    }

    #[test]
    fn detect_scales_large_values_against_the_largest() {
        let shape = detect(
            BY_STATUS,
            &result(
                &["status", "count"],
                vec![
                    vec![Value::String("200".into()), Value::Float(2.5e9)],
                    vec![Value::String("404".into()), Value::Float(5.0e8)],
                ],
            ),
        )
        .unwrap();
        assert!((shape.percent(&Value::Float(5.0e8)) - 20.0).abs() < 1e-9);
        assert!((shape.percent(&Value::Float(2.5e9)) - 100.0).abs() < 1e-9);
    }

    #[test]
    fn detect_refuses_an_empty_page() {
        assert_eq!(
            detect(BY_STATUS, &result(&["status", "count"], vec![])),
            None
        );
    }

    #[test]
    fn detect_refuses_a_non_numeric_metric() {
        assert_eq!(
            detect(
                BY_STATUS,
                &result(
                    &["status", "count"],
                    vec![vec![
                        Value::String("200".into()),
                        Value::String("many".into())
                    ]],
                ),
            ),
            None
        );
        assert_eq!(
            detect(
                BY_STATUS,
                &result(
                    &["status", "count"],
                    vec![vec![Value::String("200".into()), Value::Boolean(true)]],
                ),
            ),
            None
        );
    }

    #[test]
    fn detect_refuses_duplicate_column_names() {
        assert_eq!(
            detect(
                BY_STATUS,
                &result(
                    &["status", "status"],
                    vec![vec![Value::String("200".into()), Value::Integer(1)]],
                ),
            ),
            None
        );
    }

    #[test]
    fn detect_refuses_a_row_that_is_not_as_wide_as_the_header() {
        assert_eq!(
            detect(
                BY_STATUS,
                &result(
                    &["status", "count"],
                    vec![vec![Value::String("200".into())]],
                ),
            ),
            None
        );
    }

    #[test]
    fn detect_refuses_a_result_that_is_not_two_columns() {
        assert_eq!(
            detect(
                "* | stats count() by status, host",
                &result(
                    &["status", "host", "count"],
                    vec![vec![
                        Value::String("200".into()),
                        Value::String("web-01".into()),
                        Value::Integer(3),
                    ]],
                ),
            ),
            None
        );
    }

    #[test]
    fn detect_refuses_more_than_one_aggregation() {
        assert_eq!(
            detect(
                "* | stats count(), avg(latency_ms) by status",
                &result(&["status", "count"], int_rows()),
            ),
            None
        );
    }

    #[test]
    fn detect_refuses_pipelines_that_are_not_a_grouped_stats() {
        for q in [
            "* | top 10 status",
            "* | timechart span=1h count()",
            "* | stats count()",
            "status=200",
            "",
            "| | |",
        ] {
            assert_eq!(
                detect(q, &result(&["status", "count"], int_rows())),
                None,
                "{q}"
            );
        }
    }

    #[test]
    fn detect_charts_a_ranked_stats() {
        // The quick-start "rank services by errors" query: ordering and
        // truncating the groups leaves what each column means alone.
        let shape = detect(
            RANKED,
            &result(
                &["service", "errors"],
                vec![
                    vec![Value::String("api".into()), Value::Integer(40)],
                    vec![Value::String("web".into()), Value::Integer(7)],
                ],
            ),
        )
        .expect("a trailing sort and head keep the grouped shape");
        assert_eq!(shape.group, 0);
        assert_eq!(shape.metric_name, "errors");
    }

    #[test]
    fn detect_skips_trailing_pass_through_stages_but_not_minting_ones() {
        let rows = || result(&["status", "count"], int_rows());
        assert!(detect("* | stats count() by status | sort count", &rows()).is_some());
        // A later `let` or `rename` mints a name, so the grouping the
        // response carries is no longer the one this stats named.
        for q in [
            "* | stats count() by status | let count = count * 2",
            "* | stats count() by status | rename count as n",
            "* | stats count() by status | sort count | rename status as code",
        ] {
            assert!(trawl_core::parser::parse(q).is_ok(), "{q}");
            assert_eq!(detect(q, &rows()), None, "{q}");
        }
    }

    #[test]
    fn detect_refuses_when_a_trailing_projection_removes_the_group() {
        // `table count` keeps one column: the response has no group to
        // draw, whatever the stats named.
        let q = "* | stats count() by status | table count";
        assert!(trawl_core::parser::parse(q).is_ok());
        assert_eq!(
            detect(
                q,
                &result(
                    &["count"],
                    vec![vec![Value::Integer(3)], vec![Value::Integer(1)]]
                ),
            ),
            None
        );
    }

    #[test]
    fn group_columns_names_only_the_grouped_fields() {
        let columns = vec!["status".to_string(), "count".to_string()];
        assert_eq!(group_columns(BY_STATUS, &columns), vec![0]);
        assert_eq!(
            group_columns("* | stats count() by STATUS", &columns),
            vec![0]
        );
    }

    #[test]
    fn group_columns_covers_every_grouped_field() {
        let columns = vec![
            "status".to_string(),
            "host".to_string(),
            "count".to_string(),
        ];
        assert_eq!(
            group_columns("* | stats count() by status, host", &columns),
            vec![0, 1]
        );
    }

    #[test]
    fn group_columns_withholds_a_group_by_on_an_earlier_metric() {
        // `n` is a count the first aggregation invented. A search on it
        // would prepend `n="940"` ahead of the first pipe, where no such
        // field has ever existed.
        let columns = vec!["n".to_string(), "count".to_string()];
        assert!(withheld(
            "* | stats count() as n by service | stats count() by n",
            &columns
        ));
    }

    #[test]
    fn group_columns_withholds_an_alias_that_shadows_a_real_field() {
        // `service` is a real field, but this pipeline's `service`
        // column holds the first stage's counts, so the values in it
        // are not service names.
        let columns = vec!["service".to_string(), "count".to_string()];
        assert!(withheld(
            "* | stats count() as service by host | stats count() by service",
            &columns
        ));
    }

    #[test]
    fn group_columns_folds_case_when_it_matches_a_minted_name() {
        let columns = vec!["total".to_string(), "count".to_string()];
        assert!(withheld(
            "* | stats count() as Total by service | stats count() by total",
            &columns
        ));
    }

    #[test]
    fn group_columns_withholds_a_computed_field() {
        let columns = vec!["bucket".to_string(), "count".to_string()];
        assert!(withheld(
            "* | let bucket = lower(service) | stats count() by bucket",
            &columns
        ));
    }

    #[test]
    fn group_columns_withholds_everything_after_an_unenumerable_stage() {
        // An extraction's field names come out of the data, so no name
        // after one has established provenance — including a real one.
        let columns = vec!["service".to_string(), "count".to_string()];
        assert!(withheld(
            "* | extract \"(?P<ip>[0-9.]+)\" from message | stats count() by service",
            &columns
        ));
    }

    #[test]
    fn group_columns_survives_stages_that_only_pass_names_through() {
        // Filtering and ordering mint nothing, so the field the last
        // stage groups by is still the corpus's own.
        let columns = vec!["status".to_string(), "count".to_string()];
        assert_eq!(
            group_columns(
                "service=nginx | sort _time | stats count() by status",
                &columns
            ),
            vec![0]
        );
    }

    #[test]
    fn group_columns_survives_trailing_pass_through_stages() {
        let columns = vec!["service".to_string(), "errors".to_string()];
        assert_eq!(group_columns(RANKED, &columns), vec![0]);
        assert_eq!(
            group_columns(
                "* | stats count() as errors by service | where errors > 1 | table service, errors",
                &columns
            ),
            vec![0]
        );
        // Stages ahead of the final stats still feed provenance: `errors`
        // is minted there, so a later group by it stays withheld.
        assert!(withheld(
            "* | stats count() as errors by service | stats count() by errors | sort -count",
            &["errors".to_string(), "count".to_string()]
        ));
    }

    #[test]
    fn group_columns_is_empty_after_a_trailing_minting_stage() {
        let columns = vec!["service".to_string(), "errors".to_string()];
        for q in [
            "* | stats count() as errors by service | let errors = errors * 2",
            "* | stats count() as errors by service | rename service as svc",
            "* | stats count() as errors by service | sort -errors | let x = 1 | head 10",
            "* | stats count() by service | eventstats sum(count)",
            "* | stats count() by service | stats count() by count",
        ] {
            assert!(withheld(q, &columns), "{q}");
        }
    }

    #[test]
    fn group_columns_offers_nothing_when_a_trailing_stage_removes_the_group() {
        for (q, columns) in [
            ("* | stats count() by service | table count", vec!["count"]),
            ("* | stats count() by service | drop service", vec!["count"]),
        ] {
            let columns: Vec<String> = columns.into_iter().map(str::to_owned).collect();
            assert!(withheld(q, &columns), "{q}");
        }
    }

    #[test]
    fn group_columns_is_empty_for_any_other_pipeline() {
        let columns = vec!["status".to_string(), "count".to_string()];
        for q in ["* | top 10 status", "* | stats count()", "status=200", ""] {
            assert!(group_columns(q, &columns).is_empty(), "{q}");
        }
    }

    /// A bar's label is the exact table's text for the group cell, decided
    /// by the group column's type, never the spelling: a timestamp group
    /// is shortened as the table shortens it, and RFC 3339 text in a
    /// `string` group shows as sent.
    #[test]
    fn a_group_label_follows_the_group_columns_type() {
        let wire = || Value::String("2026-10-22T12:34:56.120000-07:00".into());
        let typed = |ty: ColumnType| QueryResult {
            columns: vec![
                Column::new("at", ty),
                Column::new("count", ColumnType::Integer),
            ],
            rows: vec![vec![wire(), Value::Integer(3)]],
        };
        let shape = CatShape {
            group: 0,
            metric: 1,
            group_name: "at".to_owned(),
            metric_name: "count".to_owned(),
            signed: false,
            max_abs: 3.0,
        };

        let timestamps = typed(ColumnType::Timestamp);
        assert_eq!(
            shape
                .group_label(&timestamps, &timestamps.rows[0])
                .as_deref(),
            Some("2026-10-22 12:34:56.120")
        );
        assert_eq!(
            shape.group_label(&timestamps, &timestamps.rows[0]),
            Some(cell_text(Some(&ColumnType::Timestamp), &wire())),
            "the label is the exact table's text"
        );

        let strings = typed(ColumnType::String);
        assert_eq!(
            shape.group_label(&strings, &strings.rows[0]).as_deref(),
            Some("2026-10-22T12:34:56.120000-07:00")
        );
        assert_eq!(shape.group_label(&strings, &[]), None);
    }
}
