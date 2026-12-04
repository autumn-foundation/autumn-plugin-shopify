//! Policy tests: tables, properties, and the check that `verus/policy.rs`
//! has the same code.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

use super::*;
use proptest::prelude::*;

const RULE: RetryRule = RetryRule {
    max_attempts: 3,
    initial_backoff_ms: 100,
    max_wait_ms: 1_000,
};

const SPEC: &str = include_str!("../../verus/policy.rs");

/// `src/policy.rs` without its test module line.
fn code() -> &'static str {
    let src = include_str!("../policy.rs");
    &src[..src.find("#[cfg(test)]").unwrap()]
}

/// The `pub const` lines of a file, without `pub const fn`.
fn consts(src: &str) -> Vec<&str> {
    src.lines()
        .map(str::trim)
        .filter(|l| l.starts_with("pub const ") && !l.starts_with("pub const fn"))
        .collect()
}

#[test]
fn constants_match_the_spec() {
    assert_eq!(MAX_ATTEMPTS, 11);
    assert_eq!(DEFAULT_RETRY_AFTER_MS, 1_000);
    let (code, spec) = (consts(code()), consts(SPEC));
    assert_eq!(code, spec, "the two files have other constants");
}

/// The balanced `{ ... }` block that starts at byte `open`.
fn balanced(src: &str, open: usize) -> &str {
    let mut depth = 0;
    for (i, c) in src[open..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return &src[open..=open + i];
        }
    }
    panic!("unbalanced block");
}

/// The body of `fn name`: the first `{` outside parentheses after the
/// name. Spec-only parts (proof blocks, loop invariants, asserts, and
/// comments) are removed, and so is all whitespace.
fn body(src: &str, name: &str) -> String {
    let at = src
        .find(&format!("fn {name}("))
        .unwrap_or_else(|| panic!("no fn {name}"));
    let mut parens = 0i32;
    let open = src[at..]
        .char_indices()
        .find_map(|(i, c)| {
            match c {
                '(' => parens += 1,
                ')' => parens -= 1,
                '{' if parens == 0 => return Some(at + i),
                _ => {}
            }
            None
        })
        .unwrap();
    let mut text = balanced(src, open).to_owned();
    while let Some(p) = text.find("proof {") {
        let block = balanced(&text, p + "proof ".len()).len();
        text.replace_range(p..p + "proof ".len() + block, "");
    }
    while let Some(p) = text.find("invariant") {
        let end = p + text[p..].find("decreases").unwrap();
        let end = end + text[end..].find('{').unwrap();
        text.replace_range(p..end, "");
    }
    while let Some(p) = text.find("assert(") {
        let end = p + text[p..].find(");").unwrap() + 2;
        text.replace_range(p..end, "");
    }
    let text: String = text
        .lines()
        .map(|l| l.split("//").next().unwrap_or_default())
        .collect::<String>()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    text.replace(",}", "}")
        .replace(",)", ")")
        .replace("},", "}")
        .replace(":u64=", "=")
        .replace(":u32=", "=")
        .replace("i=i+1;", "i+=1;")
}

/// The parameters and the return type of `fn name`, with no whitespace.
/// A Verus return binding such as `(r: bool)` becomes `bool`.
fn signature(src: &str, name: &str) -> String {
    let at = src
        .find(&format!("fn {name}("))
        .unwrap_or_else(|| panic!("no fn {name}"));
    let open = at + src[at..].find('(').unwrap();
    let mut depth = 0;
    let close = src[open..]
        .char_indices()
        .find_map(|(i, c)| {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => {}
            }
            (depth == 0).then_some(open + i)
        })
        .unwrap();
    let tail = &src[close + 1..];
    let end = ["ensures", "requires", "{"]
        .iter()
        .filter_map(|k| tail.find(k))
        .min()
        .unwrap();
    let flat = |t: &str| t.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    let output = flat(&tail[..end]);
    let output = output.trim_start_matches("->");
    let output = match output.split_once(':') {
        Some((bind, ty)) if bind.starts_with('(') => ty.strip_suffix(')').unwrap_or(ty),
        _ => output,
    };
    format!("{}->{output}", flat(&src[open..=close]).replace(",)", ")"))
}

/// Names of the `pub const fn` items in this file.
fn code_fns() -> Vec<String> {
    code()
        .lines()
        .filter_map(|l| l.strip_prefix("pub const fn "))
        .map(|l| l.split('(').next().unwrap_or_default().to_owned())
        .collect()
}

#[test]
fn verus_bodies_match() {
    let names = code_fns();
    assert_eq!(names.len(), 3, "{names:?}");
    for name in &names {
        assert_eq!(signature(SPEC, name), signature(code(), name), "fn {name}");
        assert_eq!(body(SPEC, name), body(code(), name), "fn {name}");
    }
}

#[test]
fn drift_check_sees_changes() {
    // The check must see a change in a match arm and in a loop.
    let changed = code().replace("=> !idempotent,", "=> idempotent,");
    assert_ne!(
        body(&changed, "outcome_unknown"),
        body(SPEC, "outcome_unknown")
    );
    let changed = code().replace("i += 1;", "i += 2;");
    assert_ne!(body(&changed, "backoff_ms"), body(SPEC, "backoff_ms"));
    let changed = code().replace(
        "Outcome::ServerError | Outcome::MaybeSent => {\n            if idempotent",
        "Outcome::ServerError | Outcome::MaybeSent => {\n            if true",
    );
    assert_ne!(body(&changed, "decide"), body(SPEC, "decide"));
    // The check must see swapped parameters.
    let changed = code().replace(
        "backoff_ms(initial: u64, attempt: u32, cap: u64)",
        "backoff_ms(attempt: u32, initial: u64, cap: u64)",
    );
    assert_ne!(
        signature(&changed, "backoff_ms"),
        signature(SPEC, "backoff_ms")
    );
}

#[test]
fn backoff_doubles_and_caps() {
    assert_eq!(backoff_ms(100, 0, 1_000), 100);
    assert_eq!(backoff_ms(100, 1, 1_000), 100);
    assert_eq!(backoff_ms(100, 2, 1_000), 200);
    assert_eq!(backoff_ms(100, 4, 1_000), 800);
    assert_eq!(backoff_ms(100, 5, 1_000), 1_000);
    assert_eq!(backoff_ms(5_000, 1, 1_000), 1_000);
    assert_eq!(backoff_ms(u64::MAX, 60, u64::MAX), u64::MAX);
    assert_eq!(backoff_ms(1, u32::MAX, 8), 8);
    assert_eq!(backoff_ms(0, u32::MAX, 8), 0);
}

#[test]
fn decide_table() {
    use Outcome::*;
    let d = |o, a, idem, ra| decide(o, a, idem, ra, &RULE);
    assert_eq!(d(Success, 1, false, None), Step::Done);
    assert_eq!(d(ClientError, 1, true, None), Step::Done);
    assert_eq!(d(RateLimited, 1, false, Some(500)), Step::Retry(500));
    assert_eq!(d(RateLimited, 1, false, None), Step::Retry(1_000));
    assert_eq!(d(RateLimited, 1, false, Some(1_001)), Step::GiveUp);
    assert_eq!(d(RateLimited, 3, false, Some(1)), Step::GiveUp);
    assert_eq!(d(NotSent, 1, false, None), Step::Retry(100));
    assert_eq!(d(NotSent, 2, false, None), Step::Retry(200));
    assert_eq!(d(NotSent, 3, false, None), Step::GiveUp);
    assert_eq!(d(ServerError, 1, false, None), Step::GiveUp);
    assert_eq!(d(MaybeSent, 1, false, None), Step::GiveUp);
    assert_eq!(d(ServerError, 2, true, None), Step::Retry(200));
    assert_eq!(d(MaybeSent, 1, true, None), Step::Retry(100));
    assert_eq!(d(MaybeSent, 3, true, None), Step::GiveUp);
}

#[test]
fn unknown_outcome_table() {
    use Outcome::*;
    assert!(outcome_unknown(ServerError, false));
    assert!(outcome_unknown(MaybeSent, false));
    assert!(!outcome_unknown(ServerError, true));
    assert!(!outcome_unknown(NotSent, false));
    assert!(!outcome_unknown(RateLimited, false));
    assert!(!outcome_unknown(ClientError, false));
    assert!(!outcome_unknown(Success, false));
}

fn outcome() -> impl Strategy<Value = Outcome> {
    prop_oneof![
        Just(Outcome::Success),
        Just(Outcome::RateLimited),
        Just(Outcome::ServerError),
        Just(Outcome::NotSent),
        Just(Outcome::MaybeSent),
        Just(Outcome::ClientError),
    ]
}

proptest! {
    // Same properties as the Verus `ensures` clauses.
    #[test]
    fn decide_invariants(
        o in outcome(),
        attempt in 0u32..20,
        idem: bool,
        ra in proptest::option::of(0u64..5_000),
        max_attempts in 1u32..=MAX_ATTEMPTS,
        init in 0u64..10_000,
        cap in 0u64..10_000,
    ) {
        let rule = RetryRule { max_attempts, initial_backoff_ms: init, max_wait_ms: cap };
        let step = decide(o, attempt, idem, ra, &rule);
        let wait = ra.unwrap_or(DEFAULT_RETRY_AFTER_MS);
        let maybe_ran = matches!(o, Outcome::ServerError | Outcome::MaybeSent);
        if o == Outcome::RateLimited && attempt < max_attempts && wait <= cap {
            prop_assert_eq!(step, Step::Retry(wait));
        }
        if (o == Outcome::NotSent || (maybe_ran && idem)) && attempt < max_attempts {
            prop_assert_eq!(step, Step::Retry(backoff_ms(init, attempt, cap)));
        }
        match step {
            Step::Retry(w) => {
                prop_assert!(attempt < max_attempts);
                prop_assert!(w <= cap);
                prop_assert!(idem || !maybe_ran, "a create went out two times");
            }
            Step::Done => prop_assert!(matches!(o, Outcome::Success | Outcome::ClientError)),
            Step::GiveUp => prop_assert!(!matches!(o, Outcome::Success | Outcome::ClientError)),
        }
    }

    /// A model of the client loop: a create that is not idempotent reaches
    /// Shopify with a possible run at most one time, and then it reports
    /// an unknown outcome.
    #[test]
    fn loop_sends_a_create_at_most_once(
        replies in proptest::collection::vec(outcome(), 10),
        max_attempts in 1u32..=MAX_ATTEMPTS,
    ) {
        let rule = RetryRule { max_attempts, initial_backoff_ms: 1, max_wait_ms: 10_000 };
        let mut ran = 0;
        let mut attempt = 1;
        loop {
            let o = replies[(attempt - 1) as usize];
            if matches!(o, Outcome::ServerError | Outcome::MaybeSent) {
                ran += 1;
            }
            if let Step::Retry(_) = decide(o, attempt, false, None, &rule) {
                attempt += 1;
            } else {
                prop_assert!(ran <= 1);
                prop_assert_eq!(ran == 1, outcome_unknown(o, false));
                break;
            }
        }
        prop_assert!(attempt <= max_attempts);
    }

    /// Same value as the Verus `spec_backoff`, from an independent
    /// formula: `min(initial * 2^(attempt - 1), cap)`, in `u128`.
    #[test]
    fn backoff_matches_closed_form(init: u64, n in 0u32..200, cap: u64) {
        let exp = n.saturating_sub(1).min(64);
        let want = (u128::from(init) << exp).min(u128::from(cap));
        prop_assert_eq!(u128::from(backoff_ms(init, n, cap)), want);
    }
}
