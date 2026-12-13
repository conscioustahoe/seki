// Seki knows nothing about the services it runs plans for: their words belong in a project's
// settings and plans, not in seki's code, UI or README.

use std::path::Path;

/// Domain words of the first service seki ran against. Examples use a made-up shop instead.
const SERVICE_WORDS: &[&str] = &["payout", "payee", "treasury", "alembic", "duplo", "member", "entity", "backend"];

fn files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files(&path, out);
        } else {
            out.push(path);
        }
    }
}

#[test]
fn no_service_words_in_code_ui_or_readme() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut paths = vec![root.join("README.md")];
    files(&root.join("src"), &mut paths);
    files(&root.join("ui"), &mut paths);
    files(&root.join("docs"), &mut paths);
    let mut found = Vec::new();
    for path in paths {
        let text = std::fs::read_to_string(&path).unwrap().to_lowercase();
        for (n, line) in text.lines().enumerate() {
            for word in SERVICE_WORDS.iter().filter(|w| line.contains(*w)) {
                found.push(format!("{}:{}: {word}", path.strip_prefix(root).unwrap().display(), n + 1));
            }
        }
    }
    assert!(found.is_empty(), "service words in seki:\n{}", found.join("\n"));
}
