// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One HTTP call, from admission through the last optional read. rmcp
//! spawns each handler. Scope the recovery record to the dispatch future
//! so a cancelled backend cannot take the minted id with it.

use std::cell::RefCell;
use std::time::Duration;

use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use tokio::time::{Instant, timeout_at};
use trawl_client::{ClientError, ErrorCode, InvestigationId};

use crate::render::refusal;

tokio::task_local! {
    static CALL: Call;
}

struct Call {
    deadline: Instant,
    write: RefCell<Option<Write>>,
}

struct Write {
    id: InvestigationId,
    create: bool,
    confirmed: bool,
}

impl Write {
    fn recovery(&self, seen_seq: Option<u64>) -> String {
        let id = self.id.as_str();
        let outcome = if self.confirmed {
            "was recorded"
        } else {
            "has an unknown outcome"
        };
        let mut text = format!(
            "The write to investigation {id} {outcome}. Read the board before retrying: investigation action=read id={id} since=0{}.",
            super::investigation::cursor_argument(seen_seq)
        );
        if self.create {
            text.push(' ');
            text.push_str(&super::investigation::recovery(&self.id, seen_seq));
        }
        text
    }
}

/// Let the normal error renderer fit the diagnostics around the recovery
/// instructions. Once the reply has been capped it is too late to add them.
pub(super) fn unconfirmed(
    tool: &str,
    error: &ClientError,
    sent: Option<&str>,
    seen_seq: Option<u64>,
) -> Option<CallToolResult> {
    let recovery = CALL
        .try_with(|call| {
            let write = call.write.borrow();
            write
                .as_ref()
                .filter(|w| !w.confirmed)
                .map(|w| w.recovery(seen_seq))
        })
        .ok()??;
    Some(refusal::uncertain_write(tool, error, sent, recovery))
}

pub(crate) async fn run(
    deadline: Instant,
    seen_seq: Option<u64>,
    dispatch: impl Future<Output = Result<CallToolResult, ErrorData>>,
) -> Result<CallToolResult, ErrorData> {
    let call = Call {
        deadline,
        write: RefCell::default(),
    };
    CALL.scope(call, async {
        // A ready dispatch wins tokio's timeout even after expiry. Check
        // the clock first so a request delayed in admission cannot write.
        let result = if Instant::now() >= deadline {
            None
        } else {
            tokio::select! {
                biased;
                () = tokio::time::sleep_until(deadline) => None,
                answer = dispatch => Some(answer),
            }
        };
        if let Some(reply) = result {
            return reply;
        }
        let mut text = "The tool timed out.".to_owned();
        if let Some(write) = CALL.with(|call| call.write.take()) {
            text.push(' ');
            text.push_str(&write.recovery(seen_seq));
        }
        let error = refusal::error_result(text);
        Ok(match seen_seq {
            Some(seq) => refusal::with_cursor(&error, seq),
            None => error,
        })
    })
    .await
}

/// Called only at the actual mutation, after input checks and preliminary
/// reads. An attached capture can still time out paging a confirmed step.
pub(super) async fn write<T>(
    id: Option<&InvestigationId>,
    create: bool,
    send: impl Future<Output = Result<T, ClientError>>,
) -> Result<T, ClientError> {
    let Some(id) = id else { return send.await };
    let _ = CALL.try_with(|call| {
        call.write.replace(Some(Write {
            id: id.clone(),
            create,
            confirmed: false,
        }));
    });
    let answer = send.await;
    let _ = CALL.try_with(|call| match &answer {
        Ok(_) => {
            if let Some(write) = call.write.borrow_mut().as_mut() {
                write.confirmed = true;
            }
        }
        Err(error) if refused(error) => {
            call.write.take();
        }
        Err(_) => {}
    });
    answer
}

fn refused(error: &ClientError) -> bool {
    match error {
        ClientError::Server {
            status: 400..=499, ..
        }
        | ClientError::InvalidCa(_)
        | ClientError::InvalidUrl(_) => true,
        ClientError::Server {
            status: 503, error, ..
        } => matches!(
            error.code,
            ErrorCode::RequestLimitReached | ErrorCode::CorpusRecovering
        ),
        _ => matches!(
            error.network_kind(),
            Some(
                trawl_client::NetworkKind::Connect
                    | trawl_client::NetworkKind::UntrustedCertificate
            )
        ),
    }
}

pub(super) async fn optional<T: Default>(work: impl Future<Output = T>) -> T {
    let Ok(deadline) = CALL.try_with(|call| call.deadline) else {
        return work.await;
    };
    let cutoff = deadline - Duration::from_secs(3);
    if Instant::now() >= cutoff {
        return T::default();
    }
    timeout_at(cutoff, work).await.unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn short_deadline_skips_optional_work_only_for_that_call() {
        run(Instant::now() + Duration::from_secs(2), None, async {
            let hint: Option<String> = optional(async { panic!("optional work started") }).await;
            assert!(hint.is_none());
            Ok(CallToolResult::default())
        })
        .await
        .unwrap();
        assert!(optional(async { true }).await);
    }

    #[tokio::test]
    async fn a_timeout_before_dispatch_never_claims_a_write() {
        let error = run(Instant::now(), Some(7), async {
            panic!("expired dispatch started")
        })
        .await
        .unwrap();
        assert_eq!(error.is_error, Some(true));
        assert_eq!(error.structured_content.as_ref().unwrap()["seen_seq"], 7);
        assert!(!refusal::error_body(&error).contains("write"));
    }
}
