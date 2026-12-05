//! Retry policy for REST calls. Pure and verified.
//!
//! `verus/policy.rs` holds the Verus spec and the proofs for this file. Make
//! the same change in both files. The test `verus_bodies_match` compares
//! the bodies.
//!
//! The rules:
//!
//! - A 429 or a `THROTTLED` answer retries after the wait that Shopify
//!   asks for. Shopify did not run the request.
//! - A connect error retries with backoff. No request left the client.
//! - A 5xx or a lost reply retries only for an idempotent call. A create
//!   that is not idempotent never goes out two times.
//! - Other outcomes end the call.

/// Largest number of attempts for one call: the first try and 10 retries.
pub const MAX_ATTEMPTS: u32 = 11;
/// Wait for a throttle that has no wait hint. Shopify recommends 1 s.
pub const DEFAULT_RETRY_AFTER_MS: u64 = 1_000;

/// Returns the wait in ms before retry number `attempt` (1-based):
/// `initial * 2^(attempt - 1)`, capped at `cap`.
#[must_use]
pub const fn backoff_ms(initial: u64, attempt: u32, cap: u64) -> u64 {
    let mut b = if initial <= cap { initial } else { cap };
    let mut i = 1;
    while i < attempt {
        // At the cap or at zero: stop early. A large `attempt` costs no time.
        if b == cap {
            return b;
        }
        if b == 0 {
            return b;
        }
        // Compare without overflow: `cap - b <= b` is `2b >= cap`.
        b = if cap - b <= b { cap } else { b * 2 };
        i += 1;
    }
    b
}

/// The class of one attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// HTTP 2xx.
    Success,
    /// HTTP 429, or a `THROTTLED` GraphQL error. Shopify did not run the
    /// request.
    RateLimited,
    /// HTTP 5xx. Shopify can have run the request.
    ServerError,
    /// The connection failed. No request left the client.
    NotSent,
    /// The request left the client, but no full reply came back: a timeout,
    /// a reset, or a lost body. Shopify can have run the request.
    MaybeSent,
    /// Other HTTP status.
    ClientError,
}

/// What the client does next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Return the result as it is.
    Done,
    /// Wait this many ms, then try again.
    Retry(u64),
    /// Stop. Return the last error.
    GiveUp,
}

/// Retry rules for one call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryRule {
    /// Attempts in total, 1 to [`MAX_ATTEMPTS`].
    pub max_attempts: u32,
    /// First backoff for connect errors, 5xx and lost replies.
    pub initial_backoff_ms: u64,
    /// Largest wait before a retry.
    pub max_wait_ms: u64,
}

/// Decides the next step after attempt number `attempt` (1-based).
///
/// - Throttle: retry after `retry_after_ms` if attempts remain and the wait is
///   not more than the cap.
/// - Connect error: retry with backoff if attempts remain.
/// - 5xx and lost replies: retry with backoff only when `idempotent`.
/// - Other outcomes: done.
#[must_use]
pub const fn decide(
    outcome: Outcome,
    attempt: u32,
    idempotent: bool,
    retry_after_ms: Option<u64>,
    rule: &RetryRule,
) -> Step {
    match outcome {
        Outcome::Success | Outcome::ClientError => Step::Done,
        Outcome::RateLimited => {
            let wait = match retry_after_ms {
                Some(w) => w,
                None => DEFAULT_RETRY_AFTER_MS,
            };
            if attempt < rule.max_attempts && wait <= rule.max_wait_ms {
                Step::Retry(wait)
            } else {
                Step::GiveUp
            }
        }
        Outcome::NotSent => {
            if attempt < rule.max_attempts {
                Step::Retry(backoff_ms(
                    rule.initial_backoff_ms,
                    attempt,
                    rule.max_wait_ms,
                ))
            } else {
                Step::GiveUp
            }
        }
        Outcome::ServerError | Outcome::MaybeSent => {
            if idempotent && attempt < rule.max_attempts {
                Step::Retry(backoff_ms(
                    rule.initial_backoff_ms,
                    attempt,
                    rule.max_wait_ms,
                ))
            } else {
                Step::GiveUp
            }
        }
    }
}

/// Returns `true` when the last outcome of a call leaves its effect
/// unknown: a call that is not idempotent got a 5xx or lost its reply.
#[must_use]
pub const fn outcome_unknown(outcome: Outcome, idempotent: bool) -> bool {
    match outcome {
        Outcome::ServerError | Outcome::MaybeSent => !idempotent,
        _ => false,
    }
}

#[cfg(test)]
mod tests;
