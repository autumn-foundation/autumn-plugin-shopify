//! Verus spec and proof for `src/policy.rs`.
//!
//! Make the same change in this file and in `src/policy.rs`.
//! Run: `verus verus/policy.rs`.

use vstd::prelude::*;

verus! {

/// Largest number of attempts for one call: the first try and 10 retries.
pub const MAX_ATTEMPTS: u32 = 11;
/// Wait for a throttle that has no wait hint. Shopify recommends 1 s.
pub const DEFAULT_RETRY_AFTER_MS: u64 = 1_000;

// ------------------------------------------------------------------ backoff

pub open spec fn spec_min(a: int, b: int) -> int {
    if a <= b { a } else { b }
}

/// Spec: `initial * 2^(attempt - 1)`, capped at `cap`.
pub open spec fn spec_backoff(initial: int, attempt: int, cap: int) -> int
    decreases attempt,
{
    if attempt <= 1 {
        spec_min(initial, cap)
    } else {
        spec_min(spec_backoff(initial, attempt - 1, cap) * 2, cap)
    }
}

proof fn lemma_backoff_bounds(initial: int, attempt: int, cap: int)
    requires
        initial >= 0,
        cap >= 0,
    ensures
        0 <= spec_backoff(initial, attempt, cap) <= cap,
    decreases attempt,
{
    if attempt > 1 {
        lemma_backoff_bounds(initial, attempt - 1, cap);
    }
}

/// The backoff does not decrease from one attempt to the next.
proof fn lemma_backoff_monotonic(initial: int, attempt: int, cap: int)
    requires
        initial >= 0,
        cap >= 0,
        attempt >= 1,
    ensures
        spec_backoff(initial, attempt, cap) <= spec_backoff(initial, attempt + 1, cap),
{
    lemma_backoff_bounds(initial, attempt, cap);
}

/// Once the backoff reaches the cap, it stays at the cap.
proof fn lemma_backoff_stays_at_cap(initial: int, i: int, j: int, cap: int)
    requires
        cap >= 0,
        1 <= i <= j,
        spec_backoff(initial, i, cap) == cap,
    ensures
        spec_backoff(initial, j, cap) == cap,
    decreases j - i,
{
    if j > i {
        lemma_backoff_stays_at_cap(initial, i, j - 1, cap);
    }
}

/// Once the backoff is zero, it stays zero.
proof fn lemma_backoff_stays_at_zero(initial: int, i: int, j: int, cap: int)
    requires
        cap >= 0,
        1 <= i <= j,
        spec_backoff(initial, i, cap) == 0,
    ensures
        spec_backoff(initial, j, cap) == 0,
    decreases j - i,
{
    if j > i {
        lemma_backoff_stays_at_zero(initial, i, j - 1, cap);
    }
}

/// Returns the wait in ms before retry number `attempt` (1-based).
pub fn backoff_ms(initial: u64, attempt: u32, cap: u64) -> (r: u64)
    ensures
        r <= cap,
        r == spec_backoff(initial as int, attempt as int, cap as int),
{
    let mut b: u64 = if initial <= cap { initial } else { cap };
    let mut i: u32 = 1;
    while i < attempt
        invariant
            1 <= i,
            attempt == 0 ==> i == 1,
            attempt >= 1 ==> i <= attempt,
            b <= cap,
            b == spec_backoff(initial as int, i as int, cap as int),
        decreases attempt - i,
    {
        // At the cap or at zero: stop early. A large `attempt` costs no time.
        if b == cap {
            proof {
                lemma_backoff_stays_at_cap(initial as int, i as int, attempt as int, cap as int);
            }
            return b;
        }
        if b == 0 {
            proof {
                lemma_backoff_stays_at_zero(initial as int, i as int, attempt as int, cap as int);
            }
            return b;
        }
        // Compare without overflow: `cap - b <= b` is `2b >= cap`.
        b = if cap - b <= b { cap } else { b * 2 };
        i = i + 1;
    }
    // Attempt 0 and attempt 1 have the same spec value.
    assert(attempt == 0 ==> spec_backoff(initial as int, attempt as int, cap as int)
        == spec_backoff(initial as int, 1, cap as int));
    b
}

// ------------------------------------------------------------ retry decision

/// The class of one attempt.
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
    /// The request left the client, but no full reply came back.
    MaybeSent,
    /// Other HTTP status.
    ClientError,
}

/// What the client does next.
pub enum Step {
    /// Return the result as it is.
    Done,
    /// Wait this many ms, then try again.
    Retry(u64),
    /// Stop. Return the last error.
    GiveUp,
}

/// Retry rules for one call.
pub struct RetryRule {
    /// Attempts in total, 1 to `MAX_ATTEMPTS`.
    pub max_attempts: u32,
    /// First backoff for connect errors, 5xx and lost replies.
    pub initial_backoff_ms: u64,
    /// Largest wait before a retry.
    pub max_wait_ms: u64,
}

/// Spec: Shopify can have run the request.
pub open spec fn spec_maybe_ran(outcome: Outcome) -> bool {
    outcome is ServerError || outcome is MaybeSent
}

/// Spec: a wait-and-retry is allowed for this outcome.
pub open spec fn spec_retryable(outcome: Outcome, idempotent: bool) -> bool {
    match outcome {
        Outcome::RateLimited | Outcome::NotSent => true,
        Outcome::ServerError | Outcome::MaybeSent => idempotent,
        _ => false,
    }
}

/// Decides the next step after attempt number `attempt` (1-based).
pub fn decide(
    outcome: Outcome,
    attempt: u32,
    idempotent: bool,
    retry_after_ms: Option<u64>,
    rule: &RetryRule,
) -> (s: Step)
    ensures
        // Bounded attempts.
        s is Retry ==> attempt < rule.max_attempts,
        // Bounded wait.
        s is Retry ==> s->Retry_0 <= rule.max_wait_ms,
        // A create that is not idempotent never repeats after Shopify can
        // have run it.
        s is Retry ==> spec_retryable(outcome, idempotent),
        (s is Retry && !idempotent) ==> !spec_maybe_ran(outcome),
        // Success and client errors end the call. Only they give Done.
        (outcome is Success || outcome is ClientError) ==> s is Done,
        s is Done ==> (outcome is Success || outcome is ClientError),
        // A connect error with attempts left always retries after the
        // capped backoff.
        (outcome is NotSent && attempt < rule.max_attempts) ==> s == Step::Retry(spec_backoff(
            rule.initial_backoff_ms as int,
            attempt as int,
            rule.max_wait_ms as int,
        ) as u64),
        // An idempotent call with attempts left retries a 5xx or a lost
        // reply after exactly the capped backoff.
        (spec_maybe_ran(outcome) && idempotent && attempt < rule.max_attempts) ==> s
            == Step::Retry(spec_backoff(
            rule.initial_backoff_ms as int,
            attempt as int,
            rule.max_wait_ms as int,
        ) as u64),
        // A 429 with a wait in the cap and attempts left always retries.
        (outcome is RateLimited && attempt < rule.max_attempts && (match retry_after_ms {
            Some(w) => w <= rule.max_wait_ms,
            None => DEFAULT_RETRY_AFTER_MS <= rule.max_wait_ms,
        })) ==> s is Retry,
        // A 429 retry waits exactly as long as Shopify asks.
        (outcome is RateLimited && s is Retry) ==> s->Retry_0 == (match retry_after_ms {
            Some(w) => w,
            None => DEFAULT_RETRY_AFTER_MS,
        }),
{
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
        },
        Outcome::NotSent => {
            if attempt < rule.max_attempts {
                Step::Retry(backoff_ms(rule.initial_backoff_ms, attempt, rule.max_wait_ms))
            } else {
                Step::GiveUp
            }
        },
        Outcome::ServerError | Outcome::MaybeSent => {
            if idempotent && attempt < rule.max_attempts {
                Step::Retry(backoff_ms(rule.initial_backoff_ms, attempt, rule.max_wait_ms))
            } else {
                Step::GiveUp
            }
        },
    }
}

/// Returns `true` when the last outcome of a call leaves its effect
/// unknown: a call that is not idempotent got a 5xx or lost its reply.
pub fn outcome_unknown(outcome: Outcome, idempotent: bool) -> (r: bool)
    ensures
        r <==> (spec_maybe_ran(outcome) && !idempotent),
{
    match outcome {
        Outcome::ServerError | Outcome::MaybeSent => !idempotent,
        _ => false,
    }
}

// ------------------------------------------------------- client loop model

/// The outcome for a reply code in the loop model: 0 success, 1 429, 2 5xx,
/// 3 connect error, 4 lost reply, other codes a client error.
pub fn outcome_of(code: u8) -> (o: Outcome)
    ensures
        (code == 2 || code == 4) <==> spec_maybe_ran(o),
{
    if code == 0 {
        Outcome::Success
    } else if code == 1 {
        Outcome::RateLimited
    } else if code == 2 {
        Outcome::ServerError
    } else if code == 3 {
        Outcome::NotSent
    } else if code == 4 {
        Outcome::MaybeSent
    } else {
        Outcome::ClientError
    }
}

/// Model of the retry loop in `src/client.rs`: start at attempt 1, call
/// `decide`, add 1 per retry. `replies[i]` is the reply code of attempt
/// `i + 1`.
///
/// Returns the last attempt, the number of sends that Shopify can have
/// run, and whether the call reports an unknown outcome. Over the whole
/// call: attempts are bounded, and a call that is not idempotent reaches
/// Shopify with a run at most one time. When that one send can have run,
/// the call reports an unknown outcome.
pub fn retry_loop_model(replies: &Vec<u8>, idempotent: bool, rule: &RetryRule) -> (r: (
    u32,
    u32,
    bool,
))
    requires
        1 <= rule.max_attempts,
        replies.len() >= rule.max_attempts as int,
    ensures
        1 <= r.0 <= rule.max_attempts,
        !idempotent ==> r.1 <= 1,
        (!idempotent && r.1 == 1) ==> r.2,
        r.2 ==> !idempotent,
{
    let mut attempt: u32 = 1;
    let mut ran: u32 = 0;
    loop
        invariant
            1 <= attempt <= rule.max_attempts,
            replies.len() >= rule.max_attempts as int,
            !idempotent ==> ran == 0,
            ran < attempt,
        decreases rule.max_attempts - attempt,
    {
        let code = replies[(attempt - 1) as usize];
        let outcome = outcome_of(code);
        let step = decide(outcome, attempt, idempotent, None, rule);
        if code == 2 || code == 4 {
            ran = ran + 1;
        }
        match step {
            Step::Retry(_) => {},
            _ => {
                let unknown = outcome_unknown(outcome, idempotent);
                return (attempt, ran, unknown);
            },
        }
        attempt = attempt + 1;
    }
}

fn main() {
}

} // verus!
