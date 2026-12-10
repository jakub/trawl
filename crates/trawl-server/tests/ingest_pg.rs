// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

mod common;

#[expect(
    clippy::too_many_lines,
    reason = "stalled_drain_refuses_ingest_and_keeps_reads_exact and overhang_stall_stays_bounded are one end-to-end scenario each"
)]
#[path = "ingest_pg_suite/admission_stall.rs"]
mod admission_stall;
#[path = "ingest_pg_suite/boot_corpus.rs"]
mod boot_corpus;
#[path = "ingest_pg_suite/ingest_admission.rs"]
mod ingest_admission;
#[path = "ingest_pg_suite/ingest_preview.rs"]
mod ingest_preview;
#[path = "ingest_pg_suite/ingest_preview_stores_nothing.rs"]
mod ingest_preview_stores_nothing;
#[path = "ingest_pg_suite/ingest_publication.rs"]
mod ingest_publication;
#[expect(
    clippy::too_many_lines,
    reason = "wal_failure_counts_only_acknowledged_groups is one end-to-end scenario"
)]
#[path = "ingest_pg_suite/ingest_repair_logging.rs"]
mod ingest_repair_logging;
