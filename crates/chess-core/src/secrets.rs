//! Loading the Anthropic API key.
//!
//! The key is read from 1Password at startup with the 1Password CLI
//! (`op read "op://<vault>/<item>/credential"`) and kept only in memory. It
//! never goes into config files, logs or the repository. Where the key lives
//! (a secret reference, not the key) is local configuration too, read from,
//! in order:
//!
//! 1. the `CHESS_TUTOR_OP_REF` environment variable;
//! 2. `op-ref.local` in the working directory (gitignored; see
//!    `op-ref.example`);
//! 3. `chess-tutor/op-ref` in the user's config directory.
//!
//! The reference is either a full secret reference
//! (`op://<vault>/<item>/<field>`, read with `op read`) or a bare item ID or
//! name (read with `op item get`, which needs no vault).

use std::path::PathBuf;
use std::process::Command;

/// Environment variable holding the 1Password secret reference.
pub const OP_REF_VAR: &str = "CHESS_TUTOR_OP_REF";

/// Local file, in the working directory, holding the reference.
pub const LOCAL_REF_FILE: &str = "op-ref.local";

/// Fields tried when the reference is a bare item: "credential" on an API
/// Credential item, "password" on a Password or Login item.
const ITEM_FIELDS: &[&str] = &["credential", "password"];

/// An API key that never prints itself.
#[derive(Clone)]
pub struct ApiKey(String);

impl ApiKey {
    pub fn new(key: impl Into<String>) -> ApiKey {
        ApiKey(key.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ApiKey(<redacted>)")
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error(
        "no API key source: set {OP_REF_VAR} or create {LOCAL_REF_FILE} with a 1Password reference (see op-ref.example)"
    )]
    NotConfigured,
    #[error("could not run the 1Password CLI (`op`): {0}")]
    OpMissing(std::io::Error),
    #[error("1Password CLI failed: {0}")]
    OpFailed(String),
    #[error("1Password returned an empty secret")]
    Empty,
}

/// Where the key came from, for the status bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeySource {
    OnePassword,
    Environment,
}

/// Loads the key from the configured 1Password reference. For development
/// without 1Password, `ANTHROPIC_API_KEY` is used when no reference is
/// configured or 1Password cannot be read.
pub fn load_api_key() -> Result<(ApiKey, KeySource), SecretError> {
    let from_op = match configured_reference() {
        Some(reference) => read_reference(&reference),
        None => Err(SecretError::NotConfigured),
    };
    if let Ok(key) = from_op {
        return Ok((key, KeySource::OnePassword));
    }
    match std::env::var("ANTHROPIC_API_KEY") {
        Ok(k) if !k.trim().is_empty() => Ok((ApiKey::new(k.trim()), KeySource::Environment)),
        _ => from_op.map(|k| (k, KeySource::OnePassword)),
    }
}

/// The reference from the environment or a local file, if any.
fn configured_reference() -> Option<String> {
    let from_env = std::env::var(OP_REF_VAR).ok();
    let from_file = || {
        let mut paths = vec![PathBuf::from(LOCAL_REF_FILE)];
        if let Some(dir) = config_dir() {
            paths.push(dir.join("chess-tutor").join("op-ref"));
        }
        paths
            .iter()
            .find_map(|p| std::fs::read_to_string(p).ok().and_then(|s| first_line(&s)))
    };
    from_env.and_then(|s| first_line(&s)).or_else(from_file)
}

/// The first non-empty, non-comment line.
fn first_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
}

fn config_dir() -> Option<PathBuf> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if cfg!(windows) {
        var("APPDATA")
    } else {
        var("XDG_CONFIG_HOME").or_else(|| var("HOME").map(|h| h.join(".config")))
    }
}

/// Reads a full `op://` reference with `op read`, or a bare item ID or name
/// with `op item get`.
fn read_reference(reference: &str) -> Result<ApiKey, SecretError> {
    if reference.starts_with("op://") {
        return read_from_1password(reference);
    }
    let mut last = SecretError::NotConfigured;
    for field in ITEM_FIELDS {
        match run_op(&["item", "get", reference, "--fields", field, "--reveal"]) {
            Ok(key) => return Ok(key),
            // Without the CLI there is no point trying other fields.
            Err(e @ SecretError::OpMissing(_)) => return Err(e),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Runs `op read <reference>` and returns the secret.
pub fn read_from_1password(reference: &str) -> Result<ApiKey, SecretError> {
    run_op(&["read", "--no-newline", reference])
}

fn run_op(args: &[&str]) -> Result<ApiKey, SecretError> {
    let output = Command::new("op")
        .args(args)
        .output()
        .map_err(SecretError::OpMissing)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(SecretError::OpFailed(stderr));
    }
    let key = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if key.is_empty() {
        return Err(SecretError::Empty);
    }
    Ok(ApiKey(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_is_redacted_in_debug_output() {
        let key = ApiKey::new("sk-ant-secret");
        assert_eq!(format!("{key:?}"), "ApiKey(<redacted>)");
        assert_eq!(key.expose(), "sk-ant-secret");
    }

    #[test]
    fn reference_file_skips_comments_and_blanks() {
        assert_eq!(
            first_line("# comment\n\n  op://Private/Anthropic/credential  \n"),
            Some("op://Private/Anthropic/credential".to_string())
        );
        assert_eq!(first_line("# only a comment\n"), None);
    }
}
