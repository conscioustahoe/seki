// Templates: `{{name}}` takes a var or capture, `${NAME}` a secret. Plus reading values out of JSON.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::secrets::Secrets;

pub type Vars = BTreeMap<String, String>;

/// A piece of template text.
#[derive(Debug, PartialEq)]
enum Segment<'a> {
    Text(&'a str),
    /// `{{name}}`
    Var(&'a str),
    /// `${NAME}`
    Secret(&'a str),
}

const VAR: (&str, &str) = ("{{", "}}");
const SECRET: (&str, &str) = ("${", "}");

/// Text split into plain text and placeholders. An opener with no closer stays text.
fn segments(text: &str) -> Vec<Segment<'_>> {
    let mut out = Vec::new();
    let mut rest = text;
    loop {
        let next = [VAR, SECRET].into_iter().filter_map(|(open, close)| rest.find(open).map(|i| (i, open, close))).min_by_key(|(i, ..)| *i);
        let Some((i, open, close)) = next else { break };
        let after = &rest[i + open.len()..];
        let Some(j) = after.find(close) else { break };
        if i > 0 {
            out.push(Segment::Text(&rest[..i]));
        }
        let name = after[..j].trim();
        out.push(if open == VAR.0 { Segment::Var(name) } else { Segment::Secret(name) });
        rest = &after[j + close.len()..];
    }
    if !rest.is_empty() {
        out.push(Segment::Text(rest));
    }
    out
}

/// The `{{names}}` text uses, in order, each once.
pub fn var_names(text: &str) -> Vec<&str> {
    let mut names = Vec::new();
    for segment in segments(text) {
        if let Segment::Var(name) = segment {
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    names
}

/// text with every `{{name}}` from vars and `${NAME}` from secrets filled in.
pub fn fill(text: &str, vars: &Vars, secrets: &Secrets) -> Result<String, String> {
    let mut out = String::with_capacity(text.len());
    let mut missing = Vec::new();
    for segment in segments(text) {
        let (value, placeholder) = match segment {
            Segment::Text(t) => {
                out.push_str(t);
                continue;
            }
            Segment::Var(name) => (vars.get(name), format!("{}{name}{}", VAR.0, VAR.1)),
            Segment::Secret(name) => (secrets.get(name), format!("{}{name}{}", SECRET.0, SECRET.1)),
        };
        match value {
            Some(v) => out.push_str(v),
            None => missing.push(placeholder),
        }
    }
    if missing.is_empty() {
        Ok(out)
    } else {
        Err(format!("no value for {}", missing.join(", ")))
    }
}

/// text with every `{{name}}` it has a value for filled in. Other placeholders, and every secret,
/// stay as written: for text shown to people, like a gate's message.
pub fn fill_known(text: &str, vars: &Vars) -> String {
    segments(text)
        .into_iter()
        .map(|segment| match segment {
            Segment::Var(name) => vars.get(name).cloned().unwrap_or_else(|| format!("{}{name}{}", VAR.0, VAR.1)),
            Segment::Secret(name) => format!("{}{name}{}", SECRET.0, SECRET.1),
            Segment::Text(text) => text.to_string(),
        })
        .collect()
}

pub fn fill_value(v: &Value, vars: &Vars, secrets: &Secrets) -> Result<Value, String> {
    Ok(match v {
        Value::String(s) => Value::String(fill(s, vars, secrets)?),
        Value::Array(a) => Value::Array(a.iter().map(|x| fill_value(x, vars, secrets)).collect::<Result<_, _>>()?),
        Value::Object(o) => {
            Value::Object(o.iter().map(|(k, x)| Ok((k.clone(), fill_value(x, vars, secrets)?))).collect::<Result<_, String>>()?)
        }
        other => other.clone(),
    })
}

pub fn as_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// The value at a path like `data.id`, `data.0.id` or `items[0].id`.
pub fn pick<'a>(data: &'a Value, path: &str) -> Result<&'a Value, String> {
    let path = path.trim().trim_start_matches('$').replace('[', ".").replace(']', "");
    path.split('.').filter(|k| !k.is_empty()).try_fold(data, |node, key| {
        match node {
            Value::Array(a) => key.parse::<usize>().ok().and_then(|i| a.get(i)),
            Value::Object(o) => o.get(key),
            _ => None,
        }
        .ok_or(format!("`{key}` not found in {path}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fills_vars_and_secrets() {
        let vars = Vars::from([("id".to_string(), "po_1".to_string())]);
        let secrets = Secrets::from([("API_KEY".to_string(), "sk_live_123".to_string())]);
        assert_eq!(fill("/p/{{ id }}?k=${API_KEY}", &vars, &secrets).unwrap(), "/p/po_1?k=sk_live_123");
        assert_eq!(fill("{{x}} ${Y}", &vars, &secrets).unwrap_err(), "no value for {{x}}, ${Y}");
        assert_eq!(fill("open {{ only", &vars, &secrets).unwrap(), "open {{ only");
        assert_eq!(fill_value(&json!({"a": ["{{id}}", 1]}), &vars, &secrets).unwrap(), json!({"a": ["po_1", 1]}));
    }

    #[test]
    fn fills_what_it_knows_for_people() {
        let vars = Vars::from([("id".to_string(), "po_1".to_string())]);
        assert_eq!(fill_known("Approve {{id}} for {{who}} with ${KEY}?", &vars), "Approve po_1 for {{who}} with ${KEY}?");
    }

    #[test]
    fn lists_var_names() {
        assert_eq!(var_names("/p/{{a}}/{{ b }}?k=${KEY}&again={{a}}"), ["a", "b"]);
        assert!(var_names("plain").is_empty());
    }

    #[test]
    fn picks_paths() {
        let body = json!({"data": {"id": "po_1", "items": [{"n": 2}]}});
        assert_eq!(pick(&body, "data.id").unwrap(), "po_1");
        assert_eq!(pick(&body, "data.items[0].n").unwrap(), 2);
        assert!(pick(&body, "data.nope").is_err());
    }
}
