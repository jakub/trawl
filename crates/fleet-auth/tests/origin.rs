// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#[path = "origin/no_forwarded_trust.rs"]
mod no_forwarded_trust;
#[cfg(feature = "session")]
#[path = "origin/parity.rs"]
mod parity;
#[cfg(feature = "session")]
#[path = "origin/truth_table.rs"]
mod truth_table;
