//! The result of a conformance run: one outcome per case, with text and JSON renderings a CLI
//! can print.

use serde_json::{Value, json};

/// What happened to one case.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CaseOutcome {
    Pass,
    /// The case ran and the runner broke the contract; the text is the error.
    Fail(String),
    /// The runner declares the feature absent in its `Capabilities`; the text says which.
    Skipped(String),
    /// The case could not run because the runner offers no conformance probes it needs. The
    /// suite is incomplete, which is never a pass.
    NotRun(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaseResult {
    pub name: &'static str,
    pub outcome: CaseOutcome,
}

impl CaseResult {
    pub const fn new(name: &'static str, outcome: CaseOutcome) -> Self {
        Self { name, outcome }
    }
}

/// The per-case report of `contract::run_suite`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Report {
    cases: Vec<CaseResult>,
}

impl Report {
    pub fn from_cases(cases: Vec<CaseResult>) -> Self {
        Self { cases }
    }

    pub fn cases(&self) -> &[CaseResult] {
        &self.cases
    }

    fn count(&self, wanted: impl Fn(&CaseOutcome) -> bool) -> usize {
        self.cases.iter().filter(|c| wanted(&c.outcome)).count()
    }

    pub fn passed(&self) -> usize {
        self.count(|o| matches!(o, CaseOutcome::Pass))
    }

    pub fn failed(&self) -> usize {
        self.count(|o| matches!(o, CaseOutcome::Fail(_)))
    }

    pub fn skipped(&self) -> usize {
        self.count(|o| matches!(o, CaseOutcome::Skipped(_)))
    }

    pub fn not_run(&self) -> usize {
        self.count(|o| matches!(o, CaseOutcome::NotRun(_)))
    }

    /// Every case passed or was skipped by a declared-absent capability.
    pub fn is_success(&self) -> bool {
        self.failed() == 0 && self.not_run() == 0
    }

    /// No case failed, but some could not run for lack of probes.
    pub fn is_incomplete(&self) -> bool {
        self.failed() == 0 && self.not_run() > 0
    }

    /// 0 when successful, 1 when a case failed, 2 when incomplete.
    pub fn exit_code(&self) -> i32 {
        if self.failed() > 0 {
            1
        } else if self.not_run() > 0 {
            2
        } else {
            0
        }
    }

    fn verdict(&self) -> &'static str {
        match self.exit_code() {
            0 => "pass",
            1 => "failed",
            _ => "incomplete",
        }
    }

    /// One line per case and a summary.
    pub fn to_text(&self) -> String {
        let mut text = String::new();
        for case in &self.cases {
            let line = match &case.outcome {
                CaseOutcome::Pass => format!("PASS    {}", case.name),
                CaseOutcome::Fail(why) => format!("FAIL    {}: {}", case.name, one_line(why)),
                CaseOutcome::Skipped(why) => format!("SKIP    {} ({})", case.name, one_line(why)),
                CaseOutcome::NotRun(why) => format!("NOT-RUN {} ({})", case.name, one_line(why)),
            };
            text.push_str(&line);
            text.push('\n');
        }
        text.push_str(&format!(
            "{} passed, {} failed, {} skipped, {} not run: {}\n",
            self.passed(),
            self.failed(),
            self.skipped(),
            self.not_run(),
            self.verdict().to_uppercase()
        ));
        text
    }

    pub fn to_json(&self) -> Value {
        let cases: Vec<Value> = self
            .cases
            .iter()
            .map(|case| {
                let (outcome, detail) = match &case.outcome {
                    CaseOutcome::Pass => ("pass", None),
                    CaseOutcome::Fail(why) => ("fail", Some(why)),
                    CaseOutcome::Skipped(why) => ("skipped", Some(why)),
                    CaseOutcome::NotRun(why) => ("not-run", Some(why)),
                };
                let mut value = json!({"name": case.name, "outcome": outcome});
                if let Some(detail) = detail {
                    value["detail"] = json!(detail);
                }
                value
            })
            .collect();
        json!({
            "cases": cases,
            "summary": {
                "passed": self.passed(),
                "failed": self.failed(),
                "skipped": self.skipped(),
                "not_run": self.not_run(),
            },
            "result": self.verdict(),
        })
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
