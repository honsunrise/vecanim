//! AOT SVG-to-`VA01` scene graph & animation lowering pass.

use crate::math::DetFloat;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::str::FromStr;

use roxmltree::{Document, Node, NodeId};
use svgtypes::{
    Length, LengthUnit, Paint, PaintFallback, PaintOrder, PaintOrderKind, PathParser, PathSegment,
    PointsParser, TransformListParser, TransformListToken, ViewBox,
};
use vecanim_ir::{
    AssetFlags, CompiledAsset, IDENTITY_TRANSFORM, IrAnimHeader, IrClipItem, IrClipPath, IrColor, IrGeom,
    IrGradient, IrGradientKind, IrGradientStop, IrGroup, IrLineCap, IrLineJoin, IrMask, IrNode, IrPaint,
    IrPathCmd, IrPayload, IrScene, IrShape, IrSpreadMethod, MAX_CLIP_ITEMS, MAX_FRAMES, MAX_STOPS,
    MAX_STRING_BYTES, MAX_TREE_DEPTH, mul_affine,
};

use crate::css::{
    CssNamespaces, CssSheetItem, is_grouping_at_rule, is_unconditional_media_prelude, parse_css_decls,
    parse_namespace_rule, parse_stylesheet_items, split_css_selector_list,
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
    /// Input Rig / Inochi2D `.inp` puppet is malformed or uses an unsupported texture format.
    InvalidRig(String),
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
            Self::InvalidRig(msg) => write!(f, "Rig/Inochi2D error: {msg}"),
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
    compile_svg_inner(raw_svg, static_hint, opts, true)
}

pub(crate) fn compile_svg_preserve_colors(raw_svg: &str) -> Result<CompiledAsset, CompileError> {
    compile_svg_inner(raw_svg, None, CompileOptions::default(), false)
}

pub(super) fn compile_svg_inner(
    raw_svg: &str,
    static_hint: Option<&str>,
    opts: CompileOptions,
    normalize_mono: bool,
) -> Result<CompiledAsset, CompileError> {
    if opts.no_derivatives {
        return compile_no_derivatives(raw_svg, static_hint);
    }
    let trimmed = raw_svg.trim();

    let resolved_cow = svg::resolve_css_var_fallbacks(trimmed);
    let with_xmlns = svg::ensure_svg_xmlns(resolved_cow.as_ref());
    let work_base = svg::ensure_view_box(with_xmlns.as_ref());

    let supports_color = svg::supports_color_adaptive(&work_base);
    let normalized = if normalize_mono && supports_color && !svg::has_current_color(&work_base) {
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
        if scene.masks.is_empty() {
            flags.remove(AssetFlags::NEEDS_RASTER);
        } else {
            flags.insert(AssetFlags::NEEDS_RASTER);
        }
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
        if let Some((h, frames)) = svg_anim::inspect_full_anim_header_and_frames(&normalized, static_hint) {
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

pub(super) fn compile_no_derivatives(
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
        if let Some((h, frames)) = svg_anim::inspect_full_anim_header_and_frames(raw_svg, static_hint) {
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

pub(super) fn build_baked_static_svg(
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
        },
        vecanim_ir::RestAnchor::LoopPhase(phase) => {
            let dur = (header.spec.duration_ms() / 1000.0).max(0.05);
            let offset_secs = header.loop_steady_offset_ms as f32 / 1000.0;
            svg_anim::sample_svg_at(raw_svg, offset_secs + phase * dur, None)
        },
        vecanim_ir::RestAnchor::Start => svg_anim::sample_svg_at(raw_svg, 0.0, None),
    }
}

pub(super) fn extract_root_geometry(root: Node<'_, '_>) -> ([f32; 4], Option<f32>, Option<f32>) {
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

pub(super) fn is_css_style_element(node: Node<'_, '_>) -> bool {
    if node.tag_name().name() != "style"
        || !matches!(node.tag_name().namespace(), None | Some("http://www.w3.org/2000/svg"))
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

pub(super) fn has_any_stroked_element(doc: &Document<'_>) -> bool {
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

pub(super) fn css_items_have_stroke(items: &[CssSheetItem<'_>], depth: usize) -> bool {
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
            },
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
            },
            _ => {},
        }
    }
    false
}

mod path_and_css;
mod tree;
mod values;

pub(crate) use self::path_and_css::{parse_ir_path_cmds, parse_ir_solid_color};
use self::tree::*;
use self::values::*;
pub(crate) use self::values::{canonicalize_static_dashes, required_features_supported};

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
        stops_svg
            .push_str(r##"</linearGradient></defs><rect width="24" height="24" fill="url(#g)"/></svg>"##);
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
        let IrNode::Shape(IrShape {
            geom: IrGeom::Rect { x, .. },
            ..
        }) = gap.nodes[0]
        else {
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
