use super::values::*;
use super::*;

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
pub(super) fn push_deterministic_arc_cubics(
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
        if prev_was_close && !matches!(seg, PathSegment::MoveTo { .. } | PathSegment::ClosePath { .. }) {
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
            },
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
            },
            PathSegment::HorizontalLineTo { abs, mut x } => {
                if !abs {
                    x += prev_x;
                }
                cmds.push(IrPathCmd::LineTo(x as f32, prev_y as f32));
                prev_x = x;
                prev_was_close = false;
                prev_seg = seg;
            },
            PathSegment::VerticalLineTo { abs, mut y } => {
                if !abs {
                    y += prev_y;
                }
                cmds.push(IrPathCmd::LineTo(prev_x as f32, y as f32));
                prev_y = y;
                prev_was_close = false;
                prev_seg = seg;
            },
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
            },
            PathSegment::SmoothCurveTo {
                abs,
                mut x2,
                mut y2,
                mut x,
                mut y,
            } => {
                let (x1, y1) = match prev_seg {
                    PathSegment::CurveTo { x2, y2, x, y, .. }
                    | PathSegment::SmoothCurveTo { x2, y2, x, y, .. } => (x * 2.0 - x2, y * 2.0 - y2),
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
            },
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
            },
            PathSegment::SmoothQuadratic { abs, mut x, mut y } => {
                let (x1, y1) = match prev_seg {
                    PathSegment::Quadratic { x1, y1, x, y, .. } => (x * 2.0 - x1, y * 2.0 - y1),
                    PathSegment::SmoothQuadratic { x, y, .. } => (x * 2.0 - prev_tx, y * 2.0 - prev_ty),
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
            },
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
            },
            PathSegment::ClosePath { .. } => {
                if !prev_was_close {
                    cmds.push(IrPathCmd::Close);
                }
                prev_x = prev_mx;
                prev_y = prev_my;
                prev_was_close = true;
                prev_seg = seg;
            },
        }
    }
    Some(cmds)
}

// ---------------------------------------------------------------------------
// Static CSS cascade for vector lowering
// ---------------------------------------------------------------------------

pub(super) struct StaticCssRule {
    pub(super) selectors: Vec<String>,
    pub(super) namespaces: Option<CssNamespaces>,
    pub(super) decls: Vec<(String, String, bool)>,
}

pub(super) fn collect_static_css_rules(doc: &Document<'_>) -> Option<Vec<StaticCssRule>> {
    let mut rules = Vec::new();
    for node in doc
        .descendants()
        .filter(|n| n.is_element() && is_css_style_element(*n))
    {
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

pub(super) const MAX_CSS_NESTING_DEPTH: usize = 64;

pub(super) fn collect_css_items_recursive(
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
            CssSheetItem::AtRule { name, prelude, block } => {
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
                    if name.eq_ignore_ascii_case("media") && !is_unconditional_media_prelude(prelude) {
                        continue;
                    }
                    if let Some(inner) = block {
                        collect_css_items_recursive(inner, ns, out, depth + 1)?;
                    }
                }
            },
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
            },
        }
    }
    Some(())
}

pub(super) fn resolve_element_props(node: Node<'_, '_>, rules: &[StaticCssRule]) -> HashMap<String, String> {
    resolve_element_props_in_shadow(node, rules, None)
}

pub(super) fn resolve_element_props_in_shadow(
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

pub(super) fn is_css_math_length(t: &str) -> bool {
    let lower = t.trim().to_ascii_lowercase();
    (lower.starts_with("calc(")
        || lower.starts_with("min(")
        || lower.starts_with("max(")
        || lower.starts_with("clamp("))
        && lower.ends_with(')')
}

pub(super) fn is_valid_css_decl_value(name: &str, val: &str) -> bool {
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
        "fill-rule" | "clip-rule" => t.eq_ignore_ascii_case("evenodd") || t.eq_ignore_ascii_case("nonzero"),
        "visibility" => {
            t.eq_ignore_ascii_case("visible")
                || t.eq_ignore_ascii_case("hidden")
                || t.eq_ignore_ascii_case("collapse")
        },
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
        },
        "stroke-linecap" => {
            t.eq_ignore_ascii_case("butt")
                || t.eq_ignore_ascii_case("round")
                || t.eq_ignore_ascii_case("square")
        },
        "stroke-linejoin" => {
            t.eq_ignore_ascii_case("miter")
                || t.eq_ignore_ascii_case("round")
                || t.eq_ignore_ascii_case("bevel")
        },
        "stroke-miterlimit" => t.parse::<f32>().ok().is_some_and(|v| v.is_finite() && v >= 1.0),
        "stroke-width" => {
            let is_math = is_css_math_length(t);
            eval_css_length_expr(t, 100.0, 16.0, 16.0, 0).is_some_and(|(v, pct)| is_math || pct || v >= 0.0)
        },
        "width" | "height" | "rx" | "ry" | "r" => {
            if name != "r" && t.eq_ignore_ascii_case("auto") {
                true
            } else {
                let is_math = is_css_math_length(t);
                eval_css_length_expr(t, 100.0, 16.0, 16.0, 0)
                    .is_some_and(|(v, pct)| is_math || pct || v >= 0.0)
            }
        },
        "x" | "y" | "cx" | "cy" | "stroke-dashoffset" => {
            eval_css_length_expr(t, 100.0, 16.0, 16.0, 0).is_some()
        },
        "transform" => {
            t.eq_ignore_ascii_case("none")
                || parse_css_static_transform_syntax(t, true).is_some()
                || parse_svg_transform_list(t).is_ok()
        },
        _ => true,
    }
}
