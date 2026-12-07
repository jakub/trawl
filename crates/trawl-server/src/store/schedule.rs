// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Postgres-backed storage for scheduled queries and report runs.
//!
//! Concurrency rests on the database, not on a process-wide lock. ONE lock
//! order runs through all of it, `saved_queries` -> `schedules` ->
//! `report_runs`, and a path that does not need a level skips it rather
//! than reordering around it: [`ScheduleStore::claim_due_run`] and
//! [`ScheduleStore::claim_manual_run`] take all three,
//! [`super::SavedQueryStore::delete`] takes all three because its cascade
//! reaches every one of them, [`ScheduleStore::delete_schedule`] and
//! [`ScheduleStore::finish_run`] start at `schedules` and never touch
//! `saved_queries`. A path that took the run rows before the schedule would
//! deadlock against any of the others.
//!
//! Level 1 is not optional for anything that writes a run. Inserting a
//! `report_runs` row checks its `saved_query_id` foreign key, and postgres
//! takes FOR KEY SHARE on the saved query to do it — a lock the insert
//! never spells out. A claim holding only the schedule row would therefore
//! be at level 2 waiting for level 1, and a `set_schedule_checked` walking
//! 1 then 2 beside it closes the cycle: postgres kills one of them with
//! 40P01. Taking the saved query explicitly, first, is what keeps that
//! implicit lock in order.
//!
//! - the no-concurrent-run guard is the partial unique index
//!   `report_runs_one_running`; every claim maps the named 23505 to its own
//!   already-running answer ([`DueClaim::AlreadyRunning`],
//!   [`ManualRunClaim::AlreadyRunning`], [`RunClaim::AlreadyRunning`]);
//! - every claim spends one run of the schedule's budget (`runs_claimed`,
//!   capped by `max_runs`) in the transaction that inserts its run, under
//!   `FOR UPDATE` on the schedule row, manual runs included
//!   ([`ScheduleStore::claim_manual_run`]); a refusal or failed insert
//!   after the spend rolls it back;
//! - deletions lock the parent row then every `report_runs` row (`FOR
//!   UPDATE`, no `result_path` filter) before collecting parquet paths, so a
//!   concurrent `finish_run` either lands its path before the lock or blocks
//!   until the cascade removes its row — never orphaning the file;
//! - [`ScheduleStore::finish_run`] reports whether it updated a row so a run
//!   cascade-deleted mid-flight can have its freshly-written file removed. A
//!   successful completion also advances the schedule's `since_last`
//!   watermark, and a successful manual run moves an overdue fire cursor,
//!   in that same transaction. It takes the schedule lock FIRST for them —
//!   same order as the claim and the delete, so the three can never
//!   deadlock against each other.
//!
//! Run order has one clock. Every claim stamps `report_runs.started_at`
//! from the application clock, read after its locks are held, never from
//! the database's `now()`. `run=latest`, run history and count-based
//! retention sort by that column, and a remote Postgres with a skewed clock
//! would otherwise order manual runs against scheduled ones wrongly.
//! Age-based retention compares it against the same application clock.
//!
//! The scheduler's reads and both run claims wait a bounded time
//! (ADR-0018, amended 2026-11-11). [`ScheduleStore::list_due_schedule_page`],
//! [`ScheduleStore::claim_due_run`] and [`ScheduleStore::claim_manual_run`]
//! each stamp one deadline, [`CLAIM_WAIT`] out, at entry, and run in a
//! [`WriteTx`] under it: the connection, the `BEGIN`, every statement (each
//! one its own [`WriteTx::run`], so each refreshes `statement_timeout` from
//! what remains), a claim's window resolution and the rollback all end
//! there, as [`StoreError::WaitExpired`], with nothing written. A `COMMIT`
//! already sent is awaited past it, never cut. The lock order above is the
//! same statement for statement; only the waits are bounded.

use std::collections::HashSet;
use std::time::Duration;

use chrono::{DateTime, Utc};
use sqlx::postgres::PgRow;
use sqlx::{AssertSqlSafe, PgPool, Row as _};

use super::error::{PgViolation, StoreError, WindowWriteError, classify_violation};
use super::history::{bind_u64, bind_usize};
use super::investigations::{LockWait, WriteTx};
use super::status::{RunOrigin, RunStatus, decode_origin, decode_status};
use crate::deadline::{Deadline, Expired};
use crate::pool::RunLease;
use crate::report_window::{
    Due, ManualPlan, MaterializeError, PlanError, PlanInput, ReportWindow, ScheduleWindow,
    WindowKind, WindowPolicyError, check_window_compatibility, fire_boundaries, materialize_window,
    off_reactor, plan_due_run, plan_manual_run, truncate_to_micros, validate_window_compatibility,
};

const MIN_INTERVAL_SECS: u64 = 60;

/// The longest duration the schedule grammar accepts: ten years.
///
/// Every duration here becomes date arithmetic somewhere, and `10000000w`
/// is a typo, never an intent. One cap up front gives all of them a domain.
pub const MAX_DURATION_SECS: u64 = 315_360_000;

/// A schedule attached to a saved query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schedule {
    pub id: i64,
    pub saved_query_id: i64,
    pub key_id: i64,
    pub interval_secs: u64,
    pub max_runs: Option<u64>,
    pub runs_claimed: u64,
    pub enabled: bool,
    pub window: Option<ScheduleWindow>,
    pub lag_secs: u64,
    /// The `since_last` watermark: the end of the newest window a
    /// successful run covered. `None` until the first one lands.
    pub covered_through: Option<DateTime<Utc>>,
    /// The planned next fire instant. The scheduler fires on this rather
    /// than on `last_run + interval`, so fire-time drift never accumulates.
    pub next_fire_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// How long a run's claim, or one page of the due listing, may wait on the
/// database (ADR-0018); a `COMMIT` already sent is awaited past it. A manual
/// run's estimated end, from which a refused press derives its advisory
/// `Retry-After`, is this plus the query timeout.
pub const CLAIM_WAIT: Duration = Duration::from_secs(5);

pub const DUE_SCHEDULE_PAGE: usize = 64;

/// The first page of the due listing: `$1` is `now`, `$2` the page size.
/// Its predicate is `schedules_due_idx`'s, so the planner reads that index
/// in `(next_fire_at, id)` order and never sorts.
/// `due_listing_uses_ordered_seek` pins the plan.
pub const DUE_FIRST_PAGE: &str = "SELECT id, key_id, next_fire_at
     FROM schedules
     WHERE enabled
       AND (max_runs IS NULL OR runs_claimed < max_runs)
       AND next_fire_at <= $1
     ORDER BY next_fire_at, id
     LIMIT $2";

/// A resumed page of the due listing: [`DUE_FIRST_PAGE`] that starts
/// strictly after `($2, $3)`, the `(next_fire_at, id)` of the previous
/// page's last row; `$4` is the page size. The row comparison is the
/// index seek.
pub const DUE_RESUMED_PAGE: &str = "SELECT id, key_id, next_fire_at
     FROM schedules
     WHERE enabled
       AND (max_runs IS NULL OR runs_claimed < max_runs)
       AND next_fire_at <= $1
       AND (next_fire_at, id) > ($2, $3)
     ORDER BY next_fire_at, id
     LIMIT $4";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DueSchedule {
    pub id: i64,
    pub key_id: i64,
    pub next_fire_at: DateTime<Utc>,
}

impl Schedule {
    pub fn exhausted(&self) -> bool {
        self.max_runs.is_some_and(|max| self.runs_claimed >= max)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportRun {
    pub id: i64,
    pub schedule_id: i64,
    pub saved_query_id: i64,
    pub query: String,
    pub status: RunStatus,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub duration_ms: Option<u64>,
    pub row_count: Option<usize>,
    pub error_message: Option<String>,
    /// Filesystem path to the parquet result file (relative to data dir).
    pub result_path: Option<String>,
    /// Inclusive lower bound of the window this run covered; `None` for a
    /// run whose query owned its own time clause (ADR-0018 ruling 11).
    pub window_start: Option<DateTime<Utc>>,
    /// Exclusive upper bound of the covered window.
    pub window_end: Option<DateTime<Utc>>,
    /// Whether the covered window was clamped forward past an uncovered
    /// catch-up gap. `None` (not `Some(false)`) for a run with no window:
    /// `Some(false)` is the positive claim that the window is complete.
    pub window_truncated: Option<bool>,
    /// The mode the run was CLAIMED under. Read instead of the schedule's
    /// current mode wherever finishing the run has to know, so an edit
    /// racing the run cannot change what the run means.
    pub window_kind: Option<WindowKind>,
    /// Whether the scheduler or an operator started this run. `None` only
    /// for a run claimed before origins were recorded.
    pub origin: Option<RunOrigin>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunClaim {
    Started(i64),
    AlreadyRunning,
    MaxRunsReached,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManualRunClaim {
    Started(ClaimedManualRun),
    NoSchedule,
    AlreadyRunning,
    MaxRunsReached,
    /// A `since_last` window ending now would read nothing the watermark
    /// does not already cover.
    EmptyWindow {
        /// Where coverage stands: the schedule's watermark.
        covered_through: DateTime<Utc>,
        /// Where the refused window would have ended: `t - lag`.
        window_end: DateTime<Utc>,
    },
}

/// The text comes from the saved-query row the claim locked, never from a
/// snapshot the handler read a moment earlier, for the reason
/// [`ClaimedRun`] gives: what a run executes and what `report_runs.query`
/// stores are one string, and reading it outside the lock lets an edit land
/// in between.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedManualRun {
    pub run_id: i64,
    pub schedule_id: i64,
    /// The resolved DSL: the saved text with the claimed window spliced
    /// on, or the saved text verbatim in query mode. Executed and stored.
    pub query: String,
    pub query_name: String,
    pub window: Option<ReportWindow>,
    /// The instant `t` the claim planned from, which is also the row's
    /// `started_at`.
    pub claimed_at: DateTime<Utc>,
}

/// Only [`DueClaim::Started`] carries work. Everything else is a reason the
/// tick moves on, and each one differs in what it left behind: `Advanced`
/// moved the fire cursor over coverage that already exists, while
/// `AlreadyRunning` and `MaxRunsReached` deliberately leave the cursor
/// where it was, so the boundary they refused is claimed again on the next
/// poll once the run finishes or the cap is raised.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DueClaim {
    /// The fire cursor is in the future, or the schedule is disabled or
    /// gone. Nothing was written.
    NotDue,
    /// The cursor moved past a window already covered by the watermark; no
    /// run was claimed (ADR-0018 [`Due::Advance`]).
    Advanced,
    Started(ClaimedRun),
    AlreadyRunning,
    MaxRunsReached,
}

/// `resolved_query` is what the run executes AND what `report_runs.query`
/// stores. The saved text is read inside the claim transaction, under the
/// saved-query row lock, and a window is spliced onto it there (ADR-0018
/// ruling 11). The tick's listing carries no query text, so there is no
/// other copy to execute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedRun {
    pub run_id: i64,
    pub saved_query_id: i64,
    pub query_name: String,
    /// The resolved DSL: the saved text with `earliest=`/`latest=` spliced
    /// on, or the saved text verbatim in query mode.
    pub resolved_query: String,
    pub window: Option<ReportWindow>,
}

/// Why a due-run or manual-run claim failed. Every one of them leaves the
/// fire cursor alone.
///
/// It is deliberately NOT a [`StoreError`] variant. `ServerError` already
/// wraps the `Plan`, `Policy` and `Materialize` errors directly, with a
/// considered wire treatment for each. Re-wrapping them in `StoreError`
/// would give each leaf a second, differently-mapped route to the same wire.
#[derive(Debug, thiserror::Error)]
pub enum DueClaimError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Plan(#[from] PlanError),
    #[error(transparent)]
    Policy(#[from] WindowPolicyError),
    #[error(transparent)]
    Materialize(#[from] MaterializeError),
}

impl From<sqlx::Error> for DueClaimError {
    fn from(e: sqlx::Error) -> Self {
        Self::Store(StoreError::from(e))
    }
}

impl DueClaimError {
    /// A closed-set class label for log events, for the same reason
    /// [`StoreError::class`] has one: a window failure's Display can quote
    /// the saved DSL and the parser's message, and a scheduler event lands
    /// in the retained `service=trawld` corpus.
    pub fn class(&self) -> &'static str {
        match self {
            Self::Store(e) => e.class(),
            Self::Plan(_) => "window_plan",
            Self::Policy(_) => "window_policy",
            Self::Materialize(_) => "window_materialize",
        }
    }
}

/// Outcome of [`ScheduleStore::finish_run`], naming the file-cleanup obligation
/// the caller inherits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishOutcome {
    /// The run row was updated; any result file it points at must be kept.
    Persisted,
    /// Zero rows updated — the run was cascade-deleted mid-flight (its saved
    /// query or schedule is gone); the caller must remove any result file it
    /// just wrote.
    RunDeleted,
}

/// Outcome of [`ScheduleStore::fail_run_if_running`]'s guarded flip. Note the
/// file-cleanup obligation is *inverted* relative to [`FinishOutcome`]: here the
/// successful flip (`FlippedToError`) is the one that orphans a file, because it
/// means the earlier success never committed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlipOutcome {
    /// A still-`running` row was flipped to `error`: the earlier success never
    /// committed, so any parquet the caller wrote is orphaned and should be
    /// removed.
    FlippedToError,
    /// No `running` row matched — either the ambiguous success actually
    /// committed (its result must be preserved) or the run was cascade-deleted.
    /// Either way, leave the file alone.
    NotRunning,
}

/// Parse a duration string (same syntax as the DSL `last=` filter) into
/// seconds, with no lower bound: a report window's `lag` is a
/// straggler allowance and zero is its default, while a schedule interval
/// has a floor and goes through [`parse_interval`] instead.
pub fn parse_duration_secs(s: &str) -> Result<u64, StoreError> {
    let s = s.trim();
    // char_indices, not byte split_at: a multi-byte trailing char would put
    // `s.len() - 1` inside a UTF-8 sequence and panic on user-supplied input.
    let Some((unit_idx, unit)) = s.char_indices().last() else {
        return Err(StoreError::InvalidInterval {
            input: s.to_string(),
        });
    };
    let digits = &s[..unit_idx];
    let value: u64 = digits.parse().map_err(|_| StoreError::InvalidInterval {
        input: s.to_string(),
    })?;

    // Checked: `999999999999w` is client input, and a wrapping multiply
    // would turn a nonsense duration into a plausible small one.
    let scale = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        'd' => 86400,
        'w' => 604_800,
        _ => {
            return Err(StoreError::InvalidInterval {
                input: s.to_string(),
            });
        }
    };
    let secs = value
        .checked_mul(scale)
        .ok_or(StoreError::InvalidInterval {
            input: s.to_string(),
        })?;
    if secs > MAX_DURATION_SECS {
        return Err(StoreError::DurationTooLong { secs });
    }
    Ok(secs)
}

pub fn parse_interval(s: &str) -> Result<u64, StoreError> {
    let secs = parse_duration_secs(s)?;
    if secs < MIN_INTERVAL_SECS {
        return Err(StoreError::IntervalTooShort { secs });
    }
    Ok(secs)
}

fn ensure_min_interval(secs: u64) -> Result<(), StoreError> {
    if secs < MIN_INTERVAL_SECS {
        return Err(StoreError::IntervalTooShort { secs });
    }
    Ok(())
}

fn ensure_lag_has_window(window: Option<ScheduleWindow>, lag_secs: u64) -> Result<(), StoreError> {
    if window.is_none() && lag_secs > 0 {
        return Err(StoreError::LagWithoutWindow { lag_secs });
    }
    Ok(())
}

/// The instant a `since_last` schedule starts owing coverage from.
///
/// Writing the first window's lower bound (ruling 14) down as the watermark
/// at creation makes the owed interval durable BEFORE any run exists: if
/// the first run FAILS, an unset watermark sends the planner back to the
/// same ruling-14 fallback, so the failed interval is dropped with nothing
/// recording the loss.
fn seed_covered_through(
    next_fire_at: DateTime<Utc>,
    interval_secs: u64,
    lag_secs: u64,
) -> Result<DateTime<Utc>, StoreError> {
    let owed = interval_secs
        .checked_add(lag_secs)
        .and_then(|secs| i64::try_from(secs).ok())
        .and_then(chrono::TimeDelta::try_seconds)
        .and_then(|delta| next_fire_at.checked_sub_signed(delta));
    owed.ok_or(StoreError::DurationTooLong {
        secs: interval_secs.saturating_add(lag_secs),
    })
}

pub fn format_interval(secs: u64) -> String {
    // Zero first: every modulus divides it, so the ladder below would render
    // "0w" and a `lag = 0` would read back as a week.
    if secs == 0 {
        "0s".to_owned()
    } else if secs.is_multiple_of(604_800) {
        format!("{}w", secs / 604_800)
    } else if secs.is_multiple_of(86400) {
        format!("{}d", secs / 86400)
    } else if secs.is_multiple_of(3600) {
        format!("{}h", secs / 3600)
    } else if secs.is_multiple_of(60) {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

pub(crate) fn row_to_schedule_at(row: &PgRow, prefix: &str) -> Result<Schedule, sqlx::Error> {
    let col = |name: &str| format!("{prefix}{name}");
    // `schedules_runs_claimed_nonneg` makes a negative count impossible to
    // store. Reading one as 0 would hand a spent schedule a fresh budget, so
    // a row written past the constraint fails to decode instead.
    let runs_claimed: i64 = row.try_get(col("runs_claimed").as_str())?;
    let runs_claimed = u64::try_from(runs_claimed).map_err(|_| {
        sqlx::Error::Decode(format!("schedule runs_claimed={runs_claimed} is negative").into())
    })?;
    Ok(Schedule {
        id: row.try_get(col("id").as_str())?,
        saved_query_id: row.try_get(col("saved_query_id").as_str())?,
        key_id: row.try_get(col("key_id").as_str())?,
        interval_secs: u64::try_from(row.try_get::<i64, _>(col("interval_secs").as_str())?)
            .unwrap_or_default(),
        max_runs: row
            .try_get::<Option<i64>, _>(col("max_runs").as_str())?
            .map(|v| u64::try_from(v).unwrap_or_default()),
        runs_claimed,
        enabled: row.try_get(col("enabled").as_str())?,
        window: decode_window(row, prefix)?,
        lag_secs: u64::try_from(row.try_get::<i64, _>(col("lag_secs").as_str())?)
            .unwrap_or_default(),
        covered_through: row.try_get(col("covered_through").as_str())?,
        next_fire_at: row.try_get(col("next_fire_at").as_str())?,
        created_at: row.try_get(col("created_at").as_str())?,
        updated_at: row.try_get(col("updated_at").as_str())?,
    })
}

/// Decode the `window_kind`/`window_secs` pair into a [`ScheduleWindow`].
///
/// The pairing is enforced by `schedules_window_shape`, so an unpaired or
/// unknown value here means the row was written past the constraint (a
/// hand-edit, a future kind this binary predates). That is a decode failure,
/// not a `None` window: silently reading it as "no window" would make the
/// scheduler use query-text timing and execute the DSL verbatim.
pub(crate) fn decode_window(
    row: &PgRow,
    prefix: &str,
) -> Result<Option<ScheduleWindow>, sqlx::Error> {
    let kind: Option<String> = row.try_get(format!("{prefix}window_kind").as_str())?;
    let secs: Option<i64> = row.try_get(format!("{prefix}window_secs").as_str())?;
    let decode_err = |msg: String| sqlx::Error::Decode(msg.into());
    match (kind.as_deref().map(WindowKind::parse), secs) {
        (None, None) => Ok(None),
        (Some(Some(WindowKind::SinceLast)), None) => Ok(Some(ScheduleWindow::SinceLast)),
        (Some(Some(WindowKind::Fixed)), Some(secs)) => Ok(Some(ScheduleWindow::Fixed {
            secs: u64::try_from(secs).unwrap_or_default(),
        })),
        _ => Err(decode_err(format!(
            "schedule window_kind={kind:?} with window_secs={secs:?} is not a valid window"
        ))),
    }
}

/// Decode a run's claim-time `window_kind`.
///
/// Absent is a run with no window. Present but unreadable means the row was
/// written past the `report_runs_window_kind` CHECK, and reading it as
/// "no window" would silently drop a watermark advance, so it fails instead.
fn decode_run_window_kind(row: &PgRow, prefix: &str) -> Result<Option<WindowKind>, sqlx::Error> {
    let kind: Option<String> = row.try_get(format!("{prefix}window_kind").as_str())?;
    match kind {
        None => Ok(None),
        Some(kind) => WindowKind::parse(&kind).map(Some).ok_or_else(|| {
            sqlx::Error::Decode(
                format!("report run window_kind={kind:?} is not a window mode").into(),
            )
        }),
    }
}

pub(crate) fn row_to_report_run_at(row: &PgRow, prefix: &str) -> Result<ReportRun, sqlx::Error> {
    let col = |name: &str| format!("{prefix}{name}");
    Ok(ReportRun {
        id: row.try_get(col("id").as_str())?,
        schedule_id: row.try_get(col("schedule_id").as_str())?,
        saved_query_id: row.try_get(col("saved_query_id").as_str())?,
        query: row.try_get(col("query").as_str())?,
        status: decode_status(row, col("status").as_str())?,
        started_at: row.try_get(col("started_at").as_str())?,
        finished_at: row.try_get(col("finished_at").as_str())?,
        duration_ms: row
            .try_get::<Option<i64>, _>(col("duration_ms").as_str())?
            .map(|v| u64::try_from(v).unwrap_or_default()),
        row_count: row
            .try_get::<Option<i64>, _>(col("row_count").as_str())?
            .map(|v| usize::try_from(v).unwrap_or_default()),
        error_message: row.try_get(col("error_message").as_str())?,
        result_path: row.try_get(col("result_path").as_str())?,
        window_start: row.try_get(col("window_start").as_str())?,
        window_end: row.try_get(col("window_end").as_str())?,
        window_truncated: row.try_get(col("window_truncated").as_str())?,
        window_kind: decode_run_window_kind(row, prefix)?,
        origin: decode_origin(row, col("origin").as_str())?,
    })
}

fn row_to_schedule(row: &PgRow) -> Result<Schedule, sqlx::Error> {
    row_to_schedule_at(row, "")
}

fn row_to_report_run(row: &PgRow) -> Result<ReportRun, sqlx::Error> {
    row_to_report_run_at(row, "")
}

/// SELECT fragment exposing the latest report run (aliased `r_*`) resolved by
/// [`LATEST_RUN_JOINS`]. Decode it with [`latest_run_from_row`]. Requires a
/// schedule aliased `s` and the lateral join `lr`.
pub(crate) const LATEST_RUN_COLS: &str = "lr.id             AS r_id,
     lr.schedule_id    AS r_schedule_id,
     lr.saved_query_id AS r_saved_query_id,
     lr.query          AS r_query,
     lr.status         AS r_status,
     lr.origin         AS r_origin,
     lr.started_at     AS r_started_at,
     lr.finished_at    AS r_finished_at,
     lr.duration_ms    AS r_duration_ms,
     lr.row_count      AS r_row_count,
     lr.error_message  AS r_error_message,
     lr.result_path    AS r_result_path,
     lr.window_start   AS r_window_start,
     lr.window_end     AS r_window_end,
     lr.window_truncated AS r_window_truncated,
     lr.window_kind    AS r_window_kind";

pub(crate) const LATEST_RUN_JOINS: &str = "LEFT JOIN LATERAL (
         SELECT * FROM report_runs r
         WHERE r.schedule_id = s.id
         ORDER BY r.started_at DESC, r.id DESC
         LIMIT 1
     ) lr ON TRUE";

pub(crate) fn latest_run_from_row(row: &PgRow) -> Result<Option<ReportRun>, sqlx::Error> {
    if row.try_get::<Option<i64>, _>("r_id")?.is_some() {
        Ok(Some(row_to_report_run_at(row, "r_")?))
    } else {
        Ok(None)
    }
}

const SCHEDULE_COLS: &str = "id, saved_query_id, key_id, interval_secs, max_runs, runs_claimed, \
     enabled, window_kind, window_secs, lag_secs, covered_through, next_fire_at, created_at, \
     updated_at";

const RUN_COLS: &str = "id, schedule_id, saved_query_id, query, status, origin, started_at, finished_at, \
     duration_ms, row_count, error_message, result_path, window_start, window_end, \
     window_truncated, window_kind";

#[derive(Debug, Clone)]
pub struct ScheduleStore {
    pool: PgPool,
}

impl ScheduleStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// `now` is the caller's instant and becomes the schedule's first
    /// `next_fire_at`, so a schedule created at T is due at T. It is
    /// deliberately not the database's `now()`: the scheduler samples one
    /// application instant per tick and compares fire cursors against it,
    /// and a test driving a fake clock has to be able to create a schedule
    /// that is due at its own instant.
    #[expect(
        clippy::too_many_arguments,
        reason = "the schedule's saved query, key, interval, run cap, window, lag and the clock's now"
    )]
    pub async fn create_schedule(
        &self,
        saved_query_id: i64,
        key_id: i64,
        interval_secs: u64,
        max_runs: Option<u64>,
        window: Option<ScheduleWindow>,
        lag_secs: u64,
        now: DateTime<Utc>,
    ) -> Result<Schedule, StoreError> {
        let mut conn = self.pool.acquire().await?;
        let schedule = create_schedule_in(
            &mut conn,
            saved_query_id,
            key_id,
            interval_secs,
            max_runs,
            true,
            window,
            lag_secs,
            now,
        )
        .await?;
        log_schedule_created(&schedule);
        Ok(schedule)
    }

    /// Update an existing schedule. Returns `NotFound` if not owned by `key_id`.
    #[expect(
        clippy::too_many_arguments,
        reason = "the schedule's id, key, interval, run cap, enabled flag, window, lag and the clock's now"
    )]
    pub async fn update_schedule(
        &self,
        id: i64,
        key_id: i64,
        interval_secs: u64,
        max_runs: Option<u64>,
        enabled: bool,
        window: Option<ScheduleWindow>,
        lag_secs: u64,
        now: DateTime<Utc>,
    ) -> Result<Schedule, StoreError> {
        let mut tx = self.pool.begin().await?;
        let schedule = match update_schedule_in(
            &mut tx,
            id,
            key_id,
            interval_secs,
            max_runs,
            enabled,
            window,
            lag_secs,
            now,
        )
        .await
        {
            Ok(schedule) => schedule,
            Err(e) => {
                tx.rollback().await?;
                return Err(e);
            }
        };
        tx.commit().await?;
        log_schedule_updated(&schedule);
        Ok(schedule)
    }

    /// Create or update the schedule of a saved query, with ADR-0018's
    /// window/query compatibility proved in the same transaction as the
    /// write (rulings 7 and 12).
    ///
    /// Locking the saved query FOR UPDATE and reading its text under that lock
    /// is what closes the interleaving with
    /// [`super::SavedQueryStore::update_checked`] — the other direction takes
    /// the same lock first, so one of the two waits and sees the other's
    /// committed text.
    #[expect(
        clippy::too_many_arguments,
        reason = "the schedule's saved query, key, interval, run cap, enabled flag, window, lag and the clock's now"
    )]
    pub async fn set_schedule_checked(
        &self,
        saved_query_id: i64,
        key_id: i64,
        interval_secs: u64,
        max_runs: Option<u64>,
        enabled: bool,
        window: Option<ScheduleWindow>,
        lag_secs: u64,
        now: DateTime<Utc>,
    ) -> Result<Schedule, WindowWriteError> {
        ensure_min_interval(interval_secs)?;
        ensure_lag_has_window(window, lag_secs)?;

        let mut tx = self.pool.begin().await?;

        let dsl: Option<String> = sqlx::query_scalar(
            "SELECT query FROM saved_queries WHERE id = $1 AND key_id = $2 FOR UPDATE",
        )
        .bind(saved_query_id)
        .bind(key_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(dsl) = dsl else {
            tx.rollback().await?;
            return Err(StoreError::NotFound {
                id: saved_query_id,
                resource: "saved query",
            }
            .into());
        };

        if let Err(e) = check_window_compatibility(window, &dsl).await {
            tx.rollback().await?;
            return Err(e.into());
        }

        // Which of the two writes to make. An unlocked read is enough: the
        // saved-query lock above serializes every writer of this pair, so
        // no schedule can appear or vanish between here and the write.
        let existing: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM schedules WHERE saved_query_id = $1 AND key_id = $2",
        )
        .bind(saved_query_id)
        .bind(key_id)
        .fetch_optional(&mut *tx)
        .await?;

        let written = match existing {
            Some(id) => {
                update_schedule_in(
                    &mut tx,
                    id,
                    key_id,
                    interval_secs,
                    max_runs,
                    enabled,
                    window,
                    lag_secs,
                    now,
                )
                .await
            }
            None => {
                create_schedule_in(
                    &mut tx,
                    saved_query_id,
                    key_id,
                    interval_secs,
                    max_runs,
                    enabled,
                    window,
                    lag_secs,
                    now,
                )
                .await
            }
        };
        let schedule = match written {
            Ok(schedule) => schedule,
            Err(e) => {
                tx.rollback().await?;
                return Err(e.into());
            }
        };

        tx.commit().await?;

        if existing.is_some() {
            log_schedule_updated(&schedule);
        } else {
            log_schedule_created(&schedule);
        }

        Ok(schedule)
    }

    /// Delete a schedule by its saved query id, collecting the parquet paths
    /// of its runs in the same transaction (cascade wipes the rows).
    ///
    /// Lock the schedule before its runs, as every claim does after locking
    /// the saved query, then every one of its `report_runs` (module docs).
    /// `FOR UPDATE` also blocks a concurrent run INSERT via its FK
    /// `FOR KEY SHARE`.
    pub async fn delete_schedule(
        &self,
        saved_query_id: i64,
        key_id: i64,
    ) -> Result<Vec<String>, StoreError> {
        let mut tx = self.pool.begin().await?;

        let schedule_id: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM schedules WHERE saved_query_id = $1 AND key_id = $2 FOR UPDATE",
        )
        .bind(saved_query_id)
        .bind(key_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(schedule_id) = schedule_id else {
            tx.rollback().await?;
            return Err(StoreError::NotFound {
                id: saved_query_id,
                resource: "schedule",
            });
        };

        let paths: Vec<String> = sqlx::query_scalar::<_, Option<String>>(
            "SELECT result_path FROM report_runs WHERE schedule_id = $1 FOR UPDATE",
        )
        .bind(schedule_id)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .flatten()
        .collect();

        sqlx::query("DELETE FROM schedules WHERE id = $1")
            .bind(schedule_id)
            .execute(&mut *tx)
            .await?;

        tx.commit().await?;

        tracing::info!(
            event_type = "schedule_deleted",
            saved_query_id,
            key_id,
            "Schedule deleted"
        );

        Ok(paths)
    }

    pub async fn get_schedule_for_saved_query(
        &self,
        saved_query_id: i64,
        key_id: i64,
    ) -> Result<Option<Schedule>, StoreError> {
        let row = sqlx::query(AssertSqlSafe(format!(
            "SELECT {SCHEDULE_COLS} FROM schedules WHERE saved_query_id = $1 AND key_id = $2"
        )))
        .bind(saved_query_id)
        .bind(key_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.as_ref().map(row_to_schedule).transpose()?)
    }

    pub async fn get_schedule_with_stats(
        &self,
        saved_query_id: i64,
        key_id: i64,
    ) -> Result<Option<(Schedule, Option<ReportRun>)>, StoreError> {
        let row = sqlx::query(AssertSqlSafe(format!(
            "SELECT {cols},
                    {LATEST_RUN_COLS}
             FROM schedules s
             {LATEST_RUN_JOINS}
             WHERE s.saved_query_id = $1 AND s.key_id = $2",
            cols = schedule_cols("s.")
        )))
        .bind(saved_query_id)
        .bind(key_id)
        .fetch_optional(&self.pool)
        .await?;

        let Some(row) = row else { return Ok(None) };
        let schedule = row_to_schedule(&row)?;
        let latest_run = latest_run_from_row(&row)?;
        Ok(Some((schedule, latest_run)))
    }

    /// One page of the schedules due at `now`, for the scheduler tick
    /// (ADR-0018). `after` is the `(next_fire_at, id)` of the
    /// last row of the previous page, and the page starts strictly after
    /// it.
    ///
    /// No query text: [`Self::claim_due_run`] reads every value a run depends
    /// on again under its row locks, the budget among them, so a cap
    /// lowered after this read still refuses the claim.
    pub async fn list_due_schedule_page(
        &self,
        now: DateTime<Utc>,
        after: Option<(DateTime<Utc>, i64)>,
        limit: usize,
    ) -> Result<Vec<DueSchedule>, StoreError> {
        let deadline = Deadline::after(CLAIM_WAIT);
        let limit = bind_usize(limit.min(DUE_SCHEDULE_PAGE));
        let mut tx = WriteTx::begin(&self.pool, LockWait::Until(deadline)).await?;
        let page = tx
            .run(async |c| {
                let page = match after {
                    None => sqlx::query(DUE_FIRST_PAGE).bind(now).bind(limit),
                    Some((after_fire, after_id)) => sqlx::query(DUE_RESUMED_PAGE)
                        .bind(now)
                        .bind(after_fire)
                        .bind(after_id)
                        .bind(limit),
                };
                page.fetch_all(c).await?.iter().map(decode_due).collect()
            })
            .await;
        match page {
            Ok(page) => {
                tx.rollback().await?;
                Ok(page)
            }
            Err(e) => Err(tx.end(e).await),
        }
    }

    pub async fn count_enabled_schedules(&self) -> Result<u64, StoreError> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM schedules WHERE enabled = TRUE")
            .fetch_one(&self.pool)
            .await?;
        Ok(u64::try_from(count).unwrap_or_default())
    }

    /// Claim a run with a caller-chosen query and window, in one
    /// transaction.
    ///
    /// No production path calls this. It is the seeding door for tests
    /// that need a run row with exact contents. It shares the claims' lock
    /// order, their budget spend and their insert, so a row it writes is
    /// shaped like theirs and counts like theirs.
    pub async fn claim_run(
        &self,
        schedule_id: i64,
        saved_query_id: i64,
        query: &str,
        window: Option<&ReportWindow>,
    ) -> Result<RunClaim, StoreError> {
        let mut tx = self.pool.begin().await?;

        // The run insert checks its saved-query foreign key. Take that lock
        // before the schedule lock to keep saved_queries -> schedules order.
        let saved: Option<i64> =
            sqlx::query_scalar("SELECT id FROM saved_queries WHERE id = $1 FOR UPDATE")
                .bind(saved_query_id)
                .fetch_optional(&mut *tx)
                .await?;
        if saved.is_none() {
            tx.rollback().await?;
            return Err(StoreError::NotFound {
                id: saved_query_id,
                resource: "saved query",
            });
        }

        // FOR UPDATE serializes concurrent claims on this schedule; a claim
        // that lost the race observes the winner's committed spend.
        let locked: Option<i64> =
            sqlx::query_scalar("SELECT id FROM schedules WHERE id = $1 FOR UPDATE")
                .bind(schedule_id)
                .fetch_optional(&mut *tx)
                .await?;
        if locked.is_none() {
            tx.rollback().await?;
            return Err(StoreError::NotFound {
                id: schedule_id,
                resource: "schedule",
            });
        }

        if !spend_run_budget(&mut tx, schedule_id).await? {
            tx.rollback().await?;
            return Ok(RunClaim::MaxRunsReached);
        }

        // An insert that fails, the already-running 23505 included, rolls
        // the spend back with it.
        let inserted = insert_running_run(
            &mut tx,
            schedule_id,
            saved_query_id,
            query,
            window,
            RunOrigin::Scheduled,
            truncate_to_micros(Utc::now()),
        )
        .await;

        match inserted {
            Ok(id) => {
                tx.commit().await?;
                tracing::info!(
                    event_type = "report_run_started",
                    run_id = id,
                    schedule_id,
                    saved_query_id,
                    "Report run started"
                );
                Ok(RunClaim::Started(id))
            }
            Err(e) => {
                tx.rollback().await?;
                match classify_violation(&e) {
                    Some(PgViolation::RunAlreadyRunning) => Ok(RunClaim::AlreadyRunning),
                    _ => Err(e.into()),
                }
            }
        }
    }

    /// Claim an operator-triggered run of a saved query's schedule: the
    /// schedule's next window, fired early (ADR-0018).
    ///
    /// The refusals, in the order they are asked:
    ///
    /// 1. no schedule, [`ManualRunClaim::NoSchedule`];
    /// 2. a run already in progress, [`ManualRunClaim::AlreadyRunning`],
    ///    asked explicitly under the schedule lock so it outranks the cap
    ///    and the empty-window test: a run in flight is about to move the
    ///    watermark, which would make an empty-window answer misleading;
    /// 3. a spent run budget, [`ManualRunClaim::MaxRunsReached`];
    /// 4. an empty `since_last` window, [`ManualRunClaim::EmptyWindow`].
    ///
    /// This path keeps its own key-scoped lookups rather than `lock_for_claim`,
    /// which reads a disabled schedule as nothing to run.
    ///
    /// The window resolution's parses, which cannot be stopped, keep a clone
    /// of `lease`, the run's place among the manual runs in flight, until
    /// they return, whether or not the claim still waits for them.
    pub async fn claim_manual_run(
        &self,
        saved_query_id: i64,
        key_id: i64,
        max_catchup_intervals: u32,
        lease: &RunLease,
    ) -> Result<ManualRunClaim, DueClaimError> {
        let deadline = Deadline::after(CLAIM_WAIT);
        let mut tx = WriteTx::begin(&self.pool, LockWait::Until(deadline)).await?;
        let decided = manual_claim_in(
            &mut tx,
            saved_query_id,
            key_id,
            max_catchup_intervals,
            lease,
            deadline,
        )
        .await;
        let claim = settle(tx, decided).await?;
        if let ManualRunClaim::Started(claimed) = &claim {
            tracing::info!(
                event_type = "report_run_started",
                run_id = claimed.run_id,
                schedule_id = claimed.schedule_id,
                saved_query_id,
                origin = RunOrigin::Manual.as_str(),
                "Report run started"
            );
        }
        Ok(claim)
    }

    /// Plan, materialize and claim one schedule's due run in a single
    /// transaction (ADR-0018 rulings 6-14). One transaction is what makes the
    /// cursor and the run row one fact: a crash between them would either lose
    /// a boundary forever or claim it twice.
    ///
    /// `now` is a value, never a clock reading taken here: the tick samples
    /// one instant and every schedule in it is judged against that same
    /// instant, so two schedules cannot land on either side of a boundary
    /// that passed mid-poll. The run row's `started_at` is the one clock
    /// reading this claim takes (module docs).
    ///
    /// The run budget is asked twice and spent once. A spent budget is
    /// refused off the locked row before anything is planned. The spend
    /// itself runs immediately before the run insert, never before the
    /// [`DueClaim::Advanced`] commit, which claims no run and so spends
    /// none.
    ///
    /// The window resolution's parses keep a clone of `lease`, the run's
    /// place among the scheduled runs in flight, until they return.
    pub async fn claim_due_run(
        &self,
        schedule_id: i64,
        now: DateTime<Utc>,
        max_catchup_intervals: u32,
        lease: &RunLease,
    ) -> Result<DueClaim, DueClaimError> {
        let deadline = Deadline::after(CLAIM_WAIT);
        let mut tx = WriteTx::begin(&self.pool, LockWait::Until(deadline)).await?;
        let decided = due_claim_in(
            &mut tx,
            schedule_id,
            now,
            max_catchup_intervals,
            lease,
            deadline,
        )
        .await;
        let claim = settle(tx, decided).await?;
        match &claim {
            DueClaim::Advanced => tracing::info!(
                event_type = "schedule_cursor_advanced",
                schedule_id,
                "fire cursor advanced over a window the watermark already covers"
            ),
            DueClaim::Started(claimed) => tracing::info!(
                event_type = "report_run_started",
                run_id = claimed.run_id,
                schedule_id,
                saved_query_id = claimed.saved_query_id,
                "Report run started"
            ),
            DueClaim::NotDue | DueClaim::AlreadyRunning | DueClaim::MaxRunsReached => {}
        }
        Ok(claim)
    }

    /// Finish a run with status, timing, and optional result path or blob.
    ///
    /// A SUCCESS of a MANUAL run also consumes the fire boundaries it
    /// overtook (ADR-0018): a cursor at or before the run's `started_at` (the
    /// same clock domain as every fire cursor) moves to the first boundary
    /// after it, via [`fire_boundaries`]. Only a run that was still `running`
    /// gets this: a finish landing on a terminal row is not the run
    /// succeeding. The one-running-row index is what keeps it race-free,
    /// since no tick can claim while the manual run is in flight.
    #[expect(
        clippy::too_many_arguments,
        reason = "the run's id, status, duration, row count, error and stored result data or path"
    )]
    pub async fn finish_run(
        &self,
        run_id: i64,
        status: RunStatus,
        duration_ms: u64,
        row_count: Option<usize>,
        error_message: Option<&str>,
        result_data: Option<&[u8]>,
        result_path: Option<&str>,
    ) -> Result<FinishOutcome, StoreError> {
        let mut tx = self.pool.begin().await?;

        // Schedule before run, the order every multi-row path here takes:
        // every claim and `delete_schedule` lock the schedule before runs,
        // so updating the run first and reaching for the schedule afterwards
        // would let this transaction deadlock against any of them.
        // `FOR UPDATE OF s` locks the schedule alone — the join reads the
        // run without locking it, which is what keeps the order intact.
        //
        // The lock is taken only when there is something to move, and the
        // test is the one the moves themselves use: a run claimed as
        // `since_last` (the watermark) or a manual run (the cursor). Both
        // are written at claim time and never updated, so the answer cannot
        // change under us. Any other run does not lock the schedule and
        // never queues behind a schedule someone else is holding. A
        // cascade-deleted run matches nothing and skips the lock; the run
        // UPDATE below then reports RunDeleted as it always has.
        //
        // The schedule columns come from the locked row, so they are the
        // latest committed values; the run's `origin` and `started_at` are
        // immutable, so reading them unlocked is exact.
        let mut cursor_move = None;
        if status == RunStatus::Success {
            let locked = sqlx::query(
                "SELECT s.id AS schedule_id, s.interval_secs, s.next_fire_at,
                        r.origin, r.started_at
                   FROM schedules s
                   JOIN report_runs r ON r.schedule_id = s.id
                  WHERE r.id = $1 AND (r.window_kind = 'since_last' OR r.origin = 'manual')
                  FOR UPDATE OF s",
            )
            .bind(run_id)
            .fetch_optional(&mut *tx)
            .await?;
            if let Some(locked) = locked
                && decode_origin(&locked, "origin")? == Some(RunOrigin::Manual)
            {
                cursor_move = Some(ManualCursorMove {
                    schedule_id: locked.try_get("schedule_id")?,
                    interval_secs: u64::try_from(locked.try_get::<i64, _>("interval_secs")?)
                        .unwrap_or_default(),
                    next_fire_at: locked.try_get("next_fire_at")?,
                    started_at: locked.try_get("started_at")?,
                });
            }
        }

        // Whether this finish is the run's transition out of `running`.
        // Locked, after the schedule and in the module's order, so a finish
        // queued behind another finish of the same run reads the status that
        // one committed rather than the one its snapshot began with.
        let was_running = match cursor_move {
            Some(_) => {
                sqlx::query_scalar::<_, String>(
                    "SELECT status FROM report_runs WHERE id = $1 FOR UPDATE",
                )
                .bind(run_id)
                .fetch_optional(&mut *tx)
                .await?
                .as_deref()
                    == Some(RunStatus::Running.as_str())
            }
            None => false,
        };

        let updated = sqlx::query(
            "UPDATE report_runs
             SET status = $1, finished_at = now(), duration_ms = $2, row_count = $3,
                 error_message = $4, result_data = $5, result_path = $6
             WHERE id = $7",
        )
        .bind(status.as_str())
        .bind(bind_u64(duration_ms))
        .bind(row_count.map(bind_usize))
        .bind(error_message)
        .bind(result_data)
        .bind(result_path)
        .bind(run_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| match classify_violation(&e) {
            // Backstop: unreachable via the typed API, kept so a future raw
            // path still maps the CHECK to Validation rather than 503.
            Some(PgViolation::Check) => {
                StoreError::Validation(format!("invalid run status {:?}", status.as_str()))
            }
            _ => StoreError::from(e),
        })?
        .rows_affected();

        // The watermark advance, and nothing else: the WHERE clause is the
        // whole policy. It fires only for a run CLAIMED as `since_last`,
        // only when that run recorded a window, and only when the window
        // ends after what is already covered — so an out-of-order finish (a
        // slow run completing after a later one) cannot rewind coverage.
        //
        // The mode is read off the RUN, never off the schedule. Reading the
        // schedule would make a run finishing while an operator retypes the
        // window answer differently depending on which commit landed first.
        if status == RunStatus::Success {
            sqlx::query(
                "UPDATE schedules s SET covered_through = r.window_end
                   FROM report_runs r
                  WHERE r.id = $1 AND s.id = r.schedule_id
                    AND r.window_kind = 'since_last'
                    AND r.window_end IS NOT NULL
                    AND (s.covered_through IS NULL OR r.window_end > s.covered_through)",
            )
            .bind(run_id)
            .execute(&mut *tx)
            .await?;
        }

        if let Some(cursor_move) = cursor_move
            && was_running
        {
            cursor_move.apply(&mut tx, run_id).await?;
        }

        tx.commit().await?;

        tracing::info!(
            event_type = "report_run_finished",
            run_id,
            status = status.as_str(),
            duration_ms,
            orphaned = (updated == 0),
            "Report run finished"
        );

        Ok(if updated > 0 {
            FinishOutcome::Persisted
        } else {
            FinishOutcome::RunDeleted
        })
    }

    /// Flip a run to `error`, but only while it is still `running`.
    ///
    /// This is the scheduler's ambiguous-commit recovery path: a prior
    /// `finish_run("success", …)` returned `Err`, which can mean the COMMIT
    /// landed server-side while the client's ack was lost. An unconditional
    /// overwrite would destroy that committed success and orphan the parquet
    /// file the row pointed at.
    pub async fn fail_run_if_running(
        &self,
        run_id: i64,
        duration_ms: u64,
        error_message: &str,
    ) -> Result<FlipOutcome, StoreError> {
        let updated = sqlx::query(
            "UPDATE report_runs
             SET status = 'error', finished_at = now(), duration_ms = $1,
                 row_count = NULL, error_message = $2, result_data = NULL,
                 result_path = NULL
             WHERE id = $3 AND status = 'running'",
        )
        .bind(bind_u64(duration_ms))
        .bind(error_message)
        .bind(run_id)
        .execute(&self.pool)
        .await?
        .rows_affected();

        tracing::info!(
            event_type = "report_run_fail_if_running",
            run_id,
            flipped = (updated > 0),
            "Guarded run failure applied"
        );

        Ok(if updated > 0 {
            FlipOutcome::FlippedToError
        } else {
            FlipOutcome::NotRunning
        })
    }

    pub async fn list_runs(
        &self,
        saved_query_id: i64,
        key_id: i64,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<ReportRun>, StoreError> {
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {cols}
             FROM report_runs r
             JOIN schedules s ON s.id = r.schedule_id
             WHERE r.saved_query_id = $1 AND s.key_id = $2
             ORDER BY r.started_at DESC, r.id DESC
             LIMIT $3 OFFSET $4",
            cols = run_cols("r.")
        )))
        .bind(saved_query_id)
        .bind(key_id)
        .bind(bind_usize(limit))
        .bind(bind_usize(offset))
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(row_to_report_run)
            .collect::<Result<Vec<_>, _>>()?)
    }

    pub async fn get_run(&self, run_id: i64, key_id: i64) -> Result<Option<ReportRun>, StoreError> {
        let row = sqlx::query(AssertSqlSafe(format!(
            "SELECT {cols}
             FROM report_runs r
             JOIN schedules s ON s.id = r.schedule_id
             WHERE r.id = $1 AND s.key_id = $2",
            cols = run_cols("r.")
        )))
        .bind(run_id)
        .bind(key_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.as_ref().map(row_to_report_run).transpose()?)
    }

    /// Get the zstd-compressed result blob for a run. Checks ownership.
    pub async fn get_run_result(
        &self,
        run_id: i64,
        key_id: i64,
    ) -> Result<Option<Vec<u8>>, StoreError> {
        let row: Option<Option<Vec<u8>>> = sqlx::query_scalar(
            "SELECT r.result_data
             FROM report_runs r
             JOIN schedules s ON s.id = r.schedule_id
             WHERE r.id = $1 AND s.key_id = $2",
        )
        .bind(run_id)
        .bind(key_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.flatten())
    }

    /// Count the runs a schedule still has. Retention lowers this; the
    /// runs it has claimed over its life are [`Schedule::runs_claimed`].
    pub async fn count_runs(&self, schedule_id: i64) -> Result<u64, StoreError> {
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM report_runs WHERE schedule_id = $1")
                .bind(schedule_id)
                .fetch_one(&self.pool)
                .await?;
        Ok(u64::try_from(count).unwrap_or_default())
    }

    pub async fn latest_run(&self, schedule_id: i64) -> Result<Option<ReportRun>, StoreError> {
        let row = sqlx::query(AssertSqlSafe(format!(
            "SELECT {RUN_COLS} FROM report_runs
             WHERE schedule_id = $1
             ORDER BY started_at DESC, id DESC
             LIMIT 1"
        )))
        .bind(schedule_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.as_ref().map(row_to_report_run).transpose()?)
    }

    /// Get the most recent successful run for a saved query (`run=latest`).
    ///
    /// The NEWEST success, whether or not it wrote a parquet file: skipping
    /// it here would make `run=latest` silently answer from an older run
    /// (ADR-0018 ruling 13).
    pub async fn latest_successful_run(
        &self,
        saved_query_id: i64,
    ) -> Result<Option<ReportRun>, StoreError> {
        let row = sqlx::query(AssertSqlSafe(format!(
            "SELECT {RUN_COLS} FROM report_runs
             WHERE saved_query_id = $1 AND status = 'success'
             ORDER BY started_at DESC, id DESC
             LIMIT 1"
        )))
        .bind(saved_query_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.as_ref().map(row_to_report_run).transpose()?)
    }

    /// List all successful runs with parquet results for a saved query
    /// (`run=all`), oldest first.
    pub async fn list_successful_runs(
        &self,
        saved_query_id: i64,
    ) -> Result<Vec<ReportRun>, StoreError> {
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {RUN_COLS} FROM report_runs
             WHERE saved_query_id = $1 AND status = 'success' AND result_path IS NOT NULL
             ORDER BY started_at ASC, id ASC"
        )))
        .bind(saved_query_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(row_to_report_run)
            .collect::<Result<Vec<_>, _>>()?)
    }

    /// Mark every run still `running` as `error` with `interrupted by server
    /// restart`, and return how many it marked. Its one caller is
    /// `boot::prepare_corpus`, under the advisory lock and before the
    /// listener serves, so no live sibling and no admitted claim owns such a
    /// row. Like [`Self::fail_run_if_running`] it moves no watermark or fire
    /// cursor.
    pub async fn cleanup_stale_runs(&self) -> Result<usize, StoreError> {
        let updated = sqlx::query(
            "UPDATE report_runs
             SET status = 'error', finished_at = now(),
                 error_message = 'interrupted by server restart'
             WHERE status = 'running'",
        )
        .execute(&self.pool)
        .await?
        .rows_affected();

        if updated > 0 {
            tracing::warn!(
                event_type = "stale_runs_cleaned",
                count = updated,
                "Marked stale running report runs as error"
            );
        }

        Ok(usize::try_from(updated).unwrap_or_default())
    }

    /// Delete finished runs for retention (ADR-0018).
    ///
    /// Refuses, with [`StoreError::Validation`] and before touching the
    /// database, a `max_age_days` whose cutoff date cannot be computed.
    /// Config bounds the knob well inside that range; zero stays legal here.
    pub async fn delete_old_runs(
        &self,
        max_age_days: u64,
        max_per_schedule: u64,
    ) -> Result<(usize, Vec<String>), StoreError> {
        let cutoff = retention_cutoff(Utc::now(), max_age_days)?;
        let terminal =
            [RunStatus::Success, RunStatus::Error, RunStatus::Timeout].map(RunStatus::as_str);

        let mut tx = self.pool.begin().await?;

        let aged: Vec<Option<String>> = sqlx::query_scalar(
            "DELETE FROM report_runs WHERE started_at < $1 AND status = ANY($2) \
             RETURNING result_path",
        )
        .bind(cutoff)
        .bind(terminal.as_slice())
        .fetch_all(&mut *tx)
        .await?;

        let excess: Vec<Option<String>> = sqlx::query_scalar(
            "DELETE FROM report_runs
             WHERE status = ANY($2) AND id IN (
                 SELECT id FROM (
                     SELECT id, ROW_NUMBER() OVER (
                         PARTITION BY schedule_id ORDER BY started_at DESC, id DESC
                     ) AS rn
                     FROM report_runs
                     WHERE status = ANY($2)
                 ) ranked
                 WHERE rn > $1
             )
             RETURNING result_path",
        )
        .bind(bind_u64(max_per_schedule))
        .bind(terminal.as_slice())
        .fetch_all(&mut *tx)
        .await?;

        tx.commit().await?;

        let total = aged.len() + excess.len();
        let paths: HashSet<String> = aged.into_iter().chain(excess).flatten().collect();

        if total > 0 {
            tracing::info!(
                event_type = "old_runs_deleted",
                total,
                parquet_paths = paths.len(),
                "Deleted old report runs"
            );
        }

        Ok((total, paths.into_iter().collect()))
    }

    pub async fn count_runs_for_saved_query(
        &self,
        saved_query_id: i64,
        key_id: i64,
    ) -> Result<usize, StoreError> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)
             FROM report_runs r
             JOIN schedules s ON s.id = r.schedule_id
             WHERE r.saved_query_id = $1 AND s.key_id = $2",
        )
        .bind(saved_query_id)
        .bind(key_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(usize::try_from(count).unwrap_or_default())
    }

    pub async fn list_all_runs(
        &self,
        key_id: i64,
        limit: usize,
        offset: usize,
        sort: trawl_api::RunsSortKey,
        dir: trawl_api::RunsSortDir,
    ) -> Result<Vec<(ReportRun, String)>, StoreError> {
        use trawl_api::{
            RunsSortDir::{Asc, Desc},
            RunsSortKey::{Duration, Net, Rows, Started, Status},
        };
        let order = match (sort, dir) {
            (Net, Asc) => r#"lower(sq.name) COLLATE "C" ASC, r.started_at DESC, r.id DESC"#,
            (Net, Desc) => r#"lower(sq.name) COLLATE "C" DESC, r.started_at DESC, r.id DESC"#,
            (Status, Asc) => r#"r.status COLLATE "C" ASC, r.started_at DESC, r.id DESC"#,
            (Status, Desc) => r#"r.status COLLATE "C" DESC, r.started_at DESC, r.id DESC"#,
            (Started, Asc) => "r.started_at ASC, r.id ASC",
            (Started, Desc) => "r.started_at DESC, r.id DESC",
            (Duration, Asc) => "r.duration_ms ASC NULLS LAST, r.started_at DESC, r.id DESC",
            (Duration, Desc) => "r.duration_ms DESC NULLS LAST, r.started_at DESC, r.id DESC",
            (Rows, Asc) => "r.row_count ASC NULLS LAST, r.started_at DESC, r.id DESC",
            (Rows, Desc) => "r.row_count DESC NULLS LAST, r.started_at DESC, r.id DESC",
        };
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {cols}, sq.name AS sq_name
             FROM report_runs r
             JOIN schedules s ON s.id = r.schedule_id
             JOIN saved_queries sq ON sq.id = r.saved_query_id
             WHERE s.key_id = $1
             ORDER BY {order}
             LIMIT $2 OFFSET $3",
            cols = run_cols("r.")
        )))
        .bind(key_id)
        .bind(bind_usize(limit))
        .bind(bind_usize(offset))
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            let run = row_to_report_run(row)?;
            let net_name: String = row.try_get("sq_name")?;
            out.push((run, net_name));
        }
        Ok(out)
    }

    pub async fn count_all_runs(&self, key_id: i64) -> Result<usize, StoreError> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)
             FROM report_runs r
             JOIN schedules s ON s.id = r.schedule_id
             WHERE s.key_id = $1",
        )
        .bind(key_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(usize::try_from(count).unwrap_or_default())
    }

    /// Aggregate stats across all runs for a user:
    /// `(total, success, error, timeout, avg_duration_ms)`.
    pub async fn runs_stats(
        &self,
        key_id: i64,
    ) -> Result<(u64, u64, u64, u64, Option<u64>), StoreError> {
        let row = sqlx::query(
            "SELECT COUNT(*)                                                        AS total,
                    COALESCE(SUM(CASE WHEN r.status = 'success' THEN 1 ELSE 0 END), 0) AS success,
                    COALESCE(SUM(CASE WHEN r.status = 'error' THEN 1 ELSE 0 END), 0)   AS error,
                    COALESCE(SUM(CASE WHEN r.status = 'timeout' THEN 1 ELSE 0 END), 0) AS timeout,
                    AVG(r.duration_ms) FILTER (WHERE r.duration_ms IS NOT NULL)::DOUBLE PRECISION
                                                                                    AS avg_ms
             FROM report_runs r
             JOIN schedules s ON s.id = r.schedule_id
             WHERE s.key_id = $1",
        )
        .bind(key_id)
        .fetch_one(&self.pool)
        .await?;

        let get_u64 = |name: &str| -> Result<u64, sqlx::Error> {
            Ok(u64::try_from(row.try_get::<i64, _>(name)?).unwrap_or_default())
        };
        let avg: Option<f64> = row.try_get("avg_ms")?;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a mean of BIGINT millisecond durations fits u64 once clamped at 0; the cast drops fractional milliseconds on purpose"
        )]
        #[expect(
            clippy::cast_sign_loss,
            reason = "clamped to 0.0 by max before the cast"
        )]
        let avg_ms = avg.map(|v| v.max(0.0) as u64);
        Ok((
            get_u64("total")?,
            get_u64("success")?,
            get_u64("error")?,
            get_u64("timeout")?,
            avg_ms,
        ))
    }
}

fn decode_due(row: &PgRow) -> Result<DueSchedule, sqlx::Error> {
    Ok(DueSchedule {
        id: row.try_get("id")?,
        key_id: row.try_get("key_id")?,
        next_fire_at: row.try_get("next_fire_at")?,
    })
}

struct LockedSchedule {
    saved_query_id: i64,
    query_name: String,
    /// The saved DSL, read under the saved-query row lock.
    dsl: String,
    schedule: Schedule,
}

enum Decided<T> {
    Commit(T),
    /// The claim refused: roll back whatever it wrote, the budget spend
    /// included, then answer.
    RollBack(T),
}

/// End a bounded claim's transaction as `decided` says, and answer.
async fn settle<T>(
    tx: WriteTx,
    decided: Result<Decided<T>, DueClaimError>,
) -> Result<T, DueClaimError> {
    match decided {
        Ok(Decided::Commit(answer)) => {
            tx.commit().await?;
            Ok(answer)
        }
        Ok(Decided::RollBack(answer)) => {
            tx.rollback().await?;
            Ok(answer)
        }
        Err(DueClaimError::Store(e)) => Err(tx.end(e).await.into()),
        Err(e) => {
            tx.rollback().await?;
            Err(e)
        }
    }
}

/// [`ScheduleStore::claim_manual_run`]'s decision inside `tx`, statement by
/// statement in lock order. Every exit, an error included, leaves `tx` for
/// [`settle`] to end.
async fn manual_claim_in(
    tx: &mut WriteTx,
    saved_query_id: i64,
    key_id: i64,
    max_catchup_intervals: u32,
    lease: &RunLease,
    deadline: Deadline,
) -> Result<Decided<ManualRunClaim>, DueClaimError> {
    let saved = tx
        .run(async |c| {
            sqlx::query(
                "SELECT name, query FROM saved_queries WHERE id = $1 AND key_id = $2 FOR UPDATE",
            )
            .bind(saved_query_id)
            .bind(key_id)
            .fetch_optional(c)
            .await
        })
        .await?;
    let Some(saved) = saved else {
        return Err(StoreError::NotFound {
            id: saved_query_id,
            resource: "saved query",
        }
        .into());
    };
    let query_name: String = saved.try_get("name")?;
    let dsl: String = saved.try_get("query")?;

    let locked = tx
        .run(async |c| {
            sqlx::query(AssertSqlSafe(format!(
                "SELECT {SCHEDULE_COLS} FROM schedules
                 WHERE saved_query_id = $1 AND key_id = $2 FOR UPDATE"
            )))
            .bind(saved_query_id)
            .bind(key_id)
            .fetch_optional(c)
            .await
        })
        .await?;
    let Some(locked) = locked else {
        return Ok(Decided::RollBack(ManualRunClaim::NoSchedule));
    };
    let schedule = row_to_schedule(&locked)?;

    let t = truncate_to_micros(Utc::now());

    if let Some(refusal) = spend_manual_run_budget(tx, schedule.id).await? {
        return Ok(Decided::RollBack(refusal));
    }

    let window = match plan_manual_run(&plan_input(&schedule, t, max_catchup_intervals))? {
        ManualPlan::Run(window) => window,
        ManualPlan::Covered {
            covered_through,
            end,
        } => {
            return Ok(Decided::RollBack(ManualRunClaim::EmptyWindow {
                covered_through,
                window_end: end,
            }));
        }
    };

    // Ruling 11: what the run executes is what it stores.
    let query = match window {
        Some(window) => {
            resolve_window_text(schedule.window, &dsl, &window, lease, deadline).await?
        }
        None => dsl,
    };

    // Level 3. Backstop: the explicit check above already answered a run
    // in progress under the schedule lock.
    let inserted = tx
        .run(async |c| {
            insert_unless_running(
                c,
                schedule.id,
                saved_query_id,
                &query,
                window.as_ref(),
                RunOrigin::Manual,
                t,
            )
            .await
        })
        .await?;
    let Some(run_id) = inserted else {
        return Ok(Decided::RollBack(ManualRunClaim::AlreadyRunning));
    };
    Ok(Decided::Commit(ManualRunClaim::Started(ClaimedManualRun {
        run_id,
        schedule_id: schedule.id,
        query,
        query_name,
        window,
        claimed_at: t,
    })))
}

/// [`ScheduleStore::claim_due_run`]'s decision inside `tx`, statement by
/// statement in lock order. Every exit, an error included, leaves `tx` for
/// [`settle`] to end.
async fn due_claim_in(
    tx: &mut WriteTx,
    schedule_id: i64,
    now: DateTime<Utc>,
    max_catchup_intervals: u32,
    lease: &RunLease,
    deadline: Deadline,
) -> Result<Decided<DueClaim>, DueClaimError> {
    let Some(locked) = lock_for_claim(tx, schedule_id).await? else {
        return Ok(Decided::RollBack(DueClaim::NotDue));
    };
    let LockedSchedule {
        saved_query_id,
        query_name,
        dsl,
        schedule,
    } = locked;

    if schedule.exhausted() {
        return Ok(Decided::RollBack(DueClaim::MaxRunsReached));
    }

    let plan = match plan_due_run(&plan_input(&schedule, now, max_catchup_intervals))? {
        Due::NotYet => return Ok(Decided::RollBack(DueClaim::NotDue)),
        Due::Advance { next_fire_at } => {
            tx.run(async |c| set_next_fire_at(c, schedule_id, next_fire_at).await)
                .await?;
            return Ok(Decided::Commit(DueClaim::Advanced));
        }
        Due::Run(plan) => plan,
    };

    // Ruling 11: what the run executes is what it stores. A window
    // failure rolls back with the cursor untouched, so the schedule is
    // refused again on the next poll instead of quietly skipping a
    // boundary.
    let resolved_query = match plan.window {
        Some(window) => {
            resolve_window_text(schedule.window, &dsl, &window, lease, deadline).await?
        }
        None => dsl,
    };

    if !tx
        .run(async |c| spend_run_budget(c, schedule_id).await)
        .await?
    {
        return Ok(Decided::RollBack(DueClaim::MaxRunsReached));
    }

    // Level 3: the run row. Its start is a clock reading taken now, with
    // every lock held, not the tick's planning instant: `now` is shared by
    // every schedule in the poll, and the run starts later.
    let started_at = truncate_to_micros(Utc::now());
    let inserted = tx
        .run(async |c| {
            insert_unless_running(
                c,
                schedule_id,
                saved_query_id,
                &resolved_query,
                plan.window.as_ref(),
                RunOrigin::Scheduled,
                started_at,
            )
            .await
        })
        .await?;
    let Some(run_id) = inserted else {
        return Ok(Decided::RollBack(DueClaim::AlreadyRunning));
    };

    tx.run(async |c| set_next_fire_at(c, schedule_id, plan.next_fire_at).await)
        .await?;

    Ok(Decided::Commit(DueClaim::Started(ClaimedRun {
        run_id,
        saved_query_id,
        query_name,
        resolved_query,
        window: plan.window,
    })))
}

/// Take the saved query's lock, then the schedule's, and read both rows
/// here rather than trust the tick's listing: an operator can edit the
/// DSL, disable the schedule or delete either one between the listing and
/// the claim.
async fn lock_for_claim(
    tx: &mut WriteTx,
    schedule_id: i64,
) -> Result<Option<LockedSchedule>, DueClaimError> {
    // Which saved query to lock. Unlocked on purpose: it is the lookup that
    // decides which row the FIRST lock is taken on, and a schedule never
    // changes its saved query (the pair is created together and
    // `schedules_saved_query_unique` keeps it 1:1).
    let saved_query_id = tx
        .run(async |c| {
            sqlx::query_scalar::<_, i64>("SELECT saved_query_id FROM schedules WHERE id = $1")
                .bind(schedule_id)
                .fetch_optional(c)
                .await
        })
        .await?;
    let Some(saved_query_id) = saved_query_id else {
        return Ok(None);
    };

    // Level 1: the saved query. The lock and the DSL read are one statement
    // — the text this returns is the text the run executes and stores.
    let saved = tx
        .run(async |c| {
            sqlx::query("SELECT name, query FROM saved_queries WHERE id = $1 FOR UPDATE")
                .bind(saved_query_id)
                .fetch_optional(c)
                .await
        })
        .await?;
    let Some(saved) = saved else {
        return Ok(None);
    };

    let locked = tx
        .run(async |c| {
            sqlx::query(AssertSqlSafe(format!(
                "SELECT {SCHEDULE_COLS} FROM schedules WHERE id = $1 FOR UPDATE"
            )))
            .bind(schedule_id)
            .fetch_optional(c)
            .await
        })
        .await?;
    let Some(locked) = locked else {
        return Ok(None);
    };
    let schedule = row_to_schedule(&locked)?;
    if !schedule.enabled {
        return Ok(None);
    }

    Ok(Some(LockedSchedule {
        saved_query_id,
        query_name: saved.try_get("name")?,
        dsl: saved.try_get("query")?,
        schedule,
    }))
}

/// Insert one schedule row, returning it decoded.
///
/// Logging is the caller's, deliberately. This function can run inside a
/// transaction that later rolls back, and "Schedule created" is not a thing
/// to say about a row nobody can see.
#[expect(
    clippy::too_many_arguments,
    reason = "the schedule's saved query, key, interval, run cap, enabled flag, window, lag and the clock's now"
)]
async fn create_schedule_in(
    conn: &mut sqlx::PgConnection,
    saved_query_id: i64,
    key_id: i64,
    interval_secs: u64,
    max_runs: Option<u64>,
    enabled: bool,
    window: Option<ScheduleWindow>,
    lag_secs: u64,
    now: DateTime<Utc>,
) -> Result<Schedule, StoreError> {
    ensure_min_interval(interval_secs)?;
    ensure_lag_has_window(window, lag_secs)?;

    let covered_through = match window {
        Some(ScheduleWindow::SinceLast) => {
            Some(seed_covered_through(now, interval_secs, lag_secs)?)
        }
        Some(ScheduleWindow::Fixed { .. }) | None => None,
    };

    let row = sqlx::query(AssertSqlSafe(format!(
        "INSERT INTO schedules
             (saved_query_id, key_id, interval_secs, max_runs, enabled,
              window_kind, window_secs, lag_secs, covered_through, next_fire_at,
              created_at, updated_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, now(), now())
         RETURNING {SCHEDULE_COLS}"
    )))
    .bind(saved_query_id)
    .bind(key_id)
    .bind(bind_u64(interval_secs))
    .bind(max_runs.map(bind_u64))
    .bind(enabled)
    .bind(window.map(|w| w.kind().as_str()))
    .bind(window.and_then(ScheduleWindow::secs).map(bind_u64))
    .bind(bind_u64(lag_secs))
    .bind(covered_through)
    .bind(now)
    .fetch_one(conn)
    .await
    .map_err(|e| match classify_violation(&e) {
        Some(PgViolation::ScheduleTaken) => StoreError::ScheduleExists { saved_query_id },
        Some(PgViolation::ForeignKey) => StoreError::NotFound {
            id: saved_query_id,
            resource: "saved query",
        },
        _ => StoreError::from(e),
    })?;

    Ok(row_to_schedule(&row)?)
}

/// Update one schedule row under its own `FOR UPDATE` lock, returning it
/// decoded.
///
/// - An existing `covered_through` is never touched (ADR-0018 ruling 14).
///   An ABSENT one is seeded when the edit re-anchors a `since_last`
///   schedule, for the reason [`seed_covered_through`] gives.
/// - `next_fire_at` is re-anchored to `now` only when the cadence itself
///   changed: a different `interval_secs` or a different window. Editing
///   `max_runs` or flipping `enabled` leaves the planned cursor alone, so a
///   schedule cannot be kept permanently un-due by repeated edits.
///
/// `runs_claimed` is not written at all: an edit keeps the run budget the
/// schedule has spent.
#[expect(
    clippy::too_many_arguments,
    reason = "the schedule's id, key, interval, run cap, enabled flag, window, lag and the clock's now"
)]
async fn update_schedule_in(
    conn: &mut sqlx::PgConnection,
    id: i64,
    key_id: i64,
    interval_secs: u64,
    max_runs: Option<u64>,
    enabled: bool,
    window: Option<ScheduleWindow>,
    lag_secs: u64,
    now: DateTime<Utc>,
) -> Result<Schedule, StoreError> {
    ensure_min_interval(interval_secs)?;
    ensure_lag_has_window(window, lag_secs)?;

    let current = sqlx::query(AssertSqlSafe(format!(
        "SELECT {SCHEDULE_COLS} FROM schedules
         WHERE id = $1 AND key_id = $2 FOR UPDATE"
    )))
    .bind(id)
    .bind(key_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(current) = current else {
        return Err(StoreError::NotFound {
            id,
            resource: "schedule",
        });
    };
    let current = row_to_schedule(&current)?;
    let reanchor = current.interval_secs != interval_secs || current.window != window;
    let seed = match (reanchor, window) {
        (true, Some(ScheduleWindow::SinceLast)) => {
            Some(seed_covered_through(now, interval_secs, lag_secs)?)
        }
        _ => None,
    };

    let row = sqlx::query(AssertSqlSafe(format!(
        "UPDATE schedules
         SET interval_secs = $1, max_runs = $2, enabled = $3,
             window_kind = $4, window_secs = $5, lag_secs = $6,
             next_fire_at = CASE WHEN $7 THEN $8 ELSE next_fire_at END,
             covered_through = COALESCE(covered_through, $11),
             updated_at = now()
         WHERE id = $9 AND key_id = $10
         RETURNING {SCHEDULE_COLS}"
    )))
    .bind(bind_u64(interval_secs))
    .bind(max_runs.map(bind_u64))
    .bind(enabled)
    .bind(window.map(|w| w.kind().as_str()))
    .bind(window.and_then(ScheduleWindow::secs).map(bind_u64))
    .bind(bind_u64(lag_secs))
    .bind(reanchor)
    .bind(now)
    .bind(id)
    .bind(key_id)
    .bind(seed)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(StoreError::NotFound {
        id,
        resource: "schedule",
    })?;

    Ok(row_to_schedule(&row)?)
}

fn log_schedule_created(schedule: &Schedule) {
    tracing::info!(
        event_type = "schedule_created",
        schedule_id = schedule.id,
        saved_query_id = schedule.saved_query_id,
        key_id = schedule.key_id,
        interval_secs = schedule.interval_secs,
        "Schedule created"
    );
}

fn log_schedule_updated(schedule: &Schedule) {
    tracing::info!(
        event_type = "schedule_updated",
        schedule_id = schedule.id,
        key_id = schedule.key_id,
        interval_secs = schedule.interval_secs,
        enabled = schedule.enabled,
        "Schedule updated"
    );
}

struct ManualCursorMove {
    schedule_id: i64,
    interval_secs: u64,
    /// The schedule's cursor, read under its lock.
    next_fire_at: DateTime<Utc>,
    /// The run's `t`: every boundary at or before it is consumed.
    started_at: DateTime<Utc>,
}

impl ManualCursorMove {
    /// Move the cursor to the first boundary after `started_at`, or leave
    /// a cursor that is already past it.
    ///
    /// A planning error here means broken stored state. It is logged and the
    /// cursor stays: failing the finish over it would lose the run's own
    /// success, and a cursor left alone only lets the overdue tick run.
    async fn apply(self, conn: &mut sqlx::PgConnection, run_id: i64) -> Result<(), sqlx::Error> {
        match fire_boundaries(self.next_fire_at, self.interval_secs, self.started_at) {
            Ok(Some(boundaries)) => {
                set_next_fire_at(conn, self.schedule_id, boundaries.next_fire_at).await?;
                tracing::info!(
                    event_type = "schedule_cursor_advanced",
                    schedule_id = self.schedule_id,
                    run_id,
                    "fire cursor advanced past the boundaries a successful manual run overtook"
                );
            }
            Ok(None) => {}
            Err(e) => {
                tracing::error!(
                    event_type = "scheduler_error",
                    schedule_id = self.schedule_id,
                    run_id,
                    error = %e,
                    "could not place the fire cursor after a manual run; it is unchanged"
                );
            }
        }
        Ok(())
    }
}

/// Spend one run of a manual claim's budget, or say why the claim is
/// refused for capacity: a run in progress first, which spends nothing,
/// then a spent budget. `None` means the spend happened and the caller's
/// transaction now has to insert the run or roll back.
async fn spend_manual_run_budget(
    tx: &mut WriteTx,
    schedule_id: i64,
) -> Result<Option<ManualRunClaim>, StoreError> {
    let running = tx
        .run(async |c| {
            sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (
                     SELECT 1 FROM report_runs WHERE schedule_id = $1 AND status = 'running'
                 )",
            )
            .bind(schedule_id)
            .fetch_one(c)
            .await
        })
        .await?;
    if running {
        return Ok(Some(ManualRunClaim::AlreadyRunning));
    }

    if !tx
        .run(async |c| spend_run_budget(c, schedule_id).await)
        .await?
    {
        return Ok(Some(ManualRunClaim::MaxRunsReached));
    }
    Ok(None)
}

/// Spend one run of a schedule's budget, or report that it is spent.
///
/// `updated_at` is deliberately not touched, for the reason
/// [`set_next_fire_at`] gives: it records operator edits, and a claim is
/// not one.
async fn spend_run_budget(
    conn: &mut sqlx::PgConnection,
    schedule_id: i64,
) -> Result<bool, sqlx::Error> {
    let spent: Option<i64> = sqlx::query_scalar(
        "UPDATE schedules SET runs_claimed = runs_claimed + 1
         WHERE id = $1 AND (max_runs IS NULL OR runs_claimed < max_runs)
         RETURNING runs_claimed",
    )
    .bind(schedule_id)
    .fetch_optional(conn)
    .await?;
    Ok(spent.is_some())
}

fn plan_input(schedule: &Schedule, now: DateTime<Utc>, max_catchup_intervals: u32) -> PlanInput {
    PlanInput {
        now,
        next_fire_at: schedule.next_fire_at,
        interval_secs: schedule.interval_secs,
        window: schedule.window,
        lag_secs: schedule.lag_secs,
        covered_through: schedule.covered_through,
        max_catchup_intervals,
    }
}

/// Insert one `running` row for a claim, returning its id.
///
/// `started_at` is an APPLICATION clock reading taken after the claimant
/// holds its locks, never the database's `now()` (module docs). The raw
/// `sqlx::Error` comes back so each caller classifies the
/// `report_runs_one_running` 23505 into its own answer.
///
/// This statement takes a lock it does not name: the `saved_query_id`
/// foreign key makes postgres take FOR KEY SHARE on the saved-query row.
async fn insert_running_run(
    conn: &mut sqlx::PgConnection,
    schedule_id: i64,
    saved_query_id: i64,
    query: &str,
    window: Option<&ReportWindow>,
    origin: RunOrigin,
    started_at: DateTime<Utc>,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar::<_, i64>(
        "INSERT INTO report_runs
             (schedule_id, saved_query_id, query, status, started_at,
              window_start, window_end, window_truncated, window_kind, origin)
         VALUES ($1, $2, $3, 'running', $8, $4, $5, $6, $7, $9)
         RETURNING id",
    )
    .bind(schedule_id)
    .bind(saved_query_id)
    .bind(query)
    .bind(window.map(|w| w.start))
    .bind(window.map(|w| w.end))
    .bind(window.map(|w| w.truncated))
    .bind(window.map(|w| w.kind.as_str()))
    .bind(started_at)
    .bind(origin.as_str())
    .fetch_one(conn)
    .await
}

/// [`insert_running_run`] for a bounded claim: `None` is the
/// `report_runs_one_running` 23505, the claim's already-running answer.
/// It is classified here, on the statement's own error, because
/// [`WriteTx::run`] turns every database error into a store fault.
async fn insert_unless_running(
    conn: &mut sqlx::PgConnection,
    schedule_id: i64,
    saved_query_id: i64,
    query: &str,
    window: Option<&ReportWindow>,
    origin: RunOrigin,
    started_at: DateTime<Utc>,
) -> Result<Option<i64>, sqlx::Error> {
    match insert_running_run(
        conn,
        schedule_id,
        saved_query_id,
        query,
        window,
        origin,
        started_at,
    )
    .await
    {
        Ok(run_id) => Ok(Some(run_id)),
        Err(e) if matches!(classify_violation(&e), Some(PgViolation::RunAlreadyRunning)) => {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// Move a schedule's fire cursor.
///
/// `updated_at` is deliberately not touched: it records operator edits, and
/// a tick moving its own cursor is not one.
async fn set_next_fire_at(
    conn: &mut sqlx::PgConnection,
    schedule_id: i64,
    next_fire_at: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE schedules SET next_fire_at = $1 WHERE id = $2")
        .bind(next_fire_at)
        .bind(schedule_id)
        .execute(conn)
        .await
        .map(|_| ())
}

/// The text a windowed run executes and stores, or why it has none.
///
/// Both halves of ADR-0018's write-time rule are asked again here, at
/// execution time: a pair that was written past the gate (a direct
/// UPDATE, an older binary) would otherwise execute a query whose own
/// `last=` silently overrides the window the run row claims to cover.
///
/// The parses run on the blocking pool with no preparation slot, since the
/// caller holds the claim's row locks (ADR-0063).
async fn resolve_window_text(
    mode: Option<ScheduleWindow>,
    dsl: &str,
    window: &ReportWindow,
    lease: &RunLease,
    deadline: Deadline,
) -> Result<String, DueClaimError> {
    let dsl = dsl.to_owned();
    let window = *window;
    let hold = lease.clone();
    let resolving = off_reactor(move || {
        #[cfg(any(test, feature = "test-support"))]
        hold.reach(crate::pool::seam::Seam::Resolving);
        let text = validate_window_compatibility(mode, &dsl)
            .map_err(DueClaimError::from)
            .and_then(|()| Ok(materialize_window(&dsl, &window)?));
        // The place goes back only once the parses are done.
        drop(hold);
        text
    });
    match deadline.run(resolving).await {
        Ok(text) => text,
        Err(Expired) => Err(StoreError::WaitExpired.into()),
    }
}

fn run_cols(prefix: &str) -> String {
    prefixed(RUN_COLS, prefix)
}

fn schedule_cols(prefix: &str) -> String {
    prefixed(SCHEDULE_COLS, prefix)
}

/// Build a schedule column list aliased for a joined decode, e.g.
/// `s.id AS s_id, s.saved_query_id AS s_saved_query_id, …`.
pub(crate) fn schedule_cols_as(table: &str, alias: &str) -> String {
    SCHEDULE_COLS
        .split(',')
        .map(|c| {
            let c = c.trim();
            format!("{table}{c} AS {alias}{c}")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn prefixed(cols: &str, prefix: &str) -> String {
    cols.split(',')
        .map(|c| format!("{prefix}{}", c.trim()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The retention age cutoff, `now` minus `max_age_days` days.
fn retention_cutoff(now: DateTime<Utc>, max_age_days: u64) -> Result<DateTime<Utc>, StoreError> {
    i64::try_from(max_age_days)
        .ok()
        .and_then(chrono::TimeDelta::try_days)
        .and_then(|age| now.checked_sub_signed(age))
        .ok_or_else(|| {
            StoreError::Validation(format!(
                "report retention of {max_age_days} days has no computable cutoff date"
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed_clock() -> DateTime<Utc> {
        "2026-11-06T12:00:00Z".parse().unwrap()
    }

    #[test]
    fn retention_cutoff_at_the_config_ceiling() {
        let now = fixed_clock();
        let cutoff =
            retention_cutoff(now, trawl_config::MAX_SCHEDULER_REPORT_RETENTION_DAYS).unwrap();
        assert_eq!(
            now - cutoff,
            chrono::TimeDelta::days(36_500),
            "the cutoff is exactly that many days back"
        );
        assert_eq!(
            retention_cutoff(now, 0).unwrap(),
            now,
            "zero stays legal at the store"
        );
    }

    #[test]
    fn retention_cutoff_refuses_what_it_cannot_compute() {
        let now = fixed_clock();
        // Past i64, then past TimeDelta.
        for days in [u64::MAX, i64::MAX.unsigned_abs()] {
            assert!(
                matches!(retention_cutoff(now, days), Err(StoreError::Validation(_))),
                "for {days}"
            );
        }
        // Fits a TimeDelta, but lands before chrono's earliest date.
        let days = 1_000_000_000_u64;
        assert!(chrono::TimeDelta::try_days(i64::try_from(days).unwrap()).is_some());
        assert!(matches!(
            retention_cutoff(now, days),
            Err(StoreError::Validation(_))
        ));
    }

    #[test]
    fn parse_interval_valid() {
        assert_eq!(parse_interval("60s").unwrap(), 60);
        assert_eq!(parse_interval("5m").unwrap(), 300);
        assert_eq!(parse_interval("1h").unwrap(), 3600);
        assert_eq!(parse_interval("1d").unwrap(), 86400);
        assert_eq!(parse_interval("1w").unwrap(), 604_800);
    }

    #[test]
    fn parse_interval_rejects_too_short() {
        assert!(matches!(
            parse_interval("30s"),
            Err(StoreError::IntervalTooShort { secs: 30 })
        ));
        assert!(matches!(
            parse_interval("0s"),
            Err(StoreError::IntervalTooShort { secs: 0 })
        ));
    }

    #[test]
    fn parse_interval_rejects_invalid() {
        assert!(parse_interval("").is_err());
        assert!(parse_interval("abc").is_err());
        assert!(parse_interval("5x").is_err());
    }

    #[test]
    fn parse_interval_rejects_multibyte_without_panicking() {
        assert!(parse_interval("5µ").is_err());
        assert!(parse_interval("µ").is_err());
        assert!(parse_interval("5週").is_err());
    }

    #[test]
    fn parse_duration_secs_has_no_floor() {
        assert_eq!(parse_duration_secs("0s").unwrap(), 0);
        assert_eq!(parse_duration_secs("30s").unwrap(), 30);
        assert_eq!(parse_duration_secs("2h").unwrap(), 7200);
    }

    #[test]
    fn parse_duration_secs_caps_at_ten_years() {
        assert_eq!(
            parse_duration_secs("315360000s").unwrap(),
            MAX_DURATION_SECS
        );
        assert!(matches!(
            parse_duration_secs("315360001s"),
            Err(StoreError::DurationTooLong { secs: 315_360_001 })
        ));
        // The cap is on the parsed seconds, so every unit reaches it.
        assert!(matches!(
            parse_duration_secs("522w"),
            Err(StoreError::DurationTooLong { .. })
        ));
        assert!(matches!(
            parse_interval("100000d"),
            Err(StoreError::DurationTooLong { .. })
        ));
    }

    #[test]
    fn initial_schema_spells_the_same_duration_cap() {
        let sql = std::fs::read_to_string("migrations/20260913000001_initial_schema.sql")
            .expect("the crate's own migration file");

        for name in [
            "schedules_interval_within_cap",
            "schedules_window_secs_within_cap",
            "schedules_lag_within_cap",
        ] {
            assert!(
                sql.contains(name),
                "initial schema no longer declares {name}"
            );
        }

        // Every run of digits long enough to be a second count has to BE
        // the cap. Matching on the number rather than on one spelling of
        // the CHECK means another duration constraint
        // cannot introduce a different literal unnoticed.
        let cap = MAX_DURATION_SECS.to_string();
        let literals: Vec<&str> = sql
            .split(|c: char| !c.is_ascii_digit())
            .filter(|run| run.len() >= 6)
            .collect();
        assert!(
            !literals.is_empty(),
            "initial schema spells no duration cap at all"
        );
        for literal in literals {
            assert_eq!(
                literal, cap,
                "initial schema spells {literal}, MAX_DURATION_SECS is {cap}"
            );
        }
    }

    #[test]
    fn parse_duration_secs_rejects_overflow() {
        // u64 seconds overflow rather than wrapping to a plausible span.
        assert!(matches!(
            parse_duration_secs("99999999999999999w"),
            Err(StoreError::InvalidInterval { .. })
        ));
        assert!(matches!(
            parse_interval("99999999999999999w"),
            Err(StoreError::InvalidInterval { .. })
        ));
    }

    #[test]
    fn format_interval_roundtrip() {
        assert_eq!(format_interval(60), "1m");
        assert_eq!(format_interval(300), "5m");
        assert_eq!(format_interval(3600), "1h");
        assert_eq!(format_interval(86400), "1d");
        assert_eq!(format_interval(604_800), "1w");
        assert_eq!(format_interval(90), "90s");
        // Zero is a lag, not a week: every modulus divides it.
        assert_eq!(format_interval(0), "0s");
    }

    #[test]
    fn run_cols_prefixes_every_column() {
        let cols = run_cols("r.");
        assert!(cols.starts_with("r.id, r.schedule_id"));
        assert!(cols.ends_with("r.window_kind"));
        assert!(!cols.contains(" ,"));
        assert_eq!(cols.split(", ").count(), RUN_COLS.split(',').count());
    }

    #[test]
    fn schedule_cols_as_aliases_every_column() {
        let cols = schedule_cols_as("s.", "s_");
        assert!(cols.starts_with("s.id AS s_id, s.saved_query_id AS s_saved_query_id"));
        assert!(cols.ends_with("s.updated_at AS s_updated_at"));
        assert_eq!(cols.split(", ").count(), SCHEDULE_COLS.split(',').count());
    }

    #[test]
    fn schedule_cols_prefixes_every_column() {
        let cols = schedule_cols("s.");
        assert!(cols.starts_with("s.id, s.saved_query_id"));
        assert!(cols.ends_with("s.updated_at"));
        assert!(cols.contains("s.window_kind, s.window_secs"));
        assert!(!cols.contains(" ,"));
        assert_eq!(cols.split(", ").count(), SCHEDULE_COLS.split(',').count());
    }

    #[test]
    fn exhausted_compares_the_spend_with_the_cap() {
        let now = fixed_clock();
        let schedule = |max_runs, runs_claimed| Schedule {
            id: 1,
            saved_query_id: 1,
            key_id: 1,
            interval_secs: 3600,
            max_runs,
            runs_claimed,
            enabled: true,
            window: None,
            lag_secs: 0,
            covered_through: None,
            next_fire_at: now,
            created_at: now,
            updated_at: now,
        };
        for (max_runs, runs_claimed, exhausted) in [
            (None, 0, false),
            (None, u64::MAX, false),
            (Some(0), 0, true),
            (Some(3), 2, false),
            (Some(3), 3, true),
            (Some(3), 5, true),
        ] {
            assert_eq!(
                schedule(max_runs, runs_claimed).exhausted(),
                exhausted,
                "max_runs={max_runs:?} runs_claimed={runs_claimed}"
            );
        }
    }

    /// Every run column reachable through the embedded `last_run` of a
    /// schedule response. `LATEST_RUN_COLS` is a hand-written alias list, so
    /// a column added to `RUN_COLS` alone would decode as missing there —
    /// silently, for exactly one of the two ways a run is read.
    #[test]
    fn latest_run_cols_carries_every_run_column() {
        for col in RUN_COLS.split(',').map(str::trim) {
            assert!(
                LATEST_RUN_COLS.contains(&format!("lr.{col} ")),
                "LATEST_RUN_COLS is missing lr.{col}"
            );
            assert!(
                LATEST_RUN_COLS.contains(&format!("AS r_{col}")),
                "LATEST_RUN_COLS is missing the r_{col} alias"
            );
        }
    }
}
