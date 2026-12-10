// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#[path = "../src/test_support.rs"]
mod test_support;

#[path = "proxy/asset_delivery.rs"]
mod asset_delivery;
#[path = "proxy/listener.rs"]
mod listener;
#[path = "proxy/log_colour.rs"]
mod log_colour;
#[path = "proxy/origin_guard.rs"]
mod origin_guard;
#[path = "proxy/security_headers.rs"]
mod security_headers;
#[path = "proxy/session_lifecycle.rs"]
mod session_lifecycle;
#[path = "proxy/upstream_redirect.rs"]
mod upstream_redirect;
#[path = "proxy/upstream_tls.rs"]
mod upstream_tls;
