// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

mod common;

use std::sync::{Mutex, MutexGuard, PoisonError};

static COUNTER: Mutex<()> = Mutex::new(());

pub(crate) fn counter_lock() -> MutexGuard<'static, ()> {
    COUNTER.lock().unwrap_or_else(PoisonError::into_inner)
}

#[path = "probe_count_serial/complexity_admission.rs"]
mod complexity_admission;
#[path = "probe_count_serial/timechart_probe_binds.rs"]
mod timechart_probe_binds;
