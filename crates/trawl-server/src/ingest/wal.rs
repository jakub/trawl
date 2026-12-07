// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Write-ahead log for crash-safe event ingestion.
//!
//! Ingest writes one WAL file per `(env, service)` batch; compaction later
//! converts those files to parquet. [`WalWriter::write_batch`] carries the
//! durability sequence and the reason for each step.

use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
use std::time::SystemTime;

use parking_lot::Mutex;

use super::publication_marker;
use crate::error::CauseKind;

/// How many names one write tries before it gives up. Every fresh name
/// carries the next nonce; the bound keeps a write from looping.
const MAX_NAME_ATTEMPTS: usize = 8;

/// Helper threads one batch may use to stage its groups, besides the
/// calling thread.
const HELPERS_PER_REQUEST: usize = 15;

/// Staging helper threads the process may run at once, across batches.
const HELPERS_PER_PROCESS: usize = 64;

static HELPER_BUDGET: HelperBudget = HelperBudget::new(HELPERS_PER_PROCESS);

/// The nonce of the next generated WAL name. Names repeat only when 65536
/// of them share one millisecond.
static NEXT_NONCE: AtomicU16 = AtomicU16::new(0);

/// A WAL write that was not acknowledged.
///
/// The variant tells the caller whether the batch's bytes may still reach
/// compaction, which decides whether writing them again is safe.
#[derive(Debug, thiserror::Error)]
pub enum WalWriteError {
    /// No file from this write remains under a `.ndjson` name, and none can
    /// come back. The write failed before its final name was linked, or its
    /// directory fsync failed and the name was withdrawn by an unlink whose
    /// own directory fsync succeeded. Writing the same events again cannot
    /// duplicate them.
    #[error("{0}")]
    NotPublished(#[source] std::io::Error),
    /// The directory fsync failed after the final name was linked, and the
    /// name could not be withdrawn durably: the unlink failed, or the
    /// directory fsync after it did. The file stays under its final name,
    /// where compaction will merge it, or a power loss may bring the name
    /// back for compaction or the next boot to find. Writing the same events
    /// again could duplicate them.
    #[error(
        "{sync}; withdrawing {} failed or is not durable ({withdraw}), so compaction may still merge it",
        path.display()
    )]
    LeftVisible {
        path: PathBuf,
        #[source]
        sync: std::io::Error,
        /// The unlink's error, or that of the directory fsync after it.
        withdraw: std::io::Error,
    },
}

impl WalWriteError {
    /// Whether the unacknowledged file may still reach compaction: it is
    /// visible now, or a power loss may restore it.
    pub fn left_visible(&self) -> bool {
        matches!(self, Self::LeftVisible { .. })
    }

    pub fn cause_kind(&self) -> CauseKind {
        match self {
            Self::NotPublished(e) | Self::LeftVisible { sync: e, .. } => CauseKind::of_io(e),
        }
    }

    pub fn withdraw_cause_kind(&self) -> Option<CauseKind> {
        match self {
            Self::NotPublished(_) => None,
            Self::LeftVisible { withdraw, .. } => Some(CauseKind::of_io(withdraw)),
        }
    }
}

impl From<std::io::Error> for WalWriteError {
    fn from(error: std::io::Error) -> Self {
        Self::NotPublished(error)
    }
}

/// A WAL file name as [`WalWriter`] produces it:
/// `{service}_{unix_millis}_{4 lowercase hex}.ndjson`.
///
/// The service is carried verbatim. It was validated at ingest (ADR-0009),
/// so a service holding `_` stays unambiguous: the millis and the nonce
/// are the last two `_`-separated fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalName {
    pub service: String,
    /// Milliseconds since the Unix epoch when the writer named the file.
    pub millis: u64,
    /// Drawn from a process-wide counter, so writes within one millisecond
    /// get distinct names.
    pub nonce: u16,
}

impl WalName {
    /// Parse a file name the writer could have produced, and nothing else.
    pub fn parse(file_name: &str) -> Option<Self> {
        let stem = file_name.strip_suffix(".ndjson")?;
        let (rest, nonce) = stem.rsplit_once('_')?;
        let (service, millis) = rest.rsplit_once('_')?;
        let name = Self {
            service: service.to_owned(),
            millis: millis.parse().ok()?,
            nonce: u16::from_str_radix(nonce, 16).ok()?,
        };
        // Integer parsing also accepts a sign, leading zeros and uppercase
        // hex, none of which the writer produces.
        (trawl_config::is_valid_service_name(&name.service) && name.file_name() == file_name)
            .then_some(name)
    }

    pub fn file_name(&self) -> String {
        format!("{}.ndjson", self.stem())
    }

    fn tmp_file_name(&self) -> String {
        format!("{}.tmp", self.stem())
    }

    fn stem(&self) -> String {
        format!("{}_{}_{:04x}", self.service, self.millis, self.nonce)
    }
}

/// Append `map` to `out` as one WAL line: its compact JSON, then `\n`.
///
/// This is the WAL's one line format. Every writer of WAL lines encodes
/// through here, because hydration (ADR-0041) accepts a line only if it
/// encodes back to the same bytes. On error `out` may hold part of the
/// line, and the caller truncates it.
pub(crate) fn encode_line(
    map: &serde_json::Map<String, serde_json::Value>,
    out: &mut Vec<u8>,
) -> serde_json::Result<()> {
    serde_json::to_writer(&mut *out, map)?;
    out.push(b'\n');
    Ok(())
}

/// A directory's `(device, inode)`, which tells a recreated directory apart
/// from the one whose entry was synced.
type DirIdentity = (u64, u64);

type Outcome = Result<PathBuf, WalWriteError>;

/// The groups of one env in a batch, in request order.
#[derive(Debug)]
struct EnvBatch<'a> {
    env: &'a str,
    dir: PathBuf,
    groups: Vec<usize>,
}

/// Staging helper slots shared by every batch in the process. Taking slots
/// never waits: a batch that finds none stages on its own thread.
#[derive(Debug)]
struct HelperBudget {
    free: AtomicUsize,
    #[cfg(test)]
    capacity: usize,
}

impl HelperBudget {
    const fn new(slots: usize) -> Self {
        Self {
            free: AtomicUsize::new(slots),
            #[cfg(test)]
            capacity: slots,
        }
    }

    /// Take up to `wanted` free slots, possibly none.
    fn take(&self, wanted: usize) -> HelperSlots<'_> {
        let count = self
            .free
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |free| {
                (free > 0).then(|| free - free.min(wanted))
            })
            .map_or(0, |free| free.min(wanted));
        HelperSlots {
            budget: self,
            count,
        }
    }
}

/// Slots one batch took from a [`HelperBudget`], given back on drop.
#[derive(Debug)]
struct HelperSlots<'a> {
    budget: &'a HelperBudget,
    count: usize,
}

impl Drop for HelperSlots<'_> {
    fn drop(&mut self) {
        if self.count > 0 {
            self.budget.free.fetch_add(self.count, Ordering::AcqRel);
        }
    }
}

/// One batch's staging jobs, shared by the calling thread and its helpers,
/// each taking the next unstaged job. It reaches no writer state: helpers
/// must not log, count or lock, because the batch's log context and metrics
/// recorder belong to the calling thread.
#[derive(Debug)]
struct Wave<'a> {
    jobs: &'a [StageJob<'a>],
    next: AtomicUsize,
    #[cfg(any(test, feature = "test-support"))]
    barrier: Option<StageBarrier>,
    #[cfg(test)]
    panic_in_helpers: bool,
}

impl Wave<'_> {
    /// Stage jobs until none is left, returning each with its position.
    fn stage(&self) -> Vec<(usize, Result<StagingFile, StageError>)> {
        let mut staged = Vec::new();
        loop {
            let position = self.next.fetch_add(1, Ordering::Relaxed);
            let Some(job) = self.jobs.get(position) else {
                return staged;
            };
            staged.push((
                position,
                WalWriter::stage_as(StageRun {
                    job,
                    #[cfg(any(test, feature = "test-support"))]
                    barrier: self.barrier.as_ref(),
                }),
            ));
        }
    }
}

/// Holds the first `parties` staging jobs of a batch at one point of
/// `stage_as` until all of them have reached it, then lets every later job
/// through. Under `cfg(test)` that point is inside the traced file's
/// `sync_all`, so every held stager is inside its fsync call at once; a
/// stager that fails before its fsync arrives when its file is dropped. Under
/// the `test-support` feature alone it is after the events are written.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug)]
struct StageBarrier {
    parties: usize,
    arrived: Mutex<usize>,
    all_arrived: parking_lot::Condvar,
}

#[cfg(any(test, feature = "test-support"))]
impl StageBarrier {
    fn arrive(&self) {
        if let Some((seen, parties)) = self.arrive_timed_out() {
            panic!("only {seen} of {parties} WAL stagers started within 10 s");
        }
    }

    fn arrive_timed_out(&self) -> Option<(usize, usize)> {
        let mut arrived = self.arrived.lock();
        *arrived += 1;
        if *arrived >= self.parties {
            self.all_arrived.notify_all();
            return None;
        }
        let wait = self.all_arrived.wait_while_for(
            &mut arrived,
            |arrived| *arrived < self.parties,
            std::time::Duration::from_secs(10),
        );
        wait.timed_out().then_some((*arrived, self.parties))
    }
}

#[cfg(test)]
type StageFile<'a> = stage_trace::TracedFile<'a>;
#[cfg(not(test))]
type StageFile<'a> = File;

#[cfg(test)]
mod stage_trace {
    use std::cell::Cell;
    use std::fs::File;
    use std::io::Write;
    use std::path::{Path, PathBuf};

    use parking_lot::Mutex;

    use super::StageBarrier;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Step {
        Synced,
        Linked,
    }

    static TRACE: Mutex<Vec<(Step, PathBuf)>> = Mutex::new(Vec::new());

    pub(super) fn len() -> usize {
        TRACE.lock().len()
    }

    pub(super) fn since(start: usize, root: &Path) -> Vec<(Step, PathBuf)> {
        TRACE.lock()[start..]
            .iter()
            .filter(|(_, path)| path.starts_with(root))
            .cloned()
            .collect()
    }

    pub(super) fn linked(tmp: &Path) {
        TRACE.lock().push((Step::Linked, tmp.to_owned()));
    }

    pub(super) struct TracedFile<'a> {
        inner: File,
        path: PathBuf,
        barrier: Cell<Option<&'a StageBarrier>>,
    }

    impl<'a> TracedFile<'a> {
        pub(super) fn new(inner: File, path: PathBuf, barrier: Option<&'a StageBarrier>) -> Self {
            Self {
                inner,
                path,
                barrier: Cell::new(barrier),
            }
        }

        pub(super) fn sync_all(&self) -> std::io::Result<()> {
            if let Some(barrier) = self.barrier.take() {
                barrier.arrive();
            }
            self.inner.sync_all()?;
            TRACE.lock().push((Step::Synced, self.path.clone()));
            Ok(())
        }
    }

    impl Drop for TracedFile<'_> {
        fn drop(&mut self) {
            if let Some(barrier) = self.barrier.take() {
                let _ = barrier.arrive_timed_out();
            }
        }
    }

    impl Write for TracedFile<'_> {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.inner.write(buf)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            self.inner.flush()
        }
    }
}

#[cfg(test)]
const HELPER_PANIC_AT: &str = "injected panic in a WAL staging helper that owns ";

#[cfg(test)]
thread_local! {
    static PANIC_BEFORE_FSYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// One group's staging work. It holds no reference to the writer.
#[derive(Debug)]
struct StageJob<'a> {
    group: usize,
    tmp: PathBuf,
    events: &'a [u8],
    #[cfg(test)]
    fault: Option<StageFault>,
}

/// One staging attempt: a job and, under test or test-support, the barrier
/// its attempt arrives at.
#[derive(Clone, Copy)]
struct StageRun<'a> {
    job: &'a StageJob<'a>,
    #[cfg(any(test, feature = "test-support"))]
    barrier: Option<&'a StageBarrier>,
}

#[derive(Debug)]
enum StageError {
    /// The staging name is taken.
    Taken(std::io::Error),
    Failed(std::io::Error),
}

impl StageError {
    fn into_io(self) -> std::io::Error {
        match self {
            Self::Taken(e) | Self::Failed(e) => e,
        }
    }
}

/// A staging file this writer created. Dropping it removes the file, unless
/// [`StagingFile::into_path`] has taken the name over.
#[derive(Debug)]
struct StagingFile {
    path: PathBuf,
    armed: bool,
}

impl StagingFile {
    fn path(&self) -> &Path {
        &self.path
    }

    fn into_path(mut self) -> PathBuf {
        self.armed = false;
        std::mem::take(&mut self.path)
    }
}

impl Drop for StagingFile {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// A copy of `error` for each group one shared failure rejects. The copy
/// keeps the error's kind, so each group's `cause_kind` stays correct.
fn copy_error(error: &std::io::Error) -> std::io::Error {
    match error.raw_os_error() {
        Some(code) => std::io::Error::from_raw_os_error(code),
        None => std::io::Error::new(error.kind(), error.to_string()),
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StageFault {
    Write,
    Fsync,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WithdrawFault {
    Fail,
    /// Remove the file before the withdrawal's unlink, which then fails
    /// with `NotFound`.
    Vanish,
}

/// The process-wide order in which WAL files were acknowledged, for tests
/// that check write order. Filename millis tie within a millisecond, and
/// tmpfs mtimes tie on its coarse clock.
#[cfg(test)]
static ACK_ORDER: std::sync::LazyLock<Mutex<HashMap<PathBuf, u64>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

#[cfg(test)]
pub(crate) fn ack_sequence_for_test(path: &Path) -> Option<u64> {
    ACK_ORDER.lock().get(path).copied()
}

#[derive(Debug)]
pub struct WalWriter {
    wal_dir: PathBuf,
    /// Environment directories whose entry in `wal_dir` this process has
    /// made durable, keyed by env and holding that directory's identity.
    /// An env is recorded only after the root fsync succeeds, so racing
    /// first writers both sync. A writer that creates the directory clears
    /// the record under this lock before anyone else can see the new
    /// directory, and a writer that finds a directory whose identity is not
    /// the recorded one syncs the root itself.
    durable_envs: Mutex<HashMap<String, DirIdentity>>,
    #[cfg(any(test, feature = "test-support"))]
    failing_directory_syncs: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    fail_next_withdraw: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    fail_next_tmp_unlink: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    forced_names: Mutex<std::collections::VecDeque<WalName>>,
    #[cfg(test)]
    synced_dirs: Mutex<Vec<PathBuf>>,
    #[cfg(test)]
    synced_listings: Mutex<Vec<(PathBuf, Vec<String>)>>,
    #[cfg(test)]
    stage_faults: Mutex<HashMap<(String, String), StageFault>>,
    #[cfg(test)]
    withdraw_faults: Mutex<HashMap<(String, String), WithdrawFault>>,
    /// Parks the next write that creates an env directory, after the
    /// creation and before its root sync: the write waits on the barrier
    /// once to say it is parked and once more to resume.
    #[cfg(test)]
    pause_after_create: Mutex<Option<std::sync::Arc<std::sync::Barrier>>>,
    #[cfg(test)]
    panic_after_writes: std::sync::atomic::AtomicUsize,
    #[cfg(any(test, feature = "test-support"))]
    stage_barrier: Mutex<Option<StageBarrier>>,
    #[cfg(test)]
    panic_in_helpers: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    helpers_spawned: AtomicUsize,
}

impl WalWriter {
    pub fn new(wal_dir: PathBuf) -> Self {
        Self {
            wal_dir,
            durable_envs: Mutex::new(HashMap::new()),
            #[cfg(any(test, feature = "test-support"))]
            failing_directory_syncs: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            fail_next_withdraw: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            fail_next_tmp_unlink: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            forced_names: Mutex::new(std::collections::VecDeque::new()),
            #[cfg(test)]
            synced_dirs: Mutex::new(Vec::new()),
            #[cfg(test)]
            synced_listings: Mutex::new(Vec::new()),
            #[cfg(test)]
            stage_faults: Mutex::new(HashMap::new()),
            #[cfg(test)]
            withdraw_faults: Mutex::new(HashMap::new()),
            #[cfg(test)]
            pause_after_create: Mutex::new(None),
            #[cfg(test)]
            panic_after_writes: std::sync::atomic::AtomicUsize::new(usize::MAX),
            #[cfg(any(test, feature = "test-support"))]
            stage_barrier: Mutex::new(None),
            #[cfg(test)]
            panic_in_helpers: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            helpers_spawned: AtomicUsize::new(0),
        }
    }

    /// Create `wal_dir` if it is missing, then fsync every ancestor of it
    /// on its mount, once per boot, whether or not this process
    /// created it ([`crate::epoch::sync_ancestor_chain`]). An `Err` means
    /// the root may not survive a power loss, so nothing may be
    /// acknowledged into it.
    pub fn ensure_dir(&self) -> std::io::Result<()> {
        self.create_dir_all_durably(&self.wal_dir)?;
        crate::epoch::sync_ancestor_chain(&self.wal_dir, crate::epoch::mount_root, |dir| {
            self.sync_or_count(dir)
        })
    }

    pub fn dir(&self) -> &Path {
        &self.wal_dir
    }

    /// Write one group as a batch of one: see [`WalWriter::write_batch`].
    pub fn write(&self, env: &str, service: &str, events: &[u8]) -> Result<PathBuf, WalWriteError> {
        self.write_batch(&[(env, service, events)])
            .pop()
            .expect("a batch has one outcome per group")
    }

    /// Write `(env, service, events)` groups durably, each under a name no
    /// other file holds, and return one outcome per group in input order.
    /// `Ok` is that group's acknowledgement: every step but its `.tmp`
    /// unlink, directory fsyncs included, has succeeded.
    ///
    /// Each env directory is made durable in the WAL root first, and a
    /// failure there rejects every group of that env. Each group is then
    /// staged in a new `.tmp` whose data is fsynced, linked under a free
    /// `.ndjson` name, and its `.tmp` unlinked. Each env directory that
    /// received a link is fsynced once, after all of its links. A group that
    /// fails before its link fails alone.
    ///
    /// The fsync *before* the link prevents a torn write: without it the
    /// link can be journaled before the data blocks reach the device, so a
    /// hard kill / power loss leaves a full-length `.ndjson` of NUL bytes
    /// that head-of-line-blocks compaction.
    ///
    /// The writer never replaces an existing file (ADR-0041). The final name is
    /// published with a hard link, which fails on an existing entry where a
    /// rename would replace it.
    ///
    /// The groups are staged at the same time: the calling thread and up to
    /// `HELPERS_PER_REQUEST` helper threads, as many as the process-wide
    /// `HELPER_BUDGET` has free, each create, write, fsync and close one file
    /// at a time. A helper that panics fails the whole batch before anything is
    /// linked, so a retry duplicates nothing.
    pub fn write_batch(
        &self,
        groups: &[(&str, &str, &[u8])],
    ) -> Vec<Result<PathBuf, WalWriteError>> {
        self.write_batch_using(groups, &HELPER_BUDGET)
    }

    fn write_batch_using(
        &self,
        groups: &[(&str, &str, &[u8])],
        budget: &HelperBudget,
    ) -> Vec<Outcome> {
        let mut outcomes: Vec<Option<Outcome>> = groups.iter().map(|_| None).collect();
        let envs = self.ready_envs(groups, &mut outcomes);

        let mut env_of: Vec<Option<&EnvBatch<'_>>> = vec![None; groups.len()];
        for batch in &envs {
            for &group in &batch.groups {
                env_of[group] = Some(batch);
            }
        }
        let mut names: Vec<Option<WalName>> = vec![None; groups.len()];
        let mut jobs = Vec::new();
        for (group, &(_, service, events)) in groups.iter().enumerate() {
            let Some(batch) = env_of[group] else {
                continue;
            };
            match self.next_name(service) {
                Ok(name) => {
                    jobs.push(StageJob {
                        group,
                        tmp: batch.dir.join(name.tmp_file_name()),
                        events,
                        #[cfg(test)]
                        fault: self
                            .stage_faults
                            .lock()
                            .remove(&(batch.env.to_owned(), service.to_owned())),
                    });
                    names[group] = Some(name);
                }
                Err(e) => outcomes[group] = Some(Err(e.into())),
            }
        }

        let first_attempts = self.stage_wave(&jobs, budget);
        let mut staged: Vec<Option<StagingFile>> = groups.iter().map(|_| None).collect();
        for (mut job, first) in jobs.into_iter().zip(first_attempts) {
            let Some(name) = names[job.group].as_mut() else {
                continue;
            };
            match self.restage_taken(&mut job, name, first) {
                Ok(file) => staged[job.group] = Some(file),
                Err(e) => outcomes[job.group] = Some(Err(e.into())),
            }
        }

        for batch in &envs {
            let mut linked = Vec::new();
            for &group in &batch.groups {
                let (Some(file), Some(name)) = (staged[group].take(), names[group].take()) else {
                    continue;
                };
                match self.link_free_name(&batch.dir, name, file.path()) {
                    Ok(path) => {
                        self.release_tmp(file);
                        linked.push((group, path));
                    }
                    Err(e) => outcomes[group] = Some(Err(e.into())),
                }
            }
            self.commit_env(&batch.dir, linked, &mut outcomes);
        }

        outcomes
            .into_iter()
            .map(|outcome| outcome.expect("every group has an outcome"))
            .collect()
    }

    /// Group `groups` by env in order of first appearance and make each env
    /// directory durable. Every group of an env that fails here is rejected.
    fn ready_envs<'a>(
        &self,
        groups: &[(&'a str, &str, &[u8])],
        outcomes: &mut [Option<Outcome>],
    ) -> Vec<EnvBatch<'a>> {
        let mut envs: Vec<EnvBatch<'a>> = Vec::new();
        for (group, &(env, _, _)) in groups.iter().enumerate() {
            match envs.iter_mut().find(|batch| batch.env == env) {
                Some(batch) => batch.groups.push(group),
                None => envs.push(EnvBatch {
                    env,
                    dir: self.wal_dir.join(env),
                    groups: vec![group],
                }),
            }
        }
        envs.retain(|batch| match self.ensure_env_dir(batch.env, &batch.dir) {
            Ok(()) => true,
            Err(e) => {
                for &group in &batch.groups {
                    outcomes[group] = Some(Err(WalWriteError::NotPublished(copy_error(&e))));
                }
                false
            }
        });
        envs
    }

    /// Stage every job once, on this thread and on as many helper threads as
    /// `budget` grants, and return each job's attempt in job order.
    #[cfg_attr(
        not(any(test, feature = "test-support")),
        expect(
            clippy::unused_self,
            reason = "self holds the injected staging barrier only under test or test-support"
        )
    )]
    fn stage_wave(
        &self,
        jobs: &[StageJob<'_>],
        budget: &HelperBudget,
    ) -> Vec<Result<StagingFile, StageError>> {
        let wave = Wave {
            jobs,
            next: AtomicUsize::new(0),
            #[cfg(any(test, feature = "test-support"))]
            barrier: self.stage_barrier.lock().take(),
            #[cfg(test)]
            panic_in_helpers: self
                .panic_in_helpers
                .swap(false, std::sync::atomic::Ordering::Relaxed),
        };
        let slots =
            (jobs.len() > 1).then(|| budget.take((jobs.len() - 1).min(HELPERS_PER_REQUEST)));
        let helpers = slots.as_ref().map_or(0, |slots| slots.count);
        let (staged, panic) = if helpers == 0 {
            #[cfg(test)]
            self.helpers_spawned.store(0, Ordering::Relaxed);
            (wave.stage(), None)
        } else {
            std::thread::scope(|scope| {
                let handles: Vec<_> = (0..helpers)
                    .filter_map(|_| {
                        std::thread::Builder::new()
                            .name("wal-stage".to_owned())
                            .spawn_scoped(scope, || {
                                #[cfg(test)]
                                PANIC_BEFORE_FSYNC.set(wave.panic_in_helpers);
                                wave.stage()
                            })
                            .ok()
                    })
                    .collect();
                #[cfg(test)]
                self.helpers_spawned.store(handles.len(), Ordering::Relaxed);
                let mut staged = wave.stage();
                let mut panic = None;
                for handle in handles {
                    match handle.join() {
                        Ok(theirs) => staged.extend(theirs),
                        Err(payload) => {
                            panic.get_or_insert(payload);
                        }
                    }
                }
                (staged, panic)
            })
        };
        if let Some(payload) = panic {
            drop(staged);
            drop(slots);
            std::panic::resume_unwind(payload);
        }
        let mut by_job: Vec<Option<Result<StagingFile, StageError>>> =
            jobs.iter().map(|_| None).collect();
        for (position, attempt) in staged {
            by_job[position] = Some(attempt);
        }
        by_job
            .into_iter()
            .map(|attempt| attempt.expect("every job was staged once"))
            .collect()
    }

    /// Stage `job.events` in a new `job.tmp` and fsync them. The file is
    /// created exclusively, so another writer's staging file, or one a crash
    /// left behind, is never truncated. A staging file whose write or fsync
    /// fails is removed.
    fn stage_as(run: StageRun<'_>) -> Result<StagingFile, StageError> {
        let job = run.job;
        let file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&job.tmp)
        {
            Ok(file) => file,
            Err(e) => {
                #[cfg(any(test, feature = "test-support"))]
                if let Some(barrier) = run.barrier {
                    barrier.arrive();
                }
                return Err(if e.kind() == std::io::ErrorKind::AlreadyExists {
                    StageError::Taken(e)
                } else {
                    StageError::Failed(e)
                });
            }
        };
        #[cfg(test)]
        let file = stage_trace::TracedFile::new(file, job.tmp.clone(), run.barrier);
        let mut file = file;
        // Armed only after `create_new`, so it never removes a name this
        // call did not create.
        let staged = StagingFile {
            path: job.tmp.clone(),
            armed: true,
        };
        let filled = Self::fill(&mut file, run);
        drop(file);
        filled.map(|()| staged).map_err(StageError::Failed)
    }

    fn fill(file: &mut StageFile<'_>, run: StageRun<'_>) -> std::io::Result<()> {
        let job = run.job;
        #[cfg(test)]
        if job.fault == Some(StageFault::Write) {
            return Err(std::io::Error::other("injected WAL staging write failure"));
        }
        let written = file.write_all(job.events);
        #[cfg(all(feature = "test-support", not(test)))]
        if let Some(barrier) = run.barrier {
            barrier.arrive();
        }
        written?;
        #[cfg(test)]
        if PANIC_BEFORE_FSYNC.get() {
            assert!(
                job.tmp.is_file(),
                "the panicking helper owns no staging file at {}",
                job.tmp.display()
            );
            panic!("{HELPER_PANIC_AT}{}", job.tmp.display());
        }
        #[cfg(test)]
        if job.fault == Some(StageFault::Fsync) {
            return Err(std::io::Error::other("injected WAL staging fsync failure"));
        }
        file.sync_all()
    }

    /// Settle a group's first staging attempt: a taken `.tmp` name gets a
    /// fresh name, up to [`MAX_NAME_ATTEMPTS`] names.
    fn restage_taken(
        &self,
        job: &mut StageJob<'_>,
        name: &mut WalName,
        first: Result<StagingFile, StageError>,
    ) -> std::io::Result<StagingFile> {
        let mut attempt = first;
        for _ in 1..MAX_NAME_ATTEMPTS {
            if !matches!(attempt, Err(StageError::Taken(_))) {
                break;
            }
            *name = self.next_name(&name.service)?;
            job.tmp.set_file_name(name.tmp_file_name());
            attempt = Self::stage_as(StageRun {
                job,
                #[cfg(any(test, feature = "test-support"))]
                barrier: None,
            });
        }
        attempt.map_err(StageError::into_io)
    }

    /// Unlink a linked group's staging file. The final name holds the batch
    /// now, and the env directory sync after the links covers this unlink
    /// too.
    fn release_tmp(&self, staged: StagingFile) {
        let tmp_path = staged.into_path();
        if let Err(e) = self.unlink_tmp(&tmp_path) {
            tracing::debug!(
                event_type = "wal_tmp_unlink_failed",
                path = %tmp_path.display(),
                error = %e,
                "WAL staging file could not be removed after its link"
            );
            tracing::warn!(
                event_type = "wal_tmp_unlink_failed",
                path = %tmp_path.display(),
                cause_kind = CauseKind::of_io(&e).as_str(),
                "WAL staging file could not be removed after its link; it stays \
                 behind, and no WAL scan reads it"
            );
        }
    }

    /// fsync `env_dir` once so its links are durable, not just the files'
    /// data, and settle the outcome of every group `linked` into it.
    ///
    /// The links have already made the files visible to compaction, so a
    /// failed sync withdraws every one of them before rejecting their
    /// writes: an unacknowledged batch must not be merged, or the sender's
    /// retry would duplicate it. The unlinks are synced in turn; until that
    /// sync succeeds, a power loss can bring the names back, so only a group
    /// whose unlink succeeded and was made durable is `NotPublished`.
    fn commit_env(
        &self,
        env_dir: &Path,
        linked: Vec<(usize, PathBuf)>,
        outcomes: &mut [Option<Outcome>],
    ) {
        if linked.is_empty() {
            return;
        }
        let sync = match self.sync_directory(env_dir) {
            Ok(()) => {
                for (group, path) in linked {
                    #[cfg(test)]
                    self.acknowledged_for_test(&path);
                    outcomes[group] = Some(Ok(path));
                }
                return;
            }
            Err(sync) => sync,
        };
        Self::count_directory_sync_failure();
        let withdrawals: Vec<_> = linked.iter().map(|(_, path)| self.withdraw(path)).collect();
        let withdrawn = withdrawals.iter().filter(|w| w.is_ok()).count();
        let withdrawal_sync = (withdrawn > 0).then(|| self.sync_directory(env_dir));
        if let Some(Err(_)) = withdrawal_sync {
            Self::count_directory_sync_failure();
        }
        let withdrawal_sync_error = withdrawal_sync.as_ref().and_then(|r| r.as_ref().err());
        let cause_kind = CauseKind::of_io(&sync).as_str();
        let linked_files = linked.len();
        let withdrawal_durable = matches!(withdrawal_sync, Some(Ok(())));
        let withdrawal_sync_cause_kind =
            withdrawal_sync_error.map(|e| CauseKind::of_io(e).as_str());
        tracing::debug!(
            event_type = "wal_dir_fsync_failed",
            dir = %env_dir.display(),
            cause_kind,
            linked_files,
            withdrawn_files = withdrawn,
            withdrawal_durable,
            withdrawal_sync_cause_kind,
            error = %sync,
            withdrawal_sync_error = withdrawal_sync_error.map(tracing::field::display),
            "WAL directory fsync failed; every write linked into it is rejected"
        );
        // `withdrawn_files` below `linked_files` means compaction can still
        // merge some files. `withdrawal_durable = false` means a power loss
        // may restore the withdrawn ones.
        tracing::warn!(
            event_type = "wal_dir_fsync_failed",
            dir = %env_dir.display(),
            cause_kind,
            linked_files,
            withdrawn_files = withdrawn,
            withdrawal_durable,
            withdrawal_sync_cause_kind,
            "WAL directory fsync failed; every write linked into it is rejected"
        );
        for ((group, path), withdrawal) in linked.into_iter().zip(withdrawals) {
            let durable = withdrawal
                .and_then(|()| withdrawal_sync_error.map_or(Ok(()), |e| Err(copy_error(e))));
            outcomes[group] = Some(Err(match durable {
                Ok(()) => WalWriteError::NotPublished(copy_error(&sync)),
                Err(withdraw) => WalWriteError::LeftVisible {
                    path,
                    sync: copy_error(&sync),
                    withdraw,
                },
            }));
        }
    }

    /// Link the staged file at `tmp_path` under a free final name, trying
    /// the staging file's own name first.
    fn link_free_name(
        &self,
        env_dir: &Path,
        mut name: WalName,
        tmp_path: &Path,
    ) -> std::io::Result<PathBuf> {
        for attempt in 1..=MAX_NAME_ATTEMPTS {
            if attempt > 1 {
                name = self.next_name(&name.service)?;
            }
            let file_name = name.file_name();
            if claimed_by_marker(env_dir, &name.service, &file_name)? {
                continue;
            }
            let final_path = env_dir.join(file_name);
            match std::fs::hard_link(tmp_path, &final_path) {
                Ok(()) => {
                    #[cfg(test)]
                    stage_trace::linked(tmp_path);
                    return Ok(final_path);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("no free WAL file name in {MAX_NAME_ATTEMPTS} attempts"),
        ))
    }

    #[cfg_attr(
        not(test),
        expect(
            clippy::unused_self,
            reason = "self holds the injected forced WAL names only under cfg(test)"
        )
    )]
    fn next_name(&self, service: &str) -> std::io::Result<WalName> {
        #[cfg(test)]
        if let Some(name) = self.forced_names.lock().pop_front() {
            return Ok(name);
        }
        Self::generate_filename(service)
    }

    /// Create `env_dir` if it is missing, and make its entry in `wal_dir`
    /// durable unless this process already synced this same directory. A
    /// file acknowledged into a directory whose own entry is lost on power
    /// failure is lost with it.
    ///
    /// Creation and the durability check share one lock, so a writer that
    /// finds a directory another writer just created, before that writer
    /// has synced the root, never sees the old directory's record. The
    /// identity check covers a directory removed and recreated outside this
    /// writer, unless the new directory reuses the old inode number.
    fn ensure_env_dir(&self, env: &str, env_dir: &Path) -> std::io::Result<()> {
        let identity = {
            let mut durable = self.durable_envs.lock();
            let created = match std::fs::create_dir(env_dir) {
                Ok(()) => true,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => false,
                // `wal_dir` itself is gone, so its entry and those of any
                // ancestors created with it need syncing too.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    self.create_dir_all_durably(env_dir)?;
                    true
                }
                Err(e) => return Err(e),
            };
            if created {
                durable.remove(env);
            }
            let identity = Self::dir_identity(env_dir)?;
            if durable.get(env) == Some(&identity) {
                return Ok(());
            }
            #[cfg(test)]
            if created {
                let pause = self.pause_after_create.lock().take();
                if let Some(barrier) = pause {
                    drop(durable);
                    barrier.wait();
                    barrier.wait();
                }
            }
            identity
        };
        if let Err(e) = self.sync_directory(&self.wal_dir) {
            Self::count_directory_sync_failure();
            tracing::debug!(
                event_type = "wal_dir_fsync_failed",
                dir = %self.wal_dir.display(),
                error = %e,
                "WAL directory fsync failed before the first write into this environment"
            );
            tracing::warn!(
                event_type = "wal_dir_fsync_failed",
                dir = %self.wal_dir.display(),
                cause_kind = CauseKind::of_io(&e).as_str(),
                "WAL directory fsync failed before the first write into this \
                 environment; the write is rejected"
            );
            return Err(e);
        }
        self.durable_envs.lock().insert(env.to_owned(), identity);
        Ok(())
    }

    fn create_dir_all_durably(&self, dir: &Path) -> std::io::Result<()> {
        crate::epoch::create_dir_all_durably(dir, |parent| self.sync_or_count(parent))
    }

    fn sync_or_count(&self, dir: &Path) -> std::io::Result<()> {
        self.sync_directory(dir).inspect_err(|e| {
            Self::count_directory_sync_failure();
            tracing::debug!(
                event_type = "wal_dir_fsync_failed",
                dir = %dir.display(),
                error = %e,
                "WAL directory fsync failed on the path to the WAL root"
            );
            tracing::warn!(
                event_type = "wal_dir_fsync_failed",
                dir = %dir.display(),
                cause_kind = CauseKind::of_io(e).as_str(),
                "WAL directory fsync failed on the path to the WAL root; \
                 nothing is acknowledged into the directories below it"
            );
        })
    }

    fn dir_identity(dir: &Path) -> std::io::Result<DirIdentity> {
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::metadata(dir)?;
        Ok((metadata.dev(), metadata.ino()))
    }

    fn count_directory_sync_failure() {
        metrics::counter!(crate::metrics::WAL_DURABILITY_FAILURES_TOTAL,
            "operation" => crate::metrics::WalDurabilityOperation::ParentDirectorySync.label())
        .increment(1);
    }

    #[cfg_attr(
        not(any(test, feature = "test-support")),
        expect(
            clippy::unused_self,
            reason = "self holds the injected directory-sync faults only under test or test-support"
        )
    )]
    fn sync_directory(&self, dir: &Path) -> std::io::Result<()> {
        #[cfg(test)]
        {
            self.synced_dirs.lock().push(dir.to_path_buf());
            self.synced_listings
                .lock()
                .push((dir.to_path_buf(), ndjson_names(dir)));
        }
        #[cfg(any(test, feature = "test-support"))]
        if self
            .failing_directory_syncs
            .fetch_update(
                std::sync::atomic::Ordering::Relaxed,
                std::sync::atomic::Ordering::Relaxed,
                |remaining| remaining.checked_sub(1),
            )
            .is_ok()
        {
            return Err(std::io::Error::other("injected WAL directory sync failure"));
        }
        File::open(dir).and_then(|d| d.sync_all())
    }

    #[cfg_attr(
        not(test),
        expect(
            clippy::unused_self,
            reason = "self holds the injected withdrawal fault only under cfg(test)"
        )
    )]
    fn withdraw(&self, path: &Path) -> std::io::Result<()> {
        #[cfg(test)]
        if self
            .fail_next_withdraw
            .swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            return Err(std::io::Error::other("injected WAL withdrawal failure"));
        }
        #[cfg(test)]
        match self.take_withdraw_fault(path) {
            Some(WithdrawFault::Fail) => {
                return Err(std::io::Error::other("injected WAL withdrawal failure"));
            }
            Some(WithdrawFault::Vanish) => std::fs::remove_file(path)?,
            None => {}
        }
        std::fs::remove_file(path)
    }

    #[cfg(test)]
    fn take_withdraw_fault(&self, path: &Path) -> Option<WithdrawFault> {
        let env = path.parent()?.file_name()?.to_str()?;
        let service = WalName::parse(path.file_name()?.to_str()?)?.service;
        self.withdraw_faults
            .lock()
            .remove(&(env.to_owned(), service))
    }

    #[cfg_attr(
        not(test),
        expect(
            clippy::unused_self,
            reason = "self holds the injected staging-file unlink fault only under cfg(test)"
        )
    )]
    fn unlink_tmp(&self, path: &Path) -> std::io::Result<()> {
        #[cfg(test)]
        if self
            .fail_next_tmp_unlink
            .swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            return Err(std::io::Error::other(
                "injected WAL staging file unlink failure",
            ));
        }
        std::fs::remove_file(path)
    }

    /// Fail this writer's next directory barrier: the parent sync after
    /// creating `wal_dir` or an ancestor, a boot sync of an ancestor of
    /// `wal_dir`, the `wal_dir` sync of a first
    /// write into an env, or the env directory sync after a link.
    #[cfg(any(test, feature = "test-support"))]
    pub fn fail_next_directory_sync_for_test(&self) {
        self.failing_directory_syncs
            .store(1, std::sync::atomic::Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn fail_next_directory_syncs_for_test(&self, count: usize) {
        self.failing_directory_syncs
            .store(count, std::sync::atomic::Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn take_synced_dirs_for_test(&self) -> Vec<PathBuf> {
        std::mem::take(&mut *self.synced_dirs.lock())
    }

    /// Each directory sync so far, with the sorted `.ndjson` names its
    /// directory held when the sync ran.
    #[cfg(test)]
    pub(crate) fn take_synced_listings_for_test(&self) -> Vec<(PathBuf, Vec<String>)> {
        std::mem::take(&mut *self.synced_listings.lock())
    }

    /// Fail the next staging of `service` in `env` at its write or fsync.
    #[cfg(test)]
    pub(crate) fn fail_stage_for_test(&self, env: &str, service: &str, fault: StageFault) {
        self.stage_faults
            .lock()
            .insert((env.to_owned(), service.to_owned()), fault);
    }

    /// Fault the next withdrawal of a file of `service` in `env`.
    #[cfg(test)]
    pub(crate) fn fail_withdraw_for_test(&self, env: &str, service: &str, fault: WithdrawFault) {
        self.withdraw_faults
            .lock()
            .insert((env.to_owned(), service.to_owned()), fault);
    }

    /// Hold the next batch's first `stagers` staging jobs until all of them
    /// have reached the same point, then release them. Under `cfg(test)` the
    /// point is inside each stager's fsync call, after its staging file is
    /// created and written, so the batch passes only if the fsyncs overlap.
    /// A stager that fails before its fsync arrives without it. Under the
    /// `test-support` feature alone the point is just before the fsync call.
    /// A stager still held after 10 s panics, which fails the batch.
    #[cfg(any(test, feature = "test-support"))]
    pub fn stage_barrier_for_test(&self, stagers: usize) {
        *self.stage_barrier.lock() = Some(StageBarrier {
            parties: stagers,
            arrived: Mutex::new(0),
            all_arrived: parking_lot::Condvar::new(),
        });
    }

    /// Make every helper thread of the next batch panic after writing its
    /// first job, before its fsync.
    #[cfg(test)]
    pub(crate) fn panic_in_helpers_for_test(&self) {
        self.panic_in_helpers
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// How many helper threads the last batch spawned.
    #[cfg(test)]
    pub(crate) fn helpers_spawned_for_test(&self) -> usize {
        self.helpers_spawned.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    fn acknowledged_for_test(&self, path: &Path) {
        let mut order = ACK_ORDER.lock();
        let sequence = order.len() as u64;
        order.insert(path.to_path_buf(), sequence);
        drop(order);
        let previous = self.panic_after_writes.fetch_update(
            Ordering::Relaxed,
            Ordering::Relaxed,
            |remaining| (remaining != usize::MAX).then(|| remaining.saturating_sub(1)),
        );
        assert_ne!(previous, Ok(1), "injected panic after durable WAL write");
    }

    #[cfg(test)]
    pub(crate) fn fail_next_withdraw_for_test(&self) {
        self.fail_next_withdraw
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn fail_next_tmp_unlink_for_test(&self) {
        self.fail_next_tmp_unlink
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Make the next names this writer tries `names`, in order, before any
    /// generated name. A write takes one for its staging file, whose name
    /// is also its first final name, and one per fresh name after that.
    #[cfg(test)]
    pub(crate) fn force_names_for_test(&self, names: impl IntoIterator<Item = WalName>) {
        self.forced_names.lock().extend(names);
    }

    #[cfg(test)]
    pub(crate) fn panic_after_writes_for_test(&self, count: usize) {
        assert!(count > 0);
        self.panic_after_writes
            .store(count, std::sync::atomic::Ordering::Relaxed);
    }

    fn generate_filename(service: &str) -> std::io::Result<WalName> {
        let millis = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_err(std::io::Error::other)?
            .as_millis();
        Ok(Self::name_at(
            service,
            u64::try_from(millis).map_err(std::io::Error::other)?,
        ))
    }

    fn name_at(service: &str, millis: u64) -> WalName {
        WalName {
            service: service.to_owned(),
            millis,
            nonce: NEXT_NONCE.fetch_add(1, Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
fn ndjson_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.ends_with(".ndjson"))
        .collect();
    names.sort();
    names
}

/// Whether the pending publication marker of `service` in `env_dir` lists
/// `file_name` among its consumed WAL files. A missing marker claims nothing.
/// The error names the service, not the path: it can reach the sender.
fn claimed_by_marker(env_dir: &Path, service: &str, file_name: &str) -> std::io::Result<bool> {
    let marker = env_dir.join(publication_marker::marker_file_name(service));
    let why = match publication_marker::read_marker(&marker) {
        Ok(marker) => return Ok(marker.wal_names().iter().any(|name| name == file_name)),
        Err(publication_marker::MarkerError::Missing) => return Ok(false),
        Err(publication_marker::MarkerError::Invalid(_)) => "is invalid",
        Err(publication_marker::MarkerError::Io(_)) => "cannot be read",
    };
    Err(std::io::Error::other(format!(
        "the pending publication marker of service {service:?} {why}, so the names it \
         claims are unknown; writes for the service are refused until the marker is resolved"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIR_SYNC_FAILURES: &str =
        "trawl_wal_durability_failures_total{operation=\"parent_directory_sync\"}";

    fn wal_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    pub(super) fn logged<T>(f: impl FnOnce() -> T) -> (T, String) {
        logged_at(tracing::Level::INFO, f)
    }

    fn logged_at<T>(level: tracing::Level, f: impl FnOnce() -> T) -> (T, String) {
        #[derive(Clone)]
        struct Sink(std::sync::Arc<Mutex<Vec<u8>>>);
        impl Write for Sink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let logs = std::sync::Arc::new(Mutex::new(Vec::new()));
        let sink = Sink(std::sync::Arc::clone(&logs));
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(level)
            .with_writer(move || sink.clone())
            .finish();
        let value = tracing::subscriber::with_default(subscriber, f);
        let text = String::from_utf8_lossy(&logs.lock()).into_owned();
        (value, text)
    }

    /// A writer whose `prod` env directory is already durable, so the next
    /// injected directory-sync failure hits the sync after the links.
    fn warm_writer(root: &Path) -> WalWriter {
        let writer = WalWriter::new(root.join("wal"));
        std::fs::remove_file(writer.write("prod", "warm", b"{}\n").unwrap()).unwrap();
        writer.take_synced_dirs_for_test();
        writer.take_synced_listings_for_test();
        writer
    }

    fn file_name(path: &Path) -> String {
        path.file_name().unwrap().to_str().unwrap().to_owned()
    }

    fn dir_fsync_warnings(logs: &str) -> Vec<&str> {
        logs.lines()
            .filter(|line| {
                line.contains("WARN") && line.contains("event_type=\"wal_dir_fsync_failed\"")
            })
            .collect()
    }

    fn outcome_kinds(outcomes: &[Outcome]) -> Vec<&'static str> {
        outcomes
            .iter()
            .map(|outcome| match outcome {
                Ok(_) => "acknowledged",
                Err(WalWriteError::NotPublished(_)) => "not_published",
                Err(WalWriteError::LeftVisible { .. }) => "left_visible",
            })
            .collect()
    }

    const PROD_ABC: [(&str, &str, &[u8]); 3] = [
        ("prod", "a", b"{\"id\":1}\n"),
        ("prod", "b", b"{\"id\":2}\n"),
        ("prod", "c", b"{\"id\":3}\n"),
    ];

    #[test]
    fn a_batch_syncs_each_env_directory_once() {
        let tmp = tempfile::tempdir().unwrap();
        let writer = warm_writer(tmp.path());
        let root = writer.dir().to_path_buf();
        let groups: [(&str, &str, &[u8]); 3] = [
            ("prod", "a", b"{\"id\":1}\n"),
            ("lab", "b", b"{\"id\":2}\n"),
            ("prod", "c", b"{\"id\":3}\n"),
        ];
        let paths: Vec<PathBuf> = writer
            .write_batch(&groups)
            .into_iter()
            .map(Result::unwrap)
            .collect();

        for (path, (env, _, events)) in paths.iter().zip(groups) {
            assert_eq!(path.parent().unwrap(), root.join(env));
            assert_eq!(std::fs::read(path).unwrap(), events);
        }
        let mut prod = vec![file_name(&paths[0]), file_name(&paths[2])];
        prod.sort();
        assert_eq!(
            writer.take_synced_listings_for_test(),
            [
                (root.clone(), Vec::new()),
                (root.join("prod"), prod.clone()),
                (root.join("lab"), vec![file_name(&paths[1])]),
            ],
            "the WAL root once for the new env, then each env directory once, \
             after all of its links"
        );
        assert_eq!(
            wal_names(&root.join("prod")),
            prod,
            "no staging file is left"
        );
    }

    #[test]
    fn a_batch_syncs_every_staged_file_before_linking_it() {
        use super::stage_trace::{Step, len, since};
        let tmp = tempfile::tempdir().unwrap();
        let writer = warm_writer(tmp.path());
        let root = writer.dir().to_path_buf();
        let groups: [(&str, &str, &[u8]); 4] = [
            ("prod", "a", b"{\"id\":1}\n"),
            ("lab", "b", b"{\"id\":2}\n"),
            ("prod", "c", b"{\"id\":3}\n"),
            ("lab", "d", b"{\"id\":4}\n"),
        ];
        let start = len();
        let outcomes = writer.write_batch(&groups);
        assert_eq!(outcome_kinds(&outcomes), ["acknowledged"; 4]);

        let trace = since(start, &root);
        let staged = |step: Step| -> Vec<&PathBuf> {
            let mut paths: Vec<_> = trace
                .iter()
                .filter(|(s, _)| *s == step)
                .map(|(_, path)| path)
                .collect();
            paths.sort();
            paths
        };
        let synced = staged(Step::Synced);
        assert_eq!(synced.len(), groups.len(), "{trace:?}");
        assert!(
            synced
                .iter()
                .all(|path| path.extension().is_some_and(|ext| ext == "tmp")),
            "{trace:?}"
        );
        assert_eq!(
            synced,
            staged(Step::Linked),
            "every staged file was linked, and only staged files"
        );
        for path in synced {
            let position = |step: Step| {
                trace
                    .iter()
                    .position(|(s, p)| *s == step && p == path)
                    .unwrap_or_else(|| panic!("{step:?} {path:?} is missing: {trace:?}"))
            };
            assert!(
                position(Step::Synced) < position(Step::Linked),
                "{path:?} was linked before it was synced: {trace:?}"
            );
        }
    }

    #[test]
    fn a_failed_env_sync_withdraws_every_linked_group() {
        use crate::metrics::test_support::sample;
        let recorder = crate::metrics::prometheus_builder().build_recorder();
        let handle = recorder.handle();
        metrics::with_local_recorder(&recorder, || {
            crate::metrics::init_operational_alert_metrics();
            let tmp = tempfile::tempdir().unwrap();
            let writer = warm_writer(tmp.path());
            let env_dir = writer.dir().join("prod");

            writer.fail_next_directory_sync_for_test();
            let (outcomes, logs) =
                logged_at(tracing::Level::DEBUG, || writer.write_batch(&PROD_ABC));

            assert_eq!(outcome_kinds(&outcomes), ["not_published"; 3]);
            let listings = writer.take_synced_listings_for_test();
            assert_eq!(listings.len(), 2, "{listings:?}");
            assert_eq!(listings[0].0, env_dir);
            assert_eq!(listings[0].1.len(), 3, "one sync after all three links");
            assert_eq!(
                listings[1],
                (env_dir.clone(), Vec::new()),
                "every link was unlinked before the directory was synced once more"
            );
            assert!(wal_names(&env_dir).is_empty(), "nothing remains");
            assert_eq!(sample(&handle, DIR_SYNC_FAILURES), 1);
            let warnings = dir_fsync_warnings(&logs);
            assert_eq!(warnings.len(), 1, "{logs}");
            let debug: Vec<_> = logs
                .lines()
                .filter(|line| {
                    line.contains("DEBUG") && line.contains("event_type=\"wal_dir_fsync_failed\"")
                })
                .collect();
            assert_eq!(debug.len(), 1, "{logs}");
            for field in [
                "cause_kind=",
                "linked_files=3",
                "withdrawn_files=3",
                "withdrawal_durable=true",
            ] {
                assert!(warnings[0].contains(field), "{field}: {}", warnings[0]);
                assert!(debug[0].contains(field), "{field}: {}", debug[0]);
            }
            assert!(debug[0].contains(" error="), "{}", debug[0]);
            assert!(!warnings[0].contains(" error="), "{}", warnings[0]);
        });
    }

    #[test]
    fn batch_withdrawal_outcomes() {
        use crate::metrics::test_support::sample;
        let recorder = crate::metrics::prometheus_builder().build_recorder();
        let handle = recorder.handle();
        metrics::with_local_recorder(&recorder, || {
            crate::metrics::init_operational_alert_metrics();
            let tmp = tempfile::tempdir().unwrap();
            let writer = warm_writer(tmp.path());
            let env_dir = writer.dir().join("prod");
            let warning = |logs: &str| {
                let warnings = dir_fsync_warnings(logs);
                assert_eq!(warnings.len(), 1, "{logs}");
                warnings[0].to_owned()
            };

            writer.fail_next_directory_sync_for_test();
            writer.fail_withdraw_for_test("prod", "b", WithdrawFault::Fail);
            let (outcomes, logs) = logged(|| writer.write_batch(&PROD_ABC));
            assert_eq!(
                outcome_kinds(&outcomes),
                ["not_published", "left_visible", "not_published"]
            );
            let Err(WalWriteError::LeftVisible { path, .. }) = &outcomes[1] else {
                unreachable!()
            };
            assert_eq!(wal_names(&env_dir), [file_name(path)]);
            assert_eq!(
                writer.take_synced_dirs_for_test(),
                [env_dir.clone(), env_dir.clone()]
            );
            assert_eq!(sample(&handle, DIR_SYNC_FAILURES), 1);
            let line = warning(&logs);
            for field in [
                "linked_files=3",
                "withdrawn_files=2",
                "withdrawal_durable=true",
            ] {
                assert!(line.contains(field), "{field}: {line}");
            }
            std::fs::remove_file(path).unwrap();

            writer.fail_next_directory_sync_for_test();
            writer.fail_withdraw_for_test("prod", "c", WithdrawFault::Vanish);
            let outcomes = writer.write_batch(&PROD_ABC);
            assert_eq!(
                outcome_kinds(&outcomes),
                ["not_published", "not_published", "left_visible"]
            );
            let Err(WalWriteError::LeftVisible { withdraw, .. }) = &outcomes[2] else {
                unreachable!()
            };
            assert_eq!(withdraw.kind(), std::io::ErrorKind::NotFound);
            assert!(wal_names(&env_dir).is_empty());
            assert_eq!(
                writer.take_synced_dirs_for_test(),
                [env_dir.clone(), env_dir.clone()]
            );
            assert_eq!(sample(&handle, DIR_SYNC_FAILURES), 2);

            writer.fail_next_directory_syncs_for_test(2);
            let (outcomes, logs) = logged(|| writer.write_batch(&PROD_ABC));
            assert_eq!(outcome_kinds(&outcomes), ["left_visible"; 3]);
            assert!(
                wal_names(&env_dir).is_empty(),
                "the unlinks ran, but a power loss may undo them"
            );
            assert_eq!(
                writer.take_synced_dirs_for_test(),
                [env_dir.clone(), env_dir.clone()]
            );
            assert_eq!(
                sample(&handle, DIR_SYNC_FAILURES),
                4,
                "both syncs of this batch failed"
            );
            let line = warning(&logs);
            for field in ["withdrawn_files=3", "withdrawal_durable=false"] {
                assert!(line.contains(field), "{field}: {line}");
            }

            writer.fail_next_directory_sync_for_test();
            for (_, service, _) in PROD_ABC {
                writer.fail_withdraw_for_test("prod", service, WithdrawFault::Fail);
            }
            let (outcomes, logs) = logged(|| writer.write_batch(&PROD_ABC));
            assert_eq!(outcome_kinds(&outcomes), ["left_visible"; 3]);
            assert_eq!(wal_names(&env_dir).len(), 3);
            assert_eq!(
                writer.take_synced_dirs_for_test(),
                std::slice::from_ref(&env_dir),
                "nothing was unlinked, so the directory is not synced again"
            );
            assert_eq!(sample(&handle, DIR_SYNC_FAILURES), 5);
            let line = warning(&logs);
            for field in ["withdrawn_files=0", "withdrawal_durable=false"] {
                assert!(line.contains(field), "{field}: {line}");
            }
        });
    }

    #[test]
    fn a_marker_refusal_fails_only_its_group_in_a_batch() {
        let tmp = tempfile::tempdir().unwrap();
        let writer = warm_writer(tmp.path());
        let env_dir = writer.dir().join("prod");
        std::fs::write(env_dir.join(".publish-b.json"), b"not json").unwrap();

        let outcomes = writer.write_batch(&PROD_ABC);

        let Err(WalWriteError::NotPublished(cause)) = &outcomes[1] else {
            panic!("nothing was linked, so a retry is safe: {:?}", outcomes[1]);
        };
        assert!(cause.to_string().contains("is invalid"), "{cause}");
        let a = outcomes[0].as_ref().unwrap();
        let c = outcomes[2].as_ref().unwrap();
        assert_eq!(std::fs::read(a).unwrap(), PROD_ABC[0].2);
        assert_eq!(std::fs::read(c).unwrap(), PROD_ABC[2].2);
        assert!(ack_sequence_for_test(a).is_some());
        assert!(ack_sequence_for_test(c).is_some());
        assert_eq!(
            writer.take_synced_listings_for_test(),
            [(env_dir.clone(), vec![file_name(a), file_name(c)])],
            "the siblings were linked, then synced once"
        );
        assert_eq!(
            wal_names(&env_dir),
            [".publish-b.json".to_owned(), file_name(a), file_name(c)],
            "no staging file is left"
        );
    }

    #[test]
    fn a_batch_leaves_no_staging_files_on_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let writer = warm_writer(tmp.path());
        let env_dir = writer.dir().join("prod");
        let name = |service: &str, nonce| WalName {
            service: service.to_owned(),
            millis: 1_000,
            nonce,
        };
        let taken = name("d", 0xd);
        std::fs::write(env_dir.join(taken.file_name()), b"existing\n").unwrap();
        writer.force_names_for_test([
            name("a", 0xa),
            name("b", 0xb),
            name("c", 0xc),
            taken.clone(),
            name("e", 0xe),
        ]);
        writer.force_names_for_test(std::iter::repeat_n(taken.clone(), MAX_NAME_ATTEMPTS - 1));
        writer.fail_stage_for_test("prod", "b", StageFault::Write);
        writer.fail_stage_for_test("prod", "c", StageFault::Fsync);

        let outcomes = writer.write_batch(&[
            ("prod", "a", b"{\"id\":1}\n"),
            ("prod", "b", b"{\"id\":2}\n"),
            ("prod", "c", b"{\"id\":3}\n"),
            ("prod", "d", b"{\"id\":4}\n"),
            ("prod", "e", b"{\"id\":5}\n"),
        ]);

        assert_eq!(
            outcome_kinds(&outcomes),
            [
                "acknowledged",
                "not_published",
                "not_published",
                "not_published",
                "acknowledged"
            ]
        );
        let Err(WalWriteError::NotPublished(cause)) = &outcomes[3] else {
            unreachable!()
        };
        assert_eq!(cause.kind(), std::io::ErrorKind::AlreadyExists, "{cause}");
        assert!(writer.forced_names.lock().is_empty());
        assert_eq!(
            wal_names(&env_dir),
            [
                name("a", 0xa).file_name(),
                taken.file_name(),
                name("e", 0xe).file_name()
            ],
            "the stage failures and the link failure left no staging file"
        );
        assert_eq!(
            std::fs::read(env_dir.join(taken.file_name())).unwrap(),
            b"existing\n"
        );

        let budget = HelperBudget::new(HELPERS_PER_PROCESS);
        let before = wal_names(&env_dir);
        writer.take_synced_dirs_for_test();
        writer.stage_barrier_for_test(4);
        writer.panic_in_helpers_for_test();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            writer.write_batch_using(&PROD_ABCD, &budget)
        }));
        let payload = panicked.expect_err("a helper panic fails the whole batch");
        let message = payload
            .downcast_ref::<String>()
            .expect("the helper's panic carries its staging path");
        let owned = Path::new(
            message
                .strip_prefix(HELPER_PANIC_AT)
                .unwrap_or_else(|| panic!("not the injected helper panic: {message}")),
        );
        assert_eq!(owned.parent(), Some(env_dir.as_path()));
        assert!(
            owned.extension().is_some_and(|ext| ext == "tmp"),
            "{owned:?} is a staging file"
        );
        assert!(
            !owned.exists(),
            "the panicking helper's staging file is gone"
        );
        assert_eq!(writer.helpers_spawned_for_test(), 3);
        assert_eq!(
            wal_names(&env_dir),
            before,
            "no staging file is left and nothing was linked"
        );
        assert!(
            writer.take_synced_dirs_for_test().is_empty(),
            "nothing was linked, so no directory was synced"
        );
        assert_eq!(
            budget.free.load(Ordering::Relaxed),
            HELPERS_PER_PROCESS,
            "the helper slots are back"
        );
    }

    const PROD_ABCD: [(&str, &str, &[u8]); 4] = [
        ("prod", "a", b"{\"id\":1}\n"),
        ("prod", "b", b"{\"id\":2}\n"),
        ("prod", "c", b"{\"id\":3}\n"),
        ("prod", "d", b"{\"id\":4}\n"),
    ];

    #[test]
    fn a_batch_stages_its_groups_concurrently() {
        let tmp = tempfile::tempdir().unwrap();
        let writer = warm_writer(tmp.path());
        let budget = HelperBudget::new(HELPERS_PER_PROCESS);
        // Serial file work would hold the first stager at the barrier, after
        // it has written its staging file, until its hang guard fails the
        // batch.
        writer.stage_barrier_for_test(PROD_ABCD.len());

        let outcomes = writer.write_batch_using(&PROD_ABCD, &budget);

        assert_eq!(writer.helpers_spawned_for_test(), 3);
        for (outcome, (_, _, events)) in outcomes.iter().zip(PROD_ABCD) {
            assert_eq!(std::fs::read(outcome.as_ref().unwrap()).unwrap(), events);
        }
        assert_eq!(budget.free.load(Ordering::Relaxed), HELPERS_PER_PROCESS);
    }

    #[test]
    fn production_batches_take_helpers_from_the_process_budget() {
        const TRIES: usize = 200;
        assert_eq!(HELPER_BUDGET.capacity, 64, "the process helper cap");
        let tmp = tempfile::tempdir().unwrap();
        let writer = warm_writer(tmp.path());

        let mut stages_alone = false;
        for _ in 0..TRIES {
            let held = HELPER_BUDGET.take(usize::MAX);
            let outcomes = writer.write_batch(&PROD_ABCD);
            assert_eq!(outcome_kinds(&outcomes), ["acknowledged"; 4]);
            drop(held);
            if writer.helpers_spawned_for_test() == 0 {
                stages_alone = true;
                break;
            }
        }
        assert!(
            stages_alone,
            "with every free process slot held, a production batch stages alone"
        );

        let mut takes_helpers = false;
        for _ in 0..TRIES {
            let outcomes = writer.write_batch(&PROD_ABCD);
            assert_eq!(outcome_kinds(&outcomes), ["acknowledged"; 4]);
            if writer.helpers_spawned_for_test() >= 1 {
                takes_helpers = true;
                break;
            }
        }
        assert!(
            takes_helpers,
            "with the slots released, a production batch takes helpers"
        );
    }

    #[test]
    fn the_helper_budget_bounds_staging_threads() {
        let tmp = tempfile::tempdir().unwrap();
        let writer = warm_writer(tmp.path());
        let services: Vec<String> = (0..20).map(|i| format!("s{i:02}")).collect();
        let groups: Vec<(&str, &str, &[u8])> = services
            .iter()
            .map(|service| ("prod", service.as_str(), b"{}\n".as_slice()))
            .collect();
        let budget = HelperBudget::new(HELPERS_PER_PROCESS);
        let free = || budget.free.load(Ordering::Relaxed);
        let write = || {
            let outcomes = writer.write_batch_using(&groups, &budget);
            assert_eq!(outcome_kinds(&outcomes), ["acknowledged"; 20]);
            writer.helpers_spawned_for_test()
        };

        assert_eq!(write(), HELPERS_PER_REQUEST, "a request's own cap");
        assert_eq!(free(), HELPERS_PER_PROCESS);

        let held: Vec<_> = (0..4).map(|_| budget.take(HELPERS_PER_REQUEST)).collect();
        assert_eq!(free(), HELPERS_PER_PROCESS - 4 * HELPERS_PER_REQUEST);
        assert_eq!(write(), 4, "the process-wide cap leaves 4 slots");

        let rest = budget.take(HELPERS_PER_REQUEST);
        assert_eq!(rest.count, 4);
        assert_eq!(free(), 0);
        assert_eq!(write(), 0, "with no free slot the request stages alone");

        drop(held);
        drop(rest);
        assert_eq!(free(), HELPERS_PER_PROCESS);
        writer.write_batch_using(&groups[..1], &budget)[0]
            .as_ref()
            .unwrap();
        assert_eq!(writer.helpers_spawned_for_test(), 0, "one group, no helper");
    }

    #[test]
    fn directory_sync_failure_rejects_the_write_and_withdraws_its_file() {
        use crate::metrics::test_support::sample;
        let recorder = crate::metrics::prometheus_builder().build_recorder();
        let handle = recorder.handle();
        metrics::with_local_recorder(&recorder, || {
            crate::metrics::init_operational_alert_metrics();
            let tmp = tempfile::tempdir().unwrap();
            let writer = WalWriter::new(tmp.path().join("wal"));
            let healthy = writer.write("prod", "healthy", b"{\"id\":1}\n").unwrap();
            assert_eq!(sample(&handle, DIR_SYNC_FAILURES), 0);
            // `prod` is already durable, so the injected failure hits the
            // env directory sync that follows the link.
            writer.fail_next_directory_sync_for_test();
            let err = writer
                .write("prod", "degraded", b"{\"id\":2}\n")
                .unwrap_err();
            assert!(
                matches!(err, WalWriteError::NotPublished(_)),
                "the file was withdrawn: {err:?}"
            );
            assert!(!err.left_visible());
            assert_eq!(sample(&handle, DIR_SYNC_FAILURES), 1);
            assert_eq!(
                wal_names(&writer.dir().join("prod")),
                [healthy.file_name().unwrap().to_str().unwrap()],
                "an unacknowledged write leaves no file for compaction"
            );
            let next = writer.write("prod", "next", b"{\"id\":3}\n").unwrap();
            assert_eq!(sample(&handle, DIR_SYNC_FAILURES), 1);
            assert_eq!(std::fs::read(healthy).unwrap(), b"{\"id\":1}\n");
            assert_eq!(std::fs::read(next).unwrap(), b"{\"id\":3}\n");
            assert_eq!(
                sample(&handle, crate::metrics::SYSLOG_WAL_EVENTS_DISCARDED_TOTAL),
                0
            );
            assert_eq!(
                sample(
                    &handle,
                    "trawl_ingest_events_rejected_total{reason=\"wal_failure\"}"
                ),
                0
            );
        });
    }

    #[test]
    fn root_sync_failure_rejects_the_first_write_into_a_new_env() {
        use crate::metrics::test_support::sample;
        let recorder = crate::metrics::prometheus_builder().build_recorder();
        let handle = recorder.handle();
        metrics::with_local_recorder(&recorder, || {
            crate::metrics::init_operational_alert_metrics();
            let tmp = tempfile::tempdir().unwrap();
            let writer = WalWriter::new(tmp.path().join("wal"));
            writer.ensure_dir().unwrap();
            writer.fail_next_directory_sync_for_test();
            let err = writer.write("lab", "first", b"{\"id\":1}\n").unwrap_err();
            assert!(matches!(err, WalWriteError::NotPublished(_)), "{err:?}");
            assert_eq!(sample(&handle, DIR_SYNC_FAILURES), 1);
            assert!(
                wal_names(&writer.dir().join("lab")).is_empty(),
                "the write stops before creating any file"
            );
            let next = writer.write("lab", "first", b"{\"id\":2}\n").unwrap();
            assert_eq!(std::fs::read(next).unwrap(), b"{\"id\":2}\n");
            assert_eq!(sample(&handle, DIR_SYNC_FAILURES), 1);
        });
    }

    /// Every ancestor of `dir`'s canonical path on `dir`'s mount, from its
    /// parent up to the mount root. Where that root lies depends on the
    /// host's mounts.
    fn ancestor_chain(dir: &Path) -> Vec<PathBuf> {
        let dir = std::fs::canonicalize(dir).unwrap();
        let mut chain = Vec::new();
        let mut child = dir.as_path();
        while let Some(parent) = child.parent() {
            if crate::epoch::mount_root(child).unwrap() == Some(true) {
                break;
            }
            chain.push(parent.to_path_buf());
            child = parent;
        }
        chain
    }

    #[test]
    fn a_new_wal_root_is_durable_in_its_parent_before_the_first_ack() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("state").join("data").join("wal");
        let writer = WalWriter::new(root.clone());
        writer.ensure_dir().unwrap();
        let synced = writer.take_synced_dirs_for_test();
        assert_eq!(
            synced[..3],
            [
                tmp.path().to_path_buf(),
                tmp.path().join("state"),
                tmp.path().join("state").join("data"),
            ],
            "each created directory's entry is synced, from the first \
             ancestor that already existed: {synced:?}"
        );
        assert_eq!(synced[3..], ancestor_chain(&root));
        writer.write("prod", "first", b"{}\n").unwrap();
        assert_eq!(
            writer.take_synced_dirs_for_test(),
            [root.clone(), root.join("prod")]
        );
    }

    #[test]
    fn boot_syncs_the_ancestor_chain_of_a_wal_root_it_did_not_create() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("state").join("wal");
        // A process killed after creating the root, before syncing its
        // parent, leaves it present with no sync recorded anywhere.
        std::fs::create_dir_all(&root).unwrap();
        let writer = WalWriter::new(root.clone());
        writer.ensure_dir().unwrap();
        let chain = ancestor_chain(&root);
        let tmp_dir = std::fs::canonicalize(tmp.path()).unwrap();
        assert_eq!(chain[..2], [tmp_dir.join("state"), tmp_dir]);
        assert_eq!(writer.take_synced_dirs_for_test(), chain);

        writer.fail_next_directory_sync_for_test();
        writer.ensure_dir().unwrap_err();
    }

    #[test]
    fn a_failed_root_barrier_fails_ensure_dir_and_leaves_the_root_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let writer = WalWriter::new(tmp.path().join("state").join("wal"));
        writer.fail_next_directory_sync_for_test();
        writer.ensure_dir().unwrap_err();
        assert!(
            !tmp.path().join("state").exists(),
            "the created directories are removed, so a retry syncs them again"
        );
        writer.take_synced_dirs_for_test();
        writer.ensure_dir().unwrap();
        assert_eq!(
            writer.take_synced_dirs_for_test()[..2],
            [tmp.path().to_path_buf(), tmp.path().join("state")]
        );
    }

    #[test]
    fn a_write_that_recreates_the_wal_root_acks_only_after_its_parent_sync() {
        use crate::metrics::test_support::sample;
        let recorder = crate::metrics::prometheus_builder().build_recorder();
        let handle = recorder.handle();
        metrics::with_local_recorder(&recorder, || {
            crate::metrics::init_operational_alert_metrics();
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().join("state").join("wal");
            // No `ensure_dir`: the write finds the root missing, as after
            // its removal at runtime.
            let writer = WalWriter::new(root.clone());
            writer.fail_next_directory_sync_for_test();
            let err = writer.write("prod", "first", b"{\"id\":1}\n").unwrap_err();
            assert!(matches!(err, WalWriteError::NotPublished(_)), "{err:?}");
            assert_eq!(sample(&handle, DIR_SYNC_FAILURES), 1);
            assert!(!tmp.path().join("state").exists());
            writer.take_synced_dirs_for_test();

            let path = writer.write("prod", "first", b"{\"id\":2}\n").unwrap();
            assert_eq!(std::fs::read(path).unwrap(), b"{\"id\":2}\n");
            let synced = writer.take_synced_dirs_for_test();
            assert_eq!(
                synced[..2],
                [tmp.path().to_path_buf(), tmp.path().join("state")],
                "the retry syncs the new root's parent chain before acking: {synced:?}"
            );
        });
    }

    #[test]
    fn a_removed_env_dir_is_recreated_and_its_entry_synced_again() {
        let tmp = tempfile::tempdir().unwrap();
        let writer = WalWriter::new(tmp.path().join("wal"));
        std::fs::remove_file(writer.write("prod", "first", b"{}\n").unwrap()).unwrap();
        std::fs::remove_dir(writer.dir().join("prod")).unwrap();
        // The recreated directory's entry is new, so the root sync runs
        // again: failing it proves the barrier was not skipped.
        writer.fail_next_directory_sync_for_test();
        let err = writer.write("prod", "second", b"{}\n").unwrap_err();
        assert!(matches!(err, WalWriteError::NotPublished(_)), "{err:?}");
        assert!(wal_names(&writer.dir().join("prod")).is_empty());
        let path = writer.write("prod", "third", b"{\"id\":3}\n").unwrap();
        assert_eq!(std::fs::read(path).unwrap(), b"{\"id\":3}\n");
    }

    #[test]
    fn a_writer_that_finds_a_recreated_env_dir_syncs_its_entry_before_acking() {
        use std::sync::{Arc, Barrier};
        let tmp = tempfile::tempdir().unwrap();
        let writer = Arc::new(WalWriter::new(tmp.path().join("wal")));
        std::fs::remove_file(writer.write("prod", "first", b"{}\n").unwrap()).unwrap();
        std::fs::remove_dir(writer.dir().join("prod")).unwrap();
        writer.take_synced_dirs_for_test();

        let barrier = Arc::new(Barrier::new(2));
        *writer.pause_after_create.lock() = Some(Arc::clone(&barrier));
        let a = std::thread::spawn({
            let writer = Arc::clone(&writer);
            move || writer.write("prod", "a", b"{\"id\":1}\n")
        });
        barrier.wait();
        assert_eq!(writer.take_synced_dirs_for_test(), Vec::<PathBuf>::new());

        // Writer B finds the new directory already there. Its entry in
        // the root is not durable yet, so B must sync the root itself.
        let b = writer.write("prod", "b", b"{\"id\":2}\n").unwrap();
        assert_eq!(
            writer.take_synced_dirs_for_test(),
            [writer.dir().to_path_buf(), writer.dir().join("prod")],
            "B acknowledged only after the root and env directory syncs"
        );
        barrier.wait();
        let a = a.join().unwrap().unwrap();
        assert_eq!(std::fs::read(a).unwrap(), b"{\"id\":1}\n");
        assert_eq!(std::fs::read(b).unwrap(), b"{\"id\":2}\n");
    }

    #[test]
    fn a_withdrawal_is_made_durable_before_the_rejection_returns() {
        use crate::metrics::test_support::sample;
        let recorder = crate::metrics::prometheus_builder().build_recorder();
        let handle = recorder.handle();
        metrics::with_local_recorder(&recorder, || {
            crate::metrics::init_operational_alert_metrics();
            let tmp = tempfile::tempdir().unwrap();
            let writer = WalWriter::new(tmp.path().join("wal"));
            writer.write("prod", "warm", b"{}\n").unwrap();
            let env_dir = writer.dir().join("prod");
            writer.take_synced_dirs_for_test();

            writer.fail_next_directory_sync_for_test();
            let err = writer.write("prod", "lost", b"{\"id\":1}\n").unwrap_err();
            assert!(matches!(err, WalWriteError::NotPublished(_)), "{err:?}");
            assert_eq!(
                writer.take_synced_dirs_for_test(),
                [env_dir.clone(), env_dir.clone()],
                "the unlink is synced after the failed link sync"
            );
            assert_eq!(sample(&handle, DIR_SYNC_FAILURES), 1);

            writer.fail_next_directory_syncs_for_test(2);
            let err = writer.write("prod", "lost", b"{\"id\":2}\n").unwrap_err();
            assert!(err.left_visible(), "{err:?}");
            assert_eq!(
                writer.take_synced_dirs_for_test(),
                [env_dir.clone(), env_dir.clone()]
            );
            assert_eq!(sample(&handle, DIR_SYNC_FAILURES), 3);
            assert_eq!(wal_names(&env_dir).len(), 1, "only the warm file remains");
        });
    }

    #[test]
    fn failed_withdrawal_reports_the_file_left_visible() {
        let tmp = tempfile::tempdir().unwrap();
        let writer = WalWriter::new(tmp.path().join("wal"));
        writer.write("prod", "warm", b"{}\n").unwrap();
        writer.fail_next_directory_sync_for_test();
        writer.fail_next_withdraw_for_test();
        let err = writer.write("prod", "stuck", b"{\"id\":1}\n").unwrap_err();
        assert!(err.left_visible(), "{err:?}");
        let WalWriteError::LeftVisible { path, .. } = err else {
            unreachable!()
        };
        assert_eq!(path.extension().unwrap(), "ndjson");
        assert_eq!(std::fs::read(path).unwrap(), b"{\"id\":1}\n");
    }

    #[test]
    fn write_creates_ndjson_file_under_env_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let writer = WalWriter::new(tmp.path().to_path_buf());
        writer.ensure_dir().unwrap();

        let events = b"{\"service\":\"test\",\"message\":\"hello\"}\n";
        let path = writer.write("prod", "test", events).unwrap();

        assert!(path.exists());
        assert!(path.extension().is_some_and(|ext| ext == "ndjson"));
        assert_eq!(std::fs::read(&path).unwrap(), events);
        assert_eq!(
            path.parent().unwrap(),
            tmp.path().join("prod"),
            "WAL files land under wal_dir/{{env}}/"
        );
    }

    #[test]
    fn names_generated_in_one_millisecond_are_distinct() {
        let names: std::collections::HashSet<String> = (0..10_000)
            .map(|_| WalWriter::name_at("api", 1_700_000_000_123).file_name())
            .collect();
        assert_eq!(names.len(), 10_000);
    }

    #[test]
    fn filename_carries_service_verbatim() {
        let dotted = WalWriter::generate_filename("api.v2").unwrap().file_name();
        let underscored = WalWriter::generate_filename("api_v2").unwrap().file_name();
        assert!(dotted.starts_with("api.v2_"), "got {dotted}");
        assert!(underscored.starts_with("api_v2_"), "got {underscored}");
    }

    #[test]
    fn wal_name_round_trips_through_the_file_name() {
        for service in ["api", "api_v2", "api.v2", "a_1_b", "x-y"] {
            let generated = WalWriter::generate_filename(service).unwrap();
            assert_eq!(generated.service, service);
            let file_name = generated.file_name();
            assert_eq!(WalName::parse(&file_name), Some(generated), "{file_name}");
        }
        let name = WalName {
            service: "a_1_b".to_owned(),
            millis: 1_700_000_000_123,
            nonce: 0x0a0f,
        };
        assert_eq!(name.file_name(), "a_1_b_1700000000123_0a0f.ndjson");
        assert_eq!(
            WalName::parse("a_1_b_1700000000123_0a0f.ndjson"),
            Some(name)
        );
        assert_eq!(
            WalName::parse("svc_0_0000.ndjson"),
            Some(WalName {
                service: "svc".to_owned(),
                millis: 0,
                nonce: 0,
            })
        );
    }

    #[test]
    fn wal_name_parses_only_names_the_writer_produces() {
        for rejected in [
            "svc_1700000000123_0a0f",
            "svc_1700000000123_0a0f.tmp",
            "svc_1700000000123_0a0f.ndjson.merged",
            "svc_1700000000123_0A0F.ndjson",
            "svc_1700000000123_a0f.ndjson",
            "svc_1700000000123_00a0f.ndjson",
            "svc_1700000000123_+a0f.ndjson",
            "svc_01700000000123_0a0f.ndjson",
            "svc_+1700000000123_0a0f.ndjson",
            "svc__0a0f.ndjson",
            "svc_18446744073709551616_0a0f.ndjson",
            "_1700000000123_0a0f.ndjson",
            ".svc_1700000000123_0a0f.ndjson",
            "s v_1700000000123_0a0f.ndjson",
            "1700000000123_0a0f.ndjson",
            ".publish-svc.json",
            "",
        ] {
            assert_eq!(WalName::parse(rejected), None, "{rejected:?}");
        }
    }

    #[test]
    fn encode_line_is_the_writer_line_format() {
        let map = serde_json::json!({
            "b_false": false,
            "b_true": true,
            "f_exp": 1e300,
            "f_neg_zero": -0.0,
            "f_max": f64::MAX,
            "f_min_positive": 5e-324,
            "f_tenth": 0.1,
            "f_long": 123_456_789.123_456_79,
            "i_max": u64::MAX,
            "i_min": i64::MIN,
            "i_zero": 0,
            "null": null,
            "s_escaped": "quote \" backslash \\ newline \n tab \t nul \u{0} bell \u{7}",
            "s_unicode": "zażółć 🦀 \u{2028}",
        });
        let map = map.as_object().unwrap();
        let mut expected = serde_json::to_vec(map).unwrap();
        expected.push(b'\n');

        let mut line = Vec::new();
        encode_line(map, &mut line).unwrap();
        assert_eq!(line, expected);

        let mut two = b"prefix\n".to_vec();
        encode_line(map, &mut two).unwrap();
        encode_line(map, &mut two).unwrap();
        assert_eq!(two, [b"prefix\n".as_slice(), &expected, &expected].concat());
    }

    #[test]
    fn two_envs_same_service_are_separate_files() {
        let tmp = tempfile::tempdir().unwrap();
        let writer = WalWriter::new(tmp.path().to_path_buf());
        writer.ensure_dir().unwrap();

        let prod = writer.write("prod", "svc", b"{}\n").unwrap();
        let lab = writer.write("lab", "svc", b"{}\n").unwrap();
        assert_ne!(prod, lab);
        assert!(prod.starts_with(tmp.path().join("prod")));
        assert!(lab.starts_with(tmp.path().join("lab")));
    }

    #[test]
    fn no_tmp_file_left_on_success() {
        let tmp = tempfile::tempdir().unwrap();
        let writer = WalWriter::new(tmp.path().to_path_buf());
        writer.ensure_dir().unwrap();

        writer.write("prod", "test", b"{}\n").unwrap();

        let tmp_files: Vec<_> = std::fs::read_dir(tmp.path().join("prod"))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "tmp"))
            .collect();
        assert!(tmp_files.is_empty(), "no .tmp files should remain");
    }
}

#[cfg(test)]
mod no_clobber {
    use super::tests::logged;
    use super::*;

    const DIR_SYNC_FAILURES: &str =
        "trawl_wal_durability_failures_total{operation=\"parent_directory_sync\"}";

    fn forced(service: &str, millis: u64, nonce: u16) -> WalName {
        WalName {
            service: service.to_owned(),
            millis,
            nonce,
        }
    }

    /// A writer whose `prod` env directory is already durable, so the next
    /// injected directory-sync failure hits the sync after the link.
    fn warmed(root: &Path) -> WalWriter {
        let writer = WalWriter::new(root.join("wal"));
        std::fs::remove_file(writer.write("prod", "warm", b"{}\n").unwrap()).unwrap();
        writer.take_synced_dirs_for_test();
        writer
    }

    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_forced_collision_keeps_the_existing_file_and_takes_a_fresh_name() {
        let tmp = tempfile::tempdir().unwrap();
        let writer = warmed(tmp.path());
        let env_dir = writer.dir().join("prod");
        let taken = forced("svc", 1_000, 0xabcd);
        let existing = env_dir.join(taken.file_name());
        std::fs::write(&existing, b"{\"id\":\"existing\"}\n").unwrap();

        writer.force_names_for_test([taken.clone()]);
        let path = writer.write("prod", "svc", b"{\"id\":\"new\"}\n").unwrap();

        assert_ne!(path, existing, "the write took a fresh name");
        let fresh = WalName::parse(path.file_name().unwrap().to_str().unwrap()).unwrap();
        assert_eq!(fresh.service, "svc");
        assert_ne!(fresh, taken);
        assert_eq!(
            std::fs::read(&existing).unwrap(),
            b"{\"id\":\"existing\"}\n",
            "the existing file is byte-identical"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"id\":\"new\"}\n");
        assert_eq!(
            entries(&env_dir),
            [taken.file_name(), fresh.file_name()],
            "no staging file is left"
        );
    }

    #[test]
    fn an_existing_tmp_is_never_truncated() {
        let tmp = tempfile::tempdir().unwrap();
        let writer = warmed(tmp.path());
        let env_dir = writer.dir().join("prod");
        let staging = env_dir.join("svc_1000_abcd.tmp");
        std::fs::write(&staging, b"staged by someone else").unwrap();

        writer.force_names_for_test([forced("svc", 1_000, 0xabcd)]);
        let path = writer.write("prod", "svc", b"{\"id\":1}\n").unwrap();

        assert_ne!(path.file_name().unwrap(), "svc_1000_abcd.ndjson");
        assert_eq!(std::fs::read(&staging).unwrap(), b"staged by someone else");
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"id\":1}\n");
    }

    fn pending_marker(wal_dir: &Path, service: &str, consumed: &[&str]) {
        use crate::ingest::publication_marker::{OutputIdentity, ValidatedMarker, write_marker};
        let marker = ValidatedMarker::new(
            "prod",
            service,
            chrono::NaiveDate::from_ymd_opt(2026, 9, 27).unwrap(),
            3,
            consumed.iter().map(|name| (*name).to_owned()).collect(),
            OutputIdentity {
                size: 0,
                hash: blake3::hash(b""),
            },
        )
        .unwrap();
        write_marker(wal_dir, &marker).unwrap();
    }

    #[test]
    fn a_name_a_pending_marker_claims_is_taken() {
        let tmp = tempfile::tempdir().unwrap();
        let writer = warmed(tmp.path());
        let env_dir = writer.dir().join("prod");
        // The marker's consumed file is already retired, so the name is
        // free on disk, but recovery would retire it again.
        let claimed = forced("svc", 1_000, 0xabcd);
        let other = forced("svc", 1_000, 0x0001);
        pending_marker(
            writer.dir(),
            "svc",
            &[&other.file_name(), &claimed.file_name()],
        );

        writer.force_names_for_test([claimed.clone()]);
        let path = writer.write("prod", "svc", b"{\"id\":1}\n").unwrap();

        assert_ne!(path, env_dir.join(claimed.file_name()));
        assert!(!env_dir.join(claimed.file_name()).exists());
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"id\":1}\n");
        assert_eq!(
            entries(&env_dir),
            [
                ".publish-svc.json".to_owned(),
                path.file_name().unwrap().to_str().unwrap().to_owned()
            ]
        );
    }

    #[test]
    fn a_marker_claims_only_the_names_it_lists() {
        let tmp = tempfile::tempdir().unwrap();
        let writer = warmed(tmp.path());
        let env_dir = writer.dir().join("prod");
        pending_marker(writer.dir(), "svc", &["svc_1000_0001.ndjson"]);

        let unclaimed = forced("svc", 1_000, 0xabcd);
        writer.force_names_for_test([unclaimed.clone()]);
        let path = writer.write("prod", "svc", b"{\"id\":1}\n").unwrap();
        assert_eq!(path, env_dir.join(unclaimed.file_name()));
    }

    #[test]
    fn a_missing_marker_claims_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let writer = warmed(tmp.path());
        let env_dir = writer.dir().join("prod");
        // Only this service's marker can claim its names: another
        // service's invalid marker does not stop it.
        std::fs::write(env_dir.join(".publish-other.json"), b"not json").unwrap();

        let named = forced("svc", 1_000, 0xabcd);
        writer.force_names_for_test([named.clone()]);
        let path = writer.write("prod", "svc", b"{\"id\":1}\n").unwrap();
        assert_eq!(path, env_dir.join(named.file_name()));
    }

    fn refused_by_marker(writer: &WalWriter) -> String {
        let env_dir = writer.dir().join("prod");
        writer.force_names_for_test([forced("svc", 1_000, 0xabcd)]);
        let err = writer.write("prod", "svc", b"{\"id\":1}\n").unwrap_err();
        let WalWriteError::NotPublished(ref cause) = err else {
            panic!("nothing was linked, so a retry is safe: {err:?}");
        };
        assert_eq!(
            entries(&env_dir),
            [".publish-svc.json"],
            "no staging file and no WAL file is left"
        );
        assert!(
            writer.take_synced_dirs_for_test().is_empty(),
            "nothing was published, so nothing needed a directory sync"
        );
        cause.to_string()
    }

    #[test]
    fn an_invalid_marker_refuses_the_write() {
        let tmp = tempfile::tempdir().unwrap();
        let writer = warmed(tmp.path());
        let env_dir = writer.dir().join("prod");
        std::fs::write(env_dir.join(".publish-svc.json"), b"not json").unwrap();

        let refusal = refused_by_marker(&writer);
        assert!(refusal.contains("is invalid"), "{refusal}");
        assert!(!refusal.contains(tmp.path().to_str().unwrap()), "{refusal}");

        writer.write("prod", "other", b"{\"id\":2}\n").unwrap();
        std::fs::remove_file(env_dir.join(".publish-svc.json")).unwrap();
        writer.write("prod", "svc", b"{\"id\":3}\n").unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn an_oversized_marker_refuses_the_write_without_being_read() {
        let tmp = tempfile::tempdir().unwrap();
        let writer = warmed(tmp.path());
        let marker = writer.dir().join("prod").join(".publish-svc.json");
        std::fs::File::create(&marker)
            .unwrap()
            .set_len(1 << 40)
            .unwrap();

        let refusal = refused_by_marker(&writer);
        assert!(refusal.contains("is invalid"), "{refusal}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_fifo_marker_refuses_the_write_without_blocking() {
        use crate::ingest::no_follow::test_support::{make_fifo, returns_promptly};

        let tmp = tempfile::tempdir().unwrap();
        let writer = warmed(tmp.path());
        make_fifo(&writer.dir().join("prod").join(".publish-svc.json"));

        let refusal = returns_promptly(move || refused_by_marker(&writer));
        assert!(refusal.contains("is invalid"), "{refusal}");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_marker_refuses_the_write() {
        let tmp = tempfile::tempdir().unwrap();
        let writer = warmed(tmp.path());
        let elsewhere = tmp.path().join("elsewhere");
        std::fs::create_dir_all(elsewhere.join("prod")).unwrap();
        pending_marker(&elsewhere, "svc", &["svc_1000_0001.ndjson"]);
        std::os::unix::fs::symlink(
            elsewhere.join("prod").join(".publish-svc.json"),
            writer.dir().join("prod").join(".publish-svc.json"),
        )
        .unwrap();

        let refusal = refused_by_marker(&writer);
        assert!(refusal.contains("is invalid"), "{refusal}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_marker_that_cannot_be_read_refuses_the_write() {
        use std::os::unix::fs::PermissionsExt as _;

        crate::ingest::hydration::enforce_mode_bits_on_this_thread();
        let tmp = tempfile::tempdir().unwrap();
        let writer = warmed(tmp.path());
        pending_marker(writer.dir(), "svc", &["svc_1000_0001.ndjson"]);
        let marker = writer.dir().join("prod").join(".publish-svc.json");
        std::fs::set_permissions(&marker, std::fs::Permissions::from_mode(0o000)).unwrap();
        assert!(std::fs::File::open(&marker).is_err());

        let refusal = refused_by_marker(&writer);
        assert!(refusal.contains("cannot be read"), "{refusal}");
        assert!(!refusal.contains(tmp.path().to_str().unwrap()), "{refusal}");

        std::fs::set_permissions(&marker, std::fs::Permissions::from_mode(0o600)).unwrap();
        writer.write("prod", "svc", b"{\"id\":2}\n").unwrap();
    }

    #[test]
    fn exhausted_names_reject_the_write_and_remove_the_tmp() {
        let tmp = tempfile::tempdir().unwrap();
        let writer = warmed(tmp.path());
        let env_dir = writer.dir().join("prod");
        let taken = forced("svc", 1_000, 0xabcd);
        std::fs::write(env_dir.join(taken.file_name()), b"existing\n").unwrap();

        writer.force_names_for_test(std::iter::repeat_n(taken.clone(), MAX_NAME_ATTEMPTS + 3));
        let err = writer.write("prod", "svc", b"{\"id\":1}\n").unwrap_err();

        let WalWriteError::NotPublished(ref cause) = err else {
            panic!("nothing was linked, so a retry is safe: {err:?}");
        };
        assert_eq!(cause.kind(), std::io::ErrorKind::AlreadyExists, "{err:?}");
        assert_eq!(
            writer.forced_names.lock().len(),
            3,
            "one name per attempt, {MAX_NAME_ATTEMPTS} attempts"
        );
        assert_eq!(
            entries(&env_dir),
            [taken.file_name()],
            "no staging file is left"
        );
        assert_eq!(
            std::fs::read(env_dir.join(taken.file_name())).unwrap(),
            b"existing\n"
        );
        assert!(
            writer.take_synced_dirs_for_test().is_empty(),
            "nothing was published, so nothing needed a directory sync"
        );

        writer.forced_names.lock().clear();
        let path = writer.write("prod", "svc", b"{\"id\":2}\n").unwrap();
        assert_eq!(std::fs::read(path).unwrap(), b"{\"id\":2}\n");
    }

    #[test]
    fn a_failed_tmp_unlink_still_acknowledges_the_write() {
        let tmp = tempfile::tempdir().unwrap();
        let writer = warmed(tmp.path());
        let env_dir = writer.dir().join("prod");

        writer.force_names_for_test([forced("svc", 1_000, 0xabcd)]);
        writer.fail_next_tmp_unlink_for_test();
        let (written, logs) = logged(|| writer.write("prod", "svc", b"{\"id\":1}\n"));

        let path = written.unwrap();
        assert_eq!(path, env_dir.join("svc_1000_abcd.ndjson"));
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"id\":1}\n");
        assert_eq!(
            writer.take_synced_dirs_for_test(),
            std::slice::from_ref(&env_dir),
            "the directory sync ran and acknowledged the write"
        );
        assert!(ack_sequence_for_test(&path).is_some());
        assert!(logs.contains("WARN"), "{logs}");
        assert!(
            logs.contains("event_type=\"wal_tmp_unlink_failed\""),
            "{logs}"
        );
        assert_eq!(
            entries(&env_dir),
            ["svc_1000_abcd.ndjson", "svc_1000_abcd.tmp"]
        );
    }

    #[test]
    fn a_failed_tmp_unlink_does_not_change_a_durable_withdrawal() {
        let tmp = tempfile::tempdir().unwrap();
        let writer = warmed(tmp.path());
        let env_dir = writer.dir().join("prod");

        writer.force_names_for_test([forced("svc", 1_000, 0xabcd)]);
        writer.fail_next_tmp_unlink_for_test();
        writer.fail_next_directory_sync_for_test();
        let err = writer.write("prod", "svc", b"{\"id\":1}\n").unwrap_err();

        assert!(matches!(err, WalWriteError::NotPublished(_)), "{err:?}");
        assert_eq!(
            entries(&env_dir),
            ["svc_1000_abcd.tmp"],
            "no .ndjson name holds the batch"
        );
    }

    #[test]
    fn a_durable_withdrawal_is_not_published() {
        use crate::metrics::test_support::sample;
        let recorder = crate::metrics::prometheus_builder().build_recorder();
        let handle = recorder.handle();
        metrics::with_local_recorder(&recorder, || {
            crate::metrics::init_operational_alert_metrics();
            let tmp = tempfile::tempdir().unwrap();
            let writer = warmed(tmp.path());
            let env_dir = writer.dir().join("prod");

            writer.fail_next_directory_sync_for_test();
            let err = writer.write("prod", "svc", b"{\"id\":1}\n").unwrap_err();

            assert!(matches!(err, WalWriteError::NotPublished(_)), "{err:?}");
            assert!(!err.left_visible());
            assert_eq!(
                writer.take_synced_dirs_for_test(),
                [env_dir.clone(), env_dir.clone()],
                "the withdrawal was synced before the rejection"
            );
            assert!(entries(&env_dir).is_empty(), "nothing remains");
            assert_eq!(sample(&handle, DIR_SYNC_FAILURES), 1);
        });
    }

    #[test]
    fn a_failed_withdrawal_is_left_visible() {
        let tmp = tempfile::tempdir().unwrap();
        let writer = warmed(tmp.path());
        let env_dir = writer.dir().join("prod");

        writer.fail_next_directory_sync_for_test();
        writer.fail_next_withdraw_for_test();
        let err = writer.write("prod", "svc", b"{\"id\":1}\n").unwrap_err();

        assert!(err.left_visible(), "{err:?}");
        let WalWriteError::LeftVisible { path, .. } = err else {
            unreachable!()
        };
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"id\":1}\n");
        assert_eq!(
            entries(&env_dir),
            [path.file_name().unwrap().to_str().unwrap()],
            "the final name stays and the staging name is gone"
        );
    }

    #[test]
    fn a_withdrawal_whose_sync_fails_is_left_visible() {
        use crate::metrics::test_support::sample;
        let recorder = crate::metrics::prometheus_builder().build_recorder();
        let handle = recorder.handle();
        metrics::with_local_recorder(&recorder, || {
            crate::metrics::init_operational_alert_metrics();
            let tmp = tempfile::tempdir().unwrap();
            let writer = warmed(tmp.path());
            let env_dir = writer.dir().join("prod");

            writer.fail_next_directory_syncs_for_test(2);
            let err = writer.write("prod", "svc", b"{\"id\":1}\n").unwrap_err();

            assert!(err.left_visible(), "{err:?}");
            let WalWriteError::LeftVisible { path, .. } = err else {
                unreachable!()
            };
            assert_eq!(path.parent().unwrap(), env_dir);
            assert!(!path.exists());
            assert!(entries(&env_dir).is_empty());
            assert_eq!(
                writer.take_synced_dirs_for_test(),
                [env_dir.clone(), env_dir.clone()]
            );
            assert_eq!(sample(&handle, DIR_SYNC_FAILURES), 2);
        });
    }
}
