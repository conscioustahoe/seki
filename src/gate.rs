// Gates: the steps where a run stops for a person to approve, skip or reject what comes next.
// Flows write some (`approve:`); seki adds the rest from the environment's `gates` policy.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::flow::{Blocks, Kind, Step, ROOT};
use crate::project::Gates;

/// Who put a gate there, which decides what it covers.
#[derive(Debug, Clone, Copy, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// An `approve:` step in a flow: the rest of its flow.
    Author,
    /// Every write in the run.
    Plan,
    /// Every step in its section.
    Section,
    /// The write right after it.
    Write,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Gate {
    pub message: String,
    pub scope: Scope,
    /// The steps that skipping this gate skips.
    pub covers: Vec<usize>,
}

impl Gate {
    pub fn author(message: String) -> Self {
        Gate { message, scope: Scope::Author, covers: vec![] }
    }
}

/// What a person decides at a gate.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    /// Go on with what the gate covers.
    Approve,
    /// Leave what the gate covers out and go on with the rest.
    Skip,
    /// Stop the run here.
    Reject,
}

/// steps with the gates policy asks for added, and what every gate covers worked out.
pub fn add_gates(steps: Vec<Step>, blocks: &Blocks, policy: Gates) -> Vec<Step> {
    let mut steps = match policy {
        Gates::None => steps,
        // A section that runs on its own is approved on its own.
        Gates::Plan => with_plan_gate(with_section_gates(steps, blocks, |s| blocks.get(s).separate), blocks),
        Gates::Section => with_section_gates(steps, blocks, |_| true),
        Gates::Step => with_write_gates(steps),
    };
    resolve_covers(&mut steps, blocks);
    steps
}

fn gate_step(name: &str, block: usize, scope: Scope, message: String) -> Step {
    Step::new(name, block, Kind::Approve(Gate { message, scope, covers: vec![] }))
}

/// One gate for every write that run all does.
fn with_plan_gate(mut steps: Vec<Step>, blocks: &Blocks) -> Vec<Step> {
    let writes = steps.iter().filter(|s| s.is_write() && !blocks.separate(s.block)).count();
    if writes > 0 {
        let message = format!("{writes} write{} in this run. Approving lets all of them go ahead.", plural(writes));
        steps.insert(0, gate_step("approve plan", ROOT, Scope::Plan, message));
    }
    steps
}

/// A gate in front of every section picked that writes, unless an `approve:` step already covers
/// its writes.
fn with_section_gates(steps: Vec<Step>, blocks: &Blocks, picked: impl Fn(usize) -> bool) -> Vec<Step> {
    let covered = covered_by_authors(&steps, blocks);
    let unasked: BTreeSet<usize> = steps
        .iter()
        .enumerate()
        .filter(|(i, s)| s.is_write() && !covered.contains(i))
        .map(|(_, s)| blocks.section(s.block))
        .filter(|section| picked(*section))
        .collect();
    let mut out = Vec::with_capacity(steps.len() + unasked.len());
    let mut seen = BTreeSet::new();
    for step in steps {
        let section = blocks.section(step.block);
        if unasked.contains(&section) && seen.insert(section) {
            let title = &blocks.get(section).title;
            out.push(gate_step("approve section", section, Scope::Section, format!("{title}: approve its writes.")));
        }
        out.push(step);
    }
    out
}

/// A gate in front of every write, unless an `approve:` step is right before it.
fn with_write_gates(steps: Vec<Step>) -> Vec<Step> {
    let mut out: Vec<Step> = Vec::with_capacity(steps.len());
    for step in steps {
        let asked = out.last().is_some_and(|s| s.gate().is_some());
        if let (Some(what), false) = (step.kind.write_label(), asked) {
            out.push(gate_step("approve write", step.block, Scope::Write, format!("{what} on a protected environment")));
        }
        out.push(step);
    }
    out
}

/// The steps some `approve:` step covers.
fn covered_by_authors(steps: &[Step], blocks: &Blocks) -> BTreeSet<usize> {
    (0..steps.len())
        .filter(|i| matches!(steps[*i].gate(), Some(g) if g.scope == Scope::Author))
        .flat_map(|i| covers(steps, blocks, i))
        .collect()
}

fn resolve_covers(steps: &mut [Step], blocks: &Blocks) {
    for i in 0..steps.len() {
        if steps[i].gate().is_some() {
            let covered = covers(steps, blocks, i);
            if let Kind::Approve(gate) = &mut steps[i].kind {
                gate.covers = covered;
            }
        }
    }
}

/// The steps the gate at index covers, by its scope.
fn covers(steps: &[Step], blocks: &Blocks, index: usize) -> Vec<usize> {
    let Some(gate) = steps[index].gate() else { return vec![] };
    let gate_block = steps[index].block;
    let later = index + 1..steps.len();
    match gate.scope {
        Scope::Plan => later.filter(|j| steps[*j].is_write() && !blocks.separate(steps[*j].block)).collect(),
        Scope::Section => later.filter(|j| blocks.section(steps[*j].block) == gate_block).collect(),
        Scope::Author => later.filter(|j| blocks.within(steps[*j].block, gate_block)).collect(),
        Scope::Write => later.take(1).collect(),
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

#[cfg(test)]
mod tests {
    use crate::flow::Flow;
    use crate::project::tests::project;

    const PROJECT: &str = "name: shop\nenvironments:\n  - {name: local, base_url: 'http://x'}\n  - {name: plan, base_url: 'http://x', protected: true, gates: plan}\n  - {name: section, base_url: 'http://x', protected: true, gates: section}\n  - {name: prod, base_url: 'http://x', protected: true}\n";

    const FILES: &[(&str, &str)] = &[
        ("project.yaml", PROJECT),
        ("prs/1.yaml", "name: One\nsteps:\n  - http: {path: /a}\n  - http: {method: post, path: /b}\n"),
        ("prs/2.yaml", "name: Two\nsteps:\n  - approve: go?\n  - http: {method: DELETE, path: /c}\n"),
        ("prs/3.yaml", "name: Three\nsteps:\n  - http: {path: /d}\n"),
        ("releases/r.yaml", "name: R\nsteps:\n  - use: prs/1\n  - use: prs/2\n  - use: prs/3\n"),
    ];

    /// Each step as `name` or, for a gate, `name [covered indices]`.
    fn plan(env: &str) -> Vec<String> {
        let p = project(FILES);
        let f = Flow::load(&p, "releases/r", Some(p.env(env).unwrap())).unwrap();
        f.steps.iter().map(|s| s.gate().map_or(s.name.clone(), |g| format!("{} {:?}", s.name, g.covers))).collect()
    }

    #[test]
    fn no_gates_by_default_when_unprotected() {
        assert_eq!(plan("local"), ["GET /a", "POST /b", "approve [3]", "DELETE /c", "GET /d"]);
    }

    #[test]
    fn step_policy_asks_before_every_write() {
        assert_eq!(plan("prod"), ["GET /a", "approve write [2]", "POST /b", "approve [4]", "DELETE /c", "GET /d"]);
    }

    #[test]
    fn a_command_that_only_reads_asks_nothing() {
        let p = project(&[
            ("project.yaml", PROJECT),
            ("prs/9.yaml", "name: Nine\nsteps:\n  - {run: gh release view, reads: true}\n  - run: gh release edit\n"),
        ]);
        let f = Flow::load(&p, "prs/9", Some(p.env("prod").unwrap())).unwrap();
        let names: Vec<&str> = f.steps.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["gh release view", "approve write", "gh release edit"]);
    }

    #[test]
    fn plan_policy_asks_once_for_every_write() {
        assert_eq!(plan("plan"), ["approve plan [2, 4]", "GET /a", "POST /b", "approve [4]", "DELETE /c", "GET /d"]);
    }

    #[test]
    fn section_policy_asks_per_section_unless_the_flow_already_does() {
        assert_eq!(plan("section"), ["approve section [1, 2]", "GET /a", "POST /b", "approve [4]", "DELETE /c", "GET /d"]);
    }
}
