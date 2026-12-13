// What a run has decided so far — skipped gates, failures, which flows started — and so whether
// a step still runs. A failure skips the rest of its section and the run goes on with the next one,
// unless the failing flow is `required`: then the run stops. A flow's `finally` steps run once the
// flow has started, failure or stop alike.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::flow::{Cleanup, Flow, When};
use crate::template::Vars;

/// Why a step did not run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "cause", rename_all = "snake_case")]
pub enum Skip {
    /// Someone chose Skip at this gate.
    Gate { gate: usize },
    /// A gate that covers it did not pass in this run.
    Unapproved { gate: usize },
    /// It uses `{{name}}`, which this step was to capture and did not.
    Missing { name: String, step: usize },
    /// This step failed earlier in the same section.
    SectionFailed { step: usize },
    /// The run stopped at this step.
    Stopped { step: usize },
    /// A cleanup step whose flow never started: there is nothing to clean up.
    FlowNotStarted,
    /// A `when: failed` cleanup step whose flow passed.
    FlowPassed,
    /// A cleanup step with nothing to undo: `{{name}}` was captured, e.g. the order got approved.
    Done { name: String },
    /// A `sql` step on an environment this machine has no database command for, e.g. prod.
    NoDatabase,
    /// A report step after a step that failed: only releases that passed are reported.
    RunFailed,
}

#[derive(Debug, Default)]
pub struct Progress {
    /// Step → the gate where it was skipped.
    skipped_at_gate: HashMap<usize, usize>,
    /// Section → the first step that failed in it.
    failed_sections: HashMap<usize, usize>,
    /// The step the run stopped at.
    stopped: Option<usize>,
    /// Blocks in which a step ran, and the blocks around them.
    started: HashSet<usize>,
    /// Blocks in which a step failed or a gate was rejected, and the blocks around them.
    failed: HashSet<usize>,
}

impl Progress {
    /// Progress for a resumed run, whose earlier run already ran these steps.
    pub fn resuming(flow: &Flow, ran: impl IntoIterator<Item = usize>) -> Self {
        let mut progress = Progress::default();
        for index in ran {
            progress.ran(flow, index);
        }
        progress
    }

    /// Why step index must not run now, if it must not.
    pub fn blocked(&self, flow: &Flow, index: usize, captured: &Vars) -> Option<Skip> {
        if let Some(&gate) = self.skipped_at_gate.get(&index) {
            return Some(Skip::Gate { gate });
        }
        let step = &flow.steps[index];
        let skip = match &step.finally {
            Some(cleanup) => self.cleanup_blocked(step.block, cleanup, captured),
            None => self
                .stopped
                .map(|step| Skip::Stopped { step })
                .or_else(|| self.failed_sections.get(&flow.section_of(index)).map(|&step| Skip::SectionFailed { step })),
        };
        skip.or_else(|| {
            let missing = step.needs.iter().find(|n| !captured.contains_key(&n.name))?;
            Some(Skip::Missing { name: missing.name.clone(), step: missing.step })
        })
    }

    /// Why a cleanup step of block must not run, if it must not.
    fn cleanup_blocked(&self, block: usize, cleanup: &Cleanup, captured: &Vars) -> Option<Skip> {
        if !self.started.contains(&block) {
            return Some(Skip::FlowNotStarted);
        }
        if cleanup.when == When::Failed && !self.failed.contains(&block) {
            return Some(Skip::FlowPassed);
        }
        let done = cleanup.unless.iter().find(|name| captured.contains_key(*name))?;
        Some(Skip::Done { name: done.clone() })
    }

    /// Skip was chosen at gate: leave out what it covers.
    pub fn skip(&mut self, gate: usize, covers: &[usize]) {
        for &step in covers {
            self.skipped_at_gate.entry(step).or_insert(gate);
        }
    }

    /// Step index ran: its flow and the flows around it have started.
    pub fn ran(&mut self, flow: &Flow, index: usize) {
        self.started.extend(flow.blocks.lineage(flow.steps[index].block));
    }

    /// Step index failed: the rest of its section is skipped, or everything when its flow is required.
    pub fn failed(&mut self, flow: &Flow, index: usize) {
        self.failed.extend(flow.blocks.lineage(flow.steps[index].block));
        if flow.blocks.required(flow.steps[index].block) {
            self.stop(index);
        } else {
            self.failed_sections.entry(flow.section_of(index)).or_insert(index);
        }
    }

    /// The gate at index was rejected: its flow failed and nothing after it runs but cleanup.
    pub fn rejected(&mut self, flow: &Flow, index: usize) {
        self.failed.extend(flow.blocks.lineage(flow.steps[index].block));
        self.stop(index);
    }

    fn stop(&mut self, index: usize) {
        self.stopped.get_or_insert(index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::tests::{project, PROJECT};

    fn flow() -> Flow {
        let p = project(&[
            ("project.yaml", PROJECT),
            ("common/x.yaml", "name: X\nsteps:\n  - approve: go?\n  - http: {method: POST, path: /p}\n    captures: {id: data.id}\n  - http: {path: '/p/{{id}}'}\n"),
        ]);
        Flow::load(&p, "common/x", None).unwrap()
    }

    #[test]
    fn skipping_a_gate_skips_what_it_covers_and_what_needs_it() {
        let f = flow();
        let mut p = Progress::default();
        p.skip(0, &f.steps[0].gate().unwrap().covers);
        assert_eq!(p.blocked(&f, 1, &Vars::new()), Some(Skip::Gate { gate: 0 }));
        let none = Progress::default();
        assert_eq!(none.blocked(&f, 2, &Vars::new()), Some(Skip::Missing { name: "id".into(), step: 1 }));
        assert_eq!(none.blocked(&f, 2, &Vars::from([("id".into(), "po_1".into())])), None);
    }

    #[test]
    fn a_failure_skips_the_rest_of_its_section_only() {
        let p = project(&[
            ("project.yaml", PROJECT),
            ("common/up.yaml", "name: Up\nrequired: true\nsteps:\n  - sql: select 1\n"),
            ("prs/1.yaml", "name: One\nsteps:\n  - sql: select 1\n  - sql: select 2\n"),
            ("prs/2.yaml", "name: Two\nsteps:\n  - sql: select 3\n"),
            ("releases/r.yaml", "name: R\nsteps:\n  - use: common/up\n  - use: prs/1\n  - use: prs/2\n"),
        ]);
        let f = Flow::load(&p, "releases/r", None).unwrap();
        let mut progress = Progress::default();
        progress.failed(&f, 1);
        assert_eq!(progress.blocked(&f, 2, &Vars::new()), Some(Skip::SectionFailed { step: 1 }));
        assert_eq!(progress.blocked(&f, 3, &Vars::new()), None, "the next section still runs");
        progress.failed(&f, 0);
        assert_eq!(progress.blocked(&f, 3, &Vars::new()), Some(Skip::Stopped { step: 0 }), "a required flow failing stops the run");
    }

    #[test]
    fn a_reject_skips_the_rest() {
        let f = flow();
        let mut p = Progress::default();
        p.rejected(&f, 0);
        p.rejected(&f, 1);
        assert_eq!(p.blocked(&f, 2, &Vars::new()), Some(Skip::Stopped { step: 0 }), "the first stop is the one reported");
    }

    #[test]
    fn cleanup_runs_once_its_flow_started_even_after_a_stop() {
        let p = project(&[
            ("project.yaml", PROJECT),
            ("common/pay.yaml", "name: Pay\nsteps:\n  - http: {method: POST, path: /p}\n    captures: {id: data.id}\n  - http: {path: /q}\n    captures: {approved: data.id}\nfinally:\n  - http: {method: DELETE, path: '/p/{{id}}'}\n    when: failed\n    unless: [approved]\n  - sql: select 1\n"),
        ]);
        let f = Flow::load(&p, "common/pay", None).unwrap();
        let (cancel, always) = (2, 3);
        let id = Vars::from([("id".into(), "po_1".into())]);

        let fresh = Progress::default();
        assert_eq!(fresh.blocked(&f, always, &id), Some(Skip::FlowNotStarted));

        let mut passed = Progress::default();
        passed.ran(&f, 0);
        assert_eq!(passed.blocked(&f, cancel, &id), Some(Skip::FlowPassed));
        assert_eq!(passed.blocked(&f, always, &id), None);

        let mut failed = Progress::default();
        failed.ran(&f, 0);
        failed.ran(&f, 1);
        failed.rejected(&f, 1);
        assert_eq!(failed.blocked(&f, cancel, &id), None, "cleanup ignores the stop");
        assert_eq!(
            failed.blocked(&f, cancel, &Vars::new()),
            Some(Skip::Missing { name: "id".into(), step: 0 }),
            "no order, nothing to cancel"
        );
        let approved = Vars::from([("id".into(), "po_1".into()), ("approved".into(), "po_1".into())]);
        assert_eq!(
            failed.blocked(&f, cancel, &approved),
            Some(Skip::Done { name: "approved".into() }),
            "approved orders cannot be canceled"
        );

        let resumed = Progress::resuming(&f, [0]);
        assert_eq!(resumed.blocked(&f, always, &id), None, "steps an earlier run ran count");
    }
}
