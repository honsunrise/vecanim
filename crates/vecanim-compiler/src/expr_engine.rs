//! Pluggable JavaScript expression engine abstraction for Lottie / After Effects `"x"` fields.
//!
//! `vecanim-compiler` keeps all After Effects runtime shims (`AE_SHIM_JS`) and timeline baking
//! engine-agnostic so callers can choose the JS backend that fits their link graph:
//!
//! - **`expr-rquickjs`** (enabled by default): official `rquickjs` (`0.15`), recommended for
//!   standalone CLI tools and hosts without another QuickJS runtime.
//! - **`expr-quickjs-jit`**: `quickjs-jit` (`0.15`), recommended for hosts (such as `nsh-js`)
//!   that already link `quickjs-jit-sys` so both crates share one QuickJS symbol table.
//! - **`expr-boa`**: pure-Rust `boa_engine` (`0.21`), zero C dependencies and `wasm32`-compatible.
//! - **None (`default-features = false`)**: zero JS engine dependencies; Lottie JSON, SVG/SMIL,
//!   and 2D rig compilation work without C libraries, falling back to authored static keyframes
//!   for `"x"` properties unless a custom [`JsExprEngineFactory`] is supplied at runtime.

use crate::svg_lower::CompileError;

#[cfg(all(feature = "expr-rquickjs", feature = "expr-quickjs-jit"))]
compile_error!(
    "vecanim-compiler features `expr-rquickjs` and `expr-quickjs-jit` cannot be enabled together because both link QuickJS C symbols (`JS_*`). Enable only one of them."
);

/// An isolated, sandboxed JavaScript session used to evaluate one Lottie expression property.
pub trait JsExprEngine {
    /// Resets per-evaluation CPU/iteration limits before running the next script or frame.
    fn reset_budget(&mut self);

    /// Executes sloppy-mode JavaScript statements without returning a value.
    fn exec(&mut self, script: &str) -> Result<(), String>;

    /// Evaluates a sloppy-mode JavaScript expression and returns its UTF-8 string result.
    fn eval_string(&mut self, script: &str) -> Result<String, String>;
}

/// Factory producing a fresh, isolated [`JsExprEngine`] per animated property so global
/// bindings cannot leak across properties, layers, or precomps.
pub trait JsExprEngineFactory {
    /// Creates a new sandboxed JS session with memory, stack, and execution limits configured.
    fn create_engine(&self) -> Result<Box<dyn JsExprEngine>, CompileError>;
}

impl<F> JsExprEngineFactory for F
where
    F: Fn() -> Result<Box<dyn JsExprEngine>, CompileError>,
{
    fn create_engine(&self) -> Result<Box<dyn JsExprEngine>, CompileError> {
        self()
    }
}

/// Returns the default built-in [`JsExprEngineFactory`] selected by enabled Cargo features,
/// or `None` when no built-in JS engine feature is enabled.
///
/// Selection priority when multiple compatible features are active:
/// `expr-quickjs-jit` > `expr-rquickjs` > `expr-boa`.
pub fn default_expr_engine_factory() -> Option<&'static dyn JsExprEngineFactory> {
    #[cfg(feature = "expr-quickjs-jit")]
    {
        Some(&QuickJsJitEngineFactory)
    }
    #[cfg(all(not(feature = "expr-quickjs-jit"), feature = "expr-rquickjs"))]
    {
        Some(&RQuickJsEngineFactory)
    }
    #[cfg(all(
        not(feature = "expr-quickjs-jit"),
        not(feature = "expr-rquickjs"),
        feature = "expr-boa"
    ))]
    {
        Some(&BoaEngineFactory)
    }
    #[cfg(all(
        not(feature = "expr-quickjs-jit"),
        not(feature = "expr-rquickjs"),
        not(feature = "expr-boa")
    ))]
    {
        None
    }
}

#[cfg(any(feature = "expr-rquickjs", feature = "expr-quickjs-jit"))]
macro_rules! define_quickjs_backend {
    ($factory:ident, $session:ident, $krate:ident, $doc:literal) => {
        const EXPR_MEMORY_LIMIT: usize = 64 * 1024 * 1024;
        const EXPR_STACK_LIMIT: usize = 512 * 1024;
        const EXPR_INTERRUPT_TICK_LIMIT: usize = 500;

        #[doc = $doc]
        #[derive(Clone, Copy, Debug, Default)]
        pub struct $factory;

        struct $session {
            // `context` must drop before `_runtime`.
            context: $krate::Context,
            _runtime: $krate::Runtime,
            ticks: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        }

        fn sloppy_eval_options() -> $krate::context::EvalOptions {
            let mut opts = $krate::context::EvalOptions::default();
            opts.strict = false;
            opts
        }

        fn format_js_error(ctx: &$krate::Ctx<'_>, err: $krate::Error) -> String {
            if matches!(err, $krate::Error::Exception) {
                let caught = ctx.catch();
                if let Some(exc) = caught.as_exception() {
                    return exc.message().unwrap_or_else(|| "JS exception".to_owned());
                }
            }
            err.to_string()
        }

        impl JsExprEngineFactory for $factory {
            fn create_engine(&self) -> Result<Box<dyn JsExprEngine>, CompileError> {
                let rt = $krate::Runtime::new().map_err(|e| {
                    CompileError::InvalidLottie(format!("expression runtime init failed: {e}"))
                })?;
                rt.set_memory_limit(EXPR_MEMORY_LIMIT);
                rt.set_max_stack_size(EXPR_STACK_LIMIT);
                let ticks = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
                let ticks_cb = std::sync::Arc::clone(&ticks);
                rt.set_interrupt_handler(Some(Box::new(move || {
                    ticks_cb.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= EXPR_INTERRUPT_TICK_LIMIT
                })));
                let context = $krate::Context::full(&rt).map_err(|e| {
                    CompileError::InvalidLottie(format!("expression context init failed: {e}"))
                })?;
                Ok(Box::new($session {
                    context,
                    _runtime: rt,
                    ticks,
                }))
            }
        }

        impl JsExprEngine for $session {
            fn reset_budget(&mut self) {
                self.ticks.store(0, std::sync::atomic::Ordering::Relaxed);
            }

            fn exec(&mut self, script: &str) -> Result<(), String> {
                self.context.with(|js| {
                    js.eval_with_options::<(), _>(script, sloppy_eval_options())
                        .map_err(|e| format_js_error(&js, e))
                })
            }

            fn eval_string(&mut self, script: &str) -> Result<String, String> {
                self.context.with(|js| {
                    js.eval_with_options::<String, _>(script, sloppy_eval_options())
                        .map_err(|e| format_js_error(&js, e))
                })
            }
        }
    };
}

#[cfg(feature = "expr-rquickjs")]
define_quickjs_backend!(
    RQuickJsEngineFactory,
    RQuickJsSession,
    rquickjs,
    "Built-in Lottie expression engine factory backed by `rquickjs`."
);

#[cfg(feature = "expr-quickjs-jit")]
define_quickjs_backend!(
    QuickJsJitEngineFactory,
    QuickJsJitSession,
    quickjs_jit_engine,
    "Built-in Lottie expression engine factory backed by `quickjs-jit`."
);

#[cfg(feature = "expr-boa")]
mod boa_backend {
    use boa_engine::{Context, Source};

    use super::{CompileError, JsExprEngine, JsExprEngineFactory};

    const LOOP_ITERATION_LIMIT: u64 = 50_000;
    const RECURSION_LIMIT: usize = 128;
    const STACK_SIZE_LIMIT: usize = 512;

    /// Built-in pure-Rust Lottie expression engine factory backed by `boa_engine`.
    #[derive(Clone, Copy, Debug, Default)]
    pub struct BoaEngineFactory;

    struct BoaSession {
        context: Context,
    }

    impl JsExprEngineFactory for BoaEngineFactory {
        fn create_engine(&self) -> Result<Box<dyn JsExprEngine>, CompileError> {
            let mut context = Context::default();
            context
                .runtime_limits_mut()
                .set_loop_iteration_limit(LOOP_ITERATION_LIMIT);
            context.runtime_limits_mut().set_recursion_limit(RECURSION_LIMIT);
            context
                .runtime_limits_mut()
                .set_stack_size_limit(STACK_SIZE_LIMIT);
            Ok(Box::new(BoaSession { context }))
        }
    }

    impl JsExprEngine for BoaSession {
        fn reset_budget(&mut self) {}

        fn exec(&mut self, script: &str) -> Result<(), String> {
            self.context
                .eval(Source::from_bytes(script))
                .map(|_| ())
                .map_err(|e| e.to_string())
        }

        fn eval_string(&mut self, script: &str) -> Result<String, String> {
            let val = self
                .context
                .eval(Source::from_bytes(script))
                .map_err(|e| e.to_string())?;
            val.to_string(&mut self.context)
                .map(|s| s.to_std_string_escaped())
                .map_err(|e| e.to_string())
        }
    }
}

#[cfg(feature = "expr-boa")]
pub use boa_backend::BoaEngineFactory;
