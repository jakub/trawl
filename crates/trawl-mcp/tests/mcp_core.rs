// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

mod support;

#[path = "mcp_core_suite/handshake.rs"]
mod handshake;
#[path = "mcp_core_suite/hints.rs"]
mod hints;
#[path = "mcp_core_suite/no_server_dependency.rs"]
mod no_server_dependency;
#[path = "mcp_core_suite/render.rs"]
mod render;
#[path = "mcp_core_suite/schemas.rs"]
mod schemas;
