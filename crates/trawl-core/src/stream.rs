// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Streaming pipeline compiler and executor.
//!
//! Compiles pipe stages from the AST into an in-memory evaluation plan
//! for the SSE streaming path. Two modes:
//!
//! - **pass-through**: events flow through per-event transforms (table,
//!   drop, rename, where, let, extract, dedup, limit, tail).
//! - **aggregation**: events feed into accumulators, periodic snapshots
//!   are emitted (stats, timechart, top, rare).

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::aggregate::Aggregate;
use crate::ast::{
    AggExpr, DedupStage, DropStage, Expr, ExtractMode, ExtractStage, LetStage, LimitStage,
    PipeStage, RenameStage, Spanned, TableStage, TrawlDuration, WhereStage,
};
use crate::cancel::{Cancelled, Stop};
use crate::context::EvalContext;
use crate::eval::{EvalValue, bind_event_key, eval_expr_with_pins};
use crate::pattern::table::PatternTable;
use crate::pattern::{PatternError, PatternKind, Preparer};
use crate::pin_scope::PinScope;
use crate::row::{self, Row};

pub enum StreamPlan {
    PassThrough(Vec<CompiledStage>),
    Aggregate {
        pre_stages: Vec<CompiledStage>,
        aggregation: CompiledAggregation,
        post_stages: Vec<CompiledStage>,
    },
}

impl fmt::Debug for StreamPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PassThrough(stages) => f.debug_tuple("PassThrough").field(&stages.len()).finish(),
            Self::Aggregate { .. } => f.debug_struct("Aggregate").finish_non_exhaustive(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamPlanError {
    UnsupportedStage {
        stage: String,
        reason: String,
    },
    /// Never [`PatternError::Cancelled`], which is [`Self::Cancelled`].
    Pattern(PatternError),
    /// The emitter's sentence, verbatim. This compiler does not call
    /// `validate_pipeline`, so it runs `check_positions` and `check_calls`
    /// itself.
    InvalidFunction(String),
    /// A pinned comparison the shared rule table refuses (ADR-0013).
    InvalidComparison(String),
    /// An `extract` capture group naming trawl's `_` namespace (ADR-0013 §5).
    ReservedName(String),
    /// A projecting stage that would mint two columns of one name
    /// (ADR-0013 ruling 8).
    ProjectionCollision(String),
    /// A pipeline over the bind-time expansion budget (ADR-0024).
    TooComplex(String),
    /// The ledger's stop was requested while the plan prepared its
    /// patterns ([`Preparer::with_stop`]). The work that owned the plan
    /// ended, so this is no verdict on the query.
    Cancelled,
}

impl fmt::Display for StreamPlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedStage { stage, reason } => {
                write!(f, "{stage} is not supported in streaming mode: {reason}")
            }
            // regex-syntax's own text, framed as the parser frames it.
            Self::Pattern(PatternError::Syntax(msg)) => write!(f, "invalid regex: {msg}"),
            Self::Pattern(refusal) => write!(f, "{refusal}"),
            Self::InvalidFunction(msg) | Self::ProjectionCollision(msg) | Self::TooComplex(msg) => {
                write!(f, "{msg}")
            }
            Self::InvalidComparison(msg) => write!(f, "invalid comparison: {msg}"),
            Self::ReservedName(msg) => write!(f, "unsupported operation: {msg}"),
            Self::Cancelled => fmt::Display::fmt(&crate::cancel::Cancelled, f),
        }
    }
}

impl std::error::Error for StreamPlanError {}

impl From<PatternError> for StreamPlanError {
    fn from(error: PatternError) -> Self {
        match error {
            PatternError::Cancelled => Self::Cancelled,
            refusal => Self::Pattern(refusal),
        }
    }
}

/// `pins` is the pin scope in force at the first stage of `pipeline`
/// (ADR-0011): the catalog snapshot's root for a whole-pipeline SSE
/// stream, or the scope stamped at the kv split for a `rust_stages`
/// batch tail.
///
/// `last` is the query's `last=` window, which only a `timechart` with
/// no `span=` reads (ADR-0038). A live stream passes `None`.
pub fn compile_stream_plan(
    pipeline: &[Spanned<PipeStage>],
    pins: &PinScope,
    last: Option<TrawlDuration>,
) -> Result<StreamPlan, StreamPlanError> {
    compile_stream_plan_with(pipeline, pins, last, &mut Preparer::new())
}

/// [`compile_stream_plan`], building the plan's patterns through
/// `preparer`.
///
/// The ledger can be the one the query's live filter prepared through,
/// so a pattern the filter and the plan both read is built and charged
/// once. Evaluation cannot reach a ledger.
///
/// # Errors
///
/// As [`compile_stream_plan`], and [`StreamPlanError::Pattern`] for a
/// pattern the plan cannot prepare, the regex budget's refusal among them.
/// [`StreamPlanError::Cancelled`] once the ledger's stop is requested.
pub fn compile_stream_plan_with(
    pipeline: &[Spanned<PipeStage>],
    pins: &PinScope,
    last: Option<TrawlDuration>,
    preparer: &mut Preparer,
) -> Result<StreamPlan, StreamPlanError> {
    // One order decides which refusal a query gets, in every lane (ADR-0001).
    crate::complexity::check_pipeline_complexity(pipeline)
        .map_err(|refusal| StreamPlanError::TooComplex(refusal.to_string()))?;

    crate::aggregate::check_positions(pipeline)
        .map_err(|e| StreamPlanError::InvalidFunction(e.to_string()))?;

    crate::calls::check_calls(pipeline)
        .map_err(|e| StreamPlanError::InvalidFunction(e.to_string()))?;

    for stage in pipeline {
        crate::projection::check_projection(&stage.node)
            .map_err(StreamPlanError::ProjectionCollision)?;
    }

    let agg_idx = pipeline.iter().position(|s| is_agg_stage(&s.node));

    let mut scope = pins.clone();

    if let Some(idx) = agg_idx {
        if pipeline[idx + 1..].iter().any(|s| is_agg_stage(&s.node)) {
            return Err(StreamPlanError::UnsupportedStage {
                stage: "multiple aggregations".to_string(),
                reason: "only one aggregation stage is supported in streaming mode".to_string(),
            });
        }

        let mut pre_stages = Vec::new();
        for spanned in &pipeline[..idx] {
            pre_stages.push(compile_per_event_stage(spanned, &scope, preparer)?);
            scope.advance(&spanned.node);
        }

        let aggregation = compile_aggregation(&pipeline[idx].node, last)?;
        scope.advance(&pipeline[idx].node);

        let mut post_stages = Vec::new();
        for spanned in &pipeline[idx + 1..] {
            post_stages.push(compile_per_event_stage(spanned, &scope, preparer)?);
            scope.advance(&spanned.node);
        }

        Ok(StreamPlan::Aggregate {
            pre_stages,
            aggregation,
            post_stages,
        })
    } else {
        let mut stages = Vec::new();
        for spanned in pipeline {
            stages.push(compile_per_event_stage(spanned, &scope, preparer)?);
            scope.advance(&spanned.node);
        }
        Ok(StreamPlan::PassThrough(stages))
    }
}

fn is_agg_stage(stage: &PipeStage) -> bool {
    matches!(
        stage,
        PipeStage::Stats(_) | PipeStage::Timechart(_) | PipeStage::Top(_) | PipeStage::Rare(_)
    )
}

fn compile_per_event_stage(
    spanned: &Spanned<PipeStage>,
    scope: &PinScope,
    preparer: &mut Preparer,
) -> Result<CompiledStage, StreamPlanError> {
    match &spanned.node {
        PipeStage::Table(s) => Ok(compile_table(s)),
        PipeStage::Drop(s) => Ok(compile_drop(s)),
        PipeStage::Rename(s) => Ok(compile_rename(s)),
        PipeStage::Limit(s) => Ok(compile_limit(s)),
        PipeStage::Tail(s) => Ok(CompiledStage::Tail { count: s.count }),
        PipeStage::Where(s) => compile_where(s, scope, preparer),
        PipeStage::Let(s) => compile_let(s, scope, preparer),
        PipeStage::Extract(s) => compile_extract(s, preparer),
        PipeStage::Dedup(s) => Ok(compile_dedup(s)),

        PipeStage::Sort(_) => Err(StreamPlanError::UnsupportedStage {
            stage: "sort".to_string(),
            reason: "contradicts real-time arrival order".to_string(),
        }),
        PipeStage::Pivot(_) => Err(StreamPlanError::UnsupportedStage {
            stage: "pivot".to_string(),
            reason: "dynamic column structure breaks progressive rendering".to_string(),
        }),

        PipeStage::Stats(_) | PipeStage::Timechart(_) | PipeStage::Top(_) | PipeStage::Rare(_) => {
            Err(StreamPlanError::UnsupportedStage {
                stage: stage_name(&spanned.node).to_string(),
                reason: "aggregation stages cannot appear as pre/post stages".to_string(),
            })
        }
        PipeStage::Sample(_) => Err(StreamPlanError::UnsupportedStage {
            stage: "sample".to_string(),
            reason: "statistical sampling requires the full dataset".to_string(),
        }),
        PipeStage::EventStats(_) => Err(StreamPlanError::UnsupportedStage {
            stage: "eventstats".to_string(),
            reason: "window functions require the full dataset".to_string(),
        }),
        PipeStage::FromSaved(_) => Err(StreamPlanError::UnsupportedStage {
            stage: "from".to_string(),
            reason: "saved query sources are not supported in streaming mode".to_string(),
        }),
    }
}

fn stage_name(stage: &PipeStage) -> &'static str {
    match stage {
        PipeStage::Stats(_) => "stats",
        PipeStage::Where(_) => "where",
        PipeStage::Sort(_) => "sort",
        PipeStage::Limit(_) => "limit",
        PipeStage::Table(_) => "table",
        PipeStage::Top(_) => "top",
        PipeStage::Rare(_) => "rare",
        PipeStage::Drop(_) => "drop",
        PipeStage::Let(_) => "let",
        PipeStage::Extract(_) => "extract",
        PipeStage::Dedup(_) => "dedup",
        PipeStage::Timechart(_) => "timechart",
        PipeStage::Pivot(_) => "pivot",
        PipeStage::Tail(_) => "tail",
        PipeStage::Rename(_) => "rename",
        PipeStage::Sample(_) => "sample",
        PipeStage::EventStats(_) => "eventstats",
        PipeStage::FromSaved(_) => "from",
    }
}

pub enum CompiledStage {
    Table {
        fields: Vec<String>,
    },
    Drop {
        fields: HashSet<String>,
    },
    Rename {
        renames: Vec<(String, String)>,
    },
    /// `count` is the cap as written, kept beside the live counter
    /// because a post-aggregation limit is re-armed for every emitted
    /// snapshot ([`reset_limit`](CompiledStage::reset_limit)).
    Limit {
        count: u64,
        remaining: AtomicU64,
    },
    /// Pass through (ring buffer sizing is handled by the TUI).
    Tail {
        count: u64,
    },
    Where {
        condition: Spanned<crate::ast::Expr>,
        pins: PinScope,
        patterns: PatternTable,
    },
    Let {
        assignments: Vec<(String, Spanned<crate::ast::Expr>)>,
        pins: PinScope,
        patterns: PatternTable,
    },
    ExtractRegex {
        /// The regex body as written, the key `patterns` holds it under.
        body: String,
        captures: Vec<String>,
        patterns: PatternTable,
        source_field: String,
    },
    ExtractKv {
        source_field: String,
        separator: char,
    },
    Dedup {
        fields: Vec<String>,
        seen: HashSet<Vec<Option<String>>>,
        max_entries: usize,
    },
}

impl fmt::Debug for CompiledStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Table { fields } => f.debug_struct("Table").field("fields", fields).finish(),
            Self::Drop { fields } => f.debug_struct("Drop").field("fields", fields).finish(),
            Self::Rename { renames } => f.debug_struct("Rename").field("renames", renames).finish(),
            Self::Limit { count, remaining } => f
                .debug_struct("Limit")
                .field("count", count)
                .field("remaining", &remaining.load(Ordering::Relaxed))
                .finish(),
            Self::Tail { count } => f.debug_struct("Tail").field("count", count).finish(),
            Self::Where { .. } => f.debug_struct("Where").finish_non_exhaustive(),
            Self::Let { assignments, .. } => f
                .debug_struct("Let")
                .field("num_assignments", &assignments.len())
                .finish(),
            Self::ExtractRegex { source_field, .. } => f
                .debug_struct("ExtractRegex")
                .field("source_field", source_field)
                .finish_non_exhaustive(),
            Self::ExtractKv {
                source_field,
                separator,
            } => f
                .debug_struct("ExtractKv")
                .field("source_field", source_field)
                .field("separator", separator)
                .finish(),
            Self::Dedup {
                fields,
                max_entries,
                ..
            } => f
                .debug_struct("Dedup")
                .field("fields", fields)
                .field("max_entries", max_entries)
                .finish(),
        }
    }
}

impl CompiledStage {
    /// Re-arm a `limit`, and leave every other stage alone. Only
    /// [`emit_snapshot`] calls it, on post-aggregation stages, so a
    /// pre-aggregation `limit` stays spent for the life of the subscription.
    fn reset_limit(&mut self) {
        if let Self::Limit { count, remaining } = self {
            remaining.store(*count, Ordering::Relaxed);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageResult {
    Pass,
    Filtered,
    Done,
}

/// What one live event produced (ADR-0017 §3).
#[derive(Debug, Clone, PartialEq)]
pub enum LiveOutcome {
    Emit(Row),
    Filtered,
    Done,
}

/// The one per-event door of the live lane: match the search stage,
/// then run the pipeline stages, both under a single instant.
///
/// No clock read anywhere below `ctx`, so the filter's `last=` window and
/// the pipeline's `now()` cannot sample two instants.
///
/// # Errors
///
/// [`PatternError::Missing`] when a stage has no prepared pattern for an
/// operand ([`apply_stage`]). The event is neither emitted nor filtered:
/// the plan is broken, and the caller ends the subscription.
/// [`PatternError::Cancelled`] when a regex call of the filter or of a
/// stage finds the stop it was prepared under requested
/// ([`Preparer::with_stop`]): the work ended, and the event got no verdict.
pub fn accept_event(
    filter: &crate::filter::CompiledFilter,
    stages: &mut [CompiledStage],
    event: &serde_json::Map<String, serde_json::Value>,
    ctx: &EvalContext,
) -> Result<LiveOutcome, PatternError> {
    // The search-stage filter reads the bus JSON directly — no
    // conversion on the firehose, only on the events that match.
    if !filter.matches_at(event, ctx)? {
        return Ok(LiveOutcome::Filtered);
    }

    let mut row = row::from_json(event);
    for stage in stages.iter_mut() {
        match apply_stage(stage, &mut row, ctx)? {
            StageResult::Pass => {}
            StageResult::Filtered => return Ok(LiveOutcome::Filtered),
            StageResult::Done => return Ok(LiveOutcome::Done),
        }
    }
    Ok(LiveOutcome::Emit(row))
}

/// The aggregate lane's per-event door: the same [`accept_event`] rule,
/// with the surviving row fed into the accumulators.
///
/// Returns whether the event reached the aggregation — the caller's
/// snapshot-threshold counter. A pre-stage `Done` drops the event and
/// does not end the subscription: an aggregate stream's output is the
/// snapshot, and a `limit` before the aggregation bounds what feeds it.
///
/// # Errors
///
/// As [`accept_event`]; the event feeds nothing.
pub fn accept_event_into_aggregate(
    filter: &crate::filter::CompiledFilter,
    pre_stages: &mut [CompiledStage],
    aggregation: &mut CompiledAggregation,
    event: &serde_json::Map<String, serde_json::Value>,
    ctx: &EvalContext,
) -> Result<bool, PatternError> {
    Ok(match accept_event(filter, pre_stages, event, ctx)? {
        LiveOutcome::Emit(row) => {
            aggregation.feed_event(&row, ctx);
            true
        }
        LiveOutcome::Filtered | LiveOutcome::Done => false,
    })
}

/// The instant one emitted aggregate snapshot reads `now()` at.
///
/// A distinct type, not a second `EvalContext` parameter, because the
/// events that fed that snapshot each sampled their own instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotContext(EvalContext);

impl SnapshotContext {
    /// The snapshot's instant, sampled by the caller at the start of the
    /// snapshot attempt, before the rows are taken, so the sample point
    /// is deterministic even when the post-stages later drop every row.
    #[must_use]
    pub fn new(at: EvalContext) -> Self {
        Self(at)
    }
}

/// Take an aggregate snapshot and run its post-stages, every row under
/// the one snapshot instant.
///
/// Deliberately not shared with `post_process::apply_aggregate`, whose
/// `StageResult::Done` ends the whole result set: here it drops the
/// current row and the next row still gets its chance.
///
/// # Errors
///
/// As [`apply_stage`], for a post-stage; no partial snapshot is returned.
pub fn emit_snapshot(
    aggregation: &CompiledAggregation,
    post_stages: &mut [CompiledStage],
    ctx: &SnapshotContext,
) -> Result<(Vec<String>, Vec<Row>), PatternError> {
    for stage in post_stages.iter_mut() {
        stage.reset_limit();
    }
    let columns = aggregate_output_schema::<()>(aggregation, post_stages)
        .into_iter()
        .map(|column| column.name)
        .collect();
    let (_, snapshot) = aggregation.snapshot();
    let mut rows = Vec::with_capacity(snapshot.len());
    'row: for mut row in snapshot {
        for stage in post_stages.iter_mut() {
            match apply_stage(stage, &mut row, &ctx.0)? {
                StageResult::Pass => {}
                StageResult::Filtered | StageResult::Done => continue 'row,
            }
        }
        rows.push(row);
    }
    Ok((columns, rows))
}

/// How many events an aggregate run feeds before the end of a bus batch
/// takes a snapshot ([`LiveRun::end_of_batch`]). A timer takes one too
/// ([`LiveRun::snapshot`]), whichever comes first.
pub const SNAPSHOT_EVENT_THRESHOLD: u64 = 100;

/// The most events one live job evaluates (ADR-0063), as the chunk
/// calibration chose it: `docs/evidence/issue-336/live-chunk.txt`.
pub const LIVE_CHUNK_EVENTS: usize = 256;

/// One live subscription's evaluation, owned in one value, so a driver can
/// move it into a blocking job and back between chunks (ADR-0063).
///
/// A cancelled run is over. Its stop stays requested, so every later call
/// answers [`LiveError::Cancelled`] again, and its caller drops it.
#[derive(Debug)]
pub struct LiveRun {
    filter: crate::filter::CompiledFilter,
    plan: StreamPlan,
    fed: u64,
    stop: Stop,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct ChunkOutput {
    /// An aggregate plan emits none here: its output is the snapshot.
    pub rows: Vec<Row>,
    /// Why the run ended inside the chunk, if it did. The events after
    /// the one that ended it were not evaluated.
    pub end: Option<LiveEnd>,
}

/// Why a live run ended. Either way the run is over, and its driver ends
/// the subscription.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveEnd {
    Done,
    Failed(LiveError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveError {
    /// Its stop was requested, before an event or before a regex call.
    /// The work ended, so this is no verdict on the query or the event.
    /// Its caller discards the run and never resumes it.
    Cancelled,
    /// A stage has no prepared pattern for an operand
    /// ([`PatternError::Missing`]). The plan is broken, and the caller
    /// ends the subscription.
    Broken(PatternError),
}

impl fmt::Display for LiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => fmt::Display::fmt(&Cancelled, f),
            Self::Broken(error) => fmt::Display::fmt(error, f),
        }
    }
}

impl std::error::Error for LiveError {}

impl From<Cancelled> for LiveError {
    fn from(Cancelled: Cancelled) -> Self {
        Self::Cancelled
    }
}

impl From<PatternError> for LiveError {
    fn from(error: PatternError) -> Self {
        match error {
            PatternError::Cancelled => Self::Cancelled,
            broken => Self::Broken(broken),
        }
    }
}

/// One aggregate snapshot: [`emit_snapshot`]'s columns and rows, and the
/// caps that had dropped input when it was taken
/// ([`CompiledAggregation::capped`]).
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub columns: Vec<String>,
    pub rows: Vec<Row>,
    pub capped: Vec<AggregationCap>,
}

impl LiveRun {
    /// `stop` is the one the filter and the plan prepared their patterns
    /// under ([`Preparer::with_stop`]). Each pattern reads it before every
    /// search, so a stop requested inside an event ends the run at its
    /// next regex call, not only at the next event.
    #[must_use]
    pub fn new(filter: crate::filter::CompiledFilter, plan: StreamPlan, stop: Stop) -> Self {
        Self {
            filter,
            plan,
            fed: 0,
            stop,
        }
    }

    /// Evaluate `events`, the subscription's next events in bus order.
    ///
    /// The stop is read before each event, so a requested stop ends the
    /// run before the next event is sampled or read. It is read once more
    /// when the chunk ends, so a stop requested while its last event ran
    /// cancels it too. A pass-through `limit` that says done ends the run,
    /// and so does a broken plan, after the rows the chunk emitted before
    /// it. A cancelled chunk returns no rows and no `Done`: the run they
    /// belong to is discarded.
    pub fn accept_chunk<'e>(
        &mut self,
        events: impl IntoIterator<Item = &'e serde_json::Map<String, serde_json::Value>>,
        clock: impl FnMut() -> EvalContext,
    ) -> ChunkOutput {
        let out = self.feed_chunk(events, clock);
        if self.stop.requested() {
            return ChunkOutput::failed(LiveError::Cancelled);
        }
        out
    }

    fn feed_chunk<'e>(
        &mut self,
        events: impl IntoIterator<Item = &'e serde_json::Map<String, serde_json::Value>>,
        mut clock: impl FnMut() -> EvalContext,
    ) -> ChunkOutput {
        let mut out = ChunkOutput::default();
        for event in events {
            if self.stop.requested() {
                return ChunkOutput::failed(LiveError::Cancelled);
            }
            let ctx = clock();
            let ended = match &mut self.plan {
                StreamPlan::PassThrough(stages) => accept_event(&self.filter, stages, event, &ctx)
                    .map(|outcome| match outcome {
                        LiveOutcome::Emit(row) => {
                            out.rows.push(row);
                            false
                        }
                        LiveOutcome::Filtered => false,
                        LiveOutcome::Done => true,
                    }),
                StreamPlan::Aggregate {
                    pre_stages,
                    aggregation,
                    ..
                } => {
                    accept_event_into_aggregate(&self.filter, pre_stages, aggregation, event, &ctx)
                        .map(|fed| {
                            self.fed += u64::from(fed);
                            false
                        })
                }
            };
            match ended.map_err(LiveError::from) {
                Ok(false) => {}
                Ok(true) => {
                    out.end = Some(LiveEnd::Done);
                    return out;
                }
                Err(LiveError::Cancelled) => return ChunkOutput::failed(LiveError::Cancelled),
                Err(broken) => {
                    out.end = Some(LiveEnd::Failed(broken));
                    return out;
                }
            }
        }
        out
    }

    /// Close one bus batch: an aggregate run that has fed
    /// [`SNAPSHOT_EVENT_THRESHOLD`] events since its last snapshot takes
    /// one, at the instant `at` samples.
    ///
    /// The threshold is read once per bus batch, after its last chunk, so
    /// splitting a batch moves no snapshot. A pass-through run has none.
    ///
    /// # Errors
    ///
    /// [`LiveError::Cancelled`] once the stop is requested, before or while
    /// the snapshot is taken, and [`LiveError::Broken`] for a post-stage
    /// with no prepared pattern for an operand. Neither returns a snapshot.
    pub fn end_of_batch(
        &mut self,
        at: impl FnOnce() -> SnapshotContext,
    ) -> Result<Option<Snapshot>, LiveError> {
        self.snapshot_from(SNAPSHOT_EVENT_THRESHOLD, at)
    }

    /// The timer's snapshot: an aggregate run that has fed any event since
    /// its last snapshot takes one, at the instant `at` samples.
    ///
    /// # Errors
    ///
    /// As [`Self::end_of_batch`].
    pub fn snapshot(
        &mut self,
        at: impl FnOnce() -> SnapshotContext,
    ) -> Result<Option<Snapshot>, LiveError> {
        self.snapshot_from(1, at)
    }

    /// A snapshot once `threshold` events have fed the aggregation since
    /// the last one. `at` is sampled only when a snapshot is taken, at the
    /// start of the attempt.
    fn snapshot_from(
        &mut self,
        threshold: u64,
        at: impl FnOnce() -> SnapshotContext,
    ) -> Result<Option<Snapshot>, LiveError> {
        self.stop.check()?;
        let StreamPlan::Aggregate {
            aggregation,
            post_stages,
            ..
        } = &mut self.plan
        else {
            return Ok(None);
        };
        if self.fed < threshold {
            return Ok(None);
        }
        let taken = emit_snapshot(aggregation, post_stages, &at());
        // A stop requested while the post-stages ran discards the snapshot.
        self.stop.check()?;
        let (columns, rows) = taken?;
        self.fed = 0;
        Ok(Some(Snapshot {
            columns,
            rows,
            capped: aggregation.capped(),
        }))
    }
}

impl ChunkOutput {
    fn failed(error: LiveError) -> Self {
        Self {
            rows: Vec::new(),
            end: Some(LiveEnd::Failed(error)),
        }
    }
}

/// One column of a plan's statically known output.
///
/// `carries` is the caller's payload for the input column whose values
/// this column still holds, passed through, renamed or copied by a bare
/// `let x = field`. It is `None` for a value a stage computed (a `let`
/// expression, an `extract` capture, an aggregate or a group key) and for
/// a name a `table` lists that no earlier stage is known to produce. The
/// batch tail attaches each input column's result type; the live
/// snapshot attaches nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputColumn<T> {
    pub name: String,
    pub carries: Option<T>,
}

impl<T> OutputColumn<T> {
    #[must_use]
    pub fn new(name: impl Into<String>, carries: Option<T>) -> Self {
        Self {
            name: name.into(),
            carries,
        }
    }
}

impl StreamPlan {
    /// The columns this plan outputs over rows with the `input` columns,
    /// as far as the stages say without seeing a row: the schema a result
    /// keeps when no row survives.
    ///
    /// Each stage's rule is [`apply_stage`]'s, column for column, so every
    /// row the plan emits carries every column listed here, and a row adds
    /// only the fields an `extract kv` found in its text.
    ///
    /// A written column (a `rename`, `let` or `extract` target) replaces
    /// every ASCII case variant of its name and goes last, where the SQL
    /// lane's projection (`COLUMNS(c -> … NOT IN (…)), … AS target`) puts
    /// it.
    #[must_use]
    pub fn output_schema<T: Clone>(&self, input: Vec<OutputColumn<T>>) -> Vec<OutputColumn<T>> {
        match self {
            Self::PassThrough(stages) => stages_output_schema(input, stages),
            Self::Aggregate {
                aggregation,
                post_stages,
                ..
            } => aggregate_output_schema(aggregation, post_stages),
        }
    }
}

fn aggregate_output_schema<T: Clone>(
    aggregation: &CompiledAggregation,
    post_stages: &[CompiledStage],
) -> Vec<OutputColumn<T>> {
    let declared = aggregation
        .output_columns()
        .into_iter()
        .map(|name| OutputColumn::new(name, None))
        .collect();
    stages_output_schema(declared, post_stages)
}

fn stages_output_schema<T: Clone>(
    mut schema: Vec<OutputColumn<T>>,
    stages: &[CompiledStage],
) -> Vec<OutputColumn<T>> {
    for stage in stages {
        advance_output_schema(&mut schema, stage);
    }
    schema
}

fn advance_output_schema<T: Clone>(schema: &mut Vec<OutputColumn<T>>, stage: &CompiledStage) {
    match stage {
        CompiledStage::Where { .. }
        | CompiledStage::Limit { .. }
        | CompiledStage::Tail { .. }
        | CompiledStage::Dedup { .. }
        | CompiledStage::ExtractKv { .. } => {}
        CompiledStage::Table { fields } => {
            let mut kept: Vec<OutputColumn<T>> = Vec::with_capacity(fields.len());
            for field in fields {
                let column = bind_output_column(schema, field).map_or_else(
                    || OutputColumn::new(field.clone(), None),
                    |index| schema[index].clone(),
                );
                if !kept
                    .iter()
                    .any(|other| other.name.eq_ignore_ascii_case(&column.name))
                {
                    kept.push(column);
                }
            }
            *schema = kept;
        }
        CompiledStage::Drop { fields } => {
            for field in fields {
                if let Some(index) = bind_output_column(schema, field) {
                    schema.remove(index);
                }
            }
        }
        CompiledStage::Rename { renames } => {
            let sources: Vec<Option<usize>> = renames
                .iter()
                .map(|(from, _)| bind_output_column(schema, from))
                .collect();
            let moved: Vec<(String, Option<Option<T>>)> = renames
                .iter()
                .zip(&sources)
                .map(|((_, to), source)| {
                    (
                        to.clone(),
                        source.map(|index| schema[index].carries.clone()),
                    )
                })
                .collect();
            let mut removed: Vec<usize> = sources.into_iter().flatten().collect();
            removed.sort_unstable();
            removed.dedup();
            for index in removed.into_iter().rev() {
                schema.remove(index);
            }
            for (to, carries) in moved {
                schema.retain(|column| !column.name.eq_ignore_ascii_case(&to));
                schema.push(OutputColumn::new(to, carries.flatten()));
            }
        }
        CompiledStage::Let { assignments, .. } => {
            let written: Vec<OutputColumn<T>> = assignments
                .iter()
                .map(|(target, expr)| {
                    let carries = match &expr.node {
                        Expr::FieldRef(source) => bind_output_column(schema, source)
                            .and_then(|index| schema[index].carries.clone()),
                        _ => None,
                    };
                    OutputColumn::new(target.clone(), carries)
                })
                .collect();
            write_output_columns(schema, written);
        }
        CompiledStage::ExtractRegex { captures, .. } => {
            let written = captures
                .iter()
                .map(|name| OutputColumn::new(name.clone(), None))
                .collect();
            write_output_columns(schema, written);
        }
    }
}

/// By [`bind_event_key`]'s rule.
fn bind_output_column<T>(schema: &[OutputColumn<T>], name: &str) -> Option<usize> {
    schema
        .iter()
        .position(|column| column.name == name)
        .or_else(|| {
            schema
                .iter()
                .enumerate()
                .filter(|(_, column)| column.name.eq_ignore_ascii_case(name))
                .min_by(|(_, a), (_, b)| a.name.cmp(&b.name))
                .map(|(index, _)| index)
        })
}

fn write_output_columns<T>(schema: &mut Vec<OutputColumn<T>>, written: Vec<OutputColumn<T>>) {
    for column in written {
        schema.retain(|other| !other.name.eq_ignore_ascii_case(&column.name));
        schema.push(column);
    }
}

fn compile_table(s: &TableStage) -> CompiledStage {
    CompiledStage::Table {
        fields: s
            .fields
            .iter()
            .map(std::string::ToString::to_string)
            .collect(),
    }
}

fn compile_drop(s: &DropStage) -> CompiledStage {
    CompiledStage::Drop {
        fields: s
            .fields
            .iter()
            .map(std::string::ToString::to_string)
            .collect(),
    }
}

fn compile_rename(s: &RenameStage) -> CompiledStage {
    CompiledStage::Rename {
        renames: s
            .renames
            .iter()
            .map(|(from, to)| (from.clone(), to.clone()))
            .collect(),
    }
}

fn compile_limit(s: &LimitStage) -> CompiledStage {
    CompiledStage::Limit {
        count: s.count,
        remaining: AtomicU64::new(s.count),
    }
}

fn compile_where(
    s: &WhereStage,
    scope: &PinScope,
    preparer: &mut Preparer,
) -> Result<CompiledStage, StreamPlanError> {
    validate_expr(&s.condition, scope)?;
    let patterns = PatternTable::prepare([&s.condition], preparer)?;
    Ok(CompiledStage::Where {
        condition: s.condition.clone(),
        pins: scope.clone(),
        patterns,
    })
}

fn compile_let(
    s: &LetStage,
    scope: &PinScope,
    preparer: &mut Preparer,
) -> Result<CompiledStage, StreamPlanError> {
    for (_, expr) in &s.assignments {
        validate_expr(expr, scope)?;
    }
    let patterns = PatternTable::prepare(s.assignments.iter().map(|(_, expr)| expr), preparer)?;
    Ok(CompiledStage::Let {
        assignments: s.assignments.clone(),
        pins: scope.clone(),
        patterns,
    })
}

/// Walk an expression tree and validate its pinned comparisons.
///
/// Calls are checked once for the whole pipeline by
/// [`crate::calls::check_calls`]; their arguments are walked here, because
/// a pinned comparison can sit inside one (`if(level = "bogus", 1, 0)`).
fn validate_expr(
    expr: &Spanned<crate::ast::Expr>,
    scope: &PinScope,
) -> Result<(), StreamPlanError> {
    match &expr.node {
        Expr::FunctionCall { args, .. } => {
            for arg in args {
                validate_expr(arg, scope)?;
            }
        }
        Expr::Binary { lhs, op, rhs } => {
            validate_pinned_comparison(lhs, *op, rhs, scope)?;
            validate_expr(lhs, scope)?;
            validate_expr(rhs, scope)?;
        }
        Expr::Unary { operand, .. } => validate_expr(operand, scope)?,
        Expr::InList { expr: target, list } => {
            validate_pinned_in_list(target, list, scope)?;
            validate_expr(target, scope)?;
            for item in list {
                validate_expr(item, scope)?;
            }
        }
        Expr::Literal(_) | Expr::FieldRef(_) => {}
    }
    Ok(())
}

/// Resolve a bare field-vs-literal comparison through the shared pin rule
/// table, for its error alone: the compiled form is re-resolved per
/// event by `crate::eval`, which reads the same scope.
fn validate_pinned_comparison(
    lhs: &Spanned<crate::ast::Expr>,
    op: crate::ast::BinaryOp,
    rhs: &Spanned<crate::ast::Expr>,
    scope: &PinScope,
) -> Result<(), StreamPlanError> {
    use crate::ast::BinaryOp;
    let filter_op = match op {
        BinaryOp::Eq => crate::ast::FilterOp::Eq,
        BinaryOp::Ne => crate::ast::FilterOp::Ne,
        BinaryOp::Gt => crate::ast::FilterOp::Gt,
        BinaryOp::Gte => crate::ast::FilterOp::Gte,
        BinaryOp::Lt => crate::ast::FilterOp::Lt,
        BinaryOp::Lte => crate::ast::FilterOp::Lte,
        _ => return Ok(()),
    };
    let resolved = match (scope.subject_pin(lhs), scope.subject_pin(rhs)) {
        (Some((_, pin)), _) => crate::eval::bare_literal_of(&rhs.node).map(|lit| (pin, lit)),
        (None, Some((_, pin))) => crate::eval::bare_literal_of(&lhs.node).map(|lit| (pin, lit)),
        (None, None) => None,
    };
    let Some((pin, literal)) = resolved else {
        return Ok(());
    };
    crate::compare::compare_form_bound(Some(pin), filter_op, &literal)
        .map(|_| ())
        .map_err(|e| StreamPlanError::InvalidComparison(e.to_string()))
}

/// The IN-list half of [`validate_pinned_comparison`]: every element
/// binds through the equality rule, so every element can refuse.
fn validate_pinned_in_list(
    target: &Spanned<crate::ast::Expr>,
    list: &[Spanned<crate::ast::Expr>],
    scope: &PinScope,
) -> Result<(), StreamPlanError> {
    let Some((_, pin)) = scope.subject_pin(target) else {
        return Ok(());
    };
    for item in list {
        let Some(literal) = crate::eval::bare_literal_of(&item.node) else {
            continue;
        };
        crate::compare::compare_form_bound(Some(pin), crate::ast::FilterOp::Eq, &literal)
            .map_err(|e| StreamPlanError::InvalidComparison(e.to_string()))?;
    }
    Ok(())
}

fn compile_extract(
    s: &ExtractStage,
    preparer: &mut Preparer,
) -> Result<CompiledStage, StreamPlanError> {
    let source_field = s.source_field.as_deref().unwrap_or("message").to_string();

    match &s.mode {
        ExtractMode::Regex(body) => {
            // The capture names come from the syntax tree, which builds
            // nothing: the stage's checks and its output schema read them
            // there, and only the stage's own table builds the body.
            let captures: Vec<String> = crate::pattern::price::captures(body)
                .map_err(|e| StreamPlanError::Pattern(PatternError::Syntax(e.to_string())))?
                .into_iter()
                .map(|capture| capture.name)
                .collect();
            for name in &captures {
                if crate::schema::is_reserved_name(name) {
                    return Err(StreamPlanError::ReservedName(
                        crate::schema::reserved_name_message("extract capture group", name),
                    ));
                }
            }
            if let Some(message) = crate::schema::duplicate_target_message(
                captures.iter().map(String::as_str),
                "extract",
            ) {
                return Err(StreamPlanError::ProjectionCollision(message));
            }
            let mut patterns = PatternTable::default();
            patterns.insert(PatternKind::Regex, body, preparer)?;
            Ok(CompiledStage::ExtractRegex {
                body: body.clone(),
                captures,
                patterns,
                source_field,
            })
        }
        ExtractMode::KeyValue { separator } => Ok(CompiledStage::ExtractKv {
            source_field,
            separator: *separator,
        }),
    }
}

fn compile_dedup(s: &DedupStage) -> CompiledStage {
    CompiledStage::Dedup {
        fields: s
            .fields
            .iter()
            .map(std::string::ToString::to_string)
            .collect(),
        seen: HashSet::new(),
        max_entries: 10_000,
    }
}

/// Read a live field using `DuckDB`'s ASCII-insensitive identifier binding.
fn event_value<'e>(event: &'e Row, name: &str) -> Option<&'e EvalValue> {
    let key = bind_event_key(event, name)?;
    event.get(key)
}

/// A field's identity as a group, frequency or `dedup` key:
/// [`row::cell_text`] for a non-null cell, and `None` both for a NULL cell
/// and for a field the row does not carry, which reads as NULL
/// (ADR-0062). A string `""` or `"null"` stays text, distinct from `None`.
fn event_key(event: &Row, name: &str) -> Option<String> {
    event_value(event, name)
        .filter(|cell| !matches!(cell, EvalValue::Null))
        .map(row::cell_text)
}

fn key_cell(key: Option<&String>) -> EvalValue {
    key.map_or(EvalValue::Null, |text| EvalValue::Str(text.clone()))
}

fn apply_table(fields: &[String], event: &mut Row) {
    let bound: Vec<Result<String, &String>> = fields
        .iter()
        .map(|field| bind_event_key(event, field).map(str::to_owned).ok_or(field))
        .collect();
    event.retain(|key, _| bound.iter().any(|kept| kept.as_ref() == Ok(key)));
    for missing in bound.iter().filter_map(|kept| kept.as_ref().err()) {
        if bind_event_key(event, missing).is_none() {
            event.insert((*missing).clone(), EvalValue::Null);
        }
    }
}

/// Apply a `rename` stage in place, with the SQL's parallel semantics.
///
/// The batch lane emits `* EXCLUDE (sources), src AS tgt, …`, so every
/// target reads the pre-stage row: `rename a as b, b as c` gives `b` the
/// original `a` and `c` the original `b`, never the just-renamed value.
/// A source this event does not carry reads as NULL (ADR-0062), so its
/// target is written as a null cell rather than keeping the target's own
/// stale value.
///
/// Each source binds to the row's own spelling ([`bind_event_key`]), and
/// the key removed is the one that bound, never the verbatim source.
fn apply_rename(renames: &[(String, String)], event: &mut Row) {
    let sources: Vec<Option<String>> = renames
        .iter()
        .map(|(from, _)| bind_event_key(event, from).map(str::to_owned))
        .collect();
    let resolved: Vec<(&str, Option<EvalValue>)> = renames
        .iter()
        .zip(&sources)
        .map(|((_, to), source)| {
            (
                to.as_str(),
                source.as_ref().and_then(|key| event.get(key)).cloned(),
            )
        })
        .collect();
    for source in sources.iter().flatten() {
        event.remove(source.as_str());
    }
    for (to, value) in resolved {
        remove_folded_twins(event, to);
        event.insert(to.to_string(), value.unwrap_or(EvalValue::Null));
    }
}

/// Remove other spellings of the column a projection is about to own.
fn remove_folded_twins(event: &mut Row, name: &str) {
    let folded = crate::schema::catalog_key(name);
    let twins: Vec<String> = event
        .keys()
        .filter(|key| key.as_str() != name && crate::schema::catalog_key(key) == folded)
        .cloned()
        .collect();
    for twin in twins {
        event.remove(&twin);
    }
}

/// Apply a `let` stage in place, with the SQL's column-then-alias
/// resolution (ADR-0062): a column the row carries wins, by `DuckDB`'s own
/// case-insensitive binding ([`bind_event_key`]), and only a name resolving
/// to no column falls through to the lateral column alias. Batch binds per
/// relation, so a sparse field this row lacks reads NULL there and the
/// alias here.
///
/// Pins do not follow the alias: [`PinScope::advance`] resolves every
/// assignment's pin against the pre-stage scope.
fn apply_let(
    assignments: &[(String, Spanned<crate::ast::Expr>)],
    pins: &PinScope,
    patterns: &PatternTable,
    event: &mut Row,
    ctx: &EvalContext,
) -> Result<(), PatternError> {
    // Decided against the pre-stage row, before any alias lands: these
    // targets name a real column, so they stay invisible to their
    // siblings and their new values are applied only at the end.
    let shadowing: Vec<bool> = assignments
        .iter()
        .map(|(name, _)| bind_event_key(event, name).is_some())
        .collect();
    let mut resolved: Vec<(&str, EvalValue)> = Vec::with_capacity(assignments.len());
    for ((name, expr), shadows_column) in assignments.iter().zip(shadowing) {
        // Stored as the evaluator produced it: a JSON round trip here
        // would turn `0/0` into NULL one stage before the query asks
        // about it (see `crate::row`).
        let value = eval_expr_with_pins(expr, event, pins, patterns, ctx)?;
        if !shadows_column {
            event.insert(name.clone(), value.clone());
        }
        resolved.push((name.as_str(), value));
    }
    for (name, value) in resolved {
        remove_folded_twins(event, name);
        event.insert(name.to_string(), value);
    }
    Ok(())
}

/// A string cell extracts, and so does a stage-computed instant, read as
/// its `CAST(… AS VARCHAR)` text ([`row::cell_text`] over
/// [`crate::compare::Instant::cast_text`]), so
/// `let t = strptime(…) | extract … from t` sees the timestamp text. A
/// number or a boolean is not text and extracts nothing.
///
/// The timestamp arm is the one place this lane answers where the SQL
/// lane cannot: `DuckDB` has no `regexp_extract(TIMESTAMP, …)` overload
/// and does not implicitly cast to VARCHAR, so the batch lane refuses
/// such a query outright (Binder Error, probed in `stage_parity`), and
/// behind `extract kv` there is no SQL lane at all — this code is the
/// batch tail.
fn extract_source_text(event: &Row, source_field: &str) -> Option<String> {
    match event_value(event, source_field)? {
        EvalValue::Str(text) => Some(text.clone()),
        cell @ EvalValue::Timestamp(_) => Some(row::cell_text(cell)),
        _ => None,
    }
}

/// Apply regex extraction with the same write-always, empty-is-NULL
/// semantics as the emitted `nullif(regexp_extract(...), '')` projection.
fn apply_extract_regex(
    pattern: &crate::pattern::Pattern,
    names: &[String],
    source_field: &str,
    event: &mut Row,
) -> Result<(), PatternError> {
    let text = extract_source_text(event, source_field);
    let captures = text
        .as_deref()
        .map(|text| pattern.captures(text))
        .transpose()?
        .flatten();
    let written: Vec<(String, EvalValue)> = names
        .iter()
        .map(|name| {
            let value = captures
                .as_ref()
                .and_then(|captures| captures.name(name))
                .filter(|capture| !capture.as_str().is_empty())
                .map_or(EvalValue::Null, |capture| {
                    EvalValue::Str(capture.as_str().to_string())
                });
            (name.clone(), value)
        })
        .collect();
    for (name, value) in written {
        remove_folded_twins(event, &name);
        event.insert(name, value);
    }
    Ok(())
}

/// Apply a compiled stage to an event, mutating it in place.
///
/// # Errors
///
/// [`PatternError::Missing`] when the stage's table has no pattern for an
/// operand it reads. That is a broken plan, never a non-match: the event
/// is left part-written and must not be emitted.
/// [`PatternError::Cancelled`] when a regex call finds the stop its
/// pattern was prepared under requested; the event is left part-written
/// too.
pub fn apply_stage(
    stage: &mut CompiledStage,
    event: &mut Row,
    ctx: &EvalContext,
) -> Result<StageResult, PatternError> {
    Ok(match stage {
        CompiledStage::Table { fields } => {
            apply_table(fields, event);
            StageResult::Pass
        }

        CompiledStage::Drop { fields } => {
            for field in fields.iter() {
                if let Some(key) = bind_event_key(event, field).map(str::to_owned) {
                    event.remove(&key);
                }
            }
            StageResult::Pass
        }

        CompiledStage::Rename { renames } => {
            apply_rename(renames, event);
            StageResult::Pass
        }

        CompiledStage::Limit { remaining, .. } => {
            // Exhaustion is sticky, and `checked_sub` is what makes it
            // so: a plain `fetch_sub` on a zero counter wraps to
            // `u64::MAX`, which would say `Done` once and then let the
            // next event pass.
            if remaining
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                    left.checked_sub(1)
                })
                .is_ok()
            {
                StageResult::Pass
            } else {
                StageResult::Done
            }
        }

        CompiledStage::Tail { .. } => {
            // tail is handled at the buffer level, just pass through
            StageResult::Pass
        }

        CompiledStage::Where {
            condition,
            pins,
            patterns,
        } => {
            let result = eval_expr_with_pins(condition, event, pins, patterns, ctx)?;
            if result.is_truthy() {
                StageResult::Pass
            } else {
                StageResult::Filtered
            }
        }

        CompiledStage::Let {
            assignments,
            pins,
            patterns,
        } => {
            apply_let(assignments, pins, patterns, event, ctx)?;
            StageResult::Pass
        }

        CompiledStage::ExtractRegex {
            body,
            captures,
            patterns,
            source_field,
        } => {
            let pattern = patterns.get(PatternKind::Regex, body)?;
            apply_extract_regex(pattern, captures, source_field, event)?;
            StageResult::Pass
        }

        CompiledStage::ExtractKv {
            source_field,
            separator,
        } => {
            if let Some(text) = extract_source_text(event, source_field) {
                let pairs = extract_key_value_pairs(&text, *separator);
                for (k, v) in pairs {
                    // The `_` namespace is sealed against log content too
                    // (ADR-0013 §1): a kv key is sender-controlled text, so
                    // an inserted `_severity`/`_time` would let a message
                    // body forge trawl's own verdict slots.
                    if crate::schema::is_reserved_name(&k) {
                        continue;
                    }
                    remove_folded_twins(event, &k);
                    event.insert(k, coerce_kv_value(v));
                }
            }
            StageResult::Pass
        }

        CompiledStage::Dedup {
            fields,
            seen,
            max_entries,
        } => {
            let key = dedup_key(fields, event);
            if seen.contains(&key) {
                StageResult::Filtered
            } else {
                if seen.len() >= *max_entries {
                    seen.clear();
                }
                seen.insert(key);
                StageResult::Pass
            }
        }
    })
}

/// The key `dedup` compares rows by. With no fields it is the whole row,
/// every cell kind-tagged. A named field keys by its cell text
/// ([`row::cell_text`]), so an absent field and a NULL are one key.
///
/// Public for the kv batch tail's exact `dedup` in trawl-engine, so it
/// tells rows apart as this lane's stage does.
pub fn dedup_key(fields: &[String], event: &Row) -> Vec<Option<String>> {
    if fields.is_empty() {
        let mut pairs: Vec<_> = event
            .iter()
            .map(|(k, v)| format!("{k}={}", row::cell_key(v)))
            .collect();
        pairs.sort();
        pairs.into_iter().map(Some).collect()
    } else {
        fields.iter().map(|field| event_key(event, field)).collect()
    }
}

/// The finiteness guard is deliberate: a kv pair is sender text out of a
/// log line, with no SQL lane to agree with, so `x=inf` stays the string
/// `"inf"` it reads as rather than becoming an infinity the sender never
/// wrote.
pub fn coerce_kv_value(s: String) -> EvalValue {
    if let Ok(i) = s.parse::<i64>() {
        return EvalValue::Int(i);
    }
    if let Ok(f) = s.parse::<f64>()
        && f.is_finite()
    {
        return EvalValue::Float(f);
    }
    match s.as_str() {
        "true" => EvalValue::Bool(true),
        "false" => EvalValue::Bool(false),
        _ => EvalValue::Str(s),
    }
}

/// Handles both `key<sep>value` and `key<sep>"quoted value"` formats.
pub fn extract_key_value_pairs(text: &str, separator: char) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    let mut chars = text.char_indices().peekable();

    while let Some((i, c)) = chars.peek().copied() {
        if !c.is_alphanumeric() && c != '_' {
            chars.next();
            continue;
        }

        let key_start = i;
        while let Some(&(_, c)) = chars.peek() {
            if c.is_alphanumeric() || c == '_' || c == '.' {
                chars.next();
            } else {
                break;
            }
        }

        let key_end = chars.peek().map_or(text.len(), |&(i, _)| i);

        if chars.peek().is_some_and(|&(_, c)| c == separator) {
            chars.next();
            let key = &text[key_start..key_end];

            if let Some(&(_, '"')) = chars.peek() {
                chars.next();
                let val_start = chars.peek().map_or(text.len(), |&(i, _)| i);
                while let Some(&(_, c)) = chars.peek() {
                    if c == '"' {
                        break;
                    }
                    chars.next();
                }
                let val_end = chars.peek().map_or(text.len(), |&(i, _)| i);
                chars.next();
                pairs.push((key.to_string(), text[val_start..val_end].to_string()));
            } else {
                let val_start = chars.peek().map_or(text.len(), |&(i, _)| i);
                while let Some(&(_, c)) = chars.peek() {
                    if c.is_whitespace() || c == ',' {
                        break;
                    }
                    chars.next();
                }
                let val_end = chars.peek().map_or(text.len(), |&(i, _)| i);
                if val_start < val_end {
                    pairs.push((key.to_string(), text[val_start..val_end].to_string()));
                }
            }
        }
    }

    pairs
}

const MAX_GROUPS: usize = 10_000;
const MAX_DISTINCT: usize = 10_000;
const MAX_EXACT_VALUES: usize = 100_000;

/// A bound past which an aggregation stops taking input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AggregationCap {
    Groups,
    DistinctValues,
    ExactValues,
}

impl AggregationCap {
    #[must_use]
    pub const fn limit(self) -> usize {
        match self {
            Self::Groups => MAX_GROUPS,
            Self::DistinctValues => MAX_DISTINCT,
            Self::ExactValues => MAX_EXACT_VALUES,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CapSet {
    groups: bool,
    distinct_values: bool,
    exact_values: bool,
}

impl CapSet {
    fn mark(&mut self, cap: AggregationCap) {
        match cap {
            AggregationCap::Groups => self.groups = true,
            AggregationCap::DistinctValues => self.distinct_values = true,
            AggregationCap::ExactValues => self.exact_values = true,
        }
    }

    fn to_vec(self) -> Vec<AggregationCap> {
        [
            (self.groups, AggregationCap::Groups),
            (self.distinct_values, AggregationCap::DistinctValues),
            (self.exact_values, AggregationCap::ExactValues),
        ]
        .into_iter()
        .filter_map(|(marked, cap)| marked.then_some(cap))
        .collect()
    }
}

pub enum CompiledAggregation {
    Stats {
        accumulators: Vec<CompiledAcc>,
        group_by: Vec<String>,
        groups: HashMap<GroupKey, Vec<AccState>>,
        capped: CapSet,
    },
    Timechart {
        span_secs: u64,
        accumulators: Vec<CompiledAcc>,
        group_by: Vec<String>,
        buckets: HashMap<i64, HashMap<GroupKey, Vec<AccState>>>,
        capped: CapSet,
    },
    Top {
        count: u64,
        field: String,
        by: Vec<String>,
        counters: HashMap<GroupKey, HashMap<Option<String>, u64>>,
    },
    Rare {
        count: u64,
        field: String,
        by: Vec<String>,
        counters: HashMap<GroupKey, HashMap<Option<String>, u64>>,
    },
}

impl fmt::Debug for CompiledAggregation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stats { group_by, .. } => f
                .debug_struct("Stats")
                .field("group_by", group_by)
                .finish_non_exhaustive(),
            Self::Timechart { span_secs, .. } => f
                .debug_struct("Timechart")
                .field("span_secs", span_secs)
                .finish_non_exhaustive(),
            Self::Top { count, field, .. } => f
                .debug_struct("Top")
                .field("count", count)
                .field("field", field)
                .finish_non_exhaustive(),
            Self::Rare { count, field, .. } => f
                .debug_struct("Rare")
                .field("count", count)
                .field("field", field)
                .finish_non_exhaustive(),
        }
    }
}

/// One key per group-by field, `None` for the null group ([`event_key`]).
type GroupKey = Vec<Option<String>>;

#[derive(Debug, Clone)]
pub struct CompiledAcc {
    pub function: Aggregate,
    pub field: Option<String>,
    pub alias: String,
}

#[derive(Debug, Clone)]
pub enum AccState {
    Count(u64),
    CountField {
        non_null: u64,
    },
    /// `None` until an eligible value arrives: a sum of nothing is NULL,
    /// as in SQL, while values summing to zero give zero.
    Sum(Option<f64>),
    Avg {
        sum: f64,
        count: u64,
    },
    Min(Option<f64>),
    Max(Option<f64>),
    Dc(HashSet<String>),
    First(Option<EvalValue>),
    Last(Option<EvalValue>),
    Values(HashSet<String>),
    Median(Vec<f64>),
    Stddev(WelfordState),
    Percentile {
        values: Vec<f64>,
        target: f64,
    },
}

/// Welford's online algorithm state for computing stddev.
#[derive(Debug, Clone)]
pub struct WelfordState {
    count: u64,
    mean: f64,
    m2: f64,
}

impl WelfordState {
    fn new() -> Self {
        Self {
            count: 0,
            mean: 0.0,
            m2: 0.0,
        }
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "Welford's running mean divides by the count as f64"
    )]
    fn update(&mut self, x: f64) {
        self.count += 1;
        let delta = x - self.mean;
        self.mean += delta / self.count as f64;
        let delta2 = x - self.mean;
        self.m2 += delta * delta2;
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "the sample variance divides m2 by count - 1 as f64"
    )]
    fn stddev(&self) -> Option<f64> {
        if self.count < 2 {
            None
        } else {
            Some((self.m2 / (self.count - 1) as f64).sqrt())
        }
    }
}

fn new_acc_state(acc: &CompiledAcc) -> AccState {
    match acc.function {
        Aggregate::Count => {
            if acc.field.is_some() {
                AccState::CountField { non_null: 0 }
            } else {
                AccState::Count(0)
            }
        }
        Aggregate::Sum => AccState::Sum(None),
        Aggregate::Avg => AccState::Avg { sum: 0.0, count: 0 },
        Aggregate::Min => AccState::Min(None),
        Aggregate::Max => AccState::Max(None),
        Aggregate::DistinctCount => AccState::Dc(HashSet::new()),
        Aggregate::First => AccState::First(None),
        Aggregate::Last => AccState::Last(None),
        Aggregate::Values => AccState::Values(HashSet::new()),
        Aggregate::Median => AccState::Median(Vec::new()),
        Aggregate::Stddev => AccState::Stddev(WelfordState::new()),
        Aggregate::P50 => AccState::Percentile {
            values: Vec::new(),
            target: 0.5,
        },
        Aggregate::P90 => AccState::Percentile {
            values: Vec::new(),
            target: 0.9,
        },
        Aggregate::P95 => AccState::Percentile {
            values: Vec::new(),
            target: 0.95,
        },
        Aggregate::P99 => AccState::Percentile {
            values: Vec::new(),
            target: 0.99,
        },
    }
}

fn compile_agg_expr(agg: &AggExpr, stage: &str) -> Result<CompiledAcc, StreamPlanError> {
    let Some(function) = Aggregate::from_name(&agg.function) else {
        return Err(StreamPlanError::UnsupportedStage {
            stage: stage.to_string(),
            reason: format!(
                "{}() is not an aggregate; a scalar head in an aggregation slot runs only in SQL",
                agg.function
            ),
        });
    };

    // The live accumulators read a bare field out of the event; a computed
    // argument would feed nothing and answer NULL under a column the SQL
    // lane fills with a real value.
    let field = match agg.args.first() {
        None => None,
        Some(a) => match &a.node {
            crate::ast::Expr::FieldRef(name) => Some(name.clone()),
            crate::ast::Expr::Literal(lit)
                if function == Aggregate::Count
                    && !matches!(lit, crate::ast::LiteralValue::Null) =>
            {
                // SQL COUNT(non-null constant) is COUNT(*). The row-count
                // accumulator represents that exactly; COUNT(NULL) does not.
                None
            }
            _ => {
                return Err(StreamPlanError::UnsupportedStage {
                    stage: stage.to_string(),
                    reason: format!(
                        "{}(…) over a computed argument is not supported in streaming mode; \
                         aggregate a bare field",
                        agg.function
                    ),
                });
            }
        },
    };

    let alias = crate::projection::agg_output_name(agg);

    Ok(CompiledAcc {
        function,
        field,
        alias,
    })
}

fn compile_aggregation(
    stage: &PipeStage,
    last: Option<TrawlDuration>,
) -> Result<CompiledAggregation, StreamPlanError> {
    match stage {
        PipeStage::Stats(s) => {
            let accumulators = s
                .aggregations
                .iter()
                .map(|a| compile_agg_expr(a, "stats"))
                .collect::<Result<Vec<_>, _>>()?;
            let group_by: Vec<_> = s
                .group_by
                .iter()
                .map(std::string::ToString::to_string)
                .collect();
            Ok(CompiledAggregation::Stats {
                accumulators,
                group_by,
                groups: HashMap::new(),
                capped: CapSet::default(),
            })
        }
        PipeStage::Timechart(s) => {
            // The live lane buckets arrival-ordered events by their
            // envelope time; it has no equivalent of the SQL lane's
            // arbitrary bucket column.
            if let Some(col) = s.on.as_deref().filter(|c| !crate::schema::is_event_time(c)) {
                return Err(StreamPlanError::UnsupportedStage {
                    stage: "timechart".to_string(),
                    reason: format!(
                        "bucketing on '{col}' is not supported here; \
                         only _time can be bucketed live"
                    ),
                });
            }
            let span_secs = crate::timechart::resolve_span(s.span, last).to_seconds();
            let accumulators = s
                .aggregations
                .iter()
                .map(|a| compile_agg_expr(a, "timechart"))
                .collect::<Result<Vec<_>, _>>()?;
            let group_by: Vec<_> = s
                .group_by
                .iter()
                .map(std::string::ToString::to_string)
                .collect();
            Ok(CompiledAggregation::Timechart {
                span_secs,
                accumulators,
                group_by,
                buckets: HashMap::new(),
                capped: CapSet::default(),
            })
        }
        PipeStage::Top(s) => Ok(CompiledAggregation::Top {
            count: s.count,
            field: s.field.clone(),
            by: s.by.iter().map(std::string::ToString::to_string).collect(),
            counters: HashMap::new(),
        }),
        PipeStage::Rare(s) => Ok(CompiledAggregation::Rare {
            count: s.count,
            field: s.field.clone(),
            by: s.by.iter().map(std::string::ToString::to_string).collect(),
            counters: HashMap::new(),
        }),
        _ => Err(StreamPlanError::UnsupportedStage {
            stage: "unknown".to_string(),
            reason: "not an aggregation stage".to_string(),
        }),
    }
}

impl CompiledAggregation {
    pub fn feed_event(&mut self, event: &Row, ctx: &EvalContext) {
        match self {
            Self::Stats {
                accumulators,
                group_by,
                groups,
                capped,
            } => {
                let key = make_group_key(group_by, event);
                if groups.len() >= MAX_GROUPS && !groups.contains_key(&key) {
                    capped.mark(AggregationCap::Groups);
                    return;
                }
                let states = groups
                    .entry(key)
                    .or_insert_with(|| accumulators.iter().map(new_acc_state).collect());
                for (acc, state) in accumulators.iter().zip(states.iter_mut()) {
                    feed_acc(acc, state, event, capped);
                }
            }
            Self::Timechart {
                span_secs,
                accumulators,
                group_by,
                buckets,
                capped,
            } => {
                let bucket = event_time_bucket(event, *span_secs, ctx);
                let key = make_group_key(group_by, event);
                let group_map = buckets.entry(bucket).or_default();
                if group_map.len() >= MAX_GROUPS && !group_map.contains_key(&key) {
                    capped.mark(AggregationCap::Groups);
                    return;
                }
                let states = group_map
                    .entry(key)
                    .or_insert_with(|| accumulators.iter().map(new_acc_state).collect());
                for (acc, state) in accumulators.iter().zip(states.iter_mut()) {
                    feed_acc(acc, state, event, capped);
                }
            }
            Self::Top {
                field,
                by,
                counters,
                ..
            }
            | Self::Rare {
                field,
                by,
                counters,
                ..
            } => {
                let group = make_group_key(by, event);
                let field_val = event_key(event, field);
                let counts = counters.entry(group).or_default();
                *counts.entry(field_val).or_insert(0) += 1;
            }
        }
    }

    #[must_use]
    pub fn capped(&self) -> Vec<AggregationCap> {
        match self {
            Self::Stats { capped, .. } | Self::Timechart { capped, .. } => capped.to_vec(),
            Self::Top { .. } | Self::Rare { .. } => Vec::new(),
        }
    }

    /// Every row [`Self::snapshot`] takes carries exactly these keys.
    #[must_use]
    pub fn output_columns(&self) -> Vec<String> {
        match self {
            Self::Stats {
                accumulators,
                group_by,
                ..
            } => group_by
                .iter()
                .cloned()
                .chain(accumulators.iter().map(|a| a.alias.clone()))
                .collect(),
            Self::Timechart {
                accumulators,
                group_by,
                ..
            } => std::iter::once("_time".to_string())
                .chain(group_by.iter().cloned())
                .chain(accumulators.iter().map(|a| a.alias.clone()))
                .collect(),
            Self::Top { field, by, .. } | Self::Rare { field, by, .. } => by
                .iter()
                .cloned()
                .chain([field.clone(), "count".to_string()])
                .collect(),
        }
    }

    pub fn snapshot(&self) -> (Vec<String>, Vec<Row>) {
        let rows = match self {
            Self::Stats {
                accumulators,
                group_by,
                groups,
                ..
            } => snapshot_stats(accumulators, group_by, groups),
            Self::Timechart {
                accumulators,
                group_by,
                buckets,
                span_secs,
                ..
            } => snapshot_timechart(accumulators, group_by, buckets, *span_secs),
            Self::Top {
                count,
                field,
                by,
                counters,
            } => snapshot_frequency(counters, field, by, *count, true),
            Self::Rare {
                count,
                field,
                by,
                counters,
            } => snapshot_frequency(counters, field, by, *count, false),
        };
        (self.output_columns(), rows)
    }
}

fn snapshot_stats(
    accumulators: &[CompiledAcc],
    group_by: &[String],
    groups: &HashMap<GroupKey, Vec<AccState>>,
) -> Vec<Row> {
    let mut rows = Vec::new();
    for (key, states) in groups {
        let mut row = Row::new();
        for (col, val) in group_by.iter().zip(key.iter()) {
            row.insert(col.clone(), key_cell(val.as_ref()));
        }
        for (acc, state) in accumulators.iter().zip(states.iter()) {
            row.insert(acc.alias.clone(), snapshot_acc(state));
        }
        rows.push(row);
    }
    rows
}

fn snapshot_timechart(
    accumulators: &[CompiledAcc],
    group_by: &[String],
    buckets: &HashMap<i64, HashMap<GroupKey, Vec<AccState>>>,
    span_secs: u64,
) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut sorted_buckets: Vec<_> = buckets.keys().copied().collect();
    sorted_buckets.sort_unstable();

    for bucket in sorted_buckets {
        if let Some(group_map) = buckets.get(&bucket) {
            for (key, states) in group_map {
                let mut row = Row::new();
                // A TIMESTAMP, as `time_bucket` answers in SQL, so the
                // bucket compares, prints and types as the SQL lane's does.
                let ts = chrono::DateTime::from_timestamp(bucket_start(bucket, span_secs), 0)
                    .map_or_else(
                        || EvalValue::Str(bucket.to_string()),
                        |dt| EvalValue::Timestamp(crate::compare::Instant::At(dt.naive_utc())),
                    );
                row.insert("_time".to_string(), ts);
                for (col, val) in group_by.iter().zip(key.iter()) {
                    row.insert(col.clone(), key_cell(val.as_ref()));
                }
                for (acc, state) in accumulators.iter().zip(states.iter()) {
                    row.insert(acc.alias.clone(), snapshot_acc(state));
                }
                rows.push(row);
            }
        }
    }
    rows
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "count only caps take(), so a smaller usize still bounds the rows listed"
)]
fn snapshot_frequency(
    counters: &HashMap<GroupKey, HashMap<Option<String>, u64>>,
    field: &str,
    by: &[String],
    count: u64,
    descending: bool,
) -> Vec<Row> {
    let mut rows = Vec::new();
    for (group_key, counts) in counters {
        let mut sorted: Vec<_> = counts.iter().collect();
        if descending {
            sorted.sort_by(|a, b| b.1.cmp(a.1));
        } else {
            sorted.sort_by(|a, b| a.1.cmp(b.1));
        }
        for (val, cnt) in sorted.into_iter().take(count as usize) {
            let mut row = Row::new();
            for (col, gv) in by.iter().zip(group_key.iter()) {
                row.insert(col.clone(), key_cell(gv.as_ref()));
            }
            row.insert(field.to_string(), key_cell(val.as_ref()));
            row.insert("count".to_string(), row::count_value(*cnt));
            rows.push(row);
        }
    }
    rows
}

fn make_group_key(group_by: &[String], event: &Row) -> GroupKey {
    group_by
        .iter()
        .map(|field| event_key(event, field))
        .collect()
}

/// `_time` reaches this lane as text in two spellings: the ingest wire
/// string (RFC 3339) on a live stream, and `DuckDB`'s zoneless UTC
/// timestamp text from the SQL prefix on the batch tail behind
/// `extract kv`. The wire string is read by the same RFC 3339 parse
/// ingest accepted it with, so a leap second such as
/// `2016-12-31T23:59:60Z` buckets here too.
fn event_time_bucket(event: &Row, span_secs: u64, ctx: &EvalContext) -> i64 {
    // The exact `_time` key, not `bind_event_key` as the rest of this
    // lane uses: ingest folds every name to lowercase and the pipeline
    // cannot mint a reserved one, so a trawl-written row has no case
    // variant to bind.
    if let Some(EvalValue::Str(ts)) = event.get("_time") {
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(ts) {
            return bucket_of(dt.timestamp(), span_secs);
        }
        if let Some(crate::compare::Instant::At(at)) = crate::compare::conformed_timestamp(ts) {
            return bucket_of(at.and_utc().timestamp(), span_secs);
        }
    }
    bucket_of(ctx.now_utc().timestamp(), span_secs)
}

/// 2000-01-03T00:00:00Z, the origin `DuckDB`'s `time_bucket` counts from
/// for every width the DSL can write. Counting from the Unix epoch
/// instead starts a week on Thursday.
const BUCKET_ORIGIN_SECS: i64 = 946_857_600;

/// The index of the bucket holding `secs`, rounded down as `time_bucket`
/// does, so a time before the origin lands in the bucket that starts
/// before it.
#[expect(
    clippy::cast_possible_wrap,
    reason = "the parser caps a span at TrawlDuration::MAX_SECONDS, below i64::MAX"
)]
fn bucket_of(secs: i64, span_secs: u64) -> i64 {
    (secs - BUCKET_ORIGIN_SECS).div_euclid(span_secs as i64)
}

#[expect(
    clippy::cast_possible_wrap,
    reason = "the parser caps a span at TrawlDuration::MAX_SECONDS, below i64::MAX"
)]
fn bucket_start(bucket: i64, span_secs: u64) -> i64 {
    BUCKET_ORIGIN_SECS + bucket * span_secs as i64
}

/// The numeric reading an accumulator takes off a cell.
///
/// Numbers only, never a numeric-looking string: widening it would make
/// `sum(x)` start counting text the SQL lane does not.
#[expect(
    clippy::cast_precision_loss,
    reason = "sum, avg, min and max accumulate f64 readings"
)]
fn extract_f64(event: &Row, field: &str) -> Option<f64> {
    event_value(event, field).and_then(|v| match v {
        EvalValue::Int(n) => Some(*n as f64),
        // A JSON number above `i64::MAX` feeds `sum`/`avg`/`min`/`max`
        // too, rounded to the nearest `f64`.
        EvalValue::UInt(n) => Some(*n as f64),
        EvalValue::Float(f) => Some(*f),
        _ => None,
    })
}

fn feed_acc(acc: &CompiledAcc, state: &mut AccState, event: &Row, capped: &mut CapSet) {
    match state {
        AccState::Count(n) => *n += 1,
        AccState::CountField { non_null } => {
            if let Some(field) = &acc.field
                && event_value(event, field).is_some_and(|v| !matches!(v, EvalValue::Null))
            {
                *non_null += 1;
            }
        }
        AccState::Sum(total) => {
            if let Some(field) = &acc.field
                && let Some(v) = extract_f64(event, field)
            {
                *total = Some(total.map_or(v, |sum| sum + v));
            }
        }
        AccState::Avg { sum, count } => {
            if let Some(field) = &acc.field
                && let Some(v) = extract_f64(event, field)
            {
                *sum += v;
                *count += 1;
            }
        }
        // `f64::min`/`f64::max` ignore a NaN (`f64::max(NaN, 3.0)` is
        // 3.0), which would make `max(x)` skip the very value DuckDB
        // orders greatest. Both extremes go through the one probed order
        // instead (`crate::compare::double_total_cmp`).
        AccState::Min(current) => {
            if let Some(field) = &acc.field
                && let Some(v) = extract_f64(event, field)
            {
                *current = Some(current.map_or(v, |c| {
                    if crate::compare::double_total_cmp(v, c).is_lt() {
                        v
                    } else {
                        c
                    }
                }));
            }
        }
        AccState::Max(current) => {
            if let Some(field) = &acc.field
                && let Some(v) = extract_f64(event, field)
            {
                *current = Some(current.map_or(v, |c| {
                    if crate::compare::double_total_cmp(v, c).is_gt() {
                        v
                    } else {
                        c
                    }
                }));
            }
        }
        AccState::Dc(set) | AccState::Values(set) => {
            feed_acc_string_set(acc, set, event, capped);
        }
        AccState::First(stored) => {
            if stored.is_none()
                && let Some(field) = &acc.field
                && let Some(v) = event_value(event, field)
            {
                *stored = Some(v.clone());
            }
        }
        AccState::Last(stored) => {
            if let Some(field) = &acc.field
                && let Some(v) = event_value(event, field)
            {
                *stored = Some(v.clone());
            }
        }
        AccState::Median(values) | AccState::Percentile { values, .. } => {
            feed_acc_f64_vec(acc, values, event, capped);
        }
        AccState::Stddev(welford) => {
            if let Some(field) = &acc.field
                && let Some(v) = extract_f64(event, field)
            {
                welford.update(v);
            }
        }
    }
}

fn feed_acc_string_set(
    acc: &CompiledAcc,
    set: &mut HashSet<String>,
    event: &Row,
    capped: &mut CapSet,
) {
    if let Some(field) = &acc.field
        && let Some(v) = event_value(event, field)
        && !matches!(v, EvalValue::Null)
    {
        let text = row::cell_text(v);
        if set.len() < MAX_DISTINCT {
            set.insert(text);
        } else if !set.contains(&text) {
            capped.mark(AggregationCap::DistinctValues);
        }
    }
}

fn feed_acc_f64_vec(acc: &CompiledAcc, values: &mut Vec<f64>, event: &Row, capped: &mut CapSet) {
    if let Some(field) = &acc.field
        && let Some(v) = extract_f64(event, field)
    {
        if values.len() < MAX_EXACT_VALUES {
            values.push(v);
        } else {
            capped.mark(AggregationCap::ExactValues);
        }
    }
}

/// An accumulator's value as a cell.
///
/// A computed double is stored as one, non-finite included: nulling a
/// value JSON cannot spell is a wire concern the wire door owns
/// ([`row::to_json`]). An empty accumulator is NULL.
#[expect(
    clippy::cast_precision_loss,
    reason = "avg divides the f64 sum by its count"
)]
fn snapshot_acc(state: &AccState) -> EvalValue {
    match state {
        AccState::Count(n) => row::count_value(*n),
        AccState::CountField { non_null } => row::count_value(*non_null),
        AccState::Sum(total) => total.map_or(EvalValue::Null, EvalValue::Float),
        AccState::Avg { sum, count } => {
            if *count == 0 {
                EvalValue::Null
            } else {
                EvalValue::Float(*sum / *count as f64)
            }
        }
        AccState::Min(v) | AccState::Max(v) => v.map_or(EvalValue::Null, EvalValue::Float),
        AccState::Dc(set) => row::count_value(set.len() as u64),
        AccState::First(v) | AccState::Last(v) => v.clone().unwrap_or(EvalValue::Null),
        AccState::Values(set) => {
            let mut vals: Vec<_> = set.iter().cloned().collect();
            vals.sort();
            EvalValue::Array(vals.into_iter().map(EvalValue::Str).collect())
        }
        AccState::Median(values) => snapshot_median(values),
        AccState::Stddev(welford) => welford.stddev().map_or(EvalValue::Null, EvalValue::Float),
        AccState::Percentile { values, target } => snapshot_percentile(values, *target),
    }
}

/// Order a sample for the positional aggregates.
///
/// The probed total order puts every NaN at the top, which is where
/// `DuckDB` sorts it. `partial_cmp(…).unwrap_or(Equal)` would leave a
/// NaN wherever it happened to sit and make `median(x)` depend on
/// arrival order.
fn sort_sample(values: &[f64]) -> Vec<f64> {
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| crate::compare::double_total_cmp(*a, *b));
    sorted
}

fn snapshot_median(values: &[f64]) -> EvalValue {
    if values.is_empty() {
        return EvalValue::Null;
    }
    let sorted = sort_sample(values);
    let mid = sorted.len() / 2;
    if sorted.len().is_multiple_of(2) {
        EvalValue::Float(f64::midpoint(sorted[mid - 1], sorted[mid]))
    } else {
        EvalValue::Float(sorted[mid])
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "idx is clamped to sorted.len() - 1 after the cast"
)]
#[expect(
    clippy::cast_sign_loss,
    reason = "a negative product saturates to index 0"
)]
#[expect(
    clippy::cast_precision_loss,
    reason = "sorted.len() - 1 scales an f64 percentile target"
)]
fn snapshot_percentile(values: &[f64], target: f64) -> EvalValue {
    if values.is_empty() {
        return EvalValue::Null;
    }
    let sorted = sort_sample(values);
    let idx = (target * (sorted.len() - 1) as f64).round() as usize;
    EvalValue::Float(sorted[idx.min(sorted.len() - 1)])
}

#[cfg(test)]
#[test]
fn stream_timechart_span_uses_the_resolver() {
    let pins = PinScope::unpinned();
    let pipeline = |dsl: &str| crate::parser::parse(dsl).expect("dsl parses").pipeline;

    let plan =
        compile_stream_plan(&pipeline("* | timechart count()"), &pins, None).expect("compiles");
    let StreamPlan::Aggregate { aggregation, .. } = plan else {
        panic!("timechart compiles to an aggregate plan");
    };
    let CompiledAggregation::Timechart { span_secs, .. } = aggregation else {
        panic!("timechart compiles to a Timechart aggregation");
    };
    assert_eq!(span_secs, 60);

    let plan = compile_stream_plan(&pipeline("* | timechart span=2m count()"), &pins, None)
        .expect("compiles");
    let StreamPlan::Aggregate { aggregation, .. } = plan else {
        panic!("timechart compiles to an aggregate plan");
    };
    let CompiledAggregation::Timechart { span_secs, .. } = aggregation else {
        panic!("timechart compiles to a Timechart aggregation");
    };
    assert_eq!(span_secs, 120);
}

#[cfg(test)]
#[test]
fn stream_timechart_span_follows_the_filter_when_given() {
    let pins = PinScope::unpinned();
    let query = crate::parser::parse("last=4h | extract kv | timechart count()").expect("parses");
    let last = query.search.time_filter.as_ref().map(|tf| tf.node.duration);
    assert_eq!(last.map(|d| d.to_seconds()), Some(4 * 3600));

    let span_of = |last: Option<TrawlDuration>| {
        let plan = compile_stream_plan(&query.pipeline, &pins, last).expect("compiles");
        let StreamPlan::Aggregate { aggregation, .. } = plan else {
            panic!("timechart compiles to an aggregate plan");
        };
        let CompiledAggregation::Timechart { span_secs, .. } = aggregation else {
            panic!("timechart compiles to a Timechart aggregation");
        };
        span_secs
    };
    assert_eq!(span_of(last), 300, "last=4h sits in the five-minute band");
    assert_eq!(span_of(None), 60, "no window is the one-minute band");
    assert_eq!(
        crate::timechart::query_span(&query).map(|d| d.to_seconds()),
        Some(300)
    );

    let query =
        crate::parser::parse("last=4h | extract kv | timechart span=2m count()").expect("parses");
    let plan = compile_stream_plan(&query.pipeline, &pins, last).expect("compiles");
    let StreamPlan::Aggregate { aggregation, .. } = plan else {
        panic!("timechart compiles to an aggregate plan");
    };
    let CompiledAggregation::Timechart { span_secs, .. } = aggregation else {
        panic!("timechart compiles to a Timechart aggregation");
    };
    assert_eq!(span_secs, 120);
}

#[cfg(test)]
#[test]
fn timechart_on_refused_in_live_lane() {
    let pins = PinScope::unpinned();
    let pipeline = |dsl: &str| crate::parser::parse(dsl).expect("dsl parses").pipeline;

    let refusal = compile_stream_plan(
        &pipeline("* | extract kv | timechart on hostname span=5m count()"),
        &pins,
        None,
    )
    .expect_err("a bucket column other than _time has no live meaning")
    .to_string();
    // Pinned whole: a `contains` on one fragment hides both a doubled
    // clause and a run of stray spaces inside the sentence.
    assert_eq!(
        refusal,
        "timechart is not supported in streaming mode: bucketing on 'hostname' \
         is not supported here; only _time can be bucketed live"
    );

    for spelling in ["_time", "_TIME", "_Time"] {
        compile_stream_plan(
            &pipeline(&format!(
                "* | extract kv | timechart on {spelling} span=5m count()"
            )),
            &pins,
            None,
        )
        .unwrap_or_else(|e| {
            panic!("`on {spelling}` is the default spelled out, not a new bucket source: {e}")
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{
        AggExpr, BinaryOp, DedupStage, DropStage, Expr, ExtractMode, ExtractStage, LetStage,
        LimitStage, LiteralValue, PipeStage, RareStage, RenameStage, StatsStage, TableStage,
        TopStage, WhereStage,
    };
    use crate::pattern::table::test_ledger;
    use serde_json::Value;
    use serde_json::json;

    fn span<T>(node: T) -> Spanned<T> {
        Spanned { node, span: 0..0 }
    }

    fn ctx() -> EvalContext {
        EvalContext::at(
            chrono::DateTime::parse_from_rfc3339("2026-08-24T12:00:00Z")
                .expect("literal is RFC 3339")
                .with_timezone(&chrono::Utc),
        )
    }

    fn event(pairs: &Value) -> Row {
        crate::row::from_json(pairs.as_object().unwrap())
    }

    fn apply_stage(stage: &mut CompiledStage, event: &mut Row, ctx: &EvalContext) -> StageResult {
        super::apply_stage(stage, event, ctx).expect("every pattern is prepared")
    }

    fn compile_where(s: &WhereStage, scope: &PinScope) -> Result<CompiledStage, StreamPlanError> {
        super::compile_where(s, scope, &mut test_ledger())
    }

    fn compile_let(s: &LetStage, scope: &PinScope) -> Result<CompiledStage, StreamPlanError> {
        super::compile_let(s, scope, &mut test_ledger())
    }

    fn compile_extract(s: &ExtractStage) -> Result<CompiledStage, StreamPlanError> {
        super::compile_extract(s, &mut test_ledger())
    }

    fn cell(row: &Row, key: &str) -> Value {
        Value::from(row.get(key).cloned().expect("cell present"))
    }

    fn cell_opt(row: &Row, key: &str) -> Option<Value> {
        row.get(key).cloned().map(Value::from)
    }

    #[test]
    fn live_plan_builds_each_pattern_once() {
        use crate::pattern::thread_builds;

        // `"err"` is read by three stages, one of them behind the kv tail.
        let pass_through = concat!(
            r#"* | where message matches "err""#,
            r#" | let hit = message matches "err""#,
            r#" | where host like "web-%""#,
            r#" | extract "(?P<code>\d+)""#,
            r#" | let admin = user ilike "ROOT%""#,
            r#" | extract kv"#,
            r#" | where message matches "err" and level ilike "E%""#,
        );
        let aggregate = concat!(
            r#"* | where message matches "err" | let svc = host like "web-%""#,
            r#" | stats count() as n by host | where host like "web-%""#,
        );
        for (dsl, unique) in [(pass_through, 5), (aggregate, 2)] {
            let query = crate::parser::parse(dsl).expect("dsl parses");
            let filter = crate::filter::CompiledFilter::compile(
                &query.search,
                &crate::schema::FieldTypes::new(),
            )
            .expect("filter compiles");

            let mut ledger = test_ledger();
            let before_compile = thread_builds();
            let plan =
                compile_stream_plan_with(&query.pipeline, &PinScope::unpinned(), None, &mut ledger)
                    .expect("plan compiles");
            assert_eq!(ledger.builds(), unique, "{dsl}: the plan's ledger");
            assert_eq!(
                thread_builds() - before_compile,
                unique,
                "{dsl}: this thread, across the compile"
            );

            let before_events = thread_builds();
            let mut admitted = 0;
            match plan {
                StreamPlan::PassThrough(mut stages) => {
                    for i in 0..1000 {
                        let ev = json!({
                            "message": format!("err {i} level=ERROR"),
                            "host": "web-01",
                            "user": "root",
                        });
                        let outcome =
                            accept_event(&filter, &mut stages, ev.as_object().unwrap(), &ctx())
                                .expect("every pattern is prepared");
                        if let LiveOutcome::Emit(row) = outcome {
                            assert_eq!(cell(&row, "hit"), true);
                            assert_eq!(cell(&row, "admin"), true);
                            assert_eq!(cell(&row, "code"), i.to_string());
                            admitted += 1;
                        }
                    }
                }
                StreamPlan::Aggregate {
                    mut pre_stages,
                    mut aggregation,
                    mut post_stages,
                } => {
                    for i in 0..1000 {
                        let ev = json!({"message": "err", "host": format!("web-{}", i % 3)});
                        if accept_event_into_aggregate(
                            &filter,
                            &mut pre_stages,
                            &mut aggregation,
                            ev.as_object().unwrap(),
                            &ctx(),
                        )
                        .expect("every pattern is prepared")
                        {
                            admitted += 1;
                        }
                    }
                    let (_, rows) =
                        emit_snapshot(&aggregation, &mut post_stages, &SnapshotContext::new(ctx()))
                            .expect("every pattern is prepared");
                    assert_eq!(rows.len(), 3, "{dsl}");
                }
            }
            assert_eq!(admitted, 1000, "{dsl}: every event matches");
            assert_eq!(
                thread_builds(),
                before_events,
                "{dsl}: this thread, across 1000 events"
            );
        }
    }

    #[test]
    fn missing_prepared_pattern_is_an_error() {
        use crate::pattern::thread_builds;

        let condition = span(Expr::Binary {
            lhs: Box::new(span(Expr::FieldRef("message".into()))),
            op: BinaryOp::Matches,
            rhs: Box::new(span(Expr::Literal(LiteralValue::String("err".into())))),
        });
        // Every stage below is built by hand with an empty table, which a
        // compiled plan never holds.
        let unprepared = || {
            vec![
                CompiledStage::Where {
                    condition: condition.clone(),
                    pins: PinScope::unpinned(),
                    patterns: PatternTable::default(),
                },
                CompiledStage::Let {
                    assignments: vec![("hit".into(), condition.clone())],
                    pins: PinScope::unpinned(),
                    patterns: PatternTable::default(),
                },
                CompiledStage::ExtractRegex {
                    body: "(?P<x>e)".into(),
                    captures: vec!["x".into()],
                    patterns: PatternTable::default(),
                    source_field: "message".into(),
                },
            ]
        };
        let filter = crate::filter::CompiledFilter::compile(
            &crate::parser::parse("*").expect("parses").search,
            &crate::schema::FieldTypes::new(),
        )
        .expect("filter compiles");
        // A subject that does not match fails too: the lookup runs first.
        let events = [
            json!({"message": "err"}),
            json!({"message": "ok"}),
            json!({}),
        ];
        let before = thread_builds();

        for stage in unprepared() {
            for ev in &events {
                let mut row = event(ev);
                let mut stage = stage_clone(&stage);
                assert_eq!(
                    super::apply_stage(&mut stage, &mut row, &ctx()),
                    Err(PatternError::Missing),
                    "{stage:?} over {ev}"
                );
                let mut stages = vec![stage_clone(&stage)];
                assert_eq!(
                    accept_event(&filter, &mut stages, ev.as_object().unwrap(), &ctx()),
                    Err(PatternError::Missing),
                    "{stage:?} over {ev}"
                );
            }
        }

        let StreamPlan::Aggregate {
            mut aggregation, ..
        } = compile_stream_plan(
            &crate::parser::parse("* | stats count() by message")
                .expect("parses")
                .pipeline,
            &PinScope::unpinned(),
            None,
        )
        .expect("compiles")
        else {
            panic!("an aggregate plan");
        };
        let ev = json!({"message": "err"});
        assert_eq!(
            accept_event_into_aggregate(
                &filter,
                &mut unprepared(),
                &mut aggregation,
                ev.as_object().unwrap(),
                &ctx()
            ),
            Err(PatternError::Missing),
            "a pre-stage"
        );
        aggregation.feed_event(&event(&ev), &ctx());
        assert_eq!(
            emit_snapshot(
                &aggregation,
                &mut unprepared(),
                &SnapshotContext::new(ctx())
            ),
            Err(PatternError::Missing),
            "a post-stage"
        );
        assert_eq!(
            thread_builds(),
            before,
            "no door builds the missing pattern"
        );
    }

    #[test]
    fn a_cancelled_plan_compile_is_not_a_pattern_refusal() {
        for dsl in [
            r#"* | where message matches "time(out)?""#,
            r#"* | let hit = message like "time%""#,
            r#"* | extract "(?P<code>\d+)""#,
            r#"* | stats count() by host | where host ilike "WEB%""#,
        ] {
            let query = crate::parser::parse(dsl).expect("dsl parses");
            let stop = crate::cancel::Stop::new();
            stop.request();
            let refused = compile_stream_plan_with(
                &query.pipeline,
                &PinScope::unpinned(),
                None,
                &mut test_ledger().with_stop(stop),
            )
            .err();
            assert_eq!(refused, Some(StreamPlanError::Cancelled), "{dsl}");
        }
    }

    fn stage_clone(stage: &CompiledStage) -> CompiledStage {
        match stage {
            CompiledStage::Where {
                condition,
                pins,
                patterns,
            } => CompiledStage::Where {
                condition: condition.clone(),
                pins: pins.clone(),
                patterns: patterns.clone(),
            },
            CompiledStage::Let {
                assignments,
                pins,
                patterns,
            } => CompiledStage::Let {
                assignments: assignments.clone(),
                pins: pins.clone(),
                patterns: patterns.clone(),
            },
            CompiledStage::ExtractRegex {
                body,
                captures,
                patterns,
                source_field,
            } => CompiledStage::ExtractRegex {
                body: body.clone(),
                captures: captures.clone(),
                patterns: patterns.clone(),
                source_field: source_field.clone(),
            },
            other => panic!("not a pattern stage: {other:?}"),
        }
    }

    #[test]
    fn a_computed_pattern_is_refused_at_live_compile() {
        for op in [BinaryOp::Matches, BinaryOp::Like, BinaryOp::ILike] {
            let condition = span(Expr::Binary {
                lhs: Box::new(span(Expr::FieldRef("message".into()))),
                op,
                rhs: Box::new(span(Expr::FieldRef("pattern".into()))),
            });
            let pipeline = [
                span(PipeStage::Where(WhereStage {
                    condition: condition.clone(),
                })),
                span(PipeStage::Let(LetStage {
                    assignments: vec![("hit".into(), condition.clone())],
                    keyword: "let",
                })),
            ];
            for stage in pipeline {
                assert_eq!(
                    compile_stream_plan(std::slice::from_ref(&stage), &PinScope::unpinned(), None)
                        .err(),
                    Some(StreamPlanError::Pattern(PatternError::Computed)),
                    "{op:?} in {stage:?}"
                );
            }
        }
    }

    #[test]
    fn extract_schema_builds_nothing() {
        use crate::pattern::thread_builds;

        let plan = compile_stream_plan(
            &crate::parser::parse(r#"* | extract "(a|b)(?P<x>b)-(?P<y>c)""#)
                .expect("parses")
                .pipeline,
            &PinScope::unpinned(),
            None,
        )
        .expect("compiles");
        let before = thread_builds();
        let schema: Vec<String> = plan
            .output_schema::<()>(vec![OutputColumn::new("message", None)])
            .into_iter()
            .map(|column| column.name)
            .collect();
        assert_eq!(schema, ["message", "x", "y"]);
        assert_eq!(thread_builds(), before);

        // The live lane reads each group by name, so a leading unnamed
        // group does not shift them.
        let StreamPlan::PassThrough(mut stages) = plan else {
            panic!("a pass-through plan");
        };
        let mut row = event(&json!({"message": "ab-c"}));
        assert_eq!(
            apply_stage(&mut stages[0], &mut row, &ctx()),
            StageResult::Pass
        );
        assert_eq!(cell(&row, "x"), "b");
        assert_eq!(cell(&row, "y"), "c");
    }

    #[test]
    fn rejects_sort() {
        let pipeline = vec![span(PipeStage::Sort(crate::ast::SortStage {
            fields: vec![crate::ast::SortField {
                field: "count".into(),
                direction: crate::ast::SortDirection::Desc,
            }],
        }))];
        let err = compile_stream_plan(&pipeline, &PinScope::unpinned(), None).unwrap_err();
        assert!(err.to_string().contains("sort"));
        assert!(err.to_string().contains("arrival order"));
    }

    #[test]
    fn rejects_pivot() {
        let pipeline = vec![span(PipeStage::Pivot(crate::ast::PivotStage {
            aggregation: crate::ast::AggExpr {
                function: "count".into(),
                args: vec![],
                alias: None,
            },
            on_field: "status".into(),
            by: vec![],
        }))];
        let err = compile_stream_plan(&pipeline, &PinScope::unpinned(), None).unwrap_err();
        assert!(err.to_string().contains("pivot"));
    }

    #[test]
    fn accepts_empty_pipeline() {
        let plan = compile_stream_plan(&[], &PinScope::unpinned(), None).unwrap();
        assert!(matches!(plan, StreamPlan::PassThrough(stages) if stages.is_empty()));
    }

    #[test]
    fn a_bucket_starts_where_duckdbs_time_bucket_starts() {
        let conn = duckdb::Connection::open_in_memory().expect("in-memory duckdb");
        for span in ["7s", "5m", "90m", "1h", "3d", "1w", "2w"] {
            let duration = crate::parser::parse(&format!("* | timechart span={span} count()"))
                .ok()
                .and_then(|q| match q.pipeline.first().map(|s| &s.node) {
                    Some(PipeStage::Timechart(tc)) => tc.span,
                    _ => None,
                })
                .expect("the span parses");
            let span_secs = duration.to_seconds();
            for time in [
                "2026-12-07 12:00:00",
                "2026-12-03 23:59:59",
                "2000-01-03 00:00:00",
                "1999-06-15 03:04:05",
                "1969-12-31 23:30:00",
            ] {
                let want: String = conn
                    .query_row(
                        &format!(
                            "SELECT strftime(time_bucket(INTERVAL '{}', TIMESTAMP '{time}'), \
                             '%Y-%m-%d %H:%M:%S')",
                            duration.to_interval_string()
                        ),
                        [],
                        |row| row.get(0),
                    )
                    .expect("time_bucket answers");
                let secs = chrono::NaiveDateTime::parse_from_str(time, "%Y-%m-%d %H:%M:%S")
                    .expect("fixture parses")
                    .and_utc()
                    .timestamp();
                let got = chrono::DateTime::from_timestamp(
                    bucket_start(bucket_of(secs, span_secs), span_secs),
                    0,
                )
                .expect("in range")
                .format("%Y-%m-%d %H:%M:%S")
                .to_string();
                assert_eq!(got, want, "span={span} time={time}");
            }
        }
    }

    #[test]
    fn the_time_bucket_reads_the_wire_string() {
        let ev = event(&json!({"_time": "2026-01-15T09:07:00Z", "service": "nginx"}));
        let span: u64 = 300;
        let bucket = event_time_bucket(&ev, span, &ctx());
        let expected = bucket_of(
            chrono::DateTime::parse_from_rfc3339("2026-01-15T09:07:00Z")
                .unwrap()
                .timestamp(),
            span,
        );
        assert_eq!(bucket, expected);

        // The batch tail behind `extract kv` receives the SQL prefix's
        // `_time` as DuckDB's zoneless UTC text, with or without a
        // fraction; the same instant lands in the same bucket.
        for text in ["2026-01-15 09:07:00", "2026-01-15 09:07:00.25"] {
            let ev = event(&json!({"_time": text, "service": "nginx"}));
            assert_eq!(event_time_bucket(&ev, span, &ctx()), expected, "{text}");
        }

        // A leap second is a wire string ingest accepts and `derive_time`
        // preserves; the conform mirror refuses seconds past 59, so the
        // RFC 3339 parse must stay first or the event would fall back to
        // `now()`. The expected bucket is whatever chrono reads, computed
        // here rather than typed, because how it lands the 60th second
        // is chrono's to decide.
        let leap = "2016-12-31T23:59:60Z";
        let leap_expected = bucket_of(
            chrono::DateTime::parse_from_rfc3339(leap)
                .expect("chrono reads a leap second")
                .timestamp(),
            span,
        );
        let ev = event(&json!({"_time": leap, "service": "nginx"}));
        assert_eq!(event_time_bucket(&ev, span, &ctx()), leap_expected);
        assert_ne!(
            leap_expected,
            bucket_of(ctx().now_utc().timestamp(), span),
            "the fixture must not coincide with the fallback"
        );

        // …and an event with no `_time` falls back to the context's
        // instant, a different bucket — the failure mode the assertion
        // above rules out for a real event.
        let bucketless = event(&json!({"service": "nginx"}));
        assert_ne!(event_time_bucket(&bucketless, span, &ctx()), expected);
    }

    #[test]
    fn table_retains_specified_fields() {
        let mut stage = compile_table(&TableStage {
            fields: vec!["host".into(), "service".into()],
            keyword: "table",
        });
        let mut ev = event(
            &json!({"host": "web-1", "service": "nginx", "message": "hello", "level": "info"}),
        );
        assert_eq!(apply_stage(&mut stage, &mut ev, &ctx()), StageResult::Pass);
        assert_eq!(ev.len(), 2);
        assert!(ev.contains_key("host"));
        assert!(ev.contains_key("service"));
    }

    #[test]
    fn table_stores_fields_in_user_order() {
        let stage = compile_table(&TableStage {
            fields: vec![
                "timestamp".into(),
                "event_type".into(),
                "target".into(),
                "message".into(),
            ],
            keyword: "table",
        });
        let CompiledStage::Table { ref fields } = stage else {
            panic!("expected Table stage");
        };
        assert_eq!(
            fields,
            &["timestamp", "event_type", "target", "message"],
            "Table stage must store fields verbatim, in user-specified order"
        );
    }

    #[test]
    fn table_maps_field_names() {
        let mut stage = compile_table(&TableStage {
            fields: vec!["_time".into(), "host".into()],
            keyword: "table",
        });
        let mut ev = event(&json!({"_time": "2026-01-01", "host": "web-1", "message": "hi"}));
        assert_eq!(apply_stage(&mut stage, &mut ev, &ctx()), StageResult::Pass);
        assert!(ev.contains_key("_time"));
        assert!(ev.contains_key("host"));
        assert!(!ev.contains_key("message"));
    }

    #[test]
    fn drop_removes_specified_fields() {
        let mut stage = compile_drop(&DropStage {
            fields: vec!["message".into(), "raw".into()],
        });
        let mut ev = event(&json!({"host": "web-1", "message": "hello", "raw": "bytes"}));
        assert_eq!(apply_stage(&mut stage, &mut ev, &ctx()), StageResult::Pass);
        assert_eq!(ev.len(), 1);
        assert!(ev.contains_key("host"));
    }

    #[test]
    fn drop_ignores_missing_fields() {
        let mut stage = compile_drop(&DropStage {
            fields: vec!["nonexistent".into()],
        });
        let mut ev = event(&json!({"host": "web-1"}));
        assert_eq!(apply_stage(&mut stage, &mut ev, &ctx()), StageResult::Pass);
        assert_eq!(ev.len(), 1);
    }

    #[test]
    fn rename_renames_field() {
        let mut stage = compile_rename(&RenameStage {
            renames: vec![("service".into(), "svc".into())],
        });
        let mut ev = event(&json!({"service": "nginx", "host": "web-1"}));
        assert_eq!(apply_stage(&mut stage, &mut ev, &ctx()), StageResult::Pass);
        assert_eq!(cell(&ev, "svc"), "nginx");
        assert!(!ev.contains_key("service"));
    }

    #[test]
    fn rename_multiple() {
        let mut stage = compile_rename(&RenameStage {
            renames: vec![
                ("service".into(), "svc".into()),
                ("host".into(), "hostname".into()),
            ],
        });
        let mut ev = event(&json!({"service": "nginx", "host": "web-1"}));
        apply_stage(&mut stage, &mut ev, &ctx());
        assert!(ev.contains_key("svc"));
        assert!(ev.contains_key("hostname"));
        assert!(!ev.contains_key("service"));
        assert!(!ev.contains_key("host"));
    }

    #[test]
    fn rename_chain_reads_the_pre_stage_event() {
        let mut stage = compile_rename(&RenameStage {
            renames: vec![("a".into(), "b".into()), ("b".into(), "c".into())],
        });
        let mut ev = event(&json!({"a": 1, "b": 2}));
        apply_stage(&mut stage, &mut ev, &ctx());
        assert_eq!(cell(&ev, "b"), 1);
        assert_eq!(cell(&ev, "c"), 2);
        assert!(!ev.contains_key("a"));
    }

    #[test]
    fn rename_swap_exchanges_values() {
        let mut stage = compile_rename(&RenameStage {
            renames: vec![("a".into(), "b".into()), ("b".into(), "a".into())],
        });
        let mut ev = event(&json!({"a": 1, "b": 2}));
        apply_stage(&mut stage, &mut ev, &ctx());
        assert_eq!(cell(&ev, "a"), 2);
        assert_eq!(cell(&ev, "b"), 1);
    }

    #[test]
    fn rename_collision_on_one_target_takes_the_last_source() {
        let mut stage = compile_rename(&RenameStage {
            renames: vec![("a".into(), "x".into()), ("b".into(), "x".into())],
        });
        let mut ev = event(&json!({"a": 1, "b": 2}));
        apply_stage(&mut stage, &mut ev, &ctx());
        assert_eq!(cell(&ev, "x"), 2);
        assert!(!ev.contains_key("a"));
        assert!(!ev.contains_key("b"));
    }

    #[test]
    fn rename_from_absent_source_nulls_the_target() {
        let mut stage = compile_rename(&RenameStage {
            renames: vec![("nonexistent".into(), "host".into())],
        });
        let mut ev = event(&json!({"host": "web-1"}));
        apply_stage(&mut stage, &mut ev, &ctx());
        assert_eq!(ev.len(), 1);
        assert_eq!(cell_opt(&ev, "host"), Some(Value::Null));
    }

    #[test]
    fn limit_allows_n_events() {
        let mut stage = compile_limit(&LimitStage {
            count: 3,
            keyword: "limit",
        });
        let mut ev = event(&json!({"i": 1}));

        assert_eq!(apply_stage(&mut stage, &mut ev, &ctx()), StageResult::Pass);
        assert_eq!(apply_stage(&mut stage, &mut ev, &ctx()), StageResult::Pass);
        assert_eq!(apply_stage(&mut stage, &mut ev, &ctx()), StageResult::Pass);
        assert_eq!(apply_stage(&mut stage, &mut ev, &ctx()), StageResult::Done);
    }

    #[test]
    fn limit_exhaustion_is_sticky() {
        let mut stage = compile_limit(&LimitStage {
            count: 2,
            keyword: "limit",
        });
        let mut ev = event(&json!({"i": 1}));

        assert_eq!(apply_stage(&mut stage, &mut ev, &ctx()), StageResult::Pass);
        assert_eq!(apply_stage(&mut stage, &mut ev, &ctx()), StageResult::Pass);
        for attempt in 0..5 {
            assert_eq!(
                apply_stage(&mut stage, &mut ev, &ctx()),
                StageResult::Done,
                "attempt {attempt} after exhaustion must still be Done"
            );
        }
    }

    #[test]
    fn limit_zero_is_done_immediately() {
        let mut stage = compile_limit(&LimitStage {
            count: 0,
            keyword: "limit",
        });
        let mut ev = event(&json!({"i": 1}));
        assert_eq!(apply_stage(&mut stage, &mut ev, &ctx()), StageResult::Done);
        assert_eq!(
            apply_stage(&mut stage, &mut ev, &ctx()),
            StageResult::Done,
            "a zero limit never becomes passable"
        );
    }

    #[test]
    fn where_passes_matching() {
        let condition = span(Expr::Binary {
            lhs: Box::new(span(Expr::FieldRef("status".into()))),
            op: BinaryOp::Gt,
            rhs: Box::new(span(Expr::Literal(LiteralValue::Int(400)))),
        });
        let mut stage = compile_where(&WhereStage { condition }, &PinScope::unpinned()).unwrap();
        let mut ev = event(&json!({"status": 500}));
        assert_eq!(apply_stage(&mut stage, &mut ev, &ctx()), StageResult::Pass);
    }

    #[test]
    fn where_filters_non_matching() {
        let condition = span(Expr::Binary {
            lhs: Box::new(span(Expr::FieldRef("status".into()))),
            op: BinaryOp::Gt,
            rhs: Box::new(span(Expr::Literal(LiteralValue::Int(400)))),
        });
        let mut stage = compile_where(&WhereStage { condition }, &PinScope::unpinned()).unwrap();
        let mut ev = event(&json!({"status": 200}));
        assert_eq!(
            apply_stage(&mut stage, &mut ev, &ctx()),
            StageResult::Filtered
        );
    }

    #[test]
    fn where_null_is_filtered() {
        let condition = span(Expr::Binary {
            lhs: Box::new(span(Expr::FieldRef("missing".into()))),
            op: BinaryOp::Gt,
            rhs: Box::new(span(Expr::Literal(LiteralValue::Int(0)))),
        });
        let mut stage = compile_where(&WhereStage { condition }, &PinScope::unpinned()).unwrap();
        let mut ev = event(&json!({"host": "web-1"}));
        assert_eq!(
            apply_stage(&mut stage, &mut ev, &ctx()),
            StageResult::Filtered
        );
    }

    fn level_where(op: BinaryOp, token: &str) -> Result<CompiledStage, StreamPlanError> {
        compile_where(
            &WhereStage {
                condition: span(Expr::Binary {
                    lhs: Box::new(span(Expr::FieldRef("level".into()))),
                    op,
                    rhs: Box::new(span(Expr::Literal(LiteralValue::String(token.into())))),
                }),
            },
            &PinScope::unpinned(),
        )
    }

    #[test]
    fn where_level_reads_the_senders_own_column() {
        let mut stage = level_where(BinaryOp::Eq, "gold").unwrap();
        let mut gold = event(&json!({"service": "game", "level": "gold"}));
        assert_eq!(
            apply_stage(&mut stage, &mut gold, &ctx()),
            StageResult::Pass
        );
        let mut silver = event(&json!({"service": "game", "level": "silver"}));
        assert_eq!(
            apply_stage(&mut stage, &mut silver, &ctx()),
            StageResult::Filtered
        );
        // No `level` key is NULL, not a severity lookup.
        let mut none = event(&json!({"severity": 17}));
        assert_eq!(
            apply_stage(&mut stage, &mut none, &ctx()),
            StageResult::Filtered
        );
    }

    #[test]
    fn level_is_an_ordinary_field_in_every_position() {
        for dsl in [
            r#"* | where level in ("error", "fatal")"#,
            r#"* | where "error" == level"#,
            "* | where isnull(level)",
            "* | where level matches /err.*/",
            r#"* | where level == "erro""#,
            "* | table level",
            "* | dedup level",
            "* | rename level as lvl",
            "* | let lvl = level",
            "* | where timestamp == \"2026-01-01\"",
            "* | table timestamp, @timestamp",
        ] {
            let pipeline = crate::parser::parse(dsl).expect("parses").pipeline;
            assert!(
                compile_stream_plan(&pipeline, &PinScope::unpinned(), None).is_ok(),
                "{dsl} must compile as ordinary field usage"
            );
        }
    }

    #[test]
    fn rejects_minting_reserved_names() {
        for dsl in [
            "* | let _foo = 1",
            "* | eval _severity = 17",
            "* | rename service as _svc",
            r#"* | extract "(?P<_foo>.)" from message"#,
            r#"* | extract "(?P<_severity>\d+)" from message"#,
            // Quoting changes the lexing, never the policy (ADR-0013
            // ruling 7): a backticked write target is refused exactly as
            // the bare spelling is.
            "* | let `_foo` = 1",
            "* | rename service as `_svc`",
            "* | stats count() as `_total`",
        ] {
            let Ok(query) = crate::parser::parse(dsl) else {
                continue; // refused at the parser door
            };
            assert!(
                crate::emitter::validate_pipeline(&query.pipeline).is_err(),
                "{dsl} must be refused by the SQL lane"
            );
            assert!(
                compile_stream_plan(&query.pipeline, &PinScope::unpinned(), None).is_err(),
                "{dsl} must be refused by the stream lane"
            );
        }
    }

    #[test]
    fn rejects_unknown_severity_values_under_a_severity_pin() {
        let mut ft = crate::schema::FieldTypes::new();
        ft.insert("_severity", crate::schema::CanonicalType::Severity);
        let scope = PinScope::root(&ft);

        for dsl in [
            r#"* | where _severity == "spicy""#,
            r#"* | where "spicy" == _severity"#,
            r#"* | where _severity >= "gold""#,
            r#"* | where _severity in ("error", "spicy")"#,
            r#"* | let hot = _severity == "spicy""#,
        ] {
            let pipeline = crate::parser::parse(dsl).expect("parses").pipeline;
            let err = compile_stream_plan(&pipeline, &scope, None).unwrap_err();
            assert!(
                matches!(err, StreamPlanError::InvalidComparison(_)),
                "{dsl}: expected InvalidComparison, got {err:?}"
            );
            assert!(
                err.to_string().contains("unknown severity value"),
                "{dsl}: {err}"
            );
        }

        // The vocabulary itself compiles, and an unpinned `severity` is
        // ordinary sender data with no vocabulary at all.
        for dsl in [
            r#"* | where _severity == "error""#,
            r#"* | where _severity >= "warn""#,
            "* | where _severity == 17",
            r#"* | where _severity == "error2""#,
            r#"* | where severity == "spicy""#,
        ] {
            let pipeline = crate::parser::parse(dsl).expect("parses").pipeline;
            assert!(
                compile_stream_plan(&pipeline, &scope, None).is_ok(),
                "{dsl} must compile"
            );
        }
    }

    #[test]
    fn rejects_an_unknown_or_computed_sev_dialect() {
        let scope = PinScope::unpinned();
        for dsl in [
            r#"* | where sev(level, "rfc5424") >= 17"#,
            r#"* | let s = sev(level, "bogus")"#,
        ] {
            let pipeline = crate::parser::parse(dsl).expect("parses").pipeline;
            let err = compile_stream_plan(&pipeline, &scope, None).unwrap_err();
            assert!(
                err.to_string().contains("otel, syslog"),
                "{dsl}: {err} must name the vocabulary"
            );
        }
        let pipeline = crate::parser::parse("* | let s = sev(level, other)")
            .expect("parses")
            .pipeline;
        let err = compile_stream_plan(&pipeline, &scope, None).unwrap_err();
        assert!(
            err.to_string()
                .contains("must be a string literal dialect name"),
            "{err}"
        );
        for dsl in [
            "* | let s = sev(level)",
            r#"* | let s = sev(level, "syslog")"#,
            r#"* | let s = sev(level, "OTEL")"#,
        ] {
            let pipeline = crate::parser::parse(dsl).expect("parses").pipeline;
            assert!(
                compile_stream_plan(&pipeline, &scope, None).is_ok(),
                "{dsl} must compile"
            );
        }
    }

    #[test]
    fn rejects_a_wrong_arity_call_with_the_emitters_own_sentence() {
        let scope = PinScope::unpinned();
        for (dsl, sentence) in [
            ("* | let s = sev()", "sev() requires 1 to 2 arguments"),
            (
                r#"* | let s = sev(level, "otel", 1)"#,
                "sev() requires 1 to 2 arguments",
            ),
            (
                "* | where lower(a, b) == \"x\"",
                "lower() requires exactly one argument",
            ),
            ("* | let s = now(a)", "now() requires exactly 0 argument(s)"),
        ] {
            let pipeline = crate::parser::parse(dsl).expect("parses").pipeline;
            let err = compile_stream_plan(&pipeline, &scope, None)
                .unwrap_err()
                .to_string();
            assert!(err.contains(sentence), "{dsl}: {err}");
            let query = crate::parser::parse(dsl).expect("parses");
            let batch = crate::emitter::emit(&query, "/data/*.parquet", ctx())
                .expect_err("batch must refuse too")
                .to_string();
            assert!(batch.contains(sentence), "{dsl}: {batch}");
        }
        let pipeline = crate::parser::parse("* | let s = sevv(level)")
            .expect("parses")
            .pipeline;
        let err = compile_stream_plan(&pipeline, &scope, None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("sevv"), "{err}");
        assert!(err.contains("sev"), "the suggestion travels: {err}");
    }

    #[test]
    fn let_adds_computed_field() {
        let assignments = vec![(
            "duration_ms".into(),
            span(Expr::Binary {
                lhs: Box::new(span(Expr::FieldRef("duration".into()))),
                op: BinaryOp::Mul,
                rhs: Box::new(span(Expr::Literal(LiteralValue::Int(1000)))),
            }),
        )];
        let mut stage = compile_let(
            &LetStage {
                assignments,
                keyword: "let",
            },
            &PinScope::unpinned(),
        )
        .unwrap();
        let mut ev = event(&json!({"duration": 2}));
        apply_stage(&mut stage, &mut ev, &ctx());
        assert_eq!(cell(&ev, "duration_ms"), 2000);
    }

    #[test]
    fn let_with_function() {
        let assignments = vec![(
            "svc".into(),
            span(Expr::FunctionCall {
                name: "upper".into(),
                args: vec![span(Expr::FieldRef("service".into()))],
            }),
        )];
        let mut stage = compile_let(
            &LetStage {
                assignments,
                keyword: "let",
            },
            &PinScope::unpinned(),
        )
        .unwrap();
        let mut ev = event(&json!({"service": "nginx"}));
        apply_stage(&mut stage, &mut ev, &ctx());
        assert_eq!(cell(&ev, "svc"), "NGINX");
    }

    #[test]
    fn let_sibling_binds_the_alias_when_the_row_has_no_such_column() {
        let assignments = vec![
            ("ms".into(), span(Expr::Literal(LiteralValue::Int(1000)))),
            (
                "total".into(),
                span(Expr::Binary {
                    lhs: Box::new(span(Expr::FieldRef("ms".into()))),
                    op: BinaryOp::Mul,
                    rhs: Box::new(span(Expr::Literal(LiteralValue::Int(2)))),
                }),
            ),
        ];
        let mut stage = compile_let(
            &LetStage {
                assignments,
                keyword: "let",
            },
            &PinScope::unpinned(),
        )
        .unwrap();
        let mut ev = event(&json!({"service": "nginx"}));
        apply_stage(&mut stage, &mut ev, &ctx());
        assert_eq!(cell(&ev, "ms"), 1000);
        assert_eq!(cell(&ev, "total"), 2000);
    }

    #[test]
    fn let_siblings_read_the_pre_stage_event() {
        let assignments = vec![
            ("a".into(), span(Expr::Literal(LiteralValue::Int(1)))),
            ("b".into(), span(Expr::FieldRef("a".into()))),
        ];
        let mut stage = compile_let(
            &LetStage {
                assignments,
                keyword: "let",
            },
            &PinScope::unpinned(),
        )
        .unwrap();
        let mut ev = event(&json!({"a": 5}));
        apply_stage(&mut stage, &mut ev, &ctx());
        assert_eq!(cell(&ev, "a"), 1);
        assert_eq!(cell(&ev, "b"), 5);
    }

    #[test]
    fn let_target_shadows_a_case_variant_column() {
        let assignments = vec![
            ("A".into(), span(Expr::Literal(LiteralValue::Int(1)))),
            ("b".into(), span(Expr::FieldRef("A".into()))),
        ];
        let mut stage = compile_let(
            &LetStage {
                assignments,
                keyword: "let",
            },
            &PinScope::unpinned(),
        )
        .unwrap();
        let mut ev = event(&json!({"a": 5}));
        apply_stage(&mut stage, &mut ev, &ctx());
        assert_eq!(cell(&ev, "A"), 1);
        assert!(!ev.contains_key("a"));
        assert_eq!(cell(&ev, "b"), 5);
    }

    #[test]
    fn let_overwrite_does_not_feed_its_siblings() {
        let assignments = vec![
            (
                "a".into(),
                span(Expr::Binary {
                    lhs: Box::new(span(Expr::FieldRef("a".into()))),
                    op: BinaryOp::Add,
                    rhs: Box::new(span(Expr::Literal(LiteralValue::Int(1)))),
                }),
            ),
            ("b".into(), span(Expr::FieldRef("a".into()))),
        ];
        let mut stage = compile_let(
            &LetStage {
                assignments,
                keyword: "let",
            },
            &PinScope::unpinned(),
        )
        .unwrap();
        let mut ev = event(&json!({"a": 5}));
        apply_stage(&mut stage, &mut ev, &ctx());
        assert_eq!(cell(&ev, "a"), 6);
        assert_eq!(cell(&ev, "b"), 5);
    }

    #[test]
    fn extract_regex_captures_named_groups() {
        let mut stage = compile_extract(&ExtractStage {
            mode: ExtractMode::Regex(r"(?P<ip>\d+\.\d+\.\d+\.\d+)".into()),
            source_field: Some("message".into()),
            keyword: "extract",
        })
        .unwrap();
        let mut ev = event(&json!({"message": "connection from 192.168.1.100 accepted"}));
        apply_stage(&mut stage, &mut ev, &ctx());
        assert_eq!(cell(&ev, "ip"), "192.168.1.100");
    }

    #[test]
    fn extract_regex_no_match_writes_null() {
        let mut stage = compile_extract(&ExtractStage {
            mode: ExtractMode::Regex(r"(?P<ip>\d+\.\d+\.\d+\.\d+)".into()),
            source_field: Some("message".into()),
            keyword: "extract",
        })
        .unwrap();
        let mut ev = event(&json!({"message": "no ip here", "ip": "keep?"}));
        apply_stage(&mut stage, &mut ev, &ctx());
        assert_eq!(cell_opt(&ev, "ip"), Some(Value::Null));
        assert!(ev.contains_key("ip"));
    }

    #[test]
    fn extract_regex_empty_capture_is_null() {
        let mut stage = compile_extract(&ExtractStage {
            mode: ExtractMode::Regex(r"(?P<x>a*)".into()),
            source_field: Some("message".into()),
            keyword: "extract",
        })
        .unwrap();
        let mut ev = event(&json!({"message": "bbb"}));
        apply_stage(&mut stage, &mut ev, &ctx());
        assert_eq!(cell_opt(&ev, "x"), Some(Value::Null));

        let mut ev = event(&json!({"message": "aab"}));
        apply_stage(&mut stage, &mut ev, &ctx());
        assert_eq!(cell_opt(&ev, "x"), Some(Value::from("aa")));
    }

    #[test]
    fn extract_kv_write_owns_its_folded_name() {
        let mut stage = compile_extract(&ExtractStage {
            mode: ExtractMode::KeyValue { separator: '=' },
            source_field: Some("message".into()),
            keyword: "extract",
        })
        .unwrap();
        let mut ev = event(&json!({"message": "Status=500", "status": 200}));
        apply_stage(&mut stage, &mut ev, &ctx());
        assert_eq!(cell_opt(&ev, "Status"), Some(Value::from(500)));
        assert!(!ev.contains_key("status"));

        let mut ev = event(&json!({"message": "dur=1 DUR=2 Dur=3"}));
        apply_stage(&mut stage, &mut ev, &ctx());
        assert_eq!(cell_opt(&ev, "Dur"), Some(Value::from(3)));
        assert_eq!(
            ev.keys()
                .filter(|key| key.eq_ignore_ascii_case("dur"))
                .count(),
            1
        );
    }

    #[test]
    fn extract_reads_a_computed_timestamp_as_its_cast_text() {
        let instant = crate::compare::Instant::At(
            chrono::NaiveDate::from_ymd_opt(2026, 1, 15)
                .unwrap()
                .and_hms_opt(9, 0, 0)
                .unwrap(),
        );
        let text = row::cell_text(&EvalValue::Timestamp(instant));

        let mut stage = compile_extract(&ExtractStage {
            mode: ExtractMode::Regex(r"(?P<y>\d{4})".into()),
            source_field: Some("t".into()),
            keyword: "extract",
        })
        .unwrap();
        let mut ev = event(&json!({"service": "nginx"}));
        ev.insert("t".into(), EvalValue::Timestamp(instant));
        apply_stage(&mut stage, &mut ev, &ctx());
        assert_eq!(cell(&ev, "y"), "2026", "text was {text:?}");

        let mut stage = compile_extract(&ExtractStage {
            mode: ExtractMode::KeyValue { separator: ':' },
            source_field: Some("t".into()),
            keyword: "extract",
        })
        .unwrap();
        let mut ev = event(&json!({"service": "nginx"}));
        ev.insert("t".into(), EvalValue::Timestamp(instant));
        apply_stage(&mut stage, &mut ev, &ctx());
        assert_eq!(cell_opt(&ev, "09"), Some(json!("00:00")));
    }

    #[test]
    fn extract_still_skips_a_numeric_or_boolean_source() {
        let mut stage = compile_extract(&ExtractStage {
            mode: ExtractMode::Regex(r"(?P<d>\d+)".into()),
            source_field: Some("n".into()),
            keyword: "extract",
        })
        .unwrap();
        let mut ev = event(&json!({"n": 42}));
        apply_stage(&mut stage, &mut ev, &ctx());
        assert_eq!(cell_opt(&ev, "d"), Some(Value::Null));

        let mut stage = compile_extract(&ExtractStage {
            mode: ExtractMode::KeyValue { separator: '=' },
            source_field: Some("flag".into()),
            keyword: "extract",
        })
        .unwrap();
        let mut ev = event(&json!({"flag": true}));
        apply_stage(&mut stage, &mut ev, &ctx());
        assert_eq!(ev.keys().count(), 1, "nothing extracted: {ev:?}");
    }

    #[test]
    fn extract_regex_default_field() {
        let mut stage = compile_extract(&ExtractStage {
            mode: ExtractMode::Regex(r"(?P<method>[A-Z]+) (?P<path>/[^ ]+)".into()),
            source_field: None,
            keyword: "extract",
        })
        .unwrap();
        let mut ev = event(&json!({"message": "GET /api/v1/users HTTP/1.1"}));
        apply_stage(&mut stage, &mut ev, &ctx());
        assert_eq!(cell(&ev, "method"), "GET");
        assert_eq!(cell(&ev, "path"), "/api/v1/users");
    }

    #[test]
    fn extract_invalid_regex_errors() {
        let err = compile_extract(&ExtractStage {
            mode: ExtractMode::Regex(r"(?P<bad>[".into()),
            source_field: None,
            keyword: "extract",
        })
        .unwrap_err();
        assert!(matches!(
            err,
            StreamPlanError::Pattern(PatternError::Syntax(_))
        ));
    }

    #[test]
    fn extract_kv_basic() {
        let mut stage = compile_extract(&ExtractStage {
            mode: ExtractMode::KeyValue { separator: '=' },
            source_field: Some("message".into()),
            keyword: "extract",
        })
        .unwrap();
        let mut ev = event(&json!({"message": "user=alice status=200 path=/api"}));
        apply_stage(&mut stage, &mut ev, &ctx());
        assert_eq!(cell(&ev, "user"), "alice");
        assert_eq!(cell(&ev, "status"), 200);
        assert_eq!(cell(&ev, "path"), "/api");
    }

    #[test]
    fn extract_kv_quoted_values() {
        let mut stage = compile_extract(&ExtractStage {
            mode: ExtractMode::KeyValue { separator: '=' },
            source_field: Some("message".into()),
            keyword: "extract",
        })
        .unwrap();
        let mut ev = event(&json!({"message": r#"user="alice smith" action=login"#}));
        apply_stage(&mut stage, &mut ev, &ctx());
        assert_eq!(cell(&ev, "user"), "alice smith");
        assert_eq!(cell(&ev, "action"), "login");
    }

    #[test]
    fn extract_kv_custom_separator() {
        let mut stage = compile_extract(&ExtractStage {
            mode: ExtractMode::KeyValue { separator: ':' },
            source_field: Some("message".into()),
            keyword: "extract",
        })
        .unwrap();
        let mut ev = event(&json!({"message": "user:alice status:200"}));
        apply_stage(&mut stage, &mut ev, &ctx());
        assert_eq!(cell(&ev, "user"), "alice");
        assert_eq!(cell(&ev, "status"), 200);
    }

    #[test]
    fn extract_kv_type_coercion() {
        let mut stage = compile_extract(&ExtractStage {
            mode: ExtractMode::KeyValue { separator: '=' },
            source_field: Some("message".into()),
            keyword: "extract",
        })
        .unwrap();
        let mut ev =
            event(&json!({"message": "count=42 rate=1.5 flag=true name=hello empty=false"}));
        apply_stage(&mut stage, &mut ev, &ctx());
        assert_eq!(cell(&ev, "count"), 42);
        assert_eq!(cell(&ev, "rate"), 1.5);
        assert_eq!(cell(&ev, "flag"), true);
        assert_eq!(cell(&ev, "name"), "hello");
        assert_eq!(cell(&ev, "empty"), false);
    }

    #[test]
    fn dedup_by_field() {
        let mut stage = compile_dedup(&DedupStage {
            fields: vec!["host".into()],
        });

        let mut ev1 = event(&json!({"host": "web-1", "i": 1}));
        let mut ev2 = event(&json!({"host": "web-1", "i": 2}));
        let mut ev3 = event(&json!({"host": "web-2", "i": 3}));

        assert_eq!(apply_stage(&mut stage, &mut ev1, &ctx()), StageResult::Pass);
        assert_eq!(
            apply_stage(&mut stage, &mut ev2, &ctx()),
            StageResult::Filtered
        );
        assert_eq!(apply_stage(&mut stage, &mut ev3, &ctx()), StageResult::Pass);
    }

    #[test]
    fn dedup_by_multiple_fields() {
        let mut stage = compile_dedup(&DedupStage {
            fields: vec!["host".into(), "service".into()],
        });

        let mut ev1 = event(&json!({"host": "web-1", "service": "nginx"}));
        let mut ev2 = event(&json!({"host": "web-1", "service": "nginx"}));
        let mut ev3 = event(&json!({"host": "web-1", "service": "postgres"}));

        assert_eq!(apply_stage(&mut stage, &mut ev1, &ctx()), StageResult::Pass);
        assert_eq!(
            apply_stage(&mut stage, &mut ev2, &ctx()),
            StageResult::Filtered
        );
        assert_eq!(apply_stage(&mut stage, &mut ev3, &ctx()), StageResult::Pass);
    }

    #[test]
    fn dedup_bare_deduplicates_full_event() {
        let mut stage = compile_dedup(&DedupStage { fields: vec![] });

        let mut ev1 = event(&json!({"host": "web-1", "level": "info"}));
        let mut ev2 = event(&json!({"host": "web-1", "level": "info"}));
        let mut ev3 = event(&json!({"host": "web-1", "level": "error"}));

        assert_eq!(apply_stage(&mut stage, &mut ev1, &ctx()), StageResult::Pass);
        assert_eq!(
            apply_stage(&mut stage, &mut ev2, &ctx()),
            StageResult::Filtered
        );
        assert_eq!(apply_stage(&mut stage, &mut ev3, &ctx()), StageResult::Pass);
    }

    #[test]
    fn live_dedup_keeps_first_seen_and_resets_at_capacity() {
        let by_k = DedupStage {
            fields: vec!["k".into()],
        };
        let ctx = ctx();

        let mut stage = compile_dedup(&by_k);
        let mut first = event(&json!({"k": "a", "i": 1}));
        let mut second = event(&json!({"k": "a", "i": 2}));
        assert_eq!(apply_stage(&mut stage, &mut first, &ctx), StageResult::Pass);
        assert_eq!(
            apply_stage(&mut stage, &mut second, &ctx),
            StageResult::Filtered,
            "the first row seen for a key wins"
        );

        let passes = |stage: &mut CompiledStage, k: usize| {
            apply_stage(stage, &mut event(&json!({ "k": k })), &ctx) == StageResult::Pass
        };

        let mut stage = compile_dedup(&by_k);
        assert!((0..10_000).all(|k| passes(&mut stage, k)));
        assert!(
            !passes(&mut stage, 0),
            "10,000 keys fit, so the first is still seen"
        );

        let mut stage = compile_dedup(&by_k);
        let admitted = (0..=10_000)
            .chain([0])
            .filter(|&k| passes(&mut stage, k))
            .count();
        assert_eq!(
            admitted, 10_002,
            "the 10,001st key cleared the set, so the first passed again"
        );
    }

    #[test]
    fn kv_simple_pairs() {
        let pairs = extract_key_value_pairs("user=alice status=200", '=');
        assert_eq!(
            pairs,
            vec![
                ("user".into(), "alice".into()),
                ("status".into(), "200".into()),
            ]
        );
    }

    #[test]
    fn kv_quoted_value() {
        let pairs = extract_key_value_pairs(r#"name="John Doe" age=30"#, '=');
        assert_eq!(
            pairs,
            vec![
                ("name".into(), "John Doe".into()),
                ("age".into(), "30".into()),
            ]
        );
    }

    #[test]
    fn kv_with_prefix_text() {
        let pairs = extract_key_value_pairs("INFO: user=alice action=login", '=');
        assert_eq!(
            pairs,
            vec![
                ("user".into(), "alice".into()),
                ("action".into(), "login".into()),
            ]
        );
    }

    #[test]
    fn kv_empty_input() {
        let pairs = extract_key_value_pairs("", '=');
        assert!(pairs.is_empty());
    }

    #[test]
    fn kv_custom_separator() {
        let pairs = extract_key_value_pairs("user:alice status:200", ':');
        assert_eq!(
            pairs,
            vec![
                ("user".into(), "alice".into()),
                ("status".into(), "200".into()),
            ]
        );
    }

    #[test]
    fn kv_cannot_mint_reserved_names() {
        let mut stage = CompiledStage::ExtractKv {
            source_field: "message".into(),
            separator: '=',
        };
        let mut ev = event(&json!({
            "message": "_severity=17 _time=bogus a=1",
            "_severity": 9,
        }));

        assert_eq!(apply_stage(&mut stage, &mut ev, &ctx()), StageResult::Pass);
        assert_eq!(cell_opt(&ev, "a"), Some(json!(1)));
        assert_eq!(cell_opt(&ev, "_severity"), Some(json!(9)));
        assert!(!ev.contains_key("_time"));
    }

    #[test]
    fn pipeline_table_then_rename() {
        let pipeline = vec![
            span(PipeStage::Table(TableStage {
                fields: vec!["host".into(), "service".into()],
                keyword: "table",
            })),
            span(PipeStage::Rename(RenameStage {
                renames: vec![("service".into(), "svc".into())],
            })),
        ];
        let plan = compile_stream_plan(&pipeline, &PinScope::unpinned(), None).unwrap();
        let StreamPlan::PassThrough(mut stages) = plan else {
            panic!("expected PassThrough");
        };

        let mut ev = event(&json!({"host": "web-1", "service": "nginx", "message": "hi"}));
        for stage in &mut stages {
            let result = apply_stage(stage, &mut ev, &ctx());
            assert_eq!(result, StageResult::Pass);
        }
        assert_eq!(ev.len(), 2);
        assert!(ev.contains_key("host"));
        assert!(ev.contains_key("svc"));
    }

    #[test]
    fn pipeline_where_then_limit() {
        let pipeline = vec![
            span(PipeStage::Where(WhereStage {
                condition: span(Expr::Binary {
                    lhs: Box::new(span(Expr::FieldRef("status".into()))),
                    op: BinaryOp::Gte,
                    rhs: Box::new(span(Expr::Literal(LiteralValue::Int(400)))),
                }),
            })),
            span(PipeStage::Limit(LimitStage {
                count: 2,
                keyword: "limit",
            })),
        ];
        let plan = compile_stream_plan(&pipeline, &PinScope::unpinned(), None).unwrap();
        let StreamPlan::PassThrough(mut stages) = plan else {
            panic!("expected PassThrough");
        };

        let mut ev = event(&json!({"status": 500}));
        let mut result = StageResult::Pass;
        for stage in &mut stages {
            result = apply_stage(stage, &mut ev, &ctx());
            if result != StageResult::Pass {
                break;
            }
        }
        assert_eq!(result, StageResult::Pass);

        let mut ev = event(&json!({"status": 200}));
        result = StageResult::Pass;
        for stage in &mut stages {
            result = apply_stage(stage, &mut ev, &ctx());
            if result != StageResult::Pass {
                break;
            }
        }
        assert_eq!(result, StageResult::Filtered);

        let mut ev = event(&json!({"status": 404}));
        result = StageResult::Pass;
        for stage in &mut stages {
            result = apply_stage(stage, &mut ev, &ctx());
            if result != StageResult::Pass {
                break;
            }
        }
        assert_eq!(result, StageResult::Pass);

        let mut ev = event(&json!({"status": 503}));
        result = StageResult::Pass;
        for stage in &mut stages {
            result = apply_stage(stage, &mut ev, &ctx());
            if result != StageResult::Pass {
                break;
            }
        }
        assert_eq!(result, StageResult::Done);
    }

    #[test]
    fn stats_stage_produces_aggregate_plan() {
        let pipeline = vec![span(PipeStage::Stats(StatsStage {
            aggregations: vec![AggExpr {
                function: "count".into(),
                args: vec![],
                alias: None,
            }],
            group_by: vec![],
        }))];
        let plan = compile_stream_plan(&pipeline, &PinScope::unpinned(), None).unwrap();
        assert!(matches!(plan, StreamPlan::Aggregate { .. }));
    }

    #[test]
    fn stats_with_pre_and_post_stages() {
        use crate::ast::TableStage;
        let pipeline = vec![
            span(PipeStage::Table(TableStage {
                fields: vec!["host".into(), "duration".into()],
                keyword: "table",
            })),
            span(PipeStage::Stats(StatsStage {
                aggregations: vec![AggExpr {
                    function: "avg".into(),
                    args: vec![span(Expr::FieldRef("duration".into()))],
                    alias: None,
                }],
                group_by: vec!["host".into()],
            })),
            span(PipeStage::Limit(LimitStage {
                count: 10,
                keyword: "limit",
            })),
        ];
        let plan = compile_stream_plan(&pipeline, &PinScope::unpinned(), None).unwrap();
        let StreamPlan::Aggregate {
            pre_stages,
            post_stages,
            ..
        } = plan
        else {
            panic!("expected Aggregate");
        };
        assert_eq!(pre_stages.len(), 1);
        assert_eq!(post_stages.len(), 1);
    }

    #[test]
    fn stats_count_no_group() {
        let pipeline = vec![span(PipeStage::Stats(StatsStage {
            aggregations: vec![AggExpr {
                function: "count".into(),
                args: vec![],
                alias: None,
            }],
            group_by: vec![],
        }))];
        let plan = compile_stream_plan(&pipeline, &PinScope::unpinned(), None).unwrap();
        let StreamPlan::Aggregate {
            mut aggregation, ..
        } = plan
        else {
            panic!("expected Aggregate");
        };

        aggregation.feed_event(&event(&json!({"host": "a"})), &ctx());
        aggregation.feed_event(&event(&json!({"host": "b"})), &ctx());
        aggregation.feed_event(&event(&json!({"host": "c"})), &ctx());

        let (columns, rows) = aggregation.snapshot();
        assert_eq!(columns, vec!["count"]);
        assert_eq!(rows.len(), 1);
        assert_eq!(cell(&rows[0], "count"), 3);
    }

    #[test]
    fn stats_count_by_field() {
        let pipeline = vec![span(PipeStage::Stats(StatsStage {
            aggregations: vec![AggExpr {
                function: "count".into(),
                args: vec![],
                alias: None,
            }],
            group_by: vec!["host".into()],
        }))];
        let plan = compile_stream_plan(&pipeline, &PinScope::unpinned(), None).unwrap();
        let StreamPlan::Aggregate {
            mut aggregation, ..
        } = plan
        else {
            panic!("expected Aggregate");
        };

        aggregation.feed_event(&event(&json!({"host": "web-1"})), &ctx());
        aggregation.feed_event(&event(&json!({"host": "web-2"})), &ctx());
        aggregation.feed_event(&event(&json!({"host": "web-1"})), &ctx());

        let (columns, rows) = aggregation.snapshot();
        assert_eq!(columns, vec!["host", "count"]);
        assert_eq!(rows.len(), 2);

        let web1 = rows.iter().find(|r| cell(r, "host") == "web-1").unwrap();
        assert_eq!(cell(web1, "count"), 2);
    }

    #[test]
    fn stats_sum_avg_min_max() {
        let pipeline = vec![span(PipeStage::Stats(StatsStage {
            aggregations: vec![
                AggExpr {
                    function: "sum".into(),
                    args: vec![span(Expr::FieldRef("v".into()))],
                    alias: None,
                },
                AggExpr {
                    function: "avg".into(),
                    args: vec![span(Expr::FieldRef("v".into()))],
                    alias: None,
                },
                AggExpr {
                    function: "min".into(),
                    args: vec![span(Expr::FieldRef("v".into()))],
                    alias: None,
                },
                AggExpr {
                    function: "max".into(),
                    args: vec![span(Expr::FieldRef("v".into()))],
                    alias: None,
                },
            ],
            group_by: vec![],
        }))];
        let plan = compile_stream_plan(&pipeline, &PinScope::unpinned(), None).unwrap();
        let StreamPlan::Aggregate {
            mut aggregation, ..
        } = plan
        else {
            panic!("expected Aggregate");
        };

        for val in [10, 20, 30] {
            aggregation.feed_event(&event(&json!({"v": val})), &ctx());
        }

        let (_, rows) = aggregation.snapshot();
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(cell(row, "sum_v"), 60.0);
        assert_eq!(cell(row, "avg_v"), 20.0);
        assert_eq!(cell(row, "min_v"), 10.0);
        assert_eq!(cell(row, "max_v"), 30.0);
    }

    #[test]
    fn stats_dc_and_values() {
        let pipeline = vec![span(PipeStage::Stats(StatsStage {
            aggregations: vec![
                AggExpr {
                    function: "dc".into(),
                    args: vec![span(Expr::FieldRef("svc".into()))],
                    alias: None,
                },
                AggExpr {
                    function: "values".into(),
                    args: vec![span(Expr::FieldRef("svc".into()))],
                    alias: None,
                },
            ],
            group_by: vec![],
        }))];
        let plan = compile_stream_plan(&pipeline, &PinScope::unpinned(), None).unwrap();
        let StreamPlan::Aggregate {
            mut aggregation, ..
        } = plan
        else {
            panic!("expected Aggregate");
        };

        aggregation.feed_event(&event(&json!({"svc": "nginx"})), &ctx());
        aggregation.feed_event(&event(&json!({"svc": "postgres"})), &ctx());
        aggregation.feed_event(&event(&json!({"svc": "nginx"})), &ctx());

        let (_, rows) = aggregation.snapshot();
        let row = &rows[0];
        assert_eq!(cell(row, "dc_svc"), 2);
        let values_svc = cell(row, "values_svc");
        let vals = values_svc.as_array().unwrap();
        assert_eq!(vals.len(), 2);
    }

    #[test]
    fn stats_first_last() {
        let pipeline = vec![span(PipeStage::Stats(StatsStage {
            aggregations: vec![
                AggExpr {
                    function: "first".into(),
                    args: vec![span(Expr::FieldRef("msg".into()))],
                    alias: None,
                },
                AggExpr {
                    function: "last".into(),
                    args: vec![span(Expr::FieldRef("msg".into()))],
                    alias: None,
                },
            ],
            group_by: vec![],
        }))];
        let plan = compile_stream_plan(&pipeline, &PinScope::unpinned(), None).unwrap();
        let StreamPlan::Aggregate {
            mut aggregation, ..
        } = plan
        else {
            panic!("expected Aggregate");
        };

        aggregation.feed_event(&event(&json!({"msg": "alpha"})), &ctx());
        aggregation.feed_event(&event(&json!({"msg": "beta"})), &ctx());
        aggregation.feed_event(&event(&json!({"msg": "gamma"})), &ctx());

        let (_, rows) = aggregation.snapshot();
        let row = &rows[0];
        assert_eq!(cell(row, "first_msg"), "alpha");
        assert_eq!(cell(row, "last_msg"), "gamma");
    }

    #[test]
    fn stats_median() {
        let pipeline = vec![span(PipeStage::Stats(StatsStage {
            aggregations: vec![AggExpr {
                function: "median".into(),
                args: vec![span(Expr::FieldRef("v".into()))],
                alias: None,
            }],
            group_by: vec![],
        }))];
        let plan = compile_stream_plan(&pipeline, &PinScope::unpinned(), None).unwrap();
        let StreamPlan::Aggregate {
            mut aggregation, ..
        } = plan
        else {
            panic!("expected Aggregate");
        };

        for val in [1, 3, 5, 7, 9] {
            aggregation.feed_event(&event(&json!({"v": val})), &ctx());
        }
        let (_, rows) = aggregation.snapshot();
        assert_eq!(cell(&rows[0], "median_v"), 5.0);
    }

    #[test]
    fn stats_median_even_count() {
        let pipeline = vec![span(PipeStage::Stats(StatsStage {
            aggregations: vec![AggExpr {
                function: "median".into(),
                args: vec![span(Expr::FieldRef("v".into()))],
                alias: None,
            }],
            group_by: vec![],
        }))];
        let plan = compile_stream_plan(&pipeline, &PinScope::unpinned(), None).unwrap();
        let StreamPlan::Aggregate {
            mut aggregation, ..
        } = plan
        else {
            panic!("expected Aggregate");
        };

        for val in [1, 3, 5, 7] {
            aggregation.feed_event(&event(&json!({"v": val})), &ctx());
        }
        let (_, rows) = aggregation.snapshot();
        assert_eq!(cell(&rows[0], "median_v"), 4.0);
    }

    #[test]
    fn stats_stddev() {
        let pipeline = vec![span(PipeStage::Stats(StatsStage {
            aggregations: vec![AggExpr {
                function: "stddev".into(),
                args: vec![span(Expr::FieldRef("v".into()))],
                alias: None,
            }],
            group_by: vec![],
        }))];
        let plan = compile_stream_plan(&pipeline, &PinScope::unpinned(), None).unwrap();
        let StreamPlan::Aggregate {
            mut aggregation, ..
        } = plan
        else {
            panic!("expected Aggregate");
        };

        // sample stddev of [2, 4, 4, 4, 5, 5, 7, 9]:
        // mean=5, Σ(x-μ)²=32, s=√(32/7)≈2.138
        for val in [2, 4, 4, 4, 5, 5, 7, 9] {
            aggregation.feed_event(&event(&json!({"v": val})), &ctx());
        }
        let (_, rows) = aggregation.snapshot();
        let sd = cell(&rows[0], "stddev_v").as_f64().unwrap();
        assert!((sd - 2.138).abs() < 0.01, "stddev was {sd}");
    }

    fn acc_kind(state: &AccState) -> &'static str {
        match state {
            AccState::Count(_) => "Count",
            AccState::CountField { .. } => "CountField",
            AccState::Sum(_) => "Sum",
            AccState::Avg { .. } => "Avg",
            AccState::Min(_) => "Min",
            AccState::Max(_) => "Max",
            AccState::Dc(_) => "Dc",
            AccState::First(_) => "First",
            AccState::Last(_) => "Last",
            AccState::Values(_) => "Values",
            AccState::Median(_) => "Median",
            AccState::Stddev(_) => "Stddev",
            AccState::Percentile { .. } => "Percentile",
        }
    }

    #[test]
    fn aggregate_inventory_is_total() {
        use crate::aggregate::Aggregate;

        // `x` takes 0..=20 once each, in the order (8i + 5) mod 21, so the
        // first value seen is 5 and the last is 18, apart from every
        // extreme and from the middle. One more event carries no `x`, so
        // `count()` and `count(x)` differ.
        let mut events: Vec<Row> = (0..21)
            .map(|i| event(&json!({ "x": (8 * i + 5) % 21 })))
            .collect();
        events.insert(10, event(&json!({ "y": 0 })));

        let mut texts: Vec<String> = (0..=20).map(|n: i32| n.to_string()).collect();
        texts.sort();
        let values = Value::from(texts);
        // The sample standard deviation of 0..=20: a sum of squared
        // deviations of 770 over 20 degrees of freedom.
        let stddev = 38.5_f64.sqrt();

        // (spelling, reads `x`, aggregate, accumulator, answer). The
        // percentiles share an accumulator kind and take the nearest rank,
        // round(p * 20), so their answers are what tell the targets apart.
        let cases: [(&str, bool, Aggregate, &str, Value); 18] = [
            ("count", false, Aggregate::Count, "Count", json!(22)),
            ("count", true, Aggregate::Count, "CountField", json!(21)),
            ("avg", true, Aggregate::Avg, "Avg", json!(10.0)),
            ("sum", true, Aggregate::Sum, "Sum", json!(210.0)),
            ("min", true, Aggregate::Min, "Min", json!(0.0)),
            ("max", true, Aggregate::Max, "Max", json!(20.0)),
            ("dc", true, Aggregate::DistinctCount, "Dc", json!(21)),
            (
                "distinct_count",
                true,
                Aggregate::DistinctCount,
                "Dc",
                json!(21),
            ),
            ("p50", true, Aggregate::P50, "Percentile", json!(10.0)),
            ("p90", true, Aggregate::P90, "Percentile", json!(18.0)),
            ("p95", true, Aggregate::P95, "Percentile", json!(19.0)),
            ("p99", true, Aggregate::P99, "Percentile", json!(20.0)),
            ("first", true, Aggregate::First, "First", json!(5)),
            ("last", true, Aggregate::Last, "Last", json!(18)),
            ("values", true, Aggregate::Values, "Values", values.clone()),
            ("list", true, Aggregate::Values, "Values", values.clone()),
            ("median", true, Aggregate::Median, "Median", json!(10.0)),
            ("stddev", true, Aggregate::Stddev, "Stddev", json!(stddev)),
        ];

        let mut spellings: Vec<&str> = Aggregate::ALL
            .iter()
            .flat_map(|aggregate| aggregate.spellings().iter().copied())
            .collect();
        spellings.sort_unstable();
        let mut covered: Vec<&str> = cases.iter().map(|(name, ..)| *name).collect();
        covered.sort_unstable();
        covered.dedup();
        assert_eq!(covered, spellings, "a spelling without a case");

        for (name, with_x, aggregate, kind, want) in cases {
            let agg = AggExpr {
                function: name.into(),
                args: if with_x {
                    vec![span(Expr::FieldRef("x".into()))]
                } else {
                    vec![]
                },
                alias: Some("out".into()),
            };
            let acc = compile_agg_expr(&agg, "stats")
                .unwrap_or_else(|e| panic!("{name}: an aggregate compiles live: {e}"));
            assert_eq!(acc.function, aggregate, "{name}");
            assert_eq!(acc_kind(&new_acc_state(&acc)), kind, "{name}");

            let pipeline = vec![span(PipeStage::Stats(StatsStage {
                aggregations: vec![agg],
                group_by: vec![],
            }))];
            let plan = compile_stream_plan(&pipeline, &PinScope::unpinned(), None)
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            let StreamPlan::Aggregate {
                mut aggregation, ..
            } = plan
            else {
                panic!("{name}: expected Aggregate");
            };
            for row in &events {
                aggregation.feed_event(row, &ctx());
            }
            let (_, rows) = aggregation.snapshot();
            let got = cell(&rows[0], "out");
            match (got.as_f64(), want.as_f64()) {
                (Some(got), Some(want)) => {
                    assert!((got - want).abs() < 1e-9, "{name}: {got} != {want}");
                }
                _ => assert_eq!(got, want, "{name}"),
            }
        }
    }

    /// `eventstats` is unstreamable whatever its heads, and needs an alias
    /// before the stage refusal is reached at all.
    #[test]
    fn live_scalar_heads_are_refused() {
        let scalar_head =
            "is not an aggregate; a scalar head in an aggregation slot runs only in SQL";
        for (dsl, stage, reason) in [
            (
                "* | stats lower(x)",
                "stats",
                format!("lower() {scalar_head}"),
            ),
            (
                "* | timechart lower(x)",
                "timechart",
                format!("lower() {scalar_head}"),
            ),
            (
                "* | stats coalesce(sum(x), 0)",
                "stats",
                format!("coalesce() {scalar_head}"),
            ),
            (
                "* | eventstats lower(x) as y",
                "eventstats",
                "window functions require the full dataset".to_owned(),
            ),
        ] {
            let query = crate::parser::parse(dsl).expect("dsl parses");
            match compile_stream_plan(&query.pipeline, &PinScope::unpinned(), None) {
                Err(StreamPlanError::UnsupportedStage {
                    stage: refused,
                    reason: why,
                }) => {
                    assert_eq!(refused, stage, "{dsl}");
                    assert_eq!(why, reason, "{dsl}");
                }
                other => panic!("{dsl}: must be refused as unstreamable: {other:?}"),
            }
        }
    }

    #[test]
    fn live_slot_heads_share_the_batch_name_and_arity_check() {
        for dsl in [
            "* | stats bogus(x)",
            "* | stats avg()",
            "* | timechart avg(x, y)",
        ] {
            let query = crate::parser::parse(dsl).expect("dsl parses");
            let batch = crate::emitter::validate_pipeline(&query.pipeline)
                .expect_err("batch refuses the head")
                .to_string();
            let live = compile_stream_plan(&query.pipeline, &PinScope::unpinned(), None)
                .expect_err("live refuses the head");
            assert_eq!(live, StreamPlanError::InvalidFunction(batch), "{dsl}");
        }
    }

    #[test]
    fn stats_count_field_ignores_nulls() {
        let pipeline = vec![span(PipeStage::Stats(StatsStage {
            aggregations: vec![AggExpr {
                function: "count".into(),
                args: vec![span(Expr::FieldRef("v".into()))],
                alias: None,
            }],
            group_by: vec![],
        }))];
        let plan = compile_stream_plan(&pipeline, &PinScope::unpinned(), None).unwrap();
        let StreamPlan::Aggregate {
            mut aggregation, ..
        } = plan
        else {
            panic!("expected Aggregate");
        };

        aggregation.feed_event(&event(&json!({"v": 1})), &ctx());
        aggregation.feed_event(&event(&json!({"v": null})), &ctx());
        aggregation.feed_event(&event(&json!({"other": 3})), &ctx());
        aggregation.feed_event(&event(&json!({"v": 4})), &ctx());

        let (_, rows) = aggregation.snapshot();
        assert_eq!(cell(&rows[0], "count_v"), 2);
    }

    #[test]
    fn stats_custom_alias() {
        let pipeline = vec![span(PipeStage::Stats(StatsStage {
            aggregations: vec![AggExpr {
                function: "count".into(),
                args: vec![],
                alias: Some("total".into()),
            }],
            group_by: vec![],
        }))];
        let plan = compile_stream_plan(&pipeline, &PinScope::unpinned(), None).unwrap();
        let StreamPlan::Aggregate {
            mut aggregation, ..
        } = plan
        else {
            panic!("expected Aggregate");
        };

        aggregation.feed_event(&event(&json!({"x": 1})), &ctx());
        let (columns, rows) = aggregation.snapshot();
        assert_eq!(columns, vec!["total"]);
        assert_eq!(cell(&rows[0], "total"), 1);
    }

    #[test]
    fn top_counts_most_frequent() {
        let pipeline = vec![span(PipeStage::Top(TopStage {
            count: 2,
            field: "host".into(),
            by: vec![],
        }))];
        let plan = compile_stream_plan(&pipeline, &PinScope::unpinned(), None).unwrap();
        let StreamPlan::Aggregate {
            mut aggregation, ..
        } = plan
        else {
            panic!("expected Aggregate");
        };

        for _ in 0..5 {
            aggregation.feed_event(&event(&json!({"host": "web-1"})), &ctx());
        }
        for _ in 0..3 {
            aggregation.feed_event(&event(&json!({"host": "web-2"})), &ctx());
        }
        aggregation.feed_event(&event(&json!({"host": "web-3"})), &ctx());

        let (columns, rows) = aggregation.snapshot();
        assert_eq!(columns, vec!["host", "count"]);
        assert_eq!(rows.len(), 2);
        assert_eq!(cell(&rows[0], "host"), "web-1");
        assert_eq!(cell(&rows[0], "count"), 5);
    }

    #[test]
    fn rare_counts_least_frequent() {
        let pipeline = vec![span(PipeStage::Rare(RareStage {
            count: 1,
            field: "host".into(),
            by: vec![],
        }))];
        let plan = compile_stream_plan(&pipeline, &PinScope::unpinned(), None).unwrap();
        let StreamPlan::Aggregate {
            mut aggregation, ..
        } = plan
        else {
            panic!("expected Aggregate");
        };

        for _ in 0..5 {
            aggregation.feed_event(&event(&json!({"host": "web-1"})), &ctx());
        }
        aggregation.feed_event(&event(&json!({"host": "web-2"})), &ctx());

        let (_, rows) = aggregation.snapshot();
        assert_eq!(rows.len(), 1);
        assert_eq!(cell(&rows[0], "host"), "web-2");
        assert_eq!(cell(&rows[0], "count"), 1);
    }

    #[test]
    fn stats_empty_snapshot_returns_empty() {
        let pipeline = vec![span(PipeStage::Stats(StatsStage {
            aggregations: vec![AggExpr {
                function: "count".into(),
                args: vec![],
                alias: None,
            }],
            group_by: vec!["host".into()],
        }))];
        let plan = compile_stream_plan(&pipeline, &PinScope::unpinned(), None).unwrap();
        let StreamPlan::Aggregate { aggregation, .. } = plan else {
            panic!("expected Aggregate");
        };

        let (_, rows) = aggregation.snapshot();
        assert!(rows.is_empty());
    }

    fn make_date_part_stage(unit: &str) -> Spanned<PipeStage> {
        span(PipeStage::Let(LetStage {
            assignments: vec![(
                "h".into(),
                span(Expr::FunctionCall {
                    name: "date_part".into(),
                    args: vec![
                        span(Expr::Literal(LiteralValue::String(unit.to_string()))),
                        span(Expr::FieldRef("timestamp".into())),
                    ],
                }),
            )],
            keyword: "let",
        }))
    }

    fn make_date_trunc_stage(unit: &str) -> Spanned<PipeStage> {
        span(PipeStage::Let(LetStage {
            assignments: vec![(
                "d".into(),
                span(Expr::FunctionCall {
                    name: "date_trunc".into(),
                    args: vec![
                        span(Expr::Literal(LiteralValue::String(unit.to_string()))),
                        span(Expr::FieldRef("timestamp".into())),
                    ],
                }),
            )],
            keyword: "let",
        }))
    }

    #[test]
    fn stream_date_part_accepts_allowlisted_units() {
        for unit in [
            "year", "month", "day", "hour", "minute", "second", "dow", "doy", "epoch",
        ] {
            let pipeline = vec![make_date_part_stage(unit)];
            assert!(
                compile_stream_plan(&pipeline, &PinScope::unpinned(), None).is_ok(),
                "date_part should accept unit {unit:?} in streaming path"
            );
        }
    }

    #[test]
    fn stream_date_trunc_accepts_allowlisted_units() {
        for unit in [
            "year", "quarter", "month", "week", "day", "hour", "minute", "second",
        ] {
            let pipeline = vec![make_date_trunc_stage(unit)];
            assert!(
                compile_stream_plan(&pipeline, &PinScope::unpinned(), None).is_ok(),
                "date_trunc should accept unit {unit:?} in streaming path"
            );
        }
    }

    #[test]
    fn stream_date_part_rejects_unknown_unit() {
        let pipeline = vec![make_date_part_stage("nanosecond")];
        let err = compile_stream_plan(&pipeline, &PinScope::unpinned(), None).unwrap_err();
        assert_eq!(
            err,
            StreamPlanError::InvalidFunction(
                "unsupported operation: date_part() unit \"nanosecond\" is not in the allowed \
                 set: year, quarter, month, week, day, hour, minute, second, dow, doy, epoch"
                    .to_string()
            )
        );
    }

    #[test]
    fn stream_date_trunc_rejects_dow() {
        // dow is in DATE_PART_UNITS but not in DATE_UNITS (date_trunc allowlist)
        let pipeline = vec![make_date_trunc_stage("dow")];
        let err = compile_stream_plan(&pipeline, &PinScope::unpinned(), None).unwrap_err();
        assert_eq!(
            err,
            StreamPlanError::InvalidFunction(
                "unsupported operation: date_trunc() unit \"dow\" is not in the allowed set: \
                 year, quarter, month, week, day, hour, minute, second"
                    .to_string()
            )
        );
    }

    #[test]
    fn stream_date_diff_rejects_non_literal_unit() {
        let pipeline = vec![span(PipeStage::Let(LetStage {
            assignments: vec![(
                "age".into(),
                span(Expr::FunctionCall {
                    name: "date_diff".into(),
                    args: vec![
                        span(Expr::FieldRef("unit_field".into())),
                        span(Expr::FieldRef("start".into())),
                        span(Expr::FieldRef("end".into())),
                    ],
                }),
            )],
            keyword: "let",
        }))];
        let err = compile_stream_plan(&pipeline, &PinScope::unpinned(), None).unwrap_err();
        assert_eq!(
            err,
            StreamPlanError::InvalidFunction(
                "unsupported operation: date_diff() argument 1 must be a string literal unit \
                 name, not an expression"
                    .to_string()
            )
        );
    }

    #[test]
    fn stream_where_date_part_rejects_unknown_unit() {
        let condition = span(Expr::Binary {
            lhs: Box::new(span(Expr::FunctionCall {
                name: "date_part".into(),
                args: vec![
                    span(Expr::Literal(LiteralValue::String("century".to_string()))),
                    span(Expr::FieldRef("timestamp".into())),
                ],
            })),
            op: BinaryOp::Gt,
            rhs: Box::new(span(Expr::Literal(LiteralValue::Int(0)))),
        });
        let pipeline = vec![span(PipeStage::Where(WhereStage { condition }))];
        let err = compile_stream_plan(&pipeline, &PinScope::unpinned(), None).unwrap_err();
        assert_eq!(
            err,
            StreamPlanError::InvalidFunction(
                "unsupported operation: date_part() unit \"century\" is not in the allowed \
                 set: year, quarter, month, week, day, hour, minute, second, dow, doy, epoch"
                    .to_string()
            )
        );
    }

    fn make_strftime_stage(fmt: &str) -> Spanned<PipeStage> {
        span(PipeStage::Let(LetStage {
            assignments: vec![(
                "s".into(),
                span(Expr::FunctionCall {
                    name: "strftime".into(),
                    args: vec![
                        span(Expr::FieldRef("timestamp".into())),
                        span(Expr::Literal(LiteralValue::String(fmt.to_string()))),
                    ],
                }),
            )],
            keyword: "let",
        }))
    }

    fn make_strptime_stage(fmt: &str) -> Spanned<PipeStage> {
        span(PipeStage::Let(LetStage {
            assignments: vec![(
                "t".into(),
                span(Expr::FunctionCall {
                    name: "strptime".into(),
                    args: vec![
                        span(Expr::FieldRef("message".into())),
                        span(Expr::Literal(LiteralValue::String(fmt.to_string()))),
                    ],
                }),
            )],
            keyword: "let",
        }))
    }

    #[test]
    fn stream_strftime_accepts_standard_format() {
        let pipeline = vec![make_strftime_stage("%Y-%m-%d %H:%M:%S")];
        assert!(compile_stream_plan(&pipeline, &PinScope::unpinned(), None).is_ok());
    }

    #[test]
    fn stream_strftime_rejects_invalid_format() {
        let pipeline = vec![make_strftime_stage("%Q")];
        let err = compile_stream_plan(&pipeline, &PinScope::unpinned(), None).unwrap_err();
        assert_eq!(
            err,
            StreamPlanError::InvalidFunction(
                "strftime(): invalid format string \"%Q\"".to_string()
            )
        );
    }

    #[test]
    fn stream_strptime_rejects_invalid_format() {
        let pipeline = vec![make_strptime_stage("%Q")];
        let err = compile_stream_plan(&pipeline, &PinScope::unpinned(), None).unwrap_err();
        assert_eq!(
            err,
            StreamPlanError::InvalidFunction(
                "strptime(): invalid format string \"%Q\"".to_string()
            )
        );
    }

    #[test]
    fn stream_where_strftime_rejects_invalid_format() {
        let condition = span(Expr::Binary {
            lhs: Box::new(span(Expr::FunctionCall {
                name: "strftime".into(),
                args: vec![
                    span(Expr::FieldRef("timestamp".into())),
                    span(Expr::Literal(LiteralValue::String("%Q".to_string()))),
                ],
            })),
            op: BinaryOp::Eq,
            rhs: Box::new(span(Expr::Literal(LiteralValue::String("x".to_string())))),
        });
        let pipeline = vec![span(PipeStage::Where(WhereStage { condition }))];
        let err = compile_stream_plan(&pipeline, &PinScope::unpinned(), None).unwrap_err();
        assert_eq!(
            err,
            StreamPlanError::InvalidFunction(
                "strftime(): invalid format string \"%Q\"".to_string()
            )
        );
    }

    fn aggregation_for(dsl: &str) -> CompiledAggregation {
        let pipeline = crate::parser::parse(dsl).expect("dsl parses").pipeline;
        let StreamPlan::Aggregate { aggregation, .. } =
            compile_stream_plan(&pipeline, &PinScope::unpinned(), None).expect("plan compiles")
        else {
            panic!("expected Aggregate for {dsl}");
        };
        aggregation
    }

    fn feed(aggregation: &mut CompiledAggregation, pairs: &Value) {
        aggregation.feed_event(&event(pairs), &ctx());
    }

    #[test]
    fn stats_marks_groups_cap_when_a_new_group_is_dropped() {
        let mut aggregation = aggregation_for("* | stats count() by host");
        for i in 0..MAX_GROUPS {
            feed(&mut aggregation, &json!({"host": format!("h{i}")}));
        }
        // A known group still counts once the map is full: nothing dropped.
        feed(&mut aggregation, &json!({"host": "h0"}));
        assert!(aggregation.capped().is_empty());

        feed(&mut aggregation, &json!({"host": "new"}));
        assert_eq!(aggregation.capped(), vec![AggregationCap::Groups]);
        assert_eq!(AggregationCap::Groups.limit(), 10_000);

        // Sticky: the dropped group never comes back, so later input
        // that drops nothing does not clear the report.
        feed(&mut aggregation, &json!({"host": "h1"}));
        assert_eq!(aggregation.capped(), vec![AggregationCap::Groups]);
        let (_, rows) = aggregation.snapshot();
        assert_eq!(rows.len(), MAX_GROUPS);
    }

    #[test]
    fn stats_does_not_mark_cap_at_exactly_max_groups() {
        let mut aggregation = aggregation_for("* | stats count() by host");
        for i in 0..MAX_GROUPS {
            feed(&mut aggregation, &json!({"host": format!("h{i}")}));
        }
        assert!(aggregation.capped().is_empty());
        let (_, rows) = aggregation.snapshot();
        assert_eq!(rows.len(), MAX_GROUPS);
    }

    #[test]
    fn timechart_marks_groups_cap() {
        let mut aggregation = aggregation_for("* | timechart span=1m count() by host");
        let first = "2026-08-24T11:00:10Z";
        let second = "2026-08-24T11:01:10Z";
        for i in 0..MAX_GROUPS {
            feed(
                &mut aggregation,
                &json!({"_time": first, "host": format!("h{i}")}),
            );
        }
        // The cap is per bucket: a new group in another bucket is kept.
        feed(&mut aggregation, &json!({"_time": second, "host": "new"}));
        assert!(aggregation.capped().is_empty());

        feed(&mut aggregation, &json!({"_time": first, "host": "new"}));
        assert_eq!(aggregation.capped(), vec![AggregationCap::Groups]);
    }

    #[test]
    fn dc_marks_distinct_cap_only_for_a_new_value() {
        for dsl in ["* | stats dc(v)", "* | stats values(v)"] {
            let mut aggregation = aggregation_for(dsl);
            for i in 0..MAX_DISTINCT {
                feed(&mut aggregation, &json!({"v": format!("v{i}")}));
            }
            // A value the full set already holds, a null and a missing
            // field drop nothing.
            feed(&mut aggregation, &json!({"v": "v0"}));
            feed(&mut aggregation, &json!({"v": null}));
            feed(&mut aggregation, &json!({"other": 1}));
            assert!(aggregation.capped().is_empty(), "{dsl}");

            feed(&mut aggregation, &json!({"v": "unseen"}));
            assert_eq!(
                aggregation.capped(),
                vec![AggregationCap::DistinctValues],
                "{dsl}"
            );
        }
        assert_eq!(AggregationCap::DistinctValues.limit(), 10_000);
    }

    #[test]
    fn median_marks_exact_cap() {
        for dsl in ["* | stats median(v)", "* | stats p95(v)"] {
            let mut aggregation = aggregation_for(dsl);
            for i in 0..MAX_EXACT_VALUES {
                feed(&mut aggregation, &json!({"v": i}));
            }
            // Exactly full, and an event with no numeric value: nothing
            // dropped.
            feed(&mut aggregation, &json!({"v": "text"}));
            feed(&mut aggregation, &json!({"other": 1}));
            assert!(aggregation.capped().is_empty(), "{dsl}");

            feed(&mut aggregation, &json!({"v": 7}));
            assert_eq!(
                aggregation.capped(),
                vec![AggregationCap::ExactValues],
                "{dsl}"
            );
        }
        assert_eq!(AggregationCap::ExactValues.limit(), 100_000);
    }

    #[test]
    fn capped_lists_every_cap_once_in_a_fixed_order() {
        let mut aggregation = aggregation_for("* | stats dc(v), median(n) by host");
        for i in 0..MAX_DISTINCT {
            feed(
                &mut aggregation,
                &json!({"host": "a", "v": format!("v{i}")}),
            );
        }
        for i in 0..MAX_EXACT_VALUES {
            feed(&mut aggregation, &json!({"host": "a", "n": i}));
        }
        for i in 1..MAX_GROUPS {
            feed(&mut aggregation, &json!({"host": format!("h{i}")}));
        }
        feed(
            &mut aggregation,
            &json!({"host": "a", "v": "unseen", "n": 1}),
        );
        feed(&mut aggregation, &json!({"host": "dropped"}));
        feed(&mut aggregation, &json!({"host": "dropped"}));
        assert_eq!(
            aggregation.capped(),
            vec![
                AggregationCap::Groups,
                AggregationCap::DistinctValues,
                AggregationCap::ExactValues
            ]
        );
    }

    #[test]
    fn top_and_rare_report_no_cap() {
        let mut aggregation = aggregation_for("* | top 5 host");
        for i in 0..=MAX_GROUPS {
            feed(&mut aggregation, &json!({"host": format!("h{i}")}));
        }
        assert!(aggregation.capped().is_empty());
    }

    fn stages_for(dsl: &str) -> Vec<CompiledStage> {
        let pipeline = crate::parser::parse(dsl).expect("dsl parses").pipeline;
        let StreamPlan::PassThrough(stages) =
            compile_stream_plan(&pipeline, &PinScope::unpinned(), None).expect("plan compiles")
        else {
            panic!("expected PassThrough for {dsl}");
        };
        stages
    }

    fn identity_inputs() -> Vec<Value> {
        vec![
            json!({"k": "a", "v": 1}),
            json!({"v": 2}),
            json!({"k": null, "v": 3}),
            json!({"k": "", "v": 4}),
            json!({"k": "null", "v": 5}),
            json!({"v": 6}),
        ]
    }

    /// `(key cell, count cell)` per snapshot row, sorted by the key's
    /// JSON text so the comparison does not depend on map order.
    fn key_counts(rows: &[Row], key: &str, count: &str) -> Vec<(Value, Value)> {
        let mut pairs: Vec<(Value, Value)> = rows
            .iter()
            .map(|row| {
                (
                    Value::from(row.get(key).cloned().expect("key cell present")),
                    cell(row, count),
                )
            })
            .collect();
        pairs.sort_by_key(|(k, _)| k.to_string());
        pairs
    }

    #[test]
    fn null_identity() {
        let want = vec![
            (json!(""), json!(1)),
            (json!("a"), json!(1)),
            (json!("null"), json!(1)),
            (Value::Null, json!(3)),
        ];
        for dsl in ["* | stats count() by k", "* | top 10 k", "* | rare 10 k"] {
            let mut aggregation = aggregation_for(dsl);
            for input in identity_inputs() {
                feed(&mut aggregation, &input);
            }
            let (_, rows) = aggregation.snapshot();
            assert_eq!(key_counts(&rows, "k", "count"), want, "{dsl}");
            let null_row = rows
                .iter()
                .find(|row| row.get("k") == Some(&EvalValue::Null))
                .unwrap_or_else(|| panic!("{dsl}: a null group row"));
            assert_eq!(null_row.get("k"), Some(&EvalValue::Null), "{dsl}");
        }

        let mut aggregation = aggregation_for("* | top 10 v by k");
        for input in identity_inputs() {
            feed(&mut aggregation, &input);
        }
        let (_, rows) = aggregation.snapshot();
        let null_group: Vec<&Row> = rows
            .iter()
            .filter(|row| row.get("k") == Some(&EvalValue::Null))
            .collect();
        assert_eq!(null_group.len(), 3, "{rows:?}");

        let mut aggregation = aggregation_for("* | timechart span=1h count() by k");
        for input in identity_inputs() {
            feed(&mut aggregation, &input);
        }
        let (_, rows) = aggregation.snapshot();
        assert_eq!(key_counts(&rows, "k", "count"), want);

        let mut stages = stages_for("* | dedup k");
        let results: Vec<StageResult> = identity_inputs()
            .iter()
            .map(|input| apply_stage(&mut stages[0], &mut event(input), &ctx()))
            .collect();
        assert_eq!(
            results,
            vec![
                StageResult::Pass,
                StageResult::Pass,
                StageResult::Filtered,
                StageResult::Pass,
                StageResult::Pass,
                StageResult::Filtered,
            ]
        );
    }

    #[test]
    fn a_frequency_value_that_is_absent_renders_null() {
        let mut aggregation = aggregation_for("* | top 1 k");
        feed(&mut aggregation, &json!({"v": 1}));
        feed(&mut aggregation, &json!({"k": null}));
        let (_, rows) = aggregation.snapshot();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get("k"), Some(&EvalValue::Null));
        assert_eq!(cell(&rows[0], "count"), 2);
    }

    #[test]
    fn sum_of_nothing_is_null_and_a_zero_sum_is_zero() {
        let mut aggregation =
            aggregation_for("* | stats sum(x) as s, avg(x) as a, min(x) as lo, max(x) as hi");
        feed(&mut aggregation, &json!({"y": 1}));
        feed(&mut aggregation, &json!({"x": null}));
        feed(&mut aggregation, &json!({"x": "text"}));
        let (_, rows) = aggregation.snapshot();
        assert_eq!(rows.len(), 1);
        for alias in ["s", "a", "lo", "hi"] {
            assert_eq!(rows[0].get(alias), Some(&EvalValue::Null), "{alias}");
        }

        let mut aggregation = aggregation_for("* | stats sum(x) as s");
        feed(&mut aggregation, &json!({"x": 2}));
        feed(&mut aggregation, &json!({"x": -2}));
        feed(&mut aggregation, &json!({"y": 1}));
        let (_, rows) = aggregation.snapshot();
        assert_eq!(rows[0].get("s"), Some(&EvalValue::Float(0.0)));
    }

    #[test]
    fn table_writes_a_null_cell_for_a_name_that_binds_nothing() {
        let mut stages = stages_for("* | table host, gone");
        let mut ev = event(&json!({"host": "web-1", "message": "hi"}));
        assert_eq!(
            apply_stage(&mut stages[0], &mut ev, &ctx()),
            StageResult::Pass
        );
        assert_eq!(ev.keys().collect::<Vec<_>>(), vec!["gone", "host"]);
        assert_eq!(ev.get("gone"), Some(&EvalValue::Null));
        assert_eq!(cell(&ev, "host"), "web-1");
    }

    #[test]
    fn rename_from_an_absent_source_writes_a_null_target() {
        let mut stages = stages_for("* | rename gone as alias");
        let mut ev = event(&json!({"host": "web-1"}));
        assert_eq!(
            apply_stage(&mut stages[0], &mut ev, &ctx()),
            StageResult::Pass
        );
        assert_eq!(ev.get("alias"), Some(&EvalValue::Null));
        assert_eq!(cell(&ev, "host"), "web-1");
    }

    /// A clock for a live run: each sample is one second after the last.
    /// A driver that samples at another point, or another number of
    /// times, writes other instants into `now()` and into a timechart's
    /// absent-`_time` bucket, so its output differs.
    struct SteppingClock(std::cell::Cell<i64>);

    impl SteppingClock {
        fn new() -> Self {
            Self(std::cell::Cell::new(0))
        }

        fn sample(&self) -> EvalContext {
            let n = self.0.get();
            self.0.set(n + 1);
            EvalContext::at(ctx().now_utc() + chrono::Duration::seconds(n))
        }

        fn snapshot(&self) -> SnapshotContext {
            SnapshotContext::new(self.sample())
        }
    }

    #[derive(Debug, PartialEq)]
    enum Frame {
        Row(Row),
        Snapshot(Trigger, Snapshot),
        Done,
        Failed(LiveError),
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Trigger {
        Threshold,
        Timer,
    }

    enum Step {
        Batch(Vec<serde_json::Map<String, Value>>),
        Tick,
    }

    /// The `i`th event of the corpus. Every ninth has no `_time`, so a
    /// timechart buckets it at the instant it was sampled.
    fn corpus_event(i: usize) -> serde_json::Map<String, Value> {
        let verb = if i.is_multiple_of(5) { "timeout" } else { "ok" };
        let host = if i.is_multiple_of(11) {
            "db-1".to_string()
        } else {
            format!("web-{}", i % 7)
        };
        let latency = (i * 37) % 500;
        let level = ["info", "warn", "error", "debug"][i % 4];
        let mut event = json!({
            "host": host,
            "level": level,
            "code": (i * 7) % 13,
            "latency": latency,
            "message": format!("{verb} request {i} took {latency}ms"),
        });
        if !i.is_multiple_of(9) {
            event["_time"] = json!(format!("2026-08-24T11:{:02}:{:02}Z", (i / 60) % 60, i % 60));
        }
        event.as_object().cloned().expect("an object")
    }

    /// Bus batches of uneven sizes, with the timer firing between some.
    /// The batches of 150, 260 and 120 each cross the snapshot threshold
    /// on their own, so a split one crosses it inside the batch.
    fn corpus() -> Vec<Step> {
        let mut next = 0;
        let mut batch = |len: usize| {
            let events = (next..next + len).map(corpus_event).collect();
            next += len;
            Step::Batch(events)
        };
        vec![
            batch(5),
            Step::Tick,
            batch(150),
            batch(1),
            Step::Tick,
            Step::Tick,
            batch(37),
            batch(260),
            Step::Tick,
            batch(0),
            batch(2),
            batch(99),
            batch(120),
            Step::Tick,
            batch(13),
            Step::Tick,
        ]
    }

    fn compile_live(dsl: &str, stop: &Stop) -> (crate::filter::CompiledFilter, StreamPlan) {
        let query = crate::parser::parse(dsl).expect("dsl parses");
        let mut ledger = test_ledger().with_stop(stop.clone());
        let filter = crate::filter::CompiledFilter::compile_with(
            &query.search,
            &crate::schema::FieldTypes::new(),
            &mut ledger,
        )
        .expect("filter compiles");
        let plan =
            compile_stream_plan_with(&query.pipeline, &PinScope::unpinned(), None, &mut ledger)
                .expect("plan compiles");
        (filter, plan)
    }

    /// The SSE handler's loop before live runs (trawl-server
    /// `stream_query`): one instant per event, sampled at the top of the
    /// loop; a pass-through stream ends at a `limit`'s done and drops the
    /// rest of its batch; an aggregate stream reads its threshold of 100
    /// once per bus batch, after the whole batch, and its timer fires only
    /// between batches and only when an event fed it since the last
    /// snapshot.
    fn handler_frames(dsl: &str, steps: &[Step], clock: &SteppingClock) -> Vec<Frame> {
        let (filter, plan) = compile_live(dsl, &Stop::never());
        let mut frames = Vec::new();
        match plan {
            StreamPlan::PassThrough(mut stages) => {
                for step in steps {
                    let Step::Batch(events) = step else {
                        continue;
                    };
                    for event in events {
                        let ctx = clock.sample();
                        match accept_event(&filter, &mut stages, event, &ctx) {
                            Ok(LiveOutcome::Emit(row)) => frames.push(Frame::Row(row)),
                            Ok(LiveOutcome::Filtered) => {}
                            Ok(LiveOutcome::Done) => {
                                frames.push(Frame::Done);
                                return frames;
                            }
                            Err(error) => {
                                frames.push(Frame::Failed(error.into()));
                                return frames;
                            }
                        }
                    }
                }
            }
            StreamPlan::Aggregate {
                mut pre_stages,
                mut aggregation,
                mut post_stages,
            } => {
                let mut events_since_snapshot: u64 = 0;
                for step in steps {
                    let trigger = match step {
                        Step::Batch(events) => {
                            for event in events {
                                let ctx = clock.sample();
                                match accept_event_into_aggregate(
                                    &filter,
                                    &mut pre_stages,
                                    &mut aggregation,
                                    event,
                                    &ctx,
                                ) {
                                    Ok(true) => events_since_snapshot += 1,
                                    Ok(false) => {}
                                    Err(error) => {
                                        frames.push(Frame::Failed(error.into()));
                                        return frames;
                                    }
                                }
                            }
                            if events_since_snapshot < 100 {
                                continue;
                            }
                            Trigger::Threshold
                        }
                        Step::Tick => {
                            if events_since_snapshot == 0 {
                                continue;
                            }
                            Trigger::Timer
                        }
                    };
                    match emit_snapshot(&aggregation, &mut post_stages, &clock.snapshot()) {
                        Ok((columns, rows)) => frames.push(Frame::Snapshot(
                            trigger,
                            Snapshot {
                                columns,
                                rows,
                                capped: aggregation.capped(),
                            },
                        )),
                        Err(error) => {
                            frames.push(Frame::Failed(error.into()));
                            return frames;
                        }
                    }
                    events_since_snapshot = 0;
                }
            }
        }
        frames
    }

    /// The same subscription through one [`LiveRun`], each bus batch split
    /// into chunks of `chunk` events (the whole batch for `None`) and
    /// closed with [`LiveRun::end_of_batch`], the timer's snapshot between
    /// batches.
    fn run_frames(
        dsl: &str,
        steps: &[Step],
        chunk: Option<usize>,
        clock: &SteppingClock,
    ) -> Vec<Frame> {
        let stop = Stop::new();
        let (filter, plan) = compile_live(dsl, &stop);
        let mut run = LiveRun::new(filter, plan, stop);
        let mut frames = Vec::new();
        for step in steps {
            let (trigger, snapshot) = match step {
                Step::Batch(events) => {
                    let size = chunk.unwrap_or(events.len()).max(1);
                    for piece in events.chunks(size) {
                        let out = run.accept_chunk(piece, || clock.sample());
                        frames.extend(out.rows.into_iter().map(Frame::Row));
                        match out.end {
                            None => {}
                            Some(LiveEnd::Done) => {
                                frames.push(Frame::Done);
                                return frames;
                            }
                            Some(LiveEnd::Failed(error)) => {
                                frames.push(Frame::Failed(error));
                                return frames;
                            }
                        }
                    }
                    (Trigger::Threshold, run.end_of_batch(|| clock.snapshot()))
                }
                Step::Tick => (Trigger::Timer, run.snapshot(|| clock.snapshot())),
            };
            match snapshot {
                Ok(Some(snapshot)) => frames.push(Frame::Snapshot(trigger, snapshot)),
                Ok(None) => {}
                Err(error) => {
                    frames.push(Frame::Failed(error));
                    return frames;
                }
            }
        }
        frames
    }

    /// A snapshot's rows in a fixed order. The aggregation keeps its
    /// groups in a hash map, so two runs list one state's rows in two
    /// orders, and the wire promises none.
    fn sorted_rows(mut frames: Vec<Frame>) -> Vec<Frame> {
        for frame in &mut frames {
            if let Frame::Snapshot(_, snapshot) = frame {
                snapshot.rows.sort_by_cached_key(|row| format!("{row:?}"));
            }
        }
        frames
    }

    #[test]
    fn chunking_preserves_output() {
        // Each query, and the least its handler output shows, so the
        // corpus is known to reach what the case is for: rows, threshold
        // snapshots, timer snapshots, and whether a limit ends it.
        let cases = [
            (
                r#"host=/^web-[0-5]$/ | where message matches "^(timeout|ok) request" | let t = now() | dedup host, code | limit 23"#,
                (23, 0, 0, true),
            ),
            (
                r#"* | extract "(?P<verb>timeout|ok) request (?P<n>[0-9]+)" | where verb == "timeout" | let t = now() | table host, n, verb, t"#,
                (100, 0, 0, false),
            ),
            (
                "* | stats count() as n, avg(latency) as lat, dc(code) as codes, first(message) as head, last(message) as tail by host",
                (0, 3, 2, false),
            ),
            (
                "* | dedup host, code | stats count() as n, last(message) as tail by level",
                (0, 0, 1, false),
            ),
            (
                "* | timechart span=1m count() as n, max(latency) as worst by level",
                (0, 3, 2, false),
            ),
            (
                r#"* | where level != "debug" | stats count() as n, avg(latency) as lat by host | where host matches "^web-[0-4]$" | let at = now()"#,
                (0, 3, 2, false),
            ),
        ];
        let steps = corpus();
        for (dsl, least) in cases {
            let handler = sorted_rows(handler_frames(dsl, &steps, &SteppingClock::new()));
            let count = |wanted: fn(&Frame) -> bool| handler.iter().filter(|f| wanted(f)).count();
            let shows = (
                count(|f| matches!(f, Frame::Row(_))),
                count(|f| matches!(f, Frame::Snapshot(Trigger::Threshold, _))),
                count(|f| matches!(f, Frame::Snapshot(Trigger::Timer, _))),
                handler.last() == Some(&Frame::Done),
            );
            assert!(
                shows.0 >= least.0
                    && shows.1 >= least.1
                    && shows.2 >= least.2
                    && shows.3 == least.3,
                "{dsl}: the handler shows {shows:?}, at least {least:?} expected"
            );
            for chunk in [Some(1), Some(7), Some(100), None] {
                let run = sorted_rows(run_frames(dsl, &steps, chunk, &SteppingClock::new()));
                assert!(
                    run == handler,
                    "{dsl}: chunk {chunk:?} differs from the handler's loop\n  run:     {run:?}\n  handler: {handler:?}"
                );
            }
        }
    }

    /// A live run is one value a driver moves into a blocking job and
    /// back.
    #[test]
    fn a_live_run_is_send() {
        fn send<T: Send>() {}
        send::<LiveRun>();
    }

    #[test]
    fn a_cancelled_run_evaluates_nothing_after_its_stop() {
        use crate::pattern::thread_regex_calls;

        // One regex call per event, in the search stage.
        let dsl = "message=/request/ | let t = now()";
        let events: Vec<_> = (0..12).map(corpus_event).collect();
        let k = 5;

        let stop = Stop::new();
        let (filter, plan) = compile_live(dsl, &stop);
        let mut run = LiveRun::new(filter, plan, stop.clone());
        let mut sampled = 0;
        let calls = thread_regex_calls();
        let out = run.accept_chunk(
            events.iter().enumerate().map(|(i, event)| {
                if i == k {
                    stop.request();
                }
                event
            }),
            || {
                sampled += 1;
                ctx()
            },
        );
        assert_eq!(out, ChunkOutput::failed(LiveError::Cancelled));
        assert_eq!(sampled, k, "events sampled");
        assert_eq!(thread_regex_calls() - calls, k, "regex calls");

        let calls = thread_regex_calls();
        let mut sampled = 0;
        let out = run.accept_chunk(&events, || {
            sampled += 1;
            ctx()
        });
        assert_eq!(out, ChunkOutput::failed(LiveError::Cancelled));
        assert_eq!((sampled, thread_regex_calls() - calls), (0, 0));
        assert_eq!(
            run.end_of_batch(|| SnapshotContext::new(ctx())),
            Err(LiveError::Cancelled)
        );
        assert_eq!(
            run.snapshot(|| SnapshotContext::new(ctx())),
            Err(LiveError::Cancelled)
        );

        // Requested inside the kth event, after its sample: its regex call
        // reads the stop, so k - 1 events were matched.
        let stop = Stop::new();
        let (filter, plan) = compile_live(dsl, &stop);
        let mut run = LiveRun::new(filter, plan, stop.clone());
        let mut sampled = 0;
        let calls = thread_regex_calls();
        let out = run.accept_chunk(&events, || {
            sampled += 1;
            if sampled == k {
                stop.request();
            }
            ctx()
        });
        assert_eq!(out, ChunkOutput::failed(LiveError::Cancelled));
        assert_eq!(sampled, k, "events sampled");
        assert_eq!(thread_regex_calls() - calls, k - 1, "regex calls");

        let stop = Stop::new();
        let (filter, plan) = compile_live(
            r#"* | stats count() as n by host | where host matches "^web""#,
            &stop,
        );
        let mut run = LiveRun::new(filter, plan, stop.clone());
        let out = run.accept_chunk(&events, ctx);
        assert_eq!(out, ChunkOutput::default());
        let calls = thread_regex_calls();
        let snapshot = run.snapshot(|| {
            stop.request();
            SnapshotContext::new(ctx())
        });
        assert_eq!(snapshot, Err(LiveError::Cancelled));
        assert_eq!(thread_regex_calls() - calls, 0, "regex calls");
    }

    /// The clock is sampled after the stop check, so a clock that requests
    /// the stop stands in for a request that lands while a regex search runs.
    #[test]
    fn a_stop_requested_inside_the_last_event_cancels_the_chunk() {
        let events: Vec<_> = (0..6).map(corpus_event).collect();
        // The query, and the sample whose clock requests the stop: the last
        // event's, or the one a `limit` ends the run at.
        let cases = [
            ("* | let t = now()", 6),
            ("* | limit 3", 4),
            ("* | stats count() as n by host", 6),
        ];
        for (dsl, at) in cases {
            let stop = Stop::new();
            let (filter, plan) = compile_live(dsl, &stop);
            let mut run = LiveRun::new(filter, plan, stop.clone());
            let mut sampled = 0;
            let out = run.accept_chunk(&events, || {
                sampled += 1;
                if sampled == at {
                    stop.request();
                }
                ctx()
            });
            assert_eq!(out, ChunkOutput::failed(LiveError::Cancelled), "{dsl}");
        }

        // A snapshot whose instant is sampled after the stop check, by the
        // timer and at the end of a batch over the threshold.
        let many: Vec<_> = (0..120).map(corpus_event).collect();
        for end_of_batch in [false, true] {
            let stop = Stop::new();
            let (filter, plan) = compile_live("* | stats count() as n by host", &stop);
            let mut run = LiveRun::new(filter, plan, stop.clone());
            assert_eq!(run.accept_chunk(&many, ctx), ChunkOutput::default());
            let at = || {
                stop.request();
                SnapshotContext::new(ctx())
            };
            let snapshot = if end_of_batch {
                run.end_of_batch(at)
            } else {
                run.snapshot(at)
            };
            assert_eq!(
                snapshot,
                Err(LiveError::Cancelled),
                "end of batch: {end_of_batch}"
            );
        }
    }
}

#[cfg(test)]
mod output_schema_tests {
    use super::*;
    use serde_json::json;

    /// The input every case starts from, each column carrying its own
    /// name as the payload.
    const INPUT: [&str; 4] = ["_time", "message", "latency", "User"];

    fn ctx() -> EvalContext {
        EvalContext::at(
            chrono::DateTime::parse_from_rfc3339("2026-08-24T12:00:00Z")
                .expect("literal is RFC 3339")
                .with_timezone(&chrono::Utc),
        )
    }

    fn plan(dsl: &str) -> StreamPlan {
        let query = crate::parser::parse(dsl).expect("the pipeline parses");
        compile_stream_plan(&query.pipeline, &PinScope::unpinned(), None)
            .expect("the pipeline compiles")
    }

    fn schema(dsl: &str) -> Vec<(String, Option<&'static str>)> {
        plan(dsl)
            .output_schema(
                INPUT
                    .iter()
                    .map(|name| OutputColumn::new(*name, Some(*name)))
                    .collect(),
            )
            .into_iter()
            .map(|column| (column.name, column.carries))
            .collect()
    }

    fn row_keys(dsl: &str) -> Vec<String> {
        let StreamPlan::PassThrough(mut stages) = plan(dsl) else {
            panic!("{dsl} must be a pass-through plan");
        };
        let mut row = crate::row::from_json(
            json!({
                "_time": "2026-08-24 11:00:00",
                "message": "k=v",
                "latency": 1.5,
                "User": "alice",
            })
            .as_object()
            .unwrap(),
        );
        for stage in &mut stages {
            assert_eq!(apply_stage(stage, &mut row, &ctx()), Ok(StageResult::Pass));
        }
        row.into_keys().collect()
    }

    fn named(columns: &[(&str, Option<&'static str>)]) -> Vec<(String, Option<&'static str>)> {
        columns
            .iter()
            .map(|(name, carries)| ((*name).to_owned(), *carries))
            .collect()
    }

    fn expected_keys(
        schema: &[(String, Option<&'static str>)],
        unproduced: &[&str],
        found: &[&str],
    ) -> Vec<String> {
        let mut keys: Vec<String> = schema
            .iter()
            .map(|(name, _)| name.clone())
            .filter(|name| !unproduced.contains(&name.as_str()))
            .chain(found.iter().map(|name| (*name).to_owned()))
            .collect();
        keys.sort();
        keys
    }

    #[test]
    fn selection_keeps_the_input_and_kv_adds_nothing_static() {
        let dsl = "* | extract kv | where k == \"v\" | limit 5 | dedup message";
        let walked = schema(dsl);
        assert_eq!(
            walked,
            named(&[
                ("_time", Some("_time")),
                ("message", Some("message")),
                ("latency", Some("latency")),
                ("User", Some("User")),
            ])
        );
        assert_eq!(row_keys(dsl), expected_keys(&walked, &[], &["k"]));
    }

    #[test]
    fn table_projects_in_its_order_binding_the_columns_own_spelling() {
        let dsl = "* | table LATENCY, user, gone, _time";
        let walked = schema(dsl);
        assert_eq!(
            walked,
            named(&[
                ("latency", Some("latency")),
                ("User", Some("User")),
                ("gone", None),
                ("_time", Some("_time")),
            ])
        );
        assert_eq!(row_keys(dsl), expected_keys(&walked, &[], &[]));
    }

    #[test]
    fn rename_and_drop_move_and_remove_what_they_bind_and_keep_a_null_target() {
        let dsl = "* | rename latency as l, User as message, nothing as n | drop _TIME";
        let walked = schema(dsl);
        assert_eq!(
            walked,
            named(&[
                ("l", Some("latency")),
                ("message", Some("User")),
                ("n", None),
            ])
        );
        assert_eq!(row_keys(dsl), expected_keys(&walked, &[], &[]));
    }

    #[test]
    fn let_carries_a_bare_reference_and_nothing_else() {
        let dsl = "* | let t = _time, user = latency * 2, m = missing, latency = message";
        let walked = schema(dsl);
        assert_eq!(
            walked,
            named(&[
                ("_time", Some("_time")),
                ("message", Some("message")),
                ("t", Some("_time")),
                ("user", None),
                ("m", None),
                ("latency", Some("message")),
            ])
        );
        assert_eq!(row_keys(dsl), expected_keys(&walked, &[], &[]));
    }

    #[test]
    fn a_regex_extract_writes_its_captures_on_every_row() {
        let dsl = r#"* | extract "(?P<user>\d+)(?P<code>x)" from message"#;
        let walked = schema(dsl);
        assert_eq!(
            walked,
            named(&[
                ("_time", Some("_time")),
                ("message", Some("message")),
                ("latency", Some("latency")),
                ("user", None),
                ("code", None),
            ])
        );
        assert_eq!(row_keys(dsl), expected_keys(&walked, &[], &[]));
    }

    #[test]
    fn an_aggregation_outputs_its_declared_columns_through_the_post_stages() {
        assert_eq!(
            schema(
                "* | where latency > 1 | stats count() as n, avg(latency) by host | rename n as c"
            ),
            named(&[("host", None), ("avg_latency", None), ("c", None)])
        );
        assert_eq!(
            schema("* | timechart span=1m count() by host"),
            named(&[("_time", None), ("host", None), ("count", None)])
        );
        assert_eq!(
            schema("* | top 3 latency by host | table count, latency"),
            named(&[("count", None), ("latency", None)])
        );
    }

    #[test]
    fn a_snapshot_names_the_columns_its_post_stages_output() {
        let StreamPlan::Aggregate {
            mut aggregation,
            mut post_stages,
            ..
        } = plan("* | stats count() as n by host | rename n as c | where c > 100")
        else {
            panic!("an aggregate plan");
        };
        let event = crate::row::from_json(json!({"host": "web-1"}).as_object().unwrap());
        aggregation.feed_event(&event, &ctx());
        let (columns, rows) =
            emit_snapshot(&aggregation, &mut post_stages, &SnapshotContext::new(ctx()))
                .expect("every pattern is prepared");
        assert_eq!(columns, vec!["host".to_owned(), "c".to_owned()]);
        assert!(rows.is_empty(), "{rows:?}");
    }
}
