//! Minimal `.env` loader. Reads `KEY=VALUE` lines from `.env` and `.env.local` and exports
//! them — but only if the variable is not already set in the shell, so command-line overrides
//! keep precedence:
//!
//!     shell env  >  .env.local  >  .env
//!
//! The format is intentionally small and predictable: one `KEY=VALUE` per line, `#` introduces
//! a comment (whole-line or trailing), and an optional `export ` prefix is allowed so the same
//! file is also valid as `source .env`. Values may be wrapped in `"..."` or `'...'`; the
//! surrounding quotes are stripped. No variable interpolation, no multi-line values — anything
//! fancier should go in the shell.
//!
//! Both files are optional. `.env` is the project-shared template (intended as `.env.example`
//! that the user copies); `.env.local` is the personal override. The repo `.gitignore` excludes
//! both at runtime.

use std::fs;
use std::path::{Path, PathBuf};

/// Load `.env` then `.env.local`, searching the current directory and walking up to the
/// filesystem root. The first ancestor containing either file is the "project root" — both
/// files are loaded from there. This lets us run the binary from `devp2p/` while keeping the
/// `.env` file at the repo root next to `.env.example`. Later files override earlier ones for
/// the same key, but the shell env always wins.
pub fn load() {
    let Some(root) = locate_root() else { return };
    for name in [".env", ".env.local"] {
        let path = root.join(name);
        let Ok(text) = fs::read_to_string(&path) else { continue };
        let loaded = apply(&text);
        if loaded > 0 {
            println!("dotenv: loaded {loaded} keys from {}", path.display());
        }
    }
}

/// Walk up from the current directory looking for the first ancestor that contains either
/// `.env` or `.env.local`. Returns `None` if none is found before hitting the filesystem root.
fn locate_root() -> Option<PathBuf> {
    let mut dir: PathBuf = std::env::current_dir().ok()?;
    loop {
        if has_env_file(&dir) {
            return Some(dir);
        }
        if !dir.pop() {
            return None;
        }
    }
}

fn has_env_file(dir: &Path) -> bool {
    dir.join(".env").is_file() || dir.join(".env.local").is_file()
}

/// Parse the file body and `set_var` each non-comment, non-empty `KEY=VALUE` whose key isn't
/// already in the environment. Returns the number of variables actually set (skips count toward
/// nothing — they were the user's shell setting taking precedence).
fn apply(text: &str) -> usize {
    let mut count = 0;
    for raw in text.lines() {
        let Some((key, value)) = parse_line(raw) else { continue };
        if std::env::var_os(&key).is_some() {
            continue;
        }
        std::env::set_var(&key, &value);
        count += 1;
    }
    count
}

/// Parse one line into `(key, value)`. Returns `None` for blanks, comments, and malformed lines.
fn parse_line(raw: &str) -> Option<(String, String)> {
    let line = raw.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let line = line.strip_prefix("export ").map(str::trim_start).unwrap_or(line);
    let (key, value) = line.split_once('=')?;
    let key = key.trim();
    if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    Some((key.to_string(), unquote(value).to_string()))
}

/// Strip a trailing `# comment` and matched surrounding quotes from a value. The trailing-comment
/// strip is only applied to *unquoted* values, so `KEY="hello # world"` keeps its `#` intact.
fn unquote(raw: &str) -> &str {
    let v = raw.trim_start();
    if let Some(rest) = v.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        return rest;
    }
    if let Some(rest) = v.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return rest;
    }
    match v.find(" #") {
        Some(i) => v[..i].trim_end(),
        None => v.trim_end(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_basic_lines() {
        assert_eq!(parse_line("FOO=bar"), Some(("FOO".into(), "bar".into())));
        assert_eq!(parse_line("  FOO=bar  "), Some(("FOO".into(), "bar".into())));
        assert_eq!(parse_line("export FOO=bar"), Some(("FOO".into(), "bar".into())));
    }

    #[test]
    fn ignores_blanks_and_comments() {
        assert_eq!(parse_line(""), None);
        assert_eq!(parse_line("   "), None);
        assert_eq!(parse_line("# a comment"), None);
        assert_eq!(parse_line("  # indented comment"), None);
    }

    #[test]
    fn strips_trailing_comment_when_unquoted() {
        assert_eq!(parse_line("FOO=bar # tail"), Some(("FOO".into(), "bar".into())));
        assert_eq!(
            parse_line("FOO=\"bar # kept\""),
            Some(("FOO".into(), "bar # kept".into()))
        );
    }

    #[test]
    fn strips_matched_quotes() {
        assert_eq!(parse_line("FOO=\"hello world\""), Some(("FOO".into(), "hello world".into())));
        assert_eq!(parse_line("FOO='hello world'"), Some(("FOO".into(), "hello world".into())));
    }

    #[test]
    fn rejects_malformed_keys() {
        assert_eq!(parse_line("no_equals_here"), None);
        assert_eq!(parse_line("=value"), None);
        assert_eq!(parse_line("bad-key=value"), None);
    }
}
