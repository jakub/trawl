// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Log only protocol vocabulary, including when the request was rejected
//! or the connection ended before a reply could be sent.

use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use rmcp::model::ProtocolVersion;
use serde::Deserialize;
use tokio::time::Instant;
use trawl_mcp::tools::schema::{
    COMPARE, CONTEXT, FIELDS, INVESTIGATION, ORIENT, READ, SEARCH, SIGHTINGS,
};

const UNKNOWN: &str = "unknown";

#[derive(Deserialize)]
pub(super) struct Envelope {
    pub(super) method: String,
    params: Option<Params>,
}

#[derive(Deserialize)]
struct Params {
    name: Option<String>,
    #[serde(rename = "protocolVersion")]
    version: Option<String>,
    #[serde(rename = "_meta")]
    meta: Option<Meta>,
}

#[derive(Deserialize)]
struct Meta {
    #[serde(rename = "io.modelcontextprotocol/protocolVersion")]
    version: Option<String>,
}

#[derive(Deserialize)]
struct Reply {
    error: Option<serde::de::IgnoredAny>,
    result: Option<ResultFields>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResultFields {
    is_error: Option<bool>,
    protocol_version: Option<String>,
}

pub(super) struct Summary {
    start: Instant,
    method: &'static str,
    tool: &'static str,
    version: &'static str,
    prefix: Option<String>,
    outcome: &'static str,
    status: Option<StatusCode>,
}

fn version(raw: &str) -> &'static str {
    ProtocolVersion::KNOWN_VERSIONS
        .iter()
        .map(ProtocolVersion::as_str)
        .find(|v| *v == raw)
        .unwrap_or(UNKNOWN)
}

impl Summary {
    pub(super) fn new() -> Self {
        Self {
            start: Instant::now(),
            method: UNKNOWN,
            tool: UNKNOWN,
            version: UNKNOWN,
            prefix: None,
            outcome: "disconnected",
            status: None,
        }
    }

    pub(super) fn key(&mut self, token: &str) {
        // Fleet keys carry a public eight-character prefix after flt_.
        self.prefix = token
            .strip_prefix("flt_")
            .filter(|s| s.len() > 8)
            .and_then(|s| s.get(..8))
            .filter(|s| {
                s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            })
            .map(str::to_owned);
    }

    pub(super) fn request(&mut self, headers: &HeaderMap, rpc: &Envelope) {
        self.method = [
            "initialize",
            "server/discover",
            "skills/list",
            "skills/get",
            "tools/list",
            "tools/call",
            "resources/list",
            "resources/read",
            "resources/templates/list",
            "ping",
            "notifications/initialized",
            "notifications/cancelled",
            "prompts/list",
            "prompts/get",
        ]
        .into_iter()
        .find(|m| *m == rpc.method)
        .unwrap_or(UNKNOWN);
        let tool = self.method == "tools/call";
        let params = rpc.params.as_ref();
        if tool {
            self.tool = [
                ORIENT,
                SEARCH,
                READ,
                FIELDS,
                CONTEXT,
                SIGHTINGS,
                COMPARE,
                INVESTIGATION,
            ]
            .into_iter()
            .find(|t| Some(*t) == params.and_then(|p| p.name.as_deref()))
            .unwrap_or(UNKNOWN);
        }
        self.version = version(if self.method == "initialize" {
            params.and_then(|p| p.version.as_deref()).unwrap_or(UNKNOWN)
        } else {
            params
                .and_then(|p| p.meta.as_ref()?.version.as_deref())
                .or_else(|| headers.get("mcp-protocol-version")?.to_str().ok())
                .unwrap_or("2025-03-26")
        });
    }

    pub(super) async fn finish(&mut self, response: Response) -> Response {
        self.status = Some(response.status());
        if !response.status().is_success() {
            self.outcome = "rejected";
            return response;
        }
        self.outcome = "success";
        if !response
            .headers()
            .get(header::CONTENT_TYPE)
            .is_some_and(|h| h.as_bytes().starts_with(b"application/json"))
        {
            return response;
        }
        let (parts, body) = response.into_parts();
        // rmcp has already serialized a single JSON reply. Retain those
        // bytes unchanged, inspecting only its protocol-level fields.
        let Ok(bytes) = to_bytes(body, usize::MAX).await else {
            self.outcome = "failed";
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        if let Ok(reply) = serde_json::from_slice::<Reply>(&bytes) {
            if reply.error.is_some() {
                self.outcome = "rpc_error";
            } else if reply.result.as_ref().and_then(|r| r.is_error) == Some(true) {
                self.outcome = "tool_error";
            }
            if let Some(v) = reply
                .result
                .as_ref()
                .and_then(|r| r.protocol_version.as_deref())
            {
                self.version = version(v);
            }
        }
        Response::from_parts(parts, Body::from(bytes))
    }
}

impl Drop for Summary {
    fn drop(&mut self) {
        tracing::info!(
            method = self.method,
            tool = self.tool,
            protocol_version = self.version,
            outcome = self.outcome,
            status = self.status.map_or(0, |s| s.as_u16()),
            duration_ms = self.start.elapsed().as_millis(),
            key_prefix = self.prefix.as_deref().unwrap_or(UNKNOWN),
            "MCP request"
        );
    }
}
