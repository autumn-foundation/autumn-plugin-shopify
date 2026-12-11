//! The tasks of this repository. Each CI step runs one of them.

use crate::{SELF_CHECK, Step, Task};

/// The file that the `verus` task checks.
pub const VERUS_SPECS: &[&str] = &["verus/policy.rs"];

/// The tasks, in the order of `cargo xtask list`.
pub const TASKS: &[Task] = &[
    Task {
        name: "fmt",
        about: "Check the format of each crate.",
        steps: &[Step::Cargo(&["fmt", "--all", "--", "--check"])],
    },
    Task {
        name: "clippy",
        about: "Lint each target with warnings denied.",
        steps: &[Step::Cargo(&[
            "clippy",
            "--locked",
            "--all-targets",
            "--all-features",
            "--",
            "-D",
            "warnings",
        ])],
    },
    Task {
        name: "self-check",
        about: "Lint and test the xtask crate: the task table and the CI guards.",
        steps: SELF_CHECK,
    },
    Task {
        name: "test",
        about: "Run the tests, then the README and API doc examples.",
        steps: &[
            Step::Cargo(&["test", "--locked", "--all-targets", "--all-features"]),
            Step::Cargo(&["test", "--locked", "--doc", "--all-features"]),
        ],
    },
    Task {
        name: "coverage",
        about: "Run the tests with coverage. Fail under 85% of the lines.",
        steps: &[Step::Cargo(&[
            "llvm-cov",
            "--locked",
            "--all-features",
            "--fail-under-lines",
            "85",
        ])],
    },
    Task {
        name: "verus",
        about: "Build Verus at the pinned commit and verify the policy spec.",
        steps: &[Step::Run("verus", crate::verus::run)],
    },
];

/// The tasks of `cargo xtask ci`, in the order of the CI jobs.
pub const CI: &[&str] = &["fmt", "clippy", "self-check", "test", "coverage", "verus"];

/// The tasks that only run locally. CI does not run them.
pub const LOCAL: &[&str] = &[];
