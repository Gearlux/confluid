//! `hydraide` command-line preprocessor (`emit`, `check`, `completion`).
//!
//! Exit code contract (parity with Python `confluid.cli`):
//! - `0`: success (`emit` wrote resolved YAML; `check` confirmed file is up to date)
//! - `1`: `ConfluidError` (one line on stderr) or `check` detected drift (unified diff on stdout)
//! - `2`: CLI usage error or config argument file not found

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::{generate, Shell as ClapShell};

use confluid::hydraide::{check_with_scopes, emit_with_scopes};
use confluid::{
    discover_boolean_scopes, discover_dimension_values, load_with, resolve_config_path,
    LoadOptions, Stage,
};

#[derive(Parser)]
#[command(
    name = "hydraide",
    version = confluid::VERSION,
    about = "Resolve a confluid config to ONE plain-YAML document — includes spliced, scopes applied, dotted keys expanded, interpolation burned in, broadcasting settled, shared markers anchored."
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Resolve CONFIG and print the plain-YAML document (or write it with --output).
    Emit {
        /// Config file path (probed across CWD, ./config/, XDG, or pkg://).
        config: String,
        /// Activate a scope (repeatable): `--scope framework=torch`, `--scope debug`.
        #[arg(short = 's', long = "scope", value_name = "DIM=VALUE")]
        scopes: Vec<String>,
        /// Write the resolved document to FILE instead of stdout.
        #[arg(short = 'o', long = "output", value_name = "FILE")]
        output: Option<PathBuf>,
    },
    /// Exit 1 (unified diff on stdout) unless CONFIG is its OWN resolution.
    Check {
        /// Config file path to verify.
        config: String,
        /// Activate a scope (repeatable).
        #[arg(short = 's', long = "scope", value_name = "DIM=VALUE")]
        scopes: Vec<String>,
    },
    /// Print the shell-completion script (`bash`, `zsh`, or `fish`).
    Completion {
        /// Target shell.
        shell: CompletionShell,
    },
    /// Hidden helper invoked by shell completion scripts to list `--scope` candidates for CONFIG.
    #[command(name = "__complete-scopes", hide = true)]
    CompleteScopes {
        /// Config file path (optional; falls back to scanning COMP_WORDS).
        config: Option<String>,
        /// Prefix being completed.
        #[arg(default_value = "")]
        incomplete: String,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum CompletionShell {
    Bash,
    Zsh,
    Fish,
}

fn resolve_cli_config(raw: &str) -> Result<PathBuf, String> {
    let resolved = resolve_config_path(raw, None).map_err(|e| e.to_string())?;
    if !resolved.is_file() {
        return Err(format!("config file not found: {raw}"));
    }
    Ok(resolved)
}

fn find_config_for_completion(explicit: Option<&str>) -> Option<PathBuf> {
    if let Some(c) = explicit {
        if let Ok(p) = resolve_config_path(c, None) {
            if p.is_file() {
                return Some(p);
            }
        }
    }
    if let Ok(comp_words) = std::env::var("COMP_WORDS") {
        for word in comp_words.split_whitespace() {
            if word.ends_with(".yaml") || word.ends_with(".yml") {
                if let Ok(p) = resolve_config_path(word, None) {
                    if p.is_file() {
                        return Some(p);
                    }
                }
            }
        }
    }
    None
}

fn print_scope_completions(cfg: &Path, incomplete: &str) {
    let Ok(raw) = load_with(cfg, &LoadOptions::default().until(Stage::Raw)) else {
        return;
    };
    let dims = discover_dimension_values(&raw);
    let bools = discover_boolean_scopes(&raw);
    let mut candidates = Vec::new();
    for (dim, values) in dims {
        if values.is_empty() {
            candidates.push(dim);
        } else {
            for v in values {
                candidates.push(format!("{dim}={v}"));
            }
        }
    }
    for b in bools {
        if !candidates.contains(&b) {
            candidates.push(b);
        }
    }
    candidates.sort();
    for c in candidates {
        if c.starts_with(incomplete) {
            println!("{c}");
        }
    }
}

fn single_line(msg: &str) -> String {
    msg.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(err) => {
            let code = if err.use_stderr() { 2 } else { 0 };
            let _ = err.print();
            return ExitCode::from(code);
        }
    };

    match cli.command {
        Commands::Emit {
            config,
            scopes,
            output,
        } => {
            let cfg_path = match resolve_cli_config(&config) {
                Ok(p) => p,
                Err(msg) => {
                    eprintln!("Error: Invalid value for 'CONFIG': {msg}");
                    return ExitCode::from(2);
                }
            };
            let emitted = match emit_with_scopes(&cfg_path, &scopes) {
                Ok(text) => text,
                Err(err) => {
                    eprintln!("Error: {}", single_line(&err.to_string()));
                    return ExitCode::from(1);
                }
            };
            if let Some(out_path) = output {
                if let Err(e) = fs::write(&out_path, emitted) {
                    eprintln!("Error: cannot write {}: {e}", out_path.display());
                    return ExitCode::from(1);
                }
            } else {
                print!("{emitted}");
                let _ = io::stdout().flush();
            }
            ExitCode::SUCCESS
        }
        Commands::Check { config, scopes } => {
            let cfg_path = match resolve_cli_config(&config) {
                Ok(p) => p,
                Err(msg) => {
                    eprintln!("Error: Invalid value for 'CONFIG': {msg}");
                    return ExitCode::from(2);
                }
            };
            match check_with_scopes(&cfg_path, &scopes) {
                Ok(None) => ExitCode::SUCCESS,
                Ok(Some(diff)) => {
                    print!("{diff}");
                    let _ = io::stdout().flush();
                    ExitCode::from(1)
                }
                Err(err) => {
                    eprintln!("Error: {}", single_line(&err.to_string()));
                    ExitCode::from(1)
                }
            }
        }
        Commands::Completion { shell } => {
            let mut cmd = Cli::command();
            let (guard, clap_sh) = match shell {
                CompletionShell::Bash => {
                    ("case $- in *i*) ;; *) return ;; esac\n", ClapShell::Bash)
                }
                CompletionShell::Zsh => ("case $- in *i*) ;; *) return ;; esac\n", ClapShell::Zsh),
                CompletionShell::Fish => ("status is-interactive; or return\n", ClapShell::Fish),
            };
            print!("{guard}");
            generate(clap_sh, &mut cmd, "hydraide", &mut io::stdout());
            ExitCode::SUCCESS
        }
        Commands::CompleteScopes { config, incomplete } => {
            if let Some(cfg) = find_config_for_completion(config.as_deref()) {
                print_scope_completions(&cfg, &incomplete);
            }
            ExitCode::SUCCESS
        }
    }
}
