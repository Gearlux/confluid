//! Workspace `.env` loader (`load_workspace_env`), gated behind the optional `env` Cargo feature.

use std::path::{Path, PathBuf};

use indexmap::IndexMap;

use crate::error::ConfluidError;

/// Locate and load the nearest `.env` file walking upward from `start` (default: CWD),
/// verifying `require` and `require_paths` keys (PA29).
///
/// Requires the `env` Cargo feature (`confluid = { features = ["env"] }`).
pub fn load_workspace_env(
    start: Option<&Path>,
    require: &[&str],
    require_paths: &[&str],
    override_existing: bool,
) -> Result<IndexMap<String, String>, ConfluidError> {
    let here = match start {
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir().map_err(|e| ConfluidError::WorkspaceEnv {
            message: format!("cannot read current directory: {e}"),
        })?,
    };

    let mut env_path: Option<PathBuf> = None;
    for candidate in here.ancestors() {
        let probe = candidate.join(".env");
        if probe.is_file() {
            env_path = Some(probe);
            break;
        }
    }
    let Some(found_env) = env_path else {
        return Err(ConfluidError::WorkspaceEnv {
            message: format!(
                "No .env file found walking up from {} -- create one at the workspace root.",
                here.display()
            ),
        });
    };

    let iter = dotenvy::from_path_iter(&found_env).map_err(|e| ConfluidError::WorkspaceEnv {
        message: format!("failed reading {}: {e}", found_env.display()),
    })?;
    for item in iter {
        let (k, v) = item.map_err(|e| ConfluidError::WorkspaceEnv {
            message: format!("invalid entry in {}: {e}", found_env.display()),
        })?;
        if override_existing || std::env::var_os(&k).is_none() {
            // SAFETY: single-threaded startup helper setting workspace env vars like Python's `load_dotenv`.
            unsafe {
                std::env::set_var(k, v);
            }
        }
    }

    // PA29: keys in `require_paths` are implicitly required even if omitted from `require`.
    let mut ordered: Vec<&str> = require.to_vec();
    for &pk in require_paths {
        if !ordered.contains(&pk) {
            ordered.push(pk);
        }
    }

    let mut resolved = IndexMap::with_capacity(ordered.len());
    for key in ordered {
        let val = std::env::var(key).ok().filter(|s| !s.is_empty());
        let Some(v) = val else {
            return Err(ConfluidError::WorkspaceEnv {
                message: format!(
                    "{key} is not set -- add it to {} (e.g. {key}=/Volumes/Store).",
                    found_env.display()
                ),
            });
        };
        if require_paths.contains(&key) && !Path::new(&v).exists() {
            return Err(ConfluidError::WorkspaceEnv {
                message: format!(
                    "{key}={v:?} does not exist on this machine -- mount the volume or update {}.",
                    found_env.display()
                ),
            });
        }
        resolved.insert(key.to_string(), v);
    }
    Ok(resolved)
}
