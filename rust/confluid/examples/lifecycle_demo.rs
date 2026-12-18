//! Standalone runnable example demonstrating the 9-pass Confluid lifecycle:
//! scopes, broadcasting, `${ref:}` sharing, `configure()`, `dump()`, and `hydraide::emit`.

use std::sync::Arc;

use confluid::hydraide::emit_with_scopes;
use confluid::{configurable, configure, dump, load_with, LoadOptions, Shared};

#[configurable]
#[derive(Debug)]
pub struct Scheduler {
    #[confluid(default = 0.001)]
    pub lr: f64,
    #[confluid(default = 100)]
    pub warmup_steps: i64,
}

#[configurable(solidify = Self::build_state)]
#[derive(Debug)]
pub struct Pipeline {
    #[confluid(default = "train".to_string())]
    pub mode: String,
    pub primary: Shared<Scheduler>,
    pub secondary: Shared<Scheduler>,
    #[confluid(skip)]
    pub ready: bool,
}

impl Pipeline {
    fn build_state(&mut self) -> Result<(), confluid::ConfluidError> {
        self.ready = true;
        Ok(())
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = r#"
lr: 0.005

fast_mode: !scope:fast
  warmup_steps: 10

shared_sched: !class:Scheduler

pipe: !class:Pipeline
  primary: !ref:shared_sched
  secondary: !ref:shared_sched
"#;

    let doc = load_with(config, &LoadOptions::default().scopes(["fast"]))?;
    let pipe: Shared<Pipeline> = doc.get_typed("pipe")?;
    {
        let g = pipe.read().unwrap();
        assert!(g.ready);
        assert!(Arc::ptr_eq(&g.primary, &g.secondary));
        assert_eq!(g.primary.read().unwrap().lr, 0.005);
        assert_eq!(g.primary.read().unwrap().warmup_steps, 10);
    }

    // Post-construction `configure()` mutates the shared scheduler in place:
    let report = configure(&pipe, "Scheduler:\n  lr: 0.02\n")?;
    assert!(report.unused().is_empty());
    assert_eq!(pipe.read().unwrap().secondary.read().unwrap().lr, 0.02);

    // `hydraide::emit` produces idempotent plain YAML:
    let resolved_yaml = emit_with_scopes(config, &["fast".to_string()])?;
    assert_eq!(emit_with_scopes(&resolved_yaml, &[])?, resolved_yaml);

    let dumped = dump(&pipe);
    assert!(dumped.contains("_target_: Pipeline"));
    Ok(())
}
