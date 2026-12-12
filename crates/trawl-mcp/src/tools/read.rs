// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `read`: a page of a captured result, or one cell's text, without
//! running anything again (ADR-0058, ADR-0057).

use rmcp::model::CallToolResult;
use serde_json::json;
use trawl_api::CapabilitiesResponse;
use trawl_client::Correlation;
use trawl_core::schema::MAX_FIELD_NAME_BYTES;

use super::attach::may_attach;
use super::orient::object;
use super::schema::{DEFAULT_ROWS, MAX_ROWS, PAGE_MAX_COLUMNS, READ, ReadInput};
use super::{continuations, follow_ups, page_rows, result_view, unencodable};
use crate::backend::Backend;
use crate::render::activity::Continue;
use crate::render::budget::CELL_CONTINUATION;
use crate::render::rows::{encode_page, json_string};
use crate::render::{self, Budget, refusal};
use crate::reply::{CellView, Link, NextAction, ReadAction, ReadReply};

pub const READ_LINK: &str = "read does not repeat the search URL; the search that captured this \
result printed it";

pub async fn run<B: Backend>(backend: &B, input: ReadInput) -> CallToolResult {
    let budget = Budget::new(input.max_bytes);
    let rows = u64::from(input.rows.unwrap_or(DEFAULT_ROWS).clamp(1, MAX_ROWS));
    if input.action == ReadAction::Investigation {
        return investigation(backend, &input, budget).await;
    }
    let Some(result_id) = input.result_id.as_deref() else {
        return refusal::error_result(format!(
            "read with action={} needs result_id, the id search returned.",
            if input.action == ReadAction::Page {
                "page"
            } else {
                "cell"
            }
        ));
    };
    match input.action {
        ReadAction::Page => page(backend, result_id, &input, budget, rows).await,
        _ => cell(backend, result_id, &input, budget, rows).await,
    }
}

async fn investigation<B: Backend>(
    backend: &B,
    input: &ReadInput,
    budget: Budget,
) -> CallToolResult {
    let Some(id) = input
        .investigation_id
        .as_deref()
        .and_then(|id| trawl_api::investigations::InvestigationId::parse(id).ok())
    else {
        return refusal::error_result(
            "read with action=investigation needs investigation_id, 32 lowercase hex digits."
                .to_owned(),
        );
    };
    let since = input.since.unwrap_or(0);
    let (view, entries, outcome) = match super::investigation::board(
        backend,
        &id,
        since,
        Continue::Read,
        input.seen_seq,
    )
    .await
    {
        Ok(board) => board,
        Err(refused) => return refused,
    };
    let reply = ReadReply {
        seen_seq: input.seen_seq,
        outcome,
        action: ReadAction::Investigation,
        result: None,
        correlation: None,
        cell: None,
        investigation: Some(view),
        entries: Some(entries),
        next_actions: Vec::new(),
    };
    render::read(reply, budget, 0)
}

// A result page or cell shows no board activity. Carry the cursor
// through to later pages and attached searches without advancing it.
fn result_cursor(
    result: &trawl_client::CapturedResult,
    prior: Option<u64>,
) -> Result<Option<u64>, CallToolResult> {
    if result.investigation_id.is_some() {
        Ok(Some(prior.unwrap_or(0)))
    } else if prior.is_some() {
        Err(refusal::error_result(
            "read takes seen_seq only for a board or a result kept on one.".to_owned(),
        ))
    } else {
        Ok(None)
    }
}

async fn page<B: Backend>(
    backend: &B,
    result_id: &str,
    input: &ReadInput,
    budget: Budget,
    rows: u64,
) -> CallToolResult {
    let projection = input.columns.as_deref();
    if let Some(refused) = projection.and_then(refused_columns) {
        return refusal::error_result(refused);
    }
    let names: Option<Vec<&str>> =
        projection.map(|columns| columns.iter().map(String::as_str).collect());
    let capabilities = backend.capabilities().await.ok();
    let rows = page_rows(rows, capabilities.as_ref());
    let offset = input.offset.unwrap_or(0);
    let page = match backend
        .result_page(result_id, offset, rows, names.as_deref())
        .await
    {
        Ok(page) => page,
        Err(error) => return refusal::refusal(READ, &error, None),
    };
    let seen_seq = match result_cursor(&page.result, input.seen_seq) {
        Ok(seq) => seq,
        Err(error) => return error,
    };
    let encoded = match encode_page(&page.page, &page.positions, offset) {
        Ok(encoded) => encoded,
        Err(error) => return unencodable(READ, result_id, &error),
    };
    let link = Link {
        url: None,
        reason: Some(READ_LINK.to_owned()),
    };
    let mut view = result_view(&page.result, offset, encoded, Vec::new(), link).await;
    view.read.projection = input.columns.clone();
    // The renderer says this again over the rows it prints, when its
    // budget prints fewer than were read.
    let outcome = render::page_outcome(&view);
    let mut next_actions = continuations(&view);
    let room = next_actions.len() < render::MAX_NEXT_ACTIONS;
    let attached = match (&page.result.correlation, &page.result.investigation_id) {
        (Some(Correlation::Sightings(_)), Some(id)) if room && may_attach(backend).await => {
            Some(id)
        }
        _ => None,
    };
    let correlation = match page.result.correlation.as_ref() {
        Some(correlation) => {
            next_actions.extend(follow_ups(correlation, &page.result, attached).await);
            Some(render::correlation::view(correlation))
        }
        None => None,
    };
    let reply = ReadReply {
        seen_seq,
        outcome,
        action: ReadAction::Page,
        result: Some(view),
        correlation,
        cell: None,
        investigation: None,
        entries: None,
        next_actions,
    };
    render::read(reply, budget, rows)
}

/// A name is named by its index, never echoed.
fn refused_columns(columns: &[String]) -> Option<String> {
    if columns.is_empty() {
        return Some(format!(
            "read: columns names no column; send 1 to {PAGE_MAX_COLUMNS} names, or leave \
             columns out to read every column."
        ));
    }
    if columns.len() > PAGE_MAX_COLUMNS {
        return Some(format!(
            "read: columns names {} columns; at most {PAGE_MAX_COLUMNS} are accepted.",
            columns.len()
        ));
    }
    columns.iter().enumerate().find_map(|(index, name)| {
        if name.is_empty() {
            Some(format!(
                "read: columns[{index}] is empty; columns takes names of 1 to \
                 {MAX_FIELD_NAME_BYTES} bytes."
            ))
        } else if name.len() > MAX_FIELD_NAME_BYTES {
            Some(format!(
                "read: columns[{index}] is {} bytes; columns takes names of 1 to \
                 {MAX_FIELD_NAME_BYTES} bytes. read action=cell reads a column of any name by \
                 its position, which fields source=result gives.",
                name.len()
            ))
        } else if name.contains(',') {
            Some(format!(
                "read: columns[{index}] holds a comma, and trawld splits columns on commas. read \
                 action=cell reads that column by its position, which fields source=result \
                 gives."
            ))
        } else {
            None
        }
    })
}

/// `rows` is the call's `rows` argument, which a cell range does not use.
async fn cell<B: Backend>(
    backend: &B,
    result_id: &str,
    input: &ReadInput,
    budget: Budget,
    rows: u64,
) -> CallToolResult {
    let (Some(row), Some(column)) = (input.row, input.column) else {
        return refusal::error_result(
            "read with action=cell needs both row (the 0-based captured row) and column (the \
             0-based column position)."
                .to_owned(),
        );
    };
    let Ok(position) = usize::try_from(column) else {
        return refusal::error_result(format!("read: column {column} is out of range."));
    };
    let capabilities = backend.capabilities().await.ok();
    // A zero-row page carries the metadata: the column's name and type,
    // and trawld's own answer for an unknown or expired result.
    let meta = match backend.result_page(result_id, row, 0, None).await {
        Ok(page) => page.result,
        Err(error) => return refusal::refusal(READ, &error, None),
    };
    let seen_seq = match result_cursor(&meta, input.seen_seq) {
        Ok(seq) => seq,
        Err(error) => return error,
    };
    let Some(meta_column) = meta.columns.get(position) else {
        return refusal::error_result(format!(
            "read: result {} has {} columns, so there is no column {column}.",
            json_string(&meta.id),
            meta.columns.len()
        ));
    };
    let length = cell_length(budget, capabilities.as_ref());
    let range = match backend
        .result_cell(result_id, row, position, input.byte_offset, Some(length))
        .await
    {
        Ok(range) => range,
        Err(error) => return refusal::refusal(READ, &error, None),
    };
    let next_actions = range
        .next_offset
        .map(|next| NextAction {
            tool: READ.to_owned(),
            arguments: object(json!({
                "action": "cell",
                "result_id": meta.id,
                "row": row,
                "column": column,
                "byte_offset": next,
            })),
            reason: CELL_CONTINUATION.to_owned(),
        })
        .into_iter()
        .collect();
    let reply = ReadReply {
        seen_seq,
        outcome: format!(
            "Cell at row {row}, column {column} of result {}: {} bytes of wire JSON text in all.",
            json_string(&meta.id),
            range.total_bytes
        ),
        action: ReadAction::Cell,
        result: None,
        correlation: None,
        cell: Some(CellView {
            result_id: meta.id.clone(),
            row,
            column,
            name: meta_column.name.clone(),
            ty: range.ty.to_string(),
            offset: range.offset,
            length: range.length,
            total_bytes: range.total_bytes,
            next_offset: range.next_offset,
            text: range.text,
        }),
        investigation: None,
        entries: None,
        next_actions,
    };
    render::read(reply, budget, rows)
}

fn cell_length(budget: Budget, capabilities: Option<&CapabilitiesResponse>) -> u64 {
    let length = budget.bytes() as u64;
    capabilities.map_or(length, |capabilities| {
        length.min(capabilities.bounds.max_wire_bytes)
    })
}
