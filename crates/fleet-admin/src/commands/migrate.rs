// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use fleet_auth::migrate;
use sqlx::postgres::PgPool;

use crate::error::AdminError;

pub async fn run(pool: &PgPool) -> Result<(), AdminError> {
    migrate(pool).await?;
    // Older consumers reject an unknown Fleet ledger entry. Keep this
    // advisory vocabulary outside the numbered schema history (ADR-0073).
    sqlx::query(
        "INSERT INTO app_permissions (app, permission) VALUES ('trawl', 'skill_write')
         ON CONFLICT (app, permission) DO NOTHING",
    )
    .execute(pool)
    .await
    .map_err(AdminError::RegisterPermissions)?;
    eprintln!("fleet-admin: migrations applied");
    Ok(())
}
