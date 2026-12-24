//! Unified rigged 2D puppet IR stored inside `VA01` payload tag `2` (`IrPayload::Rigged`).
//!
//! Supports both:
//! - **Route A (Vector Puppet)**: parameter-driven transforms, opacities, and Bezier control-point
//!   deformations over an embedded [`IrScene`] (`IrRigNodeKind::VectorRef`).
//! - **Route B (Mesh Puppet)**: Inochi2D-compatible textured 2D triangle meshes (`IrRigNodeKind::Mesh`),
//!   multi-mode blend/masking, 1D/2D parameter keyform bindings, 2D warp grids, and damped
//!   pendulum/spring secondary motion physics.

#[cfg(feature = "alloc")]
use alloc::string::String;
#[cfg(feature = "alloc")]
use alloc::vec::Vec;

#[cfg(feature = "alloc")]
use crate::lz4;
#[cfg(feature = "alloc")]
use crate::scene::{IrScene, Writer, decode_scene, encode_scene, read_string};
#[cfg(feature = "alloc")]
use crate::stream::Reader;
#[cfg(feature = "alloc")]
use crate::types::{BlockCompression, CodecConfig, IrError, MAX_NODES, MAX_STRING_BYTES};

/// Maximum number of textures in a single `VA01` rigged scene.
pub const MAX_RIG_TEXTURES: usize = 256;
/// Maximum raw byte size of a single decoded texture buffer (16 MB safety guard).
pub const MAX_RIG_TEXTURE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum number of vertices in a single mesh drawable.
pub const MAX_RIG_VERTS: usize = 65_536;
/// Maximum number of triangle indices in a single mesh drawable.
pub const MAX_RIG_INDICES: usize = 196_608;
/// Maximum number of rig parameters.
pub const MAX_RIG_PARAMS: usize = 512;
/// Maximum number of keypoint axis divisions per parameter axis.
pub const MAX_RIG_AXIS_POINTS: usize = 64;
/// Maximum number of bindings per parameter.
pub const MAX_RIG_BINDINGS: usize = 1_024;
/// Maximum number of physics chains in a rig.
pub const MAX_RIG_PHYSICS: usize = 256;

/// Pixel storage format for embedded rig textures (`Route B`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum IrTextureFormat {
    /// Straight or premultiplied 32-bit `RGBA8888` (`4 bytes/pixel`, full desktop/Wasm quality).
    #[default]
    Rgba8888 = 0,
    /// Compact `RGB565` little-endian color + separate `A8` alpha plane (`3 bytes/pixel`, MCU-friendly).
    Rgb565A8 = 1,
    /// Palettized 8-bit indexed image (`1 byte/pixel` + up to 256 `RGBA8888` palette entries).
    Indexed8Rgba = 2,
}

impl IrTextureFormat {
    /// Returns the expected uncompressed byte length for a `(width x height)` texture.
    #[inline]
    pub const fn byte_len(self, width: u16, height: u16) -> usize {
        let px = (width as usize).saturating_mul(height as usize);
        match self {
            Self::Rgba8888 => px.saturating_mul(4),
            Self::Rgb565A8 => px.saturating_mul(3),
            Self::Indexed8Rgba => px,
        }
    }
}

/// Compositing blend mode for rigged drawables and composite groups.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum IrBlendMode {
    /// Standard Porter-Duff source-over.
    #[default]
    Normal = 0,
    /// Per-channel color multiplication (`src * dst`).
    Multiply = 1,
    /// Additive light glow (`min(1, src + dst)`).
    Additive = 2,
    /// Screen blend (`1 - (1 - src) * (1 - dst)`).
    Screen = 3,
    /// Porter-Duff `source-atop` (`ClipToLower`: clips source color to existing destination alpha).
    ClipToLower = 4,
}

/// Mask polarity for rigged clipping masks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum IrRigMaskMode {
    /// Keep pixels where mask alpha > 0 (standard clip).
    #[default]
    Mask = 0,
    /// Keep pixels where mask alpha == 0 (inverted / dodge mask).
    DodgeMask = 1,
}

/// Interpolation mode between parameter keypoints.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum IrInterpMode {
    /// Piecewise linear / bilinear interpolation.
    #[default]
    Linear = 0,
    /// Smoothstep / cubic Hermite easing between grid cells.
    Cubic = 1,
    /// Nearest keypoint snap.
    Nearest = 2,
}

/// Target property driven by a [`IrRigBinding`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum IrBindingTarget {
    /// Local X translation delta.
    #[default]
    TransformTx = 0,
    /// Local Y translation delta.
    TransformTy = 1,
    /// Local Z rotation delta in radians.
    TransformRotZ = 2,
    /// Local X scale multiplier (`1.0` neutral).
    TransformSx = 3,
    /// Local Y scale multiplier (`1.0` neutral).
    TransformSy = 4,
    /// Z-sort order offset.
    ZSort = 5,
    /// Opacity multiplier (`1.0` neutral).
    Opacity = 6,
    /// Per-vertex / per-control-point 2D offset table (`Deform`).
    Deform = 7,
}

/// Output mapping mode for [`IrRigPhysics`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum IrPhysicsMapMode {
    /// Cartesian X/Y normalized displacement relative to rest bob position.
    #[default]
    Xy = 0,
    /// Polar `(angle, length_delta)` mapping (Inochi2D `"AngleLength"` convention).
    AngleLength = 1,
}

/// Secondary-motion physical model for [`IrRigPhysics`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum IrPhysicsModel {
    /// Rigid-length damped pendulum swinging under gravity + parent acceleration.
    #[default]
    Pendulum = 0,
    /// 2-axis spring-damper pendulum supporting both swing and bounce stretch.
    SpringPendulum = 1,
}

/// Mask source binding on a rigged node.
#[cfg(feature = "alloc")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IrRigMaskRef {
    /// Index into `IrRigScene::nodes` providing the alpha mask.
    pub source_node: u32,
    /// Standard clip or inverted dodge mask.
    pub mode: IrRigMaskMode,
}

/// Embedded texture resource inside a `VA01` rigged scene.
#[cfg(feature = "alloc")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IrRigTexture {
    /// Texture width in pixels.
    pub width: u16,
    /// Texture height in pixels.
    pub height: u16,
    /// Pixel format (`Rgba8888`, `Rgb565A8`, or `Indexed8Rgba`).
    pub format: IrTextureFormat,
    /// Optional RGBA palette (non-empty only for `Indexed8Rgba`).
    pub palette: Vec<[u8; 4]>,
    /// Uncompressed pixel bytes matching `format.byte_len(width, height)`.
    pub data: Vec<u8>,
}

/// 2D textured triangle mesh drawable (`Route B`).
#[cfg(feature = "alloc")]
#[derive(Clone, Debug, PartialEq)]
pub struct IrRigMesh {
    /// Index into `IrRigScene::textures`.
    pub texture_id: u16,
    /// Local mesh origin `[ox, oy]` subtracted before deformation.
    pub origin: [f32; 2],
    /// Rest-pose 2D vertex positions in local node space.
    pub verts: Vec<[f32; 2]>,
    /// Normalized texture coordinates `[u, v]` in `0.0..=1.0`, aligned 1:1 with `verts`.
    pub uvs: Vec<[f32; 2]>,
    /// Triangle index triples (`indices.len() % 3 == 0`).
    pub indices: Vec<u16>,
}

/// 2D bilinear lattice deformer (`M x N` grid) warping target meshes and/or vector paths.
#[cfg(feature = "alloc")]
#[derive(Clone, Debug, PartialEq)]
pub struct IrWarpGrid {
    /// Number of lattice columns (`>= 2`).
    pub cols: u8,
    /// Number of lattice rows (`>= 2`).
    pub rows: u8,
    /// Rest-pose bounding box `[min_x, min_y, max_x, max_y]` in grid local space.
    pub bounds: [f32; 4],
    /// Rest-pose control points (`cols * rows`, row-major).
    pub rest_points: Vec<[f32; 2]>,
    /// Target rig node indices whose vertices or vector path commands are warped by this grid.
    pub target_nodes: Vec<u32>,
}

/// Discriminated node payload inside a rigged 2D puppet tree.
#[cfg(feature = "alloc")]
#[derive(Clone, Debug, PartialEq)]
pub enum IrRigNodeKind {
    /// Pure transform / bone / rotation pivot node.
    Transform,
    /// Textured 2D triangle mesh (`Route B`).
    Mesh(IrRigMesh),
    /// Reference to a node inside `IrRigScene::vector_scene` (`Route A`).
    VectorRef {
        /// Index into `IrRigScene::vector_scene.nodes`.
        scene_node: u32,
    },
    /// 2D lattice warp deformer (`Route A` & `Route B`).
    WarpGrid(IrWarpGrid),
    /// Offscreen composite group collecting child nodes with group opacity / blend / mask.
    Composite,
}

/// A node in the unified rigged 2D puppet hierarchy.
#[cfg(feature = "alloc")]
#[derive(Clone, Debug, PartialEq)]
pub struct IrRigNode {
    /// Unique stable node identifier (for debugging & authoring reference).
    pub id: u32,
    /// Human-readable node name.
    pub name: String,
    /// Parent node index in `IrRigScene::nodes` (`None` for root nodes).
    pub parent: Option<u32>,
    /// Rest-pose local translation `[x, y]`.
    pub translation: [f32; 2],
    /// Rest-pose local rotation around Z in radians.
    pub rotation: f32,
    /// Rest-pose local scale `[sx, sy]`.
    pub scale: [f32; 2],
    /// Draw sort depth (higher values draw earlier / further back, matching Inochi2D convention;
    /// sorted ascending or descending consistently by `vecanim-rig`).
    pub z_sort: f32,
    /// Base opacity in `0.0..=1.0`.
    pub opacity: f32,
    /// Visibility flag.
    pub visible: bool,
    /// Compositing blend mode.
    pub blend_mode: IrBlendMode,
    /// Multiplicative RGB tint `[r, g, b]` in `0.0..=1.0`.
    pub tint: [f32; 3],
    /// Additive/screen RGB tint `[r, g, b]` in `0.0..=1.0`.
    pub screen_tint: [f32; 3],
    /// Optional clipping masks applied when compositing this node.
    pub masks: Vec<IrRigMaskRef>,
    /// Node payload (Transform, Mesh, VectorRef, WarpGrid, or Composite).
    pub kind: IrRigNodeKind,
}

/// Keyform grid values attached to an [`IrRigBinding`].
#[cfg(feature = "alloc")]
#[derive(Clone, Debug, PartialEq)]
pub enum IrBindingValues {
    /// One scalar value per keypoint cell (`axis_x.len() * axis_y.len()`).
    Scalar(Vec<f32>),
    /// One 2D delta vector per keypoint cell (`axis_x.len() * axis_y.len()` cells,
    /// each entry storing `N` point offsets for a mesh, warp grid, or vector path).
    Deform(Vec<Vec<[f32; 2]>>),
}

/// Binds a parameter's 1D or 2D keypoint grid onto a target rig node property.
#[cfg(feature = "alloc")]
#[derive(Clone, Debug, PartialEq)]
pub struct IrRigBinding {
    /// Target node index in `IrRigScene::nodes`.
    pub target_node: u32,
    /// Target property or deformation channel.
    pub target: IrBindingTarget,
    /// Keypoint interpolation mode.
    pub interpolate: IrInterpMode,
    /// Whether `values` adds onto (`true`) or multiplies (`false`, default for Scale/Opacity).
    pub additive: bool,
    /// Keyform values laid out in row-major `[iy * nx + ix]` order.
    pub values: IrBindingValues,
}

/// Interactive 1D or 2D control parameter (e.g. `HeadYawPitch`, `EyeBlink`, `MouthOpen`).
#[cfg(feature = "alloc")]
#[derive(Clone, Debug, PartialEq)]
pub struct IrRigParam {
    /// Stable parameter ID.
    pub id: u32,
    /// Parameter name (e.g. `"Head::YawPitch"`, `"Eye::Blink"`).
    pub name: String,
    /// `true` for 2D XY parameter, `false` for 1D X-only parameter (`axis_y.len() == 1`).
    pub is_2d: bool,
    /// Minimum `[x, y]` parameter bounds.
    pub min: [f32; 2],
    /// Maximum `[x, y]` parameter bounds.
    pub max: [f32; 2],
    /// Default resting `[x, y]` value.
    pub default: [f32; 2],
    /// Monotonically increasing normalized X keypoints in `0.0..=1.0`.
    pub axis_x: Vec<f32>,
    /// Monotonically increasing normalized Y keypoints in `0.0..=1.0` (`[0.0]` for 1D params).
    pub axis_y: Vec<f32>,
    /// Target bindings driven by this parameter.
    pub bindings: Vec<IrRigBinding>,
}

/// Secondary-motion pendulum/spring physics driver (`SimplePhysics` compatible).
#[cfg(feature = "alloc")]
#[derive(Clone, Debug, PartialEq)]
pub struct IrRigPhysics {
    /// Physics model (`Pendulum` or `SpringPendulum`).
    pub model: IrPhysicsModel,
    /// Output mapping mode (`Xy` Cartesian displacement or `AngleLength` polar).
    pub map_mode: IrPhysicsMapMode,
    /// Rig node index whose world position drives anchor acceleration.
    pub driver_node: u32,
    /// Index into `IrRigScene::params` receiving the computed output.
    pub output_param: u32,
    /// Mapping axis selector: `0` = X only, `1` = Y only, `2` = both X and Y.
    pub output_axis: u8,
    /// Gravity acceleration in model units / s^2 (default `9.8`).
    pub gravity: f32,
    /// Pendulum rod length in model units (`> 0`).
    pub length: f32,
    /// Natural oscillation frequency in Hz.
    pub frequency: f32,
    /// Angular damping ratio (`0.0..=2.0`).
    pub angle_damping: f32,
    /// Radial / spring length damping ratio (`0.0..=2.0`).
    pub length_damping: f32,
    /// Output scale `[sx, sy]` mapping simulated displacement into parameter space.
    pub output_scale: [f32; 2],
}

/// Complete rigged 2D puppet payload embedded directly inside `VA01` (`IrPayload::Rigged`).
#[cfg(feature = "alloc")]
#[derive(Clone, Debug, PartialEq)]
pub struct IrRigScene {
    /// Human-readable puppet name.
    pub name: String,
    /// Optional embedded `IrScene` backing `IrRigNodeKind::VectorRef` parts (`Route A`).
    pub vector_scene: Option<IrScene>,
    /// Embedded texture atlases backing `IrRigNodeKind::Mesh` parts (`Route B`).
    pub textures: Vec<IrRigTexture>,
    /// Hierarchical puppet node table (parents appear before or in any valid DAG order).
    pub nodes: Vec<IrRigNode>,
    /// Interactive 1D/2D parameter definitions and bindings.
    pub params: Vec<IrRigParam>,
    /// Secondary-motion physics drivers evaluated each simulation tick.
    pub physics: Vec<IrRigPhysics>,
}

#[cfg(feature = "alloc")]
impl IrRigScene {
    /// Validates that every limit, reference index, texture byte length, axis table, and binding
    /// cell count satisfies the `VA01` Tag 2 wire decoder contract.
    pub fn validate(&self) -> Result<(), IrError> {
        if self.name.len() > MAX_STRING_BYTES {
            return Err(IrError::LimitExceeded("rig_name"));
        }
        if self.textures.len() > MAX_RIG_TEXTURES {
            return Err(IrError::LimitExceeded("rig_textures"));
        }
        for tex in &self.textures {
            if tex.palette.len() > 256 {
                return Err(IrError::LimitExceeded("rig_palette"));
            }
            let expected = tex.format.byte_len(tex.width, tex.height);
            if expected > MAX_RIG_TEXTURE_BYTES || tex.data.len() != expected {
                return Err(IrError::InvalidRange);
            }
        }
        if self.nodes.len() > MAX_NODES {
            return Err(IrError::LimitExceeded("rig_nodes"));
        }
        let vec_len = self.vector_scene.as_ref().map_or(0, |s| s.nodes.len());
        for n in &self.nodes {
            if n.name.len() > 1024 {
                return Err(IrError::LimitExceeded("rig_node_name"));
            }
            if let Some(p) = n.parent
                && (p as usize) >= self.nodes.len()
            {
                return Err(IrError::InvalidRange);
            }
            if n.masks.len() > 64 {
                return Err(IrError::LimitExceeded("rig_masks"));
            }
            for m in &n.masks {
                if (m.source_node as usize) >= self.nodes.len() {
                    return Err(IrError::InvalidRange);
                }
            }
            match &n.kind {
                IrRigNodeKind::Transform | IrRigNodeKind::Composite => {},
                IrRigNodeKind::Mesh(mesh) => {
                    if usize::from(mesh.texture_id) >= self.textures.len() {
                        return Err(IrError::InvalidRange);
                    }
                    if mesh.verts.len() != mesh.uvs.len() || mesh.verts.len() > MAX_RIG_VERTS {
                        return Err(IrError::InvalidRange);
                    }
                    if mesh.indices.len() > MAX_RIG_INDICES || !mesh.indices.len().is_multiple_of(3) {
                        return Err(IrError::InvalidRange);
                    }
                    for &idx in &mesh.indices {
                        if usize::from(idx) >= mesh.verts.len() {
                            return Err(IrError::InvalidRange);
                        }
                    }
                },
                IrRigNodeKind::VectorRef { scene_node } => {
                    if (*scene_node as usize) >= vec_len {
                        return Err(IrError::InvalidRange);
                    }
                },
                IrRigNodeKind::WarpGrid(grid) => {
                    if grid.cols < 2 || grid.rows < 2 {
                        return Err(IrError::InvalidRange);
                    }
                    let expected_pts = usize::from(grid.cols) * usize::from(grid.rows);
                    if expected_pts > 4096 || grid.rest_points.len() != expected_pts {
                        return Err(IrError::InvalidRange);
                    }
                    if grid.target_nodes.len() > MAX_NODES {
                        return Err(IrError::LimitExceeded("rig_warp_targets"));
                    }
                    for &t in &grid.target_nodes {
                        if (t as usize) >= self.nodes.len() {
                            return Err(IrError::InvalidRange);
                        }
                    }
                },
            }
        }
        if self.params.len() > MAX_RIG_PARAMS {
            return Err(IrError::LimitExceeded("rig_params"));
        }
        for p in &self.params {
            if p.name.len() > 1024 {
                return Err(IrError::LimitExceeded("rig_param_name"));
            }
            if !is_valid_param_bounds(p.is_2d, p.min, p.max, p.default) {
                return Err(IrError::InvalidRange);
            }
            if p.axis_x.is_empty()
                || p.axis_x.len() > MAX_RIG_AXIS_POINTS
                || p.axis_y.is_empty()
                || p.axis_y.len() > MAX_RIG_AXIS_POINTS
                || (!p.is_2d && p.axis_y.len() != 1)
            {
                return Err(IrError::InvalidRange);
            }
            if !is_valid_axis(&p.axis_x) || !is_valid_axis(&p.axis_y) {
                return Err(IrError::InvalidRange);
            }
            let expected_cells = p
                .axis_x
                .len()
                .checked_mul(p.axis_y.len())
                .ok_or(IrError::InvalidRange)?;
            if p.bindings.len() > MAX_RIG_BINDINGS {
                return Err(IrError::LimitExceeded("rig_bindings"));
            }
            for b in &p.bindings {
                if (b.target_node as usize) >= self.nodes.len() {
                    return Err(IrError::InvalidRange);
                }
                match &b.values {
                    IrBindingValues::Scalar(vals) => {
                        if vals.len() != expected_cells {
                            return Err(IrError::InvalidRange);
                        }
                    },
                    IrBindingValues::Deform(cells) => {
                        if cells.len() != expected_cells {
                            return Err(IrError::InvalidRange);
                        }
                        for pts in cells {
                            if pts.len() > MAX_RIG_VERTS {
                                return Err(IrError::LimitExceeded("rig_deform_pts"));
                            }
                        }
                    },
                }
            }
        }
        if self.physics.len() > MAX_RIG_PHYSICS {
            return Err(IrError::LimitExceeded("rig_physics"));
        }
        for ph in &self.physics {
            if (ph.driver_node as usize) >= self.nodes.len()
                || (ph.output_param as usize) >= self.params.len()
                || ph.output_axis > 2
            {
                return Err(IrError::InvalidRange);
            }
        }
        Ok(())
    }

    /// Evaluates the embedded Route A `vector_scene` at the rig's static rest pose (including
    /// hierarchical node transforms, opacities, and `z_sort` root ordering) for static SVG export.
    pub fn eval_static_vector_scene(&self, view_box: [f32; 4]) -> Option<crate::EvaluatedScene<'_>> {
        let base_scene = self.vector_scene.as_ref()?;
        let n = self.nodes.len();
        let mut local_trs = alloc::vec![[0.0f32; 5]; n];
        let mut op = alloc::vec![1.0f32; n];
        let mut vis = alloc::vec![true; n];
        let mut z = alloc::vec![0.0f32; n];
        for (i, node) in self.nodes.iter().enumerate() {
            local_trs[i] = [
                node.translation[0],
                node.translation[1],
                node.rotation,
                node.scale[0],
                node.scale[1],
            ];
            op[i] = node.opacity.clamp(0.0, 1.0);
            vis[i] = node.visible;
            z[i] = node.z_sort;
        }

        // Apply scalar bindings at each parameter's default value.
        for p in &self.params {
            let nx = if (p.max[0] - p.min[0]).abs() > 1e-6 {
                ((p.default[0] - p.min[0]) / (p.max[0] - p.min[0])).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let ny = if p.is_2d && (p.max[1] - p.min[1]).abs() > 1e-6 {
                ((p.default[1] - p.min[1]) / (p.max[1] - p.min[1])).clamp(0.0, 1.0)
            } else {
                0.0
            };
            for b in &p.bindings {
                let ti = b.target_node as usize;
                if ti >= n {
                    continue;
                }
                let IrBindingValues::Scalar(vals) = &b.values else {
                    continue;
                };
                let ax_len = p.axis_x.len();
                let ay_len = p.axis_y.len();
                if ax_len == 0 || ay_len == 0 || vals.len() != ax_len * ay_len {
                    continue;
                }
                let (x0, x1, tx) = locate_axis_static(&p.axis_x, nx, b.interpolate);
                let (y0, y1, ty) = locate_axis_static(&p.axis_y, ny, b.interpolate);
                let top = vals[y0 * ax_len + x0] + (vals[y0 * ax_len + x1] - vals[y0 * ax_len + x0]) * tx;
                let bot = vals[y1 * ax_len + x0] + (vals[y1 * ax_len + x1] - vals[y1 * ax_len + x0]) * tx;
                let s = top + (bot - top) * ty;
                match b.target {
                    IrBindingTarget::TransformTx => {
                        local_trs[ti][0] = if b.additive { local_trs[ti][0] + s } else { s };
                    },
                    IrBindingTarget::TransformTy => {
                        local_trs[ti][1] = if b.additive { local_trs[ti][1] + s } else { s };
                    },
                    IrBindingTarget::TransformRotZ => {
                        local_trs[ti][2] = if b.additive { local_trs[ti][2] + s } else { s };
                    },
                    IrBindingTarget::TransformSx => {
                        local_trs[ti][3] = if b.additive {
                            local_trs[ti][3] + s
                        } else {
                            local_trs[ti][3] * s
                        };
                    },
                    IrBindingTarget::TransformSy => {
                        local_trs[ti][4] = if b.additive {
                            local_trs[ti][4] + s
                        } else {
                            local_trs[ti][4] * s
                        };
                    },
                    IrBindingTarget::ZSort => {
                        z[ti] = if b.additive { z[ti] + s } else { s };
                    },
                    IrBindingTarget::Opacity => {
                        op[ti] = if b.additive {
                            (op[ti] + s).clamp(0.0, 1.0)
                        } else {
                            (op[ti] * s).clamp(0.0, 1.0)
                        };
                    },
                    IrBindingTarget::Deform => {},
                }
            }
        }

        // Resolve world transforms (cycle-safe).
        let mut local_m = alloc::vec![crate::math::IDENTITY_TRANSFORM; n];
        for i in 0..n {
            let [tx, ty, rot, sx, sy] = local_trs[i];
            let c = crate::math::cosf(rot);
            let s = crate::math::sinf(rot);
            local_m[i] = [c * sx, s * sx, -s * sy, c * sy, tx, ty];
        }
        struct StaticResolve<'a> {
            nodes: &'a [IrRigNode],
            local_m: &'a [[f32; 6]],
            world_m: Vec<[f32; 6]>,
            world_op: Vec<f32>,
            world_vis: Vec<bool>,
            world_z: Vec<f32>,
            resolved: Vec<u8>,
        }
        impl StaticResolve<'_> {
            fn resolve(&mut self, idx: usize, depth: u8) {
                if self.resolved[idx] == 2 {
                    return;
                }
                if self.resolved[idx] == 1 || depth > crate::types::MAX_TREE_DEPTH {
                    self.world_m[idx] = self.local_m[idx];
                    self.resolved[idx] = 2;
                    return;
                }
                self.resolved[idx] = 1;
                if let Some(p_u32) = self.nodes[idx].parent {
                    let p = p_u32 as usize;
                    if p < self.nodes.len() {
                        self.resolve(p, depth + 1);
                        self.world_m[idx] = crate::math::mul_affine(self.world_m[p], self.local_m[idx]);
                        self.world_op[idx] *= self.world_op[p];
                        self.world_vis[idx] &= self.world_vis[p];
                        self.world_z[idx] += self.world_z[p];
                        self.resolved[idx] = 2;
                        return;
                    }
                }
                self.world_m[idx] = self.local_m[idx];
                self.resolved[idx] = 2;
            }
        }
        let mut st = StaticResolve {
            nodes: &self.nodes,
            local_m: &local_m,
            world_m: local_m.clone(),
            world_op: op,
            world_vis: vis,
            world_z: z,
            resolved: alloc::vec![0u8; n],
        };
        for i in 0..n {
            st.resolve(i, 0);
        }
        let world_m = st.world_m;
        let world_op = st.world_op;
        let world_vis = st.world_vis;
        let world_z = st.world_z;

        let mut out_nodes = base_scene.nodes.clone();
        let mut root_z: Vec<(u32, f32, usize)> = Vec::new();
        for (rig_idx, rnode) in self.nodes.iter().enumerate() {
            let IrRigNodeKind::VectorRef { scene_node } = rnode.kind else {
                continue;
            };
            if let Some(ir_node) = out_nodes.get_mut(scene_node as usize) {
                match ir_node {
                    crate::IrNode::Group(g) => {
                        g.transform = crate::math::mul_affine(world_m[rig_idx], g.transform);
                        g.opacity = (g.opacity * world_op[rig_idx]).clamp(0.0, 1.0);
                        g.visible &= world_vis[rig_idx];
                    },
                    crate::IrNode::Shape(s) => {
                        s.transform = crate::math::mul_affine(world_m[rig_idx], s.transform);
                        s.opacity = (s.opacity * world_op[rig_idx]).clamp(0.0, 1.0);
                        s.visible &= world_vis[rig_idx];
                    },
                }
                if base_scene.root_children.contains(&scene_node) {
                    root_z.push((scene_node, world_z[rig_idx], rig_idx));
                }
            }
        }

        // Reorder root children in-place by descending z_sort (back-to-front) when every root child
        // is a distinct VectorRef slot (standard Route A layout).
        let r_start = base_scene.root_children.start as usize;
        let r_end = base_scene.root_children.end as usize;
        if root_z.len() == r_end.saturating_sub(r_start) && r_end <= out_nodes.len() {
            root_z.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.2.cmp(&b.2)));
            let mut reordered = Vec::with_capacity(root_z.len());
            for &(sn, _, _) in &root_z {
                reordered.push(out_nodes[sn as usize].clone());
            }
            out_nodes[r_start..r_end].clone_from_slice(&reordered);
        }

        Some(crate::EvaluatedScene {
            scene: base_scene,
            view_box,
            nodes: alloc::borrow::Cow::Owned(out_nodes),
        })
    }
}

#[cfg(feature = "alloc")]
fn is_valid_axis(axis: &[f32]) -> bool {
    if axis.is_empty() || !axis[0].is_finite() {
        return false;
    }
    for w in axis.windows(2) {
        if !w[1].is_finite() || w[1] < w[0] {
            return false;
        }
    }
    true
}

#[cfg(feature = "alloc")]
#[inline]
fn is_valid_param_bounds(is_2d: bool, min: [f32; 2], max: [f32; 2], default: [f32; 2]) -> bool {
    if !min[0].is_finite()
        || !max[0].is_finite()
        || !default[0].is_finite()
        || !min[1].is_finite()
        || !max[1].is_finite()
        || !default[1].is_finite()
        || min[0] > max[0]
    {
        return false;
    }
    if is_2d && min[1] > max[1] {
        return false;
    }
    true
}

#[cfg(feature = "alloc")]
fn locate_axis_static(axis: &[f32], u: f32, interp: IrInterpMode) -> (usize, usize, f32) {
    let n = axis.len();
    if n <= 1 || u <= axis[0] {
        return (0, 0, 0.0);
    }
    if u >= axis[n - 1] {
        return (n - 1, n - 1, 0.0);
    }
    let mut lo = 0usize;
    let mut hi = n - 1;
    while lo + 1 < hi {
        let mid = lo + (hi - lo) / 2;
        if axis[mid] <= u {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let span = (axis[hi] - axis[lo]).max(1e-6);
    let raw_t = ((u - axis[lo]) / span).clamp(0.0, 1.0);
    let t = match interp {
        IrInterpMode::Linear => raw_t,
        IrInterpMode::Cubic => raw_t * raw_t * (3.0 - 2.0 * raw_t),
        IrInterpMode::Nearest => {
            if raw_t < 0.5 {
                0.0
            } else {
                1.0
            }
        },
    };
    (lo, hi, t)
}

#[cfg(feature = "alloc")]
#[inline]
fn cap_hint(count: usize, rem_bytes: usize, min_elem_bytes: usize) -> usize {
    count.min(rem_bytes / min_elem_bytes.max(1))
}

// ── Binary VA01 Payload Tag 2 Encoder / Decoder ──────────────────────────────

#[cfg(feature = "alloc")]
pub(crate) fn encode_rig_scene(w: &mut Writer, rig: &IrRigScene, codec: CodecConfig, gop_size: u8) {
    w.str(&rig.name);

    // 1. Optional embedded IrScene (Route A)
    match &rig.vector_scene {
        Some(sc) => {
            w.u8(1);
            encode_scene(w, sc, codec, gop_size);
        },
        None => w.u8(0),
    }

    // 2. Textures section (LZ4-compressed when `codec.block == BlockCompression::Lz4`)
    let use_lz4 = matches!(codec.block, BlockCompression::Lz4);
    w.var_usize(rig.textures.len());
    for tex in &rig.textures {
        w.u16(tex.width);
        w.u16(tex.height);
        w.u8(tex.format as u8);
        w.var_usize(tex.palette.len());
        for c in &tex.palette {
            w.bytes(c);
        }
        w.var_usize(tex.data.len());
        if use_lz4 && !tex.data.is_empty() {
            let comp = lz4::compress_block(&tex.data);
            if comp.len() < tex.data.len() {
                w.u8(1);
                w.var_usize(comp.len());
                w.bytes(&comp);
            } else {
                w.u8(0);
                w.bytes(&tex.data);
            }
        } else {
            w.u8(0);
            w.bytes(&tex.data);
        }
    }

    // 3. Nodes section
    w.var_usize(rig.nodes.len());
    for n in &rig.nodes {
        w.u32(n.id);
        w.str(&n.name);
        match n.parent {
            Some(p) => {
                w.u8(1);
                w.var_u32(p);
            },
            None => w.u8(0),
        }
        w.f32_arr2(n.translation);
        w.f32(n.rotation);
        w.f32_arr2(n.scale);
        w.f32(n.z_sort);
        w.f32(n.opacity);
        w.bool(n.visible);
        w.u8(n.blend_mode as u8);
        for c in n.tint {
            w.f32(c);
        }
        for c in n.screen_tint {
            w.f32(c);
        }
        w.var_usize(n.masks.len());
        for m in &n.masks {
            w.var_u32(m.source_node);
            w.u8(m.mode as u8);
        }
        match &n.kind {
            IrRigNodeKind::Transform => w.u8(0),
            IrRigNodeKind::Mesh(mesh) => {
                w.u8(1);
                w.u16(mesh.texture_id);
                w.f32_arr2(mesh.origin);
                w.var_usize(mesh.verts.len());
                for &v in &mesh.verts {
                    w.f32_arr2(v);
                }
                for &uv in &mesh.uvs {
                    w.f32_arr2(uv);
                }
                w.var_usize(mesh.indices.len());
                for &idx in &mesh.indices {
                    w.u16(idx);
                }
            },
            IrRigNodeKind::VectorRef { scene_node } => {
                w.u8(2);
                w.var_u32(*scene_node);
            },
            IrRigNodeKind::WarpGrid(grid) => {
                w.u8(3);
                w.u8(grid.cols);
                w.u8(grid.rows);
                w.f32_arr4(grid.bounds);
                w.var_usize(grid.rest_points.len());
                for &p in &grid.rest_points {
                    w.f32_arr2(p);
                }
                w.var_usize(grid.target_nodes.len());
                for &t in &grid.target_nodes {
                    w.var_u32(t);
                }
            },
            IrRigNodeKind::Composite => w.u8(4),
        }
    }

    // 4. Parameters & bindings section
    w.var_usize(rig.params.len());
    for p in &rig.params {
        w.u32(p.id);
        w.str(&p.name);
        w.bool(p.is_2d);
        w.f32_arr2(p.min);
        w.f32_arr2(p.max);
        w.f32_arr2(p.default);
        w.var_usize(p.axis_x.len());
        for &ax in &p.axis_x {
            w.f32(ax);
        }
        w.var_usize(p.axis_y.len());
        for &ay in &p.axis_y {
            w.f32(ay);
        }
        w.var_usize(p.bindings.len());
        for b in &p.bindings {
            w.var_u32(b.target_node);
            w.u8(b.target as u8);
            w.u8(b.interpolate as u8);
            w.bool(b.additive);
            match &b.values {
                IrBindingValues::Scalar(vals) => {
                    w.u8(0);
                    w.var_usize(vals.len());
                    for &v in vals {
                        w.f32(v);
                    }
                },
                IrBindingValues::Deform(cells) => {
                    w.u8(1);
                    w.var_usize(cells.len());
                    for pts in cells {
                        w.var_usize(pts.len());
                        for &pt in pts {
                            w.f32_arr2(pt);
                        }
                    }
                },
            }
        }
    }

    // 5. Physics chains section
    w.var_usize(rig.physics.len());
    for ph in &rig.physics {
        w.u8(ph.model as u8);
        w.u8(ph.map_mode as u8);
        w.var_u32(ph.driver_node);
        w.var_u32(ph.output_param);
        w.u8(ph.output_axis);
        w.f32(ph.gravity);
        w.f32(ph.length);
        w.f32(ph.frequency);
        w.f32(ph.angle_damping);
        w.f32(ph.length_damping);
        w.f32_arr2(ph.output_scale);
    }
}

#[cfg(feature = "alloc")]
pub(crate) fn decode_rig_scene(r: &mut Reader<'_>, codec: CodecConfig) -> Result<IrRigScene, IrError> {
    let name = read_string(r, MAX_STRING_BYTES)?;

    // 1. Optional embedded IrScene
    let vector_scene = match r.u8()? {
        0 => None,
        1 => Some(decode_scene(r, codec)?),
        t => return Err(IrError::InvalidTag("rig_vector_scene", t)),
    };

    // 2. Textures
    let tex_count = r.var_usize(MAX_RIG_TEXTURES)?;
    let mut textures = Vec::with_capacity(cap_hint(tex_count, r.remaining().len(), 8));
    for _ in 0..tex_count {
        let width = r.u16()?;
        let height = r.u16()?;
        let format = match r.u8()? {
            0 => IrTextureFormat::Rgba8888,
            1 => IrTextureFormat::Rgb565A8,
            2 => IrTextureFormat::Indexed8Rgba,
            t => return Err(IrError::InvalidTag("rig_tex_format", t)),
        };
        let pal_len = r.var_usize(256)?;
        let mut palette = Vec::with_capacity(cap_hint(pal_len, r.remaining().len(), 4));
        for _ in 0..pal_len {
            palette.push(r.fixed::<4>()?);
        }
        let raw_len = r.var_usize(MAX_RIG_TEXTURE_BYTES)?;
        let expected_len = format.byte_len(width, height);
        if raw_len != expected_len {
            return Err(IrError::InvalidRange);
        }
        let data = match r.u8()? {
            0 => r.sub_slice(raw_len)?.to_vec(),
            1 => {
                let comp_len = r.var_usize(MAX_RIG_TEXTURE_BYTES)?;
                let comp = r.sub_slice(comp_len)?;
                let mut out = alloc::vec![0u8; raw_len];
                let written = lz4::decompress_block(comp, &mut out)?;
                if written != raw_len {
                    return Err(IrError::InvalidCompressedBlock);
                }
                out
            },
            t => return Err(IrError::InvalidTag("rig_tex_comp", t)),
        };
        textures.push(IrRigTexture {
            width,
            height,
            format,
            palette,
            data,
        });
    }

    // 3. Nodes
    let node_count = r.var_usize(MAX_NODES)?;
    let mut nodes = Vec::with_capacity(cap_hint(node_count, r.remaining().len(), 56));
    for _ in 0..node_count {
        let id = r.u32()?;
        let node_name = read_string(r, 1024)?;
        let parent = match r.u8()? {
            0 => None,
            1 => {
                let p = r.var_u32()?;
                if p as usize >= node_count {
                    return Err(IrError::InvalidRange);
                }
                Some(p)
            },
            t => return Err(IrError::InvalidTag("rig_parent", t)),
        };
        let translation = r.f32_arr2()?;
        let rotation = r.f32()?;
        let scale = r.f32_arr2()?;
        let z_sort = r.f32()?;
        let opacity = r.f32()?;
        let visible = r.bool()?;
        let blend_mode = match r.u8()? {
            0 => IrBlendMode::Normal,
            1 => IrBlendMode::Multiply,
            2 => IrBlendMode::Additive,
            3 => IrBlendMode::Screen,
            4 => IrBlendMode::ClipToLower,
            t => return Err(IrError::InvalidTag("rig_blend", t)),
        };
        let tint = [r.f32()?, r.f32()?, r.f32()?];
        let screen_tint = [r.f32()?, r.f32()?, r.f32()?];
        let mask_len = r.var_usize(64)?;
        let mut masks = Vec::with_capacity(cap_hint(mask_len, r.remaining().len(), 2));
        for _ in 0..mask_len {
            let source_node = r.var_u32()?;
            if source_node as usize >= node_count {
                return Err(IrError::InvalidRange);
            }
            let mode = match r.u8()? {
                0 => IrRigMaskMode::Mask,
                1 => IrRigMaskMode::DodgeMask,
                t => return Err(IrError::InvalidTag("rig_mask_mode", t)),
            };
            masks.push(IrRigMaskRef { source_node, mode });
        }
        let kind = match r.u8()? {
            0 => IrRigNodeKind::Transform,
            1 => {
                let texture_id = r.u16()?;
                if usize::from(texture_id) >= textures.len() {
                    return Err(IrError::InvalidRange);
                }
                let origin = r.f32_arr2()?;
                let v_len = r.var_usize(MAX_RIG_VERTS)?;
                let mut verts = Vec::with_capacity(cap_hint(v_len, r.remaining().len(), 16));
                for _ in 0..v_len {
                    verts.push(r.f32_arr2()?);
                }
                let mut uvs = Vec::with_capacity(cap_hint(v_len, r.remaining().len(), 8));
                for _ in 0..v_len {
                    uvs.push(r.f32_arr2()?);
                }
                let i_len = r.var_usize(MAX_RIG_INDICES)?;
                if !i_len.is_multiple_of(3) {
                    return Err(IrError::InvalidRange);
                }
                let mut indices = Vec::with_capacity(cap_hint(i_len, r.remaining().len(), 2));
                for _ in 0..i_len {
                    let idx = r.u16()?;
                    if usize::from(idx) >= v_len {
                        return Err(IrError::InvalidRange);
                    }
                    indices.push(idx);
                }
                IrRigNodeKind::Mesh(IrRigMesh {
                    texture_id,
                    origin,
                    verts,
                    uvs,
                    indices,
                })
            },
            2 => {
                let scene_node = r.var_u32()?;
                let vec_len = vector_scene.as_ref().map_or(0, |s| s.nodes.len());
                if scene_node as usize >= vec_len {
                    return Err(IrError::InvalidRange);
                }
                IrRigNodeKind::VectorRef { scene_node }
            },
            3 => {
                let cols = r.u8()?;
                let rows = r.u8()?;
                if cols < 2 || rows < 2 {
                    return Err(IrError::InvalidRange);
                }
                let bounds = r.f32_arr4()?;
                let pt_len = r.var_usize(4096)?;
                if pt_len != usize::from(cols) * usize::from(rows) {
                    return Err(IrError::InvalidRange);
                }
                let mut rest_points = Vec::with_capacity(cap_hint(pt_len, r.remaining().len(), 8));
                for _ in 0..pt_len {
                    rest_points.push(r.f32_arr2()?);
                }
                let t_len = r.var_usize(MAX_NODES)?;
                let mut target_nodes = Vec::with_capacity(cap_hint(t_len, r.remaining().len(), 1));
                for _ in 0..t_len {
                    let tn = r.var_u32()?;
                    if tn as usize >= node_count {
                        return Err(IrError::InvalidRange);
                    }
                    target_nodes.push(tn);
                }
                IrRigNodeKind::WarpGrid(IrWarpGrid {
                    cols,
                    rows,
                    bounds,
                    rest_points,
                    target_nodes,
                })
            },
            4 => IrRigNodeKind::Composite,
            t => return Err(IrError::InvalidTag("rig_node_kind", t)),
        };

        nodes.push(IrRigNode {
            id,
            name: node_name,
            parent,
            translation,
            rotation,
            scale,
            z_sort,
            opacity,
            visible,
            blend_mode,
            tint,
            screen_tint,
            masks,
            kind,
        });
    }

    // 4. Parameters & bindings
    let param_count = r.var_usize(MAX_RIG_PARAMS)?;
    let mut params = Vec::with_capacity(cap_hint(param_count, r.remaining().len(), 32));
    for _ in 0..param_count {
        let id = r.u32()?;
        let pname = read_string(r, 1024)?;
        let is_2d = r.bool()?;
        let min = r.f32_arr2()?;
        let max = r.f32_arr2()?;
        let default = r.f32_arr2()?;
        if !is_valid_param_bounds(is_2d, min, max, default) {
            return Err(IrError::InvalidRange);
        }
        let ax_len = r.var_usize(MAX_RIG_AXIS_POINTS)?;
        if ax_len == 0 {
            return Err(IrError::InvalidRange);
        }
        let mut axis_x = Vec::with_capacity(cap_hint(ax_len, r.remaining().len(), 4));
        for _ in 0..ax_len {
            axis_x.push(r.f32()?);
        }
        if !is_valid_axis(&axis_x) {
            return Err(IrError::InvalidRange);
        }
        let ay_len = r.var_usize(MAX_RIG_AXIS_POINTS)?;
        if ay_len == 0 || (!is_2d && ay_len != 1) {
            return Err(IrError::InvalidRange);
        }
        let mut axis_y = Vec::with_capacity(cap_hint(ay_len, r.remaining().len(), 4));
        for _ in 0..ay_len {
            axis_y.push(r.f32()?);
        }
        if !is_valid_axis(&axis_y) {
            return Err(IrError::InvalidRange);
        }
        let expected_cells = ax_len.checked_mul(ay_len).ok_or(IrError::InvalidRange)?;

        let b_len = r.var_usize(MAX_RIG_BINDINGS)?;
        let mut bindings = Vec::with_capacity(cap_hint(b_len, r.remaining().len(), 6));
        for _ in 0..b_len {
            let target_node = r.var_u32()?;
            if target_node as usize >= node_count {
                return Err(IrError::InvalidRange);
            }
            let target = match r.u8()? {
                0 => IrBindingTarget::TransformTx,
                1 => IrBindingTarget::TransformTy,
                2 => IrBindingTarget::TransformRotZ,
                3 => IrBindingTarget::TransformSx,
                4 => IrBindingTarget::TransformSy,
                5 => IrBindingTarget::ZSort,
                6 => IrBindingTarget::Opacity,
                7 => IrBindingTarget::Deform,
                t => return Err(IrError::InvalidTag("rig_binding_target", t)),
            };
            let interpolate = match r.u8()? {
                0 => IrInterpMode::Linear,
                1 => IrInterpMode::Cubic,
                2 => IrInterpMode::Nearest,
                t => return Err(IrError::InvalidTag("rig_interp", t)),
            };
            let additive = r.bool()?;
            let values = match r.u8()? {
                0 => {
                    let vlen = r.var_usize(MAX_RIG_AXIS_POINTS * MAX_RIG_AXIS_POINTS)?;
                    if vlen != expected_cells {
                        return Err(IrError::InvalidRange);
                    }
                    let mut vals = Vec::with_capacity(cap_hint(vlen, r.remaining().len(), 4));
                    for _ in 0..vlen {
                        vals.push(r.f32()?);
                    }
                    IrBindingValues::Scalar(vals)
                },
                1 => {
                    let clen = r.var_usize(MAX_RIG_AXIS_POINTS * MAX_RIG_AXIS_POINTS)?;
                    if clen != expected_cells {
                        return Err(IrError::InvalidRange);
                    }
                    let mut cells = Vec::with_capacity(cap_hint(clen, r.remaining().len(), 1));
                    for _ in 0..clen {
                        let plen = r.var_usize(MAX_RIG_VERTS)?;
                        let mut pts = Vec::with_capacity(cap_hint(plen, r.remaining().len(), 8));
                        for _ in 0..plen {
                            pts.push(r.f32_arr2()?);
                        }
                        cells.push(pts);
                    }
                    IrBindingValues::Deform(cells)
                },
                t => return Err(IrError::InvalidTag("rig_binding_values", t)),
            };
            bindings.push(IrRigBinding {
                target_node,
                target,
                interpolate,
                additive,
                values,
            });
        }
        params.push(IrRigParam {
            id,
            name: pname,
            is_2d,
            min,
            max,
            default,
            axis_x,
            axis_y,
            bindings,
        });
    }

    // 5. Physics
    let ph_len = r.var_usize(MAX_RIG_PHYSICS)?;
    let mut physics = Vec::with_capacity(cap_hint(ph_len, r.remaining().len(), 32));
    for _ in 0..ph_len {
        let model = match r.u8()? {
            0 => IrPhysicsModel::Pendulum,
            1 => IrPhysicsModel::SpringPendulum,
            t => return Err(IrError::InvalidTag("rig_physics_model", t)),
        };
        let map_mode = match r.u8()? {
            0 => IrPhysicsMapMode::Xy,
            1 => IrPhysicsMapMode::AngleLength,
            t => return Err(IrError::InvalidTag("rig_physics_map_mode", t)),
        };
        let driver_node = r.var_u32()?;
        let output_param = r.var_u32()?;
        let output_axis = r.u8()?;
        if driver_node as usize >= node_count || output_param as usize >= params.len() || output_axis > 2 {
            return Err(IrError::InvalidRange);
        }
        let gravity = r.f32()?;
        let length = r.f32()?;
        let frequency = r.f32()?;
        let angle_damping = r.f32()?;
        let length_damping = r.f32()?;
        let output_scale = r.f32_arr2()?;
        physics.push(IrRigPhysics {
            model,
            map_mode,
            driver_node,
            output_param,
            output_axis,
            gravity,
            length,
            frequency,
            angle_damping,
            length_damping,
            output_scale,
        });
    }

    Ok(IrRigScene {
        name,
        vector_scene,
        textures,
        nodes,
        params,
        physics,
    })
}
