use super::*;

// ---------------------------------------------------------------------------
// Attribute & CSS value parsers
// ---------------------------------------------------------------------------

pub(super) fn resolve_color_prop(raw: &str, current_color: IrColor) -> Option<IrColor> {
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

pub(super) fn parse_opacity(raw: &str) -> Option<f32> {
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

pub(super) fn parse_length_user_units(raw: &str) -> Option<f32> {
    let len = Length::from_str(raw.trim()).ok()?;
    if matches!(len.unit, LengthUnit::Percent | LengthUnit::Em | LengthUnit::Ex) {
        return None;
    }
    let v = resolve_length(len, 100.0);
    (v.is_finite() && v > 0.0).then_some(v)
}

pub(super) fn resolve_length(len: Length, percent_base: f32) -> f32 {
    resolve_length_with_font(len, percent_base, 16.0)
}

pub(super) fn resolve_length_with_font(len: Length, percent_base: f32, font_size: f32) -> f32 {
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

pub(super) fn parse_dash_array(raw: &str, view_box: [f32; 4], font_size: f32) -> Option<Vec<f32>> {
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
            shape.stroke_dasharray = canonicalize_dash_array(&shape.stroke_dasharray, shape.stroke_linecap);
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
            },
            IrLineCap::Round | IrLineCap::Square => {
                // Consecutive exact `(0, 0)` pairs draw identical overlapping dot caps at the same point.
                if on == 0.0
                    && off == 0.0
                    && matches!(out.as_slice(), [.., prev_on, prev_off] if *prev_on == 0.0 && *prev_off == 0.0)
                {
                    continue;
                }
                out.push(on);
                out.push(off);
            },
        }
    }
    out
}

pub(super) fn extract_url_id(raw: &str) -> Option<&str> {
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
pub(super) fn attr_href<'a>(node: Node<'a, 'a>) -> Option<&'a str> {
    node.attributes()
        .find(|a| a.namespace().is_none() && a.name() == "href")
        .map(|a| a.value())
        .or_else(|| node.attribute(("http://www.w3.org/1999/xlink", "href")))
}

pub(super) fn parse_transform_str(raw: &str) -> Option<[f32; 6]> {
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

pub(super) fn parse_svg_transform_list(raw: &str) -> Result<[f32; 6], svgtypes::Error> {
    let mut acc = IDENTITY_TRANSFORM;
    for tok in TransformListParser::from(raw) {
        let m = match tok? {
            TransformListToken::Matrix { a, b, c, d, e, f } => {
                [a as f32, b as f32, c as f32, d as f32, e as f32, f as f32]
            },
            TransformListToken::Translate { tx, ty } => [1.0, 0.0, 0.0, 1.0, tx as f32, ty as f32],
            TransformListToken::Scale { sx, sy } => [sx as f32, 0.0, 0.0, sy as f32, 0.0, 0.0],
            TransformListToken::Rotate { angle } => {
                let (s, c) = (angle as f32).to_radians().d_sin_cos();
                [c, s, -s, c, 0.0, 0.0]
            },
            TransformListToken::SkewX { angle } => {
                [1.0, 0.0, (angle as f32).to_radians().d_tan(), 1.0, 0.0, 0.0]
            },
            TransformListToken::SkewY { angle } => {
                [1.0, (angle as f32).to_radians().d_tan(), 0.0, 1.0, 0.0, 0.0]
            },
        };
        acc = mul_affine(acc, m);
    }
    Ok(acc)
}

pub(super) fn parse_css_static_transform(raw: &str) -> Option<[f32; 6]> {
    parse_css_static_transform_syntax(raw, false)
}

pub(super) fn parse_css_static_transform_syntax(raw: &str, allow_pct_len: bool) -> Option<[f32; 6]> {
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
                },
                _ => {},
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
                },
                ')' => {
                    pdepth = pdepth.saturating_sub(1);
                },
                ',' | ' ' | '\t' | '\n' | '\r' if pdepth == 0 => {
                    if let Some(s) = arg_start.take() {
                        raw_args.push(&inner[s..idx]);
                    }
                },
                _ => {
                    if arg_start.is_none() {
                        arg_start = Some(idx);
                    }
                },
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
            },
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
            },
            "translatez" if raw_args.len() == 1 => {
                let tz = parse_css_transform_len(raw_args[0], false)?;
                if tz.abs() > 1e-6 {
                    return None;
                }
                IDENTITY_TRANSFORM
            },
            "scale" if matches!(raw_args.len(), 1 | 2) => {
                let sx = parse_css_transform_number(raw_args[0])?;
                let sy = match raw_args.get(1) {
                    Some(s) => parse_css_transform_number(s)?,
                    None => sx,
                };
                [sx, 0.0, 0.0, sy, 0.0, 0.0]
            },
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
            },
            "scalez" if raw_args.len() == 1 => {
                let sz = parse_css_transform_number(raw_args[0])?;
                if sz.abs() <= 1e-9 {
                    [0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
                } else {
                    IDENTITY_TRANSFORM
                }
            },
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
            },
            "scalex" if raw_args.len() == 1 => {
                [parse_css_transform_number(raw_args[0])?, 0.0, 0.0, 1.0, 0.0, 0.0]
            },
            "scaley" if raw_args.len() == 1 => {
                [1.0, 0.0, 0.0, parse_css_transform_number(raw_args[0])?, 0.0, 0.0]
            },
            "rotate" | "rotatez" if matches!(raw_args.len(), 1 | 3) => {
                let deg = parse_css_transform_angle(raw_args[0])?;
                let (s, c) = deg.to_radians().d_sin_cos();
                let rot = [c, s, -s, c, 0.0, 0.0];
                if raw_args.len() == 3 {
                    let cx = parse_css_transform_len(raw_args[1], allow_pct_len)?;
                    let cy = parse_css_transform_len(raw_args[2], allow_pct_len)?;
                    mul_affine(mul_affine([1.0, 0.0, 0.0, 1.0, cx, cy], rot), [1.0, 0.0, 0.0, 1.0, -cx, -cy])
                } else {
                    rot
                }
            },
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
            },
            "skewx" if raw_args.len() == 1 => {
                let deg = parse_css_transform_angle(raw_args[0])?;
                [1.0, 0.0, deg.to_radians().d_tan(), 1.0, 0.0, 0.0]
            },
            "skewy" if raw_args.len() == 1 => {
                let deg = parse_css_transform_angle(raw_args[0])?;
                [1.0, deg.to_radians().d_tan(), 0.0, 1.0, 0.0, 0.0]
            },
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
            },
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
            },
            _ => return None,
        };
        acc = mul_affine(acc, m);
        rest = rest[close + 1..].trim();
    }
    Some(acc)
}

pub(super) fn split_css_func_args(inner: &str) -> Vec<&str> {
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
            },
            _ => {},
        }
    }
    let tail = inner[start..].trim();
    if !tail.is_empty() || !out.is_empty() {
        out.push(tail);
    }
    out
}

pub(super) fn eval_css_length_expr(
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

pub(super) fn system_language_matches_default(raw: &str) -> bool {
    raw.split(',').any(|lang| {
        let t = lang.trim();
        t.eq_ignore_ascii_case("en")
            || (t.len() >= 3 && t.as_bytes()[..2].eq_ignore_ascii_case(b"en") && t.as_bytes()[2] == b'-')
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

pub(super) fn parse_css_transform_len(tok: &str, allow_non_px: bool) -> Option<f32> {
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

pub(super) fn parse_css_transform_angle(tok: &str) -> Option<f32> {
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

pub(super) fn parse_css_transform_number(tok: &str) -> Option<f32> {
    let s = tok.trim();
    let v = if let Some(pct) = s.strip_suffix('%') {
        pct.parse::<f32>().ok()? / 100.0
    } else {
        s.parse::<f32>().ok()?
    };
    v.is_finite().then_some(v)
}

pub(super) fn origin_uses_viewbox(props: &HashMap<String, String>) -> bool {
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

pub(super) fn parse_rem_length(trimmed: &str, root_fs: f32) -> Option<f32> {
    let b = trimmed.as_bytes();
    if b.len() <= 3 || !b[b.len() - 3..].eq_ignore_ascii_case(b"rem") {
        return None;
    }
    let num: f32 = trimmed[..b.len() - 3].trim().parse().ok()?;
    let v = num * root_fs;
    v.is_finite().then_some(v)
}

pub(super) fn resolve_font_size_step(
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

pub(super) fn parse_individual_css_transforms(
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

pub(super) fn parse_css_angle_deg_str(tok: &str) -> Option<f32> {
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

pub(super) fn parse_node_transform(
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
    let is_root_svg = node.parent().is_some_and(|p| p.is_root()) && node.tag_name().name() == "svg";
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

pub(super) fn parse_css_path_fn(raw: &str) -> Option<&str> {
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

pub(super) fn parse_viewbox_origin(raw: &str, view_box: [f32; 4], font_size: f32) -> Option<(f32, f32)> {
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
            },
            s => {
                let len = Length::from_str(s).ok()?;
                Some(min + resolve_length_with_font(len, span, font_size))
            },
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
        if (is_vert(&p0) && (is_horiz(&p1) || p1 == "center")) || (p0 == "center" && is_horiz(&p1)) {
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
