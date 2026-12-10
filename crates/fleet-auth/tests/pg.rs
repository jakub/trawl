// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#[cfg(feature = "axum")]
mod common;

#[cfg(feature = "axum")]
#[path = "pg/handlers.rs"]
mod handlers;
#[cfg(feature = "axum")]
#[path = "pg/middleware.rs"]
mod middleware;
#[cfg(feature = "keystore")]
#[path = "pg/migration.rs"]
mod migration;
#[cfg(feature = "keystore")]
#[path = "pg/store.rs"]
mod store;
