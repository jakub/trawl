// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

mod common;

#[expect(
    clippy::too_many_lines,
    reason = "ADR-0071 exempts test code from clippy::too_many_lines"
)]
#[path = "mcp_pg_suite/mcp_conformance.rs"]
mod mcp_conformance;
#[expect(
    clippy::too_many_lines,
    reason = "ADR-0071 exempts test code from clippy::too_many_lines"
)]
#[path = "mcp_pg_suite/mcp_http.rs"]
mod mcp_http;
#[expect(
    clippy::too_many_lines,
    reason = "ADR-0071 exempts test code from clippy::too_many_lines"
)]
#[path = "mcp_pg_suite/mcp_investigation.rs"]
mod mcp_investigation;
#[path = "mcp_pg_suite/skills.rs"]
mod skills;
#[path = "mcp_pg_suite/web_mcp.rs"]
mod web_mcp;
