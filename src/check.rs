// Checking a step's output against its `expect`, and reading its `captures`.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::flow::{Kind, Step};
use crate::secrets::Secrets;
use crate::template::{as_text, fill_value, pick, Vars};

/// What a step's output says: expectation lines, each starting with ✓ or ✕, the values it
/// captures, and the ones it captures as secrets.
pub struct Checked {
    pub lines: Vec<String>,
    pub captured: Vars,
    pub secrets: Secrets,
}

/// Check output against the step's `expect` and read its captures. Expected values may use
/// {{captures}} from earlier steps.
pub fn check(step: &Step, output: &Value, vars: &Vars) -> Checked {
    let Step { kind, expect, captures, secrets, .. } = step;
    let want = |v: &Value| fill_value(v, vars, &Secrets::new()).map(|v| as_text(&v)).unwrap_or_else(|e| e);
    let mut lines = Vec::new();
    let data = match kind {
        Kind::Http(_) => {
            let status = output["status"].as_u64().unwrap_or(0);
            lines.push(match expect.status {
                Some(want) => mark(status == u64::from(want), format!("status {status}, expected {want}")),
                None => mark((200..300).contains(&status), format!("status {status}, expected 2xx")),
            });
            &output["body"]
        }
        Kind::Sql { .. } => {
            let rows = output["rows"].as_array().map(Vec::len).unwrap_or(0);
            if let Some(want) = expect.rows {
                lines.push(mark(rows == want, format!("{rows} rows, expected {want}")));
            }
            if let Some(expected) = &expect.value {
                let got = output["rows"][0].as_object().and_then(|r| r.values().next()).cloned().unwrap_or(Value::Null);
                lines.push(mark(as_text(&got) == want(expected), format!("value {got}, expected {}", want(expected))));
            }
            &output["rows"]
        }
        Kind::Run { .. } | Kind::Workflow(_) | Kind::Report(_) => {
            let code = output["exit_code"].as_i64().unwrap_or(-1);
            lines.push(mark(code == 0, format!("exit code {code}, expected 0")));
            &Value::Null
        }
        Kind::Approve { .. } => &Value::Null,
    };
    for (path, expected) in &expect.json {
        lines.push(match pick(data, path) {
            Ok(got) => mark(as_text(got) == want(expected), format!("{path} = {got}, expected {}", want(expected))),
            Err(e) => mark(false, e),
        });
    }
    let captured = read(data, captures, &mut lines);
    let secrets = read(data, secrets, &mut lines);
    Checked { lines, captured, secrets }
}

/// Each name's value at its path in data. A path that is not there fails a line.
fn read(data: &Value, paths: &BTreeMap<String, String>, lines: &mut Vec<String>) -> BTreeMap<String, String> {
    let mut values = BTreeMap::new();
    for (name, path) in paths {
        match pick(data, path) {
            Ok(v) => {
                values.insert(name.clone(), as_text(v));
            }
            Err(e) => lines.push(mark(false, format!("capture {name}: {e}"))),
        }
    }
    values
}

/// Whether every check line passed.
pub fn all_passed(lines: &[String]) -> bool {
    lines.iter().all(|l| l.starts_with('✓'))
}

fn mark(ok: bool, what: String) -> String {
    format!("{} {what}", if ok { '✓' } else { '✕' })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::{Expect, Http};
    use serde_json::json;

    fn step(kind: Kind, expect: Expect, captures: &[(&str, &str)]) -> Step {
        let captures = captures.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        Step { expect, captures, ..Step::new("s", 0, kind) }
    }

    #[test]
    fn checks_and_captures() {
        let http = Kind::Http(Http { method: "GET".into(), path: "/".into(), headers: Default::default(), body: None, auth: None });
        let out = json!({"status": 200, "body": {"data": {"id": "po_1", "state": "paid"}}});
        let expect = Expect { json: BTreeMap::from([("data.state".into(), json!("{{state}}"))]), ..Default::default() };
        let vars = Vars::from([("state".to_string(), "paid".to_string())]);
        let Checked { lines, captured, .. } = check(&step(http, expect, &[("order", "data.id"), ("x", "nope")]), &out, &vars);
        assert_eq!(captured["order"], "po_1");
        assert!(all_passed(&lines[..2]), "{lines:?}");
        assert!(lines[2].starts_with("✕ capture x"));

        let sql = Kind::Sql { query: "select 1".into() };
        let out = json!({"rows": [{"count": 3}]});
        let expect = Expect { value: Some(json!("3")), rows: Some(1), ..Default::default() };
        let Checked { lines, captured, .. } = check(&step(sql, expect, &[("n", "0.count")]), &out, &Vars::new());
        assert!(all_passed(&lines), "{lines:?}");
        assert_eq!(captured["n"], "3");
    }

    #[test]
    fn value_is_the_first_column_selected() {
        // As psql prints `select version_num, applied from ...`: the first column sorts last.
        let out = json!({"rows": serde_json::from_str::<Value>(r#"[{"version_num": "b8e4", "applied": true}]"#).unwrap()});
        let expect = Expect { value: Some(json!("b8e4")), ..Default::default() };
        let Checked { lines, .. } = check(&step(Kind::Sql { query: "q".into() }, expect, &[]), &out, &Vars::new());
        assert!(all_passed(&lines), "{lines:?}");
    }
}
