//! `#![no_std]` damped pendulum and 2-axis spring-pendulum physics integrator for secondary motion.

use alloc::vec::Vec;
use libm::{atan2f, ceilf, expf, hypotf};

use vecanim_ir::{IrPhysicsMapMode, IrPhysicsModel, IrRigScene};

use crate::eval::{EvaluatedRig, RigRuntime};

/// Per-chain simulation state for one [`vecanim_ir::IrRigPhysics`] entry.
#[derive(Clone, Copy, Debug)]
pub struct PhysicsBodyState {
    /// Simulated bob position in model world space.
    pub bob: [f32; 2],
    /// Simulated bob velocity in model units / second.
    pub vel: [f32; 2],
    /// Previous anchor world position for initialization and clamping.
    pub prev_anchor: [f32; 2],
    /// Whether `bob` has been snapped to the rest pose below the initial anchor.
    pub initialized: bool,
}

impl Default for PhysicsBodyState {
    fn default() -> Self {
        Self {
            bob: [0.0, 0.0],
            vel: [0.0, 0.0],
            prev_anchor: [0.0, 0.0],
            initialized: false,
        }
    }
}

/// Steps all physics chains in `rig` by `dt_secs`, writing results back into `runtime` parameters.
pub(crate) fn step_physics_all(
    rig: &IrRigScene,
    eval: &EvaluatedRig,
    bodies: &mut Vec<PhysicsBodyState>,
    runtime: &mut RigRuntime,
    dt_secs: f32,
) {
    if bodies.len() != rig.physics.len() {
        bodies.resize(rig.physics.len(), PhysicsBodyState::default());
    }
    if !dt_secs.is_finite() {
        return;
    }
    let dt_total = dt_secs.clamp(0.0, 0.1);
    if dt_total <= 1e-6 {
        return;
    }

    // Sub-step at <= 1/120 s using ceiling so 16ms/17ms frame jitter stays smooth and
    // 100ms takes 12 substeps (8.33ms each).
    let substeps = (ceilf(dt_total * 120.0) as u32).clamp(1, 16);
    let h = dt_total / (substeps as f32);

    for (ph, body) in rig.physics.iter().zip(bodies.iter_mut()) {
        let Some(driver) = eval.nodes.get(ph.driver_node as usize) else {
            continue;
        };
        let anchor = [driver.world_transform[4], driver.world_transform[5]];
        if !anchor[0].is_finite() || !anchor[1].is_finite() {
            continue;
        }
        let rod_len = if ph.length.is_finite() {
            ph.length.max(1.0)
        } else {
            100.0
        };

        if !body.initialized {
            body.prev_anchor = anchor;
            body.bob = [anchor[0], anchor[1] + rod_len];
            // Preserve any impulse velocity injected prior to the first physics step.
            if !body.vel[0].is_finite() {
                body.vel[0] = 0.0;
            }
            if !body.vel[1].is_finite() {
                body.vel[1] = 0.0;
            }
            body.initialized = true;
        }

        let freq = if ph.frequency.is_finite() {
            ph.frequency.clamp(0.1, 15.0)
        } else {
            1.2
        };
        let adamp = if ph.angle_damping.is_finite() {
            ph.angle_damping.clamp(0.05, 3.0)
        } else {
            0.5
        };
        let ldamp = if ph.length_damping.is_finite() {
            ph.length_damping.clamp(0.05, 3.0)
        } else {
            0.5
        };
        let omega = core::f32::consts::TAU * freq;
        let k = omega * omega;
        let damp_ang = (2.0 * adamp * omega).min(40.0);
        let damp_len = (2.0 * ldamp * omega).min(40.0);
        let grav = if ph.gravity.is_finite() {
            ph.gravity.clamp(-5000.0, 5000.0)
        } else {
            9.8
        };

        for s in 0..substeps {
            let frac = (s + 1) as f32 / (substeps as f32);
            let ax = body.prev_anchor[0] + (anchor[0] - body.prev_anchor[0]) * frac;
            let ay = body.prev_anchor[1] + (anchor[1] - body.prev_anchor[1]) * frac;

            let target_x = ax;
            let target_y = ay + rod_len;

            let dx = body.bob[0] - target_x;
            let dy = body.bob[1] - target_y;

            let acc_x = -k * dx - damp_ang * body.vel[0];
            let acc_y = match ph.model {
                IrPhysicsModel::Pendulum => -k * dy + grav * 0.05 - damp_ang * body.vel[1],
                IrPhysicsModel::SpringPendulum => -k * dy - damp_len * body.vel[1],
            };

            body.vel[0] += acc_x * h;
            body.vel[1] += acc_y * h;
            // Mild exponential velocity decay prevents numerical energy drift.
            let decay = expf(-0.35 * h);
            body.vel[0] *= decay;
            body.vel[1] *= decay;

            body.bob[0] += body.vel[0] * h;
            body.bob[1] += body.vel[1] * h;

            let rx = body.bob[0] - ax;
            let ry = body.bob[1] - ay;
            let dist = hypotf(rx, ry).max(1e-4);

            match ph.model {
                IrPhysicsModel::Pendulum => {
                    // Project bob back onto rigid rod length around anchor.
                    let inv = rod_len / dist;
                    body.bob[0] = ax + rx * inv;
                    body.bob[1] = ay + ry * inv;
                    // Remove radial velocity component.
                    let nx = rx / dist;
                    let ny = ry / dist;
                    let v_rad = body.vel[0] * nx + body.vel[1] * ny;
                    body.vel[0] -= v_rad * nx;
                    body.vel[1] -= v_rad * ny;
                },
                IrPhysicsModel::SpringPendulum => {
                    // Clamp extreme stretch to [0.5 * rod_len, 1.6 * rod_len].
                    let clamped = dist.clamp(rod_len * 0.5, rod_len * 1.6);
                    if (clamped - dist).abs() > 1e-4 {
                        let inv = clamped / dist;
                        body.bob[0] = ax + rx * inv;
                        body.bob[1] = ay + ry * inv;
                    }
                },
            }
        }
        body.prev_anchor = anchor;

        let (raw_x, raw_y) = match ph.map_mode {
            IrPhysicsMapMode::Xy => (
                (body.bob[0] - anchor[0]) / rod_len,
                (body.bob[1] - (anchor[1] + rod_len)) / rod_len,
            ),
            IrPhysicsMapMode::AngleLength => {
                let rx = body.bob[0] - anchor[0];
                let ry = body.bob[1] - anchor[1];
                let dist = hypotf(rx, ry);
                let angle = atan2f(rx, ry);
                let len_delta = (dist - rod_len) / rod_len;
                (angle, len_delta)
            },
        };
        let sx = if ph.output_scale[0].is_finite() {
            ph.output_scale[0]
        } else {
            1.0
        };
        let sy = if ph.output_scale[1].is_finite() {
            ph.output_scale[1]
        } else {
            1.0
        };
        let out_x = raw_x * sx;
        let out_y = raw_y * sy;

        let p_idx = ph.output_param as usize;
        if let Some(p_def) = rig.params.get(p_idx) {
            let cur = runtime.param_value(p_idx).unwrap_or(p_def.default);
            let write_x = ph.output_axis == 0 || ph.output_axis == 2;
            let write_y = p_def.is_2d && (ph.output_axis == 1 || ph.output_axis == 2);
            let next_x = if write_x {
                crate::eval::safe_clamp_param(
                    p_def.default[0] + out_x,
                    p_def.min[0],
                    p_def.max[0],
                    p_def.default[0],
                )
            } else {
                cur[0]
            };
            let next_y = if write_y {
                crate::eval::safe_clamp_param(
                    p_def.default[1] + out_y,
                    p_def.min[1],
                    p_def.max[1],
                    p_def.default[1],
                )
            } else {
                cur[1]
            };
            runtime.set_param_raw(p_idx, next_x, next_y);
        }
    }
}
