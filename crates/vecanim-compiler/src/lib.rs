//! Ahead-of-time compiler turning SVG/SMIL/CSS and Lottie JSON animations into compact
//! `VA01` binary scenes (`vecanim-ir`).

pub mod css;
pub mod expr_engine;
pub mod lottie;
mod lottie_expr;
mod math;
pub mod rig;
pub mod smil_time;
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub mod svg;
#[allow(
    clippy::enum_variant_names,
    clippy::explicit_counter_loop,
    clippy::if_same_then_else,
    clippy::too_many_arguments,
    clippy::type_complexity
)]
pub mod svg_anim;
#[allow(clippy::question_mark)]
mod svg_lower;

#[cfg(feature = "expr-boa")]
pub use expr_engine::BoaEngineFactory;
#[cfg(feature = "expr-quickjs-jit")]
pub use expr_engine::QuickJsJitEngineFactory;
#[cfg(feature = "expr-rquickjs")]
pub use expr_engine::RQuickJsEngineFactory;
pub use expr_engine::{JsExprEngine, JsExprEngineFactory, default_expr_engine_factory};
pub use lottie::{
    LottieOptions, compile_lottie, compile_lottie_to_bytes, compile_lottie_to_bytes_with_expr_engine,
    compile_lottie_with_expr_engine,
};
pub use rig::{
    InochiAlphaMode, RigCompileOptions, compile_inochi2d_inp, compile_inochi2d_inp_to_bytes,
    compile_vector_rig, compile_vector_rig_to_bytes, encode_rgba_png, pack_inochi2d_inp,
};
pub use svg_lower::{
    CompileError, CompileOptions, compile_svg, compile_svg_to_bytes, compile_svg_with_static,
};
