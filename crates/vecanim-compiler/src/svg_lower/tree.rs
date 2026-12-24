use super::path_and_css::*;
use super::values::*;
use super::*;

#[derive(Clone, Debug)]
pub(super) struct InheritedStyle {
    pub(super) color: IrColor,
    pub(super) fill: IrPaint,
    pub(super) fill_is_current_color: bool,
    pub(super) fill_opacity: f32,
    pub(super) fill_rule_evenodd: bool,
    pub(super) stroke: IrPaint,
    pub(super) stroke_is_current_color: bool,
    pub(super) stroke_opacity: f32,
    pub(super) stroke_width: f32,
    pub(super) stroke_linecap: IrLineCap,
    pub(super) stroke_linejoin: IrLineJoin,
    pub(super) stroke_miterlimit: f32,
    pub(super) stroke_dasharray: Vec<f32>,
    pub(super) stroke_dashoffset: f32,
    pub(super) paint_order_stroke_first: bool,
    pub(super) visible: bool,
    pub(super) parent_opacity: f32,
    pub(super) font_size: f32,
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

pub(super) enum TempNode {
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

pub(super) struct TempMask {
    pub(super) alpha_mask: bool,
    pub(super) mask_units_user_space: bool,
    pub(super) content_units_user_space: bool,
    pub(super) bounds: Option<[f32; 4]>,
    pub(super) children: Vec<TempNode>,
}

pub(super) struct LowerCtx<'a> {
    pub(super) css_rules: Vec<StaticCssRule>,
    pub(super) by_id: HashMap<&'a str, Node<'a, 'a>>,
    pub(super) view_box: [f32; 4],
    pub(super) gradients: Vec<IrGradient>,
    pub(super) gradient_ids: HashMap<(String, [u32; 4]), u16>,
    pub(super) clip_paths: Vec<IrClipPath>,
    pub(super) clip_ids: HashMap<(String, [u32; 4]), u16>,
    pub(super) masks: Vec<TempMask>,
    pub(super) mask_ids: HashMap<(String, Option<bool>, [u32; 4]), u16>,
    pub(super) mask_building: HashSet<String>,
    pub(super) use_stack: Vec<NodeId>,
    pub(super) has_stroke: bool,
    pub(super) animated_node_ids: HashSet<NodeId>,
    /// Static `(visibility_hidden, display_none)` flags per element for animation conflict checks.
    pub(super) node_vis_flags: HashMap<NodeId, (bool, bool)>,
    /// True whenever any actually-lowered element, paint, or mask resolved a viewBox-relative `%` length.
    pub(super) uses_viewbox_pct: bool,
    /// Computed `font-size` in user units for the element currently being lowered (used by `em`/`ex`).
    pub(super) current_font_size: f32,
    /// Computed `font-size` of the root `<svg>` element (used by `rem`).
    pub(super) root_font_size: f32,
}

impl<'a> LowerCtx<'a> {
    pub(super) fn resolve_paint_with_cc(
        &mut self,
        raw: &str,
        current_color: IrColor,
    ) -> Option<(IrPaint, bool)> {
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
                            Some(PaintFallback::CurrentColor) => Some((IrPaint::Solid(current_color), true)),
                            Some(PaintFallback::Color(c)) => {
                                Some((IrPaint::Solid(IrColor::rgba(c.red, c.green, c.blue, c.alpha)), false))
                            },
                            None => Some((IrPaint::None, false)),
                        }
                    }
                } else if let Some(target) = self.by_id.get(id)
                    && matches!(target.tag_name().name(), "pattern" | "linearGradient" | "radialGradient")
                {
                    None
                } else {
                    match fallback {
                        Some(PaintFallback::None) => Some((IrPaint::None, false)),
                        Some(PaintFallback::CurrentColor) => Some((IrPaint::Solid(current_color), true)),
                        Some(PaintFallback::Color(c)) => {
                            Some((IrPaint::Solid(IrColor::rgba(c.red, c.green, c.blue, c.alpha)), false))
                        },
                        None => None,
                    }
                }
            },
            Paint::Inherit | Paint::ContextFill | Paint::ContextStroke => None,
        }
    }

    pub(super) fn inherited_color_for_node(&self, node: Node<'a, 'a>) -> IrColor {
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

    pub(super) fn ensure_gradient(&mut self, id: &str) -> Option<u16> {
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
            if parent.tag_name().name() != "linearGradient" && parent.tag_name().name() != "radialGradient" {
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

        let find_attr = |name: &str| -> Option<&'a str> { chain.iter().find_map(|n| n.attribute(name)) };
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

        let user_space_on_use =
            find_attr("gradientUnits").is_some_and(|u| u.trim().eq_ignore_ascii_case("userSpaceOnUse"));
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
                if !raw.trim().eq_ignore_ascii_case("none") && parse_svg_transform_list(raw.trim()).is_ok() {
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
                && matches!(c.tag_name().namespace(), None | Some("http://www.w3.org/2000/svg"))
        };
        let stop_owner = chain.iter().copied().find(|n| n.children().any(is_svg_stop));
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
                    },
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
                    },
                    Some(c) => resolve_color_prop(c, stop_current).unwrap_or(IrColor::rgba(0, 0, 0, 255)),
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

    pub(super) fn ensure_clip_path(&mut self, id: &str) -> Option<u16> {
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
        if cp_props
            .get("clip-path")
            .is_some_and(|v| !v.eq_ignore_ascii_case("none"))
        {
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

    pub(super) fn collect_clip_items(
        &mut self,
        node: Node<'a, 'a>,
        parent_tf: [f32; 6],
        inherited_evenodd: bool,
        inherited_visible: bool,
        inherited_font_size: f32,
        out: &mut Vec<IrClipItem>,
    ) -> Option<()> {
        if !matches!(node.tag_name().namespace(), None | Some("http://www.w3.org/2000/svg")) {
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
        if props
            .get("display")
            .is_some_and(|v| v.eq_ignore_ascii_case("none"))
        {
            return Some(());
        }
        let visible = match props.get("visibility").map(String::as_str) {
            Some(v) if v.eq_ignore_ascii_case("hidden") || v.eq_ignore_ascii_case("collapse") => false,
            Some(v) if v.eq_ignore_ascii_case("visible") || v.eq_ignore_ascii_case("initial") => true,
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
            Some(s) if s.eq_ignore_ascii_case("nonzero") || s.eq_ignore_ascii_case("initial") => false,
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
            },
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

    pub(super) fn ensure_mask(&mut self, id: &str, mask_mode_override: Option<bool>) -> Option<u16> {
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
            let mut parse_mask_coord = |attr: &str, default_user: f32, default_bbox: f32, span: f32| {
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
            let mut ancestors: Vec<Node<'a, 'a>> = node.ancestors().filter(|n| n.is_element()).collect();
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
                    },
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

    pub(super) fn resolve_node_font_size(&self, node: Node<'a, 'a>) -> f32 {
        let mut fs = 16.0f32;
        let ancestors: Vec<Node<'a, 'a>> = node.ancestors().filter(|n| n.is_element()).collect();
        for (idx, anc) in ancestors.into_iter().rev().enumerate() {
            let props = resolve_element_props(anc, &self.css_rules);
            let rem_base = if idx == 0 { 16.0 } else { self.root_font_size };
            fs = resolve_font_size_step(fs, rem_base, &props).unwrap_or(fs);
        }
        fs
    }

    pub(super) fn apply_inherited(
        &mut self,
        parent: &InheritedStyle,
        props: &HashMap<String, String>,
    ) -> Option<InheritedStyle> {
        self.apply_inherited_with_root(parent, props, false)
    }

    pub(super) fn apply_inherited_with_root(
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
                let diag = (self.view_box[2].d_hypot(self.view_box[3])) * std::f32::consts::FRAC_1_SQRT_2;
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
                st.stroke_dasharray = parse_dash_array(da, self.view_box, self.current_font_size)?;
            }
        }
        if let Some(doff) = props.get("stroke-dashoffset")
            && !doff.eq_ignore_ascii_case("inherit")
            && !doff.eq_ignore_ascii_case("unset")
        {
            if doff.eq_ignore_ascii_case("initial") {
                st.stroke_dashoffset = 0.0;
            } else {
                let diag = (self.view_box[2].d_hypot(self.view_box[3])) * std::f32::consts::FRAC_1_SQRT_2;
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

    pub(super) fn parse_length_str_vb(&mut self, raw: &str, percent_base: f32) -> Option<f32> {
        let (v, used_pct) =
            eval_css_length_expr(raw.trim(), percent_base, self.current_font_size, self.root_font_size, 0)?;
        if used_pct {
            self.uses_viewbox_pct = true;
        }
        v.is_finite().then_some(v)
    }

    pub(super) fn parse_attr_length_vb(
        &mut self,
        node: Node<'a, 'a>,
        attr: &str,
        percent_base: f32,
    ) -> Option<f32> {
        let raw = node.attribute(attr)?.trim();
        self.parse_length_str_vb(raw, percent_base)
    }

    pub(super) fn parse_geom_length_vb(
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

    pub(super) fn lower_shape_geom(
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
            },
            "rect" => {
                let x = self.parse_geom_length_vb(node, props, "x", vb_w)?.unwrap_or(0.0);
                let y = self.parse_geom_length_vb(node, props, "y", vb_h)?.unwrap_or(0.0);
                let w = self
                    .parse_geom_length_vb(node, props, "width", vb_w)?
                    .unwrap_or(0.0)
                    .max(0.0);
                let h = self
                    .parse_geom_length_vb(node, props, "height", vb_h)?
                    .unwrap_or(0.0)
                    .max(0.0);
                let rx_opt = self
                    .parse_geom_length_vb(node, props, "rx", vb_w)?
                    .map(|v| v.max(0.0));
                let ry_opt = self
                    .parse_geom_length_vb(node, props, "ry", vb_h)?
                    .map(|v| v.max(0.0));
                let (rx, ry) = match (rx_opt, ry_opt) {
                    (Some(rx), Some(ry)) => (rx, ry),
                    (Some(rx), None) => (rx, rx),
                    (None, Some(ry)) => (ry, ry),
                    (None, None) => (0.0, 0.0),
                };
                Some(Some(IrGeom::Rect { x, y, w, h, rx, ry }))
            },
            "circle" => {
                let cx = self.parse_geom_length_vb(node, props, "cx", vb_w)?.unwrap_or(0.0);
                let cy = self.parse_geom_length_vb(node, props, "cy", vb_h)?.unwrap_or(0.0);
                let r = self
                    .parse_geom_length_vb(node, props, "r", diag)?
                    .unwrap_or(0.0)
                    .max(0.0);
                Some(Some(IrGeom::Circle { cx, cy, r }))
            },
            "ellipse" => {
                let cx = self.parse_geom_length_vb(node, props, "cx", vb_w)?.unwrap_or(0.0);
                let cy = self.parse_geom_length_vb(node, props, "cy", vb_h)?.unwrap_or(0.0);
                // SVG 2 §10.4: negative `rx` / `ry` is invalid and resolves to `auto` (the other axis).
                let rx_opt = self
                    .parse_geom_length_vb(node, props, "rx", vb_w)?
                    .filter(|&v| v >= 0.0);
                let ry_opt = self
                    .parse_geom_length_vb(node, props, "ry", vb_h)?
                    .filter(|&v| v >= 0.0);
                let (rx, ry) = match (rx_opt, ry_opt) {
                    (Some(a), Some(b)) => (a, b),
                    (Some(a), None) => (a, a),
                    (None, Some(b)) => (b, b),
                    (None, None) => (0.0, 0.0),
                };
                Some(Some(IrGeom::Ellipse { cx, cy, rx, ry }))
            },
            "line" => {
                let x1 = self.parse_attr_length_vb(node, "x1", vb_w).unwrap_or(0.0);
                let y1 = self.parse_attr_length_vb(node, "y1", vb_h).unwrap_or(0.0);
                let x2 = self.parse_attr_length_vb(node, "x2", vb_w).unwrap_or(0.0);
                let y2 = self.parse_attr_length_vb(node, "y2", vb_h).unwrap_or(0.0);
                Some(Some(IrGeom::Line { x1, y1, x2, y2 }))
            },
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
            },
            _ => Some(None),
        }
    }

    pub(super) fn subtree_has_animation(&self, node: Node<'a, 'a>, depth: u8) -> bool {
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
                && self.subtree_has_animation(target, depth + 1)
            {
                return true;
            }
        }
        false
    }

    pub(super) fn lower_element(
        &mut self,
        node: Node<'a, 'a>,
        parent: &InheritedStyle,
        depth: u8,
    ) -> Option<Option<TempNode>> {
        if depth >= MAX_TREE_DEPTH {
            return None;
        }
        if !matches!(node.tag_name().namespace(), None | Some("http://www.w3.org/2000/svg")) {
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
        let result =
            self.lower_element_with_style(node, tag, parent, &props, display_none, is_anim_target, depth);
        self.current_font_size = prev_fs;
        result
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn lower_element_with_style(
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
            && props
                .get("visibility")
                .is_some_and(|v| v.eq_ignore_ascii_case("hidden") || v.eq_ignore_ascii_case("collapse"))
        {
            return None;
        }
        if is_anim_target {
            self.node_vis_flags.insert(node.id(), (!st.visible, display_none));
        }
        let opacity = match props.get("opacity").map(String::as_str) {
            Some(s) if s.trim().eq_ignore_ascii_case("inherit") => parent.parent_opacity,
            Some(s) if s.trim().eq_ignore_ascii_case("initial") || s.trim().eq_ignore_ascii_case("unset") => {
                1.0
            },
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
            },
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
            },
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
            },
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
            },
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
            },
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
            },
        }
    }
}

pub(super) fn try_lower_vector(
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
            if matches!(tag, "animate" | "animateTransform" | "animateMotion" | "animateColor" | "set") {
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
        },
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
pub(super) fn flatten_children(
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
            },
            TempNode::Shape { source_id, shape } => {
                if let Some(sid) = source_id {
                    node_map.entry(sid).or_insert(idx as u32);
                }
                out.push(IrNode::Shape(shape));
            },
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
