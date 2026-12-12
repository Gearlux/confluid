//! Integration tests for Pass-7 broadcast precedence (BC4, BC12, BC13, BC14, globs, `NoBroadcast`,
//! `strict_attrs`), Pass-8/9 materialization (`Shared<T>`, `SharedTrait<dyn Tr>`, `Partial<T>` +
//! §24 cache + `random`, `#[configurable] fn`, `#[output]`), and 5-axis `@axis=$key` selectors.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use indexmap::IndexMap;

use confluid::{
    accepts_any_key, accepts_broadcast, accepts_key, configurable, declares_key, global_registry,
    load, ConfluidError, Partial, RegistryFilter, Shared, SharedTrait, Value,
};

pub trait Optimizer: Send + Sync {
    fn step_name(&self) -> String;
    fn lr(&self) -> f64;
}

#[configurable(
    task = "vision",
    role = "optimizer",
    framework = "torch",
    implements(Optimizer)
)]
#[derive(Debug)]
pub struct AdamOpt {
    #[confluid(default = 0.001, gt = 0.0)]
    pub lr: f64,
    #[confluid(default = 0.01, no_broadcast)]
    pub weight_decay: f64,
}

impl Optimizer for AdamOpt {
    fn step_name(&self) -> String {
        format!("Adam(lr={})", self.lr)
    }
    fn lr(&self) -> f64 {
        self.lr
    }
}

#[configurable(
    task = "vision",
    role = "optimizer",
    framework = "jax",
    implements(Optimizer)
)]
#[derive(Debug)]
pub struct SgdOpt {
    #[confluid(default = 0.01)]
    pub lr: f64,
    #[confluid(default = 0.9)]
    pub momentum: f64,
}

impl Optimizer for SgdOpt {
    fn step_name(&self) -> String {
        format!("SGD(lr={},mom={})", self.lr, self.momentum)
    }
    fn lr(&self) -> f64 {
        self.lr
    }
}

#[configurable(strict_attrs)]
#[derive(Debug)]
pub struct StrictBackbone {
    #[confluid(default = 64)]
    pub hidden: i64,
}

#[configurable]
#[derive(Debug)]
pub struct ExtraKwargsHost {
    #[confluid(default = 1)]
    pub epochs: i64,
    #[confluid(extra_kwargs)]
    pub extra: IndexMap<String, Value>,
}

#[configurable]
#[derive(Debug)]
pub struct WrapperStage {
    #[confluid(default = "wrap".to_string())]
    pub name: String,
    pub inner: Shared<AdamOpt>,
}

#[configurable(solidify = Self::finalize)]
#[derive(Debug)]
pub struct TrainerRig {
    #[confluid(default = "main".to_string())]
    pub name: String,
    pub optimizer: SharedTrait<dyn Optimizer>,
    pub deferred_opt: Partial<SharedTrait<dyn Optimizer>>,
    #[confluid(skip)]
    pub solidified_count: usize,
}

#[configurable]
impl TrainerRig {
    fn finalize(&mut self) -> Result<(), ConfluidError> {
        self.solidified_count += 1;
        Ok(())
    }

    /// Current effective learning rate.
    #[output]
    pub fn effective_lr(&self) -> f64 {
        self.optimizer.read().unwrap().lr()
    }
}

static RANDOM_COUNTER: AtomicUsize = AtomicUsize::new(100);

#[configurable(random)]
#[derive(Debug)]
pub struct RandomSeedNode {
    #[confluid(skip, default = RANDOM_COUNTER.fetch_add(1, Ordering::SeqCst))]
    pub draw: usize,
    #[confluid(default = 1)]
    pub scale: usize,
}

#[configurable(group = "builders")]
pub fn make_scaled_ints(#[confluid(default = 3)] count: usize, factor: i64) -> Vec<i64> {
    (0..count).map(|i| (i as i64 + 1) * factor).collect()
}

// Ambiguous short-name pair disambiguated by `@framework=...` or `@framework=$fw`!
mod backend_a {
    use confluid::configurable;
    #[configurable(name = "FourierKernel", framework = "torch", group = "fft/torch")]
    #[derive(Debug)]
    pub struct TorchFourier {
        #[confluid(default = 16)]
        pub modes: i64,
    }
}

mod backend_b {
    use confluid::configurable;
    #[configurable(name = "FourierKernel", framework = "jax", group = "fft/jax")]
    #[derive(Debug)]
    pub struct JaxFourier {
        #[confluid(default = 32)]
        pub modes: i64,
    }
}

#[test]
fn document_order_bc4_dotted_line_and_no_broadcast_opt_outs() {
    assert!(accepts_key("AdamOpt", "weight_decay"));
    assert!(!accepts_broadcast("AdamOpt", "weight_decay"));
    assert!(!accepts_any_key("AdamOpt"));
    assert!(accepts_any_key("ExtraKwargsHost"));
    assert!(declares_key("ExtraKwargsHost", "epochs"));
    assert!(!declares_key("ExtraKwargsHost", "unseen"));

    // BC4: `opt.lr: 0.5` at the bottom beats an earlier bare `lr: 0.2`, while `weight_decay: 99.0`
    // is blocked on `AdamOpt` by `#[confluid(no_broadcast)]`!
    let yaml = r#"
opt: !class:AdamOpt
  lr: 0.001
lr: 0.2
weight_decay: 99.0
opt.lr: 0.5
"#;
    let doc = load(yaml).unwrap();
    let opt: Shared<AdamOpt> = doc.get_typed("opt").unwrap();
    assert_eq!(opt.read().unwrap().lr, 0.5);
    assert_eq!(opt.read().unwrap().weight_decay, 0.01);
}

#[test]
fn bc12_wrapper_shield_beats_earlier_sweep_and_loses_to_later_sweep() {
    // 1. Wrapper sets `lr: 0.05` (not a slot of `WrapperStage`), shielding `inner` from earlier
    //    bare `lr: 0.01` (as an EXACT own kwarg on the wrapper, `inner` keeps its own 0.001 default).
    let shielded_bare = r#"
lr: 0.01
stage: !class:WrapperStage
  lr: 0.05
  inner: !class:AdamOpt
"#;
    let d1 = load(shielded_bare).unwrap();
    let s1: Shared<WrapperStage> = d1.get_typed("stage").unwrap();
    assert_eq!(s1.read().unwrap().inner.read().unwrap().lr, 0.001);

    // 2. Against an earlier `**` rider, `_shield_glob_rider` rewrites the rider entry to `0.05`!
    let shielded_rider = r#"
"**":
  lr: 0.01
stage: !class:WrapperStage
  lr: 0.05
  inner: !class:AdamOpt
"#;
    let d_rider = load(shielded_rider).unwrap();
    let s_rider: Shared<WrapperStage> = d_rider.get_typed("stage").unwrap();
    assert_eq!(s_rider.read().unwrap().inner.read().unwrap().lr, 0.05);

    // 3. BC12: a bare `lr: 0.9` written AFTER `stage:` beats the wrapper shield!
    let beaten = r#"
stage: !class:WrapperStage
  lr: 0.05
  inner: !class:AdamOpt
lr: 0.9
"#;
    let d2 = load(beaten).unwrap();
    let s2: Shared<WrapperStage> = d2.get_typed("stage").unwrap();
    assert_eq!(s2.read().unwrap().inner.read().unwrap().lr, 0.9);

    // And a later `**` rider beats both an earlier bare `lr: 0.01` and the wrapper shield `0.05`!
    let beaten_rider = r#"
lr: 0.01
stage: !class:WrapperStage
  lr: 0.05
  inner: !class:AdamOpt
"**":
  lr: 0.9
"#;
    let d3 = load(beaten_rider).unwrap();
    let s3: Shared<WrapperStage> = d3.get_typed("stage").unwrap();
    assert_eq!(s3.read().unwrap().inner.read().unwrap().lr, 0.9);
}

#[test]
fn bc13_ambiguous_bare_mapping_at_marker_slot_refused_and_bc14_extra_kwargs_routed() {
    // BC13: bare `inner: {lr: 0.2}` at a marker-holding slot is refused as ambiguous!
    let ambig = r#"
stage: !class:WrapperStage
  inner: !class:AdamOpt
inner:
  lr: 0.2
"#;
    let err = load(ambig).unwrap_err();
    assert!(err.to_string().contains("is ambiguous"), "{err}");

    // Strict attrs target refuses unknown addressed key!
    let strict_err = load("b: !class:StrictBackbone\n  typo_knob: 12\n").unwrap_err();
    assert!(
        strict_err.to_string().contains("strict_attrs=True"),
        "{strict_err}"
    );

    // BC14: on `ExtraKwargsHost`, addressed `custom_arg: 42` lands in constructor `extra`,
    // whereas bare `global_seed: 7` lands in post-init `ObjectCell.extra_attrs` (NOT constructor `extra`)!
    let extra_yaml = r#"
global_seed: 7
host: !class:ExtraKwargsHost
  epochs: 5
  custom_arg: 42
"#;
    let d_ext = load(extra_yaml).unwrap();
    let host: Shared<ExtraKwargsHost> = d_ext.get_typed("host").unwrap();
    let hg = host.read().unwrap();
    assert_eq!(hg.epochs, 5);
    assert_eq!(hg.extra.get("custom_arg"), Some(&Value::Int(42)));
    assert!(
        !hg.extra.contains_key("global_seed"),
        "bare key must not enter constructor extra_kwargs"
    );
}

#[test]
fn polymorphic_trait_di_partial_cache_random_fn_and_selectors() {
    let yaml = r#"
lr: 0.025
rig: !class:TrainerRig
  optimizer: !class:SgdOpt
    momentum: 0.95
  deferred_opt: !class:AdamOpt
nums: !class:make_scaled_ints(count=4,factor=10)
"#;
    let doc = load(yaml).unwrap();
    let rig: Shared<TrainerRig> = doc.get_typed("rig").unwrap();
    {
        let rg = rig.read().unwrap();
        assert_eq!(rg.solidified_count, 1);
        assert_eq!(
            rg.optimizer.read().unwrap().step_name(),
            "SGD(lr=0.025,mom=0.95)"
        );
        assert_eq!(rg.effective_lr(), 0.025);

        // `deferred_opt` was promoted to Partial and received broadcast `lr: 0.025` without building!
        let built_1 = rg.deferred_opt.flow().unwrap();
        let built_2 = rg.deferred_opt.flow().unwrap();
        assert!(
            built_1.ptr_eq(&built_2),
            "§24: repeat Partial::flow() with identical args returns cached instance"
        );
        assert_eq!(built_1.read().unwrap().lr(), 0.025);

        // Different runtime kwargs build a fresh instance!
        let mut rt = IndexMap::new();
        rt.insert("lr".to_string(), Value::Float(0.123));
        let built_3 = rg.deferred_opt.flow_with(rt).unwrap();
        assert!(!built_1.ptr_eq(&built_3));
        assert_eq!(built_3.read().unwrap().lr(), 0.123);
    }

    assert_eq!(
        doc.get_typed::<Vec<i64>>("nums").unwrap(),
        vec![10, 20, 30, 40]
    );

    // `#[output]` registered without invoking getter during load:
    let outs = global_registry().output_specs("TrainerRig").unwrap();
    assert_eq!(outs.len(), 1);
    assert_eq!(outs[0].name, "effective_lr");

    // `random` target re-executes on every `Partial::flow()`:
    let rdoc = load("r: !partial:RandomSeedNode\n  scale: 2\n").unwrap();
    let rpart: Partial<Shared<RandomSeedNode>> = rdoc.get_typed("r").unwrap();
    let r1 = rpart.flow().unwrap();
    let r2 = rpart.flow().unwrap();
    assert!(!Arc::ptr_eq(&r1, &r2));
    assert_ne!(r1.read().unwrap().draw, r2.read().unwrap().draw);

    // Ambiguous short name `FourierKernel` fails bare, succeeds with `@framework=$fw`:
    let amb_err = load("k: !class:FourierKernel").unwrap_err();
    assert!(matches!(amb_err, ConfluidError::AmbiguousClass { .. }));

    let sel_doc = load("fw: jax\nk: !class:FourierKernel@framework=$fw\n").unwrap();
    let jax_k: Shared<backend_b::JaxFourier> = sel_doc.get_typed("k").unwrap();
    assert_eq!(jax_k.read().unwrap().modes, 32);

    let vision_opts = global_registry().list_classes(&RegistryFilter {
        category: Some("vision_optimizer"),
        ..Default::default()
    });
    assert!(vision_opts.contains(&"AdamOpt".to_string()));
    assert!(vision_opts.contains(&"SgdOpt".to_string()));
}

#[configurable(name = "pkg.mod.DottedWidget")]
#[derive(Debug)]
pub struct DottedWidget {
    #[confluid(default = 0.0)]
    pub lr: f64,
}

// Python: tests/test_duplicate_names.py::test_a_dotted_target_still_matches_its_bare_name_block —
// a class named by its dotted path takes a block under its bare name, as Python's `__name__` does
#[test]
fn a_dotted_target_still_matches_its_bare_name_block() {
    let doc = load("w: !class:pkg.mod.DottedWidget\nDottedWidget:\n  lr: 0.5\n").unwrap();
    let widget: Shared<DottedWidget> = doc.get_typed("w").unwrap();
    assert_eq!(widget.read().unwrap().lr, 0.5);
}
