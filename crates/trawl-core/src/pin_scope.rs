// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The compile-time pin scope walk (ADR-0011).

use crate::ast::{AggExpr, Expr, LiteralValue, PipeStage, Spanned};
use crate::schema::{CanonicalType, FieldTypes, catalog_key};

#[derive(Debug, Clone, Copy)]
pub enum PinnedSubject<'e> {
    Field(&'e str),
    Call(&'e Spanned<Expr>),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PinScope {
    pins: FieldTypes,
}

impl PinScope {
    #[must_use]
    pub fn root(pins: &FieldTypes) -> Self {
        Self { pins: pins.clone() }
    }

    #[must_use]
    pub fn unpinned() -> Self {
        Self::default()
    }

    pub fn fill_unpinned<'a>(
        &mut self,
        names: impl IntoIterator<Item = &'a str>,
        ty: CanonicalType,
    ) {
        for name in names {
            if self.pin_for(name).is_none() {
                self.pins.insert(&catalog_key(name), ty);
            }
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pins.is_empty()
    }

    #[must_use]
    pub fn pin_for(&self, dsl_name: &str) -> Option<CanonicalType> {
        self.pins.pin_for(dsl_name)
    }

    #[must_use]
    pub fn subject_pin<'e>(
        &self,
        expr: &'e Spanned<Expr>,
    ) -> Option<(PinnedSubject<'e>, CanonicalType)> {
        match &expr.node {
            Expr::FieldRef(name) => self
                .pin_for(name)
                .map(|pin| (PinnedSubject::Field(name.as_str()), pin)),
            Expr::FunctionCall { name, args } => {
                let pin = crate::emitter::function_result_pin(name)?;
                let (first, rest) = args.split_first()?;
                if !matches!(first.node, Expr::FieldRef(_)) {
                    return None;
                }
                if !rest
                    .iter()
                    .all(|a| matches!(a.node, Expr::Literal(LiteralValue::String(_))))
                {
                    return None;
                }
                Some((PinnedSubject::Call(expr), pin))
            }
            _ => None,
        }
    }

    /// The match is exhaustive on purpose — a new stage variant must state
    /// its scope rule here or fail to compile, never silently keep a wrong
    /// pin.
    pub fn advance(&mut self, stage: &PipeStage) {
        match stage {
            PipeStage::Where(_)
            | PipeStage::Sort(_)
            | PipeStage::Limit(_)
            | PipeStage::Tail(_)
            | PipeStage::Sample(_)
            | PipeStage::Dedup(_) => {}
            PipeStage::Table(t) => self.restrict_to_names(t.fields.iter().map(String::as_str)),
            PipeStage::Drop(d) => {
                for field in &d.fields {
                    self.pins.remove(&catalog_key(field));
                }
            }
            PipeStage::Rename(r) => {
                // Parallel, like `let`: every source resolves against the
                // pre-stage scope, because the SQL aliases every source
                // off the pre-stage row.
                let resolved: Vec<(String, Option<CanonicalType>)> = r
                    .renames
                    .iter()
                    .map(|(old, new)| (catalog_key(new), self.pin_for(old)))
                    .collect();
                for (old, _) in &r.renames {
                    self.pins.remove(&catalog_key(old));
                }
                for (target, pin) in resolved {
                    match pin {
                        Some(pin) => self.pins.insert(&target, pin),
                        None => self.pins.remove(&target),
                    }
                }
            }
            PipeStage::Let(l) => {
                // Two passes so every source pin resolves against the
                // pre-stage scope.
                let resolved: Vec<(String, Option<CanonicalType>)> = l
                    .assignments
                    .iter()
                    .map(|(target, expr)| {
                        let pin = match &expr.node {
                            Expr::FieldRef(source) => self.pin_for(source),
                            Expr::FunctionCall { name, .. } => {
                                crate::emitter::function_result_pin(name)
                            }
                            _ => None,
                        };
                        (catalog_key(target), pin)
                    })
                    .collect();
                for (target, pin) in resolved {
                    match pin {
                        Some(pin) => self.pins.insert(&target, pin),
                        None => self.pins.remove(&target),
                    }
                }
            }
            PipeStage::Stats(s) => {
                self.restrict_to_names(s.group_by.iter().map(String::as_str));
                self.remove_agg_outputs(&s.aggregations);
            }
            PipeStage::Timechart(t) => {
                // The `_time` output is the computed bucket, not the
                // stored column — killed by the restriction along with
                // the aggregate aliases.
                self.restrict_to_names(t.group_by.iter().map(String::as_str));
                self.remove_agg_outputs(&t.aggregations);
            }
            PipeStage::Top(t) => {
                self.restrict_to_names(
                    std::iter::once(t.field.as_str()).chain(t.by.iter().map(String::as_str)),
                );
                self.pins.remove("count");
            }
            PipeStage::Rare(r) => {
                self.restrict_to_names(
                    std::iter::once(r.field.as_str()).chain(r.by.iter().map(String::as_str)),
                );
                self.pins.remove("count");
            }
            PipeStage::Pivot(p) => {
                self.restrict_to_names(p.by.iter().map(String::as_str));
            }
            PipeStage::EventStats(es) => self.remove_agg_outputs(&es.aggregations),
            PipeStage::Extract(e) => match &e.mode {
                crate::ast::ExtractMode::Regex(pattern) => {
                    // The emitter rejects a body that does not parse;
                    // nothing to scrub here for one.
                    if let Ok(captures) = crate::pattern::price::captures(pattern) {
                        for capture in captures {
                            self.pins.remove(&catalog_key(&capture.name));
                        }
                    }
                }
                crate::ast::ExtractMode::KeyValue { .. } => {}
            },
            PipeStage::FromSaved(_) => self.pins = FieldTypes::new(),
        }
    }

    /// [`FieldTypes`] iterates a `BTreeMap`, so the list comes out in key
    /// order and the wire order is stable.
    fn severity_columns(&self) -> Vec<String> {
        self.pins
            .iter()
            .filter(|&(field, ty)| {
                ty == CanonicalType::Severity && field != crate::schema::SEVERITY
            })
            .map(|(field, _)| field.to_owned())
            .collect()
    }

    fn restrict_to_names<'a>(&mut self, names: impl Iterator<Item = &'a str>) {
        let keep: Vec<String> = names.map(catalog_key).collect();
        self.pins.restrict_to(&keep);
    }

    fn remove_agg_outputs(&mut self, aggregations: &[AggExpr]) {
        for agg in aggregations {
            let name = crate::projection::agg_output_name(agg);
            self.pins.remove(&catalog_key(&name));
        }
    }
}

#[must_use]
pub fn severity_output_columns(pipeline: &[Spanned<PipeStage>], root: &PinScope) -> Vec<String> {
    let mut scope = root.clone();
    for stage in pipeline {
        scope.advance(&stage.node);
    }
    scope.severity_columns()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{FromSavedStage, SavedRunSelector};
    use crate::parser;
    use crate::schema::CanonicalType as CT;

    fn pins(entries: &[(&str, CT)]) -> FieldTypes {
        let mut ft = FieldTypes::new();
        for (field, ty) in entries {
            ft.insert(field, *ty);
        }
        ft
    }

    fn walk(dsl: &str, root: &[(&str, CT)]) -> PinScope {
        let query = parser::parse(dsl).expect("dsl parses");
        let mut scope = PinScope::root(&pins(root));
        for stage in &query.pipeline {
            scope.advance(&stage.node);
        }
        scope
    }

    type RootPins<'a> = &'a [(&'a str, CT)];
    type ExpectedPins<'a> = &'a [(&'a str, Option<CT>)];

    fn assert_walk(dsl: &str, root: RootPins<'_>, expected: ExpectedPins<'_>) {
        let scope = walk(dsl, root);
        for (field, pin) in expected {
            assert_eq!(scope.pin_for(field), *pin, "{dsl} -> {field}");
        }
    }

    const ROOT: RootPins<'_> = &[
        ("status", CT::Varchar),
        ("dur", CT::BigInt),
        ("service", CT::Varchar),
        ("_time", CT::Timestamp),
    ];

    #[test]
    fn selection_and_ordering_stages_pass_the_scope_through() {
        for dsl in [
            "* | sort status",
            "* | limit 5",
            "* | head 5",
            "* | tail 5",
            "* | dedup host",
            "* | sample 10%",
            "* | where status > 400",
        ] {
            let scope = walk(dsl, ROOT);
            assert_eq!(scope.pin_for("status"), Some(CT::Varchar), "{dsl}");
            assert_eq!(scope.pin_for("dur"), Some(CT::BigInt), "{dsl}");
        }
    }

    #[test]
    fn rename_scope_transitions() {
        assert!(parser::parse("* | rename status as x, dur as x").is_err());
        assert!(parser::parse("* | rename status as X, dur as x").is_err());

        let cases: &[(&str, ExpectedPins<'_>)] = &[
            (
                "* | rename status as st",
                &[("st", Some(CT::Varchar)), ("status", None)],
            ),
            ("* | rename unpinned as status", &[("status", None)]),
            (
                "* | rename dur as status",
                &[("status", Some(CT::BigInt)), ("dur", None)],
            ),
            (
                "* | rename status as dur, dur as d2",
                &[
                    ("dur", Some(CT::Varchar)),
                    ("d2", Some(CT::BigInt)),
                    ("status", None),
                ],
            ),
            (
                "* | rename status as dur, dur as status",
                &[("status", Some(CT::BigInt)), ("dur", Some(CT::Varchar))],
            ),
            (
                "* | rename status as x, dur as y",
                &[
                    ("x", Some(CT::Varchar)),
                    ("y", Some(CT::BigInt)),
                    ("status", None),
                ],
            ),
            (
                "* | rename Status as St",
                &[
                    ("st", Some(CT::Varchar)),
                    ("ST", Some(CT::Varchar)),
                    ("status", None),
                ],
            ),
        ];
        for (dsl, expected) in cases {
            assert_walk(dsl, ROOT, expected);
        }
    }

    #[test]
    fn let_and_declared_pin_transitions() {
        let cases: &[(&str, RootPins<'_>, ExpectedPins<'_>)] = &[
            (
                "* | let s2 = status",
                ROOT,
                &[("s2", Some(CT::Varchar)), ("status", Some(CT::Varchar))],
            ),
            (
                "* | let status = dur * 2",
                ROOT,
                &[("status", None), ("dur", Some(CT::BigInt))],
            ),
            ("* | let status = lower(status)", ROOT, &[("status", None)]),
            (
                "* | let a = status, b = a",
                ROOT,
                &[("a", Some(CT::Varchar)), ("b", None)],
            ),
            (
                "* | let status = 1, x = status",
                ROOT,
                &[("status", None), ("x", Some(CT::Varchar))],
            ),
            ("* | let t = _time", ROOT, &[("t", Some(CT::Timestamp))]),
            ("* | let t = timestamp", ROOT, &[("t", None)]),
            ("* | let s = sev(level)", ROOT, &[("s", Some(CT::Severity))]),
            (
                r#"* | let s = sev(level, "syslog")"#,
                &[],
                &[("s", Some(CT::Severity))],
            ),
            ("* | let s = lower(level)", ROOT, &[("s", None)]),
            (
                "* | let s = sev(level) | stats count() by s",
                ROOT,
                &[("s", Some(CT::Severity)), ("count", None)],
            ),
            (
                "* | let s = sev(level) | stats max(s) as s",
                ROOT,
                &[("s", None)],
            ),
            (
                "* | let s = sev(level) | rename s as sv",
                ROOT,
                &[("sv", Some(CT::Severity)), ("s", None)],
            ),
        ];
        for (dsl, root, expected) in cases {
            assert_walk(dsl, root, expected);
        }
    }

    #[test]
    fn projection_and_extract_transitions() {
        let cases: &[(&str, RootPins<'_>, ExpectedPins<'_>)] = &[
            (
                "* | table status, host",
                ROOT,
                &[
                    ("status", Some(CT::Varchar)),
                    ("dur", None),
                    ("service", None),
                ],
            ),
            (
                "* | fields dur",
                ROOT,
                &[("dur", Some(CT::BigInt)), ("status", None)],
            ),
            (
                "* | drop status",
                ROOT,
                &[("status", None), ("dur", Some(CT::BigInt))],
            ),
            (
                r#"* | extract "(?P<status>\d+)" from message"#,
                ROOT,
                &[("status", None), ("dur", Some(CT::BigInt))],
            ),
            (
                "* | extract kv",
                ROOT,
                &[("status", Some(CT::Varchar)), ("dur", Some(CT::BigInt))],
            ),
        ];
        for (dsl, root, expected) in cases {
            assert_walk(dsl, root, expected);
        }

        let mut scope = PinScope::root(&pins(ROOT));
        scope.advance(&PipeStage::FromSaved(FromSavedStage {
            name: "daily".into(),
            run: SavedRunSelector::Latest,
        }));
        assert!(scope.is_empty());
        assert_eq!(scope.pin_for("status"), None);
    }

    #[test]
    fn aggregation_scope_transitions() {
        let cases: &[(&str, RootPins<'_>, ExpectedPins<'_>)] = &[
            (
                "* | stats count() by status",
                ROOT,
                &[
                    ("status", Some(CT::Varchar)),
                    ("dur", None),
                    ("count", None),
                ],
            ),
            (
                "* | stats avg(x) as dur by status",
                ROOT,
                &[("dur", None), ("status", Some(CT::Varchar))],
            ),
            (
                "* | timechart span=5m count() by service",
                ROOT,
                &[
                    ("service", Some(CT::Varchar)),
                    ("_time", None),
                    ("timestamp", None),
                    ("status", None),
                ],
            ),
            (
                "* | top 5 status by service",
                ROOT,
                &[
                    ("status", Some(CT::Varchar)),
                    ("service", Some(CT::Varchar)),
                    ("dur", None),
                    ("count", None),
                ],
            ),
            (
                "* | rare 5 status by service",
                ROOT,
                &[
                    ("status", Some(CT::Varchar)),
                    ("service", Some(CT::Varchar)),
                    ("dur", None),
                    ("count", None),
                ],
            ),
            (
                "* | top 5 status",
                &[("status", CT::Varchar), ("count", CT::BigInt)],
                &[("status", Some(CT::Varchar)), ("count", None)],
            ),
            (
                "* | pivot count() on status by service",
                ROOT,
                &[
                    ("service", Some(CT::Varchar)),
                    ("status", None),
                    ("dur", None),
                ],
            ),
            (
                "* | eventstats avg(dur) as avg_dur by service",
                &[
                    ("dur", CT::BigInt),
                    ("service", CT::Varchar),
                    ("avg_dur", CT::Double),
                ],
                &[
                    ("dur", Some(CT::BigInt)),
                    ("service", Some(CT::Varchar)),
                    ("avg_dur", None),
                ],
            ),
            (
                "* | eventstats avg(x) as dur",
                &[("dur", CT::BigInt)],
                &[("dur", None)],
            ),
        ];
        for (dsl, root, expected) in cases {
            assert_walk(dsl, root, expected);
        }
    }

    #[test]
    fn subject_pin_admits_a_pinned_field_and_a_declaring_call() {
        let scope = PinScope::root(&pins(ROOT));
        let subject = |dsl: &str| {
            let query = parser::parse(dsl).expect("parses");
            let PipeStage::Where(w) = &query.pipeline[0].node else {
                panic!("{dsl} needs a where stage")
            };
            let Expr::Binary { lhs, .. } = &w.condition.node else {
                panic!("{dsl} needs a binary condition")
            };
            let expr: &crate::ast::Spanned<Expr> = lhs;
            scope
                .subject_pin(expr)
                .map(|(subject, pin)| (matches!(subject, PinnedSubject::Call(_)), pin))
        };
        assert_eq!(subject("* | where status == 1"), Some((false, CT::Varchar)));
        assert_eq!(subject("* | where unpinned == 1"), None);
        assert_eq!(
            subject("* | where sev(level) == 1"),
            Some((true, CT::Severity))
        );
        assert_eq!(
            subject(r#"* | where sev(level, "syslog") == 1"#),
            Some((true, CT::Severity))
        );
        assert_eq!(subject("* | where sev(lower(level)) == 1"), None);
        assert_eq!(subject("* | where sev(level, other) == 1"), None);
        assert_eq!(subject("* | where lower(status) == 1"), None);
        assert_eq!(subject("* | where status + 1 == 1"), None);
    }

    #[test]
    fn severity_output_columns_names_declared_columns_only() {
        let names = |dsl: &str, root: &[(&str, CT)]| {
            let query = parser::parse(dsl).expect("dsl parses");
            severity_output_columns(&query.pipeline, &PinScope::root(&pins(root)))
        };
        assert_eq!(names("* | let s = sev(level)", &[]), ["s"]);
        assert_eq!(
            names("* | let s = sev(level) | stats count() by s", &[]),
            ["s"]
        );
        assert!(names("* | let s = sev(level) | table message", &[]).is_empty());
        assert!(names("* | let s = sev(level) | stats count()", &[]).is_empty());
        assert!(names("* | let s = lower(level)", &[]).is_empty());
        assert!(names("*", SEVERITY_ROOT).is_empty());
        assert_eq!(names("* | rename _severity as sv", SEVERITY_ROOT), ["sv"]);
        assert_eq!(names("* | let sv = _severity", SEVERITY_ROOT), ["sv"]);
    }

    const SEVERITY_ROOT: &[(&str, CT)] = &[("_severity", CT::Severity), ("message", CT::Varchar)];

    #[test]
    fn fill_unpinned_behavior() {
        let mut scope = PinScope::root(&pins(ROOT));
        scope.fill_unpinned(["bucket"], CT::Timestamp);
        assert_eq!(scope.pin_for("bucket"), Some(CT::Timestamp));
        assert_eq!(scope.pin_for("status"), Some(CT::Varchar));

        // Existing pins win; empty iterator is a no-op.
        let mut scope = PinScope::root(&pins(ROOT));
        scope.fill_unpinned(["status", "dur"], CT::Timestamp);
        assert_eq!(scope, PinScope::root(&pins(ROOT)));
        scope.fill_unpinned(std::iter::empty(), CT::Timestamp);
        assert_eq!(scope, PinScope::root(&pins(ROOT)));

        // Mixed case folds consistently both when filling and when preserving existing pins.
        let mut scope = PinScope::unpinned();
        scope.fill_unpinned(["Time"], CT::Timestamp);
        assert_eq!(scope.pin_for("Time"), Some(CT::Timestamp));
        assert_eq!(scope.pin_for("time"), Some(CT::Timestamp));
        let mut scope = PinScope::root(&pins(&[("time", CT::Varchar)]));
        scope.fill_unpinned(["TIME"], CT::Timestamp);
        assert_eq!(scope.pin_for("Time"), Some(CT::Varchar));

        // Filling a clone does not mutate the source.
        let source = PinScope::root(&pins(ROOT));
        let mut filled = source.clone();
        filled.fill_unpinned(["bucket"], CT::Timestamp);
        assert_eq!(filled.pin_for("bucket"), Some(CT::Timestamp));
        assert_eq!(source.pin_for("bucket"), None);
        assert_eq!(source, PinScope::root(&pins(ROOT)));
    }

    #[test]
    fn unpinned_scope_stays_empty_and_cheap() {
        let mut scope = PinScope::unpinned();
        assert!(scope.is_empty());
        let query = parser::parse("* | rename a as b | stats count() by b").expect("parses");
        for stage in &query.pipeline {
            scope.advance(&stage.node);
        }
        assert!(scope.is_empty());
    }
}
