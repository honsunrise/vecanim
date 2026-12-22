//! AOT SVG-to-`VA01` scene graph & animation lowering pass.

use crate::math::DetFloat;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::str::FromStr;

use vecanim_ir::{
    CompiledAsset, IDENTITY_TRANSFORM, AssetFlags, IrAnimHeader, IrClipItem, IrClipPath, IrColor,
    IrGeom, IrGradient, IrGradientKind, IrGradientStop, IrGroup, IrLineCap, IrLineJoin, IrMask,
    IrNode, IrPaint, IrPathCmd, IrPayload, IrScene, IrShape, IrSpreadMethod, MAX_CLIP_ITEMS,
    MAX_FRAMES, MAX_STOPS, MAX_STRING_BYTES, MAX_TREE_DEPTH, mul_affine,
};
use roxmltree::{Document, Node, NodeId};
use svgtypes::{
    Length, LengthUnit, Paint, PaintFallback, PaintOrder, PaintOrderKind, PathParser, PathSegment,
    PointsParser, TransformListParser, TransformListToken, ViewBox,
};

use crate::css::{
    CssNamespaces, CssSheetItem, is_grouping_at_rule, is_unconditional_media_prelude,
    parse_css_decls, parse_namespace_rule, parse_stylesheet_items,
    split_css_selector_list,
};
use crate::{svg, svg_anim};

pub(crate) fn parse_xml_doc(svg: &str) -> Result<Document<'_>, roxmltree::Error> {
    Document::parse_with_options(
        svg,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    )
}

/// Options controlling AOT SVG compilation into `VA01`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompileOptions {
    /// Preserves the verbatim SVG bytes (no color normalization or structural rewrite),
    /// matching `*-ND-*` (no-derivatives) license requirements.
    pub no_derivatives: bool,
    /// When `true` (default), lowers compatible SVGs into native [`IrPayload::Vector`];
    /// when `false`, emits [`IrPayload::BakedFrames`].
    pub prefer_vector: bool,
}

impl Default for CompileOptions {
    fn default() -> Self {
        Self {
            no_derivatives: false,
            prefer_vector: true,
        }
    }
}

/// Failure while compiling SVG or Lottie input into `VA01`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompileError {
    /// Input SVG failed XML parsing.
    XmlParse(String),
    /// Root element is not `<svg>`.
    InvalidRoot,
    /// Input Lottie JSON is malformed or missing required fields.
    InvalidLottie(String),
    /// Compiled `BakedFrames` payload exceeded `VA01` string/frame safety limits.
    PayloadTooLarge,
    /// Binary `VA01` encoding failed.
    Ir(vecanim_ir::IrError),
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::XmlParse(msg) => write!(f, "SVG XML parse error: {msg}"),
            Self::InvalidRoot => write!(f, "SVG document has invalid root element"),
            Self::InvalidLottie(msg) => write!(f, "Lottie JSON error: {msg}"),
            Self::PayloadTooLarge => write!(f, "payload exceeds VA01 safety limit"),
            Self::Ir(err) => write!(f, "VA01 IR error: {err}"),
        }
    }
}

impl std::error::Error for CompileError {}

/// Compiles raw SVG markup into a [`CompiledAsset`] (`VA01` IR).
pub fn compile_svg(raw_svg: &str, opts: CompileOptions) -> Result<CompiledAsset, CompileError> {
    compile_svg_with_static(raw_svg, None, opts)
}

/// Compiles raw SVG markup with an optional authored static pose hint (used for `RestAnchor`
/// disambiguation on one-shot animations).
pub fn compile_svg_with_static(
    raw_svg: &str,
    static_hint: Option<&str>,
    opts: CompileOptions,
) -> Result<CompiledAsset, CompileError> {
    if opts.no_derivatives {
        return compile_no_derivatives(raw_svg, static_hint);
    }
    let trimmed = raw_svg.trim();

    let resolved_cow = svg::resolve_css_var_fallbacks(trimmed);
    let with_xmlns = svg::ensure_svg_xmlns(resolved_cow.as_ref());
    let work_base = svg::ensure_view_box(with_xmlns.as_ref());

    let supports_color = svg::supports_color_adaptive(&work_base);
    let normalized = if supports_color && !svg::has_current_color(&work_base) {
        svg::normalize_monochrome(&work_base).unwrap_or_else(|| work_base.clone())
    } else {
        work_base
    };

    let doc = parse_xml_doc(&normalized).map_err(|e| CompileError::XmlParse(e.to_string()))?;
    let root = doc.root_element();
    if root.tag_name().name() != "svg" {
        return Err(CompileError::InvalidRoot);
    }

    let (view_box, width, height) = extract_root_geometry(root);
    let is_animated = svg_anim::inspect_svg_animation(&normalized).is_some();

    let mut flags = AssetFlags::default();
    if supports_color {
        flags.insert(AssetFlags::SUPPORTS_COLOR);
    }
    let pure_cc = svg::is_pure_current_color_svg(&normalized);
    if pure_cc {
        flags.insert(AssetFlags::PURE_CURRENT_COLOR);
    } else if svg::has_current_color(&normalized) {
        flags.insert(AssetFlags::MIXED_CURRENT_COLOR);
    }
    if svg::is_white_only_svg(&normalized) {
        flags.insert(AssetFlags::WHITE_ONLY);
    }
    if svg::needs_raster_supersample(&normalized) {
        flags.insert(AssetFlags::NEEDS_RASTER);
    }

    // For static SVGs, pre-resolve `pathLength` dashes into geometric user units before lowering.
    let lower_source = if !is_animated {
        svg_anim::resolve_path_length_dashes(&normalized).into_owned()
    } else {
        normalized.clone()
    };

    if opts.prefer_vector
        && let Some((mut scene, anim_header, has_stroke)) =
            try_lower_vector(&lower_source, static_hint, is_animated, view_box)
        {
            if has_stroke {
                flags.insert(AssetFlags::HAS_STROKE_WIDTH);
            }
            if let Some(h) = anim_header {
                flags.insert(AssetFlags::ANIMATED);
                if h.spec.loops() {
                    flags.insert(AssetFlags::LOOPS);
                }
            } else {
                scene.tracks.clear();
            }
            return Ok(CompiledAsset {
                flags,
                view_box,
                width,
                height,
                anim: anim_header,
                payload: IrPayload::Vector(scene),
            });
        }

    // Fallback: AOT-bake static SVG (and animation frames if animated) into `IrPayload::BakedFrames`.
    if has_any_stroked_element(&doc) {
        flags.insert(AssetFlags::HAS_STROKE_WIDTH);
    }
    let (anim, mut static_svg, mut anim_frames) = if is_animated {
        if let Some((h, frames)) =
            svg_anim::inspect_full_anim_header_and_frames(&normalized, static_hint)
        {
            flags.insert(AssetFlags::ANIMATED);
            if h.spec.loops() {
                flags.insert(AssetFlags::LOOPS);
            }
            let n = frames.len();
            let stamped: Vec<(u32, String)> = frames
                .into_iter()
                .enumerate()
                .map(|(i, f)| (h.sample_time_ms_for_frame(i, n), f))
                .collect();
            let static_doc = build_baked_static_svg(&normalized, static_hint, supports_color, &h);
            (Some(h), static_doc, stamped)
        } else {
            (None, lower_source, Vec::new())
        }
    } else {
        (None, lower_source, Vec::new())
    };

    flags.insert(AssetFlags::BAKED_COLOR_SLOTS);
    if supports_color {
        static_svg = svg::bake_color_slots(&static_svg);
        for (_, frame_svg) in &mut anim_frames {
            *frame_svg = svg::bake_color_slots(frame_svg);
        }
    }

    if static_svg.len() > MAX_STRING_BYTES
        || anim_frames.len() > MAX_FRAMES
        || anim_frames.iter().any(|(_, s)| s.len() > MAX_STRING_BYTES)
    {
        return Err(CompileError::PayloadTooLarge);
    }

    Ok(CompiledAsset {
        flags,
        view_box,
        width,
        height,
        anim,
        payload: IrPayload::BakedFrames {
            static_svg,
            anim_frames,
        },
    })
}

/// Compiles raw SVG markup directly into deterministic `VA01` binary bytes.
pub fn compile_svg_to_bytes(raw_svg: &str, opts: CompileOptions) -> Result<Vec<u8>, CompileError> {
    Ok(compile_svg(raw_svg, opts)?.encode())
}

fn compile_no_derivatives(
    raw_svg: &str,
    static_hint: Option<&str>,
) -> Result<CompiledAsset, CompileError> {
    let doc = parse_xml_doc(raw_svg).map_err(|e| CompileError::XmlParse(e.to_string()))?;
    let root = doc.root_element();
    if root.tag_name().name() != "svg" {
        return Err(CompileError::InvalidRoot);
    }
    let (view_box, width, height) = extract_root_geometry(root);
    let mut flags = AssetFlags::default();
    flags.insert(AssetFlags::NO_DERIVATIVES);
    if svg::is_white_only_svg(raw_svg) {
        flags.insert(AssetFlags::WHITE_ONLY);
    }
    if svg::needs_raster_supersample(raw_svg) {
        flags.insert(AssetFlags::NEEDS_RASTER);
    }
    let (anim, anim_frames) =
        if let Some((h, frames)) = svg_anim::inspect_full_anim_header_and_frames(raw_svg, static_hint)
        {
            flags.insert(AssetFlags::ANIMATED);
            if h.spec.loops() {
                flags.insert(AssetFlags::LOOPS);
            }
            let n = frames.len();
            let stamped: Vec<(u32, String)> = frames
                .into_iter()
                .enumerate()
                .map(|(i, f)| (h.sample_time_ms_for_frame(i, n), f))
                .collect();
            (Some(h), stamped)
        } else {
        (None, Vec::new())
    };
    if raw_svg.len() > MAX_STRING_BYTES
        || anim_frames.len() > MAX_FRAMES
        || anim_frames.iter().any(|(_, s)| s.len() > MAX_STRING_BYTES)
    {
        return Err(CompileError::PayloadTooLarge);
    }
    Ok(CompiledAsset {
        flags,
        view_box,
        width,
        height,
        anim,
        payload: IrPayload::BakedFrames {
            static_svg: raw_svg.to_owned(),
            anim_frames,
        },
    })
}

fn build_baked_static_svg(
    raw_svg: &str,
    static_hint: Option<&str>,
    supports_color: bool,
    header: &IrAnimHeader,
) -> String {
    if let Some(mid) = svg_anim::sample_static_pose(raw_svg, None) {
        return mid;
    }
    if let Some(hint) = static_hint {
        let resolved = svg::resolve_css_var_fallbacks(hint);
        let with_xmlns = svg::ensure_svg_xmlns(resolved.as_ref());
        let boxed = svg::ensure_view_box(with_xmlns.as_ref());
        let normalized = if supports_color && !svg::has_current_color(&boxed) {
            svg::normalize_monochrome(&boxed).unwrap_or(boxed)
        } else {
            boxed
        };
        return svg_anim::resolve_path_length_dashes(&normalized).into_owned();
    }
    match header.rest_anchor {
        vecanim_ir::RestAnchor::End => {
            let dur = (header.spec.duration_ms() / 1000.0).max(0.05);
            svg_anim::sample_svg_at(raw_svg, dur, None)
        }
        vecanim_ir::RestAnchor::LoopPhase(phase) => {
            let dur = (header.spec.duration_ms() / 1000.0).max(0.05);
            let offset_secs = header.loop_steady_offset_ms as f32 / 1000.0;
            svg_anim::sample_svg_at(raw_svg, offset_secs + phase * dur, None)
        }
        vecanim_ir::RestAnchor::Start => svg_anim::sample_svg_at(raw_svg, 0.0, None),
    }
}

fn extract_root_geometry(root: Node<'_, '_>) -> ([f32; 4], Option<f32>, Option<f32>) {
    let w = root.attribute("width").and_then(parse_length_user_units);
    let h = root.attribute("height").and_then(parse_length_user_units);
    let vb = root
        .attribute("viewBox")
        .and_then(|s| ViewBox::from_str(s.trim()).ok())
        .filter(|v| v.w > 0.0 && v.h > 0.0 && v.x.is_finite() && v.y.is_finite())
        .map(|v| [v.x as f32, v.y as f32, v.w as f32, v.h as f32])
        .unwrap_or_else(|| [0.0, 0.0, w.unwrap_or(24.0), h.unwrap_or(24.0)]);
    (vb, w, h)
}

fn is_css_style_element(node: Node<'_, '_>) -> bool {
    if node.tag_name().name() != "style"
        || !matches!(
            node.tag_name().namespace(),
            None | Some("http://www.w3.org/2000/svg")
        )
    {
        return false;
    }
    match node.attribute("type").map(str::trim) {
        None | Some("") => true,
        Some(ty) => ty
            .split(';')
            .next()
            .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/css")),
    }
}

fn has_any_stroked_element(doc: &Document<'_>) -> bool {
    for n in doc.descendants().filter(|n| n.is_element()) {
        if n.attribute("stroke")
            .is_some_and(|s| !s.trim().eq_ignore_ascii_case("none"))
            || n.attribute("stroke-width").is_some()
        {
            return true;
        }
        if let Some(st) = n.attribute("style") {
            for decl in parse_css_decls(st) {
                if (decl.name == "stroke" && !decl.value.trim().eq_ignore_ascii_case("none"))
                    || decl.name == "stroke-width"
                {
                    return true;
                }
            }
        }
        if is_css_style_element(n) {
            let mut css = String::new();
            for ch in n.children() {
                if ch.is_text()
                    && let Some(t) = ch.text()
                {
                    css.push_str(t);
                }
            }
            if css_items_have_stroke(&parse_stylesheet_items(&css), 0) {
                return true;
            }
        }
    }
    false
}

fn css_items_have_stroke(items: &[CssSheetItem<'_>], depth: usize) -> bool {
    if depth > 16 {
        return false;
    }
    for item in items {
        match item {
            CssSheetItem::QualifiedRule { body, .. } => {
                for decl in parse_css_decls(body) {
                    if (decl.name == "stroke" && !decl.value.trim().eq_ignore_ascii_case("none"))
                        || decl.name == "stroke-width"
                    {
                        return true;
                    }
                }
            }
            CssSheetItem::AtRule {
                name,
                prelude,
                block: Some(body),
            } => {
                let allow = if name.eq_ignore_ascii_case("media") {
                    is_unconditional_media_prelude(prelude)
                } else {
                    name.eq_ignore_ascii_case("layer") || name.eq_ignore_ascii_case("supports")
                };
                if allow && css_items_have_stroke(&parse_stylesheet_items(body), depth + 1) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// Parses a CSS/SVG solid colour string (including `currentColor`) into [`IrColor`].
pub(crate) fn parse_ir_solid_color(raw: &str) -> Option<IrColor> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("currentColor") {
        return Some(IrColor::CurrentColor);
    }
    if trimmed.eq_ignore_ascii_case("transparent") {
        return Some(IrColor::rgba(0, 0, 0, 0));
    }
    let c = svgtypes::Color::from_str(trimmed).ok()?;
    Some(IrColor::rgba(c.red, c.green, c.blue, c.alpha))
}

/// Converts an SVG elliptical arc from `(from_x, from_y)` to `(to_x, to_y)` into cubic
/// Bézier commands using deterministic `libm` math (matching `kurbo`'s W3C F.6.5/F.6.6
/// lowering without depending on OS `libm`).
#[allow(clippy::too_many_arguments)]
fn push_deterministic_arc_cubics(
    cmds: &mut Vec<IrPathCmd>,
    from_x: f64,
    from_y: f64,
    rx: f64,
    ry: f64,
    x_axis_rotation_deg: f64,
    large_arc: bool,
    sweep: bool,
    to_x: f64,
    to_y: f64,
) -> (f64, f64) {
    use std::f64::consts::{FRAC_PI_2, PI};

    let mut rx = rx.abs();
    let mut ry = ry.abs();
    if rx <= 1e-5 || ry <= 1e-5 || (from_x == to_x && from_y == to_y) {
        cmds.push(IrPathCmd::LineTo(to_x as f32, to_y as f32));
        return (to_x, to_y);
    }

    let xr = x_axis_rotation_deg.to_radians() % (2.0 * PI);
    let (sin_phi, cos_phi) = xr.d_sin_cos();
    let hd_x = (from_x - to_x) * 0.5;
    let hd_y = (from_y - to_y) * 0.5;
    let hs_x = (from_x + to_x) * 0.5;
    let hs_y = (from_y + to_y) * 0.5;

    let px = cos_phi * hd_x + sin_phi * hd_y;
    let py = -sin_phi * hd_x + cos_phi * hd_y;

    let rf = px * px / (rx * rx) + py * py / (ry * ry);
    if rf > 1.0 {
        let scale = rf.sqrt();
        rx *= scale;
        ry *= scale;
    }

    let rxry = rx * ry;
    let rxpy = rx * py;
    let rypx = ry * px;
    let sum_of_sq = rxpy * rxpy + rypx * rypx;
    if sum_of_sq == 0.0 {
        cmds.push(IrPathCmd::LineTo(to_x as f32, to_y as f32));
        return (to_x, to_y);
    }

    let sign_coe = if large_arc == sweep { -1.0 } else { 1.0 };
    let coe = sign_coe * ((rxry * rxry - sum_of_sq) / sum_of_sq).abs().sqrt();
    let tcx = coe * rxpy / ry;
    let tcy = -coe * rypx / rx;

    let cx = cos_phi * tcx - sin_phi * tcy + hs_x;
    let cy = sin_phi * tcx + cos_phi * tcy + hs_y;

    let start_angle = ((py - tcy) / ry).d_atan2((px - tcx) / rx);
    let end_angle = ((-py - tcy) / ry).d_atan2((-px - tcx) / rx);
    let mut sweep_angle = (end_angle - start_angle) % (2.0 * PI);
    if sweep && sweep_angle < 0.0 {
        sweep_angle += 2.0 * PI;
    } else if !sweep && sweep_angle > 0.0 {
        sweep_angle -= 2.0 * PI;
    }

    let scaled_err = rx.max(ry) / 0.1;
    let n_err = (1.1163 * scaled_err).d_powf(1.0 / 6.0).max(3.999_999);
    let n_f = (n_err * sweep_angle.abs() * (1.0 / (2.0 * PI))).ceil().max(1.0);
    let n = n_f as usize;
    let angle_step = sweep_angle / n_f;
    let arm_len = (4.0 / 3.0) * (0.25 * angle_step).abs().d_tan() * sweep_angle.signum();

    let sample = |ang: f64| -> (f64, f64) {
        let (sa, ca) = ang.d_sin_cos();
        let u = rx * ca;
        let v = ry * sa;
        (u * cos_phi - v * sin_phi, u * sin_phi + v * cos_phi)
    };

    let mut angle0 = start_angle;
    let mut p0 = sample(angle0);
    let mut last = (from_x, from_y);
    for _ in 0..n {
        let angle1 = angle0 + angle_step;
        let t0 = sample(angle0 + FRAC_PI_2);
        let p1 = (p0.0 + arm_len * t0.0, p0.1 + arm_len * t0.1);
        let p3 = sample(angle1);
        let t1 = sample(angle1 + FRAC_PI_2);
        let p2 = (p3.0 - arm_len * t1.0, p3.1 - arm_len * t1.1);
        let ex = cx + p3.0;
        let ey = cy + p3.1;
        cmds.push(IrPathCmd::CubicTo(
            (cx + p1.0) as f32,
            (cy + p1.1) as f32,
            (cx + p2.0) as f32,
            (cy + p2.1) as f32,
            ex as f32,
            ey as f32,
        ));
        angle0 = angle1;
        p0 = p3;
        last = (ex, ey);
    }
    last
}

/// Parses an SVG `d` attribute into flattened [`IrPathCmd`] commands (arcs lowered to cubics).
pub(crate) fn parse_ir_path_cmds(d: &str) -> Option<Vec<IrPathCmd>> {
    let mut cmds = Vec::new();
    let mut prev_mx = 0.0_f64;
    let mut prev_my = 0.0_f64;
    let mut prev_tx = 0.0_f64;
    let mut prev_ty = 0.0_f64;
    let mut prev_x = 0.0_f64;
    let mut prev_y = 0.0_f64;
    let mut prev_seg = PathSegment::MoveTo {
        abs: true,
        x: 0.0,
        y: 0.0,
    };
    let mut prev_was_close = false;

    for seg in PathParser::from(d) {
        let seg = seg.ok()?;
        if prev_was_close && !matches!(seg, PathSegment::MoveTo { .. } | PathSegment::ClosePath { .. })
        {
            cmds.push(IrPathCmd::MoveTo(prev_mx as f32, prev_my as f32));
            prev_x = prev_mx;
            prev_y = prev_my;
            prev_was_close = false;
        }

        match seg {
            PathSegment::MoveTo { abs, mut x, mut y } => {
                if !abs {
                    if prev_was_close {
                        x += prev_mx;
                        y += prev_my;
                    } else {
                        x += prev_x;
                        y += prev_y;
                    }
                }
                cmds.push(IrPathCmd::MoveTo(x as f32, y as f32));
                prev_x = x;
                prev_y = y;
                prev_mx = x;
                prev_my = y;
                prev_was_close = false;
                prev_seg = seg;
            }
            PathSegment::LineTo { abs, mut x, mut y } => {
                if !abs {
                    x += prev_x;
                    y += prev_y;
                }
                cmds.push(IrPathCmd::LineTo(x as f32, y as f32));
                prev_x = x;
                prev_y = y;
                prev_was_close = false;
                prev_seg = seg;
            }
            PathSegment::HorizontalLineTo { abs, mut x } => {
                if !abs {
                    x += prev_x;
                }
                cmds.push(IrPathCmd::LineTo(x as f32, prev_y as f32));
                prev_x = x;
                prev_was_close = false;
                prev_seg = seg;
            }
            PathSegment::VerticalLineTo { abs, mut y } => {
                if !abs {
                    y += prev_y;
                }
                cmds.push(IrPathCmd::LineTo(prev_x as f32, y as f32));
                prev_y = y;
                prev_was_close = false;
                prev_seg = seg;
            }
            PathSegment::CurveTo {
                abs,
                mut x1,
                mut y1,
                mut x2,
                mut y2,
                mut x,
                mut y,
            } => {
                if !abs {
                    x1 += prev_x;
                    y1 += prev_y;
                    x2 += prev_x;
                    y2 += prev_y;
                    x += prev_x;
                    y += prev_y;
                }
                cmds.push(IrPathCmd::CubicTo(
                    x1 as f32, y1 as f32, x2 as f32, y2 as f32, x as f32, y as f32,
                ));
                prev_x = x;
                prev_y = y;
                prev_was_close = false;
                prev_seg = PathSegment::CurveTo {
                    abs: true,
                    x1,
                    y1,
                    x2,
                    y2,
                    x,
                    y,
                };
            }
            PathSegment::SmoothCurveTo {
                abs,
                mut x2,
                mut y2,
                mut x,
                mut y,
            } => {
                let (x1, y1) = match prev_seg {
                    PathSegment::CurveTo { x2, y2, x, y, .. }
                    | PathSegment::SmoothCurveTo { x2, y2, x, y, .. } => {
                        (x * 2.0 - x2, y * 2.0 - y2)
                    }
                    _ => (prev_x, prev_y),
                };
                if !abs {
                    x2 += prev_x;
                    y2 += prev_y;
                    x += prev_x;
                    y += prev_y;
                }
                cmds.push(IrPathCmd::CubicTo(
                    x1 as f32, y1 as f32, x2 as f32, y2 as f32, x as f32, y as f32,
                ));
                prev_x = x;
                prev_y = y;
                prev_was_close = false;
                prev_seg = PathSegment::SmoothCurveTo {
                    abs: true,
                    x2,
                    y2,
                    x,
                    y,
                };
            }
            PathSegment::Quadratic {
                abs,
                mut x1,
                mut y1,
                mut x,
                mut y,
            } => {
                if !abs {
                    x1 += prev_x;
                    y1 += prev_y;
                    x += prev_x;
                    y += prev_y;
                }
                cmds.push(IrPathCmd::QuadTo(x1 as f32, y1 as f32, x as f32, y as f32));
                prev_x = x;
                prev_y = y;
                prev_was_close = false;
                prev_seg = PathSegment::Quadratic {
                    abs: true,
                    x1,
                    y1,
                    x,
                    y,
                };
            }
            PathSegment::SmoothQuadratic { abs, mut x, mut y } => {
                let (x1, y1) = match prev_seg {
                    PathSegment::Quadratic { x1, y1, x, y, .. } => (x * 2.0 - x1, y * 2.0 - y1),
                    PathSegment::SmoothQuadratic { x, y, .. } => {
                        (x * 2.0 - prev_tx, y * 2.0 - prev_ty)
                    }
                    _ => (prev_x, prev_y),
                };
                prev_tx = x1;
                prev_ty = y1;
                if !abs {
                    x += prev_x;
                    y += prev_y;
                }
                cmds.push(IrPathCmd::QuadTo(x1 as f32, y1 as f32, x as f32, y as f32));
                prev_x = x;
                prev_y = y;
                prev_was_close = false;
                prev_seg = PathSegment::SmoothQuadratic { abs: true, x, y };
            }
            PathSegment::EllipticalArc {
                abs,
                rx,
                ry,
                x_axis_rotation,
                large_arc,
                sweep,
                mut x,
                mut y,
            } => {
                if !abs {
                    x += prev_x;
                    y += prev_y;
                }
                let (ex, ey) = push_deterministic_arc_cubics(
                    &mut cmds,
                    prev_x,
                    prev_y,
                    rx,
                    ry,
                    x_axis_rotation,
                    large_arc,
                    sweep,
                    x,
                    y,
                );
                prev_x = ex;
                prev_y = ey;
                prev_was_close = false;
                prev_seg = seg;
            }
            PathSegment::ClosePath { .. } => {
                if !prev_was_close {
                    cmds.push(IrPathCmd::Close);
                }
                prev_x = prev_mx;
                prev_y = prev_my;
                prev_was_close = true;
                prev_seg = seg;
            }
        }
    }
    Some(cmds)
}

// ---------------------------------------------------------------------------
// Static CSS cascade for vector lowering
// ---------------------------------------------------------------------------

struct StaticCssRule {
    selectors: Vec<String>,
    namespaces: Option<CssNamespaces>,
    decls: Vec<(String, String, bool)>,
}

fn collect_static_css_rules(doc: &Document<'_>) -> Option<Vec<StaticCssRule>> {
    let mut rules = Vec::new();
    for node in doc.descendants().filter(|n| n.is_element() && is_css_style_element(*n)) {
        if let Some(media) = node.attribute("media") {
            let m = media.trim();
            if !is_unconditional_media_prelude(m) {
                if m.eq_ignore_ascii_case("not all")
                    || m.eq_ignore_ascii_case("print")
                    || m.eq_ignore_ascii_case("speech")
                {
                    continue;
                }
                return None;
            }
        }
        let mut text = String::new();
        for child in node.children() {
            if child.is_text()
                && let Some(t) = child.text()
            {
                text.push_str(t);
            }
        }
        let mut ns = CssNamespaces::default();
        collect_css_items_recursive(&text, &mut ns, &mut rules, 0)?;
    }
    Some(rules)
}

const MAX_CSS_NESTING_DEPTH: usize = 64;

fn collect_css_items_recursive(
    css: &str,
    ns: &mut CssNamespaces,
    out: &mut Vec<StaticCssRule>,
    depth: usize,
) -> Option<()> {
    if depth >= MAX_CSS_NESTING_DEPTH {
        return None;
    }
    for item in parse_stylesheet_items(css) {
        match item {
            CssSheetItem::AtRule {
                name,
                prelude,
                block,
            } => {
                if let Some((prefix, uri)) = parse_namespace_rule(&name, prelude) {
                    if let Some(p) = prefix {
                        ns.prefixes.insert(p, uri);
                    } else {
                        ns.default_ns = Some(uri);
                    }
                    continue;
                }
                if name.eq_ignore_ascii_case("supports")
                    || name.eq_ignore_ascii_case("layer")
                    || name.eq_ignore_ascii_case("scope")
                    || name.eq_ignore_ascii_case("container")
                    || name.eq_ignore_ascii_case("document")
                {
                    return None;
                }
                if is_grouping_at_rule(&name) {
                    if name.eq_ignore_ascii_case("media") && !is_unconditional_media_prelude(prelude)
                    {
                        continue;
                    }
                    if let Some(inner) = block {
                        collect_css_items_recursive(inner, ns, out, depth + 1)?;
                    }
                }
            }
            CssSheetItem::QualifiedRule { prelude, body } => {
                let has_ns = ns.default_ns.is_some() || !ns.prefixes.is_empty();
                let ns_ref = has_ns.then_some(&*ns);
                // Per CSS Selectors Level 3/4, an invalid selector anywhere in a standard
                // comma-separated selector list invalidates the entire rule.
                if crate::css::selector_has_unsupported_syntax_ns(prelude, ns_ref) {
                    continue;
                }
                let selectors: Vec<String> = split_css_selector_list(prelude)
                    .into_iter()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect();
                let decls: Vec<(String, String, bool)> = parse_css_decls(body)
                    .into_iter()
                    .map(|d| (d.name, d.value.trim().to_owned(), d.important))
                    .collect();
                if !selectors.is_empty() && !decls.is_empty() {
                    out.push(StaticCssRule {
                        selectors,
                        namespaces: has_ns.then(|| ns.clone()),
                        decls,
                    });
                }
            }
        }
    }
    Some(())
}

fn resolve_element_props(
    node: Node<'_, '_>,
    rules: &[StaticCssRule],
) -> HashMap<String, String> {
    resolve_element_props_in_shadow(node, rules, None)
}

fn resolve_element_props_in_shadow(
    node: Node<'_, '_>,
    rules: &[StaticCssRule],
    shadow_root: Option<NodeId>,
) -> HashMap<String, String> {
    let mut props: HashMap<String, String> = HashMap::new();

    // 1. Presentation attributes (lowest precedence).
    const PRES_ATTRS: &[&str] = &[
        "color",
        "font-size",
        "fill",
        "fill-opacity",
        "fill-rule",
        "clip-rule",
        "stroke",
        "stroke-opacity",
        "stroke-width",
        "stroke-linecap",
        "stroke-linejoin",
        "stroke-miterlimit",
        "stroke-dasharray",
        "stroke-dashoffset",
        "paint-order",
        "opacity",
        "display",
        "visibility",
        "clip-path",
        "mask",
        "mask-type",
        "color-interpolation",
        "filter",
        "mix-blend-mode",
        "vector-effect",
        "stop-color",
        "stop-opacity",
        "transform",
        "transform-origin",
        "transform-box",
        "overflow",
        "marker",
        "marker-start",
        "marker-mid",
        "marker-end",
    ];
    for &attr in PRES_ATTRS {
        if let Some(val) = node.attribute(attr) {
            props.insert(attr.to_owned(), val.trim().to_owned());
        }
    }

    // 2. Matching stylesheet rules sorted by (specificity, rule_order).
    let mut matched: Vec<((u16, u16, u16), usize, &StaticCssRule)> = Vec::new();
    for (idx, rule) in rules.iter().enumerate() {
        let best = rule
            .selectors
            .iter()
            .filter_map(|sel| {
                crate::css::selector_specificity_if_matches_in_shadow_ns(
                    sel,
                    node,
                    shadow_root,
                    rule.namespaces.as_ref(),
                )
            })
            .max();
        if let Some(spec) = best {
            matched.push((spec, idx, rule));
        }
    }
    matched.sort_by_key(|&(spec, idx, _)| (spec, idx));

    let inline_decls: Vec<(String, String, bool)> = node
        .attribute("style")
        .map(|s| {
            parse_css_decls(s)
                .into_iter()
                .map(|d| (d.name, d.value.trim().to_owned(), d.important))
                .collect()
        })
        .unwrap_or_default();

    // Normal declarations: stylesheet -> inline.
    const ALL_INHERITED_PROPS: &[&str] = &[
        "color",
        "font-size",
        "fill",
        "fill-opacity",
        "fill-rule",
        "clip-rule",
        "stroke",
        "stroke-opacity",
        "stroke-width",
        "stroke-linecap",
        "stroke-linejoin",
        "stroke-miterlimit",
        "stroke-dasharray",
        "stroke-dashoffset",
        "paint-order",
        "visibility",
        "color-interpolation",
    ];
    const ALL_GEOM_PROPS: &[&str] = &["x", "y", "width", "height", "cx", "cy", "r", "rx", "ry", "d"];
    let insert_valid = |props: &mut HashMap<String, String>, name: &str, val: &str| {
        if is_valid_css_decl_value(name, val) {
            if name == "all" {
                let t = val.trim();
                if t.eq_ignore_ascii_case("initial") {
                    props.retain(|k, _| k.starts_with("--"));
                    for &p in ALL_INHERITED_PROPS {
                        props.insert(p.to_owned(), "initial".to_owned());
                    }
                    for &p in ALL_GEOM_PROPS {
                        props.insert(p.to_owned(), "initial".to_owned());
                    }
                    return;
                }
                if t.eq_ignore_ascii_case("unset") {
                    props.retain(|k, _| k.starts_with("--"));
                    for &p in ALL_GEOM_PROPS {
                        props.insert(p.to_owned(), "initial".to_owned());
                    }
                    return;
                }
                props.insert("all".to_owned(), t.to_owned());
                return;
            }
            if name == "mask" {
                props.remove("mask-image");
                props.remove("-webkit-mask-image");
                props.remove("mask-mode");
                props.remove("-webkit-mask-mode");
            } else if (name == "mask-image" || name == "-webkit-mask-image")
                && val.trim().eq_ignore_ascii_case("none")
            {
                props.insert("mask".to_owned(), "none".to_owned());
            }
            props.insert(name.to_owned(), val.to_owned());
        }
    };
    for &(_, _, rule) in &matched {
        for (name, val, imp) in &rule.decls {
            if !*imp {
                insert_valid(&mut props, name, val);
            }
        }
    }
    for (name, val, imp) in &inline_decls {
        if !*imp {
            insert_valid(&mut props, name, val);
        }
    }
    // `!important` declarations: stylesheet -> inline.
    for &(_, _, rule) in &matched {
        for (name, val, imp) in &rule.decls {
            if *imp {
                insert_valid(&mut props, name, val);
            }
        }
    }
    for (name, val, imp) in &inline_decls {
        if *imp {
            insert_valid(&mut props, name, val);
        }
    }

    props
}

fn is_css_math_length(t: &str) -> bool {
    let lower = t.trim().to_ascii_lowercase();
    (lower.starts_with("calc(")
        || lower.starts_with("min(")
        || lower.starts_with("max(")
        || lower.starts_with("clamp("))
        && lower.ends_with(')')
}

fn is_valid_css_decl_value(name: &str, val: &str) -> bool {
    let t = val.trim();
    if t.is_empty() {
        return false;
    }
    if t.eq_ignore_ascii_case("inherit")
        || t.eq_ignore_ascii_case("initial")
        || t.eq_ignore_ascii_case("unset")
    {
        return true;
    }
    match name {
        "opacity" | "fill-opacity" | "stroke-opacity" | "stop-opacity" => parse_opacity(t).is_some(),
        "fill-rule" | "clip-rule" => {
            t.eq_ignore_ascii_case("evenodd") || t.eq_ignore_ascii_case("nonzero")
        }
        "visibility" => {
            t.eq_ignore_ascii_case("visible")
                || t.eq_ignore_ascii_case("hidden")
                || t.eq_ignore_ascii_case("collapse")
        }
        "display" => {
            t.eq_ignore_ascii_case("none")
                || t.eq_ignore_ascii_case("inline")
                || t.eq_ignore_ascii_case("block")
                || t.eq_ignore_ascii_case("list-item")
                || t.eq_ignore_ascii_case("run-in")
                || t.eq_ignore_ascii_case("compact")
                || t.eq_ignore_ascii_case("marker")
                || t.eq_ignore_ascii_case("table")
                || t.eq_ignore_ascii_case("inline-table")
                || t.eq_ignore_ascii_case("table-row-group")
                || t.eq_ignore_ascii_case("table-header-group")
                || t.eq_ignore_ascii_case("table-footer-group")
                || t.eq_ignore_ascii_case("table-row")
                || t.eq_ignore_ascii_case("table-column-group")
                || t.eq_ignore_ascii_case("table-column")
                || t.eq_ignore_ascii_case("table-cell")
                || t.eq_ignore_ascii_case("table-caption")
                || t.eq_ignore_ascii_case("inline-block")
                || t.eq_ignore_ascii_case("flex")
                || t.eq_ignore_ascii_case("inline-flex")
                || t.eq_ignore_ascii_case("grid")
                || t.eq_ignore_ascii_case("inline-grid")
                || t.eq_ignore_ascii_case("contents")
                || t.eq_ignore_ascii_case("initial")
                || t.eq_ignore_ascii_case("unset")
        }
        "stroke-linecap" => {
            t.eq_ignore_ascii_case("butt")
                || t.eq_ignore_ascii_case("round")
                || t.eq_ignore_ascii_case("square")
        }
        "stroke-linejoin" => {
            t.eq_ignore_ascii_case("miter")
                || t.eq_ignore_ascii_case("round")
                || t.eq_ignore_ascii_case("bevel")
        }
        "stroke-miterlimit" => t
            .parse::<f32>()
            .ok()
            .is_some_and(|v| v.is_finite() && v >= 1.0),
        "stroke-width" => {
            let is_math = is_css_math_length(t);
            eval_css_length_expr(t, 100.0, 16.0, 16.0, 0)
                .is_some_and(|(v, pct)| is_math || pct || v >= 0.0)
        }
        "width" | "height" | "rx" | "ry" | "r" => {
            if name != "r" && t.eq_ignore_ascii_case("auto") {
                true
            } else {
                let is_math = is_css_math_length(t);
                eval_css_length_expr(t, 100.0, 16.0, 16.0, 0)
                    .is_some_and(|(v, pct)| is_math || pct || v >= 0.0)
            }
        }
        "x" | "y" | "cx" | "cy" | "stroke-dashoffset" => {
            eval_css_length_expr(t, 100.0, 16.0, 16.0, 0).is_some()
        }
        "transform" => {
            t.eq_ignore_ascii_case("none")
                || parse_css_static_transform_syntax(t, true).is_some()
                || parse_svg_transform_list(t).is_ok()
        }
        _ => true,
    }
}

// ---------------------------------------------------------------------------
// Inherited SVG presentation state & temporary tree before arena flattening
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct InheritedStyle {
    color: IrColor,
    fill: IrPaint,
    fill_is_current_color: bool,
    fill_opacity: f32,
    fill_rule_evenodd: bool,
    stroke: IrPaint,
    stroke_is_current_color: bool,
    stroke_opacity: f32,
    stroke_width: f32,
    stroke_linecap: IrLineCap,
    stroke_linejoin: IrLineJoin,
    stroke_miterlimit: f32,
    stroke_dasharray: Vec<f32>,
    stroke_dashoffset: f32,
    paint_order_stroke_first: bool,
    visible: bool,
    parent_opacity: f32,
    font_size: f32,
}

impl Default for InheritedStyle {
    fn default() -> Self {
        Self {
            color: IrColor::CurrentColor,
            fill: IrPaint::Solid(IrColor::rgba(0, 0, 0, 255)),
            fill_is_current_color: false,
            fill_opacity: 1.0,
            fill_rule_evenodd: false,
            stroke: IrPaint::None,
            stroke_is_current_color: false,
            stroke_opacity: 1.0,
            stroke_width: 1.0,
            stroke_linecap: IrLineCap::Butt,
            stroke_linejoin: IrLineJoin::Miter,
            stroke_miterlimit: 4.0,
            stroke_dasharray: Vec::new(),
            stroke_dashoffset: 0.0,
            paint_order_stroke_first: false,
            visible: true,
            parent_opacity: 1.0,
            font_size: 16.0,
        }
    }
}

enum TempNode {
    Group {
        source_id: Option<NodeId>,
        transform: [f32; 6],
        opacity: f32,
        visible: bool,
        clip_id: Option<u16>,
        mask_id: Option<u16>,
        children: Vec<TempNode>,
    },
    Shape {
        source_id: Option<NodeId>,
        shape: IrShape,
    },
}

struct TempMask {
    alpha_mask: bool,
    mask_units_user_space: bool,
    content_units_user_space: bool,
    bounds: Option<[f32; 4]>,
    children: Vec<TempNode>,
}

struct LowerCtx<'a> {
    css_rules: Vec<StaticCssRule>,
    by_id: HashMap<&'a str, Node<'a, 'a>>,
    view_box: [f32; 4],
    gradients: Vec<IrGradient>,
    gradient_ids: HashMap<(String, [u32; 4]), u16>,
    clip_paths: Vec<IrClipPath>,
    clip_ids: HashMap<(String, [u32; 4]), u16>,
    masks: Vec<TempMask>,
    mask_ids: HashMap<(String, Option<bool>, [u32; 4]), u16>,
    mask_building: HashSet<String>,
    use_stack: Vec<NodeId>,
    has_stroke: bool,
    animated_node_ids: HashSet<NodeId>,
    /// Static `(visibility_hidden, display_none)` flags per element for animation conflict checks.
    node_vis_flags: HashMap<NodeId, (bool, bool)>,
    /// True whenever any actually-lowered element, paint, or mask resolved a viewBox-relative `%` length.
    uses_viewbox_pct: bool,
    /// Computed `font-size` in user units for the element currently being lowered (used by `em`/`ex`).
    current_font_size: f32,
    /// Computed `font-size` of the root `<svg>` element (used by `rem`).
    root_font_size: f32,
}

impl<'a> LowerCtx<'a> {
    fn resolve_paint_with_cc(&mut self, raw: &str, current_color: IrColor) -> Option<(IrPaint, bool)> {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("none") {
            return Some((IrPaint::None, false));
        }
        if trimmed.eq_ignore_ascii_case("transparent") {
            return Some((IrPaint::Solid(IrColor::rgba(0, 0, 0, 0)), false));
        }
        if trimmed.eq_ignore_ascii_case("currentColor") {
            return Some((IrPaint::Solid(current_color), true));
        }
        let paint = Paint::from_str(trimmed).ok()?;
        match paint {
            Paint::None => Some((IrPaint::None, false)),
            Paint::CurrentColor => Some((IrPaint::Solid(current_color), true)),
            Paint::Color(c) => Some((IrPaint::Solid(IrColor::rgba(c.red, c.green, c.blue, c.alpha)), false)),
            Paint::FuncIRI(id, fallback) => {
                if let Some(grad_idx) = self.ensure_gradient(id) {
                    if !self.gradients[grad_idx as usize].stops.is_empty() {
                        Some((IrPaint::Gradient(grad_idx), false))
                    } else {
                        match fallback {
                            Some(PaintFallback::None) => Some((IrPaint::None, false)),
                            Some(PaintFallback::CurrentColor) => {
                                Some((IrPaint::Solid(current_color), true))
                            }
                            Some(PaintFallback::Color(c)) => Some((
                                IrPaint::Solid(IrColor::rgba(c.red, c.green, c.blue, c.alpha)),
                                false,
                            )),
                            None => Some((IrPaint::None, false)),
                        }
                    }
                } else if let Some(target) = self.by_id.get(id)
                    && matches!(
                        target.tag_name().name(),
                        "pattern" | "linearGradient" | "radialGradient"
                    )
                {
                    None
                } else {
                    match fallback {
                        Some(PaintFallback::None) => Some((IrPaint::None, false)),
                        Some(PaintFallback::CurrentColor) => Some((IrPaint::Solid(current_color), true)),
                        Some(PaintFallback::Color(c)) => Some((
                            IrPaint::Solid(IrColor::rgba(c.red, c.green, c.blue, c.alpha)),
                            false,
                        )),
                        None => None,
                    }
                }
            }
            Paint::Inherit | Paint::ContextFill | Paint::ContextStroke => None,
        }
    }

    fn inherited_color_for_node(&self, node: Node<'a, 'a>) -> IrColor {
        let mut ancestors: Vec<Node<'a, 'a>> = node.ancestors().filter(|n| n.is_element()).collect();
        ancestors.reverse();
        let mut cur = IrColor::CurrentColor;
        for anc in ancestors {
            let props = resolve_element_props(anc, &self.css_rules);
            if let Some(c) = props.get("color")
                && !c.eq_ignore_ascii_case("inherit")
                && !c.eq_ignore_ascii_case("unset")
            {
                if c.eq_ignore_ascii_case("initial") {
                    cur = IrColor::rgba(0, 0, 0, 255);
                } else if let Some(resolved) = resolve_color_prop(c, cur) {
                    cur = resolved;
                }
            }
        }
        cur
    }

    fn ensure_gradient(&mut self, id: &str) -> Option<u16> {
        let vb_bits = [
            self.view_box[0].to_bits(),
            self.view_box[1].to_bits(),
            self.view_box[2].to_bits(),
            self.view_box[3].to_bits(),
        ];
        let cache_key = (id.to_owned(), vb_bits);
        if let Some(&idx) = self.gradient_ids.get(&cache_key) {
            return Some(idx);
        }
        let node = *self.by_id.get(id)?;
        let tag = node.tag_name().name();
        if tag != "linearGradient" && tag != "radialGradient" {
            return None;
        }
        // Build inheritance chain (child -> parent -> ...), max depth 16.
        // If the chain exceeds 16 links without terminating or cycling, fall back cleanly.
        let mut chain = Vec::new();
        let mut seen = HashSet::new();
        let mut cur = node;
        let mut terminated = false;
        for _ in 0..16 {
            if !seen.insert(cur.id()) {
                terminated = true;
                break;
            }
            chain.push(cur);
            let href = attr_href(cur);
            let Some(href_id) = href.and_then(|h| h.trim().strip_prefix('#')) else {
                terminated = true;
                break;
            };
            let Some(&parent) = self.by_id.get(href_id) else {
                terminated = true;
                break;
            };
            if parent.tag_name().name() != "linearGradient"
                && parent.tag_name().name() != "radialGradient"
            {
                terminated = true;
                break;
            }
            cur = parent;
        }
        if !terminated {
            return None;
        }

        // Check if any gradient or stop in the chain has SMIL/CSS animations (not representable in IrTrack).
        for &gnode in &chain {
            if self.animated_node_ids.contains(&gnode.id()) {
                return None;
            }
            for child in gnode.children().filter(|c| c.is_element()) {
                if self.animated_node_ids.contains(&child.id()) {
                    return None;
                }
            }
        }

        let find_attr = |name: &str| -> Option<&'a str> {
            chain.iter().find_map(|n| n.attribute(name))
        };
        let find_geom_attr = |name: &str| -> Option<&'a str> {
            chain
                .iter()
                .filter(|n| n.tag_name().name() == tag)
                .find_map(|n| n.attribute(name))
        };

        // `IrGradient` interpolates stops in sRGB; fall back to `BakedFrames` when `linearRGB`
        // is active on the gradient or inherited from its ancestors / template chain.
        let mut color_interp_linear = false;
        let mut anc_ci: Vec<Node<'a, 'a>> = node.ancestors().filter(|n| n.is_element()).collect();
        anc_ci.reverse();
        let mut explicit_on_node = false;
        for anc in anc_ci {
            let p = resolve_element_props(anc, &self.css_rules);
            if let Some(ci) = p.get("color-interpolation") {
                if anc.id() == node.id() {
                    explicit_on_node = true;
                }
                if ci.eq_ignore_ascii_case("linearRGB") {
                    color_interp_linear = true;
                } else if ci.eq_ignore_ascii_case("sRGB")
                    || ci.eq_ignore_ascii_case("auto")
                    || ci.eq_ignore_ascii_case("initial")
                {
                    color_interp_linear = false;
                }
            }
        }
        if !explicit_on_node {
            for &gnode in chain.iter().skip(1) {
                let p = resolve_element_props(gnode, &self.css_rules);
                if let Some(ci) = p.get("color-interpolation") {
                    if ci.eq_ignore_ascii_case("linearRGB") {
                        color_interp_linear = true;
                    } else if ci.eq_ignore_ascii_case("sRGB")
                        || ci.eq_ignore_ascii_case("auto")
                        || ci.eq_ignore_ascii_case("initial")
                    {
                        color_interp_linear = false;
                    }
                    break;
                }
            }
        }
        if color_interp_linear {
            return None;
        }

        let user_space_on_use = find_attr("gradientUnits")
            .is_some_and(|u| u.trim().eq_ignore_ascii_case("userSpaceOnUse"));
        let spread = match find_attr("spreadMethod").map(str::trim) {
            Some(s) if s.eq_ignore_ascii_case("reflect") => IrSpreadMethod::Reflect,
            Some(s) if s.eq_ignore_ascii_case("repeat") => IrSpreadMethod::Repeat,
            _ => IrSpreadMethod::Pad,
        };
        let grad_font_size = self.resolve_node_font_size(node);
        let grad_tf_source = chain.iter().find_map(|&n| {
            let gprops = resolve_element_props(n, &self.css_rules);
            if let Some(tf) = gprops.get("transform").cloned() {
                Some((tf, Some(gprops)))
            } else if let Some(raw) = n.attribute("gradientTransform") {
                // SVG XML `gradientTransform` only accepts `<transform-list>` (not CSS `"none"`);
                // an invalid attribute value is ignored so inheritance from `href` continues.
                if !raw.trim().eq_ignore_ascii_case("none")
                    && parse_svg_transform_list(raw.trim()).is_ok()
                {
                    Some((raw.to_owned(), None))
                } else {
                    None
                }
            } else {
                None
            }
        });
        let mut transform = match grad_tf_source.as_ref() {
            Some((raw, _)) => parse_transform_str(raw)?,
            None => IDENTITY_TRANSFORM,
        };
        if transform != IDENTITY_TRANSFORM
            && let Some((_, Some(ref gprops))) = grad_tf_source
        {
            if gprops
                .get("transform-box")
                .is_some_and(|tb| !tb.eq_ignore_ascii_case("view-box"))
            {
                return None;
            }
            if let Some(origin_raw) = gprops.get("transform-origin") {
                let orig_vb = if user_space_on_use {
                    self.view_box
                } else {
                    [0.0, 0.0, 1.0, 1.0]
                };
                let (ox, oy) = parse_viewbox_origin(origin_raw, orig_vb, grad_font_size)?;
                if ox != 0.0 || oy != 0.0 {
                    transform = mul_affine(
                        mul_affine([1.0, 0.0, 0.0, 1.0, ox, oy], transform),
                        [1.0, 0.0, 0.0, 1.0, -ox, -oy],
                    );
                }
            }
        }

        let vb_w = self.view_box[2];
        let vb_h = self.view_box[3];
        let mut grad_uses_vb_pct = false;
        let mut parse_coord =
            |attr: &str, default: f32, axis_span: f32, default_uses_vb: bool| -> Option<f32> {
                let Some(raw) = find_geom_attr(attr) else {
                    if user_space_on_use && default_uses_vb {
                        grad_uses_vb_pct = true;
                    }
                    return Some(default);
                };
                let len = Length::from_str(raw.trim()).ok()?;
                Some(if user_space_on_use {
                    if len.unit == LengthUnit::Percent {
                        grad_uses_vb_pct = true;
                    }
                    resolve_length_with_font(len, axis_span, grad_font_size)
                } else {
                    match len.unit {
                        LengthUnit::Percent => (len.number / 100.0) as f32,
                        _ => len.number as f32,
                    }
                })
            };

        let kind = if tag == "linearGradient" {
            let x1 = parse_coord("x1", 0.0, vb_w, false)?;
            let y1 = parse_coord("y1", 0.0, vb_h, false)?;
            let x2 = parse_coord("x2", if user_space_on_use { vb_w } else { 1.0 }, vb_w, true)?;
            let y2 = parse_coord("y2", 0.0, vb_h, false)?;
            IrGradientKind::Linear { x1, y1, x2, y2 }
        } else {
            let diag = (vb_w * vb_w + vb_h * vb_h).sqrt() * std::f32::consts::FRAC_1_SQRT_2;
            let default_cx = if user_space_on_use { 0.5 * vb_w } else { 0.5 };
            let default_cy = if user_space_on_use { 0.5 * vb_h } else { 0.5 };
            let default_r = if user_space_on_use { 0.5 * diag } else { 0.5 };
            let cx = parse_coord("cx", default_cx, vb_w, true)?;
            let cy = parse_coord("cy", default_cy, vb_h, true)?;
            let r = parse_coord("r", default_r, diag, true)?;
            let fx = parse_coord("fx", cx, vb_w, false)?;
            let fy = parse_coord("fy", cy, vb_h, false)?;
            if let Some(raw_fr) = find_geom_attr("fr") {
                let fr = parse_coord("fr", 0.0, diag, false)?;
                if fr > 1e-6 || raw_fr.trim().is_empty() {
                    return None;
                }
            }
            IrGradientKind::Radial { cx, cy, r, fx, fy }
        };
        if grad_uses_vb_pct {
            self.uses_viewbox_pct = true;
        }

        // Stops from the nearest gradient in the chain that defines SVG `<stop>` children.
        let is_svg_stop = |c: Node<'_, '_>| {
            c.is_element()
                && c.tag_name().name() == "stop"
                && matches!(
                    c.tag_name().namespace(),
                    None | Some("http://www.w3.org/2000/svg")
                )
        };
        let stop_owner = chain
            .iter()
            .copied()
            .find(|n| n.children().any(is_svg_stop));
        let mut stops = Vec::new();
        if let Some(owner) = stop_owner {
            // SVG 2 §14.2: stops inherited from a template gradient inherit `color` from the
            // referencing gradient (`chain[0]`), not the template's own DOM ancestors.
            let owner_color = self.inherited_color_for_node(chain[0]);
            let owner_props = resolve_element_props(owner, &self.css_rules);
            let owner_stop_color = owner_props
                .get("stop-color")
                .and_then(|c| resolve_color_prop(c, owner_color))
                .unwrap_or(IrColor::rgba(0, 0, 0, 255));
            let owner_stop_opacity = owner_props
                .get("stop-opacity")
                .and_then(|s| parse_opacity(s))
                .unwrap_or(1.0);
            let mut prev_offset = 0.0_f32;
            for child in owner.children().filter(|c| is_svg_stop(*c)) {
                let cprops = resolve_element_props(child, &self.css_rules);
                let stop_current = match cprops.get("color").map(|s| s.trim()) {
                    Some(c) if c.eq_ignore_ascii_case("initial") => IrColor::CurrentColor,
                    Some(c) if c.eq_ignore_ascii_case("inherit") || c.eq_ignore_ascii_case("unset") => {
                        owner_color
                    }
                    Some(c) => resolve_color_prop(c, owner_color).unwrap_or(owner_color),
                    None => owner_color,
                };
                let raw_offset = child.attribute("offset").unwrap_or("0").trim();
                let parsed_off = if let Some(pct) = raw_offset.strip_suffix('%') {
                    pct.trim().parse::<f32>().ok().map(|v| v / 100.0)
                } else {
                    raw_offset.parse::<f32>().ok()
                }
                .unwrap_or(0.0)
                .clamp(0.0, 1.0);
                let offset = parsed_off.max(prev_offset);
                prev_offset = offset;
                let color = match cprops.get("stop-color").map(|s| s.trim()) {
                    Some(c) if c.eq_ignore_ascii_case("inherit") => owner_stop_color,
                    Some(c) if c.eq_ignore_ascii_case("initial") || c.eq_ignore_ascii_case("unset") => {
                        IrColor::rgba(0, 0, 0, 255)
                    }
                    Some(c) => resolve_color_prop(c, stop_current)
                        .unwrap_or(IrColor::rgba(0, 0, 0, 255)),
                    None => IrColor::rgba(0, 0, 0, 255),
                };
                let opacity = match cprops.get("stop-opacity").map(|s| s.trim()) {
                    Some(s) if s.eq_ignore_ascii_case("inherit") => owner_stop_opacity,
                    Some(s) if s.eq_ignore_ascii_case("initial") || s.eq_ignore_ascii_case("unset") => 1.0,
                    Some(s) => parse_opacity(s).unwrap_or(1.0),
                    None => 1.0,
                };
                if stops.len() >= MAX_STOPS {
                    return None;
                }
                stops.push(IrGradientStop {
                    offset,
                    color,
                    opacity,
                });
            }
        }

        let idx = u16::try_from(self.gradients.len()).ok()?;
        self.gradients.push(IrGradient {
            kind,
            user_space_on_use,
            spread,
            transform,
            stops,
        });
        self.gradient_ids.insert(cache_key, idx);
        Some(idx)
    }

    fn ensure_clip_path(&mut self, id: &str) -> Option<u16> {
        let vb_bits = [
            self.view_box[0].to_bits(),
            self.view_box[1].to_bits(),
            self.view_box[2].to_bits(),
            self.view_box[3].to_bits(),
        ];
        let cache_key = (id.to_owned(), vb_bits);
        if let Some(&idx) = self.clip_ids.get(&cache_key) {
            return Some(idx);
        }
        let node = *self.by_id.get(id)?;
        if node.tag_name().name() != "clipPath" {
            return None;
        }
        if self.subtree_has_animation(node, 0) {
            return None;
        }
        let cp_props = resolve_element_props(node, &self.css_rules);
        if cp_props.get("clip-path").is_some_and(|v| !v.eq_ignore_ascii_case("none")) {
            return None;
        }
        let user_space_on_use = !node
            .attribute("clipPathUnits")
            .is_some_and(|u| u.trim().eq_ignore_ascii_case("objectBoundingBox"));
        let cp_font_size_init = self.resolve_node_font_size(node);
        let transform = parse_node_transform(node, &cp_props, self.view_box, cp_font_size_init)?;
        if origin_uses_viewbox(&cp_props) {
            self.uses_viewbox_pct = true;
        }
        // `clip-rule`, `visibility`, and `font-size` are inherited SVG properties; resolve across ancestor chain down to `<clipPath>`.
        let mut cp_evenodd = false;
        let mut cp_visible = true;
        let mut cp_font_size = 16.0f32;
        let ancestors: Vec<Node<'a, 'a>> = node.ancestors().filter(|n| n.is_element()).collect();
        for (idx, anc) in ancestors.into_iter().rev().enumerate() {
            let ap = resolve_element_props(anc, &self.css_rules);
            let rem_base = if idx == 0 { 16.0 } else { self.root_font_size };
            cp_font_size = resolve_font_size_step(cp_font_size, rem_base, &ap)?;
            if let Some(cr) = ap.get("clip-rule") {
                if cr.eq_ignore_ascii_case("evenodd") {
                    cp_evenodd = true;
                } else if cr.eq_ignore_ascii_case("nonzero") || cr.eq_ignore_ascii_case("initial") {
                    cp_evenodd = false;
                }
            }
            if let Some(vis) = ap.get("visibility") {
                if vis.eq_ignore_ascii_case("hidden") || vis.eq_ignore_ascii_case("collapse") {
                    cp_visible = false;
                } else if vis.eq_ignore_ascii_case("visible") || vis.eq_ignore_ascii_case("initial") {
                    cp_visible = true;
                }
            }
        }

        let prev_vb = self.view_box;
        let prev_fs = self.current_font_size;
        if !user_space_on_use {
            self.view_box = [0.0, 0.0, 1.0, 1.0];
        }
        let mut items = Vec::new();
        for child in node.children().filter(|c| c.is_element()) {
            let res = self.collect_clip_items(
                child,
                IDENTITY_TRANSFORM,
                cp_evenodd,
                cp_visible,
                cp_font_size,
                &mut items,
            );
            if res.is_none() || items.len() > MAX_CLIP_ITEMS {
                self.view_box = prev_vb;
                self.current_font_size = prev_fs;
                return None;
            }
        }
        self.view_box = prev_vb;
        self.current_font_size = prev_fs;

        let idx = u16::try_from(self.clip_paths.len()).ok()?;
        self.clip_paths.push(IrClipPath {
            user_space_on_use,
            transform,
            items,
        });
        self.clip_ids.insert(cache_key, idx);
        Some(idx)
    }

    fn collect_clip_items(
        &mut self,
        node: Node<'a, 'a>,
        parent_tf: [f32; 6],
        inherited_evenodd: bool,
        inherited_visible: bool,
        inherited_font_size: f32,
        out: &mut Vec<IrClipItem>,
    ) -> Option<()> {
        if !matches!(
            node.tag_name().namespace(),
            None | Some("http://www.w3.org/2000/svg")
        ) {
            return Some(());
        }
        let tag = node.tag_name().name();
        if matches!(tag, "title" | "desc" | "metadata" | "defs") {
            return Some(());
        }
        if node.attribute("requiredExtensions").is_some()
            || node
                .attribute("requiredFeatures")
                .is_some_and(|v| !required_features_supported(v))
            || node
                .attribute("systemLanguage")
                .is_some_and(|v| !system_language_matches_default(v))
        {
            return Some(());
        }
        let shadow_root = self.use_stack.last().copied();
        let props = resolve_element_props_in_shadow(node, &self.css_rules, shadow_root);
        if props.get("display").is_some_and(|v| v.eq_ignore_ascii_case("none")) {
            return Some(());
        }
        let visible = match props.get("visibility").map(String::as_str) {
            Some(v) if v.eq_ignore_ascii_case("hidden") || v.eq_ignore_ascii_case("collapse") => {
                false
            }
            Some(v) if v.eq_ignore_ascii_case("visible") || v.eq_ignore_ascii_case("initial") => {
                true
            }
            _ => inherited_visible,
        };
        if !visible {
            return Some(());
        }
        if props.get("clip-path").is_some_and(|v| {
            !v.eq_ignore_ascii_case("none")
                && !v.eq_ignore_ascii_case("initial")
                && !v.eq_ignore_ascii_case("unset")
        }) {
            return None;
        }
        let even_odd = match props.get("clip-rule").map(String::as_str) {
            Some(s) if s.eq_ignore_ascii_case("evenodd") => true,
            Some(s) if s.eq_ignore_ascii_case("nonzero") || s.eq_ignore_ascii_case("initial") => {
                false
            }
            _ => inherited_evenodd,
        };
        let eff_fs = resolve_font_size_step(inherited_font_size, self.root_font_size, &props)?;
        let prev_fs = self.current_font_size;
        self.current_font_size = eff_fs;
        let local_tf = match parse_node_transform(node, &props, self.view_box, eff_fs) {
            Some(tf) => tf,
            None => {
                self.current_font_size = prev_fs;
                return None;
            }
        };
        if origin_uses_viewbox(&props) {
            self.uses_viewbox_pct = true;
        }
        let tf = mul_affine(parent_tf, local_tf);

        if tag == "use" {
            let res = (|| {
                let href = attr_href(node)?;
                let id = href.trim().strip_prefix('#')?;
                let target = *self.by_id.get(id)?;
                if self.use_stack.contains(&target.id()) || self.use_stack.len() >= 16 {
                    return None;
                }
                let ux = self
                    .parse_geom_length_vb(node, &props, "x", self.view_box[2])?
                    .unwrap_or(0.0);
                let uy = self
                    .parse_geom_length_vb(node, &props, "y", self.view_box[3])?
                    .unwrap_or(0.0);
                let use_tf = if ux != 0.0 || uy != 0.0 {
                    mul_affine(tf, [1.0, 0.0, 0.0, 1.0, ux, uy])
                } else {
                    tf
                };
                self.use_stack.push(target.id());
                let inner = self.collect_clip_items(target, use_tf, even_odd, visible, eff_fs, out);
                self.use_stack.pop();
                inner
            })();
            self.current_font_size = prev_fs;
            return res;
        }

        let geom = self.lower_shape_geom(node, &props);
        self.current_font_size = prev_fs;
        if let Some(geom) = geom? {
            out.push(IrClipItem {
                geom,
                even_odd,
                transform: tf,
            });
            Some(())
        } else {
            None
        }
    }

    fn ensure_mask(&mut self, id: &str, mask_mode_override: Option<bool>) -> Option<u16> {
        let vb_bits = [
            self.view_box[0].to_bits(),
            self.view_box[1].to_bits(),
            self.view_box[2].to_bits(),
            self.view_box[3].to_bits(),
        ];
        let cache_key = (id.to_owned(), mask_mode_override, vb_bits);
        if let Some(&idx) = self.mask_ids.get(&cache_key) {
            return Some(idx);
        }
        if self.mask_building.contains(id) || self.mask_building.len() >= 2 {
            return None;
        }
        let node = *self.by_id.get(id)?;
        if node.tag_name().name() != "mask" {
            return None;
        }
        if self.subtree_has_animation(node, 0) {
            return None;
        }
        self.mask_building.insert(id.to_owned());

        let props = resolve_element_props(node, &self.css_rules);
        let alpha_mask = mask_mode_override.unwrap_or_else(|| {
            props
                .get("mask-type")
                .is_some_and(|v| v.eq_ignore_ascii_case("alpha"))
        });
        let mask_units_user_space = node
            .attribute("maskUnits")
            .is_some_and(|u| u.trim().eq_ignore_ascii_case("userSpaceOnUse"));
        let content_units_user_space = !node
            .attribute("maskContentUnits")
            .is_some_and(|u| u.trim().eq_ignore_ascii_case("objectBoundingBox"));

        let mask_font_size = self.resolve_node_font_size(node);
        let mut mask_uses_vb_pct = false;
        let bounds = if node.attribute("x").is_some()
            || node.attribute("y").is_some()
            || node.attribute("width").is_some()
            || node.attribute("height").is_some()
        {
            let mut parse_mask_coord =
                |attr: &str, default_user: f32, default_bbox: f32, span: f32| {
                    let Some(raw) = node.attribute(attr) else {
                        if mask_units_user_space {
                            mask_uses_vb_pct = true;
                        }
                        return Some(if mask_units_user_space {
                            default_user
                        } else {
                            default_bbox
                        });
                    };
                    let len = Length::from_str(raw.trim()).ok()?;
                    Some(if mask_units_user_space {
                        if len.unit == LengthUnit::Percent {
                            mask_uses_vb_pct = true;
                        }
                        resolve_length_with_font(len, span, mask_font_size)
                    } else {
                        match len.unit {
                            LengthUnit::Percent => (len.number / 100.0) as f32,
                            _ => len.number as f32,
                        }
                    })
                };
            let mx = parse_mask_coord("x", -0.1 * self.view_box[2], -0.1, self.view_box[2])?;
            let my = parse_mask_coord("y", -0.1 * self.view_box[3], -0.1, self.view_box[3])?;
            let mw = parse_mask_coord("width", 1.2 * self.view_box[2], 1.2, self.view_box[2])?;
            let mh = parse_mask_coord("height", 1.2 * self.view_box[3], 1.2, self.view_box[3])?;
            Some([mx, my, mw, mh])
        } else {
            None
        };
        if mask_uses_vb_pct {
            self.uses_viewbox_pct = true;
        }

        let prev_fs = self.current_font_size;
        let prev_vb = self.view_box;
        let prev_use_stack = std::mem::take(&mut self.use_stack);
        if !content_units_user_space {
            self.view_box = [0.0, 0.0, 1.0, 1.0];
        }
        let children_res: Option<Vec<TempNode>> = (|| {
            let mut ancestors: Vec<Node<'a, 'a>> =
                node.ancestors().filter(|n| n.is_element()).collect();
            ancestors.reverse();
            let mut inherited = InheritedStyle::default();
            for (idx, anc) in ancestors.into_iter().enumerate() {
                let anc_props = resolve_element_props(anc, &self.css_rules);
                let prev_op = inherited.parent_opacity;
                inherited = self.apply_inherited_with_root(&inherited, &anc_props, idx == 0)?;
                inherited.parent_opacity = match anc_props.get("opacity").map(String::as_str) {
                    Some(s) if s.trim().eq_ignore_ascii_case("inherit") => prev_op,
                    Some(s)
                        if s.trim().eq_ignore_ascii_case("initial")
                            || s.trim().eq_ignore_ascii_case("unset") =>
                    {
                        1.0
                    }
                    Some(s) => parse_opacity(s).unwrap_or(1.0),
                    None => 1.0,
                };
            }
            let mut children = Vec::new();
            for child in node.children().filter(|c| c.is_element()) {
                if let Some(t) = self.lower_element(child, &inherited, 0)? {
                    children.push(t);
                }
            }
            Some(children)
        })();
        self.view_box = prev_vb;
        self.current_font_size = prev_fs;
        self.use_stack = prev_use_stack;
        self.mask_building.remove(id);
        let children = children_res?;

        let idx = u16::try_from(self.masks.len()).ok()?;
        self.masks.push(TempMask {
            alpha_mask,
            mask_units_user_space,
            content_units_user_space,
            bounds,
            children,
        });
        self.mask_ids.insert(cache_key, idx);
        Some(idx)
    }

    fn resolve_node_font_size(&self, node: Node<'a, 'a>) -> f32 {
        let mut fs = 16.0f32;
        let ancestors: Vec<Node<'a, 'a>> = node.ancestors().filter(|n| n.is_element()).collect();
        for (idx, anc) in ancestors.into_iter().rev().enumerate() {
            let props = resolve_element_props(anc, &self.css_rules);
            let rem_base = if idx == 0 { 16.0 } else { self.root_font_size };
            fs = resolve_font_size_step(fs, rem_base, &props).unwrap_or(fs);
        }
        fs
    }

    fn apply_inherited(
        &mut self,
        parent: &InheritedStyle,
        props: &HashMap<String, String>,
    ) -> Option<InheritedStyle> {
        self.apply_inherited_with_root(parent, props, false)
    }

    fn apply_inherited_with_root(
        &mut self,
        parent: &InheritedStyle,
        props: &HashMap<String, String>,
        is_root: bool,
    ) -> Option<InheritedStyle> {
        let mut st = parent.clone();

        let rem_base = if is_root { 16.0 } else { self.root_font_size };
        st.font_size = resolve_font_size_step(parent.font_size, rem_base, props)?;
        if is_root {
            self.root_font_size = st.font_size;
        }
        self.current_font_size = st.font_size;

        if let Some(c) = props.get("color")
            && !c.eq_ignore_ascii_case("inherit")
            && !c.eq_ignore_ascii_case("unset")
        {
            st.color = if c.eq_ignore_ascii_case("initial") {
                IrColor::rgba(0, 0, 0, 255)
            } else {
                resolve_color_prop(c, parent.color)?
            };
            if st.fill_is_current_color {
                st.fill = IrPaint::Solid(st.color);
            }
            if st.stroke_is_current_color {
                st.stroke = IrPaint::Solid(st.color);
            }
        }
        if let Some(f) = props.get("fill")
            && !f.eq_ignore_ascii_case("inherit")
            && !f.eq_ignore_ascii_case("unset")
        {
            if f.eq_ignore_ascii_case("initial") {
                st.fill = IrPaint::Solid(IrColor::rgba(0, 0, 0, 255));
                st.fill_is_current_color = false;
            } else {
                let (paint, is_cc) = self.resolve_paint_with_cc(f, st.color)?;
                st.fill = paint;
                st.fill_is_current_color = is_cc;
            }
        }
        if let Some(fo) = props.get("fill-opacity")
            && !fo.eq_ignore_ascii_case("inherit")
            && !fo.eq_ignore_ascii_case("unset")
        {
            st.fill_opacity = if fo.eq_ignore_ascii_case("initial") {
                1.0
            } else {
                parse_opacity(fo)?
            };
        }
        if let Some(fr) = props.get("fill-rule") {
            if fr.eq_ignore_ascii_case("evenodd") {
                st.fill_rule_evenodd = true;
            } else if fr.eq_ignore_ascii_case("nonzero") || fr.eq_ignore_ascii_case("initial") {
                st.fill_rule_evenodd = false;
            }
        }
        if let Some(s) = props.get("stroke")
            && !s.eq_ignore_ascii_case("inherit")
            && !s.eq_ignore_ascii_case("unset")
        {
            if s.eq_ignore_ascii_case("initial") {
                st.stroke = IrPaint::None;
                st.stroke_is_current_color = false;
            } else {
                let (paint, is_cc) = self.resolve_paint_with_cc(s, st.color)?;
                st.stroke = paint;
                st.stroke_is_current_color = is_cc;
            }
        }
        if let Some(so) = props.get("stroke-opacity")
            && !so.eq_ignore_ascii_case("inherit")
            && !so.eq_ignore_ascii_case("unset")
        {
            if so.eq_ignore_ascii_case("initial") {
                st.stroke_opacity = 1.0;
            } else {
                st.stroke_opacity = parse_opacity(so)?;
            }
        }
        if let Some(sw) = props.get("stroke-width")
            && !sw.eq_ignore_ascii_case("inherit")
            && !sw.eq_ignore_ascii_case("unset")
        {
            if sw.eq_ignore_ascii_case("initial") {
                st.stroke_width = 1.0;
            } else {
                let diag =
                    (self.view_box[2].d_hypot(self.view_box[3])) * std::f32::consts::FRAC_1_SQRT_2;
                let v = self.parse_length_str_vb(sw.trim(), diag)?;
                if v >= 0.0 {
                    st.stroke_width = v;
                }
            }
        }
        if let Some(lc) = props.get("stroke-linecap") {
            if lc.eq_ignore_ascii_case("round") {
                st.stroke_linecap = IrLineCap::Round;
            } else if lc.eq_ignore_ascii_case("square") {
                st.stroke_linecap = IrLineCap::Square;
            } else if lc.eq_ignore_ascii_case("butt") || lc.eq_ignore_ascii_case("initial") {
                st.stroke_linecap = IrLineCap::Butt;
            }
        }
        if let Some(lj) = props.get("stroke-linejoin") {
            if lj.eq_ignore_ascii_case("round") {
                st.stroke_linejoin = IrLineJoin::Round;
            } else if lj.eq_ignore_ascii_case("bevel") {
                st.stroke_linejoin = IrLineJoin::Bevel;
            } else if lj.eq_ignore_ascii_case("miter") || lj.eq_ignore_ascii_case("initial") {
                st.stroke_linejoin = IrLineJoin::Miter;
            }
        }
        if let Some(ml) = props.get("stroke-miterlimit")
            && !ml.eq_ignore_ascii_case("inherit")
            && !ml.eq_ignore_ascii_case("unset")
        {
            if ml.eq_ignore_ascii_case("initial") {
                st.stroke_miterlimit = 4.0;
            } else {
                let v: f32 = ml.trim().parse().ok()?;
                if v.is_finite() && v >= 1.0 {
                    st.stroke_miterlimit = v;
                }
            }
        }
        if let Some(da) = props.get("stroke-dasharray")
            && !da.eq_ignore_ascii_case("inherit")
            && !da.eq_ignore_ascii_case("unset")
        {
            if da.eq_ignore_ascii_case("initial") {
                st.stroke_dasharray.clear();
            } else {
                if da.contains('%') {
                    self.uses_viewbox_pct = true;
                }
                st.stroke_dasharray =
                    parse_dash_array(da, self.view_box, self.current_font_size)?;
            }
        }
        if let Some(doff) = props.get("stroke-dashoffset")
            && !doff.eq_ignore_ascii_case("inherit")
            && !doff.eq_ignore_ascii_case("unset")
        {
            if doff.eq_ignore_ascii_case("initial") {
                st.stroke_dashoffset = 0.0;
            } else {
                let diag =
                    (self.view_box[2].d_hypot(self.view_box[3])) * std::f32::consts::FRAC_1_SQRT_2;
                st.stroke_dashoffset = self.parse_length_str_vb(doff.trim(), diag)?;
            }
        }
        if let Some(po) = props.get("paint-order")
            && !po.eq_ignore_ascii_case("inherit")
            && !po.eq_ignore_ascii_case("unset")
        {
            let trimmed = po.trim();
            if trimmed.eq_ignore_ascii_case("normal") || trimmed.eq_ignore_ascii_case("initial") {
                st.paint_order_stroke_first = false;
            } else if let Ok(parsed) = PaintOrder::from_str(trimmed) {
                let stroke_pos = parsed
                    .order
                    .iter()
                    .position(|k| *k == PaintOrderKind::Stroke)
                    .unwrap_or(1);
                let fill_pos = parsed
                    .order
                    .iter()
                    .position(|k| *k == PaintOrderKind::Fill)
                    .unwrap_or(0);
                st.paint_order_stroke_first = stroke_pos < fill_pos;
            }
        }
        if let Some(vis) = props.get("visibility") {
            if vis.eq_ignore_ascii_case("hidden") || vis.eq_ignore_ascii_case("collapse") {
                st.visible = false;
            } else if vis.eq_ignore_ascii_case("visible") || vis.eq_ignore_ascii_case("initial") {
                st.visible = true;
            }
        }

        Some(st)
    }

    fn parse_length_str_vb(&mut self, raw: &str, percent_base: f32) -> Option<f32> {
        let (v, used_pct) = eval_css_length_expr(
            raw.trim(),
            percent_base,
            self.current_font_size,
            self.root_font_size,
            0,
        )?;
        if used_pct {
            self.uses_viewbox_pct = true;
        }
        v.is_finite().then_some(v)
    }

    fn parse_attr_length_vb(
        &mut self,
        node: Node<'a, 'a>,
        attr: &str,
        percent_base: f32,
    ) -> Option<f32> {
        let raw = node.attribute(attr)?.trim();
        self.parse_length_str_vb(raw, percent_base)
    }

    fn parse_geom_length_vb(
        &mut self,
        node: Node<'a, 'a>,
        props: &HashMap<String, String>,
        name: &str,
        percent_base: f32,
    ) -> Option<Option<f32>> {
        if let Some(css_raw) = props.get(name) {
            let t = css_raw.trim();
            if t.eq_ignore_ascii_case("initial") || t.eq_ignore_ascii_case("unset") {
                return Some(None);
            }
            let v = self.parse_length_str_vb(t, percent_base)?;
            return Some(Some(v));
        }
        Some(self.parse_attr_length_vb(node, name, percent_base))
    }

    fn lower_shape_geom(
        &mut self,
        node: Node<'a, 'a>,
        props: &HashMap<String, String>,
    ) -> Option<Option<IrGeom>> {
        let tag = node.tag_name().name();
        let vb_w = self.view_box[2];
        let vb_h = self.view_box[3];
        let diag = vb_w.d_hypot(vb_h) * std::f32::consts::FRAC_1_SQRT_2;

        match tag {
            "path" => {
                let cmds = if let Some(css_d) = props.get("d") {
                    let t = css_d.trim();
                    if t.eq_ignore_ascii_case("none")
                        || t.eq_ignore_ascii_case("initial")
                        || t.eq_ignore_ascii_case("unset")
                    {
                        Vec::new()
                    } else if let Some(inner) = parse_css_path_fn(t) {
                        parse_ir_path_cmds(inner)?
                    } else {
                        return None;
                    }
                } else {
                    let d = node.attribute("d").unwrap_or("");
                    parse_ir_path_cmds(d)?
                };
                Some(Some(IrGeom::Path(cmds)))
            }
            "rect" => {
                let x = self.parse_geom_length_vb(node, props, "x", vb_w)?.unwrap_or(0.0);
                let y = self.parse_geom_length_vb(node, props, "y", vb_h)?.unwrap_or(0.0);
                let w = self.parse_geom_length_vb(node, props, "width", vb_w)?.unwrap_or(0.0).max(0.0);
                let h = self.parse_geom_length_vb(node, props, "height", vb_h)?.unwrap_or(0.0).max(0.0);
                let rx_opt = self.parse_geom_length_vb(node, props, "rx", vb_w)?.map(|v| v.max(0.0));
                let ry_opt = self.parse_geom_length_vb(node, props, "ry", vb_h)?.map(|v| v.max(0.0));
                let (rx, ry) = match (rx_opt, ry_opt) {
                    (Some(rx), Some(ry)) => (rx, ry),
                    (Some(rx), None) => (rx, rx),
                    (None, Some(ry)) => (ry, ry),
                    (None, None) => (0.0, 0.0),
                };
                Some(Some(IrGeom::Rect { x, y, w, h, rx, ry }))
            }
            "circle" => {
                let cx = self.parse_geom_length_vb(node, props, "cx", vb_w)?.unwrap_or(0.0);
                let cy = self.parse_geom_length_vb(node, props, "cy", vb_h)?.unwrap_or(0.0);
                let r = self.parse_geom_length_vb(node, props, "r", diag)?.unwrap_or(0.0).max(0.0);
                Some(Some(IrGeom::Circle { cx, cy, r }))
            }
            "ellipse" => {
                let cx = self.parse_geom_length_vb(node, props, "cx", vb_w)?.unwrap_or(0.0);
                let cy = self.parse_geom_length_vb(node, props, "cy", vb_h)?.unwrap_or(0.0);
                // SVG 2 §10.4: negative `rx` / `ry` is invalid and resolves to `auto` (the other axis).
                let rx_opt = self.parse_geom_length_vb(node, props, "rx", vb_w)?.filter(|&v| v >= 0.0);
                let ry_opt = self.parse_geom_length_vb(node, props, "ry", vb_h)?.filter(|&v| v >= 0.0);
                let (rx, ry) = match (rx_opt, ry_opt) {
                    (Some(a), Some(b)) => (a, b),
                    (Some(a), None) => (a, a),
                    (None, Some(b)) => (b, b),
                    (None, None) => (0.0, 0.0),
                };
                Some(Some(IrGeom::Ellipse { cx, cy, rx, ry }))
            }
            "line" => {
                let x1 = self.parse_attr_length_vb(node, "x1", vb_w).unwrap_or(0.0);
                let y1 = self.parse_attr_length_vb(node, "y1", vb_h).unwrap_or(0.0);
                let x2 = self.parse_attr_length_vb(node, "x2", vb_w).unwrap_or(0.0);
                let y2 = self.parse_attr_length_vb(node, "y2", vb_h).unwrap_or(0.0);
                Some(Some(IrGeom::Line { x1, y1, x2, y2 }))
            }
            "polyline" | "polygon" => {
                let raw = node.attribute("points").unwrap_or("");
                let mut cmds = Vec::new();
                for (i, (x, y)) in PointsParser::from(raw).enumerate() {
                    if i == 0 {
                        cmds.push(IrPathCmd::MoveTo(x as f32, y as f32));
                    } else {
                        cmds.push(IrPathCmd::LineTo(x as f32, y as f32));
                    }
                }
                if tag == "polygon" && !cmds.is_empty() {
                    cmds.push(IrPathCmd::Close);
                }
                Some(Some(IrGeom::Path(cmds)))
            }
            _ => Some(None),
        }
    }

    fn subtree_has_animation(&self, node: Node<'a, 'a>, depth: u8) -> bool {
        if self.animated_node_ids.is_empty() {
            return false;
        }
        if depth >= 16 {
            return true;
        }
        for desc in node.descendants().filter(|n| n.is_element()) {
            if self.animated_node_ids.contains(&desc.id()) {
                return true;
            }
            if desc.tag_name().name() == "use"
                && let Some(href) = desc
                    .attribute("href")
                    .or_else(|| desc.attribute(("http://www.w3.org/1999/xlink", "href")))
                    && let Some(target) = href
                        .trim()
                        .strip_prefix('#')
                        .and_then(|id| self.by_id.get(id).copied())
                        && self.subtree_has_animation(target, depth + 1) {
                            return true;
                        }
        }
        false
    }

    fn lower_element(
        &mut self,
        node: Node<'a, 'a>,
        parent: &InheritedStyle,
        depth: u8,
    ) -> Option<Option<TempNode>> {
        if depth >= MAX_TREE_DEPTH {
            return None;
        }
        if !matches!(
            node.tag_name().namespace(),
            None | Some("http://www.w3.org/2000/svg")
        ) {
            return Some(None);
        }
        let tag = node.tag_name().name();
        // Skip non-rendered metadata, animation tags, and definition containers.
        if matches!(
            tag,
            "defs"
                | "style"
                | "title"
                | "desc"
                | "metadata"
                | "linearGradient"
                | "radialGradient"
                | "clipPath"
                | "mask"
                | "symbol"
                | "animate"
                | "animateTransform"
                | "animateMotion"
                | "animateColor"
                | "set"
                | "discard"
        ) {
            return Some(None);
        }
        if node.attribute("requiredExtensions").is_some()
            || node
                .attribute("requiredFeatures")
                .is_some_and(|v| !required_features_supported(v))
            || node
                .attribute("systemLanguage")
                .is_some_and(|v| !system_language_matches_default(v))
        {
            return Some(None);
        }
        // Explicitly reject SVG features that require BakedFrames / resvg.
        if matches!(
            tag,
            "filter" | "pattern" | "image" | "text" | "tspan" | "foreignObject" | "switch" | "marker"
        ) {
            return None;
        }

        let shadow_root = self.use_stack.last().copied();
        let props = resolve_element_props_in_shadow(node, &self.css_rules, shadow_root);

        // Reject unsupported visual properties.
        if props
            .get("filter")
            .is_some_and(|v| !v.eq_ignore_ascii_case("none"))
        {
            return None;
        }
        if props
            .get("mask-image")
            .or_else(|| props.get("-webkit-mask-image"))
            .is_some_and(|v| !v.eq_ignore_ascii_case("none"))
        {
            return None;
        }
        if props
            .get("mix-blend-mode")
            .is_some_and(|v| !v.eq_ignore_ascii_case("normal"))
        {
            return None;
        }
        if props.contains_key("all") {
            return None;
        }
        if props
            .get("vector-effect")
            .is_some_and(|v| !v.eq_ignore_ascii_case("none"))
        {
            return None;
        }
        if ["marker", "marker-start", "marker-mid", "marker-end"]
            .iter()
            .any(|k| props.get(*k).is_some_and(|v| !v.eq_ignore_ascii_case("none")))
        {
            return None;
        }

        let display_none = props
            .get("display")
            .is_some_and(|v| v.eq_ignore_ascii_case("none"));
        let is_anim_target = self.animated_node_ids.contains(&node.id());
        if display_none && !is_anim_target {
            return Some(None);
        }

        let prev_fs = self.current_font_size;
        let result = self.lower_element_with_style(
            node,
            tag,
            parent,
            &props,
            display_none,
            is_anim_target,
            depth,
        );
        self.current_font_size = prev_fs;
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_element_with_style(
        &mut self,
        node: Node<'a, 'a>,
        tag: &str,
        parent: &InheritedStyle,
        props: &HashMap<String, String>,
        display_none: bool,
        is_anim_target: bool,
        depth: u8,
    ) -> Option<Option<TempNode>> {
        let mut st = self.apply_inherited(parent, props)?;
        // `display: none` is NOT inherited in CSS/SVG; it hides the container itself without
        // forcing descendants to `visible = false` (so animating `display` back to `inline` on a
        // `<g>` reveals its children). Conversely, `visibility: hidden` IS inherited, so a group
        // with animated `visibility` falls back to `BakedFrames`.
        if is_anim_target
            && matches!(tag, "g" | "a" | "svg" | "use")
            && props.get("visibility").is_some_and(|v| {
                v.eq_ignore_ascii_case("hidden") || v.eq_ignore_ascii_case("collapse")
            })
        {
            return None;
        }
        if is_anim_target {
            self.node_vis_flags
                .insert(node.id(), (!st.visible, display_none));
        }
        let opacity = match props.get("opacity").map(String::as_str) {
            Some(s) if s.trim().eq_ignore_ascii_case("inherit") => parent.parent_opacity,
            Some(s)
                if s.trim().eq_ignore_ascii_case("initial")
                    || s.trim().eq_ignore_ascii_case("unset") =>
            {
                1.0
            }
            Some(s) => parse_opacity(s).unwrap_or(1.0),
            None => 1.0,
        };
        st.parent_opacity = opacity;
        let transform = parse_node_transform(node, props, self.view_box, self.current_font_size)?;
        if origin_uses_viewbox(props) {
            self.uses_viewbox_pct = true;
        }

        let clip_id = match props.get("clip-path").map(String::as_str) {
            Some(v) if !v.eq_ignore_ascii_case("none") => {
                let id = extract_url_id(v)?;
                Some(self.ensure_clip_path(id)?)
            }
            _ => None,
        };
        let mask_mode_override = match props
            .get("mask-mode")
            .or_else(|| props.get("-webkit-mask-mode"))
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            None | Some("match-source") | Some("initial") | Some("unset") => None,
            Some("alpha") => Some(true),
            Some("luminance") => Some(false),
            Some(_) => return None,
        };
        let mask_id = match props.get("mask").map(String::as_str) {
            Some(v) if !v.eq_ignore_ascii_case("none") => {
                let id = extract_url_id(v)?;
                Some(self.ensure_mask(id, mask_mode_override)?)
            }
            _ => None,
        };

        match tag {
            "g" | "a" => {
                let mut children = Vec::new();
                for child in node.children().filter(|c| c.is_element()) {
                    if let Some(t) = self.lower_element(child, &st, depth + 1)? {
                        children.push(t);
                    }
                }
                Some(Some(TempNode::Group {
                    source_id: Some(node.id()),
                    transform,
                    opacity,
                    visible: !display_none,
                    clip_id,
                    mask_id,
                    children,
                }))
            }
            "svg" => {
                // Nested `<svg>` establishes a new SVG viewport (affecting `%` lengths and
                // clipping to `[x, y, width, height]` unless `overflow="visible"`). Only lower as
                // a translated group when it has no explicit viewport size (attribute or CSS) and
                // does not clip.
                if node.attribute("viewBox").is_some()
                    || node.attribute("preserveAspectRatio").is_some()
                    || node.attribute("width").is_some()
                    || node.attribute("height").is_some()
                    || props.contains_key("width")
                    || props.contains_key("height")
                    || !props
                        .get("overflow")
                        .is_some_and(|v| v.eq_ignore_ascii_case("visible"))
                {
                    return None;
                }
                let x = self
                    .parse_geom_length_vb(node, props, "x", self.view_box[2])?
                    .unwrap_or(0.0);
                let y = self
                    .parse_geom_length_vb(node, props, "y", self.view_box[3])?
                    .unwrap_or(0.0);
                let mut children = Vec::new();
                for child in node.children().filter(|c| c.is_element()) {
                    if let Some(t) = self.lower_element(child, &st, depth + 1)? {
                        children.push(t);
                    }
                }
                if (x != 0.0 || y != 0.0) && is_anim_target {
                    // Keep `x`/`y` viewport offset on an inner wrapper so non-additive
                    // transforms on the `<svg>` itself cannot erase its positioning.
                    let offset_group = TempNode::Group {
                        source_id: None,
                        transform: [1.0, 0.0, 0.0, 1.0, x, y],
                        opacity: 1.0,
                        visible: true,
                        clip_id: None,
                        mask_id: None,
                        children,
                    };
                    return Some(Some(TempNode::Group {
                        source_id: Some(node.id()),
                        transform,
                        opacity,
                        visible: !display_none,
                        clip_id,
                        mask_id,
                        children: vec![offset_group],
                    }));
                }
                let eff_tf = if x != 0.0 || y != 0.0 {
                    mul_affine(transform, [1.0, 0.0, 0.0, 1.0, x, y])
                } else {
                    transform
                };
                Some(Some(TempNode::Group {
                    source_id: Some(node.id()),
                    transform: eff_tf,
                    opacity,
                    visible: !display_none,
                    clip_id,
                    mask_id,
                    children,
                }))
            }
            "use" => {
                let href = attr_href(node)?;
                let id = href.trim().strip_prefix('#')?;
                let target = *self.by_id.get(id)?;
                if target.tag_name().name() == "symbol" || target.tag_name().name() == "svg" {
                    return None;
                }
                if self.use_stack.contains(&target.id()) || self.use_stack.len() >= 16 {
                    return None;
                }
                // `<use>` targeting an element or subtree with animations could duplicate NodeIds.
                if self.subtree_has_animation(target, 0) {
                    return None;
                }
                let ux = self
                    .parse_geom_length_vb(node, props, "x", self.view_box[2])?
                    .unwrap_or(0.0);
                let uy = self
                    .parse_geom_length_vb(node, props, "y", self.view_box[3])?
                    .unwrap_or(0.0);
                self.use_stack.push(target.id());
                let inlined = self.lower_element(target, &st, depth + 1);
                self.use_stack.pop();
                let child = inlined??;
                if (ux != 0.0 || uy != 0.0) && is_anim_target {
                    // Keep `<use x y>` translation on an inner wrapper so a non-additive
                    // `animateTransform` or CSS `transform` on `<use>` preserves `x`/`y`.
                    let offset_group = TempNode::Group {
                        source_id: None,
                        transform: [1.0, 0.0, 0.0, 1.0, ux, uy],
                        opacity: 1.0,
                        visible: true,
                        clip_id: None,
                        mask_id: None,
                        children: vec![child],
                    };
                    return Some(Some(TempNode::Group {
                        source_id: Some(node.id()),
                        transform,
                        opacity,
                        visible: !display_none,
                        clip_id,
                        mask_id,
                        children: vec![offset_group],
                    }));
                }
                let eff_tf = if ux != 0.0 || uy != 0.0 {
                    mul_affine(transform, [1.0, 0.0, 0.0, 1.0, ux, uy])
                } else {
                    transform
                };
                Some(Some(TempNode::Group {
                    source_id: Some(node.id()),
                    transform: eff_tf,
                    opacity,
                    visible: !display_none,
                    clip_id,
                    mask_id,
                    children: vec![child],
                }))
            }
            _ => {
                let Some(geom) = self.lower_shape_geom(node, props)? else {
                    return None;
                };
                // Scale dasharray/dashoffset by `pathLength` whenever the attribute is still
                // present (static `resolve_path_length_dashes` removes it on elements it resolved,
                // and skips documents where selectors like `[style]` made rewriting unsafe).
                if node.attribute("pathLength").is_some() {
                    let scale = svg_anim::path_length_scale_for_node(node, self.view_box);
                    if (scale - 1.0).abs() > 1e-6 {
                        for d in &mut st.stroke_dasharray {
                            *d *= scale;
                        }
                        st.stroke_dashoffset *= scale;
                    }
                }
                if !matches!(st.stroke, IrPaint::None) {
                    self.has_stroke = true;
                }
                Some(Some(TempNode::Shape {
                    source_id: Some(node.id()),
                    shape: IrShape {
                        geom,
                        fill: st.fill,
                        fill_opacity: st.fill_opacity,
                        fill_rule_evenodd: st.fill_rule_evenodd,
                        stroke: st.stroke,
                        stroke_opacity: st.stroke_opacity,
                        stroke_width: st.stroke_width,
                        stroke_linecap: st.stroke_linecap,
                        stroke_linejoin: st.stroke_linejoin,
                        stroke_miterlimit: st.stroke_miterlimit,
                        stroke_dasharray: st.stroke_dasharray,
                        stroke_dashoffset: st.stroke_dashoffset,
                        paint_order_stroke_first: st.paint_order_stroke_first,
                        transform,
                        opacity,
                        visible: st.visible && !display_none,
                        clip_id,
                        mask_id,
                    },
                }))
            }
        }
    }
}

fn try_lower_vector(
    source_svg: &str,
    static_hint: Option<&str>,
    is_animated: bool,
    view_box: [f32; 4],
) -> Option<(IrScene, Option<IrAnimHeader>, bool)> {
    let doc = parse_xml_doc(source_svg).ok()?;
    let root = doc.root_element();
    if root.tag_name().name() != "svg" {
        return None;
    }
    if let Some(par) = root.attribute("preserveAspectRatio") {
        let tokens: Vec<&str> = par.split_whitespace().collect();
        let rest = if tokens.first().copied() == Some("defer") {
            &tokens[1..]
        } else {
            &tokens[..]
        };
        let is_default_par = matches!(rest, [] | ["xMidYMid"] | ["xMidYMid", "meet"]);
        if !is_default_par {
            return None;
        }
    }

    let css_rules = collect_static_css_rules(&doc)?;
    let mut by_id: HashMap<&str, Node<'_, '_>> = HashMap::new();
    for n in doc.descendants().filter(|n| n.is_element()) {
        if let Some(id) = n.attribute("id") {
            by_id.entry(id).or_insert(n);
        }
    }

    // Collect node IDs that have SMIL child animations or href targets so we preserve display:none nodes
    // that become visible during animation, and catch animated defs.
    let mut animated_node_ids: HashSet<NodeId> = HashSet::new();
    if is_animated {
        for n in doc.descendants().filter(|n| n.is_element()) {
            let tag = n.tag_name().name();
            if matches!(
                tag,
                "animate" | "animateTransform" | "animateMotion" | "animateColor" | "set"
            ) {
                if let Some(href) = attr_href(n) {
                    if let Some(target) = href.trim().strip_prefix('#').and_then(|id| by_id.get(id)) {
                        animated_node_ids.insert(target.id());
                    }
                } else if let Some(parent) = n.parent_element() {
                    animated_node_ids.insert(parent.id());
                }
            }
        }
        animated_node_ids.extend(svg_anim::collect_css_animated_node_ids(&doc));
    }

    let mut ctx = LowerCtx {
        css_rules,
        by_id,
        view_box,
        gradients: Vec::new(),
        gradient_ids: HashMap::new(),
        clip_paths: Vec::new(),
        clip_ids: HashMap::new(),
        masks: Vec::new(),
        mask_ids: HashMap::new(),
        mask_building: HashSet::new(),
        use_stack: Vec::new(),
        has_stroke: false,
        animated_node_ids,
        node_vis_flags: HashMap::new(),
        uses_viewbox_pct: false,
        current_font_size: 16.0,
        root_font_size: 16.0,
    };

    let root_props = resolve_element_props(root, &ctx.css_rules);
    if root_props.contains_key("all")
        || root_props
            .get("filter")
        .is_some_and(|v| !v.eq_ignore_ascii_case("none"))
        || root_props
            .get("mask-image")
            .or_else(|| root_props.get("-webkit-mask-image"))
            .is_some_and(|v| !v.eq_ignore_ascii_case("none"))
        || root_props
            .get("mix-blend-mode")
            .is_some_and(|v| !v.eq_ignore_ascii_case("normal"))
        || ["marker", "marker-start", "marker-mid", "marker-end"]
            .iter()
            .any(|key| {
                root_props
                    .get(*key)
                    .is_some_and(|v| !v.eq_ignore_ascii_case("none"))
            })
    {
        return None;
    }
    let root_cond_skip = root.attribute("requiredExtensions").is_some()
        || root
            .attribute("requiredFeatures")
            .is_some_and(|v| !required_features_supported(v))
        || root
            .attribute("systemLanguage")
            .is_some_and(|v| !system_language_matches_default(v));
    let root_display_none = root_cond_skip
        || root_props
            .get("display")
            .is_some_and(|v| v.eq_ignore_ascii_case("none"));
    if root_display_none && ctx.animated_node_ids.contains(&root.id()) {
        return None;
    }
    let mut root_style = ctx.apply_inherited_with_root(&InheritedStyle::default(), &root_props, true)?;
    let root_fs = root_style.font_size;
    let root_tf = parse_node_transform(root, &root_props, view_box, root_fs)?;
    if origin_uses_viewbox(&root_props)
        || (root_tf != IDENTITY_TRANSFORM && !root_props.contains_key("transform-origin"))
    {
        ctx.uses_viewbox_pct = true;
    }
    let root_opacity = root_props
        .get("opacity")
        .and_then(|s| parse_opacity(s))
        .unwrap_or(1.0);
    root_style.parent_opacity = root_opacity;
    let root_clip = match root_props.get("clip-path").map(String::as_str) {
        Some(v) if !v.eq_ignore_ascii_case("none") => Some(ctx.ensure_clip_path(extract_url_id(v)?)?),
        _ => None,
    };
    let root_mask_mode = match root_props
        .get("mask-mode")
        .or_else(|| root_props.get("-webkit-mask-mode"))
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("match-source") | Some("initial") | Some("unset") => None,
        Some("alpha") => Some(true),
        Some("luminance") => Some(false),
        Some(_) => return None,
    };
    let root_mask = match root_props.get("mask").map(String::as_str) {
        Some(v) if !v.eq_ignore_ascii_case("none") => {
            Some(ctx.ensure_mask(extract_url_id(v)?, root_mask_mode)?)
        }
        _ => None,
    };

    let mut root_temp_children = Vec::new();
    if !root_display_none {
        for child in root.children().filter(|c| c.is_element()) {
            if let Some(t) = ctx.lower_element(child, &root_style, 0)? {
                root_temp_children.push(t);
            }
        }
    }

    // If root itself carries non-identity transform / opacity / clip / mask, wrap children in a root group.
    let top_nodes = if root_tf != IDENTITY_TRANSFORM
        || (root_opacity - 1.0).abs() > 1e-6
        || root_clip.is_some()
        || root_mask.is_some()
    {
        vec![TempNode::Group {
            source_id: None,
            transform: root_tf,
            opacity: root_opacity,
            visible: true,
            clip_id: root_clip,
            mask_id: root_mask,
            children: root_temp_children,
        }]
    } else {
        root_temp_children
    };

    // Flatten temporary recursive trees into flat contiguous arena `nodes`.
    let mut flat_nodes: Vec<IrNode> = Vec::new();
    let mut node_map: HashMap<NodeId, u32> = HashMap::new();
    let root_children = flatten_children(top_nodes, &mut flat_nodes, &mut node_map);

    let mut ir_masks = Vec::with_capacity(ctx.masks.len());
    for m in ctx.masks {
        let children = flatten_children(m.children, &mut flat_nodes, &mut node_map);
        ir_masks.push(IrMask {
            alpha_mask: m.alpha_mask,
            inverted: false,
            mask_units_user_space: m.mask_units_user_space,
            content_units_user_space: m.content_units_user_space,
            bounds: m.bounds,
            children,
        });
    }

    let (anim_header, tracks, static_pose_time_ms) = if is_animated {
        let lowered = svg_anim::lower_document_animations(
            &doc,
            source_svg,
            static_hint,
            &node_map,
            &flat_nodes,
            &ctx.node_vis_flags,
            view_box,
        )?;
        // If any animation track could not be lowered cleanly, fall back to BakedFrames.
        let tracks = lowered.tracks?;
        if tracks
            .iter()
            .any(|tr| matches!(tr.channel, vecanim_ir::IrChannel::ViewBox))
            && ctx.uses_viewbox_pct
        {
            return None;
        }
        (Some(lowered.header), tracks, lowered.static_pose_time_ms)
    } else {
        (None, Vec::new(), None)
    };

    // Fold redundant zero-length dash entries at compile time on statically dashed shapes so
    // valid patterns like 1022 leading zeros + `1 1` never waste runtime step budgets or Flash.
    canonicalize_static_dashes(&mut flat_nodes, &tracks);

    let scene = IrScene {
        gradients: ctx.gradients,
        clip_paths: ctx.clip_paths,
        masks: ir_masks,
        nodes: flat_nodes,
        root_children,
        static_pose_time_ms,
        static_overrides: Vec::new(),
        tracks,
    };
    if !scene.validate_limits() {
        return None;
    }

    Some((scene, anim_header, ctx.has_stroke))
}

/// Flattens a slice of sibling `TempNode`s so every sibling slice occupies a single contiguous
/// `Range<u32>` inside `out`, recording every `NodeId -> u32` mapping.
fn flatten_children(
    children: Vec<TempNode>,
    out: &mut Vec<IrNode>,
    node_map: &mut HashMap<NodeId, u32>,
) -> std::ops::Range<u32> {
    let start = out.len() as u32;
    let mut pending_groups: Vec<(usize, Vec<TempNode>)> = Vec::new();

    for child in children {
        let idx = out.len();
        match child {
            TempNode::Group {
                source_id,
                transform,
                opacity,
                visible,
                clip_id,
                mask_id,
                children: grand_children,
            } => {
                if let Some(sid) = source_id {
                    node_map.entry(sid).or_insert(idx as u32);
                }
                out.push(IrNode::Group(IrGroup {
                    transform,
                    opacity,
                    visible,
                    clip_id,
                    mask_id,
                    children: 0..0,
                }));
                if !grand_children.is_empty() {
                    pending_groups.push((idx, grand_children));
                }
            }
            TempNode::Shape { source_id, shape } => {
                if let Some(sid) = source_id {
                    node_map.entry(sid).or_insert(idx as u32);
                }
                out.push(IrNode::Shape(shape));
            }
        }
    }
    let end = out.len() as u32;

    for (group_idx, grand_children) in pending_groups {
        let range = flatten_children(grand_children, out, node_map);
        if let IrNode::Group(ref mut g) = out[group_idx] {
            g.children = range;
        }
    }

    start..end
}

// ---------------------------------------------------------------------------
// Attribute & CSS value parsers
// ---------------------------------------------------------------------------

fn resolve_color_prop(raw: &str, current_color: IrColor) -> Option<IrColor> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("currentColor") {
        return Some(current_color);
    }
    if trimmed.eq_ignore_ascii_case("transparent") {
        return Some(IrColor::rgba(0, 0, 0, 0));
    }
    let c = svgtypes::Color::from_str(trimmed).ok()?;
    Some(IrColor::rgba(c.red, c.green, c.blue, c.alpha))
}

fn parse_opacity(raw: &str) -> Option<f32> {
    let trimmed = raw.trim();
    if trimmed.len() >= 5 && trimmed.as_bytes()[..5].eq_ignore_ascii_case(b"calc(") {
        let v = crate::css::eval_css_calc_number(trimmed, Some(1.0))?;
        return v.is_finite().then_some(v.clamp(0.0, 1.0));
    }
    if let Some(pct) = trimmed.strip_suffix('%') {
        let v: f32 = pct.trim().parse().ok()?;
        v.is_finite().then_some((v / 100.0).clamp(0.0, 1.0))
    } else {
        let v: f32 = trimmed.parse().ok()?;
        v.is_finite().then_some(v.clamp(0.0, 1.0))
    }
}

fn parse_length_user_units(raw: &str) -> Option<f32> {
    let len = Length::from_str(raw.trim()).ok()?;
    if matches!(len.unit, LengthUnit::Percent | LengthUnit::Em | LengthUnit::Ex) {
        return None;
    }
    let v = resolve_length(len, 100.0);
    (v.is_finite() && v > 0.0).then_some(v)
}

fn resolve_length(len: Length, percent_base: f32) -> f32 {
    resolve_length_with_font(len, percent_base, 16.0)
}

fn resolve_length_with_font(len: Length, percent_base: f32, font_size: f32) -> f32 {
    let n = len.number as f32;
    match len.unit {
        LengthUnit::None | LengthUnit::Px => n,
        LengthUnit::Em => n * font_size,
        LengthUnit::Ex => n * (font_size * 0.5),
        LengthUnit::In => n * 96.0,
        LengthUnit::Cm => n * (96.0 / 2.54),
        LengthUnit::Mm => n * (96.0 / 25.4),
        LengthUnit::Pt => n * (96.0 / 72.0),
        LengthUnit::Pc => n * 16.0,
        LengthUnit::Percent => (n / 100.0) * percent_base,
    }
}

fn parse_dash_array(raw: &str, view_box: [f32; 4], font_size: f32) -> Option<Vec<f32>> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("none") || trimmed.is_empty() {
        return Some(Vec::new());
    }
    let diag = view_box[2].d_hypot(view_box[3]) * std::f32::consts::FRAC_1_SQRT_2;
    let mut out = Vec::new();
    for tok in trimmed.split(|c: char| c.is_ascii_whitespace() || c == ',') {
        if tok.is_empty() {
            continue;
        }
        let len = Length::from_str(tok).ok()?;
        let v = resolve_length_with_font(len, diag, font_size);
        if !v.is_finite() || v < 0.0 {
            return None;
        }
        out.push(v);
    }
    Some(out)
}

/// Canonicalizes static `stroke_dasharray` on all shape nodes that are not driven by a
/// `StrokeDasharray` animation track in `O(nodes + tracks)` time.
pub(crate) fn canonicalize_static_dashes(nodes: &mut [IrNode], tracks: &[vecanim_ir::IrTrack]) {
    let mut animated = vec![false; nodes.len()];
    for tr in tracks {
        if matches!(tr.channel, vecanim_ir::IrChannel::StrokeDasharray)
            && let Some(slot) = animated.get_mut(tr.target_node as usize)
        {
            *slot = true;
        }
    }
    for (idx, node) in nodes.iter_mut().enumerate() {
        if !animated[idx]
            && let IrNode::Shape(shape) = node
            && !shape.stroke_dasharray.is_empty()
        {
            shape.stroke_dasharray =
                canonicalize_dash_array(&shape.stroke_dasharray, shape.stroke_linecap);
        }
    }
}

/// Folds exact zero-length (`== 0.0`) dash entries at compile time in a single allocation while
/// preserving exact scale-invariant positive lengths, phase, and `Round`/`Square` dot caps.
pub(crate) fn canonicalize_dash_array(dashes: &[f32], cap: IrLineCap) -> Vec<f32> {
    if dashes.is_empty() {
        return Vec::new();
    }
    let period: f64 = dashes.iter().map(|&d| f64::from(d.max(0.0))).sum();
    if !period.is_finite() || period <= 0.0 {
        return Vec::new();
    }

    let odd = !dashes.len().is_multiple_of(2);
    let total_elems = if odd { dashes.len() * 2 } else { dashes.len() };
    let mut iter = dashes
        .iter()
        .copied()
        .chain(if odd { dashes } else { &[] }.iter().copied());
    let mut out: Vec<f32> = Vec::with_capacity(total_elems.min(64));

    while let (Some(raw_on), Some(raw_off)) = (iter.next(), iter.next()) {
        let on = raw_on.max(0.0);
        let off = raw_off.max(0.0);
        match cap {
            IrLineCap::Butt => {
                if on == 0.0 && off == 0.0 {
                    continue;
                }
                if let [.., _, prev_off] = out.as_mut_slice() {
                    if on == 0.0 && *prev_off > 0.0 {
                        // `(a, g1) + (0, g2)` -> `(a, g1 + g2)` (continuous gap, identical phase).
                        *prev_off += off;
                        continue;
                    }
                    if *prev_off == 0.0 && on == 0.0 {
                        // `(a, 0) + (0, g)` -> `(a, g)`.
                        *prev_off = off;
                        continue;
                    }
                }
                out.push(on);
                out.push(off);
            }
            IrLineCap::Round | IrLineCap::Square => {
                // Consecutive exact `(0, 0)` pairs draw identical overlapping dot caps at the same point.
                if on == 0.0 && off == 0.0 && matches!(out.as_slice(), [.., prev_on, prev_off] if *prev_on == 0.0 && *prev_off == 0.0)
                {
                    continue;
                }
                out.push(on);
                out.push(off);
            }
        }
    }
    out
}

fn extract_url_id(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("url(") || !trimmed.ends_with(')') {
        return None;
    }
    let inner = trimmed[4..trimmed.len() - 1].trim();
    let unquoted = inner
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| inner.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .unwrap_or(inner)
        .trim();
    unquoted.strip_prefix('#')
}

/// Returns unnamespaced `href` with SVG 2 precedence over `xlink:href`.
fn attr_href<'a>(node: Node<'a, 'a>) -> Option<&'a str> {
    node.attributes()
        .find(|a| a.namespace().is_none() && a.name() == "href")
        .map(|a| a.value())
        .or_else(|| node.attribute(("http://www.w3.org/1999/xlink", "href")))
}

fn parse_transform_str(raw: &str) -> Option<[f32; 6]> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return Some(IDENTITY_TRANSFORM);
    }
    // Strip common CSS units (`px`, `deg`) before passing to `svgtypes::TransformListParser`,
    // and handle CSS-only `translateX/Y`, `scaleX/Y`, `rotateZ`.
    if let Ok(mat) = parse_svg_transform_list(trimmed) {
        return Some(mat);
    }
    parse_css_static_transform(trimmed)
}

fn parse_svg_transform_list(raw: &str) -> Result<[f32; 6], svgtypes::Error> {
    let mut acc = IDENTITY_TRANSFORM;
    for tok in TransformListParser::from(raw) {
        let m = match tok? {
            TransformListToken::Matrix { a, b, c, d, e, f } => {
                [a as f32, b as f32, c as f32, d as f32, e as f32, f as f32]
            }
            TransformListToken::Translate { tx, ty } => [1.0, 0.0, 0.0, 1.0, tx as f32, ty as f32],
            TransformListToken::Scale { sx, sy } => [sx as f32, 0.0, 0.0, sy as f32, 0.0, 0.0],
            TransformListToken::Rotate { angle } => {
                let (s, c) = (angle as f32).to_radians().d_sin_cos();
                [c, s, -s, c, 0.0, 0.0]
            }
            TransformListToken::SkewX { angle } => {
                [1.0, 0.0, (angle as f32).to_radians().d_tan(), 1.0, 0.0, 0.0]
            }
            TransformListToken::SkewY { angle } => {
                [1.0, (angle as f32).to_radians().d_tan(), 0.0, 1.0, 0.0, 0.0]
            }
        };
        acc = mul_affine(acc, m);
    }
    Ok(acc)
}

fn parse_css_static_transform(raw: &str) -> Option<[f32; 6]> {
    parse_css_static_transform_syntax(raw, false)
}

fn parse_css_static_transform_syntax(raw: &str, allow_pct_len: bool) -> Option<[f32; 6]> {
    let mut acc = IDENTITY_TRANSFORM;
    let mut rest = raw.trim();
    while !rest.is_empty() {
        let open = rest.find('(')?;
        let mut depth = 0usize;
        let mut close_opt = None;
        for (idx, b) in rest.bytes().enumerate().skip(open) {
            match b {
                b'(' => depth += 1,
                b')' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        close_opt = Some(idx);
                        break;
                    }
                }
                _ => {}
            }
        }
        let close = close_opt?;
        let name = rest[..open].trim().to_ascii_lowercase();
        let inner = &rest[open + 1..close];
        let mut raw_args: Vec<&str> = Vec::new();
        let mut arg_start: Option<usize> = None;
        let mut pdepth = 0usize;
        for (idx, ch) in inner.char_indices() {
            match ch {
                '(' => {
                    if arg_start.is_none() {
                        arg_start = Some(idx);
                    }
                    pdepth += 1;
                }
                ')' => {
                    pdepth = pdepth.saturating_sub(1);
                }
                ',' | ' ' | '\t' | '\n' | '\r' if pdepth == 0 => {
                    if let Some(s) = arg_start.take() {
                        raw_args.push(&inner[s..idx]);
                    }
                }
                _ => {
                    if arg_start.is_none() {
                        arg_start = Some(idx);
                    }
                }
            }
        }
        if let Some(s) = arg_start {
            raw_args.push(&inner[s..]);
        }
        let m = match name.as_str() {
            "translate" if matches!(raw_args.len(), 1 | 2) => {
                let tx = parse_css_transform_len(raw_args[0], allow_pct_len)?;
                let ty = match raw_args.get(1) {
                    Some(s) => parse_css_transform_len(s, allow_pct_len)?,
                    None => 0.0,
                };
                [1.0, 0.0, 0.0, 1.0, tx, ty]
            }
            "translatex" if raw_args.len() == 1 => [
                1.0,
                0.0,
                0.0,
                1.0,
                parse_css_transform_len(raw_args[0], allow_pct_len)?,
                0.0,
            ],
            "translatey" if raw_args.len() == 1 => [
                1.0,
                0.0,
                0.0,
                1.0,
                0.0,
                parse_css_transform_len(raw_args[0], allow_pct_len)?,
            ],
            "translate3d" if raw_args.len() == 3 => {
                let tx = parse_css_transform_len(raw_args[0], allow_pct_len)?;
                let ty = parse_css_transform_len(raw_args[1], allow_pct_len)?;
                let tz = parse_css_transform_len(raw_args[2], false)?;
                if tz.abs() > 1e-6 {
                    return None;
                }
                [1.0, 0.0, 0.0, 1.0, tx, ty]
            }
            "translatez" if raw_args.len() == 1 => {
                let tz = parse_css_transform_len(raw_args[0], false)?;
                if tz.abs() > 1e-6 {
                    return None;
                }
                IDENTITY_TRANSFORM
            }
            "scale" if matches!(raw_args.len(), 1 | 2) => {
                let sx = parse_css_transform_number(raw_args[0])?;
                let sy = match raw_args.get(1) {
                    Some(s) => parse_css_transform_number(s)?,
                    None => sx,
                };
                [sx, 0.0, 0.0, sy, 0.0, 0.0]
            }
            "scale3d" if raw_args.len() == 3 => {
                let sx = parse_css_transform_number(raw_args[0])?;
                let sy = parse_css_transform_number(raw_args[1])?;
                let sz = parse_css_transform_number(raw_args[2])?;
                if sz.abs() <= 1e-9 {
                    // CSS Transforms 2: non-invertible 3D matrix suppresses rendering.
                    [0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
                } else {
                    [sx, 0.0, 0.0, sy, 0.0, 0.0]
                }
            }
            "scalez" if raw_args.len() == 1 => {
                let sz = parse_css_transform_number(raw_args[0])?;
                if sz.abs() <= 1e-9 {
                    [0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
                } else {
                    IDENTITY_TRANSFORM
                }
            }
            "rotate3d" if raw_args.len() == 4 => {
                let x = parse_css_transform_number(raw_args[0])?;
                let y = parse_css_transform_number(raw_args[1])?;
                let z = parse_css_transform_number(raw_args[2])?;
                let deg = parse_css_transform_angle(raw_args[3])?;
                if x.abs() <= 1e-6 && y.abs() <= 1e-6 {
                    if z.abs() <= 1e-9 {
                        IDENTITY_TRANSFORM
                    } else {
                        let eff_deg = if z > 0.0 { deg } else { -deg };
                        let (s, c) = eff_deg.to_radians().d_sin_cos();
                        [c, s, -s, c, 0.0, 0.0]
                    }
                } else if allow_pct_len {
                    // Valid non-planar 3D rotation syntax; fall back to BakedFrames in lowering.
                    IDENTITY_TRANSFORM
                } else {
                    return None;
                }
            }
            "scalex" if raw_args.len() == 1 => {
                [parse_css_transform_number(raw_args[0])?, 0.0, 0.0, 1.0, 0.0, 0.0]
            }
            "scaley" if raw_args.len() == 1 => {
                [1.0, 0.0, 0.0, parse_css_transform_number(raw_args[0])?, 0.0, 0.0]
            }
            "rotate" | "rotatez" if matches!(raw_args.len(), 1 | 3) => {
                let deg = parse_css_transform_angle(raw_args[0])?;
                let (s, c) = deg.to_radians().d_sin_cos();
                let rot = [c, s, -s, c, 0.0, 0.0];
                if raw_args.len() == 3 {
                    let cx = parse_css_transform_len(raw_args[1], allow_pct_len)?;
                    let cy = parse_css_transform_len(raw_args[2], allow_pct_len)?;
                    mul_affine(
                        mul_affine([1.0, 0.0, 0.0, 1.0, cx, cy], rot),
                        [1.0, 0.0, 0.0, 1.0, -cx, -cy],
                    )
                } else {
                    rot
                }
            }
            "skew" if matches!(raw_args.len(), 1 | 2) => {
                let ax = parse_css_transform_angle(raw_args[0])?.to_radians().d_tan();
                let ay = match raw_args.get(1) {
                    Some(s) => parse_css_transform_angle(s)?.to_radians().d_tan(),
                    None => 0.0,
                };
                if !ax.is_finite() || !ay.is_finite() {
                    return None;
                }
                [1.0, ay, ax, 1.0, 0.0, 0.0]
            }
            "skewx" if raw_args.len() == 1 => {
                let deg = parse_css_transform_angle(raw_args[0])?;
                [1.0, 0.0, deg.to_radians().d_tan(), 1.0, 0.0, 0.0]
            }
            "skewy" if raw_args.len() == 1 => {
                let deg = parse_css_transform_angle(raw_args[0])?;
                [1.0, deg.to_radians().d_tan(), 0.0, 1.0, 0.0, 0.0]
            }
            "matrix" if raw_args.len() == 6 => {
                let mut m = [0.0f32; 6];
                for (i, tok) in raw_args.iter().enumerate() {
                    let v = tok.trim().parse::<f32>().ok()?;
                    if !v.is_finite() {
                        return None;
                    }
                    m[i] = v;
                }
                m
            }
            "matrix3d" if raw_args.len() == 16 => {
                let mut m = [0.0f32; 16];
                for (i, tok) in raw_args.iter().enumerate() {
                    let v = tok.trim().parse::<f32>().ok()?;
                    if !v.is_finite() {
                        return None;
                    }
                    m[i] = v;
                }
                let planar = m[2].abs() <= 1e-6
                    && m[3].abs() <= 1e-6
                    && m[6].abs() <= 1e-6
                    && m[7].abs() <= 1e-6
                    && m[8].abs() <= 1e-6
                    && m[9].abs() <= 1e-6
                    && m[11].abs() <= 1e-6
                    && m[14].abs() <= 1e-6
                    && (m[15] - 1.0).abs() <= 1e-6;
                if !planar {
                    return None;
                }
                [m[0], m[1], m[4], m[5], m[12], m[13]]
            }
            _ => return None,
        };
        acc = mul_affine(acc, m);
        rest = rest[close + 1..].trim();
    }
    Some(acc)
}

fn split_css_func_args(inner: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (idx, ch) in inner.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                out.push(inner[start..idx].trim());
                start = idx + 1;
            }
            _ => {}
        }
    }
    let tail = inner[start..].trim();
    if !tail.is_empty() || !out.is_empty() {
        out.push(tail);
    }
    out
}

fn eval_css_length_expr(
    raw: &str,
    percent_base: f32,
    font_size: f32,
    root_font_size: f32,
    depth: u8,
) -> Option<(f32, bool)> {
    if depth >= 8 {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(inner) = trimmed.strip_suffix(')') {
        let bytes = inner.as_bytes();
        let math_fn = if bytes.len() >= 4 && bytes[..4].eq_ignore_ascii_case(b"min(") {
            Some(("min", &inner[4..]))
        } else if bytes.len() >= 4 && bytes[..4].eq_ignore_ascii_case(b"max(") {
            Some(("max", &inner[4..]))
        } else if bytes.len() >= 6 && bytes[..6].eq_ignore_ascii_case(b"clamp(") {
            Some(("clamp", &inner[6..]))
        } else {
            None
        };
        if let Some((kind, body)) = math_fn {
            let args = split_css_func_args(body);
            if args.is_empty() {
                return None;
            }
            let mut vals = Vec::with_capacity(args.len());
            let mut any_pct = false;
            for arg in args {
                let (v, used_pct) =
                    eval_css_length_expr(arg, percent_base, font_size, root_font_size, depth + 1)?;
                any_pct |= used_pct;
                vals.push(v);
            }
            let res = match kind {
                "min" => vals.into_iter().reduce(f32::min)?,
                "max" => vals.into_iter().reduce(f32::max)?,
                "clamp" if vals.len() == 3 => vals[1].min(vals[2]).max(vals[0]),
                _ => return None,
            };
            return res.is_finite().then_some((res, any_pct));
        }
    }
    if let Some((v, used_pct)) = crate::css::eval_css_calc_px(trimmed, Some(percent_base)) {
        return v.is_finite().then_some((v, used_pct));
    }
    if let Some(v) = parse_rem_length(trimmed, root_font_size) {
        return v.is_finite().then_some((v, false));
    }
    let len = Length::from_str(trimmed).ok()?;
    let used_pct = len.unit == LengthUnit::Percent;
    let v = resolve_length_with_font(len, percent_base, font_size);
    v.is_finite().then_some((v, used_pct))
}

fn system_language_matches_default(raw: &str) -> bool {
    raw.split(',').any(|lang| {
        let t = lang.trim();
        t.eq_ignore_ascii_case("en")
            || (t.len() >= 3
                && t.as_bytes()[..2].eq_ignore_ascii_case(b"en")
                && t.as_bytes()[2] == b'-')
    })
}

pub(crate) fn required_features_supported(raw: &str) -> bool {
    let mut tokens = raw.split_whitespace().peekable();
    if tokens.peek().is_none() {
        return false;
    }
    tokens.all(|feat| {
        matches!(
            feat,
            "http://www.w3.org/TR/SVG11/feature#SVG"
                | "http://www.w3.org/TR/SVG11/feature#SVG-static"
                | "http://www.w3.org/TR/SVG11/feature#CoreAttribute"
                | "http://www.w3.org/TR/SVG11/feature#Structure"
                | "http://www.w3.org/TR/SVG11/feature#BasicStructure"
                | "http://www.w3.org/TR/SVG11/feature#ContainerAttribute"
                | "http://www.w3.org/TR/SVG11/feature#ConditionalProcessing"
                | "http://www.w3.org/TR/SVG11/feature#Shape"
                | "http://www.w3.org/TR/SVG11/feature#Style"
                | "http://www.w3.org/TR/SVG11/feature#ViewportAttribute"
                | "http://www.w3.org/TR/SVG11/feature#BasicPaintAttribute"
                | "http://www.w3.org/TR/SVG11/feature#PaintAttribute"
                | "http://www.w3.org/TR/SVG11/feature#OpacityAttribute"
                | "http://www.w3.org/TR/SVG11/feature#GraphicsAttribute"
                | "http://www.w3.org/TR/SVG11/feature#BasicGraphicsAttribute"
                | "http://www.w3.org/TR/SVG11/feature#Gradient"
                | "http://www.w3.org/TR/SVG11/feature#Clip"
                | "http://www.w3.org/TR/SVG11/feature#BasicClip"
                | "http://www.w3.org/TR/SVG11/feature#Mask"
                | "http://www.w3.org/TR/SVG11/feature#XlinkAttribute"
                | "org.w3c.svg.static"
                | "org.w3c.dom.svg.static"
        )
    })
}

fn parse_css_transform_len(tok: &str, allow_non_px: bool) -> Option<f32> {
    let s = tok.trim().to_ascii_lowercase();
    if let Some(v) = s.strip_suffix("px") {
        let n = v.parse::<f32>().ok()?;
        return n.is_finite().then_some(n);
    }
    if allow_non_px {
        if (s.starts_with("calc(")
            || s.starts_with("min(")
            || s.starts_with("max(")
            || s.starts_with("clamp("))
            && s.ends_with(')')
        {
            return Some(0.0);
        }
        for unit in [
            "%", "rem", "em", "ex", "ch", "cm", "mm", "in", "pt", "pc", "vw", "vh", "vmin", "vmax",
        ] {
            if let Some(v) = s.strip_suffix(unit) {
                let n = v.parse::<f32>().ok()?;
                return n.is_finite().then_some(n);
            }
        }
    }
    let v = s.parse::<f32>().ok()?;
    v.is_finite().then_some(v)
}

fn parse_css_transform_angle(tok: &str) -> Option<f32> {
    let s = tok.trim().to_ascii_lowercase();
    let v = if let Some(v) = s.strip_suffix("deg") {
        v.parse::<f32>().ok()?
    } else if let Some(v) = s.strip_suffix("grad") {
        v.parse::<f32>().ok()? * 0.9
    } else if let Some(v) = s.strip_suffix("rad") {
        v.parse::<f32>().ok()?.to_degrees()
    } else if let Some(v) = s.strip_suffix("turn") {
        v.parse::<f32>().ok()? * 360.0
    } else {
        s.parse::<f32>().ok()?
    };
    v.is_finite().then_some(v)
}

fn parse_css_transform_number(tok: &str) -> Option<f32> {
    let s = tok.trim();
    let v = if let Some(pct) = s.strip_suffix('%') {
        pct.parse::<f32>().ok()? / 100.0
    } else {
        s.parse::<f32>().ok()?
    };
    v.is_finite().then_some(v)
}

fn origin_uses_viewbox(props: &HashMap<String, String>) -> bool {
    let Some(raw) = props.get("transform-origin") else {
        return false;
    };
    if props.get("transform-box").is_some_and(|tb| {
        matches!(
            tb.trim().to_ascii_lowercase().as_str(),
            "fill-box" | "content-box" | "stroke-box"
        )
    }) {
        return false;
    }
    raw.split_whitespace().any(|tok| {
        tok.ends_with('%')
            || tok.eq_ignore_ascii_case("center")
            || tok.eq_ignore_ascii_case("left")
            || tok.eq_ignore_ascii_case("right")
            || tok.eq_ignore_ascii_case("top")
            || tok.eq_ignore_ascii_case("bottom")
    })
}

fn parse_rem_length(trimmed: &str, root_fs: f32) -> Option<f32> {
    let b = trimmed.as_bytes();
    if b.len() <= 3 || !b[b.len() - 3..].eq_ignore_ascii_case(b"rem") {
        return None;
    }
    let num: f32 = trimmed[..b.len() - 3].trim().parse().ok()?;
    let v = num * root_fs;
    v.is_finite().then_some(v)
}

fn resolve_font_size_step(
    parent_fs: f32,
    root_fs: f32,
    props: &HashMap<String, String>,
) -> Option<f32> {
    if let Some(fs) = props.get("font-size")
        && !fs.eq_ignore_ascii_case("inherit")
        && !fs.eq_ignore_ascii_case("unset")
    {
        if fs.eq_ignore_ascii_case("initial") || fs.eq_ignore_ascii_case("medium") {
            return Some(16.0);
        }
        let trimmed = fs.trim();
        if trimmed.len() >= 5 && trimmed.as_bytes()[..5].eq_ignore_ascii_case(b"calc(") {
            if let Some((v, _)) = crate::css::eval_css_calc_px(trimmed, Some(parent_fs))
                && v.is_finite()
                && v >= 0.0
            {
                return Some(v);
            }
            return None;
        }
        if let Some(v) = parse_rem_length(trimmed, root_fs) {
            return (v >= 0.0).then_some(v);
        }
        if let Ok(len) = Length::from_str(trimmed) {
            let v = resolve_length_with_font(len, parent_fs, parent_fs);
            if v.is_finite() && v >= 0.0 {
                return Some(v);
            }
            return None;
        }
        // Valid CSS font-size keywords or unsupported units (e.g. `vw`, `ch`, `larger`, `small`):
        // fall back rather than silently ignoring `font-size`.
        if trimmed.eq_ignore_ascii_case("xx-small")
            || trimmed.eq_ignore_ascii_case("x-small")
            || trimmed.eq_ignore_ascii_case("small")
            || trimmed.eq_ignore_ascii_case("large")
            || trimmed.eq_ignore_ascii_case("x-large")
            || trimmed.eq_ignore_ascii_case("xx-large")
            || trimmed.eq_ignore_ascii_case("xxx-large")
            || trimmed.eq_ignore_ascii_case("smaller")
            || trimmed.eq_ignore_ascii_case("larger")
            || trimmed
                .as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_digit() || *b == b'.' || *b == b'+')
        {
            return None;
        }
    }
    Some(parent_fs)
}

fn parse_individual_css_transforms(
    props: &HashMap<String, String>,
    view_box: [f32; 4],
    font_size: f32,
) -> Option<[f32; 6]> {
    let mut mat = IDENTITY_TRANSFORM;
    if let Some(raw) = props.get("translate") {
        let t = raw.trim();
        if !t.is_empty()
            && !t.eq_ignore_ascii_case("none")
            && !t.eq_ignore_ascii_case("initial")
            && !t.eq_ignore_ascii_case("unset")
        {
            let parts: Vec<&str> = t.split_whitespace().collect();
            if parts.is_empty() || parts.len() > 2 {
                return None;
            }
            let lx = Length::from_str(parts[0]).ok()?;
            let tx = resolve_length_with_font(lx, view_box[2], font_size);
            let ty = if let Some(py) = parts.get(1) {
                let ly = Length::from_str(py).ok()?;
                resolve_length_with_font(ly, view_box[3], font_size)
            } else {
                0.0
            };
            if !tx.is_finite() || !ty.is_finite() {
                return None;
            }
            mat = mul_affine(mat, [1.0, 0.0, 0.0, 1.0, tx, ty]);
        }
    }
    if let Some(raw) = props.get("rotate") {
        let t = raw.trim();
        if !t.is_empty()
            && !t.eq_ignore_ascii_case("none")
            && !t.eq_ignore_ascii_case("initial")
            && !t.eq_ignore_ascii_case("unset")
        {
            let parts: Vec<&str> = t.split_whitespace().collect();
            if parts.len() != 1 {
                return None;
            }
            let deg = parse_css_angle_deg_str(parts[0])?;
            let (s, c) = deg.to_radians().d_sin_cos();
            mat = mul_affine(mat, [c, s, -s, c, 0.0, 0.0]);
        }
    }
    if let Some(raw) = props.get("scale") {
        let t = raw.trim();
        if !t.is_empty()
            && !t.eq_ignore_ascii_case("none")
            && !t.eq_ignore_ascii_case("initial")
            && !t.eq_ignore_ascii_case("unset")
        {
            let parts: Vec<&str> = t.split_whitespace().collect();
            if parts.is_empty() || parts.len() > 2 {
                return None;
            }
            let parse_sf = |s: &str| -> Option<f32> {
                if let Some(p) = s.strip_suffix('%') {
                    let v: f32 = p.parse().ok()?;
                    v.is_finite().then_some(v / 100.0)
                } else {
                    let v: f32 = s.parse().ok()?;
                    v.is_finite().then_some(v)
                }
            };
            let sx = parse_sf(parts[0])?;
            let sy = match parts.get(1) {
                Some(p) => parse_sf(p)?,
                None => sx,
            };
            mat = mul_affine(mat, [sx, 0.0, 0.0, sy, 0.0, 0.0]);
        }
    }
    Some(mat)
}

fn parse_css_angle_deg_str(tok: &str) -> Option<f32> {
    let s = tok.trim();
    let lower = s.to_ascii_lowercase();
    let val = if let Some(n) = lower.strip_suffix("deg") {
        n.parse::<f32>().ok()?
    } else if let Some(n) = lower.strip_suffix("grad") {
        n.parse::<f32>().ok()? * 0.9
    } else if let Some(n) = lower.strip_suffix("rad") {
        n.parse::<f32>().ok()?.to_degrees()
    } else if let Some(n) = lower.strip_suffix("turn") {
        n.parse::<f32>().ok()? * 360.0
    } else if s == "0" || s == "+0" || s == "-0" {
        0.0
    } else {
        return None;
    };
    val.is_finite().then_some(val)
}

fn parse_node_transform(
    node: Node<'_, '_>,
    props: &HashMap<String, String>,
    view_box: [f32; 4],
    font_size: f32,
) -> Option<[f32; 6]> {
    let ind_mat = parse_individual_css_transforms(props, view_box, font_size)?;
    let tf_mat = match props.get("transform") {
        Some(raw) => parse_transform_str(raw)?,
        None => IDENTITY_TRANSFORM,
    };
    let mat = mul_affine(ind_mat, tf_mat);
    let non_viewbox = props
        .get("transform-box")
        .is_some_and(|tb| !tb.eq_ignore_ascii_case("view-box"));
    if non_viewbox
        && (mat != IDENTITY_TRANSFORM
            || props.get("translate").is_some_and(|v| v.contains('%'))
            || props.get("transform").is_some_and(|v| v.contains('%')))
    {
        // Static `transform-box: fill-box` / `stroke-box` with static transform or `%` translate falls back to BakedFrames.
        return None;
    }
    if mat == IDENTITY_TRANSFORM {
        return Some(IDENTITY_TRANSFORM);
    }
    let is_root_svg =
        node.parent().is_some_and(|p| p.is_root()) && node.tag_name().name() == "svg";
    let (ox, oy) = match props.get("transform-origin") {
        Some(origin_raw) => parse_viewbox_origin(origin_raw, view_box, font_size)?,
        None if is_root_svg => (view_box[0] + view_box[2] * 0.5, view_box[1] + view_box[3] * 0.5),
        None => return Some(mat),
    };
    if ox == 0.0 && oy == 0.0 {
        Some(mat)
    } else {
        Some(mul_affine(
            mul_affine([1.0, 0.0, 0.0, 1.0, ox, oy], mat),
            [1.0, 0.0, 0.0, 1.0, -ox, -oy],
        ))
    }
}

fn parse_css_path_fn(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.len() < 7
        || !trimmed
            .get(..5)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("path("))
        || !trimmed.ends_with(')')
    {
        return None;
    }
    let inner = trimmed[5..trimmed.len() - 1].trim();
    if inner.len() >= 2
        && ((inner.starts_with('"') && inner.ends_with('"'))
            || (inner.starts_with('\'') && inner.ends_with('\'')))
    {
        Some(&inner[1..inner.len() - 1])
    } else {
        None
    }
}

fn parse_viewbox_origin(raw: &str, view_box: [f32; 4], font_size: f32) -> Option<(f32, f32)> {
    let parts: Vec<&str> = raw.split_whitespace().collect();
    if parts.is_empty() {
        return Some((0.0, 0.0));
    }
    let parse_axis = |tok: &str, min: f32, span: f32| -> Option<f32> {
        match tok.to_ascii_lowercase().as_str() {
            "center" => Some(min + span * 0.5),
            "left" | "top" => Some(min),
            "right" | "bottom" => Some(min + span),
            s if s.ends_with('%') => {
                let p: f32 = s[..s.len() - 1].parse().ok()?;
                Some(min + span * (p / 100.0))
            }
            s => {
                let len = Length::from_str(s).ok()?;
                Some(min + resolve_length_with_font(len, span, font_size))
            }
        }
    };
    let is_horiz = |s: &str| matches!(s, "left" | "right");
    let is_vert = |s: &str| matches!(s, "top" | "bottom");
    let (xt, yt) = if parts.len() == 1 {
        let p0 = parts[0].to_ascii_lowercase();
        if is_vert(&p0) {
            ("center", parts[0])
        } else {
            (parts[0], "center")
        }
    } else if parts.len() == 2 {
        let p0 = parts[0].to_ascii_lowercase();
        let p1 = parts[1].to_ascii_lowercase();
        if (is_vert(&p0) && (is_horiz(&p1) || p1 == "center"))
            || (p0 == "center" && is_horiz(&p1))
        {
            (parts[1], parts[0])
        } else if (is_vert(&p0) && is_vert(&p1))
            || (is_horiz(&p0) && is_horiz(&p1))
            || is_vert(&p0)
            || is_horiz(&p1)
        {
            return None;
        } else {
            (parts[0], parts[1])
        }
    } else {
        return None;
    };
    Some((
        parse_axis(xt, view_box[0], view_box[2])?,
        parse_axis(yt, view_box[1], view_box[3])?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles_static_lucide_path_to_vector_ir() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><path d="M12 6v6l4 2"/></svg>"##;
        let compiled = compile_svg(svg, CompileOptions::default()).expect("compile failed");
        assert!(compiled.supports_color());
        assert!(compiled.is_pure_current_color());
        assert!(!compiled.is_animated());
        assert!(compiled.flags.contains(AssetFlags::HAS_STROKE_WIDTH));
        assert_eq!(compiled.view_box, [0.0, 0.0, 24.0, 24.0]);
        let IrPayload::Vector(ref scene) = compiled.payload else {
            panic!("expected Vector payload");
        };
        assert_eq!(scene.nodes.len(), 2);
        let bytes = compiled.encode();
        let decoded = CompiledAsset::decode(&bytes).expect("decode failed");
        assert_eq!(compiled, decoded);
    }

    #[test]
    fn compiles_smil_animated_svg_to_vector_ir_tracks() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M4 12h16" stroke-dasharray="16" stroke-dashoffset="16"><animate attributeName="stroke-dashoffset" values="16;0" dur="0.4s" fill="freeze"/></path></svg>"##;
        let compiled = compile_svg(svg, CompileOptions::default()).expect("compile failed");
        assert!(compiled.is_animated());
        let IrPayload::Vector(ref scene) = compiled.payload else {
            panic!("expected Vector payload for SMIL dashoffset animation");
        };
        assert_eq!(scene.tracks.len(), 1);
        let start = scene.eval_at(compiled.view_box, 0);
        let end = scene.eval_at(compiled.view_box, 400);
        let (IrNode::Shape(s0), IrNode::Shape(s1)) = (&start.nodes[0], &end.nodes[0]) else {
            panic!("expected shape node");
        };
        assert!((s0.stroke_dashoffset - 16.0).abs() < 1e-3);
        assert!(s1.stroke_dashoffset.abs() < 1e-3);
    }

    #[test]
    fn compiles_css_keyframes_transform_to_vector_ir_tracks() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@keyframes spin{0%{transform:rotate(0deg)}100%{transform:rotate(360deg)}}.s{transform-origin:12px 12px;animation:spin 1s linear infinite}</style><rect class="s" x="6" y="6" width="12" height="12" fill="currentColor"/></svg>"##;
        let compiled = compile_svg(svg, CompileOptions::default()).expect("compile failed");
        assert!(compiled.is_animated());
        assert!(compiled.flags.contains(AssetFlags::LOOPS));
        let IrPayload::Vector(ref scene) = compiled.payload else {
            panic!("expected Vector payload for CSS spin animation");
        };
        assert_eq!(scene.tracks.len(), 1);
        let mid = scene.eval_at(compiled.view_box, 250);
        let IrNode::Shape(s) = &mid.nodes[0] else {
            panic!("expected shape");
        };
        // At 90deg around (12, 12), cos(90)=0, sin(90)=1.
        assert!(s.transform[0].abs() < 1e-3);
        assert!((s.transform[1] - 1.0).abs() < 1e-3);
    }

    #[test]
    fn falls_back_to_baked_frames_for_filter_and_no_derivatives() {
        let filter_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><filter id="f"><feGaussianBlur stdDeviation="1"/></filter></defs><circle cx="12" cy="12" r="8" filter="url(#f)" fill="#000"/></svg>"##;
        let compiled = compile_svg(filter_svg, CompileOptions::default()).expect("compile failed");
        assert!(matches!(compiled.payload, IrPayload::BakedFrames { .. }));
        assert!(compiled.needs_raster());

        let nd_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="8" fill="#123456"/></svg>"##;
        let nd = compile_svg(
            nd_svg,
            CompileOptions {
                no_derivatives: true,
                prefer_vector: true,
            },
        )
        .expect("compile ND failed");
        assert!(nd.is_no_derivatives());
        assert!(!nd.supports_color());
        let IrPayload::BakedFrames { static_svg, .. } = nd.payload else {
            panic!("ND must emit verbatim BakedFrames");
        };
        assert_eq!(static_svg, nd_svg);
    }

    #[test]
    fn decoder_limits_and_depth_caps_fall_back_cleanly_to_baked_frames() {
        // 1. > MAX_STOPS gradient stops must fall back to BakedFrames and roundtrip cleanly.
        let mut stops_svg = String::from(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><linearGradient id="g">"##,
        );
        for i in 0..1030 {
            let pct = (i as f32 / 1029.0) * 100.0;
            stops_svg.push_str(&format!(r##"<stop offset="{pct:.2}%" stop-color="#000"/>"##));
        }
        stops_svg.push_str(r##"</linearGradient></defs><rect width="24" height="24" fill="url(#g)"/></svg>"##);
        let compiled = compile_svg(&stops_svg, CompileOptions::default()).expect("compile");
        assert!(matches!(compiled.payload, IrPayload::BakedFrames { .. }));
        assert_eq!(CompiledAsset::decode(&compiled.encode()).unwrap(), compiled);

        // 2. Depth 26 nesting lowers to Vector IR; depth 65 falls back to BakedFrames.
        let make_nested = |n: usize| {
            let mut s = String::from(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">"##);
            for _ in 0..n {
                s.push_str("<g>");
            }
            s.push_str(r##"<circle cx="12" cy="12" r="8" fill="currentColor"/>"##);
            for _ in 0..n {
                s.push_str("</g>");
            }
            s.push_str("</svg>");
            s
        };
        let d26 = compile_svg(&make_nested(26), CompileOptions::default()).expect("d26");
        assert!(matches!(d26.payload, IrPayload::Vector(_)));
        let d65 = compile_svg(&make_nested(65), CompileOptions::default()).expect("d65");
        assert!(matches!(d65.payload, IrPayload::BakedFrames { .. }));
    }

    #[test]
    fn group_shape_anim_root_smil_and_use_animated_subtree_fall_back_to_baked() {
        // Group-targeted inherited `stroke-width` animation (like lucide-animated/brain).
        let group_sw = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><g><animate attributeName="stroke-width" values="2;2.25;2" dur="0.5s"/><path d="M4 12h16"/></g></svg>"##;
        let c1 = compile_svg(group_sw, CompileOptions::default()).expect("group_sw");
        assert!(matches!(c1.payload, IrPayload::BakedFrames { .. }));

        // Root `<svg>` non-viewBox SMIL animation.
        let root_op = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><animate attributeName="opacity" values="1;0.3;1" dur="1s" repeatCount="indefinite"/><circle cx="12" cy="12" r="8" fill="currentColor"/></svg>"##;
        let c2 = compile_svg(root_op, CompileOptions::default()).expect("root_op");
        assert!(matches!(c2.payload, IrPayload::BakedFrames { .. }));

        // Multiple `<use>` referencing a `<g>` containing an animated descendant.
        let use_anim = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><g id="u"><circle cx="6" cy="6" r="3" fill="currentColor"><animate attributeName="opacity" values="1;0;1" dur="1s" repeatCount="indefinite"/></circle></g></defs><use href="#u"/><use href="#u" x="10"/></svg>"##;
        let c3 = compile_svg(use_anim, CompileOptions::default()).expect("use_anim");
        assert!(matches!(c3.payload, IrPayload::BakedFrames { .. }));
    }

    #[test]
    fn discrete_smil_default_key_times_use_i_over_n() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><g><circle cx="12" cy="4" r="2" fill="currentColor"/><animateTransform attributeName="transform" type="rotate" calcMode="discrete" dur="0.75s" values="0 12 12;30 12 12;60 12 12;90 12 12;120 12 12;150 12 12;180 12 12;210 12 12;240 12 12;270 12 12;300 12 12;330 12 12" repeatCount="indefinite"/></g></svg>"##;
        let compiled = compile_svg(svg, CompileOptions::default()).expect("discrete");
        let IrPayload::Vector(ref scene) = compiled.payload else {
            panic!("expected Vector payload");
        };
        assert_eq!(scene.tracks.len(), 1);
        let kfs = &scene.tracks[0].keyframes;
        assert_eq!(kfs.len(), 12);
        // W3C SMIL discrete default keyTimes: i / 12 of 750ms, ceiled onto integer ms grid.
        assert_eq!(kfs[7].time_ms, 438);
        assert_eq!(kfs[11].time_ms, 688);
    }

    #[test]
    fn static_path_length_with_style_selector_and_clip_path_evenodd_lower_accurately() {
        // Static `[style]` selector causes resolve_path_length_dashes to skip; lower.rs must still scale pathLength.
        let pl_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>[style]{opacity:1}</style><path d="M2 12h20" pathLength="1" stroke="currentColor" stroke-width="2" stroke-dasharray="0.5 0.5" stroke-dashoffset="0.25" fill="none"/></svg>"##;
        let c1 = compile_svg(pl_svg, CompileOptions::default()).expect("pl");
        let IrPayload::Vector(ref scene) = c1.payload else {
            panic!("expected Vector");
        };
        let IrNode::Shape(ref sh) = scene.nodes[0] else {
            panic!("expected shape");
        };
        assert!((sh.stroke_dasharray[0] - 10.0).abs() < 1e-3);
        assert!((sh.stroke_dashoffset - 5.0).abs() < 1e-3);

        // `<clipPath clip-rule="evenodd">` must propagate evenodd to children.
        let cp_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><clipPath id="c" clip-rule="evenodd"><path d="M0 0h24v24H0zM6 6h12v12H6z"/></clipPath></defs><rect width="24" height="24" fill="currentColor" clip-path="url(#c)"/></svg>"##;
        let c2 = compile_svg(cp_svg, CompileOptions::default()).expect("cp");
        let IrPayload::Vector(ref scene2) = c2.payload else {
            panic!("expected Vector");
        };
        assert!(scene2.clip_paths[0].items[0].even_odd);
    }

    #[test]
    fn re_review_smil_css_use_display_and_baked_limit_regressions() {
        // 1. Competing SMIL tracks with different begin times fall back to BakedFrames.
        let competing = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect x="0" y="0" width="4" height="4" fill="currentColor"><animate attributeName="x" begin="1s" dur="2s" values="10;20"/><animate attributeName="x" begin="0s" dur="4s" values="0;4"/></rect></svg>"##;
        let c_comp = compile_svg(competing, CompileOptions::default()).expect("competing");
        assert!(matches!(c_comp.payload, IrPayload::BakedFrames { .. }));

        // 2. Multi-begin SMIL with fill="freeze" holds frozen value in the gap (t=1.5s -> x=10).
        let multi_freeze = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect x="0" y="0" width="4" height="4" fill="currentColor"><animate attributeName="x" begin="0s;2s" dur="1s" values="0;10" fill="freeze"/></rect></svg>"##;
        let c_mf = compile_svg(multi_freeze, CompileOptions::default()).expect("multi_freeze");
        let IrPayload::Vector(ref s_mf) = c_mf.payload else {
            panic!("expected Vector for multi-begin freeze");
        };
        let gap = s_mf.eval_at(c_mf.view_box, 1500);
        let IrNode::Shape(IrShape { geom: IrGeom::Rect { x, .. }, .. }) = gap.nodes[0] else {
            panic!("expected rect");
        };
        assert!((x - 10.0).abs() < 1e-3, "expected frozen x=10 at gap t=1.5s, got {x}");

        // 3. CSS `!important` static declaration must not be overridden by animation track.
        let css_imp = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@keyframes f{from{opacity:0}to{opacity:1}}rect{opacity:0.8 !important;animation:f 1s linear}</style><rect width="10" height="10" fill="currentColor"/></svg>"##;
        let c_imp = compile_svg(css_imp, CompileOptions::default()).expect("css_imp");
        let IrPayload::Vector(ref s_imp) = c_imp.payload else {
            panic!("expected Vector");
        };
        let ev_imp = s_imp.eval_at(c_imp.view_box, 500);
        let IrNode::Shape(ref sh_imp) = ev_imp.nodes[0] else {
            panic!("expected shape");
        };
        assert!((sh_imp.opacity - 0.8).abs() < 1e-3, "got opacity={}", sh_imp.opacity);

        // 4. `<use href="#shape" x="10">` with non-additive animateTransform preserves x=10.
        let use_x = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><rect id="s" width="4" height="4" fill="currentColor"/></defs><use href="#s" x="10"><animateTransform attributeName="transform" type="translate" values="0 0;4 0" dur="1s"/></use></svg>"##;
        let c_ux = compile_svg(use_x, CompileOptions::default()).expect("use_x");
        let IrPayload::Vector(ref s_ux) = c_ux.payload else {
            panic!("expected Vector");
        };
        let ev_ux = s_ux.eval_at(c_ux.view_box, 500);
        // Outer group gets tx=2, inner offset group preserves tx=10 -> total tx=12.
        let IrNode::Group(ref outer) = ev_ux.nodes[0] else {
            panic!("expected outer group");
        };
        let IrNode::Group(ref inner) = ev_ux.nodes[outer.children.start as usize] else {
            panic!("expected inner offset group");
        };
        let total = mul_affine(outer.transform, inner.transform);
        assert!((total[4] - 12.0).abs() < 1e-3, "expected total tx=12, got {}", total[4]);

        // 5. `<g display="none">` with `<set display="inline">` reveals its visible child shape.
        let disp_g = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><g display="none"><set attributeName="display" to="inline" begin="1s" dur="1s"/><circle cx="12" cy="12" r="6" fill="currentColor"/></g></svg>"##;
        let c_dg = compile_svg(disp_g, CompileOptions::default()).expect("disp_g");
        let IrPayload::Vector(ref s_dg) = c_dg.payload else {
            panic!("expected Vector");
        };
        let ev_dg = s_dg.eval_at(c_dg.view_box, 1500);
        let IrNode::Group(ref g_dg) = ev_dg.nodes[0] else {
            panic!("expected group");
        };
        let IrNode::Shape(ref child_dg) = ev_dg.nodes[g_dg.children.start as usize] else {
            panic!("expected child shape");
        };
        assert!(g_dg.visible && child_dg.visible);

        // 6. CSS `transform-box: fill-box` with animated width falls back to BakedFrames.
        let fb_anim = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 40"><style>@keyframes m{from{transform:translateX(0%)}to{transform:translateX(100%)}}rect{transform-box:fill-box;animation:m 1s linear}</style><rect width="10" height="10" fill="currentColor"><animate attributeName="width" values="10;20" dur="1s"/></rect></svg>"##;
        let c_fb = compile_svg(fb_anim, CompileOptions::default()).expect("fb_anim");
        assert!(matches!(c_fb.payload, IrPayload::BakedFrames { .. }));

        // 7. Oversized BakedFrames payload returns PayloadTooLarge instead of undecodable VA01.
        let huge = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><!--{}--><circle cx="12" cy="12" r="8"/></svg>"##,
            "a".repeat(MAX_STRING_BYTES + 16)
        );
        let err = compile_svg(
            &huge,
            CompileOptions {
                no_derivatives: true,
                prefer_vector: false,
            },
        );
        assert_eq!(err, Err(CompileError::PayloadTooLarge));

        // 8. Additive SMIL transforms with different durations/freeze fall back to BakedFrames.
        let add_diff = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="4" height="4" fill="currentColor"><animateTransform attributeName="transform" type="scale" additive="sum" begin="0s" dur="2s" values="1;2"/><animateTransform attributeName="transform" type="translate" additive="sum" begin="0s" dur="1s" values="0 0;5 0" fill="freeze"/></rect></svg>"##;
        assert!(matches!(
            compile_svg(add_diff, CompileOptions::default()).unwrap().payload,
            IrPayload::BakedFrames { .. }
        ));

        // 9. Stylesheet geometric `!important` (`width:10px !important`) blocks CSS animation.
        let geo_imp = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 40"><style>@keyframes grow{from{width:10px}to{width:30px}}rect{width:10px !important;animation:grow 1s linear}</style><rect width="10" height="10" fill="currentColor"/></svg>"##;
        let c_gi = compile_svg(geo_imp, CompileOptions::default()).expect("geo_imp");
        let IrPayload::Vector(ref s_gi) = c_gi.payload else {
            panic!("expected Vector");
        };
        assert!(s_gi.tracks.is_empty(), "geometric !important must suppress CSS width track");

        // 10. Group-targeted `visibility` animation falls back to BakedFrames so explicit visible children survive.
        let grp_vis = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><g><set attributeName="visibility" to="hidden" dur="1s"/><circle cx="12" cy="12" r="6" visibility="visible" fill="currentColor"/></g></svg>"##;
        assert!(matches!(
            compile_svg(grp_vis, CompileOptions::default()).unwrap().payload,
            IrPayload::BakedFrames { .. }
        ));

        // 11. Parent `<g transform-box="fill-box">` with animated child geometry falls back to BakedFrames.
        let parent_fb = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 200"><style>@keyframes mv{from{transform:translateX(2px)}to{transform:translateX(100%)}}g{transform-box:fill-box;animation:mv 1s linear}</style><g><rect width="50" height="20" fill="currentColor"><animate attributeName="width" values="50;150" dur="1s"/></rect></g></svg>"##;
        assert!(matches!(
            compile_svg(parent_fb, CompileOptions::default()).unwrap().payload,
            IrPayload::BakedFrames { .. }
        ));

        // 12. `<rect>` animating only `rx` without explicit `ry` falls back to BakedFrames.
        let rx_only = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="20" height="20" fill="currentColor"><animate attributeName="rx" values="0;8" dur="1s"/></rect></svg>"##;
        assert!(matches!(
            compile_svg(rx_only, CompileOptions::default()).unwrap().payload,
            IrPayload::BakedFrames { .. }
        ));

        // 13. BakedFrames static hint for monochrome adaptive animated SVG must normalize to currentColor.
        let anim_mono = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="8"><animate attributeName="opacity" values="0;1" dur="1s"/></circle></svg>"##;
        let hint_mono = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="8"/></svg>"##;
        let baked_mono = compile_svg_with_static(
            anim_mono,
            Some(hint_mono),
            CompileOptions {
                no_derivatives: false,
                prefer_vector: false,
            },
        )
        .expect("baked_mono");
        let IrPayload::BakedFrames { static_svg, .. } = baked_mono.payload else {
            panic!("expected BakedFrames");
        };
        assert!(
            static_svg.contains(vecanim_ir::BAKED_COLOR_SLOT),
            "monochrome baked static_svg must contain baked color slot: {static_svg}"
        );
    }
}
