// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

mod support;

#[path = "mcp_tools_suite/attached.rs"]
mod attached;
#[path = "mcp_tools_suite/correlation.rs"]
mod correlation;
#[expect(
    clippy::too_many_lines,
    reason = "ADR-0071 exempts test code from clippy::too_many_lines"
)]
#[path = "mcp_tools_suite/investigation.rs"]
mod investigation;
#[path = "mcp_tools_suite/tools.rs"]
mod tools;
