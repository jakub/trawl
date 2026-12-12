// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The MCP listener (ADR-0072) through the production serving function,
//! against a recording stand-in for trawld, and the process's log output.

#![allow(
    clippy::too_many_lines,
    reason = "ADR-0071 exempts test code from clippy::too_many_lines"
)]

#[path = "../src/test_support.rs"]
mod test_support;

/// trawl-mcp's typed fixtures, for the trawld answers the tools parse.
#[path = "../../trawl-mcp/tests/support/mod.rs"]
mod mcp_fixtures;

#[path = "mcp/support.rs"]
mod support;

#[path = "mcp/admission.rs"]
mod admission;
#[path = "mcp/auth.rs"]
mod auth;
#[path = "mcp/deadline.rs"]
mod deadline;
#[path = "mcp/process_log.rs"]
mod process_log;
#[path = "mcp/surface.rs"]
mod surface;
#[path = "mcp/writes.rs"]
mod writes;
