// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The failure type every `api` call answers with, and the one
//! classifier that reads a failed answer into it ([`http_failure`],
//! ADR-0066).

#![cfg_attr(
    not(target_arch = "wasm32"),
    allow(
        dead_code,
        reason = "api/mod.rs call these on wasm32; the native binary's main only prints a message, so on native only the unit tests use them"
    )
)]

use trawl_api::{ErrorCode, ErrorEnvelope, ErrorResponse};

pub const SESSION_ENDED: &str = "Your session has ended. Sign in again.";

#[derive(Debug, Clone, thiserror::Error)]
pub enum ApiError {
    #[error("network: {0}")]
    Network(String),

    #[error("{}", SESSION_ENDED)]
    Unauthorized {
        envelope: Option<Box<ErrorEnvelope>>,
    },

    #[error("server returned {0}")]
    Status(u16),

    #[error("{}", envelope.message)]
    Server {
        status: u16,
        envelope: Box<ErrorEnvelope>,
    },

    #[error("{}", envelope.message)]
    Query {
        status: u16,
        envelope: Box<ErrorEnvelope>,
    },

    #[error("{}", envelope.message)]
    Recovering {
        status: u16,
        envelope: Box<ErrorEnvelope>,
    },

    #[error("{}", envelope.message)]
    ResourceExhausted {
        status: u16,
        envelope: Box<ErrorEnvelope>,
    },

    #[error("decode: {0}")]
    Decode(String),

    #[error("{0}")]
    Refused(&'static str),
}

impl ApiError {
    /// `None` is not a status class: a network or decode failure means
    /// the request's fate is unknown, which is exactly what callers who
    /// branch on definitiveness (`repin_flow::is_pre_claim_failure`)
    /// have to tell apart from a server that answered.
    #[must_use]
    pub fn http_status(&self) -> Option<u16> {
        match self {
            Self::Status(status)
            | Self::Server { status, .. }
            | Self::Query { status, .. }
            | Self::Recovering { status, .. }
            | Self::ResourceExhausted { status, .. } => Some(*status),
            Self::Unauthorized { .. } => Some(401),
            // A refusal never reached the network, so its fate is not
            // unknown — but it carries no status either.
            Self::Network(_) | Self::Decode(_) | Self::Refused(_) => None,
        }
    }

    #[must_use]
    pub fn envelope(&self) -> Option<&ErrorEnvelope> {
        match self {
            Self::Unauthorized { envelope } => envelope.as_deref(),
            Self::Server { envelope, .. }
            | Self::Query { envelope, .. }
            | Self::Recovering { envelope, .. }
            | Self::ResourceExhausted { envelope, .. } => Some(envelope),
            Self::Network(_) | Self::Status(_) | Self::Decode(_) | Self::Refused(_) => None,
        }
    }

    #[must_use]
    pub fn code(&self) -> Option<&ErrorCode> {
        self.envelope().map(|envelope| &envelope.code)
    }

    #[must_use]
    pub fn is_unauthorized(&self) -> bool {
        matches!(self, Self::Unauthorized { .. })
    }

    #[must_use]
    pub fn query_error(&self) -> Option<&ErrorEnvelope> {
        match self {
            Self::Query { envelope, .. } => Some(envelope.as_ref()),
            _ => None,
        }
    }

    #[must_use]
    pub fn recovering(&self) -> Option<&str> {
        match self {
            Self::Recovering { envelope, .. } => Some(&envelope.message),
            _ => None,
        }
    }

    #[must_use]
    pub fn resource_exhausted(&self) -> Option<&str> {
        match self {
            Self::ResourceExhausted { envelope, .. } => Some(&envelope.message),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kept {
    Query,
    /// The corpus is not settled after a restart or an interrupted
    /// rollup (ADR-0041). Nothing is wrong with the query or the caller,
    /// and the same request can succeed once the server catches up.
    Recovering,
    /// The query used up the memory or scratch space trawld gives queries
    /// (ADR-0056). The server is up and the text is fine, so the underline,
    /// the automatic retry and the empty-result claim all stay off, and the
    /// server's sentence is shown as a notice.
    ResourceExhausted,
    Server,
}

/// No wildcard arm: a code added to the wire enum has to be classified
/// here before this crate compiles again.
#[must_use]
pub fn kept_as(code: &ErrorCode) -> Kept {
    match code {
        ErrorCode::ParseError | ErrorCode::ValidationError => Kept::Query,
        ErrorCode::CorpusRecovering => Kept::Recovering,
        ErrorCode::QueryResourceExhausted => Kept::ResourceExhausted,
        ErrorCode::ExecutionError
        | ErrorCode::ResultTooLarge
        | ErrorCode::AuthError
        | ErrorCode::Forbidden
        | ErrorCode::BadRequest
        | ErrorCode::NotFound
        | ErrorCode::Timeout
        | ErrorCode::IngestError
        | ErrorCode::RateLimited
        | ErrorCode::TooManyStreams
        | ErrorCode::InternalError
        | ErrorCode::ServiceUnavailable
        | ErrorCode::HotBufferFull
        | ErrorCode::IngestBatchTooLarge
        | ErrorCode::PreviewTooLarge
        | ErrorCode::RequestTooLarge
        | ErrorCode::UnsupportedEncoding
        | ErrorCode::RequestLimitReached
        | ErrorCode::ResultGone
        | ErrorCode::ResultUnavailable
        | ErrorCode::ResultCorrupt
        | ErrorCode::CaptureBusy
        | ErrorCode::CaptureQuotaExceeded
        | ErrorCode::CaptureSourceTooLarge
        | ErrorCode::FocusIncomplete
        | ErrorCode::FocusAmbiguous
        | ErrorCode::WindowsOverlap
        | ErrorCode::CorrelationInvalid
        | ErrorCode::SkillConflict
        | ErrorCode::SequenceConflict
        | ErrorCode::InvestigationExists
        | ErrorCode::InvestigationClosed
        | ErrorCode::EvidenceBudgetExceeded
        | ErrorCode::InvalidName
        | ErrorCode::DuplicateName
        | ErrorCode::ManualRunBusy => Kept::Server,
    }
}

#[must_use]
pub fn http_failure(status: u16, body: Option<&str>) -> ApiError {
    let envelope = body
        .and_then(|body| serde_json::from_str::<ErrorResponse>(body).ok())
        .map(|ErrorResponse { error }| Box::new(error));
    if status == 401 {
        return ApiError::Unauthorized { envelope };
    }
    let Some(envelope) = envelope else {
        return ApiError::Status(status);
    };
    match kept_as(&envelope.code) {
        Kept::Query => ApiError::Query { status, envelope },
        Kept::Recovering => ApiError::Recovering { status, envelope },
        Kept::ResourceExhausted => ApiError::ResourceExhausted { status, envelope },
        Kept::Server => ApiError::Server { status, envelope },
    }
}

const INVALID_NAME: &str =
    "Name must not be blank or contain control or invisible formatting characters.";

const DUPLICATE_NAME: &str = "A net with this name already exists. Choose another name.";

#[must_use]
pub fn saved_name_refusal(error: &ApiError) -> String {
    match (error.http_status(), error.code()) {
        (Some(400), Some(ErrorCode::InvalidName)) => return INVALID_NAME.to_owned(),
        (Some(409), Some(ErrorCode::DuplicateName)) => return DUPLICATE_NAME.to_owned(),
        _ => {}
    }
    match error {
        ApiError::Network(_) => {
            "Could not reach the server, so the net may not have been saved.".to_owned()
        }
        ApiError::Decode(_) => {
            "Could not read the server's answer. Reload to see whether the net was saved."
                .to_owned()
        }
        // Both are this client's own fixed sentences.
        ApiError::Unauthorized { .. } | ApiError::Refused(_) => error.to_string(),
        ApiError::Status(status)
        | ApiError::Server { status, .. }
        | ApiError::Query { status, .. }
        | ApiError::Recovering { status, .. }
        | ApiError::ResourceExhausted { status, .. } => {
            format!("Could not save the net (server returned {status}).")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ApiError, DUPLICATE_NAME, INVALID_NAME, Kept, SESSION_ENDED, http_failure, kept_as,
        saved_name_refusal,
    };
    use trawl_api::investigations::SequenceConflict;
    use trawl_api::{ErrorCode, ErrorDetail, ErrorEnvelope, ErrorResponse, ErrorSpan};

    const EVERY_CODE: [(ErrorCode, Kept); 40] = [
        (ErrorCode::ParseError, Kept::Query),
        (ErrorCode::ValidationError, Kept::Query),
        (ErrorCode::ExecutionError, Kept::Server),
        (ErrorCode::ResultTooLarge, Kept::Server),
        (ErrorCode::AuthError, Kept::Server),
        (ErrorCode::Forbidden, Kept::Server),
        (ErrorCode::BadRequest, Kept::Server),
        (ErrorCode::NotFound, Kept::Server),
        (ErrorCode::Timeout, Kept::Server),
        (ErrorCode::IngestError, Kept::Server),
        (ErrorCode::RateLimited, Kept::Server),
        (ErrorCode::TooManyStreams, Kept::Server),
        (ErrorCode::InternalError, Kept::Server),
        (ErrorCode::ServiceUnavailable, Kept::Server),
        (ErrorCode::HotBufferFull, Kept::Server),
        (ErrorCode::IngestBatchTooLarge, Kept::Server),
        (ErrorCode::CorpusRecovering, Kept::Recovering),
        (ErrorCode::PreviewTooLarge, Kept::Server),
        (ErrorCode::RequestTooLarge, Kept::Server),
        (ErrorCode::UnsupportedEncoding, Kept::Server),
        (ErrorCode::RequestLimitReached, Kept::Server),
        (ErrorCode::QueryResourceExhausted, Kept::ResourceExhausted),
        (ErrorCode::ResultGone, Kept::Server),
        (ErrorCode::ResultUnavailable, Kept::Server),
        (ErrorCode::ResultCorrupt, Kept::Server),
        (ErrorCode::CaptureBusy, Kept::Server),
        (ErrorCode::CaptureQuotaExceeded, Kept::Server),
        (ErrorCode::CaptureSourceTooLarge, Kept::Server),
        (ErrorCode::FocusIncomplete, Kept::Server),
        (ErrorCode::FocusAmbiguous, Kept::Server),
        (ErrorCode::WindowsOverlap, Kept::Server),
        (ErrorCode::CorrelationInvalid, Kept::Server),
        (ErrorCode::SkillConflict, Kept::Server),
        (ErrorCode::SequenceConflict, Kept::Server),
        (ErrorCode::InvestigationExists, Kept::Server),
        (ErrorCode::InvestigationClosed, Kept::Server),
        (ErrorCode::EvidenceBudgetExceeded, Kept::Server),
        (ErrorCode::InvalidName, Kept::Server),
        (ErrorCode::DuplicateName, Kept::Server),
        (ErrorCode::ManualRunBusy, Kept::Server),
    ];

    #[test]
    fn every_code_is_kept_as_its_class() {
        for (code, expected) in EVERY_CODE {
            assert_eq!(kept_as(&code), expected, "{code:?}");
        }
    }

    fn full_envelope(code: ErrorCode, message: &str) -> ErrorEnvelope {
        ErrorEnvelope {
            code,
            message: message.to_owned(),
            details: vec![ErrorDetail {
                message: "the detail".to_owned(),
                span: Some(ErrorSpan { start: 3, end: 7 }),
                label: Some("stats".to_owned()),
                hint: Some("the hint".to_owned()),
            }],
            conflict: Some(SequenceConflict {
                expected: 4,
                current: 9,
            }),
        }
    }

    fn body_of(envelope: &ErrorEnvelope) -> String {
        serde_json::to_string(&ErrorResponse {
            error: envelope.clone(),
        })
        .expect("an envelope serializes")
    }

    fn assert_kept_whole(err: &ApiError, sent: &ErrorEnvelope) {
        let kept = err.envelope().expect("the envelope is kept");
        assert_eq!(
            serde_json::to_value(kept).expect("serializes"),
            serde_json::to_value(sent).expect("serializes"),
            "{err:?}"
        );
        assert_eq!(err.code(), Some(&sent.code));
    }

    #[test]
    fn http_failure_preserves_envelope_and_classification() {
        let auth = full_envelope(ErrorCode::AuthError, "session expired");
        let err = http_failure(401, Some(&body_of(&auth)));
        assert!(matches!(err, ApiError::Unauthorized { .. }), "{err:?}");
        assert_kept_whole(&err, &auth);
        assert_eq!(err.http_status(), Some(401));
        assert_eq!(err.to_string(), SESSION_ENDED);
        let parse = full_envelope(ErrorCode::ParseError, "bad");
        assert!(matches!(
            http_failure(401, Some(&body_of(&parse))),
            ApiError::Unauthorized { .. }
        ));
        for body in [Some("<html>401</html>"), Some(r#"{"error":"nope"}"#), None] {
            let err = http_failure(401, body);
            assert!(
                matches!(err, ApiError::Unauthorized { envelope: None }),
                "{body:?}: {err:?}"
            );
            assert_eq!(err.http_status(), Some(401));
        }

        let forbidden = full_envelope(ErrorCode::Forbidden, "cross-origin request rejected");
        let err = http_failure(403, Some(&body_of(&forbidden)));
        assert!(
            matches!(err, ApiError::Server { status: 403, .. }),
            "{err:?}"
        );
        assert_kept_whole(&err, &forbidden);
        assert_eq!(err.to_string(), "cross-origin request rejected");
        let kept = err.envelope().expect("kept");
        assert_eq!(kept.details.len(), 1);
        assert_eq!(kept.details[0].label.as_deref(), Some("stats"));
        assert_eq!(
            kept.conflict,
            Some(SequenceConflict {
                expected: 4,
                current: 9
            })
        );

        for (status, body) in [
            (500, Some("<html><body>Internal Server Error</body></html>")),
            (502, None),
            (502, Some("")),
            (400, Some(r#"{"error":"bad request"}"#)),
            (
                503,
                Some(r#"{"error":{"code":"brand_new_code","message":"nope"}}"#),
            ),
        ] {
            let err = http_failure(status, body);
            assert!(
                matches!(err, ApiError::Status(s) if s == status),
                "{status} {body:?}: {err:?}"
            );
            assert!(err.envelope().is_none());
            assert_eq!(err.to_string(), format!("server returned {status}"));
        }

        for code in [ErrorCode::ParseError, ErrorCode::ValidationError] {
            let sent = full_envelope(code, "the query is wrong");
            let err = http_failure(400, Some(&body_of(&sent)));
            assert!(
                matches!(err, ApiError::Query { status: 400, .. }),
                "{err:?}"
            );
            assert_kept_whole(&err, &sent);
            assert!(err.query_error().is_some());
        }
        let sent = full_envelope(ErrorCode::CorpusRecovering, "still loading");
        let err = http_failure(503, Some(&body_of(&sent)));
        assert!(
            matches!(err, ApiError::Recovering { status: 503, .. }),
            "{err:?}"
        );
        assert_kept_whole(&err, &sent);
        assert_eq!(err.recovering(), Some("still loading"));
        let sent = full_envelope(ErrorCode::QueryResourceExhausted, "out of room");
        let err = http_failure(503, Some(&body_of(&sent)));
        assert!(
            matches!(err, ApiError::ResourceExhausted { status: 503, .. }),
            "{err:?}"
        );
        assert_kept_whole(&err, &sent);
        assert_eq!(err.resource_exhausted(), Some("out of room"));
    }

    #[test]
    fn is_unauthorized_is_every_401_and_nothing_else() {
        let auth = body_of(&ErrorEnvelope::simple(ErrorCode::AuthError, "expired"));
        assert!(http_failure(401, Some(&auth)).is_unauthorized());
        assert!(http_failure(401, None).is_unauthorized());
        for err in [
            http_failure(403, Some(&auth)),
            http_failure(
                403,
                Some(&body_of(&ErrorEnvelope::simple(
                    ErrorCode::Forbidden,
                    "forbidden",
                ))),
            ),
            http_failure(500, None),
            ApiError::Network("offline".to_owned()),
            ApiError::Decode("bad".to_owned()),
            ApiError::Refused("no"),
        ] {
            assert!(!err.is_unauthorized(), "{err:?}");
        }
    }

    #[test]
    fn a_resource_exhausted_refusal_keeps_its_message_as_its_own_failure() {
        let message = "query could not complete with the available query resources; narrow the \
                       time range or simplify the query";
        let body = format!(
            r#"{{"error":{{"code":"query_resource_exhausted","message":"{message}","details":[{{"message":"x","span":{{"start":0,"end":1}}}}]}}}}"#
        );
        let err = http_failure(503, Some(&body));
        assert!(
            matches!(&err, ApiError::ResourceExhausted { status: 503, .. }),
            "{err:?}"
        );
        assert_eq!(err.http_status(), Some(503));
        assert!(err.query_error().is_none());
        assert!(err.recovering().is_none());
        assert_eq!(err.resource_exhausted(), Some(message));
        assert_eq!(err.to_string(), message);
    }

    #[test]
    fn only_the_resource_exhausted_refusal_reads_as_one() {
        for body in [
            r#"{"error":{"code":"corpus_recovering","message":"recovering"}}"#,
            r#"{"error":{"code":"service_unavailable","message":"service unavailable"}}"#,
            r#"{"error":{"code":"parse_error","message":"bad","details":[]}}"#,
        ] {
            let err = http_failure(503, Some(body));
            assert_eq!(err.resource_exhausted(), None, "{body}");
        }
    }

    #[test]
    fn a_corpus_recovering_refusal_keeps_its_message_as_recovering() {
        for message in [
            "Search is unavailable while the server finishes loading data from before its restart.",
            "Search is unavailable while the server finishes an interrupted storage rollup.",
        ] {
            let body =
                format!(r#"{{"error":{{"code":"corpus_recovering","message":"{message}"}}}}"#);
            let err = http_failure(503, Some(&body));
            assert!(
                matches!(&err, ApiError::Recovering { status: 503, .. }),
                "{err:?}"
            );
            assert_eq!(err.http_status(), Some(503));
            assert_eq!(err.recovering(), Some(message));
            assert!(err.query_error().is_none());
            assert_eq!(err.to_string(), message);
        }
    }

    #[test]
    fn service_unavailable_is_not_recovering() {
        let body = r#"{"error":{"code":"service_unavailable","message":"service unavailable"}}"#;
        let err = http_failure(503, Some(body));
        assert!(
            matches!(err, ApiError::Server { status: 503, .. }),
            "{err:?}"
        );
        assert_eq!(err.recovering(), None);
        for err in [
            http_failure(503, None),
            http_failure(401, None),
            ApiError::Network("offline".to_owned()),
        ] {
            assert_eq!(err.recovering(), None, "{err:?}");
        }
    }

    #[test]
    fn a_parse_error_keeps_its_whole_envelope() {
        let body = r#"{"error":{"code":"parse_error","message":"found 'h', expected '(' or ')'","details":[{"message":"found 'h', expected '(' or ')'","span":{"start":43,"end":44},"label":"stats","hint":"close the call"}]}}"#;
        let err = http_failure(400, Some(body));
        assert_eq!(err.http_status(), Some(400));
        assert_eq!(err.to_string(), "found 'h', expected '(' or ')'");
        let envelope = err.query_error().expect("a parse error is a query error");
        assert_eq!(envelope.code, ErrorCode::ParseError);
        assert_eq!(envelope.details.len(), 1);
        let detail = &envelope.details[0];
        assert_eq!(detail.message, "found 'h', expected '(' or ')'");
        let span = detail.span.as_ref().expect("the span survives");
        assert_eq!((span.start, span.end), (43, 44));
        assert_eq!(detail.label.as_deref(), Some("stats"));
        assert_eq!(detail.hint.as_deref(), Some("close the call"));
    }

    #[test]
    fn a_validation_error_keeps_its_spanless_detail() {
        let body = r#"{"error":{"code":"validation_error","message":"unknown function: countt (did you mean 'count'?)","details":[{"message":"unknown function: countt","hint":"did you mean 'count'?"}]}}"#;
        let err = http_failure(400, Some(body));
        let envelope = err
            .query_error()
            .expect("a validation error is a query error");
        assert_eq!(envelope.code, ErrorCode::ValidationError);
        assert_eq!(envelope.details[0].message, "unknown function: countt");
        assert!(envelope.details[0].span.is_none());
        assert_eq!(
            envelope.details[0].hint.as_deref(),
            Some("did you mean 'count'?")
        );
    }

    #[test]
    fn a_detail_free_validation_error_is_still_a_query_error() {
        let body = r#"{"error":{"code":"validation_error","message":"timechart on 'x' is not a timestamp: VARCHAR"}}"#;
        let envelope = http_failure(400, Some(body))
            .query_error()
            .cloned()
            .expect("a validation error is a query error");
        assert!(envelope.details.is_empty());
    }

    #[test]
    fn another_envelope_is_a_server_error_with_its_message() {
        let body = r#"{"error":{"code":"execution_error","message":"query execution failed"}}"#;
        let err = http_failure(500, Some(body));
        assert!(
            matches!(&err, ApiError::Server { status: 500, .. }),
            "{err:?}"
        );
        assert_eq!(err.code(), Some(&ErrorCode::ExecutionError));
        assert!(err.query_error().is_none());
        assert_eq!(err.to_string(), "query execution failed");
    }

    #[test]
    fn a_non_envelope_body_falls_back_to_the_status() {
        for body in [
            None,
            Some(""),
            Some("<html>502 Bad Gateway</html>"),
            Some(r#"{"error":"failed"}"#),
            Some(r#"{"error":{"code":"unavailable","message":"nope"}}"#),
        ] {
            let err = http_failure(500, body);
            assert!(matches!(err, ApiError::Status(500)), "{body:?}: {err:?}");
            assert_eq!(err.to_string(), "server returned 500");
        }
    }

    #[test]
    fn manual_run_busy_is_a_server_refusal() {
        let message = "a manual run is already running; retry after the Retry-After interval";
        let body = format!(r#"{{"error":{{"code":"manual_run_busy","message":"{message}"}}}}"#);
        let err = http_failure(429, Some(&body));
        assert!(
            matches!(&err, ApiError::Server { status: 429, .. }),
            "{err:?}"
        );
        assert_eq!(err.code(), Some(&ErrorCode::ManualRunBusy));
        assert_eq!(err.http_status(), Some(429));
        assert!(err.query_error().is_none());
        assert_eq!(err.to_string(), message);
    }

    fn refusal(status: u16, code: ErrorCode, message: &str) -> ApiError {
        http_failure(
            status,
            Some(&body_of(&ErrorEnvelope::simple(code, message))),
        )
    }

    #[test]
    fn saved_name_refusal_gives_fixed_copy_for_the_two_name_pairs() {
        for message in [
            "name must not be blank or contain control or invisible formatting characters",
            "a reworded sentence",
            "",
        ] {
            assert_eq!(
                saved_name_refusal(&refusal(400, ErrorCode::InvalidName, message)),
                INVALID_NAME,
                "{message:?}"
            );
            assert_eq!(
                saved_name_refusal(&refusal(409, ErrorCode::DuplicateName, message)),
                DUPLICATE_NAME,
                "{message:?}"
            );
        }
    }

    #[test]
    fn saved_name_refusal_is_generic_for_everything_else() {
        let hostile = "<img src=x onerror=alert(1)> /var/lib/trawl/secret";
        let cases = [
            refusal(409, ErrorCode::InvalidName, hostile),
            refusal(400, ErrorCode::DuplicateName, hostile),
            refusal(
                400,
                ErrorCode::BadRequest,
                "name must not be blank or contain control or invisible formatting characters",
            ),
            refusal(
                409,
                ErrorCode::BadRequest,
                "a saved query with this name already exists",
            ),
            refusal(500, ErrorCode::InternalError, hostile),
            refusal(403, ErrorCode::Forbidden, hostile),
            refusal(400, ErrorCode::ParseError, hostile),
            http_failure(502, Some("<html>bad gateway</html>")),
            http_failure(503, None),
        ];
        for err in &cases {
            let status = err.http_status().expect("each case answered");
            let copy = saved_name_refusal(err);
            assert_eq!(
                copy,
                format!("Could not save the net (server returned {status})."),
                "{err:?}"
            );
            assert_ne!(copy, INVALID_NAME);
            assert_ne!(copy, DUPLICATE_NAME);
        }

        let session = refusal(401, ErrorCode::AuthError, hostile);
        assert_eq!(saved_name_refusal(&session), SESSION_ENDED);
        for (err, gone) in [
            (ApiError::Network(hostile.to_owned()), hostile),
            (ApiError::Decode(hostile.to_owned()), hostile),
        ] {
            let copy = saved_name_refusal(&err);
            assert!(!copy.contains(gone), "{copy}");
            assert!(!copy.contains("onerror"), "{copy}");
        }
    }
}
