// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::sync::{Arc, Mutex};
use std::thread::ThreadId;

type Threads = Arc<Mutex<Vec<ThreadId>>>;

tokio::task_local! {
    static THREADS: Threads;
}

pub(crate) async fn threads<F: Future>(future: F) -> (F::Output, Vec<ThreadId>) {
    let threads = Threads::default();
    let output = THREADS.scope(Arc::clone(&threads), future).await;
    let threads = threads.lock().expect("the record is not poisoned").clone();
    (output, threads)
}

pub(super) fn current() -> Option<Threads> {
    THREADS.try_with(Arc::clone).ok()
}

pub(super) fn push(record: Option<&Threads>) {
    if let Some(record) = record {
        record
            .lock()
            .expect("the record is not poisoned")
            .push(std::thread::current().id());
    }
}
