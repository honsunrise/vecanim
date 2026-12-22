//! Ahead-of-time compiler turning SVG/SMIL/CSS and Lottie JSON animations into compact
//! `VA01` binary scenes (`vecanim-ir`).

pub mod css;
pub mod lottie;
mod lottie_expr;
mod math;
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

pub use lottie::{LottieOptions, compile_lottie, compile_lottie_to_bytes};
pub use svg_lower::{
    CompileError, CompileOptions, compile_svg, compile_svg_to_bytes, compile_svg_with_static,
};
