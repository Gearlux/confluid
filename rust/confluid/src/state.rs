//! Context-local engine state (`active_context`, `collect_report`, and log-gate caching).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use loggair::{effective_level_no, is_configured, Level};

use crate::fluid::{SharedObject, Value};
use crate::report::ConfigurationReport;

#[derive(Clone, Default)]
pub(crate) struct EngineState {
    pub active_context: Option<Arc<Value>>,
    pub report: Option<Arc<Mutex<ConfigurationReport>>>,
    pub flow_memo: Arc<Mutex<HashMap<usize, Value>>>,
    pub trace_on: bool,
}

thread_local! {
    static ENGINE_STATE: RefCell<EngineState> = RefCell::new(EngineState {
        active_context: None,
        report: None,
        flow_memo: Arc::new(Mutex::new(HashMap::new())),
        trace_on: true,
    });
}

/// Recompute whether `TRACE` diagnostics can reach any configured `loggair` sink.
pub fn compute_trace_gate() -> bool {
    if is_configured() {
        return effective_level_no(Some("confluid.broadcast")) <= Level::Trace.no();
    }
    for var in ["LOGGAIR_CONSOLE_LEVEL", "LOGGAIR_FILE_LEVEL"] {
        if let Ok(val) = std::env::var(var) {
            if val.trim().eq_ignore_ascii_case("TRACE") {
                return true;
            }
        }
    }
    false
}

/// Check whether per-key `TRACE` logging is enabled in the current engine pass.
#[inline]
pub fn trace_enabled() -> bool {
    ENGINE_STATE.with(|cell| cell.borrow().trace_on)
}

/// Refresh the thread-local `TRACE` gate from `loggair`'s active configuration.
pub fn refresh_log_gates() {
    let on = compute_trace_gate();
    ENGINE_STATE.with(|cell| {
        cell.borrow_mut().trace_on = on;
    });
}

/// Execute `f` with `ctx` installed as the active configuration context (for `@axis=$key`
/// selectors flowed outside `load()`). Does not enable broadcasting on its own.
pub fn active_context<R>(ctx: Value, f: impl FnOnce() -> R) -> R {
    let prev = ENGINE_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        let old = st.clone();
        st.active_context = Some(Arc::new(ctx));
        old
    });
    struct Guard(EngineState);
    impl Drop for Guard {
        fn drop(&mut self) {
            ENGINE_STATE.with(|cell| *cell.borrow_mut() = self.0.clone());
        }
    }
    let _guard = Guard(prev);
    f()
}

/// Read a clone of the current active context document, if any.
pub fn current_context() -> Option<Arc<Value>> {
    ENGINE_STATE.with(|cell| cell.borrow().active_context.clone())
}

/// Execute `f` while collecting a `ConfigurationReport` across all `load`, `flow`, and nested
/// `configure` calls inside `f`, returning `(result, report)`.
pub fn collect_report<R>(f: impl FnOnce() -> R) -> (R, ConfigurationReport) {
    let report_arc = Arc::new(Mutex::new(ConfigurationReport::new()));
    let prev = ENGINE_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        let old = st.clone();
        st.report = Some(report_arc.clone());
        old
    });
    struct Guard(EngineState);
    impl Drop for Guard {
        fn drop(&mut self) {
            ENGINE_STATE.with(|cell| *cell.borrow_mut() = self.0.clone());
        }
    }
    let out = {
        let _guard = Guard(prev);
        f()
    };
    let final_report = report_arc
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    (out, final_report)
}

pub(crate) fn current_report() -> Option<Arc<Mutex<ConfigurationReport>>> {
    ENGINE_STATE.with(|cell| cell.borrow().report.clone())
}

pub(crate) fn with_pass_state<R>(
    ctx: Option<Arc<Value>>,
    report: Option<Arc<Mutex<ConfigurationReport>>>,
    f: impl FnOnce(&Arc<Mutex<HashMap<usize, Value>>>) -> R,
) -> R {
    let trace_on = compute_trace_gate();
    let memo = Arc::new(Mutex::new(HashMap::new()));
    let prev = ENGINE_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        let old = st.clone();
        let effective_report = report.or_else(|| old.report.clone());
        *st = EngineState {
            active_context: ctx.or_else(|| old.active_context.clone()),
            report: effective_report,
            flow_memo: memo.clone(),
            trace_on,
        };
        old
    });
    struct Guard(EngineState);
    impl Drop for Guard {
        fn drop(&mut self) {
            ENGINE_STATE.with(|cell| *cell.borrow_mut() = self.0.clone());
        }
    }
    let _guard = Guard(prev);
    f(&memo)
}

/// Helper alias used for shared object identity tracking.
#[inline]
pub fn object_id(obj: &SharedObject) -> usize {
    obj.raw_ptr
}
