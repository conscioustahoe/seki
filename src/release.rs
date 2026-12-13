// Drafting a release plan from its GitHub release: one `use` per PR between the common checks.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::project::{ReleaseSettings, PRS};
use crate::template::{fill_known, Vars};

/// PR numbers linked in a GitHub release body, in order.
pub fn pr_numbers(body: &str) -> Vec<u64> {
    let mut out = Vec::new();
    for part in body.split("/pull/").skip(1) {
        let n: String = part.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(n) = n.parse() {
            if !out.contains(&n) {
                out.push(n);
            }
        }
    }
    out
}

/// The release plan from the project's template: its steps with `prs` replaced by one `use` per
/// PR, `{{tag}}` and each flag filled in, and its `finally`. Claude and the user fill in each PR's
/// steps.
pub fn release_yaml(
    template: &ReleaseSettings,
    tag: &str,
    url: &str,
    prs: &[u64],
    flags: &BTreeMap<String, bool>,
) -> Result<String, String> {
    let mut values = Vars::from([("tag".to_string(), tag.to_string())]);
    values.extend(flags.iter().map(|(k, v)| (k.clone(), v.to_string())));
    let mut steps = Vec::new();
    for step in &template.steps {
        match step.as_str() {
            Some(PRS) => steps.extend(prs.iter().map(|n| json!({ "use": format!("prs/{n}") }))),
            Some(path) => steps.push(json!({ "use": path })),
            None => steps.push(fill_template(step, &values)),
        }
    }
    let mut flow = json!({ "name": tag, "steps": steps });
    if !template.finally.is_empty() {
        flow["finally"] = fill_template(&Value::Array(template.finally.clone()), &values);
    }
    let yaml = serde_yaml::to_string(&flow).map_err(|e| e.to_string())?;
    Ok(format!("# {url}\n{yaml}"))
}

/// v with the given `{{name}}`s filled in, in every string. Others stay, for the plan to fill when
/// it runs.
fn fill_template(v: &Value, values: &Vars) -> Value {
    match v {
        Value::String(text) => Value::String(fill_known(text, values)),
        Value::Array(items) => Value::Array(items.iter().map(|i| fill_template(i, values)).collect()),
        Value::Object(map) => Value::Object(map.iter().map(|(k, i)| (k.clone(), fill_template(i, values))).collect()),
        other => other.clone(),
    }
}

/// A PR plan to fill in later, starting from the template's fields: it only asks before going on.
pub fn pr_stub_yaml(template: &ReleaseSettings, n: u64, title: &str) -> String {
    let mut flow = template.pr.clone();
    flow.insert("name".into(), json!(format!("#{n} {title}")));
    flow.insert("steps".into(), json!([{ "approve": format!("PR {n}: {title}. No checks written yet. Go on?") }]));
    serde_yaml::to_string(&flow).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::{Flow, Kind};
    use crate::project::tests::{project, PROJECT};

    const TEMPLATE: &str = "
steps: [{use: common/deploy, with: {tag: '{{tag}}', migration: '{{migration}}'}}, prs, common/wrap-up]
finally: [{name: revoke the key, http: {method: DELETE, path: '/keys/{{key_id}}', auth: user}}]
pr: {stage: PR checks, include: [common/smoke]}
";

    #[test]
    fn drafts_a_release_from_its_template() {
        let body = "* feat by @a in https://github.com/o/r/pull/2008\n* fix in https://github.com/o/r/pull/2010\n**Full Changelog**: https://github.com/o/r/compare/v1...v2";
        assert_eq!(pr_numbers(body), [2008, 2010]);
        let template: ReleaseSettings = serde_yaml::from_str(TEMPLATE).unwrap();
        let p = project(&[
            ("project.yaml", PROJECT),
            ("common/deploy.yaml", "name: D\nparams: [tag]\nsteps:\n  - run: migrate\n    if: '{{migration}}'\n"),
            ("common/smoke.yaml", "name: S\nsteps: []\n"),
            ("common/wrap-up.yaml", "name: W\nsteps: []\n"),
        ]);
        for d in ["prs", "releases"] {
            std::fs::create_dir_all(p.dir.join(d)).unwrap();
        }
        let flags = BTreeMap::from([("migration".to_string(), false)]);
        std::fs::write(p.dir.join("releases/v2.yaml"), release_yaml(&template, "v2", "https://x", &[2008], &flags).unwrap()).unwrap();
        std::fs::write(p.dir.join("prs/2008.yaml"), pr_stub_yaml(&template, 2008, "feat: \"quoted\" title")).unwrap();
        let f = Flow::load(&p, "releases/v2", None).unwrap();
        assert_eq!(f.name, "v2");
        assert_eq!(f.blocks.get(1).title, "D (migration: false, tag: v2)");
        assert!(
            matches!(&f.steps[0].kind, Kind::Approve(gate) if gate.message.contains("\"quoted\"")),
            "no migration step: the flag is false"
        );
        assert_eq!(f.blocks.get(f.steps[0].block).stage, "PR checks");
        let revoke = f.steps.last().unwrap();
        assert_eq!(revoke.name, "revoke the key");
        assert!(matches!(&revoke.kind, Kind::Http(h) if h.path == "/keys/{{key_id}}"), "names the release does not set stay");
    }

    #[test]
    fn without_a_template_a_release_is_its_prs() {
        let yaml = release_yaml(&ReleaseSettings::default(), "v3", "https://x", &[7, 8], &BTreeMap::new()).unwrap();
        let flow: Value = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(flow, json!({ "name": "v3", "steps": [{ "use": "prs/7" }, { "use": "prs/8" }] }));
    }
}
