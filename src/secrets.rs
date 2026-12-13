// Secrets: KEY=VALUE files in ~/.config/seki/, one per environment. Values never leave seki unredacted.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub type Secrets = BTreeMap<String, String>;

pub fn secrets_path(env: &str) -> PathBuf {
    crate::machine::config_dir().join(format!(".env.{env}"))
}

/// Set name's value in the file at path, or with None remove it. Other lines stay as they are.
/// The file is created private, and kept private.
pub fn set_secret(path: &Path, name: &str, value: Option<&str>) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if name.is_empty() || name.contains(['=', '\n']) {
        return Err(format!("`{name}` is not a secret name"));
    }
    let value = value.map(str::trim).filter(|v| !v.is_empty());
    if value.is_some_and(|v| v.contains('\n')) {
        return Err(format!("{name}: a secret is one line"));
    }
    load_secrets(path)?;
    let old = std::fs::read_to_string(path).unwrap_or_default();
    let is_name = |line: &str| line.split_once('=').is_some_and(|(k, _)| k.trim() == name);
    let mut lines: Vec<String> = old.lines().filter(|l| !is_name(l)).map(String::from).collect();
    lines.extend(value.map(|v| format!("{name}={v}")));
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    file.write_all((lines.join("\n") + "\n").as_bytes()).map_err(|e| format!("{}: {e}", path.display()))
}

/// KEY=VALUE lines. A missing file means no secrets. A file others can read is refused.
pub fn load_secrets(path: &Path) -> Result<Secrets, String> {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = std::fs::metadata(path) else { return Ok(Secrets::new()) };
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(format!("{} is mode {mode:o}. Run chmod 600 on it.", path.display()));
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().trim_matches('"').to_string()))
        .collect())
}

/// The secrets of one run: the environment file's, plus the answers to what the environment asks
/// for when a run starts. Only names it asks for are taken; blank answers are left out.
pub fn with_answers(mut secrets: Secrets, answers: Secrets, asked: &[String]) -> Result<Secrets, String> {
    for (name, value) in answers {
        if !asked.contains(&name) {
            return Err(format!("{name} is not asked for on this environment"));
        }
        if !value.trim().is_empty() {
            secrets.insert(name, value.trim().to_string());
        }
    }
    Ok(secrets)
}

/// Every secret value in text replaced by its `${NAME}`.
pub fn redact(text: &str, secrets: &Secrets) -> String {
    secrets.iter().filter(|(_, v)| v.len() >= 4).fold(text.to_string(), |t, (k, v)| t.replace(v.as_str(), &format!("${{{k}}}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setting_a_secret_keeps_the_rest_and_the_file_private() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!("seki-env-{}", uuid::Uuid::new_v4()));
        set_secret(&path, "A", Some("1")).unwrap();
        std::fs::write(&path, "# note\nA=1\nB=2\n").unwrap();
        set_secret(&path, "A", Some(" 3 ")).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "# note\nB=2\nA=3\n");
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        set_secret(&path, "B", None).unwrap();
        assert_eq!(load_secrets(&path).unwrap(), Secrets::from([("A".into(), "3".into())]));
        assert!(set_secret(&path, "C=D", Some("x")).is_err());
    }

    #[test]
    fn secrets_file_must_be_private() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!("seki-env-{}", uuid::Uuid::new_v4()));
        std::fs::write(&path, "# local\nPG_URL=\"postgres://x\"\nAPI_KEY = k\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load_secrets(&path).unwrap_err().contains("chmod 600"));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let s = load_secrets(&path).unwrap();
        assert_eq!(s["PG_URL"], "postgres://x");
        assert_eq!(s["API_KEY"], "k");
        assert!(load_secrets(&path.with_extension("missing")).unwrap().is_empty());
    }

    #[test]
    fn answers_join_the_file_secrets() {
        let file = Secrets::from([("API_KEY".to_string(), "k".to_string())]);
        let asked = ["SESSION_TOKEN".to_string()];
        let answers = Secrets::from([("SESSION_TOKEN".to_string(), " tok \n".to_string())]);
        let run = with_answers(file.clone(), answers, &asked).unwrap();
        assert_eq!((run["API_KEY"].as_str(), run["SESSION_TOKEN"].as_str()), ("k", "tok"));
        let blank = Secrets::from([("SESSION_TOKEN".to_string(), " ".to_string())]);
        assert!(!with_answers(file.clone(), blank, &asked).unwrap().contains_key("SESSION_TOKEN"));
        let unasked = Secrets::from([("API_KEY".to_string(), "other".to_string())]);
        assert!(with_answers(file, unasked, &asked).is_err(), "an answer cannot replace a file secret");
    }

    #[test]
    fn redacts_secret_values() {
        let secrets = Secrets::from([("API_KEY".to_string(), "sk_live_123".to_string()), ("X".to_string(), "ab".to_string())]);
        assert_eq!(redact("key sk_live_123 used ab", &secrets), "key ${API_KEY} used ab", "values under 4 chars stay");
    }
}
