use super::props::*;
use super::*;

#[derive(Clone)]
pub(super) struct TrimSpec {
    pub(super) start: ScalarProp,
    pub(super) end: ScalarProp,
    pub(super) offset: ScalarProp,
    pub(super) individually: bool,
    pub(super) geom_count: usize,
    pub(super) subgroup_count: usize,
    pub(super) item_idx: usize,
    pub(super) ext_before_geoms: Vec<LoweredGeom>,
    pub(super) ext_after_geoms: Vec<LoweredGeom>,
}

pub(super) fn collect_shape_items_geoms(items: &[Value], depth: u8, out: &mut Vec<LoweredGeom>) {
    if depth > 16 {
        return;
    }
    for item in items {
        if item.get("hd").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(ty) = item.get("ty").and_then(Value::as_str) else {
            continue;
        };
        if ty == "gr" {
            if let Some(sub) = item.get("it").and_then(Value::as_array) {
                collect_shape_items_geoms(sub, depth + 1, out);
            }
        } else if let Some(g) = parse_shape_geom_item(ty, item) {
            out.push(g);
        }
    }
}

pub(super) fn parse_static_full_opacity_tr(tr_val: Option<&Value>) -> Option<[f32; 6]> {
    let Some(ks) = tr_val else {
        return Some(IDENTITY_TRANSFORM);
    };
    let op = parse_scalar_prop(ks.get("o"), 100.0);
    if op.is_animated() || (op.initial() * 0.01) < 0.9999 {
        return None;
    }
    let anchor = parse_vec2_prop(ks.get("a"), [0.0, 0.0]);
    let (pos, pos_sep) = parse_position_prop(ks.get("p"));
    let scale = parse_vec2_prop(ks.get("s"), [100.0, 100.0]);
    let rot = parse_scalar_prop(ks.get("r").or_else(|| ks.get("rz")), 0.0);
    let skew = parse_scalar_prop(ks.get("sk"), 0.0);
    let skew_axis = parse_scalar_prop(ks.get("sa"), 0.0);
    if anchor.is_animated()
        || pos.is_animated()
        || pos_sep
            .as_ref()
            .is_some_and(|(x, y)| x.is_animated() || y.is_animated())
        || scale.is_animated()
        || rot.is_animated()
        || skew.is_animated()
        || skew_axis.is_animated()
    {
        return None;
    }
    let p0 = match &pos_sep {
        Some((px, py)) => [px.initial(), py.initial()],
        None => pos.initial(),
    };
    Some(compose_lottie_matrix(
        p0,
        rot.initial(),
        skew.initial(),
        skew_axis.initial(),
        scale.initial(),
        anchor.initial(),
    ))
}

pub(super) fn transform_path_cmds(cmds: &[IrPathCmd], m: [f32; 6]) -> Vec<IrPathCmd> {
    let pt = |x: f32, y: f32| (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]);
    cmds.iter()
        .map(|cmd| match *cmd {
            IrPathCmd::MoveTo(x, y) => {
                let (nx, ny) = pt(x, y);
                IrPathCmd::MoveTo(nx, ny)
            },
            IrPathCmd::LineTo(x, y) => {
                let (nx, ny) = pt(x, y);
                IrPathCmd::LineTo(nx, ny)
            },
            IrPathCmd::QuadTo(x1, y1, x, y) => {
                let (nx1, ny1) = pt(x1, y1);
                let (nx, ny) = pt(x, y);
                IrPathCmd::QuadTo(nx1, ny1, nx, ny)
            },
            IrPathCmd::CubicTo(x1, y1, x2, y2, x, y) => {
                let (nx1, ny1) = pt(x1, y1);
                let (nx2, ny2) = pt(x2, y2);
                let (nx, ny) = pt(x, y);
                IrPathCmd::CubicTo(nx1, ny1, nx2, ny2, nx, ny)
            },
            IrPathCmd::Close => IrPathCmd::Close,
        })
        .collect()
}

pub(super) fn transform_lowered_geom(mut g: LoweredGeom, tf: [f32; 6]) -> Option<LoweredGeom> {
    if tf == IDENTITY_TRANSFORM {
        return Some(g);
    }
    if g.geom_anim.is_some() {
        return None;
    }
    let mut cmds = Vec::new();
    append_geom_as_path_cmds(&g.geom, &mut cmds);
    if cmds.len() > MAX_CMDS {
        return None;
    }
    g.geom = IrGeom::Path(transform_path_cmds(&cmds, tf));
    if let Some(kfs) = g.morph {
        g.morph = Some(
            kfs.into_iter()
                .map(|kf| Kf {
                    frame: kf.frame,
                    value: transform_path_cmds(&kf.value, tf),
                    easing: kf.easing,
                })
                .collect(),
        );
    }
    Some(g)
}

pub(super) fn try_flatten_subgroup_geoms(
    sub_items: &[Value],
    tr_val: Option<&Value>,
    parent_tf: [f32; 6],
    depth: u8,
) -> Option<Vec<LoweredGeom>> {
    if depth > MAX_TREE_DEPTH {
        return None;
    }
    let local_tf = parse_static_full_opacity_tr(tr_val)?;
    let tf = mul_affine(parent_tf, local_tf);
    let mut out = Vec::new();
    for item in sub_items {
        if item.get("hd").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(ty) = item.get("ty").and_then(Value::as_str) else {
            continue;
        };
        match ty {
            "gr" => {
                if let Some(nested) = item.get("it").and_then(Value::as_array) {
                    let nested_tr = nested
                        .iter()
                        .find(|it| it.get("ty").and_then(Value::as_str) == Some("tr"));
                    let mut nested_geoms =
                        try_flatten_subgroup_geoms(nested.as_slice(), nested_tr, tf, depth + 1)?;
                    out.append(&mut nested_geoms);
                }
            },
            "sh" | "rc" | "el" | "sr" => {
                if let Some(g) = parse_shape_geom_item(ty, item) {
                    out.push(transform_lowered_geom(g, tf)?);
                }
            },
            "tm" => {
                let tm = TrimSpec {
                    start: parse_scalar_prop(item.get("s"), 0.0),
                    end: parse_scalar_prop(item.get("e"), 100.0),
                    offset: parse_scalar_prop(item.get("o"), 0.0),
                    individually: item.get("m").and_then(Value::as_i64) == Some(2),
                    geom_count: out.len(),
                    subgroup_count: 0,
                    item_idx: usize::MAX,
                    ext_before_geoms: Vec::new(),
                    ext_after_geoms: Vec::new(),
                };
                if trim_static_zero_or_full_pct(&tm) != Some(TrimRegime::Full) {
                    return None;
                }
            },
            _ => {},
        }
    }
    Some(out)
}

pub(super) fn parse_shape_geom_item(ty: &str, item: &Value) -> Option<LoweredGeom> {
    match ty {
        "sh" => {
            let mut g = parse_bezier_geom(item.get("ks"))?;
            g.ccw = item.get("d").and_then(Value::as_i64) == Some(3);
            Some(g)
        },
        "rc" => {
            let p = parse_vec2_prop(item.get("p"), [0.0, 0.0]);
            let s = parse_vec2_prop(item.get("s"), [0.0, 0.0]);
            let r = parse_scalar_prop(item.get("r"), 0.0);
            let ccw = item.get("d").and_then(Value::as_i64) == Some(3);
            let [cx, cy] = p.initial();
            let [w, h] = s.initial();
            let rad = r.initial().clamp(0.0, (w.min(h) * 0.5).max(0.0));
            let anim = if p.is_animated() || s.is_animated() || r.is_animated() {
                Some(GeomAnim::Rect { p, s, r })
            } else {
                None
            };
            Some(LoweredGeom {
                geom: IrGeom::Rect {
                    x: cx - w * 0.5,
                    y: cy - h * 0.5,
                    w: w.max(0.0),
                    h: h.max(0.0),
                    rx: rad,
                    ry: rad,
                },
                morph: None,
                geom_anim: anim,
                ccw,
            })
        },
        "el" => {
            let p = parse_vec2_prop(item.get("p"), [0.0, 0.0]);
            let s = parse_vec2_prop(item.get("s"), [0.0, 0.0]);
            let ccw = item.get("d").and_then(Value::as_i64) == Some(3);
            let [cx, cy] = p.initial();
            let [w, h] = s.initial();
            let anim = if p.is_animated() || s.is_animated() {
                Some(GeomAnim::Ellipse { p, s })
            } else {
                None
            };
            Some(LoweredGeom {
                geom: IrGeom::Ellipse {
                    cx,
                    cy,
                    rx: (w * 0.5).max(0.0),
                    ry: (h * 0.5).max(0.0),
                },
                morph: None,
                geom_anim: anim,
                ccw,
            })
        },
        "sr" => {
            let sy = item.get("sy").and_then(Value::as_i64).unwrap_or(1);
            let pt = parse_scalar_prop(item.get("pt"), 5.0);
            let p = parse_vec2_prop(item.get("p"), [0.0, 0.0]);
            let r = parse_scalar_prop(item.get("r"), 0.0);
            let or = parse_scalar_prop(item.get("or"), 50.0);
            let ir = parse_scalar_prop(item.get("ir"), or.initial().max(0.0) * 0.5);
            let os = parse_scalar_prop(item.get("os"), 0.0);
            let is = parse_scalar_prop(item.get("is"), 0.0);
            let ccw = item.get("d").and_then(Value::as_i64) == Some(3);
            let force_cubic = os.is_animated() || (sy != 2 && is.is_animated());
            let cmds = build_polystar_cmds(
                sy,
                pt.initial(),
                p.initial(),
                r.initial(),
                or.initial(),
                ir.initial(),
                os.initial(),
                is.initial(),
                force_cubic,
            );
            if cmds.is_empty() {
                None
            } else {
                let anim = if pt.is_animated()
                    || p.is_animated()
                    || r.is_animated()
                    || or.is_animated()
                    || os.is_animated()
                    || (sy != 2 && (ir.is_animated() || is.is_animated()))
                {
                    Some(GeomAnim::PolyStar {
                        sy,
                        pt,
                        p,
                        r,
                        or,
                        ir,
                        os,
                        is,
                    })
                } else {
                    None
                };
                Some(LoweredGeom {
                    geom: IrGeom::Path(cmds),
                    morph: None,
                    geom_anim: anim,
                    ccw,
                })
            }
        },
        _ => None,
    }
}

#[derive(Clone)]
pub(super) enum PaintSpec {
    Fill {
        color: ColorProp,
        opacity: ScalarProp,
        even_odd: bool,
    },
    GradFill {
        grad_id: u16,
        opacity: ScalarProp,
        even_odd: bool,
    },
    Stroke {
        color: ColorProp,
        opacity: ScalarProp,
        width: ScalarProp,
        cap: IrLineCap,
        join: IrLineJoin,
        miter_limit: f32,
        dasharray: Vec<ScalarProp>,
        dashoffset: ScalarProp,
    },
    GradStroke {
        grad_id: u16,
        opacity: ScalarProp,
        width: ScalarProp,
        cap: IrLineCap,
        join: IrLineJoin,
        miter_limit: f32,
        dasharray: Vec<ScalarProp>,
        dashoffset: ScalarProp,
    },
}

pub(super) fn is_lottie_prop_animated(obj: &serde_json::Map<String, Value>) -> bool {
    match obj.get("a").and_then(Value::as_i64) {
        Some(1) => true,
        Some(_) => false,
        None => obj
            .get("k")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_object)
            .is_some_and(|e| e.contains_key("t") || e.contains_key("s")),
    }
}

pub(super) fn parse_scalar_prop(val: Option<&Value>, default: f32) -> ScalarProp {
    let Some(v) = val else {
        return ScalarProp {
            static_val: default,
            keyframes: Vec::new(),
        };
    };
    if let Some(n) = f32_from_val(v) {
        return ScalarProp {
            static_val: n,
            keyframes: Vec::new(),
        };
    }
    let Some(obj) = v.as_object() else {
        return ScalarProp {
            static_val: default,
            keyframes: Vec::new(),
        };
    };
    let animated = is_lottie_prop_animated(obj);
    let Some(k) = obj.get("k") else {
        return ScalarProp {
            static_val: default,
            keyframes: Vec::new(),
        };
    };
    if !animated {
        let s = f32_from_val(k)
            .or_else(|| k.as_array().and_then(|a| a.first()).and_then(f32_from_val))
            .unwrap_or(default);
        return ScalarProp {
            static_val: s,
            keyframes: Vec::new(),
        };
    }
    let kfs = parse_keyframe_list(k, |sv| {
        f32_from_val(sv).or_else(|| sv.as_array().and_then(|a| a.first()).and_then(f32_from_val))
    });
    ScalarProp {
        static_val: kfs.first().map(|kf| kf.value).unwrap_or(default),
        keyframes: kfs,
    }
}

pub(super) fn parse_vec2_prop(val: Option<&Value>, default: [f32; 2]) -> Vec2Prop {
    let static_prop = |static_val| Vec2Prop {
        static_val,
        keyframes: Vec::new(),
        y_easings: None,
        spatial: None,
    };
    let Some(v) = val else {
        return static_prop(default);
    };
    let Some(obj) = v.as_object() else {
        return static_prop(parse_vec2_value(v).unwrap_or(default));
    };
    let animated = is_lottie_prop_animated(obj);
    let Some(k) = obj.get("k") else {
        return static_prop(default);
    };
    if !animated {
        return static_prop(parse_vec2_value(k).unwrap_or(default));
    }
    let Some(arr) = k.as_array() else {
        return static_prop(default);
    };
    let mut kfs = Vec::with_capacity(arr.len());
    let mut y_easings = Vec::with_capacity(arr.len());
    let mut spatial = Vec::with_capacity(arr.len());
    let mut any_split = false;
    let mut any_spatial = false;
    for (idx, entry) in arr.iter().enumerate() {
        let Some(kf_obj) = entry.as_object() else {
            continue;
        };
        let frame = f32_field(kf_obj.get("t")).unwrap_or(0.0);
        let easing_x = parse_kf_easing_axis(kf_obj, 0);
        let easing_y = parse_kf_easing_axis(kf_obj, 1);
        let to = kf_obj.get("to").and_then(parse_vec2_value).unwrap_or([0.0, 0.0]);
        let ti = kf_obj.get("ti").and_then(parse_vec2_value).unwrap_or([0.0, 0.0]);
        if let Some(sv) = kf_obj.get("s").and_then(parse_vec2_value) {
            if easing_x != easing_y {
                any_split = true;
            }
            if to[0].abs() > 1e-5 || to[1].abs() > 1e-5 || ti[0].abs() > 1e-5 || ti[1].abs() > 1e-5 {
                any_spatial = true;
            }
            kfs.push(Kf {
                frame,
                value: sv,
                easing: easing_x,
            });
            y_easings.push(easing_y);
            spatial.push((to, ti));
            if idx + 1 == arr.len() - 1
                && let Some(next_obj) = arr[idx + 1].as_object()
                && next_obj.get("s").is_none()
                && let Some(ev) = kf_obj.get("e").and_then(parse_vec2_value)
            {
                let next_t = f32_field(next_obj.get("t")).unwrap_or(frame);
                kfs.push(Kf {
                    frame: next_t,
                    value: ev,
                    easing: IrSegEasing::Linear,
                });
                y_easings.push(IrSegEasing::Linear);
                spatial.push(([0.0, 0.0], [0.0, 0.0]));
                break;
            }
        }
    }
    Vec2Prop {
        static_val: kfs.first().map(|kf| kf.value).unwrap_or(default),
        keyframes: kfs,
        y_easings: any_split.then_some(y_easings),
        spatial: any_spatial.then_some(spatial),
    }
}

pub(super) fn parse_position_prop(val: Option<&Value>) -> (Vec2Prop, Option<(ScalarProp, ScalarProp)>) {
    if let Some(obj) = val.and_then(Value::as_object)
        && obj.get("s").and_then(Value::as_bool) == Some(true)
    {
        let x = parse_scalar_prop(obj.get("x"), 0.0);
        let y = parse_scalar_prop(obj.get("y"), 0.0);
        return (
            Vec2Prop {
                static_val: [x.initial(), y.initial()],
                keyframes: Vec::new(),
                y_easings: None,
                spatial: None,
            },
            Some((x, y)),
        );
    }
    (parse_vec2_prop(val, [0.0, 0.0]), None)
}

pub(super) fn clip_cubic_bezier_easing(
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    raw_lo: f64,
    raw_hi: f64,
) -> Option<(f32, f32, [f32; 4])> {
    if !(0.0..=1.0).contains(&raw_lo) || !(0.0..=1.0).contains(&raw_hi) || raw_hi <= raw_lo + 1e-9 {
        return None;
    }
    let (x1d, y1d, x2d, y2d) = (f64::from(x1), f64::from(y1), f64::from(x2), f64::from(y2));
    let bx = |t: f64| {
        let s = 1.0 - t;
        3.0 * s * s * t * x1d + 3.0 * s * t * t * x2d + t * t * t
    };
    let by = |t: f64| {
        let s = 1.0 - t;
        3.0 * s * s * t * y1d + 3.0 * s * t * t * y2d + t * t * t
    };
    let dbx = |t: f64| {
        let s = 1.0 - t;
        3.0 * s * s * x1d + 6.0 * s * t * (x2d - x1d) + 3.0 * t * t * (1.0 - x2d)
    };
    let dby = |t: f64| {
        let s = 1.0 - t;
        3.0 * s * s * y1d + 6.0 * s * t * (y2d - y1d) + 3.0 * t * t * (1.0 - y2d)
    };
    let solve_t = |target_x: f64| {
        if target_x <= 0.0 {
            return 0.0;
        }
        if target_x >= 1.0 {
            return 1.0;
        }
        let (mut lo, mut hi) = (0.0_f64, 1.0_f64);
        for _ in 0..54 {
            let mid = 0.5 * (lo + hi);
            if bx(mid) < target_x {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        0.5 * (lo + hi)
    };
    let t0 = solve_t(raw_lo);
    let t1 = solve_t(raw_hi);
    let dt = t1 - t0;
    if dt <= 1e-9 {
        return None;
    }
    let x0 = bx(t0);
    let x3 = bx(t1);
    let y0 = by(t0);
    let y3 = by(t1);
    let dx = x3 - x0;
    let dy = y3 - y0;
    if dx.abs() <= 1e-9 || dy.abs() <= 1e-6 {
        return None;
    }
    let q1x = x0 + (dt / 3.0) * dbx(t0);
    let q1y = y0 + (dt / 3.0) * dby(t0);
    let q2x = x3 - (dt / 3.0) * dbx(t1);
    let q2y = y3 - (dt / 3.0) * dby(t1);
    let cx1 = ((q1x - x0) / dx) as f32;
    let cy1 = ((q1y - y0) / dy) as f32;
    let cx2 = ((q2x - x0) / dx) as f32;
    let cy2 = ((q2y - y0) / dy) as f32;
    if !(cx1.is_finite()
        && cy1.is_finite()
        && cx2.is_finite()
        && cy2.is_finite()
        && (-1e-4..=1.0 + 1e-4).contains(&cx1)
        && (-1e-4..=1.0 + 1e-4).contains(&cx2))
    {
        return None;
    }
    Some((y0 as f32, y3 as f32, [cx1.clamp(0.0, 1.0), cy1, cx2.clamp(0.0, 1.0), cy2]))
}

pub(super) fn apply_sequential_static_trims_pieces(
    geom: &IrGeom,
    ccw: bool,
    active_trims: &[&TrimSpec],
) -> Option<Vec<Vec<IrPathCmd>>> {
    let mut cmds = Vec::new();
    append_geom_as_path_cmds(geom, &mut cmds);
    if ccw {
        cmds = reverse_path_cmds(&cmds);
    }
    if cmds.is_empty() {
        return Some(Vec::new());
    }
    let mut pieces = vec![cmds];
    for tm in active_trims {
        if trim_static_zero_or_full_pct(tm) == Some(TrimRegime::Zero) {
            return Some(Vec::new());
        }
        let mut next_pieces = Vec::new();
        for piece in pieces {
            let is_closed = piece.iter().any(|c| matches!(c, IrPathCmd::Close));
            let segs = collect_path_segs(&piece);
            let my_len: f32 = segs.iter().map(|s| s.len()).sum();
            let iv = eval_trim_intervals(
                my_len,
                0.0,
                my_len,
                tm.start.initial(),
                tm.end.initial(),
                tm.offset.initial(),
            );
            for (sub, _) in trim_path_cmds_pieces(&piece, &segs, my_len, is_closed, iv) {
                if !sub.is_empty() {
                    next_pieces.push(sub);
                }
            }
        }
        pieces = next_pieces;
        if pieces.is_empty() {
            break;
        }
    }
    let total_cmds: usize = pieces.iter().map(Vec::len).sum();
    if total_cmds > MAX_CMDS {
        return None;
    }
    Some(pieces)
}

pub(super) fn apply_sequential_static_trims(
    geom: &IrGeom,
    ccw: bool,
    active_trims: &[&TrimSpec],
) -> Option<Vec<IrPathCmd>> {
    let pieces = apply_sequential_static_trims_pieces(geom, ccw, active_trims)?;
    let mut combined = Vec::new();
    for piece in pieces {
        combined.extend(piece);
    }
    Some(combined)
}

pub(super) fn single_subpath_to_cubics(cmds: &[IrPathCmd]) -> Option<([f32; 2], Vec<[f32; 6]>)> {
    let mut start: Option<[f32; 2]> = None;
    let mut cur = [0.0f32; 2];
    let mut cubics = Vec::new();
    for cmd in cmds {
        match *cmd {
            IrPathCmd::MoveTo(x, y) => {
                if start.is_some() {
                    return None;
                }
                start = Some([x, y]);
                cur = [x, y];
            },
            IrPathCmd::LineTo(x, y) => {
                let c1 = [cur[0] + (x - cur[0]) / 3.0, cur[1] + (y - cur[1]) / 3.0];
                let c2 = [
                    cur[0] + 2.0 * (x - cur[0]) / 3.0,
                    cur[1] + 2.0 * (y - cur[1]) / 3.0,
                ];
                cubics.push([c1[0], c1[1], c2[0], c2[1], x, y]);
                cur = [x, y];
            },
            IrPathCmd::QuadTo(qx, qy, x, y) => {
                let c1 = [
                    cur[0] + (2.0 / 3.0) * (qx - cur[0]),
                    cur[1] + (2.0 / 3.0) * (qy - cur[1]),
                ];
                let c2 = [x + (2.0 / 3.0) * (qx - x), y + (2.0 / 3.0) * (qy - y)];
                cubics.push([c1[0], c1[1], c2[0], c2[1], x, y]);
                cur = [x, y];
            },
            IrPathCmd::CubicTo(x1, y1, x2, y2, x, y) => {
                cubics.push([x1, y1, x2, y2, x, y]);
                cur = [x, y];
            },
            IrPathCmd::Close => {
                if let Some(s) = start
                    && (cur[0] - s[0]).d_hypot(cur[1] - s[1]) > 1e-4
                {
                    let c1 = [cur[0] + (s[0] - cur[0]) / 3.0, cur[1] + (s[1] - cur[1]) / 3.0];
                    let c2 = [
                        cur[0] + 2.0 * (s[0] - cur[0]) / 3.0,
                        cur[1] + 2.0 * (s[1] - cur[1]) / 3.0,
                    ];
                    cubics.push([c1[0], c1[1], c2[0], c2[1], s[0], s[1]]);
                    cur = s;
                }
            },
        }
    }
    Some((start?, cubics))
}

pub(super) fn compose_effective_trim<'a>(
    trims: &'a [TrimSpec],
    geom_idx: usize,
) -> Option<std::borrow::Cow<'a, TrimSpec>> {
    compose_effective_trim_for_pred(trims, |tm| geom_idx < tm.geom_count)
}

pub(super) fn compose_effective_trim_for_pred<'a>(
    trims: &'a [TrimSpec],
    pred: impl Fn(&TrimSpec) -> bool,
) -> Option<std::borrow::Cow<'a, TrimSpec>> {
    if let Some(z) = trims
        .iter()
        .filter(|tm| pred(tm))
        .find(|tm| trim_static_zero_or_full_pct(tm) == Some(TrimRegime::Zero))
    {
        return Some(std::borrow::Cow::Borrowed(z));
    }
    let active: Vec<&TrimSpec> = trims
        .iter()
        .filter(|tm| pred(tm) && trim_static_zero_or_full_pct(tm) != Some(TrimRegime::Full))
        .collect();
    if active.len() >= 2 && active.iter().all(|tm| !tm.individually) {
        let eval_composed = |f_opt: Option<f32>| -> Option<(f32, f32, f32)> {
            let mut lo = 0.0_f32;
            let mut hi = 1.0_f32;
            for (idx, tm) in active.iter().enumerate() {
                let (s_val, e_val, o_val) = match f_opt {
                    Some(f) => {
                        (tm.start.eval_at_frame(f), tm.end.eval_at_frame(f), tm.offset.eval_at_frame(f))
                    },
                    None => (tm.start.initial(), tm.end.initial(), tm.offset.initial()),
                };
                let raw_s = (s_val.min(e_val) * 0.01).clamp(0.0, 1.0);
                let raw_e = (s_val.max(e_val) * 0.01).clamp(0.0, 1.0);
                if idx == 0 {
                    let o_turns = o_val / 360.0;
                    lo = raw_s + o_turns;
                    hi = raw_e + o_turns;
                    continue;
                }
                let o = (o_val / 360.0).rem_euclid(1.0);
                let mut s = raw_s + o;
                let mut e = raw_e + o;
                if s >= 1.0 - 1e-6 {
                    s -= 1.0;
                    e -= 1.0;
                }
                if e > 1.0 + 1e-4 {
                    return None;
                }
                let span = hi - lo;
                hi = lo + e.min(1.0) * span;
                lo += s.min(1.0) * span;
            }
            Some((0.0, (hi - lo).clamp(0.0, 1.0) * 100.0, lo * 360.0))
        };
        let all_static = active
            .iter()
            .all(|tm| !tm.start.is_animated() && !tm.end.is_animated() && !tm.offset.is_animated());
        if all_static {
            if let Some((s_pct, e_pct, o_deg)) = eval_composed(None) {
                let mut composed = active[0].clone();
                composed.start = ScalarProp {
                    static_val: s_pct,
                    keyframes: Vec::new(),
                };
                composed.end = ScalarProp {
                    static_val: e_pct,
                    keyframes: Vec::new(),
                };
                composed.offset = ScalarProp {
                    static_val: o_deg,
                    keyframes: Vec::new(),
                };
                return Some(std::borrow::Cow::Owned(composed));
            }
        } else {
            let animated_trim_count = active
                .iter()
                .filter(|tm| tm.start.is_animated() || tm.end.is_animated() || tm.offset.is_animated())
                .count();
            let mut knots: Vec<f32> = Vec::new();
            let mut hold_pre: Vec<f32> = Vec::new();
            for tm in &active {
                for prop in [&tm.start, &tm.end, &tm.offset] {
                    for (i, kf) in prop.keyframes.iter().enumerate() {
                        knots.push(kf.frame);
                        if let Some(next) = prop.keyframes.get(i + 1)
                            && next.frame > kf.frame + 2e-3
                        {
                            match kf.easing {
                                IrSegEasing::Discrete => {
                                    let pre = next.frame - 1e-3;
                                    knots.push(pre);
                                    hold_pre.push(pre);
                                },
                                IrSegEasing::CubicBezier(..) => {
                                    for s in 1..8 {
                                        knots.push(kf.frame + (next.frame - kf.frame) * (s as f32 / 8.0));
                                    }
                                },
                                _ => {},
                            }
                        }
                    }
                }
            }
            knots.sort_by(f32::total_cmp);
            knots.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
            // Insert exact crossing knots wherever any constituent trim's `start` and `end` cross
            // (`min(s,e)` / `max(s,e)` has a zero-span kink at `s(f) == e(f)`).
            if knots.len() >= 2 {
                let mut crossings: Vec<f32> = Vec::new();
                for pair in knots.windows(2) {
                    let (a, b) = (pair[0], pair[1]);
                    if b <= a + 2e-3 || hold_pre.iter().any(|&p| (p - a).abs() <= 2e-4) {
                        continue;
                    }
                    for tm in &active {
                        let da = tm.start.eval_at_frame(a) - tm.end.eval_at_frame(a);
                        let db = tm.start.eval_at_frame(b) - tm.end.eval_at_frame(b);
                        if (da < -1e-4 && db > 1e-4) || (da > 1e-4 && db < -1e-4) {
                            let mut lo = a;
                            let mut hi = b;
                            let inc = db > da;
                            for _ in 0..18 {
                                let mid = 0.5 * (lo + hi);
                                let dm = tm.start.eval_at_frame(mid) - tm.end.eval_at_frame(mid);
                                if (dm < 0.0) == inc {
                                    lo = mid;
                                } else {
                                    hi = mid;
                                }
                            }
                            crossings.push(0.5 * (lo + hi));
                        }
                    }
                }
                if !crossings.is_empty() {
                    knots.extend(crossings);
                    knots.sort_by(f32::total_cmp);
                    knots.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
                }
            }
            let any_inner_anim_offset = active.iter().skip(1).any(|tm| tm.offset.is_animated());
            if (animated_trim_count >= 2 || any_inner_anim_offset) && knots.len() >= 2 {
                // Composing two or more simultaneously animated trims produces nonlinear
                // products (e.g. `u * (1 - u)`), so subdivide every continuous span.
                let mut subdivided = Vec::with_capacity(knots.len() * 8);
                for pair in knots.windows(2) {
                    let (a, b) = (pair[0], pair[1]);
                    subdivided.push(a);
                    if b > a + 2e-3 && !hold_pre.iter().any(|&p| (p - a).abs() <= 2e-4) {
                        for s in 1..8 {
                            subdivided.push(a + (b - a) * (s as f32 / 8.0));
                        }
                    }
                }
                if let Some(&last) = knots.last() {
                    subdivided.push(last);
                }
                subdivided.sort_by(f32::total_cmp);
                subdivided.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
                if subdivided.len() <= 512 {
                    knots = subdivided;
                }
            }
            if knots.len() >= 2 && knots.len() <= 512 {
                let mut s_kfs = Vec::with_capacity(knots.len());
                let mut e_kfs = Vec::with_capacity(knots.len());
                let mut o_kfs = Vec::with_capacity(knots.len());
                let mut ok = true;
                for &f in &knots {
                    let Some((s_pct, e_pct, o_deg)) = eval_composed(Some(f)) else {
                        ok = false;
                        break;
                    };
                    let easing = if hold_pre.iter().any(|&p| (p - f).abs() <= 2e-4) {
                        IrSegEasing::Discrete
                    } else {
                        IrSegEasing::Linear
                    };
                    s_kfs.push(Kf {
                        frame: f,
                        value: s_pct,
                        easing,
                    });
                    e_kfs.push(Kf {
                        frame: f,
                        value: e_pct,
                        easing,
                    });
                    o_kfs.push(Kf {
                        frame: f,
                        value: o_deg,
                        easing,
                    });
                }
                if ok {
                    let mut composed = active[0].clone();
                    let s_varies = s_kfs.iter().any(|k| (k.value - s_kfs[0].value).abs() > 1e-4);
                    let e_varies = e_kfs.iter().any(|k| (k.value - e_kfs[0].value).abs() > 1e-4);
                    let o_varies = o_kfs.iter().any(|k| (k.value - o_kfs[0].value).abs() > 1e-4);
                    composed.start = ScalarProp {
                        static_val: s_kfs[0].value,
                        keyframes: if s_varies { s_kfs } else { Vec::new() },
                    };
                    composed.end = ScalarProp {
                        static_val: e_kfs[0].value,
                        keyframes: if e_varies { e_kfs } else { Vec::new() },
                    };
                    composed.offset = ScalarProp {
                        static_val: o_kfs[0].value,
                        keyframes: if o_varies { o_kfs } else { Vec::new() },
                    };
                    return Some(std::borrow::Cow::Owned(composed));
                }
            }
        }
    }
    active
        .last()
        .copied()
        .or_else(|| trims.iter().rev().find(|tm| pred(tm)))
        .map(std::borrow::Cow::Borrowed)
}

pub(super) fn combine_rot_with_auto_orient(
    rot: &ScalarProp,
    pos: &Vec2Prop,
    pos_sep: Option<&(ScalarProp, ScalarProp)>,
    comp_ip: f32,
    comp_op: f32,
) -> ScalarProp {
    let eval_pos = |f: f32| -> [f32; 2] {
        match pos_sep {
            Some((px, py)) => [px.eval_at_frame(f), py.eval_at_frame(f)],
            None => pos.eval_at_frame(f),
        }
    };
    let mut knots: Vec<f32> = Vec::new();
    let mut hold_pre_frames: Vec<f32> = Vec::new();
    for (i, kf) in rot.keyframes.iter().enumerate() {
        knots.push(kf.frame);
        if let Some(next) = rot.keyframes.get(i + 1)
            && next.frame > kf.frame + 2e-3
        {
            match kf.easing {
                IrSegEasing::Discrete => {
                    let pre = next.frame - 1e-3;
                    knots.push(pre);
                    hold_pre_frames.push(pre);
                },
                IrSegEasing::CubicBezier(..) => {
                    for s in 1..16 {
                        knots.push(kf.frame + (next.frame - kf.frame) * (s as f32 / 16.0));
                    }
                },
                _ => {},
            }
        }
    }
    let mut pos_kf_frames: Vec<f32> = Vec::new();
    if let Some((px, py)) = pos_sep {
        for (i, kf) in px.keyframes.iter().enumerate() {
            knots.push(kf.frame);
            pos_kf_frames.push(kf.frame);
            if let Some(next) = px.keyframes.get(i + 1)
                && next.frame > kf.frame + 2e-3
                && matches!(kf.easing, IrSegEasing::CubicBezier(..))
            {
                for s in 1..16 {
                    knots.push(kf.frame + (next.frame - kf.frame) * (s as f32 / 16.0));
                }
            }
        }
        for (i, kf) in py.keyframes.iter().enumerate() {
            knots.push(kf.frame);
            pos_kf_frames.push(kf.frame);
            if let Some(next) = py.keyframes.get(i + 1)
                && next.frame > kf.frame + 2e-3
                && matches!(kf.easing, IrSegEasing::CubicBezier(..))
            {
                for s in 1..16 {
                    knots.push(kf.frame + (next.frame - kf.frame) * (s as f32 / 16.0));
                }
            }
        }
    } else {
        let pairs = pos.sample_knot_pairs();
        for (i, &(f, easing)) in pairs.iter().enumerate() {
            knots.push(f);
            pos_kf_frames.push(f);
            if let Some(&(nf, _)) = pairs.get(i + 1)
                && nf > f + 2e-3
                && matches!(easing, IrSegEasing::CubicBezier(..))
            {
                for s in 1..16 {
                    knots.push(f + (nf - f) * (s as f32 / 16.0));
                }
            }
        }
    }
    let lo = knots.iter().copied().fold(comp_ip, f32::min);
    let hi = knots.iter().copied().fold(comp_op, f32::max);
    let span = (hi - lo).max(1.0);
    let steps = (span.ceil() as usize).clamp(8, 64);
    for i in 0..=steps {
        knots.push(lo + span * (i as f32 / steps as f32));
    }
    knots.sort_by(f32::total_cmp);
    knots.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);

    let dt = (span * 1e-3).clamp(1e-3, 0.05);
    let eval_tangent_dir = |f: f32, forward: bool| -> Option<f32> {
        let (p0, p1) = if forward {
            (eval_pos(f), eval_pos(f + dt))
        } else {
            (eval_pos(f - dt), eval_pos(f))
        };
        let mut dx = p1[0] - p0[0];
        let mut dy = p1[1] - p0[1];
        if dx.d_hypot(dy) <= 1e-5 {
            let (q0, q1) = if forward {
                (eval_pos(f), eval_pos(f + dt * 4.0))
            } else {
                (eval_pos(f - dt * 4.0), eval_pos(f))
            };
            dx = q1[0] - q0[0];
            dy = q1[1] - q0[1];
        }
        (dx.d_hypot(dy) > 1e-5).then(|| dy.d_atan2(dx).to_degrees())
    };
    let eval_tangent = |f: f32| -> Option<f32> {
        let p_a = eval_pos(f - dt);
        let p_b = eval_pos(f + dt);
        let dx = p_b[0] - p_a[0];
        let dy = p_b[1] - p_a[1];
        if dx.d_hypot(dy) <= 1e-5 {
            return eval_tangent_dir(f, true).or_else(|| eval_tangent_dir(f, false));
        }
        Some(dy.d_atan2(dx).to_degrees())
    };
    // Before the first movement (e.g. first keyframe at t > 0), adopt the initial motion tangent.
    let initial_deg = knots.iter().find_map(|&f| eval_tangent(f)).unwrap_or(0.0);
    let unwrap_deg = |mut deg: f32, reference: Option<f32>| -> f32 {
        if let Some(pd) = reference {
            while deg - pd > 180.0 {
                deg -= 360.0;
            }
            while deg - pd < -180.0 {
                deg += 360.0;
            }
        }
        deg
    };
    let mut prev_deg: Option<f32> = None;
    let mut kfs: Vec<Kf<f32>> = Vec::with_capacity(knots.len());
    for f in knots {
        let is_interior_pos_kf =
            f > lo + 2e-3 && f < hi - 2e-3 && pos_kf_frames.iter().any(|&kf| (kf - f).abs() <= 1e-4);
        if is_interior_pos_kf
            && let (Some(in_raw), Some(out_raw)) = (eval_tangent_dir(f, false), eval_tangent_dir(f, true))
        {
            let diff = ((out_raw - in_raw + 180.0).rem_euclid(360.0) - 180.0).abs();
            if diff > 1.0 {
                let in_deg = unwrap_deg(in_raw, prev_deg);
                let pre = f - 1e-3;
                if kfs.last().is_none_or(|k| k.frame < pre - 1e-4) {
                    kfs.push(Kf {
                        frame: pre,
                        value: rot.eval_at_frame(pre) + in_deg,
                        easing: IrSegEasing::Discrete,
                    });
                }
                let out_deg = unwrap_deg(out_raw, Some(in_deg));
                prev_deg = Some(out_deg);
                let is_hold_pre = hold_pre_frames.iter().any(|&pf| (pf - f).abs() <= 2e-4);
                kfs.push(Kf {
                    frame: f,
                    value: rot.eval_at_frame(f) + out_deg,
                    easing: if is_hold_pre {
                        IrSegEasing::Discrete
                    } else {
                        IrSegEasing::Linear
                    },
                });
                continue;
            }
        }
        let orient_deg =
            unwrap_deg(eval_tangent(f).unwrap_or_else(|| prev_deg.unwrap_or(initial_deg)), prev_deg);
        prev_deg = Some(orient_deg);
        let is_hold_pre = hold_pre_frames.iter().any(|&pf| (pf - f).abs() <= 2e-4);
        kfs.push(Kf {
            frame: f,
            value: rot.eval_at_frame(f) + orient_deg,
            easing: if is_hold_pre {
                IrSegEasing::Discrete
            } else {
                IrSegEasing::Linear
            },
        });
    }
    let init = kfs.first().map_or(rot.initial(), |k| k.value);
    ScalarProp {
        static_val: init,
        keyframes: kfs,
    }
}

pub(super) fn parse_color_prop(val: Option<&Value>) -> ColorProp {
    let default = IrColor::Rgba(0x0000_00ff);
    let Some(obj) = val.and_then(Value::as_object) else {
        return ColorProp {
            static_val: default,
            keyframes: Vec::new(),
        };
    };
    let animated = is_lottie_prop_animated(obj);
    let Some(k) = obj.get("k") else {
        return ColorProp {
            static_val: default,
            keyframes: Vec::new(),
        };
    };
    if !animated {
        return ColorProp {
            static_val: parse_lottie_color(k).unwrap_or(default),
            keyframes: Vec::new(),
        };
    }
    let kfs = parse_color_keyframe_list(k);
    ColorProp {
        static_val: kfs.first().map(|kf| kf.value).unwrap_or(default),
        keyframes: kfs,
    }
}

pub(super) fn parse_color_keyframe_list(k: &Value) -> Vec<Kf<IrColor>> {
    let Some(arr) = k.as_array() else {
        return Vec::new();
    };
    let has_split_axis = arr.iter().any(|entry| {
        let Some(obj) = entry.as_object() else {
            return false;
        };
        let e0 = parse_kf_easing_axis(obj, 0);
        (1..4).any(|ax| parse_kf_easing_axis(obj, ax) != e0)
    });
    if !has_split_axis {
        return parse_keyframe_list(k, parse_lottie_color);
    }
    let mut raw: Vec<(f32, [f32; 4], [IrSegEasing; 4])> = Vec::with_capacity(arr.len());
    let to_rgba_f32 = |c: IrColor| -> [f32; 4] {
        let [r, g, b, a] = c.resolve([0, 0, 0, 255]);
        [r as f32, g as f32, b as f32, a as f32]
    };
    for (idx, entry) in arr.iter().enumerate() {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let frame = f32_field(obj.get("t")).unwrap_or(0.0);
        let easings = [
            parse_kf_easing_axis(obj, 0),
            parse_kf_easing_axis(obj, 1),
            parse_kf_easing_axis(obj, 2),
            parse_kf_easing_axis(obj, 3),
        ];
        if let Some(sv) = obj.get("s").and_then(parse_lottie_color) {
            raw.push((frame, to_rgba_f32(sv), easings));
            if idx + 1 == arr.len() - 1
                && let Some(next_obj) = arr[idx + 1].as_object()
                && next_obj.get("s").is_none()
                && let Some(ev) = obj.get("e").and_then(parse_lottie_color)
            {
                let next_t = f32_field(next_obj.get("t")).unwrap_or(frame);
                raw.push((next_t, to_rgba_f32(ev), [IrSegEasing::Linear; 4]));
            }
        }
    }
    if raw.len() < 2 {
        return parse_keyframe_list(k, parse_lottie_color);
    }
    let mut out = Vec::with_capacity(raw.len() * 8);
    let pack = |c: [f32; 4]| {
        IrColor::rgba(
            c[0].round().clamp(0.0, 255.0) as u8,
            c[1].round().clamp(0.0, 255.0) as u8,
            c[2].round().clamp(0.0, 255.0) as u8,
            c[3].round().clamp(0.0, 255.0) as u8,
        )
    };
    for pair in raw.windows(2) {
        let (f0, c0, e0) = pair[0];
        let (f1, c1, _) = pair[1];
        let split = e0[1] != e0[0] || e0[2] != e0[0] || e0[3] != e0[0];
        if !split || (f1 - f0).abs() <= 1e-5 {
            out.push(Kf {
                frame: f0,
                value: pack(c0),
                easing: e0[0],
            });
            continue;
        }
        const SUBS: usize = 16;
        for s in 0..SUBS {
            let frac = s as f64 / SUBS as f64;
            let f = f0 + (f1 - f0) * frac as f32;
            let mut ch = [0.0f32; 4];
            for ax in 0..4 {
                let u = e0[ax].evaluate_ratio_f64(frac, 1.0);
                ch[ax] = c0[ax] + (c1[ax] - c0[ax]) * u;
            }
            out.push(Kf {
                frame: f,
                value: pack(ch),
                easing: IrSegEasing::Linear,
            });
        }
    }
    if let Some(&(fl, cl, _)) = raw.last() {
        out.push(Kf {
            frame: fl,
            value: pack(cl),
            easing: IrSegEasing::Linear,
        });
    }
    out
}

pub(super) fn parse_keyframe_list<T: Clone>(
    k: &Value,
    parse_val: impl Fn(&Value) -> Option<T>,
) -> Vec<Kf<T>> {
    let Some(arr) = k.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for (idx, entry) in arr.iter().enumerate() {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let frame = f32_field(obj.get("t")).unwrap_or(0.0);
        let easing = parse_kf_easing(obj);
        if let Some(sv) = obj.get("s").and_then(&parse_val) {
            out.push(Kf {
                frame,
                value: sv,
                easing,
            });
            // Legacy Bodymovin 4.x: last-1 keyframe carries `e` and last keyframe only has `t`.
            if idx + 1 == arr.len() - 1
                && let Some(next_obj) = arr[idx + 1].as_object()
                && next_obj.get("s").is_none()
                && let Some(ev) = obj.get("e").and_then(&parse_val)
            {
                let next_t = f32_field(next_obj.get("t")).unwrap_or(frame);
                out.push(Kf {
                    frame: next_t,
                    value: ev,
                    easing: IrSegEasing::Linear,
                });
                break;
            }
        }
    }
    out
}

pub(super) fn parse_kf_easing(obj: &serde_json::Map<String, Value>) -> IrSegEasing {
    parse_kf_easing_axis(obj, 0)
}

pub(super) fn parse_kf_easing_axis(obj: &serde_json::Map<String, Value>, axis: usize) -> IrSegEasing {
    if obj.get("h").and_then(Value::as_i64) == Some(1) {
        return IrSegEasing::Discrete;
    }
    let extract_axis = |v: Option<&Value>, key: &str| -> Option<f32> {
        let field = v?.get(key)?;
        f32_from_val(field).or_else(|| {
            let arr = field.as_array()?;
            arr.get(axis).or_else(|| arr.first()).and_then(f32_from_val)
        })
    };
    if let (Some(ox), Some(oy), Some(ix), Some(iy)) = (
        extract_axis(obj.get("o"), "x"),
        extract_axis(obj.get("o"), "y"),
        extract_axis(obj.get("i"), "x"),
        extract_axis(obj.get("i"), "y"),
    ) {
        if (ox - oy).abs() < 1e-4 && (ix - iy).abs() < 1e-4 {
            IrSegEasing::Linear
        } else {
            IrSegEasing::CubicBezier([ox.clamp(0.0, 1.0), oy, ix.clamp(0.0, 1.0), iy])
        }
    } else {
        IrSegEasing::Linear
    }
}

pub(super) fn parse_bezier_geom(ks: Option<&Value>) -> Option<LoweredGeom> {
    let obj = ks?.as_object()?;
    let animated = is_lottie_prop_animated(obj);
    let k = obj.get("k")?;
    if !animated {
        let cmds = parse_bezier_shape(k)?;
        return Some(LoweredGeom {
            geom: IrGeom::Path(cmds),
            morph: None,
            geom_anim: None,
            ccw: false,
        });
    }
    let kfs = parse_keyframe_list(k, |sv| {
        if let Some(arr) = sv.as_array() {
            arr.first().and_then(parse_bezier_shape)
        } else {
            parse_bezier_shape(sv)
        }
    });
    let first = kfs.first()?.value.clone();
    let morph_ok = kfs.len() >= 2
        && kfs.windows(2).all(|w| {
            matches!(w[0].easing, IrSegEasing::Discrete)
                || (w[0].value.len() == w[1].value.len() && cmds_tags_match(&w[0].value, &w[1].value))
        });
    Some(LoweredGeom {
        geom: IrGeom::Path(first),
        morph: if morph_ok { Some(kfs) } else { None },
        geom_anim: None,
        ccw: false,
    })
}

pub(super) fn parse_bezier_shape(v: &Value) -> Option<Vec<IrPathCmd>> {
    let obj = v.as_object()?;
    let verts = obj.get("v")?.as_array()?;
    let ins = obj.get("i")?.as_array()?;
    let outs = obj.get("o")?.as_array()?;
    let closed = obj.get("c").and_then(Value::as_bool).unwrap_or(false);
    let n = verts.len().min(ins.len()).min(outs.len());
    if n == 0 {
        return None;
    }
    let v_pts: Vec<[f32; 2]> = verts[..n]
        .iter()
        .map(|p| parse_vec2_value(p).unwrap_or([0.0, 0.0]))
        .collect();
    let i_pts: Vec<[f32; 2]> = ins[..n]
        .iter()
        .map(|p| parse_vec2_value(p).unwrap_or([0.0, 0.0]))
        .collect();
    let o_pts: Vec<[f32; 2]> = outs[..n]
        .iter()
        .map(|p| parse_vec2_value(p).unwrap_or([0.0, 0.0]))
        .collect();

    let mut cmds = Vec::with_capacity(n + 2);
    cmds.push(IrPathCmd::MoveTo(v_pts[0][0], v_pts[0][1]));
    let seg_count = if closed { n } else { n.saturating_sub(1) };
    for idx in 0..seg_count {
        let next = (idx + 1) % n;
        let p0 = v_pts[idx];
        let p3 = v_pts[next];
        let c1 = [p0[0] + o_pts[idx][0], p0[1] + o_pts[idx][1]];
        let c2 = [p3[0] + i_pts[next][0], p3[1] + i_pts[next][1]];
        // Always emit CubicTo so animated path morphing has consistent command tags!
        cmds.push(IrPathCmd::CubicTo(c1[0], c1[1], c2[0], c2[1], p3[0], p3[1]));
    }
    if closed {
        cmds.push(IrPathCmd::Close);
    }
    Some(cmds)
}

pub(super) fn cmds_tags_match(a: &[IrPathCmd], b: &[IrPathCmd]) -> bool {
    a.iter().zip(b.iter()).all(|(x, y)| {
        matches!(
            (x, y),
            (IrPathCmd::MoveTo(..), IrPathCmd::MoveTo(..))
                | (IrPathCmd::LineTo(..), IrPathCmd::LineTo(..))
                | (IrPathCmd::QuadTo(..), IrPathCmd::QuadTo(..))
                | (IrPathCmd::CubicTo(..), IrPathCmd::CubicTo(..))
                | (IrPathCmd::Close, IrPathCmd::Close)
        )
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_polystar_cmds(
    sy: i64,
    pts: f32,
    pos: [f32; 2],
    rot_deg: f32,
    or_raw: f32,
    ir_raw: f32,
    os_raw: f32,
    is_raw: f32,
    force_cubic: bool,
) -> Vec<IrPathCmd> {
    const POLYSTAR_MAGIC: f32 = 0.47829;
    let [cx, cy] = pos;
    let rot = rot_deg.to_radians() - PI * 0.5;
    let or = or_raw.max(0.0);
    let ir = ir_raw.max(0.0);
    let os = os_raw / 100.0;
    let is_r = is_raw / 100.0;

    let max_pts = (MAX_CMDS.saturating_sub(2) / 2).min(512) as f32;
    let min_pts = if sy == 2 { 3.0 } else { 2.0 };
    let count = pts.max(min_pts).floor().clamp(min_pts, max_pts) as usize;
    let has_roundness = force_cubic || os.abs() > 1e-5 || (sy != 2 && is_r.abs() > 1e-5);
    let mut cmds = Vec::with_capacity(count * 2 + 2);
    if sy == 2 {
        // Regular polygon
        let step = 2.0 * PI / count as f32;
        let cp_len = (2.0 * PI * or / count as f32) * os * 0.25;
        for i in 0..count {
            let ang = rot + (i as f32) * step;
            let (s, c) = ang.d_sin_cos();
            let x = cx + c * or;
            let y = cy + s * or;
            if i == 0 {
                cmds.push(IrPathCmd::MoveTo(x, y));
            } else if has_roundness {
                let prev_ang = rot + ((i - 1) as f32) * step;
                let (ps, pc) = prev_ang.d_sin_cos();
                let px = cx + pc * or;
                let py = cy + ps * or;
                cmds.push(IrPathCmd::CubicTo(
                    px - ps * cp_len,
                    py + pc * cp_len,
                    x + s * cp_len,
                    y - c * cp_len,
                    x,
                    y,
                ));
            } else {
                cmds.push(IrPathCmd::LineTo(x, y));
            }
        }
        if has_roundness {
            let prev_ang = rot + ((count - 1) as f32) * step;
            let (ps, pc) = prev_ang.d_sin_cos();
            let px = cx + pc * or;
            let py = cy + ps * or;
            let (s0, c0) = rot.d_sin_cos();
            let x0 = cx + c0 * or;
            let y0 = cy + s0 * or;
            cmds.push(IrPathCmd::CubicTo(
                px - ps * cp_len,
                py + pc * cp_len,
                x0 + s0 * cp_len,
                y0 - c0 * cp_len,
                x0,
                y0,
            ));
        }
    } else {
        // Star
        let total = count * 2;
        let step = PI / count as f32;
        let vertex = |idx: usize| -> (f32, f32, f32, f32, f32) {
            let ang = rot + (idx as f32) * step;
            let (s, c) = ang.d_sin_cos();
            let (rad, rnd) = if idx.is_multiple_of(2) {
                (or, os)
            } else {
                (ir, is_r)
            };
            let cp = (2.0 * PI * rad / total as f32) * rnd * POLYSTAR_MAGIC;
            (cx + c * rad, cy + s * rad, s, c, cp)
        };
        let (x0, y0, s0, c0, cp0) = vertex(0);
        cmds.push(IrPathCmd::MoveTo(x0, y0));
        let (mut px, mut py, mut ps, mut pc, mut pcp) = (x0, y0, s0, c0, cp0);
        for i in 1..total {
            let (x, y, s, c, cp) = vertex(i);
            if has_roundness {
                cmds.push(IrPathCmd::CubicTo(px - ps * pcp, py + pc * pcp, x + s * cp, y - c * cp, x, y));
            } else {
                cmds.push(IrPathCmd::LineTo(x, y));
            }
            (px, py, ps, pc, pcp) = (x, y, s, c, cp);
        }
        if has_roundness {
            cmds.push(IrPathCmd::CubicTo(
                px - ps * pcp,
                py + pc * pcp,
                x0 + s0 * cp0,
                y0 - c0 * cp0,
                x0,
                y0,
            ));
        }
    }
    cmds.push(IrPathCmd::Close);
    cmds
}

pub(super) fn parse_lottie_dashes(d: Option<&Value>) -> (Vec<ScalarProp>, ScalarProp) {
    let mut dashes = Vec::new();
    let mut offset = ScalarProp {
        static_val: 0.0,
        keyframes: Vec::new(),
    };
    let Some(arr) = d.and_then(Value::as_array) else {
        return (dashes, offset);
    };
    for entry in arr {
        let Some(n) = entry.get("n").and_then(Value::as_str) else {
            continue;
        };
        if n == "o" {
            offset = parse_scalar_prop(entry.get("v"), 0.0);
        } else {
            dashes.push(parse_scalar_prop(entry.get("v"), 0.0));
        }
    }
    (dashes, offset)
}

pub(super) fn compose_lottie_matrix(
    pos: [f32; 2],
    rot_deg: f32,
    skew_deg: f32,
    skew_axis_deg: f32,
    scale_pct: [f32; 2],
    anchor: [f32; 2],
) -> [f32; 6] {
    let mut m = [1.0, 0.0, 0.0, 1.0, pos[0], pos[1]];
    if rot_deg.abs() > 1e-5 {
        let rad = rot_deg.to_radians();
        let (s, c) = rad.d_sin_cos();
        m = mul_affine(m, [c, s, -s, c, 0.0, 0.0]);
    }
    if skew_deg.abs() > 1e-5 {
        m = mul_affine(m, lottie_skew_matrix(skew_deg, skew_axis_deg));
    }
    let sx = scale_pct[0] * 0.01;
    let sy = scale_pct[1] * 0.01;
    if (sx - 1.0).abs() > 1e-5 || (sy - 1.0).abs() > 1e-5 {
        m = mul_affine(m, [sx, 0.0, 0.0, sy, 0.0, 0.0]);
    }
    if anchor[0].abs() > 1e-5 || anchor[1].abs() > 1e-5 {
        m = mul_affine(m, [1.0, 0.0, 0.0, 1.0, -anchor[0], -anchor[1]]);
    }
    m
}

pub(super) fn lottie_skew_matrix(skew_deg: f32, axis_deg: f32) -> [f32; 6] {
    let axis = axis_deg.to_radians();
    let (sa, ca) = axis.d_sin_cos();
    let tan_sk = (-skew_deg).to_radians().d_tan();
    let r_pos = [ca, sa, -sa, ca, 0.0, 0.0];
    let sh = [1.0, 0.0, tan_sk, 1.0, 0.0, 0.0];
    let r_neg = [ca, -sa, sa, ca, 0.0, 0.0];
    mul_affine(mul_affine(r_neg, sh), r_pos)
}

pub(super) fn parse_vec2_value(v: &Value) -> Option<[f32; 2]> {
    let arr = v.as_array()?;
    let x = arr.first().and_then(f32_from_val)?;
    let y = arr.get(1).and_then(f32_from_val).unwrap_or(x);
    Some([x, y])
}

pub(super) fn parse_lottie_color(v: &Value) -> Option<IrColor> {
    let arr = v.as_array()?;
    let rf = arr.first().and_then(f32_from_val)?;
    let gf = arr.get(1).and_then(f32_from_val)?;
    let bf = arr.get(2).and_then(f32_from_val)?;
    let is_255 = rf > 1.001 || gf > 1.001 || bf > 1.001;
    let to_u8 = |c: f32| -> u8 {
        if !c.is_finite() {
            return 0;
        }
        let scaled = if is_255 { c } else { c * 255.0 };
        scaled.round().clamp(0.0, 255.0) as u8
    };
    let r = to_u8(rf);
    let g = to_u8(gf);
    let b = to_u8(bf);
    let a = arr
        .get(3)
        .and_then(f32_from_val)
        .map(lottie_channel_to_u8)
        .unwrap_or(255);
    Some(IrColor::rgba(r, g, b, a))
}

pub(super) fn lottie_channel_to_u8(v: f32) -> u8 {
    if !v.is_finite() {
        return 0;
    }
    // Lottie stores colours in 0..=1 (modern) or 0..=255 (some legacy exporters).
    let scaled = if v > 1.001 { v } else { v * 255.0 };
    scaled.round().clamp(0.0, 255.0) as u8
}

pub(super) fn parse_hex_rgba(s: &str) -> Option<IrColor> {
    let rgb = vecanim_ir::Rgb::from_hex(s).ok()?;
    let [r, g, b] = rgb.channels();
    Some(IrColor::rgba(r, g, b, 255))
}

pub(super) fn sample_rgb_stops_side(stops: &[(f32, [f32; 3])], t: f32, right_side: bool) -> [u8; 3] {
    let to_rgb = |c: [f32; 3]| -> [u8; 3] {
        [
            c[0].round().clamp(0.0, 255.0) as u8,
            c[1].round().clamp(0.0, 255.0) as u8,
            c[2].round().clamp(0.0, 255.0) as u8,
        ]
    };
    if stops.is_empty() {
        return [0, 0, 0];
    }
    let exact = if right_side {
        stops.iter().rfind(|(o, _)| (*o - t).abs() < 1e-4)
    } else {
        stops.iter().find(|(o, _)| (*o - t).abs() < 1e-4)
    };
    if let Some((_, c)) = exact {
        return to_rgb(*c);
    }
    if t <= stops[0].0 || stops.len() == 1 {
        return to_rgb(stops[0].1);
    }
    let last = *stops.last().unwrap();
    if t >= last.0 {
        return to_rgb(last.1);
    }
    for i in 0..stops.len() - 1 {
        let (o0, c0) = stops[i];
        let (o1, c1) = stops[i + 1];
        if t < o1 {
            let span = o1 - o0;
            let f = if span > 1e-6 {
                ((t - o0) / span).clamp(0.0, 1.0)
            } else {
                1.0
            };
            return [
                (c0[0] + (c1[0] - c0[0]) * f).round().clamp(0.0, 255.0) as u8,
                (c0[1] + (c1[1] - c0[1]) * f).round().clamp(0.0, 255.0) as u8,
                (c0[2] + (c1[2] - c0[2]) * f).round().clamp(0.0, 255.0) as u8,
            ];
        }
    }
    to_rgb(last.1)
}

pub(super) fn reverse_path_cmds(cmds: &[IrPathCmd]) -> Vec<IrPathCmd> {
    let mut out = Vec::with_capacity(cmds.len());
    let mut i = 0usize;
    while i < cmds.len() {
        let IrPathCmd::MoveTo(sx, sy) = cmds[i] else {
            i += 1;
            continue;
        };
        i += 1;
        enum Seg {
            Line((f32, f32)),
            Quad((f32, f32), (f32, f32)),
            Cubic((f32, f32), (f32, f32), (f32, f32)),
        }
        let mut segs: Vec<Seg> = Vec::new();
        let mut cur = (sx, sy);
        let mut closed = false;
        while i < cmds.len() {
            match cmds[i] {
                IrPathCmd::MoveTo(..) => break,
                IrPathCmd::LineTo(x, y) => {
                    segs.push(Seg::Line(cur));
                    cur = (x, y);
                    i += 1;
                },
                IrPathCmd::QuadTo(cx, cy, x, y) => {
                    segs.push(Seg::Quad(cur, (cx, cy)));
                    cur = (x, y);
                    i += 1;
                },
                IrPathCmd::CubicTo(c1x, c1y, c2x, c2y, x, y) => {
                    segs.push(Seg::Cubic(cur, (c1x, c1y), (c2x, c2y)));
                    cur = (x, y);
                    i += 1;
                },
                IrPathCmd::Close => {
                    closed = true;
                    i += 1;
                    break;
                },
            }
        }
        if closed && ((cur.0 - sx).abs() > 1e-6 || (cur.1 - sy).abs() > 1e-6) {
            segs.push(Seg::Line(cur));
            cur = (sx, sy);
        }
        out.push(IrPathCmd::MoveTo(cur.0, cur.1));
        for seg in segs.into_iter().rev() {
            match seg {
                Seg::Line(a) => out.push(IrPathCmd::LineTo(a.0, a.1)),
                Seg::Quad(a, c) => out.push(IrPathCmd::QuadTo(c.0, c.1, a.0, a.1)),
                Seg::Cubic(a, c1, c2) => out.push(IrPathCmd::CubicTo(c2.0, c2.1, c1.0, c1.1, a.0, a.1)),
            }
        }
        if closed {
            out.push(IrPathCmd::Close);
        }
    }
    out
}

pub(super) fn append_geom_as_path_cmds(geom: &IrGeom, out: &mut Vec<IrPathCmd>) {
    const KAPPA: f32 = 0.552_284_8;
    match geom {
        IrGeom::Path(cmds) => out.extend_from_slice(cmds),
        IrGeom::Rect { x, y, w, h, rx, ry } => {
            if *w <= 0.0 || *h <= 0.0 {
                return;
            }
            let rx = if *rx > 0.0 && *ry > 0.0 {
                rx.min(*w * 0.5)
            } else {
                0.0
            };
            let ry = if rx > 0.0 && *ry > 0.0 {
                ry.min(*h * 0.5)
            } else {
                0.0
            };
            let x2 = *x + *w;
            let y2 = *y + *h;
            // Lottie rectangles start at the top-right corner and proceed clockwise.
            if rx <= 0.0 || ry <= 0.0 {
                out.push(IrPathCmd::MoveTo(x2, *y));
                out.push(IrPathCmd::LineTo(x2, y2));
                out.push(IrPathCmd::LineTo(*x, y2));
                out.push(IrPathCmd::LineTo(*x, *y));
                out.push(IrPathCmd::LineTo(x2, *y));
                out.push(IrPathCmd::Close);
            } else {
                let kx = rx * KAPPA;
                let ky = ry * KAPPA;
                out.push(IrPathCmd::MoveTo(x2, *y + ry));
                out.push(IrPathCmd::LineTo(x2, y2 - ry));
                out.push(IrPathCmd::CubicTo(x2, y2 - ry + ky, x2 - rx + kx, y2, x2 - rx, y2));
                out.push(IrPathCmd::LineTo(*x + rx, y2));
                out.push(IrPathCmd::CubicTo(*x + rx - kx, y2, *x, y2 - ry + ky, *x, y2 - ry));
                out.push(IrPathCmd::LineTo(*x, *y + ry));
                out.push(IrPathCmd::CubicTo(*x, *y + ry - ky, *x + rx - kx, *y, *x + rx, *y));
                out.push(IrPathCmd::LineTo(x2 - rx, *y));
                out.push(IrPathCmd::CubicTo(x2 - rx + kx, *y, x2, *y + ry - ky, x2, *y + ry));
                out.push(IrPathCmd::Close);
            }
        },
        IrGeom::Circle { cx, cy, r } => {
            if *r > 0.0 {
                append_ellipse_cmds(*cx, *cy, *r, *r, out);
            }
        },
        IrGeom::Ellipse { cx, cy, rx, ry } => {
            if *rx > 0.0 && *ry > 0.0 {
                append_ellipse_cmds(*cx, *cy, *rx, *ry, out);
            }
        },
        IrGeom::Line { x1, y1, x2, y2 } => {
            out.push(IrPathCmd::MoveTo(*x1, *y1));
            out.push(IrPathCmd::LineTo(*x2, *y2));
        },
    }
}

pub(super) fn append_fixed_topology_rect_cmds(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    rad: f32,
    out: &mut Vec<IrPathCmd>,
) {
    const KAPPA: f32 = 0.552_284_8;
    let r = rad.clamp(0.0, (w.min(h) * 0.5).max(0.0));
    let k = r * KAPPA;
    let x2 = x + w;
    let y2 = y + h;
    // Lottie rectangles start at the top-right corner `(x + w, y + r)` and proceed clockwise.
    out.push(IrPathCmd::MoveTo(x2, y + r));
    out.push(IrPathCmd::LineTo(x2, y2 - r));
    out.push(IrPathCmd::CubicTo(x2, y2 - r + k, x2 - r + k, y2, x2 - r, y2));
    out.push(IrPathCmd::LineTo(x + r, y2));
    out.push(IrPathCmd::CubicTo(x + r - k, y2, x, y2 - r + k, x, y2 - r));
    out.push(IrPathCmd::LineTo(x, y + r));
    out.push(IrPathCmd::CubicTo(x, y + r - k, x + r - k, y, x + r, y));
    out.push(IrPathCmd::LineTo(x2 - r, y));
    out.push(IrPathCmd::CubicTo(x2 - r + k, y, x2, y + r - k, x2, y + r));
    out.push(IrPathCmd::Close);
}

pub(super) fn append_ellipse_cmds(cx: f32, cy: f32, rx: f32, ry: f32, out: &mut Vec<IrPathCmd>) {
    const KAPPA: f32 = 0.552_284_8;
    let kx = rx * KAPPA;
    let ky = ry * KAPPA;
    // Lottie ellipses start at 12 o'clock (top) and proceed clockwise.
    out.push(IrPathCmd::MoveTo(cx, cy - ry));
    out.push(IrPathCmd::CubicTo(cx + kx, cy - ry, cx + rx, cy - ky, cx + rx, cy));
    out.push(IrPathCmd::CubicTo(cx + rx, cy + ky, cx + kx, cy + ry, cx, cy + ry));
    out.push(IrPathCmd::CubicTo(cx - kx, cy + ry, cx - rx, cy + ky, cx - rx, cy));
    out.push(IrPathCmd::CubicTo(cx - rx, cy - ky, cx - kx, cy - ry, cx, cy - ry));
    out.push(IrPathCmd::Close);
}

pub(super) fn lerp_path_cmds(a: &[IrPathCmd], b: &[IrPathCmd], t: f32) -> Vec<IrPathCmd> {
    if a.len() != b.len() {
        return if t >= 1.0 { b.to_vec() } else { a.to_vec() };
    }
    let lerp = |u: f32, v: f32| u + (v - u) * t;
    let mut cmds = Vec::with_capacity(a.len());
    for (ca, cb) in a.iter().zip(b.iter()) {
        cmds.push(match (*ca, *cb) {
            (IrPathCmd::MoveTo(x1, y1), IrPathCmd::MoveTo(x2, y2)) => {
                IrPathCmd::MoveTo(lerp(x1, x2), lerp(y1, y2))
            },
            (IrPathCmd::LineTo(x1, y1), IrPathCmd::LineTo(x2, y2)) => {
                IrPathCmd::LineTo(lerp(x1, x2), lerp(y1, y2))
            },
            (IrPathCmd::QuadTo(ax1, ay1, ax, ay), IrPathCmd::QuadTo(bx1, by1, bx, by)) => {
                IrPathCmd::QuadTo(lerp(ax1, bx1), lerp(ay1, by1), lerp(ax, bx), lerp(ay, by))
            },
            (
                IrPathCmd::CubicTo(ax1, ay1, ax2, ay2, ax, ay),
                IrPathCmd::CubicTo(bx1, by1, bx2, by2, bx, by),
            ) => IrPathCmd::CubicTo(
                lerp(ax1, bx1),
                lerp(ay1, by1),
                lerp(ax2, bx2),
                lerp(ay2, by2),
                lerp(ax, bx),
                lerp(ay, by),
            ),
            (IrPathCmd::Close, IrPathCmd::Close) => IrPathCmd::Close,
            _ => *ca,
        });
    }
    cmds
}

pub(super) fn eval_morphed_path_cmds(kfs: &[Kf<Vec<IrPathCmd>>], frame: f32) -> Option<Vec<IrPathCmd>> {
    if kfs.is_empty() {
        return None;
    }
    if frame <= kfs[0].frame || kfs.len() == 1 {
        return Some(kfs[0].value.clone());
    }
    let last = kfs.last()?;
    if frame >= last.frame {
        return Some(last.value.clone());
    }
    for i in 0..kfs.len() - 1 {
        let a = &kfs[i];
        let b = &kfs[i + 1];
        if frame <= b.frame {
            let span = b.frame - a.frame;
            let raw = if span > 1e-5 {
                ((frame - a.frame) / span).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let t = a.easing.evaluate(raw);
            return Some(lerp_path_cmds(&a.value, &b.value, t));
        }
    }
    Some(last.value.clone())
}

pub(super) fn estimate_morphed_path_length(kfs: &[Kf<Vec<IrPathCmd>>], frame: f32) -> Option<f32> {
    eval_morphed_path_cmds(kfs, frame).map(|cmds| estimate_geom_length(&IrGeom::Path(cmds)))
}

pub(super) fn sample_alpha_stops_side(stops: &[(f32, f32)], t: f32, right_side: bool) -> f32 {
    if stops.is_empty() {
        return 1.0;
    }
    let exact = if right_side {
        stops.iter().rfind(|(o, _)| (*o - t).abs() < 1e-4)
    } else {
        stops.iter().find(|(o, _)| (*o - t).abs() < 1e-4)
    };
    if let Some((_, a)) = exact {
        return *a;
    }
    if t <= stops[0].0 || stops.len() == 1 {
        return stops[0].1;
    }
    let last = *stops.last().unwrap();
    if t >= last.0 {
        return last.1;
    }
    for i in 0..stops.len() - 1 {
        let (o0, a0) = stops[i];
        let (o1, a1) = stops[i + 1];
        if t < o1 {
            let span = o1 - o0;
            let f = if span > 1e-6 {
                ((t - o0) / span).clamp(0.0, 1.0)
            } else {
                1.0
            };
            return a0 + (a1 - a0) * f;
        }
    }
    last.1
}

pub(super) fn estimate_geom_length(geom: &IrGeom) -> f32 {
    match geom {
        IrGeom::Rect { w, h, rx, ry, .. } => {
            let r = rx.min(*ry).min(w.min(*h) * 0.5).max(0.0);
            2.0 * (w + h) - 8.0 * r + 2.0 * PI * r
        },
        IrGeom::Circle { r, .. } => 2.0 * PI * r.max(0.0),
        IrGeom::Ellipse { rx, ry, .. } => {
            // Ramanujan's ellipse perimeter approximation.
            let a = rx.max(0.0);
            let b = ry.max(0.0);
            if a + b <= 0.0 {
                0.0
            } else {
                PI * (3.0 * (a + b) - ((3.0 * a + b) * (a + 3.0 * b)).sqrt())
            }
        },
        IrGeom::Line { x1, y1, x2, y2 } => (x2 - x1).d_hypot(y2 - y1),
        IrGeom::Path(cmds) => {
            let mut total = 0.0f32;
            let mut cur = (0.0f32, 0.0f32);
            let mut start = (0.0f32, 0.0f32);
            for &cmd in cmds {
                match cmd {
                    IrPathCmd::MoveTo(x, y) => {
                        cur = (x, y);
                        start = cur;
                    },
                    IrPathCmd::LineTo(x, y) => {
                        total += (x - cur.0).d_hypot(y - cur.1);
                        cur = (x, y);
                    },
                    IrPathCmd::QuadTo(x1, y1, x, y) => {
                        total += approx_quad_len(cur, (x1, y1), (x, y));
                        cur = (x, y);
                    },
                    IrPathCmd::CubicTo(x1, y1, x2, y2, x, y) => {
                        total += approx_cubic_len(cur, (x1, y1), (x2, y2), (x, y));
                        cur = (x, y);
                    },
                    IrPathCmd::Close => {
                        total += (start.0 - cur.0).d_hypot(start.1 - cur.1);
                        cur = start;
                    },
                }
            }
            total
        },
    }
}

pub(super) fn approx_quad_len(p0: (f32, f32), p1: (f32, f32), p2: (f32, f32)) -> f32 {
    const N: usize = 8;
    let mut len = 0.0;
    let mut prev = p0;
    for i in 1..=N {
        let t = i as f32 / N as f32;
        let u = 1.0 - t;
        let pt = (
            u * u * p0.0 + 2.0 * u * t * p1.0 + t * t * p2.0,
            u * u * p0.1 + 2.0 * u * t * p1.1 + t * t * p2.1,
        );
        len += (pt.0 - prev.0).d_hypot(pt.1 - prev.1);
        prev = pt;
    }
    len
}

pub(super) fn approx_cubic_len(p0: (f32, f32), p1: (f32, f32), p2: (f32, f32), p3: (f32, f32)) -> f32 {
    const N: usize = 12;
    let mut len = 0.0;
    let mut prev = p0;
    for i in 1..=N {
        let t = i as f32 / N as f32;
        let u = 1.0 - t;
        let pt = (
            u * u * u * p0.0 + 3.0 * u * u * t * p1.0 + 3.0 * u * t * t * p2.0 + t * t * t * p3.0,
            u * u * u * p0.1 + 3.0 * u * u * t * p1.1 + 3.0 * u * t * t * p2.1 + t * t * t * p3.1,
        );
        len += (pt.0 - prev.0).d_hypot(pt.1 - prev.1);
        prev = pt;
    }
    len
}

#[inline]
pub(super) fn f32_from_val(v: &Value) -> Option<f32> {
    v.as_f64().map(|n| n as f32)
}

#[inline]
pub(super) fn f32_field(v: Option<&Value>) -> Option<f32> {
    v.and_then(f32_from_val)
}
