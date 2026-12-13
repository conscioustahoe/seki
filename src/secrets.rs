// Secrets: KEY=VALUE files in ~/.config/seki/, one per environment. Values never leave seki unredacted.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub type Secrets = BTreeMap<String, String>;

pub fn secrets_path(env: &str) -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    PathBuf::from(home).join(".config/seki").join(format!(".env.{env}"))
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
