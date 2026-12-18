# Confluid (Rust)

Modern, hierarchical YAML configuration and dependency injection for Rust — compatible on disk and wire with Python [`confluid`](https://github.com/Gearlux/confluid).

## Quick start

```rust
use confluid::{configurable, load, Shared};

#[configurable]
#[derive(Debug)]
pub struct Model {
    #[default = 3]
    pub layers: usize,
    #[default = 0.1]
    pub dropout: f64,
}

#[configurable]
#[derive(Debug)]
pub struct Trainer {
    pub model: Option<Shared<Model>>,
    #[default = 0.001]
    pub lr: f64,
}

fn main() -> Result<(), confluid::ConfluidError> {
    let doc = load(
        r#"
defaults:
  n_layers: 10

trainer: !class:Trainer
  lr: 0.0001
  model: !class:Model
    layers: ${defaults.n_layers}
"#,
    )?;
    let trainer: Shared<Trainer> = doc.get_typed("trainer")?;
    let t = trainer.read().unwrap();
    let m = t.model.as_ref().unwrap().read().unwrap();
    assert_eq!((t.lr, m.layers), (0.0001, 10));
    Ok(())
}
```

- **Identical nine-pass lifecycle:** parse -> import -> include -> scope -> expand -> interpolate -> broadcast -> flow -> solidify, supporting both authoring tags (`!class:`, `!partial:`, `!ref:`, `!scope:`) and plain reserved keys (`_target_`, `_partial_`, `_ref_`, `_scope_`).
- **Compile-time registration:** `#[configurable]` generates slot metadata, JSON Schema descriptors, and `inventory` registration without runtime reflection.
- **Zero-copy shared graphs:** `Shared<T>` (`Arc<RwLock<T>>`) and `SharedTrait<dyn Tr>` share one underlying allocation for `!ref:` graphs, polymorphic trait injection, and in-place `configure()`.
- **Full round-trip & preprocessor:** `dump()`, `dump_key()`, `hydraide::emit` / `check`, and the `hydraide` CLI (`--features cli`).

Full documentation: <https://github.com/Gearlux/confluid/blob/main/docs/rust.md>.
