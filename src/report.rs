// The release report: a few lines for Slack once a release passed.

use crate::flow::{Kind, ROOT};
use crate::run::{Run, Status};
use crate::template::fill_known;

/// The report of run up to step `upto`: a line per section that ran, filled with what the run
/// captured, and how many checks passed. Sections whose summary is empty are left out.
pub fn slack_text(run: &Run, upto: usize) -> String {
    let flow = &run.flow;
    let passed: Vec<usize> =
        (0..upto).filter(|i| !matches!(flow.steps[*i].kind, Kind::Approve(_)) && run.results[*i].status == Status::Pass).collect();
    let mut sections: Vec<usize> = Vec::new();
    for i in 0..upto {
        let section = flow.section_of(i);
        if section != ROOT && !sections.contains(&section) {
            sections.push(section);
        }
    }
    let lines = sections.into_iter().filter_map(|section| {
        let block = flow.blocks.get(section);
        let ran = passed.iter().any(|i| flow.section_of(*i) == section);
        (!block.summary.is_empty() && ran).then(|| format!("• {} ✓", fill_known(&block.summary, &run.captured)))
    });
    let mut text = vec![format!("✅ {} released to {}", flow.name, run.env)];
    text.extend(lines);
    text.push(format!("{} checks passed", passed.len()));
    text.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::Flow;
    use crate::project::tests::project;
    use crate::run::StepResult;

    #[test]
    fn reports_each_section_that_ran_with_its_summary() {
        let p = project(&[
            ("project.yaml", "name: b\nenvironments:\n  - {name: prod, base_url: 'http://x'}\n"),
            ("common/deploy.yaml", "name: Deploy\nsummary: 'Deployed, DB at {{head}}'\nsteps:\n  - approve: go?\n  - sql: select 1\n    captures: {head: 0.v}\n"),
            ("common/key.yaml", "name: Key\nsummary: ''\nsteps:\n  - sql: select 2\n"),
            ("prs/1.yaml", "name: '#1 a fix'\nsteps:\n  - sql: select 3\n"),
            ("prs/2.yaml", "name: '#2 skipped'\nsteps:\n  - sql: select 4\n"),
            ("releases/r.yaml", "name: v1\nsteps:\n  - use: common/deploy\n  - use: common/key\n  - use: prs/1\n  - use: prs/2\n  - report: {slack: HOOK}\n"),
        ]);
        let flow = Flow::load(&p, "releases/r", Some(p.env("prod").unwrap())).unwrap();
        let pass = StepResult::new(Status::Pass);
        let mut results = vec![pass.clone(), pass.clone(), pass.clone(), pass, StepResult::new(Status::Skipped)];
        results.push(StepResult::new(Status::Pending));
        let captured = [("head".to_string(), "abc".to_string())].into();
        let run = Run {
            id: "r".into(),
            flow,
            env: "prod".into(),
            started_at: 0,
            finished_at: None,
            only: None,
            status: Status::Running,
            results,
            captured,
            commit: None,
            section: None,
        };
        assert_eq!(slack_text(&run, 5), "✅ v1 released to prod\n• Deployed, DB at abc ✓\n• #1 a fix ✓\n3 checks passed");
    }
}
