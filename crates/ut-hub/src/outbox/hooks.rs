//! The outbox's share of `/api/v1` writes ([`CommandHooks`]): `OutboxRetry` goes through the same
//! rules as [`super::Outbox::retry`] (shown version, approved current version, `unknown` needs the
//! owner's word), inside the write transaction that records `client_ops`.

use ut_protocol::api::{ApiError, Command, ErrorCode, WriteResult};

use super::{OutboxError, retry_in_tx};
use crate::api::{CommandHooks, WriteCtx, api_error};
use crate::store::WriteTx;

/// Registered with the `/api/v1` server by `ut-hub`.
#[derive(Debug, Default)]
pub struct OutboxHooks;

impl CommandHooks for OutboxHooks {
    fn write_in_tx(
        &self,
        tx: &WriteTx<'_>,
        _ctx: &WriteCtx,
        cmd: &Command,
    ) -> Option<Result<WriteResult, Box<ApiError>>> {
        let Command::OutboxRetry {
            outbox,
            draft_version,
            confirm_maybe_sent,
        } = cmd
        else {
            return None;
        };
        Some(
            retry_in_tx(
                tx,
                &outbox.0,
                *draft_version,
                confirm_maybe_sent.unwrap_or(false),
            )
            .map(|_| WriteResult::Done)
            .map_err(|e| Box::new(to_api(e))),
        )
    }
}

fn to_api(e: OutboxError) -> ApiError {
    let code = match &e {
        OutboxError::NotFound(_) => ErrorCode::NotFound,
        OutboxError::NotEditable { .. } | OutboxError::StaleVersion { .. } => ErrorCode::Conflict,
        OutboxError::Invalid(_) | OutboxError::RunNotActive(_) => ErrorCode::Forbidden,
        OutboxError::Store(_) => ErrorCode::Unavailable,
    };
    api_error(code, e.to_string())
}
