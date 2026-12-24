//! Pure-Rust `#![no_std]` 2D interactive rigging, 1D/2D parameter keyform blending,
//! lattice warp deformers, and damped pendulum/spring secondary-motion physics for `vecanim`.
//!
//! Powers both:
//! - **Route A (Vector Puppets)**: deforms embedded `IrScene` node transforms, opacities, and
//!   cubic/quadratic Bezier control points via [`eval_vector_scene`].
//! - **Route B (Mesh Puppets)**: evaluates world transforms, deformed ArtMesh vertices, Z-sort
//!   order, and physics parameters for `vecanim-mesh` rendering.

#![no_std]
#![deny(missing_docs)]

#[cfg(feature = "alloc")]
extern crate alloc;

pub mod controller;
#[cfg(feature = "alloc")]
pub mod eval;
#[cfg(feature = "alloc")]
pub mod physics;

pub use controller::{AutoControllers, BlinkConfig, BreathConfig};
#[cfg(feature = "alloc")]
pub use eval::{
    EvaluatedRig, EvaluatedRigNode, RigRuntime, VectorSceneScratch, apply_warp_grid_point,
    eval_single_vector_ref_with_bounds, eval_vector_scene, eval_vector_scene_into,
    eval_vector_scene_unordered, eval_vector_scene_with_bounds, is_pure_simple_vector_rig,
    rig_has_duplicate_vector_refs, sample_binding_deform, sample_binding_scalar,
};
#[cfg(feature = "alloc")]
pub use physics::PhysicsBodyState;
