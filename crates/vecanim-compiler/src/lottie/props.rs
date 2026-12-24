use super::parsers::*;
use super::*;

// ============================================================================
// Property & keyframe parsing helpers
// ============================================================================

#[derive(Clone)]
pub(super) struct Kf<T> {
    pub(super) frame: f32,
    pub(super) value: T,
    pub(super) easing: IrSegEasing,
}

#[derive(Clone)]
pub(super) struct ScalarProp {
    pub(super) static_val: f32,
    pub(super) keyframes: Vec<Kf<f32>>,
}

impl ScalarProp {
    pub(super) fn is_animated(&self) -> bool {
        self.keyframes.len() >= 2
    }

    pub(super) fn initial(&self) -> f32 {
        self.keyframes.first().map(|k| k.value).unwrap_or(self.static_val)
    }

    pub(super) fn eval_at_frame(&self, frame: f32) -> f32 {
        if self.keyframes.is_empty() {
            return self.static_val;
        }
        if frame <= self.keyframes[0].frame || self.keyframes.len() == 1 {
            return self.keyframes[0].value;
        }
        let last = self.keyframes.last().unwrap();
        if frame >= last.frame {
            return last.value;
        }
        for i in 0..self.keyframes.len() - 1 {
            let a = &self.keyframes[i];
            let b = &self.keyframes[i + 1];
            if frame <= b.frame {
                let span = b.frame - a.frame;
                let raw = if span > 1e-5 {
                    ((frame - a.frame) / span).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                let t = a.easing.evaluate(raw);
                return a.value + (b.value - a.value) * t;
            }
        }
        last.value
    }

    pub(super) fn easing_for_subinterval(&self, f0: f32, f1: f32) -> Option<IrSegEasing> {
        for pair in self.keyframes.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            if f0 >= a.frame - 1e-4 && f1 <= b.frame + 1e-4 && f1 > f0 + 1e-6 {
                let span = f64::from(b.frame) - f64::from(a.frame);
                if span <= 1e-6 {
                    return Some(IrSegEasing::Linear);
                }
                let u0 = ((f64::from(f0) - f64::from(a.frame)) / span).clamp(0.0, 1.0);
                let u1 = ((f64::from(f1) - f64::from(a.frame)) / span).clamp(0.0, 1.0);
                if u0 <= 1e-6 && u1 >= 1.0 - 1e-6 {
                    return Some(a.easing);
                }
                return match a.easing {
                    IrSegEasing::CubicBezier(pts) => Some(reparameterize_cubic_bezier(pts, u0, u1)),
                    IrSegEasing::Linear => Some(IrSegEasing::Linear),
                    IrSegEasing::Discrete => Some(IrSegEasing::Discrete),
                    IrSegEasing::Steps(..) => Some(IrSegEasing::Linear),
                };
            }
        }
        None
    }
}

#[derive(Clone)]
pub(super) struct Vec2Prop {
    pub(super) static_val: [f32; 2],
    pub(super) keyframes: Vec<Kf<[f32; 2]>>,
    pub(super) y_easings: Option<Vec<IrSegEasing>>,
    pub(super) spatial: Option<Vec<([f32; 2], [f32; 2])>>,
}

impl Vec2Prop {
    pub(super) fn is_animated(&self) -> bool {
        self.keyframes.len() >= 2
    }

    pub(super) fn has_split_easing(&self) -> bool {
        self.y_easings.is_some()
    }

    pub(super) fn has_spatial(&self) -> bool {
        self.spatial.is_some()
    }

    pub(super) fn y_easing(&self, idx: usize) -> IrSegEasing {
        self.y_easings
            .as_ref()
            .and_then(|v| v.get(idx).copied())
            .unwrap_or(self.keyframes[idx].easing)
    }

    pub(super) fn axis_keyframes(&self, axis: usize) -> Vec<Kf<f32>> {
        self.keyframes
            .iter()
            .enumerate()
            .map(|(i, k)| Kf {
                frame: k.frame,
                value: k.value[axis],
                easing: if axis == 1 { self.y_easing(i) } else { k.easing },
            })
            .collect()
    }

    pub(super) fn sample_knot_pairs(&self) -> Vec<(f32, IrSegEasing)> {
        self.keyframes
            .iter()
            .enumerate()
            .map(|(i, k)| {
                let mut e = k.easing;
                if matches!(e, IrSegEasing::Linear) {
                    let ye = self.y_easing(i);
                    if !matches!(ye, IrSegEasing::Linear) {
                        e = ye;
                    } else if let Some((to, ti)) = self.spatial.as_ref().and_then(|s| s.get(i))
                        && (to[0].abs() > 1e-5
                            || to[1].abs() > 1e-5
                            || ti[0].abs() > 1e-5
                            || ti[1].abs() > 1e-5)
                    {
                        e = IrSegEasing::CubicBezier([0.5, 0.0, 0.5, 1.0]);
                    }
                }
                (k.frame, e)
            })
            .collect()
    }

    pub(super) fn initial(&self) -> [f32; 2] {
        self.keyframes.first().map(|k| k.value).unwrap_or(self.static_val)
    }

    pub(super) fn eval_at_frame(&self, frame: f32) -> [f32; 2] {
        if self.keyframes.is_empty() {
            return self.static_val;
        }
        if frame <= self.keyframes[0].frame || self.keyframes.len() == 1 {
            return self.keyframes[0].value;
        }
        let last = self.keyframes.last().unwrap();
        if frame >= last.frame {
            return last.value;
        }
        for i in 0..self.keyframes.len() - 1 {
            let a = &self.keyframes[i];
            let b = &self.keyframes[i + 1];
            if frame <= b.frame {
                let span = b.frame - a.frame;
                let raw = if span > 1e-5 {
                    ((frame - a.frame) / span).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                if matches!(a.easing, IrSegEasing::Discrete) {
                    return if raw >= 1.0 { b.value } else { a.value };
                }
                if let Some((to, ti)) = self.spatial.as_ref().and_then(|s| s.get(i))
                    && (to[0].abs() > 1e-5 || to[1].abs() > 1e-5 || ti[0].abs() > 1e-5 || ti[1].abs() > 1e-5)
                {
                    let t = a.easing.evaluate(raw);
                    return eval_spatial_cubic(a.value, *to, b.value, *ti, t);
                }
                let tx = a.easing.evaluate(raw);
                let ty = self.y_easing(i).evaluate(raw);
                return [
                    a.value[0] + (b.value[0] - a.value[0]) * tx,
                    a.value[1] + (b.value[1] - a.value[1]) * ty,
                ];
            }
        }
        last.value
    }
}

pub(super) fn eval_spatial_cubic(
    p0: [f32; 2],
    to: [f32; 2],
    p3: [f32; 2],
    ti: [f32; 2],
    t_arc: f32,
) -> [f32; 2] {
    let p1 = [p0[0] + to[0], p0[1] + to[1]];
    let p2 = [p3[0] + ti[0], p3[1] + ti[1]];
    let eval_b = |s: f64| -> [f64; 2] {
        let u = 1.0 - s;
        let b0 = u * u * u;
        let b1 = 3.0 * u * u * s;
        let b2 = 3.0 * u * s * s;
        let b3 = s * s * s;
        [
            b0 * f64::from(p0[0]) + b1 * f64::from(p1[0]) + b2 * f64::from(p2[0]) + b3 * f64::from(p3[0]),
            b0 * f64::from(p0[1]) + b1 * f64::from(p1[1]) + b2 * f64::from(p2[1]) + b3 * f64::from(p3[1]),
        ]
    };
    const N: usize = 32;
    let mut cum = [0.0f64; N + 1];
    let mut prev = eval_b(0.0);
    for k in 1..=N {
        let cur = eval_b(k as f64 / N as f64);
        cum[k] = cum[k - 1] + (cur[0] - prev[0]).d_hypot(cur[1] - prev[1]);
        prev = cur;
    }
    let total = cum[N];
    if total <= 1e-6 {
        return p0;
    }
    let target = f64::from(t_arc.clamp(0.0, 1.0)) * total;
    let mut s = 1.0f64;
    for k in 1..=N {
        if cum[k] >= target {
            let seg = cum[k] - cum[k - 1];
            let frac = if seg > 1e-9 {
                ((target - cum[k - 1]) / seg).clamp(0.0, 1.0)
            } else {
                0.0
            };
            s = ((k - 1) as f64 + frac) / N as f64;
            break;
        }
    }
    let pt = eval_b(s);
    [pt[0] as f32, pt[1] as f32]
}

#[derive(Clone)]
pub(super) struct ColorProp {
    pub(super) static_val: IrColor,
    pub(super) keyframes: Vec<Kf<IrColor>>,
}

impl ColorProp {
    pub(super) fn is_animated(&self) -> bool {
        self.keyframes.len() >= 2
    }

    pub(super) fn initial(&self) -> IrColor {
        self.keyframes.first().map(|k| k.value).unwrap_or(self.static_val)
    }
}

#[derive(Clone)]
pub(super) enum GeomAnim {
    Rect {
        p: Vec2Prop,
        s: Vec2Prop,
        r: ScalarProp,
    },
    Ellipse {
        p: Vec2Prop,
        s: Vec2Prop,
    },
    PolyStar {
        sy: i64,
        pt: ScalarProp,
        p: Vec2Prop,
        r: ScalarProp,
        or: ScalarProp,
        ir: ScalarProp,
        os: ScalarProp,
        is: ScalarProp,
    },
}

impl GeomAnim {
    pub(super) fn eval_geom_at_frame(&self, frame: f32) -> IrGeom {
        match self {
            Self::Rect { p, s, r } => {
                let [cx, cy] = p.eval_at_frame(frame);
                let [w, h] = s.eval_at_frame(frame);
                let w = w.max(0.0);
                let h = h.max(0.0);
                let rad = r.eval_at_frame(frame).clamp(0.0, (w.min(h) * 0.5).max(0.0));
                IrGeom::Rect {
                    x: cx - w * 0.5,
                    y: cy - h * 0.5,
                    w,
                    h,
                    rx: rad,
                    ry: rad,
                }
            },
            Self::Ellipse { p, s } => {
                let [cx, cy] = p.eval_at_frame(frame);
                let [w, h] = s.eval_at_frame(frame);
                IrGeom::Ellipse {
                    cx,
                    cy,
                    rx: (w * 0.5).max(0.0),
                    ry: (h * 0.5).max(0.0),
                }
            },
            Self::PolyStar {
                sy,
                pt,
                p,
                r,
                or,
                ir,
                os,
                is,
            } => {
                let force_cubic = os.is_animated() || (*sy != 2 && is.is_animated());
                IrGeom::Path(build_polystar_cmds(
                    *sy,
                    pt.eval_at_frame(frame),
                    p.eval_at_frame(frame),
                    r.eval_at_frame(frame),
                    or.eval_at_frame(frame),
                    ir.eval_at_frame(frame),
                    os.eval_at_frame(frame),
                    is.eval_at_frame(frame),
                    force_cubic,
                ))
            },
        }
    }

    pub(super) fn append_fixed_topology_cmds(&self, frame: f32, out: &mut Vec<IrPathCmd>) {
        match self {
            Self::Rect { p, s, r } => {
                let [cx, cy] = p.eval_at_frame(frame);
                let [w, h] = s.eval_at_frame(frame);
                let w = w.max(0.0);
                let h = h.max(0.0);
                let rad = r.eval_at_frame(frame).clamp(0.0, (w.min(h) * 0.5).max(0.0));
                append_fixed_topology_rect_cmds(cx - w * 0.5, cy - h * 0.5, w, h, rad, out);
            },
            Self::Ellipse { p, s } => {
                let [cx, cy] = p.eval_at_frame(frame);
                let [w, h] = s.eval_at_frame(frame);
                append_ellipse_cmds(cx, cy, (w * 0.5).max(0.0), (h * 0.5).max(0.0), out);
            },
            Self::PolyStar {
                sy,
                pt,
                p,
                r,
                or,
                ir,
                os,
                is,
            } => {
                let force_cubic = os.is_animated() || (*sy != 2 && is.is_animated());
                out.extend(build_polystar_cmds(
                    *sy,
                    pt.eval_at_frame(frame),
                    p.eval_at_frame(frame),
                    r.eval_at_frame(frame),
                    or.eval_at_frame(frame),
                    ir.eval_at_frame(frame),
                    os.eval_at_frame(frame),
                    is.eval_at_frame(frame),
                    force_cubic,
                ));
            },
        }
    }

    pub(super) fn has_constant_perimeter(&self) -> bool {
        match self {
            Self::Ellipse { s, .. } => !s.is_animated(),
            Self::Rect { s, r, .. } => !s.is_animated() && !r.is_animated(),
            Self::PolyStar {
                sy,
                pt,
                or,
                ir,
                os,
                is,
                ..
            } => {
                !pt.is_animated()
                    && !or.is_animated()
                    && !os.is_animated()
                    && (*sy == 2 || (!ir.is_animated() && !is.is_animated()))
            },
        }
    }

    /// Returns source keyframes of exact perimeter length when the geometry's perimeter is
    /// an exact affine-linear function of a single animated parameter AND the resulting
    /// static partial trim stays strictly inside `TrimRegime::Partial` across all eased extrema.
    pub(super) fn exact_partial_trim_perimeter_kfs(&self, tm: &TrimSpec) -> Option<Vec<Kf<f32>>> {
        let s_pct = tm.start.initial();
        let e_pct = tm.end.initial();
        let s_frac = (s_pct.min(e_pct) * 0.01).clamp(0.0, 1.0);
        let e_frac = (s_pct.max(e_pct) * 0.01).clamp(0.0, 1.0);
        let span_frac = e_frac - s_frac;
        if span_frac <= 1e-6 || span_frac >= 1.0 - 1e-6 {
            return None;
        }
        // Match `eval_dash`'s exact `1e-4` zero/full-span thresholds (no artificial inflation).
        let min_required_len = (1e-4 / span_frac).max(1e-4 / (1.0 - span_frac)).max(1e-4) * (1.0 + 1e-5);

        let kfs = match self {
            Self::Ellipse { p, s } => {
                if !(s.is_animated()
                    && !p.is_animated()
                    && !s.has_split_easing()
                    && !s.has_spatial()
                    && vec2_kfs_stay_in_min(&s.keyframes, 0.0))
                {
                    return None;
                }
                let non_zero = s
                    .keyframes
                    .iter()
                    .find(|k| f64::from(k.value[0]).d_hypot(f64::from(k.value[1])) > 1e-6);
                let uniform_ratio = match non_zero {
                    None => true,
                    Some(ref_kf) => {
                        let rw = f64::from(ref_kf.value[0]);
                        let rh = f64::from(ref_kf.value[1]);
                        let r_norm = rw.d_hypot(rh);
                        s.keyframes.iter().all(|k| {
                            let kw = f64::from(k.value[0]);
                            let kh = f64::from(k.value[1]);
                            let k_norm = kw.d_hypot(kh);
                            k_norm <= 1e-6 || (kw * rh - kh * rw).abs() <= 1e-4 * k_norm * r_norm
                        })
                    },
                };
                if !uniform_ratio {
                    return None;
                }
                s.keyframes
                    .iter()
                    .map(|kf| Kf {
                        frame: kf.frame,
                        value: estimate_geom_length(&IrGeom::Ellipse {
                            cx: 0.0,
                            cy: 0.0,
                            rx: (kf.value[0] * 0.5).max(0.0),
                            ry: (kf.value[1] * 0.5).max(0.0),
                        }),
                        easing: kf.easing,
                    })
                    .collect::<Vec<_>>()
            },
            Self::Rect { p, s, r } => {
                if s.is_animated()
                    && !p.is_animated()
                    && !r.is_animated()
                    && !s.has_split_easing()
                    && !s.has_spatial()
                    && r.initial() >= 0.0
                    && vec2_kfs_stay_in_min(&s.keyframes, r.initial() * 2.0)
                {
                    let rad = r.initial();
                    s.keyframes
                        .iter()
                        .map(|kf| Kf {
                            frame: kf.frame,
                            value: estimate_geom_length(&IrGeom::Rect {
                                x: 0.0,
                                y: 0.0,
                                w: kf.value[0].max(0.0),
                                h: kf.value[1].max(0.0),
                                rx: rad,
                                ry: rad,
                            }),
                            easing: kf.easing,
                        })
                        .collect()
                } else if r.is_animated() && !p.is_animated() && !s.is_animated() {
                    let [w0, h0] = s.initial();
                    let w = w0.max(0.0);
                    let h = h0.max(0.0);
                    let max_r0 = (w.min(h) * 0.5).max(0.0);
                    if !scalar_kfs_stay_in_range(&r.keyframes, 0.0, max_r0) {
                        return None;
                    }
                    r.keyframes
                        .iter()
                        .map(|kf| Kf {
                            frame: kf.frame,
                            value: estimate_geom_length(&IrGeom::Rect {
                                x: 0.0,
                                y: 0.0,
                                w,
                                h,
                                rx: kf.value,
                                ry: kf.value,
                            }),
                            easing: kf.easing,
                        })
                        .collect()
                } else {
                    return None;
                }
            },
            Self::PolyStar { .. } => return None,
        };
        if kfs.len() >= 2 && scalar_kfs_stay_in_range(&kfs, min_required_len, f32::INFINITY) {
            Some(kfs)
        } else {
            None
        }
    }

    pub(super) fn max_possible_length(&self) -> f32 {
        let max_vec2_dim = |v: &Vec2Prop| -> (f32, f32) {
            let mut mx = v.initial()[0].max(0.0);
            let mut my = v.initial()[1].max(0.0);
            for k in &v.keyframes {
                mx = mx.max(k.value[0].max(0.0));
                my = my.max(k.value[1].max(0.0));
            }
            for (i, pair) in v.keyframes.windows(2).enumerate() {
                let (a, b) = (&pair[0], &pair[1]);
                let (xlo, xhi) = easing_value_range(a.easing);
                let (ylo, yhi) = easing_value_range(v.y_easing(i));
                for x in [xlo, xhi] {
                    let vx = f64::from(a.value[0]) + (f64::from(b.value[0]) - f64::from(a.value[0])) * x;
                    mx = mx.max((vx as f32).max(0.0));
                }
                for y in [ylo, yhi] {
                    let vy = f64::from(a.value[1]) + (f64::from(b.value[1]) - f64::from(a.value[1])) * y;
                    my = my.max((vy as f32).max(0.0));
                }
            }
            (mx, my)
        };
        match self {
            Self::Ellipse { s, .. } => {
                let (mx, my) = max_vec2_dim(s);
                estimate_geom_length(&IrGeom::Ellipse {
                    cx: 0.0,
                    cy: 0.0,
                    rx: mx * 0.5,
                    ry: my * 0.5,
                })
            },
            Self::Rect { s, .. } => {
                let (mx, my) = max_vec2_dim(s);
                2.0 * (mx + my)
            },
            Self::PolyStar { pt, or, ir, .. } => {
                let max_scalar = |sp: &ScalarProp| -> f32 {
                    let mut m = sp.initial().max(0.0);
                    for k in &sp.keyframes {
                        m = m.max(k.value.max(0.0));
                    }
                    for pair in sp.keyframes.windows(2) {
                        let (a, b) = (&pair[0], &pair[1]);
                        let (lo, hi) = easing_value_range(a.easing);
                        for x in [lo, hi] {
                            let v = f64::from(a.value) + (f64::from(b.value) - f64::from(a.value)) * x;
                            m = m.max((v as f32).max(0.0));
                        }
                    }
                    m
                };
                let max_pts = max_scalar(pt).round().clamp(3.0, 64.0);
                let max_or = max_scalar(or);
                let max_ir = max_scalar(ir);
                2.0 * max_pts * (max_or + max_ir)
            },
        }
    }

    pub(super) fn for_each_keyframe_list(&self, f: &mut impl FnMut(&[(f32, IrSegEasing)])) {
        match self {
            Self::Rect { p, s, r } => {
                let pk = p.sample_knot_pairs();
                let mut sk = s.sample_knot_pairs();
                append_vec2_zero_crossing_knots(s, &mut sk);
                let mut rk: Vec<_> = r.keyframes.iter().map(|k| (k.frame, k.easing)).collect();
                // Insert exact linear radius clamp-crossing frames (`0.0` and `min(w, h) * 0.5`)
                // so trimmed / compound rounded rects hit the clamp knee cleanly.
                if !s.is_animated() && r.is_animated() {
                    let [w0, h0] = s.initial();
                    let max_r0 = (w0.min(h0) * 0.5).max(0.0);
                    for pair in r.keyframes.windows(2) {
                        let (a, b) = (&pair[0], &pair[1]);
                        if matches!(a.easing, IrSegEasing::Linear) && (b.value - a.value).abs() > 1e-6 {
                            for limit in [0.0f32, max_r0] {
                                if (a.value < limit && b.value > limit)
                                    || (a.value > limit && b.value < limit)
                                {
                                    let frac = (limit - a.value) / (b.value - a.value);
                                    let f_cross = a.frame + frac * (b.frame - a.frame);
                                    rk.push((f_cross, IrSegEasing::Linear));
                                }
                            }
                        }
                    }
                    rk.sort_by(|a, b| a.0.total_cmp(&b.0));
                }
                f(&pk);
                f(&sk);
                f(&rk);
            },
            Self::Ellipse { p, s } => {
                let pk = p.sample_knot_pairs();
                let mut sk = s.sample_knot_pairs();
                append_vec2_zero_crossing_knots(s, &mut sk);
                f(&pk);
                f(&sk);
            },
            Self::PolyStar {
                pt,
                p,
                r,
                or,
                ir,
                os,
                is,
                ..
            } => {
                let pk = p.sample_knot_pairs();
                let mut ptk: Vec<_> = pt.keyframes.iter().map(|k| (k.frame, k.easing)).collect();
                // Insert integer-crossing knots for animated polygon/star point counts so every
                // intermediate integer side count (e.g., 4 -> 5 -> 6 -> 7 -> 8) is sampled.
                for pair in pt.keyframes.windows(2) {
                    let (a, b) = (&pair[0], &pair[1]);
                    if matches!(a.easing, IrSegEasing::Discrete) || (b.frame - a.frame).abs() <= 1e-5 {
                        continue;
                    }
                    let lo_i = a.value.min(b.value).floor() as i32;
                    let hi_i = a.value.max(b.value).floor() as i32;
                    if hi_i > lo_i && (hi_i - lo_i) <= 64 {
                        let inc = b.value > a.value;
                        for k_int in (lo_i + 1)..=hi_i {
                            let target = k_int as f32;
                            let mut f0 = a.frame;
                            let mut f1 = b.frame;
                            for _ in 0..20 {
                                let fm = 0.5 * (f0 + f1);
                                let vm = pt.eval_at_frame(fm);
                                if (vm < target) == inc {
                                    f0 = fm;
                                } else {
                                    f1 = fm;
                                }
                            }
                            // Insert a pre-step bracket immediately before the vertex-count jump
                            // so position/radius/rotation interpolate continuously up to `f1`
                            // before stepping discretely to the new polygon/star topology.
                            let f_pre = (f1 - 1e-3).max(a.frame);
                            if f_pre > a.frame + 1e-4 && f_pre < f1 - 1e-5 {
                                ptk.push((f_pre, IrSegEasing::Discrete));
                            }
                            ptk.push((f1, IrSegEasing::Linear));
                            // When decreasing across an integer right at `a.frame` (e.g. `5 -> 4`),
                            // `f1` can sit so close to `a.frame` that normalized-time dedup removes
                            // it; also insert an interior post-drop sample so the new topology
                            // takes effect immediately after `a.frame`.
                            if !inc && (f1 - a.frame) < (b.frame - a.frame) * 0.01 {
                                let f_post = a.frame + (b.frame - a.frame) * 0.01;
                                ptk.push((f_post, IrSegEasing::Linear));
                            }
                        }
                    }
                }
                ptk.sort_by(|a, b| a.0.total_cmp(&b.0));
                let mut rk: Vec<_> = r.keyframes.iter().map(|k| (k.frame, k.easing)).collect();
                // Adaptively subdivide rotation spans by evaluated angle change (<= 15 deg per step)
                // so nonlinear/eased rapid rotation never shrinks a polygon/star during PathMorph.
                for pair in r.keyframes.windows(2) {
                    let (a, b) = (&pair[0], &pair[1]);
                    if matches!(a.easing, IrSegEasing::Discrete) || b.frame <= a.frame + 1e-4 {
                        continue;
                    }
                    let mut stack: Vec<(f32, f32, f32, f32, u8)> =
                        vec![(a.frame, b.frame, r.eval_at_frame(a.frame), r.eval_at_frame(b.frame), 0)];
                    let mut added = 0usize;
                    while let Some((f0, f1, v0, v1, depth)) = stack.pop() {
                        if added >= 256 || depth >= 10 || f1 - f0 <= 1e-3 {
                            continue;
                        }
                        let fm = 0.5 * (f0 + f1);
                        let vm = r.eval_at_frame(fm);
                        let span_deg = (v1 - v0).abs().max((vm - v0).abs()).max((v1 - vm).abs());
                        let mid_err = (vm - 0.5 * (v0 + v1)).abs();
                        if span_deg > 15.0 || mid_err > 5.0 {
                            rk.push((fm, IrSegEasing::Linear));
                            added += 1;
                            stack.push((fm, f1, vm, v1, depth + 1));
                            stack.push((f0, fm, v0, vm, depth + 1));
                        }
                    }
                }
                rk.sort_by(|a, b| a.0.total_cmp(&b.0));
                let ork: Vec<_> = or.keyframes.iter().map(|k| (k.frame, k.easing)).collect();
                let irk: Vec<_> = ir.keyframes.iter().map(|k| (k.frame, k.easing)).collect();
                let osk: Vec<_> = os.keyframes.iter().map(|k| (k.frame, k.easing)).collect();
                let isk: Vec<_> = is.keyframes.iter().map(|k| (k.frame, k.easing)).collect();
                f(&pk);
                f(&ptk);
                f(&rk);
                f(&ork);
                f(&irk);
                f(&osk);
                f(&isk);
            },
        }
    }
}

pub(super) fn append_scalar_zero_crossing_knots(kfs: &[Kf<f32>], pairs: &mut Vec<(f32, IrSegEasing)>) {
    let mut added = false;
    for pair in kfs.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        if matches!(a.easing, IrSegEasing::Linear)
            && ((a.value < 0.0 && b.value > 0.0) || (a.value > 0.0 && b.value < 0.0))
        {
            let frac = -a.value / (b.value - a.value);
            let f_cross = a.frame + frac * (b.frame - a.frame);
            pairs.push((f_cross, IrSegEasing::Linear));
            added = true;
        }
    }
    if added {
        pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
    }
}

pub(super) fn append_vec2_zero_crossing_knots(prop: &Vec2Prop, pairs: &mut Vec<(f32, IrSegEasing)>) {
    if !prop.is_animated() {
        return;
    }
    let sx = prop.axis_keyframes(0);
    let sy = prop.axis_keyframes(1);
    append_scalar_zero_crossing_knots(&sx, pairs);
    append_scalar_zero_crossing_knots(&sy, pairs);
}

#[derive(Clone)]
pub(super) struct LoweredGeom {
    pub(super) geom: IrGeom,
    pub(super) morph: Option<Vec<Kf<Vec<IrPathCmd>>>>,
    pub(super) geom_anim: Option<GeomAnim>,
    pub(super) ccw: bool,
}

#[derive(Clone, Copy)]
pub(super) struct SampleKnot {
    pub(super) u: f32,
    pub(super) local_frame: f32,
    pub(super) is_source: bool,
    pub(super) is_pre_jump: bool,
    pub(super) is_bracket: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TrimRegime {
    Zero,
    Partial,
    Full,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum TrimIntervals {
    Zero,
    Full,
    Single(f32, f32),
    Wrap(f32, f32),
}

pub(super) fn eval_trim_intervals(
    my_len: f32,
    cum_before: f32,
    total_len: f32,
    s_pct: f32,
    e_pct: f32,
    o_deg: f32,
) -> TrimIntervals {
    if my_len <= 1e-4 || total_len <= 1e-4 {
        return TrimIntervals::Zero;
    }
    let s_raw = (s_pct.min(e_pct) * 0.01).clamp(0.0, 1.0);
    let e_raw = (s_pct.max(e_pct) * 0.01).clamp(0.0, 1.0);
    let glob_span = e_raw - s_raw;
    let len_g = glob_span * total_len;
    if len_g <= 1e-4 {
        return TrimIntervals::Zero;
    }
    if len_g >= total_len - 1e-4 {
        return TrimIntervals::Full;
    }
    let shift = (o_deg / 360.0).rem_euclid(1.0);
    let a0 = (s_raw + shift).rem_euclid(1.0) * total_len;
    let pieces: [(f32, f32); 2] = if a0 + len_g <= total_len {
        [(a0, a0 + len_g), (0.0, 0.0)]
    } else {
        [(0.0, a0 + len_g - total_len), (a0, total_len)]
    };
    let g0 = cum_before;
    let g1 = cum_before + my_len;
    let mut hits = [(0.0f32, 0.0f32); 2];
    let mut hit_count = 0usize;
    for &(lo, hi) in &pieces {
        if hi <= lo {
            continue;
        }
        let ia = lo.max(g0) - g0;
        let ib = hi.min(g1) - g0;
        if ib - ia > 1e-5 {
            hits[hit_count] = (ia, ib);
            hit_count += 1;
        }
    }
    match hit_count {
        0 => TrimIntervals::Zero,
        1 => {
            let (ia, ib) = hits[0];
            let span = ib - ia;
            if span <= 1e-4 {
                TrimIntervals::Zero
            } else if span >= my_len - 1e-4 {
                TrimIntervals::Full
            } else {
                TrimIntervals::Single(ia, ib)
            }
        },
        _ => {
            // `pieces[0]` starts at 0 and `pieces[1]` ends at `total_len`, so `hits[0]` is
            // `(0, ib1)` and `hits[1]` is `(ia2, my_len)`.
            let (_, ib1) = hits[0];
            let (ia2, _) = hits[1];
            let span = ib1 + (my_len - ia2);
            if span <= 1e-4 {
                TrimIntervals::Zero
            } else if span >= my_len - 1e-4 {
                TrimIntervals::Full
            } else {
                TrimIntervals::Wrap(ib1, ia2)
            }
        },
    }
}

pub(super) fn eval_trim_dash_slice(
    my_len: f32,
    cum_before: f32,
    total_len: f32,
    s_pct: f32,
    e_pct: f32,
    o_deg: f32,
) -> ([f32; 2], f32, TrimRegime) {
    match eval_trim_intervals(my_len, cum_before, total_len, s_pct, e_pct, o_deg) {
        TrimIntervals::Zero => ([0.0, my_len.max(1.0) * 1.01 + 2.0], 1.0, TrimRegime::Zero),
        TrimIntervals::Full => ([my_len * 1.01 + 1.0, 0.0], 0.0, TrimRegime::Full),
        TrimIntervals::Single(ia, ib) => {
            let span = ib - ia;
            ([span, (my_len - span).max(0.0)], -ia, TrimRegime::Partial)
        },
        TrimIntervals::Wrap(ib1, ia2) => {
            let span = ib1 + (my_len - ia2);
            ([span, (my_len - span).max(0.0)], -ia2, TrimRegime::Partial)
        },
    }
}

pub(super) fn lowered_geom_len_at(g: &LoweredGeom, lf: Option<f32>) -> f32 {
    if let Some(f) = lf {
        if let Some(kfs) = &g.morph {
            return estimate_morphed_path_length(kfs, f).unwrap_or_else(|| estimate_geom_length(&g.geom));
        }
        if let Some(ga) = &g.geom_anim {
            return estimate_geom_length(&ga.eval_geom_at_frame(f));
        }
    }
    estimate_geom_length(&g.geom)
}

pub(super) fn lowered_geom_cmds_at(g: &LoweredGeom, lf: Option<f32>) -> Vec<IrPathCmd> {
    if let Some(f) = lf {
        if let Some(kfs) = &g.morph {
            return eval_path_morph_at_frame(kfs, f);
        }
        if let Some(ga) = &g.geom_anim {
            let mut cmds = Vec::new();
            append_geom_as_path_cmds(&ga.eval_geom_at_frame(f), &mut cmds);
            return cmds;
        }
    }
    let mut cmds = Vec::new();
    append_geom_as_path_cmds(&g.geom, &mut cmds);
    cmds
}

pub(super) fn eval_path_morph_at_frame(kfs: &[Kf<Vec<IrPathCmd>>], frame: f32) -> Vec<IrPathCmd> {
    let Some(first) = kfs.first() else {
        return Vec::new();
    };
    if kfs.len() == 1 || frame <= first.frame {
        return first.value.clone();
    }
    let last = kfs.last().unwrap();
    if frame >= last.frame {
        return last.value.clone();
    }
    for pair in kfs.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        if frame < b.frame {
            let span = b.frame - a.frame;
            let raw = if span > 1e-6 {
                ((frame - a.frame) / span).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let t = a.easing.evaluate(raw);
            return lerp_path_cmds(&a.value, &b.value, t);
        }
    }
    last.value.clone()
}

#[derive(Clone, Copy)]
pub(super) enum PathSeg {
    Line((f32, f32), (f32, f32), f32),
    Cubic((f32, f32), (f32, f32), (f32, f32), (f32, f32), f32),
}

impl PathSeg {
    pub(super) fn len(self) -> f32 {
        match self {
            Self::Line(_, _, l) | Self::Cubic(_, _, _, _, l) => l,
        }
    }

    pub(super) fn point_at_dist(self, dist: f32) -> (f32, f32) {
        match self {
            Self::Line(a, b, l) => {
                let t = if l > 1e-7 { (dist / l).clamp(0.0, 1.0) } else { 0.0 };
                (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)
            },
            Self::Cubic(p0, p1, p2, p3, l) => {
                let t = cubic_t_for_arclen(p0, p1, p2, p3, dist.clamp(0.0, l));
                eval_cubic_pt(p0, p1, p2, p3, t)
            },
        }
    }
}

pub(super) fn eval_cubic_pt(
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    p3: (f32, f32),
    t: f32,
) -> (f32, f32) {
    let u = 1.0 - t;
    (
        u * u * u * p0.0 + 3.0 * u * u * t * p1.0 + 3.0 * u * t * t * p2.0 + t * t * t * p3.0,
        u * u * u * p0.1 + 3.0 * u * u * t * p1.1 + 3.0 * u * t * t * p2.1 + t * t * t * p3.1,
    )
}

pub(super) fn cubic_t_for_arclen(
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    p3: (f32, f32),
    target: f32,
) -> f32 {
    if target <= 0.0 {
        return 0.0;
    }
    const N: usize = 12;
    let mut acc = 0.0f32;
    let mut prev = p0;
    for i in 1..=N {
        let t1 = i as f32 / N as f32;
        let pt = eval_cubic_pt(p0, p1, p2, p3, t1);
        let seg = (pt.0 - prev.0).d_hypot(pt.1 - prev.1);
        if acc + seg >= target && seg > 1e-7 {
            let t0 = (i - 1) as f32 / N as f32;
            let frac = ((target - acc) / seg).clamp(0.0, 1.0);
            return t0 + (t1 - t0) * frac;
        }
        acc += seg;
        prev = pt;
    }
    1.0
}

pub(super) fn split_cubic_sub(
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    p3: (f32, f32),
    t0: f32,
    t1: f32,
) -> [(f32, f32); 4] {
    let lerp2 = |a: (f32, f32), b: (f32, f32), t: f32| (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
    let right = |a: (f32, f32), b: (f32, f32), c: (f32, f32), d: (f32, f32), t: f32| {
        let ab = lerp2(a, b, t);
        let bc = lerp2(b, c, t);
        let cd = lerp2(c, d, t);
        let abc = lerp2(ab, bc, t);
        let bcd = lerp2(bc, cd, t);
        let abcd = lerp2(abc, bcd, t);
        [abcd, bcd, cd, d]
    };
    let left = |a: (f32, f32), b: (f32, f32), c: (f32, f32), d: (f32, f32), t: f32| {
        let ab = lerp2(a, b, t);
        let bc = lerp2(b, c, t);
        let cd = lerp2(c, d, t);
        let abc = lerp2(ab, bc, t);
        let bcd = lerp2(bc, cd, t);
        let abcd = lerp2(abc, bcd, t);
        [a, ab, abc, abcd]
    };
    let [r0, r1, r2, r3] = right(p0, p1, p2, p3, t0);
    let rem = (1.0 - t0).max(1e-7);
    let s = ((t1 - t0) / rem).clamp(0.0, 1.0);
    left(r0, r1, r2, r3, s)
}

pub(super) fn collect_path_segs(cmds: &[IrPathCmd]) -> Vec<PathSeg> {
    let mut segs = Vec::new();
    let mut cur = (0.0f32, 0.0f32);
    let mut start = (0.0f32, 0.0f32);
    for &cmd in cmds {
        match cmd {
            IrPathCmd::MoveTo(x, y) => {
                cur = (x, y);
                start = cur;
            },
            IrPathCmd::LineTo(x, y) => {
                let p = (x, y);
                let l = (p.0 - cur.0).d_hypot(p.1 - cur.1);
                if l > 1e-7 {
                    segs.push(PathSeg::Line(cur, p, l));
                }
                cur = p;
            },
            IrPathCmd::QuadTo(x1, y1, x, y) => {
                let p = (x, y);
                let c1 = (cur.0 + (x1 - cur.0) * (2.0 / 3.0), cur.1 + (y1 - cur.1) * (2.0 / 3.0));
                let c2 = (p.0 + (x1 - p.0) * (2.0 / 3.0), p.1 + (y1 - p.1) * (2.0 / 3.0));
                let l = approx_cubic_len(cur, c1, c2, p);
                if l > 1e-7 {
                    segs.push(PathSeg::Cubic(cur, c1, c2, p, l));
                }
                cur = p;
            },
            IrPathCmd::CubicTo(x1, y1, x2, y2, x, y) => {
                let p = (x, y);
                let c1 = (x1, y1);
                let c2 = (x2, y2);
                let l = approx_cubic_len(cur, c1, c2, p);
                if l > 1e-7 {
                    segs.push(PathSeg::Cubic(cur, c1, c2, p, l));
                }
                cur = p;
            },
            IrPathCmd::Close => {
                let l = (start.0 - cur.0).d_hypot(start.1 - cur.1);
                if l > 1e-7 {
                    segs.push(PathSeg::Line(cur, start, l));
                }
                cur = start;
            },
        }
    }
    segs
}

pub(super) fn last_path_point(cmds: &[IrPathCmd]) -> Option<(f32, f32)> {
    for &cmd in cmds.iter().rev() {
        match cmd {
            IrPathCmd::MoveTo(x, y)
            | IrPathCmd::LineTo(x, y)
            | IrPathCmd::QuadTo(_, _, x, y)
            | IrPathCmd::CubicTo(_, _, _, _, x, y) => return Some((x, y)),
            IrPathCmd::Close => {},
        }
    }
    None
}

pub(super) fn append_path_interval(
    segs: &[PathSeg],
    d0: f32,
    d1: f32,
    allow_continue: bool,
    out: &mut Vec<IrPathCmd>,
) {
    if d1 - d0 <= 1e-5 {
        return;
    }
    let mut acc = 0.0f32;
    let (mut started, mut last_pt) = if allow_continue {
        match last_path_point(out) {
            Some(pt) => (true, pt),
            None => (false, (0.0f32, 0.0f32)),
        }
    } else {
        (false, (0.0f32, 0.0f32))
    };
    for &seg in segs {
        let sl = seg.len();
        let next_acc = acc + sl;
        if next_acc > d0 && acc < d1 {
            let lo = (d0 - acc).max(0.0);
            let hi = (d1 - acc).min(sl);
            if hi - lo > 1e-6 {
                match seg {
                    PathSeg::Line(a, b, l) => {
                        let t0 = (lo / l).clamp(0.0, 1.0);
                        let t1 = (hi / l).clamp(0.0, 1.0);
                        let p_start = (a.0 + (b.0 - a.0) * t0, a.1 + (b.1 - a.1) * t0);
                        let p_end = (a.0 + (b.0 - a.0) * t1, a.1 + (b.1 - a.1) * t1);
                        if !started || (p_start.0 - last_pt.0).d_hypot(p_start.1 - last_pt.1) > 1e-4 {
                            out.push(IrPathCmd::MoveTo(p_start.0, p_start.1));
                            started = true;
                        }
                        out.push(IrPathCmd::LineTo(p_end.0, p_end.1));
                        last_pt = p_end;
                    },
                    PathSeg::Cubic(p0, p1, p2, p3, _) => {
                        let t0 = cubic_t_for_arclen(p0, p1, p2, p3, lo);
                        let t1 = cubic_t_for_arclen(p0, p1, p2, p3, hi);
                        let [s0, s1, s2, s3] = split_cubic_sub(p0, p1, p2, p3, t0, t1);
                        if !started || (s0.0 - last_pt.0).d_hypot(s0.1 - last_pt.1) > 1e-4 {
                            out.push(IrPathCmd::MoveTo(s0.0, s0.1));
                            started = true;
                        }
                        out.push(IrPathCmd::CubicTo(s1.0, s1.1, s2.0, s2.1, s3.0, s3.1));
                        last_pt = s3;
                    },
                }
            }
        }
        acc = next_acc;
        if acc >= d1 {
            break;
        }
    }
}

pub(super) struct TrimFillSample {
    pub(super) total_len: f32,
    pub(super) start_pt: (f32, f32),
    pub(super) end_pt: (f32, f32),
    pub(super) meet_pt: (f32, f32),
    pub(super) meet_at_seam: bool,
    pub(super) pieces: Vec<(Vec<IrPathCmd>, (f32, f32))>,
}

pub(super) fn eval_trim_meet_dist(
    my_len: f32,
    cum_before: f32,
    total_len: f32,
    s_pct: f32,
    e_pct: f32,
    o_deg: f32,
    is_closed: bool,
) -> (f32, bool) {
    if my_len <= 1e-4 || total_len <= 1e-4 {
        return (0.0, false);
    }
    let s_raw = (s_pct.min(e_pct) * 0.01).clamp(0.0, 1.0);
    let e_raw = (s_pct.max(e_pct) * 0.01).clamp(0.0, 1.0);
    let shift = (o_deg / 360.0).rem_euclid(1.0);
    let pos_frac = 0.5 * (s_raw + e_raw) + shift;
    let rem = pos_frac.rem_euclid(1.0);
    let at_seam = !is_closed && (rem <= 1e-6 || (1.0 - rem) <= 1e-6);
    let wrapped_frac = if !is_closed && (pos_frac - 1.0).abs() <= 1e-6 {
        1.0
    } else {
        rem
    };
    let mid_global = wrapped_frac * total_len;
    ((mid_global - cum_before).clamp(0.0, my_len), at_seam)
}

pub(super) fn point_at_arclen(segs: &[PathSeg], d: f32, fallback: (f32, f32)) -> (f32, f32) {
    if segs.is_empty() {
        return fallback;
    }
    if d <= 0.0 {
        return match segs[0] {
            PathSeg::Line(p0, _, _) | PathSeg::Cubic(p0, _, _, _, _) => p0,
        };
    }
    let mut acc = 0.0f32;
    let mut last_end = fallback;
    for &seg in segs {
        let sl = seg.len();
        let next_acc = acc + sl;
        if d <= next_acc || sl <= 1e-7 {
            let local = (d - acc).clamp(0.0, sl);
            return match seg {
                PathSeg::Line(p0, p1, _) => {
                    let t = if sl > 1e-7 { local / sl } else { 0.0 };
                    (p0.0 + (p1.0 - p0.0) * t, p0.1 + (p1.1 - p0.1) * t)
                },
                PathSeg::Cubic(p0, p1, p2, p3, _) => {
                    let t = cubic_t_for_arclen(p0, p1, p2, p3, local);
                    let mt = 1.0 - t;
                    let mt2 = mt * mt;
                    let t2 = t * t;
                    (
                        mt2 * mt * p0.0 + 3.0 * mt2 * t * p1.0 + 3.0 * mt * t2 * p2.0 + t2 * t * p3.0,
                        mt2 * mt * p0.1 + 3.0 * mt2 * t * p1.1 + 3.0 * mt * t2 * p2.1 + t2 * t * p3.1,
                    )
                },
            };
        }
        last_end = match seg {
            PathSeg::Line(_, p1, _) | PathSeg::Cubic(_, _, _, p1, _) => p1,
        };
        acc = next_acc;
    }
    last_end
}

pub(super) fn trim_path_cmds_pieces(
    cmds: &[IrPathCmd],
    segs: &[PathSeg],
    total: f32,
    is_closed: bool,
    iv: TrimIntervals,
) -> Vec<(Vec<IrPathCmd>, (f32, f32))> {
    match iv {
        TrimIntervals::Zero => Vec::new(),
        TrimIntervals::Full => {
            if cmds.is_empty() {
                Vec::new()
            } else {
                vec![(cmds.to_vec(), (0.0, total))]
            }
        },
        TrimIntervals::Single(ia, ib) => {
            let mut piece = Vec::new();
            append_path_interval(segs, ia, ib, false, &mut piece);
            if piece.is_empty() {
                Vec::new()
            } else {
                vec![(piece, (ia, ib))]
            }
        },
        TrimIntervals::Wrap(ib1, ia2) => {
            if is_closed {
                let mut out = Vec::new();
                append_path_interval(segs, ia2, total, false, &mut out);
                append_path_interval(segs, 0.0, ib1, true, &mut out);
                if out.is_empty() {
                    Vec::new()
                } else {
                    vec![(out, (ia2, total + ib1))]
                }
            } else {
                let mut head = Vec::new();
                append_path_interval(segs, 0.0, ib1, false, &mut head);
                let mut tail = Vec::new();
                append_path_interval(segs, ia2, total, false, &mut tail);
                vec![(head, (0.0, ib1)), (tail, (ia2, total))]
            }
        },
    }
}

pub(super) fn first_path_point(cmds: &[IrPathCmd]) -> (f32, f32) {
    for &cmd in cmds {
        match cmd {
            IrPathCmd::MoveTo(x, y)
            | IrPathCmd::LineTo(x, y)
            | IrPathCmd::QuadTo(_, _, x, y)
            | IrPathCmd::CubicTo(_, _, _, _, x, y) => return (x, y),
            IrPathCmd::Close => {},
        }
    }
    (0.0, 0.0)
}

pub(super) fn resample_one_subpath(
    cmds: &[IrPathCmd],
    fallback_pt: (f32, f32),
    n: usize,
    out: &mut Vec<IrPathCmd>,
) {
    let segs = collect_path_segs(cmds);
    let total: f32 = segs.iter().map(|s| s.len()).sum();
    if segs.is_empty() || total <= 1e-5 {
        out.push(IrPathCmd::MoveTo(fallback_pt.0, fallback_pt.1));
        for _ in 0..n {
            out.push(IrPathCmd::LineTo(fallback_pt.0, fallback_pt.1));
        }
        return;
    }
    let mut seg_idx = 0usize;
    let mut acc = 0.0f32;
    for i in 0..=n {
        let target = total * (i as f32 / n as f32);
        while seg_idx + 1 < segs.len() && acc + segs[seg_idx].len() < target {
            acc += segs[seg_idx].len();
            seg_idx += 1;
        }
        let pt = segs[seg_idx].point_at_dist(target - acc);
        if i == 0 {
            out.push(IrPathCmd::MoveTo(pt.0, pt.1));
        } else {
            out.push(IrPathCmd::LineTo(pt.0, pt.1));
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn collect_dual_trim_zero_crossings(
    start: &ScalarProp,
    end: &ScalarProp,
    zero_band_pct: f32,
    base_len: f32,
    base_frame_eps: f32,
    crossing_knots: &mut Vec<(f32, IrSegEasing)>,
    bracket_frames: &mut Vec<f32>,
) {
    let mut union_frames: Vec<f32> = Vec::new();
    for prop in [start, end] {
        for k in &prop.keyframes {
            union_frames.push(k.frame);
        }
        for pair in prop.keyframes.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            if !matches!(a.easing, IrSegEasing::Discrete) && (b.frame - a.frame).abs() > 1e-5 {
                let (ext_xs, ext_count) = easing_extrema_x(a.easing);
                for &ex in &ext_xs[..ext_count] {
                    let ef = a.frame + (ex as f32) * (b.frame - a.frame);
                    if ef > a.frame + 1e-5 && ef < b.frame - 1e-5 {
                        union_frames.push(ef);
                    }
                }
            }
        }
    }
    union_frames.sort_by(f32::total_cmp);
    union_frames.dedup_by(|a, b| (*a - *b).abs() <= 1e-5);
    if union_frames.len() < 2 {
        return;
    }
    let min_pct = if base_len > 1e-4 {
        (2.5e-4 / base_len) * 100.0
    } else {
        0.0
    };
    let mut budget = (MAX_KEYFRAMES / 4).min(512);
    let mut probes: Vec<f32> = Vec::with_capacity(union_frames.len() * 4);
    for w in union_frames.windows(2) {
        let (fa, fb) = (w[0], w[1]);
        probes.push(fa);
        for q in 1..4 {
            probes.push(fa + (fb - fa) * (q as f32 * 0.25));
        }
    }
    if let Some(&last) = union_frames.last() {
        probes.push(last);
    }
    for w in probes.windows(2) {
        let (fa, fb) = (w[0], w[1]);
        if fb - fa <= 1e-5 || budget == 0 {
            continue;
        }
        let da = start.eval_at_frame(fa) - end.eval_at_frame(fa);
        let db = start.eval_at_frame(fb) - end.eval_at_frame(fb);
        scan_dual_trim_interval(
            start,
            end,
            &union_frames,
            zero_band_pct,
            min_pct,
            base_frame_eps,
            fa,
            fb,
            da,
            db,
            3,
            &mut budget,
            crossing_knots,
            bracket_frames,
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn scan_dual_trim_interval(
    start: &ScalarProp,
    end: &ScalarProp,
    union_frames: &[f32],
    zero_band_pct: f32,
    min_pct: f32,
    base_frame_eps: f32,
    fa: f32,
    fb: f32,
    da: f32,
    db: f32,
    depth: u8,
    budget: &mut usize,
    crossing_knots: &mut Vec<(f32, IrSegEasing)>,
    bracket_frames: &mut Vec<f32>,
) {
    if depth == 0 || fb - fa <= 1e-5 || *budget == 0 {
        return;
    }
    let eval_diff = |f: f32| start.eval_at_frame(f) - end.eval_at_frame(f);
    let golden_ext = |lo_f: f32, hi_f: f32, find_min: bool| -> (f32, f32) {
        const INV_PHI: f64 = 0.618_033_988_749_894_9;
        const INV_PHI2: f64 = 0.381_966_011_250_105_1;
        let mut a = f64::from(lo_f);
        let mut b = f64::from(hi_f);
        let mut c = a + INV_PHI2 * (b - a);
        let mut d = a + INV_PHI * (b - a);
        let mut fc = eval_diff(c as f32);
        let mut fd = eval_diff(d as f32);
        for _ in 0..24 {
            let c_better = if find_min { fc < fd } else { fc > fd };
            if c_better {
                b = d;
                d = c;
                fd = fc;
                c = a + INV_PHI2 * (b - a);
                fc = eval_diff(c as f32);
            } else {
                a = c;
                c = d;
                fc = fd;
                d = a + INV_PHI * (b - a);
                fd = eval_diff(d as f32);
            }
        }
        let f_ext = (0.5 * (a + b)) as f32;
        (f_ext, eval_diff(f_ext))
    };

    if (da < -zero_band_pct && db > zero_band_pct) || (da > zero_band_pct && db < -zero_band_pct) {
        let sub_span = (fb - fa).abs();
        let sub_delta = (db - da).abs();
        let sub_min_eps = if sub_delta > 1e-4 {
            (min_pct / sub_delta) * sub_span
        } else {
            0.0
        };
        let sub_eps = base_frame_eps.max(sub_min_eps).min(sub_span * 0.25);
        let mut lo = fa;
        let mut hi = fb;
        let inc = db > da;
        for _ in 0..24 {
            let mid = 0.5 * (lo + hi);
            let dm = eval_diff(mid);
            if (dm < 0.0) == inc {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let f_cross = 0.5 * (lo + hi);
        let f_left = (f_cross - sub_eps).max(fa);
        let f_right = (f_cross + sub_eps).min(fb);
        if f_left > fa && *budget > 0 {
            crossing_knots.push((f_left, IrSegEasing::Linear));
            bracket_frames.push(f_left);
            *budget -= 1;
        }
        if *budget > 0 {
            crossing_knots.push((f_cross, IrSegEasing::Linear));
            *budget -= 1;
        }
        if f_right < fb && *budget > 0 {
            crossing_knots.push((f_right, IrSegEasing::Linear));
            bracket_frames.push(f_right);
            *budget -= 1;
        }
        // Recurse into both sub-intervals around `f_cross` to isolate additional roots
        // (e.g. cubic difference curves with 3 roots inside one opposite-sign probe interval).
        if depth > 1 && *budget > 0 {
            if f_left - fa > 1e-5 {
                let dl = eval_diff(f_left);
                scan_dual_trim_interval(
                    start,
                    end,
                    union_frames,
                    zero_band_pct,
                    min_pct,
                    base_frame_eps,
                    fa,
                    f_left,
                    da,
                    dl,
                    depth - 1,
                    budget,
                    crossing_knots,
                    bracket_frames,
                );
            }
            if fb - f_right > 1e-5 {
                let dr = eval_diff(f_right);
                scan_dual_trim_interval(
                    start,
                    end,
                    union_frames,
                    zero_band_pct,
                    min_pct,
                    base_frame_eps,
                    f_right,
                    fb,
                    dr,
                    db,
                    depth - 1,
                    budget,
                    crossing_knots,
                    bracket_frames,
                );
            }
        }
    } else if da.abs() <= zero_band_pct && db.abs() > zero_band_pct {
        let sub_eps = base_frame_eps.min((fb - fa).abs() * 0.25);
        if !union_frames.iter().any(|&uf| (fa - uf).abs() <= 1e-5) {
            crossing_knots.push((fa, IrSegEasing::Linear));
            *budget = budget.saturating_sub(1);
            if fa + sub_eps < fb && *budget > 0 {
                crossing_knots.push((fa + sub_eps, IrSegEasing::Linear));
                bracket_frames.push(fa + sub_eps);
                *budget -= 1;
            }
        }
        // Still search `(fa + sub_eps, fb]` for any interior root (e.g. `D(u) = 48u^2 - 3u`).
        let f_next = fa + sub_eps;
        if depth > 1 && fb - f_next > 1e-5 && *budget > 0 {
            let d_next = eval_diff(f_next);
            scan_dual_trim_interval(
                start,
                end,
                union_frames,
                zero_band_pct,
                min_pct,
                base_frame_eps,
                f_next,
                fb,
                d_next,
                db,
                depth - 1,
                budget,
                crossing_knots,
                bracket_frames,
            );
        }
    } else if db.abs() <= zero_band_pct && da.abs() > zero_band_pct {
        let sub_eps = base_frame_eps.min((fb - fa).abs() * 0.25);
        if !union_frames.iter().any(|&uf| (fb - uf).abs() <= 1e-5) {
            if fb - sub_eps > fa && *budget > 0 {
                crossing_knots.push((fb - sub_eps, IrSegEasing::Linear));
                bracket_frames.push(fb - sub_eps);
                *budget -= 1;
            }
            if *budget > 0 {
                crossing_knots.push((fb, IrSegEasing::Linear));
                *budget -= 1;
            }
        }
        let f_prev = fb - sub_eps;
        if depth > 1 && f_prev - fa > 1e-5 && *budget > 0 {
            let d_prev = eval_diff(f_prev);
            scan_dual_trim_interval(
                start,
                end,
                union_frames,
                zero_band_pct,
                min_pct,
                base_frame_eps,
                fa,
                f_prev,
                da,
                d_prev,
                depth - 1,
                budget,
                crossing_knots,
                bracket_frames,
            );
        }
    } else if (da > zero_band_pct && db > zero_band_pct) || (da < -zero_band_pct && db < -zero_band_pct) {
        // Golden-section search toward 0 (plus secondary half check for bimodal curves)
        // to locate arbitrarily narrow double crossings inside a same-sign interval.
        let find_min = da > 0.0;
        let (mut f_ext, mut d_ext) = golden_ext(fa, fb, find_min);
        let is_cross = |val: f32| {
            if find_min {
                val < -zero_band_pct
            } else {
                val > zero_band_pct
            }
        };
        if !is_cross(d_ext) && d_ext.abs() > zero_band_pct && depth > 1 {
            let mid = 0.5 * (fa + fb);
            let (alt_lo, alt_hi) = if f_ext < mid { (mid, fb) } else { (fa, mid) };
            let (f2, d2) = golden_ext(alt_lo, alt_hi, find_min);
            if (find_min && d2 < d_ext) || (!find_min && d2 > d_ext) {
                f_ext = f2;
                d_ext = d2;
            }
        }
        if is_cross(d_ext) {
            scan_dual_trim_interval(
                start,
                end,
                union_frames,
                zero_band_pct,
                min_pct,
                base_frame_eps,
                fa,
                f_ext,
                da,
                d_ext,
                depth - 1,
                budget,
                crossing_knots,
                bracket_frames,
            );
            if *budget > 0 {
                crossing_knots.push((f_ext, IrSegEasing::Linear));
                *budget -= 1;
            }
            scan_dual_trim_interval(
                start,
                end,
                union_frames,
                zero_band_pct,
                min_pct,
                base_frame_eps,
                f_ext,
                fb,
                d_ext,
                db,
                depth - 1,
                budget,
                crossing_knots,
                bracket_frames,
            );
        } else if d_ext.abs() <= zero_band_pct && f_ext > fa + 1e-5 && f_ext < fb - 1e-5 {
            let sub_eps = base_frame_eps.min((fb - fa) * 0.25);
            if f_ext - sub_eps > fa && *budget > 0 {
                crossing_knots.push((f_ext - sub_eps, IrSegEasing::Linear));
                bracket_frames.push(f_ext - sub_eps);
                *budget -= 1;
            }
            if *budget > 0 {
                crossing_knots.push((f_ext, IrSegEasing::Linear));
                *budget -= 1;
            }
            if f_ext + sub_eps < fb && *budget > 0 {
                crossing_knots.push((f_ext + sub_eps, IrSegEasing::Linear));
                bracket_frames.push(f_ext + sub_eps);
                *budget -= 1;
            }
        }
    }
}

pub(super) fn collect_m2_subpath_boundary_knots(
    tm: &TrimSpec,
    eval_u_bounds: impl Fn(f32) -> (f64, f64),
    out: &mut Vec<(f32, IrSegEasing)>,
) {
    let mut union_frames: Vec<f32> = Vec::new();
    for prop in [&tm.start, &tm.end, &tm.offset] {
        for k in &prop.keyframes {
            union_frames.push(k.frame);
        }
        for pair in prop.keyframes.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            if !matches!(a.easing, IrSegEasing::Discrete) && (b.frame - a.frame).abs() > 1e-5 {
                let (ext_xs, ext_count) = easing_extrema_x(a.easing);
                for &ex in &ext_xs[..ext_count] {
                    let ef = a.frame + (ex as f32) * (b.frame - a.frame);
                    if ef > a.frame + 1e-5 && ef < b.frame - 1e-5 {
                        union_frames.push(ef);
                    }
                }
            }
        }
    }
    union_frames.sort_by(f32::total_cmp);
    union_frames.dedup_by(|a, b| (*a - *b).abs() <= 1e-5);
    if union_frames.len() < 2 {
        return;
    }

    let eval_gs = |f: f32| -> f64 {
        f64::from(tm.start.eval_at_frame(f).clamp(0.0, 100.0)) * 0.01
            + f64::from(tm.offset.eval_at_frame(f)) / 360.0
    };
    let eval_ge = |f: f32| -> f64 {
        f64::from(tm.end.eval_at_frame(f).clamp(0.0, 100.0)) * 0.01
            + f64::from(tm.offset.eval_at_frame(f)) / 360.0
    };
    let mut budget = 128usize;

    let mut bisect_integer_crossings =
        |fa_seg: f32, fb_seg: f32, p0: f32, p1: f32, eval_rel: &dyn Fn(f32) -> f64, budget: &mut usize| {
            let seg_eps = ((fb_seg - fa_seg).abs() * 1e-4).clamp(1e-9, 1e-5);
            let mut push_unique = |t: f32, budget: &mut usize| {
                if t > fa_seg + seg_eps
                    && t < fb_seg - seg_eps
                    && *budget > 0
                    && !out.iter().any(|&(ef, _)| (ef - t).abs() <= seg_eps)
                {
                    out.push((t, IrSegEasing::Linear));
                    *budget -= 1;
                }
            };
            let va = eval_rel(p0);
            let vb = eval_rel(p1);
            let vmin = va.min(vb);
            let vmax = va.max(vb);
            if vmax - vmin <= 1e-7 || *budget == 0 {
                return;
            }
            let k_min = (vmin - 1e-7).ceil() as i64;
            let k_max = (vmax + 1e-7).floor() as i64;
            let inc = vb > va;
            for k in k_min..=k_max {
                if *budget == 0 {
                    break;
                }
                let goal = k as f64;
                if (goal - va).abs() <= 1e-7 {
                    push_unique(p0, budget);
                    continue;
                }
                if (goal - vb).abs() <= 1e-7 {
                    push_unique(p1, budget);
                    continue;
                }
                if goal < vmin || goal > vmax {
                    continue;
                }
                let mut lo = p0;
                let mut hi = p1;
                for _ in 0..20 {
                    let mid = 0.5 * (lo + hi);
                    let vm = eval_rel(mid);
                    if (vm < goal) == inc {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                push_unique(0.5 * (lo + hi), budget);
            }
        };

    for w in union_frames.windows(2) {
        let (fa, fb) = (w[0], w[1]);
        if fb - fa <= 1e-9 || budget == 0 {
            continue;
        }
        for q in 0..4 {
            let p0 = fa + (fb - fa) * (q as f32 * 0.25);
            let p1 = fa + (fb - fa) * ((q + 1) as f32 * 0.25);
            if p1 - p0 <= 1e-9 || budget == 0 {
                continue;
            }
            // Solve where `start+offset`, `end+offset`, or their midpoint cross `u_lo`, `u_hi`,
            // `u_mid`, or the open-path wrap seam (`0/1`) so short subpaths and Wrap transitions
            // are always sampled.
            bisect_integer_crossings(fa, fb, p0, p1, &|f| eval_gs(f) - eval_u_bounds(f).0, &mut budget);
            bisect_integer_crossings(fa, fb, p0, p1, &|f| eval_gs(f) - eval_u_bounds(f).1, &mut budget);
            bisect_integer_crossings(fa, fb, p0, p1, &|f| eval_ge(f) - eval_u_bounds(f).0, &mut budget);
            bisect_integer_crossings(fa, fb, p0, p1, &|f| eval_ge(f) - eval_u_bounds(f).1, &mut budget);
            bisect_integer_crossings(
                fa,
                fb,
                p0,
                p1,
                &|f| {
                    let (u0, u1) = eval_u_bounds(f);
                    0.5 * (eval_gs(f) + eval_ge(f)) - 0.5 * (u0 + u1)
                },
                &mut budget,
            );
            bisect_integer_crossings(
                fa,
                fb,
                p0,
                p1,
                &|f| 0.5 * (eval_gs(f) + eval_ge(f)) - eval_u_bounds(f).0,
                &mut budget,
            );
        }
    }
}

pub(super) fn reparameterize_cubic_bezier(pts: [f32; 4], u0: f64, u1: f64) -> IrSegEasing {
    let x1 = f64::from(pts[0]).clamp(0.0, 1.0);
    let y1 = f64::from(pts[1]);
    let x2 = f64::from(pts[2]).clamp(0.0, 1.0);
    let y2 = f64::from(pts[3]);
    let solve_t = |target_x: f64| -> f64 {
        let target = target_x.clamp(0.0, 1.0);
        if target <= 0.0 {
            return 0.0;
        }
        if target >= 1.0 {
            return 1.0;
        }
        let mut lo = 0.0f64;
        let mut hi = 1.0f64;
        for _ in 0..28 {
            let mid = 0.5 * (lo + hi);
            let u = 1.0 - mid;
            let x = 3.0 * u * u * mid * x1 + 3.0 * u * mid * mid * x2 + mid * mid * mid;
            if x < target {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        0.5 * (lo + hi)
    };
    let t0 = solve_t(u0);
    let t1 = solve_t(u1);
    if t1 <= t0 + 1e-9 {
        return IrSegEasing::Linear;
    }
    let lerp2 = |a: (f64, f64), b: (f64, f64), t: f64| (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
    let right = |a: (f64, f64), b: (f64, f64), c: (f64, f64), d: (f64, f64), t: f64| {
        let ab = lerp2(a, b, t);
        let bc = lerp2(b, c, t);
        let cd = lerp2(c, d, t);
        let abc = lerp2(ab, bc, t);
        let bcd = lerp2(bc, cd, t);
        let abcd = lerp2(abc, bcd, t);
        [abcd, bcd, cd, d]
    };
    let left = |a: (f64, f64), b: (f64, f64), c: (f64, f64), d: (f64, f64), t: f64| {
        let ab = lerp2(a, b, t);
        let bc = lerp2(b, c, t);
        let cd = lerp2(c, d, t);
        let abc = lerp2(ab, bc, t);
        let bcd = lerp2(bc, cd, t);
        let abcd = lerp2(abc, bcd, t);
        [a, ab, abc, abcd]
    };
    let [r0, r1, r2, r3] = right((0.0, 0.0), (x1, y1), (x2, y2), (1.0, 1.0), t0);
    let s = ((t1 - t0) / (1.0 - t0).max(1e-12)).clamp(0.0, 1.0);
    let [q0, q1, q2, q3] = left(r0, r1, r2, r3, s);
    let dx = q3.0 - q0.0;
    let dy = q3.1 - q0.1;
    if dx.abs() <= 1e-7 || dy.abs() <= 1e-7 {
        return IrSegEasing::Linear;
    }
    // Preserve exact de Casteljau control points without clamping to [0, 1]: monotonic cubic
    // sub-curves remain strictly monotonic in `x(t)` even when `nx1 > 1` or `nx2 < 0`.
    let nx1 = ((q1.0 - q0.0) / dx) as f32;
    let ny1 = ((q1.1 - q0.1) / dy) as f32;
    let nx2 = ((q2.0 - q0.0) / dx) as f32;
    let ny2 = ((q2.1 - q0.1) / dy) as f32;
    if !nx1.is_finite()
        || !ny1.is_finite()
        || !nx2.is_finite()
        || !ny2.is_finite()
        || nx1.abs() > 1e4
        || ny1.abs() > 1e4
        || nx2.abs() > 1e4
        || ny2.abs() > 1e4
    {
        return IrSegEasing::Linear;
    }
    IrSegEasing::CubicBezier([nx1, ny1, nx2, ny2])
}

pub(super) fn easing_extrema_x(e: IrSegEasing) -> ([f64; 2], usize) {
    let IrSegEasing::CubicBezier([x1, y1, x2, y2]) = e else {
        return ([0.0; 2], 0);
    };
    let x1 = f64::from(x1);
    let y1 = f64::from(y1);
    let x2 = f64::from(x2);
    let y2 = f64::from(y2);
    let eval_x = |t: f64| -> f64 {
        let u = 1.0 - t;
        3.0 * u * u * t * x1 + 3.0 * u * t * t * x2 + t * t * t
    };
    let a = 3.0 * y1 - 3.0 * y2 + 1.0;
    let b = -4.0 * y1 + 2.0 * y2;
    let c = y1;
    let mut xs = [0.0f64; 2];
    let mut count = 0usize;
    let mut push_root = |t: f64| {
        if t.is_finite() && t > 1e-9 && t < 1.0 - 1e-9 && count < 2 {
            let x = eval_x(t).clamp(0.0, 1.0);
            if x > 1e-9 && x < 1.0 - 1e-9 {
                xs[count] = x;
                count += 1;
            }
        }
    };
    if a.abs() <= 1e-12 {
        if b.abs() > 1e-12 {
            push_root(-c / b);
        }
    } else {
        let disc = b * b - 4.0 * a * c;
        if disc >= 0.0 {
            let sqrt_d = disc.sqrt();
            let q = -0.5 * (b + b.signum() * sqrt_d);
            push_root(q / a);
            if q.abs() > 1e-15 {
                push_root(c / q);
            }
        }
    }
    if count == 2 && xs[0] > xs[1] {
        xs.swap(0, 1);
    }
    (xs, count)
}

pub(super) fn trim_static_zero_or_full_pct(tm: &TrimSpec) -> Option<TrimRegime> {
    if tm.start.is_animated() || tm.end.is_animated() || tm.offset.is_animated() {
        return None;
    }
    let span = (tm.end.initial().clamp(0.0, 100.0) - tm.start.initial().clamp(0.0, 100.0)).abs();
    if span <= 0.0 {
        Some(TrimRegime::Zero)
    } else if span >= 100.0 {
        Some(TrimRegime::Full)
    } else {
        None
    }
}

pub(super) fn easing_value_range(e: IrSegEasing) -> (f64, f64) {
    let IrSegEasing::CubicBezier([_, y1, _, y2]) = e else {
        return (0.0, 1.0);
    };
    let y1 = f64::from(y1);
    let y2 = f64::from(y2);
    let mut lo = 0.0f64;
    let mut hi = 1.0f64;
    let eval_y = |t: f64| -> f64 {
        let u = 1.0 - t;
        3.0 * u * u * t * y1 + 3.0 * u * t * t * y2 + t * t * t
    };
    // y'(t) / 3 = a*t^2 + b*t + c (evaluated in f64 with Citardauq formula to avoid cancellation).
    let a = 3.0 * y1 - 3.0 * y2 + 1.0;
    let b = -4.0 * y1 + 2.0 * y2;
    let c = y1;
    let mut check_root = |t: f64| {
        if t.is_finite() && (0.0..=1.0).contains(&t) {
            let v = eval_y(t);
            lo = lo.min(v);
            hi = hi.max(v);
        }
    };
    if a.abs() <= 1e-12 {
        if b.abs() > 1e-12 {
            check_root(-c / b);
        }
    } else {
        let disc = b * b - 4.0 * a * c;
        if disc >= 0.0 {
            let sqrt_d = disc.sqrt();
            let q = -0.5 * (b + b.signum() * sqrt_d);
            check_root(q / a);
            if q.abs() > 1e-15 {
                check_root(c / q);
            }
        }
    }
    (lo, hi)
}

pub(super) fn scalar_kfs_stay_in_range(kfs: &[Kf<f32>], min_v: f32, max_v: f32) -> bool {
    let min_64 = f64::from(min_v);
    let max_64 = f64::from(max_v);
    if kfs
        .iter()
        .any(|k| f64::from(k.value) < min_64 || f64::from(k.value) > max_64)
    {
        return false;
    }
    for pair in kfs.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        let (y_lo, y_hi) = easing_value_range(a.easing);
        let va = f64::from(a.value);
        let vb = f64::from(b.value);
        let v0 = va + (vb - va) * y_lo;
        let v1 = va + (vb - va) * y_hi;
        if v0.min(v1) < min_64 || v0.max(v1) > max_64 {
            return false;
        }
    }
    true
}

pub(super) fn vec2_kfs_stay_in_min(kfs: &[Kf<[f32; 2]>], min_v: f32) -> bool {
    let min_64 = f64::from(min_v);
    if kfs
        .iter()
        .any(|k| f64::from(k.value[0]) < min_64 || f64::from(k.value[1]) < min_64)
    {
        return false;
    }
    for pair in kfs.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        let (y_lo, y_hi) = easing_value_range(a.easing);
        for axis in 0..2 {
            let va = f64::from(a.value[axis]);
            let vb = f64::from(b.value[axis]);
            let v0 = va + (vb - va) * y_lo;
            let v1 = va + (vb - va) * y_hi;
            if v0.min(v1) < min_64 {
                return false;
            }
        }
    }
    true
}

pub(super) fn reverse_easing(e: IrSegEasing) -> IrSegEasing {
    match e {
        IrSegEasing::Linear => IrSegEasing::Linear,
        IrSegEasing::CubicBezier([x1, y1, x2, y2]) => {
            IrSegEasing::CubicBezier([1.0 - x2, 1.0 - y2, 1.0 - x1, 1.0 - y1])
        },
        IrSegEasing::Steps(n, pos) => IrSegEasing::Steps(n, pos),
        IrSegEasing::Discrete => IrSegEasing::Discrete,
    }
}
