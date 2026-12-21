use crate::types::{ConfigFile, FileFormat, Scope};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const MAX_DEPTH: usize = 16;
const JSONC: &str = "opencode.jsonc";
const JSON: &str = "opencode.json";

/// Discover OpenCode config files for the current process.
///
/// Order: `$OPENCODE_CONFIG` → nearest project file → global file.
pub fn discover(project_dir: Option<PathBuf>) -> Vec<ConfigFile> {
    let home = dirs::home_dir();
    let env_override = std::env::var_os("OPENCODE_CONFIG").map(PathBuf::from);
    let project = project_dir.or_else(|| std::env::current_dir().ok());
    discover_in(home.as_deref(), project.as_deref(), env_override.as_deref())
}

/// Testable discovery core.
///
/// `home` and `project_dir` are injected so tests never mutate the process
/// environment. Missing global candidates are still returned (with
/// `exists = false`) so the UI can explain how to create one.
pub fn discover_in(
    home: Option<&Path>,
    project_dir: Option<&Path>,
    env_override: Option<&Path>,
) -> Vec<ConfigFile> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    // 1. Explicit override wins.
    if let Some(raw) = env_override {
        let mut found = false;
        if raw.is_file() {
            push_file(&mut out, &mut seen, raw, Scope::Env);
            found = true;
        } else if raw.is_dir() {
            for name in [JSONC, JSON] {
                let candidate = raw.join(name);
                if candidate.is_file() {
                    push_file(&mut out, &mut seen, &candidate, Scope::Env);
                    found = true;
                }
            }
        }
        if !found {
            out.push(meta(raw, Scope::Env));
        }
    }

    // 2. Project files, nearest first, stopping at the repo root or home.
    if let Some(start) = project_dir {
        let start = std::fs::canonicalize(start).unwrap_or_else(|_| start.to_path_buf());
        let home = home.map(|h| std::fs::canonicalize(h).unwrap_or_else(|_| h.to_path_buf()));
        let mut dir = Some(start.as_path());
        let mut depth = 0usize;

        while let Some(current) = dir {
            for name in [JSONC, JSON] {
                let direct = current.join(name);
                if direct.is_file() {
                    push_file(&mut out, &mut seen, &direct, Scope::Project);
                }
                let nested = current.join(".opencode").join(name);
                if nested.is_file() {
                    push_file(&mut out, &mut seen, &nested, Scope::Project);
                }
            }

            let at_repo_root = current.join(".git").exists();
            let at_home = home.as_deref().map(|h| h == current).unwrap_or(false);
            depth += 1;
            if at_repo_root || at_home || depth >= MAX_DEPTH {
                break;
            }
            dir = current.parent();
        }
    }

    // 3. Global config. Respect XDG_CONFIG_HOME, then fall back to ~/.config.
    if let Some(home) = home {
        let mut dirs: Vec<PathBuf> = Vec::new();
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            let xdg = PathBuf::from(xdg);
            if xdg.is_absolute() {
                dirs.push(xdg.join("opencode"));
            }
        }
        dirs.push(home.join(".config").join("opencode"));

        for dir in &dirs {
            for name in [JSONC, JSON] {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    push_file(&mut out, &mut seen, &candidate, Scope::Global);
                }
            }
        }

        if !out.iter().any(|f| f.scope == Scope::Global) {
            // Still surface a stable path so the empty state can guide the user.
            let fallback = dirs
                .first()
                .cloned()
                .unwrap_or_else(|| home.join(".config").join("opencode"))
                .join(JSONC);
            out.push(meta(&fallback, Scope::Global));
        }
    }

    // Env → project (nearest first) → global.
    out.sort_by_key(|f| f.scope.rank());
    out
}

fn push_file(out: &mut Vec<ConfigFile>, seen: &mut HashSet<String>, path: &Path, scope: Scope) {
    if !path.is_file() {
        return;
    }
    let key = std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .to_string();
    if !seen.insert(key) {
        return;
    }
    out.push(meta(path, scope));
}

fn meta(path: &Path, scope: Scope) -> ConfigFile {
    let metadata = std::fs::metadata(path).ok();
    let size = metadata.as_ref().map(|m| m.len()).unwrap_or(0);
    let modified_ms = metadata
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64);

    ConfigFile {
        path: path.to_string_lossy().to_string(),
        scope,
        exists: path.is_file(),
        format: FileFormat::from_path(path),
        modified_ms,
        size,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn discovers_project_then_global() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let repo = tmp.path().join("repo");
        let sub = repo.join("packages/app");
        fs::create_dir_all(home.join(".config/opencode")).unwrap();
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(&sub).unwrap();

        fs::write(home.join(".config/opencode/opencode.jsonc"), "{}").unwrap();
        fs::write(repo.join("opencode.json"), "{}").unwrap();

        let files = discover_in(Some(&home), Some(&sub), None);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].scope, Scope::Project);
        assert!(files[0].path.ends_with("repo/opencode.json"));
        assert_eq!(files[1].scope, Scope::Global);
        assert!(files[1].exists);
    }

    #[test]
    fn env_override_comes_first() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let custom = tmp.path().join("custom.jsonc");
        fs::create_dir_all(home.join(".config/opencode")).unwrap();
        fs::write(home.join(".config/opencode/opencode.jsonc"), "{}").unwrap();
        fs::write(&custom, "{}").unwrap();

        let files = discover_in(Some(&home), None, Some(&custom));
        assert_eq!(files[0].scope, Scope::Env);
        assert_eq!(files[0].path, custom.to_string_lossy());
    }

    #[test]
    fn missing_global_is_reported() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).unwrap();

        let files = discover_in(Some(&home), None, None);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].scope, Scope::Global);
        assert!(!files[0].exists);
    }
}
