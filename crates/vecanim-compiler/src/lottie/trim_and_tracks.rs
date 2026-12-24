use super::parsers::*;
use super::props::*;
use super::*;

impl LowerCtx {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_trim_path(
        &mut self,
        shape_id: u32,
        shape: &mut IrShape,
        morph_kfs: Option<&[Kf<Vec<IrPathCmd>>]>,
        geom_anim: Option<&GeomAnim>,
        tm: &TrimSpec,
        m2_scope: Option<(&[LoweredGeom], usize)>,
        time_offset: f32,
        time_stretch: f32,
    ) {
        let base_len = estimate_geom_length(&shape.geom);
        let has_ext_m2 = !tm.ext_before_geoms.is_empty() || !tm.ext_after_geoms.is_empty();
        let is_m2 = has_ext_m2 || m2_scope.is_some_and(|(slice, _)| slice.len() > 1);
        if !is_m2 && base_len <= 1e-4 && morph_kfs.is_none() && geom_anim.is_none() {
            return;
        }
        let m2_cum_total = |lf: Option<f32>, my_len: f32| -> (f32, f32) {
            let ext_before: f32 = tm
                .ext_before_geoms
                .iter()
                .map(|g| lowered_geom_len_at(g, lf))
                .sum();
            let ext_after: f32 = tm
                .ext_after_geoms
                .iter()
                .map(|g| lowered_geom_len_at(g, lf))
                .sum();
            let mut before = ext_before;
            let mut local_total = my_len;
            if let Some((slice, idx)) = m2_scope
                && slice.len() > 1
            {
                local_total = 0.0;
                for (j, g) in slice.iter().enumerate() {
                    let lj = if j == idx {
                        my_len
                    } else {
                        lowered_geom_len_at(g, lf)
                    };
                    if j < idx {
                        before += lj;
                    }
                    local_total += lj;
                }
            }
            let total = ext_before + local_total + ext_after;
            if total > my_len + 1e-4 || before > 1e-4 {
                (before, total)
            } else {
                (0.0, my_len)
            }
        };
        let eval_dash = |path_len: f32, s_pct: f32, e_pct: f32, o_deg: f32| -> ([f32; 2], f32, TrimRegime) {
            if path_len <= 1e-4 {
                return ([0.0, 10.0], 1.0, TrimRegime::Zero);
            }
            let s = (s_pct.min(e_pct) * 0.01).clamp(0.0, 1.0);
            let e = (s_pct.max(e_pct) * 0.01).clamp(0.0, 1.0);
            let span = (e - s) * path_len;
            if span <= 1e-4 {
                // Positive dashoffset skips past the 0-length "on" dash into the gap so
                // Round/Square linecaps do not emit a stray dot at 0% trim; 1% length margin
                // covers cubic flattening underestimation on large ellipses.
                return ([0.0, path_len * 1.01 + 2.0], 1.0, TrimRegime::Zero);
            }
            if span >= path_len - 1e-4 {
                return ([path_len * 1.01 + 1.0, 0.0], 0.0, TrimRegime::Full);
            }
            let gap = (path_len - span).max(0.0);
            let shift = (s + o_deg / 360.0) * path_len;
            ([span, gap], -shift, TrimRegime::Partial)
        };
        let eval_dash_for_frame = |lf: Option<f32>,
                                   my_len: f32,
                                   s_pct: f32,
                                   e_pct: f32,
                                   o_deg: f32|
         -> ([f32; 2], f32, TrimRegime) {
            if is_m2 {
                let (cum_before, total_len) = m2_cum_total(lf, my_len);
                eval_trim_dash_slice(my_len, cum_before, total_len, s_pct, e_pct, o_deg)
            } else {
                eval_dash(my_len, s_pct, e_pct, o_deg)
            }
        };

        let ([d0, g0], off0, regime0) =
            eval_dash_for_frame(None, base_len, tm.start.initial(), tm.end.initial(), tm.offset.initial());
        let morph_animated = morph_kfs.is_some_and(|kfs| kfs.len() >= 2);
        let geom_len_animated = geom_anim.is_some_and(|ga| !ga.has_constant_perimeter());
        let sibling_len_animated = m2_scope.is_some_and(|(slice, idx)| {
            slice.iter().enumerate().any(|(j, g)| {
                j != idx
                    && (g.morph.as_ref().is_some_and(|k| k.len() >= 2)
                        || g.geom_anim
                            .as_ref()
                            .is_some_and(|ga| !ga.has_constant_perimeter()))
            })
        }) || tm.ext_before_geoms.iter().chain(&tm.ext_after_geoms).any(|g| {
            g.morph.as_ref().is_some_and(|k| k.len() >= 2)
                || g.geom_anim
                    .as_ref()
                    .is_some_and(|ga| !ga.has_constant_perimeter())
        });
        // Static zero-span / full-span trim: check before mutating stroke_dasharray so static
        // full-span trim preserves any authored stroke dasharray and zero-span suppresses stroking,
        // even when the underlying path morphs or sibling paths change length.
        if !(tm.start.is_animated() || tm.end.is_animated() || tm.offset.is_animated()) {
            let static_regime = if morph_animated || geom_len_animated || sibling_len_animated {
                trim_static_zero_or_full_pct(tm)
            } else {
                match regime0 {
                    TrimRegime::Zero | TrimRegime::Full => Some(regime0),
                    TrimRegime::Partial => None,
                }
            };
            if let Some(reg) = static_regime {
                if reg == TrimRegime::Zero {
                    let morph_max = morph_kfs.map_or(0.0f32, |kfs| {
                        kfs.iter()
                            .map(|k| estimate_geom_length(&IrGeom::Path(k.value.clone())))
                            .fold(0.0f32, f32::max)
                    });
                    let max_len = geom_anim
                        .map_or(base_len, GeomAnim::max_possible_length)
                        .max(morph_max)
                        .max(base_len);
                    shape.stroke = IrPaint::None;
                    shape.stroke_dasharray = vec![0.0, max_len * 1.01 + 2.0];
                    shape.stroke_dashoffset = 1.0;
                }
                return;
            }
        }

        shape.stroke_dasharray = vec![d0, g0];
        shape.stroke_dashoffset = off0;

        if !(tm.start.is_animated()
            || tm.end.is_animated()
            || tm.offset.is_animated()
            || morph_animated
            || geom_len_animated
            || sibling_len_animated)
            || self.duration <= 1e-4
        {
            return;
        }

        // Exact synchronized fast path: when Trim Path parameters are static and `geom_anim`
        // has an affine-linear perimeter that stays strictly in `Partial`, emit `StrokeDasharray`
        // & `StrokeDashoffset` with the exact same source keyframes and analytical easings as `PathMorph`.
        if !is_m2
            && !(tm.start.is_animated() || tm.end.is_animated() || tm.offset.is_animated())
            && !morph_animated
            && let Some(ga) = geom_anim
            && let Some(len_kfs) = ga.exact_partial_trim_perimeter_kfs(tm)
        {
            let s0 = tm.start.initial();
            let e0 = tm.end.initial();
            let o0 = tm.offset.initial();
            let dash_kfs = self.clip_keyframes_to_window(
                &len_kfs,
                time_offset,
                time_stretch,
                |a, b, t| a + (b - a) * t,
                |&len| {
                    let ([d, g], _, _) = eval_dash(len, s0, e0, o0);
                    IrTrackValue::FloatList(vec![d, g])
                },
            );
            let off_kfs = self.clip_keyframes_to_window(
                &len_kfs,
                time_offset,
                time_stretch,
                |a, b, t| a + (b - a) * t,
                |&len| {
                    let (_, off, _) = eval_dash(len, s0, e0, o0);
                    IrTrackValue::Scalar(off)
                },
            );
            if let Some(tr) =
                finalize_track(shape_id, IrChannel::StrokeDasharray, self.comp_timing(), dash_kfs)
            {
                self.tracks.push(tr);
            }
            if let Some(tr) =
                finalize_track(shape_id, IrChannel::StrokeDashoffset, self.comp_timing(), off_kfs)
            {
                self.tracks.push(tr);
            }
            return;
        }

        let mut kf_lists: Vec<Vec<(f32, IrSegEasing)>> = Vec::new();
        let mut has_out_of_window = false;
        for prop in [&tm.start, &tm.end, &tm.offset] {
            let pairs: Vec<(f32, IrSegEasing)> = prop
                .keyframes
                .iter()
                .map(|k| {
                    let u = self.frame_to_u_f64(k.frame, time_offset, time_stretch);
                    if !(-1e-9..=1.0 + 1e-9).contains(&u) {
                        has_out_of_window = true;
                    }
                    (k.frame, k.easing)
                })
                .collect();
            kf_lists.push(pairs);
        }
        if let Some(kfs) = morph_kfs {
            kf_lists.push(kfs.iter().map(|k| (k.frame, k.easing)).collect());
        }
        if geom_len_animated && let Some(ga) = geom_anim {
            ga.for_each_keyframe_list(&mut |list| kf_lists.push(list.to_vec()));
        }
        if let Some((slice, idx)) = m2_scope {
            for (j, g) in slice.iter().enumerate() {
                if j == idx {
                    continue;
                }
                if let Some(kfs) = &g.morph {
                    kf_lists.push(kfs.iter().map(|k| (k.frame, k.easing)).collect());
                }
                if let Some(ga) = &g.geom_anim
                    && !ga.has_constant_perimeter()
                {
                    ga.for_each_keyframe_list(&mut |list| kf_lists.push(list.to_vec()));
                }
            }
        }
        for g in tm.ext_before_geoms.iter().chain(&tm.ext_after_geoms) {
            if let Some(kfs) = &g.morph {
                kf_lists.push(kfs.iter().map(|k| (k.frame, k.easing)).collect());
            }
            if let Some(ga) = &g.geom_anim
                && !ga.has_constant_perimeter()
            {
                ga.for_each_keyframe_list(&mut |list| kf_lists.push(list.to_vec()));
            }
        }
        let active_count = usize::from(tm.start.is_animated())
            + usize::from(tm.end.is_animated())
            + usize::from(tm.offset.is_animated())
            + usize::from(morph_animated)
            + usize::from(geom_len_animated)
            + usize::from(sibling_len_animated);

        // Detect `start`/`end` crossing points (including CubicBezier overshoot roots) and
        // zero-span / full-span boundaries so `span` transitions cleanly without interpolating
        // sentinel `dashoffset` across visible segments, while preserving source easings on
        // unsplit segments.
        let mut crossing_knots: Vec<(f32, IrSegEasing)> = Vec::new();
        let mut bracket_frames: Vec<f32> = Vec::new();
        let mut zero_cross_frames: Vec<f32> = Vec::new();
        let stretch_abs = if time_stretch.abs() > 1e-5 {
            time_stretch.abs()
        } else {
            1.0
        };
        let base_frame_eps = ((self.comp_op - self.comp_ip).abs() / stretch_abs * 1e-4).max(1e-3);
        let static_len = !geom_len_animated && !morph_animated && !is_m2;
        let zero_band_pct = if static_len && base_len > 1e-4 {
            (1e-4 / base_len) * 100.0
        } else {
            1e-3
        };
        let mut scan_trim_boundaries = |anim_prop: &ScalarProp, target: f32, is_start: bool| {
            let t_clamped = target.clamp(0.0, 100.0);
            for pair in anim_prop.keyframes.windows(2) {
                let (a, b) = (&pair[0], &pair[1]);
                if matches!(a.easing, IrSegEasing::Discrete) || (b.frame - a.frame).abs() <= 1e-5 {
                    continue;
                }
                let (a_zero, a_full, b_zero, b_full) = if static_len {
                    let (sa, ea) = if is_start {
                        (a.value, target)
                    } else {
                        (target, a.value)
                    };
                    let (sb, eb) = if is_start {
                        (b.value, target)
                    } else {
                        (target, b.value)
                    };
                    let ra = eval_dash(base_len, sa, ea, 0.0).2;
                    let rb = eval_dash(base_len, sb, eb, 0.0).2;
                    (
                        ra == TrimRegime::Zero,
                        ra == TrimRegime::Full,
                        rb == TrimRegime::Zero,
                        rb == TrimRegime::Full,
                    )
                } else {
                    let av = a.value.clamp(0.0, 100.0);
                    let bv = b.value.clamp(0.0, 100.0);
                    (
                        (av - t_clamped).abs() <= 1e-3,
                        (av - t_clamped).abs() >= 100.0 - 1e-3,
                        (bv - t_clamped).abs() <= 1e-3,
                        (bv - t_clamped).abs() >= 100.0 - 1e-3,
                    )
                };
                let crosses = (a.value < target - zero_band_pct && b.value > target + zero_band_pct)
                    || (a.value > target + zero_band_pct && b.value < target - zero_band_pct);
                let (y_lo, y_hi) = easing_value_range(a.easing);
                let va64 = f64::from(a.value);
                let vb64 = f64::from(b.value);
                let seg_v0 = va64 + (vb64 - va64) * y_lo;
                let seg_v1 = va64 + (vb64 - va64) * y_hi;
                let seg_min = seg_v0.min(seg_v1);
                let seg_max = seg_v0.max(seg_v1);
                let mut seg_nonlinear_split = false;
                let overshoots_bounds = seg_min < 0.0
                    || seg_max > 100.0
                    || (seg_min < f64::from(target) - f64::from(zero_band_pct)
                        && seg_max > f64::from(target) + f64::from(zero_band_pct))
                    || ((y_lo < 0.0 || y_hi > 1.0)
                        && seg_min <= f64::from(target) + f64::from(zero_band_pct)
                        && seg_max >= f64::from(target) - f64::from(zero_band_pct));
                if !crosses && overshoots_bounds {
                    seg_nonlinear_split = true;
                }
                let seg_span = (b.frame - a.frame).abs();
                let val_delta = (b.value - a.value).abs();
                let min_pct = if base_len > 1e-4 {
                    (2.5e-4 / base_len) * 100.0
                } else {
                    0.0
                };
                let min_eps = if val_delta > 1e-4 {
                    (min_pct / val_delta) * seg_span
                } else {
                    0.0
                };
                let eps = base_frame_eps.max(min_eps).min(seg_span * 0.25);

                // Partition `(a.frame, b.frame)` at any interior CubicBezier y-extrema so every
                // monotonic sub-interval can be bisected to find exact target / [0, 100] crossings,
                // including double crossings created by overshoot curves.
                let (ext_xs, ext_count) = easing_extrema_x(a.easing);
                let mut sub_frames = [a.frame, b.frame, b.frame, b.frame];
                let mut sub_len = 1usize;
                for &ex in &ext_xs[..ext_count] {
                    let ef = a.frame + (ex as f32) * (b.frame - a.frame);
                    if ef > a.frame + 1e-5 && ef < b.frame - 1e-5 {
                        sub_frames[sub_len] = ef;
                        sub_len += 1;
                    }
                }
                sub_frames[sub_len] = b.frame;
                sub_len += 1;
                for w in sub_frames[..sub_len].windows(2) {
                    let (fa, fb) = (w[0], w[1]);
                    if fb - fa <= 1e-5 {
                        continue;
                    }
                    let va = anim_prop.eval_at_frame(fa);
                    let vb = anim_prop.eval_at_frame(fb);
                    let sub_span = (fb - fa).abs();
                    let sub_delta = (vb - va).abs();
                    let sub_min_eps = if sub_delta > 1e-4 {
                        (min_pct / sub_delta) * sub_span
                    } else {
                        0.0
                    };
                    let sub_eps = base_frame_eps.max(sub_min_eps).min(sub_span * 0.25);
                    let sub_crosses = (va < target - zero_band_pct && vb > target + zero_band_pct)
                        || (va > target + zero_band_pct && vb < target - zero_band_pct);
                    if sub_crosses {
                        let f_cross = if matches!(a.easing, IrSegEasing::Linear) {
                            let frac = (target - va) / (vb - va);
                            fa + frac * (fb - fa)
                        } else {
                            seg_nonlinear_split = true;
                            let mut lo = fa;
                            let mut hi = fb;
                            let inc = vb > va;
                            for _ in 0..24 {
                                let mid = 0.5 * (lo + hi);
                                let v = anim_prop.eval_at_frame(mid);
                                if (v < target) == inc {
                                    lo = mid;
                                } else {
                                    hi = mid;
                                }
                            }
                            0.5 * (lo + hi)
                        };
                        if f_cross - sub_eps > fa {
                            crossing_knots.push((f_cross - sub_eps, IrSegEasing::Linear));
                            bracket_frames.push(f_cross - sub_eps);
                        }
                        crossing_knots.push((f_cross, IrSegEasing::Linear));
                        zero_cross_frames.push(f_cross);
                        if f_cross + sub_eps < fb {
                            crossing_knots.push((f_cross + sub_eps, IrSegEasing::Linear));
                            bracket_frames.push(f_cross + sub_eps);
                        }
                    } else if fa > a.frame + 1e-5 && (va - target).abs() <= zero_band_pct {
                        // Tangential extremum touching `target` (zero-span pinch).
                        seg_nonlinear_split = true;
                        if fa - sub_eps > a.frame {
                            crossing_knots.push((fa - sub_eps, IrSegEasing::Linear));
                            bracket_frames.push(fa - sub_eps);
                        }
                        crossing_knots.push((fa, IrSegEasing::Linear));
                        zero_cross_frames.push(fa);
                        if fa + sub_eps < fb {
                            crossing_knots.push((fa + sub_eps, IrSegEasing::Linear));
                            bracket_frames.push(fa + sub_eps);
                        }
                    }
                    // Also capture exact `[0, 100]` clamp boundary crossings on overshooting curves.
                    for clamp_limit in [0.0f32, 100.0f32] {
                        if (va < clamp_limit && vb > clamp_limit) || (va > clamp_limit && vb < clamp_limit) {
                            seg_nonlinear_split = true;
                            let mut lo = fa;
                            let mut hi = fb;
                            let inc = vb > va;
                            for _ in 0..24 {
                                let mid = 0.5 * (lo + hi);
                                let v = anim_prop.eval_at_frame(mid);
                                if (v < clamp_limit) == inc {
                                    lo = mid;
                                } else {
                                    hi = mid;
                                }
                            }
                            crossing_knots.push((0.5 * (lo + hi), IrSegEasing::Linear));
                        }
                    }
                }
                if !crosses {
                    if ((a_zero && !b_zero) || (a_full && !b_full)) && a.frame + eps < b.frame {
                        if !matches!(a.easing, IrSegEasing::Linear) {
                            seg_nonlinear_split = true;
                        }
                        crossing_knots.push((a.frame + eps, IrSegEasing::Linear));
                        bracket_frames.push(a.frame + eps);
                    }
                    if ((b_zero && !a_zero) || (b_full && !a_full)) && b.frame - eps > a.frame {
                        if !matches!(a.easing, IrSegEasing::Linear) {
                            seg_nonlinear_split = true;
                        }
                        crossing_knots.push((b.frame - eps, IrSegEasing::Linear));
                        bracket_frames.push(b.frame - eps);
                    }
                }
                if seg_nonlinear_split && sub_len > 2 {
                    // Preserve interior CubicBezier peaks/valleys as explicit knots so double
                    // crossings never collapse the peak between them.
                    for &ef in &sub_frames[1..sub_len - 1] {
                        crossing_knots.push((ef, IrSegEasing::Linear));
                    }
                }
            }
        };
        if tm.start.is_animated() && !tm.end.is_animated() {
            scan_trim_boundaries(&tm.start, tm.end.initial(), true);
        } else if tm.end.is_animated() && !tm.start.is_animated() {
            scan_trim_boundaries(&tm.end, tm.start.initial(), false);
        } else if tm.start.is_animated() && tm.end.is_animated() {
            collect_dual_trim_zero_crossings(
                &tm.start,
                &tm.end,
                zero_band_pct,
                base_len,
                base_frame_eps,
                &mut crossing_knots,
                &mut bracket_frames,
            );
        }
        if is_m2 {
            let eval_u_bounds = |f: f32| -> (f64, f64) {
                let cur_len = if let Some(kfs) = morph_kfs {
                    estimate_morphed_path_length(kfs, f).unwrap_or(base_len)
                } else if let Some(ga) = geom_anim {
                    estimate_geom_length(&ga.eval_geom_at_frame(f))
                } else {
                    base_len
                };
                let (before, total) = m2_cum_total(Some(f), cur_len);
                if total > 1e-4 {
                    (
                        f64::from(before) / f64::from(total),
                        f64::from(before + cur_len) / f64::from(total),
                    )
                } else {
                    (0.0, 0.0)
                }
            };
            collect_m2_subpath_boundary_knots(tm, eval_u_bounds, &mut crossing_knots);
        }
        if is_m2 && tm.offset.is_animated() {
            // Subdivide fast `m=2` offset rotations (e.g. 0->360 deg in 2 frames) before modulo
            // normalization collapses endpoints to identical slice intervals.
            let mut m2_budget = (MAX_KEYFRAMES / 4).min(512);
            for pair in tm.offset.keyframes.windows(2) {
                let (a, b) = (&pair[0], &pair[1]);
                if matches!(a.easing, IrSegEasing::Discrete) || (b.frame - a.frame).abs() <= 1e-5 {
                    continue;
                }
                let (y_lo, y_hi) = easing_value_range(a.easing);
                let delta = (f64::from(b.value) - f64::from(a.value)).abs() * (y_hi - y_lo).max(1.0);
                let needed = (delta / 30.0).ceil() as usize;
                let crosses_mod =
                    (f64::from(a.value) / 360.0).floor() != (f64::from(b.value) / 360.0).floor();
                let desired = if crosses_mod { needed.max(2) } else { needed };
                if desired > 1 && m2_budget > 0 {
                    let steps = desired.min(32).min(m2_budget + 1);
                    for s in 1..steps {
                        if m2_budget == 0 {
                            break;
                        }
                        m2_budget -= 1;
                        let sf = a.frame + (b.frame - a.frame) * (s as f32 / steps as f32);
                        crossing_knots.push((sf, IrSegEasing::Linear));
                    }
                }
            }
        }
        if !crossing_knots.is_empty() {
            kf_lists.push(crossing_knots);
        }

        let dense = is_m2
            || active_count > 1
            || geom_len_animated
            || morph_animated
            || sibling_len_animated
            || has_out_of_window
            || time_stretch < 0.0;
        let refs: Vec<&[(f32, IrSegEasing)]> = kf_lists.iter().map(Vec::as_slice).collect();
        let mut knots = self.collect_sample_knots(&refs, time_offset, time_stretch, dense);
        zero_cross_frames.sort_by(f32::total_cmp);
        let eval_knot = |local_frame: f32| -> ([f32; 2], f32, TrimRegime) {
            let s_val = tm.start.eval_at_frame(local_frame);
            let e_val = tm.end.eval_at_frame(local_frame);
            let o_val = tm.offset.eval_at_frame(local_frame);
            let cur_len = if let Some(kfs) = morph_kfs {
                estimate_morphed_path_length(kfs, local_frame).unwrap_or(base_len)
            } else if let Some(ga) = geom_anim {
                estimate_geom_length(&ga.eval_geom_at_frame(local_frame))
            } else {
                base_len
            };
            if !zero_cross_frames.is_empty() {
                let idx = zero_cross_frames.partition_point(|&zf| zf < local_frame - 1e-5);
                if zero_cross_frames
                    .get(idx)
                    .is_some_and(|&zf| (local_frame - zf).abs() <= 1e-5)
                {
                    return eval_dash_for_frame(Some(local_frame), cur_len, e_val, e_val, o_val);
                }
            }
            eval_dash_for_frame(Some(local_frame), cur_len, s_val, e_val, o_val)
        };

        for knot in &mut knots {
            if bracket_frames
                .iter()
                .any(|&bf| (knot.local_frame - bf).abs() <= 1e-4)
                && eval_knot(knot.local_frame).2 == TrimRegime::Partial
            {
                knot.is_bracket = true;
            }
        }

        // Bracket any `Zero`/`Full` <-> `Partial` or direct `Zero` <-> `Full` transition so
        // sentinel `dashoffset` (`+1.0` / `0.0`) never interpolates across visible spans and
        // short continuous `Zero <-> Full` expansions are never collapsed into a Discrete jump.
        if knots.len() >= 2 {
            let stretch = if time_stretch.abs() > 1e-5 {
                f64::from(time_stretch)
            } else {
                1.0
            };
            let u_to_lf = |u: f32| -> f32 {
                (((f64::from(self.comp_ip)
                    + f64::from(u) * (f64::from(self.comp_op) - f64::from(self.comp_ip)))
                    - f64::from(time_offset))
                    / stretch) as f32
            };
            let mut extra = Vec::new();
            let base_eps_u = self.reversed_discrete_eps();
            // Locates the exact boundary between a `Zero`/`Full` endpoint and a `Partial`
            // endpoint (using binary search when nonlinear easing stays in `Zero`/`Full`
            // beyond `eps_u`), pushing an interior `(non_partial_edge, partial_bracket)` pair.
            let push_leaving_boundary = |extra: &mut Vec<SampleKnot>,
                                         u_non: f32,
                                         u_part: f32,
                                         non_reg: TrimRegime| {
                let span_u = u_part - u_non;
                if span_u <= 2.5e-6 {
                    return;
                }
                let eps_u = base_eps_u.min(span_u * 0.1).max(1.5e-6);
                let fast_u = u_non + eps_u;
                let fast_lf = u_to_lf(fast_u);
                if eval_knot(fast_lf).2 == TrimRegime::Partial {
                    extra.push(SampleKnot {
                        u: fast_u,
                        local_frame: fast_lf,
                        is_source: true,
                        is_pre_jump: false,
                        is_bracket: true,
                    });
                    return;
                }
                // Nonlinear curve stays in `non_reg` past `fast_u`: binary-search exact transition.
                let mut lo = fast_u;
                let mut hi = u_part;
                for _ in 0..16 {
                    let mid = 0.5 * (lo + hi);
                    if eval_knot(u_to_lf(mid)).2 == non_reg {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                if hi - lo < 2.5e-6 {
                    let nudged = (lo + 2.5e-6).min(u_part);
                    if nudged < u_part - 1e-6 && eval_knot(u_to_lf(nudged)).2 == TrimRegime::Partial {
                        hi = nudged;
                    } else {
                        lo = (hi - 2.5e-6).max(u_non);
                    }
                }
                if lo > u_non + 1e-6 && eval_knot(u_to_lf(lo)).2 == non_reg {
                    extra.push(SampleKnot {
                        u: lo,
                        local_frame: u_to_lf(lo),
                        is_source: true,
                        is_pre_jump: false,
                        is_bracket: false,
                    });
                }
                if hi > u_non + 1e-6 && hi < u_part - 1e-6 && eval_knot(u_to_lf(hi)).2 == TrimRegime::Partial
                {
                    extra.push(SampleKnot {
                        u: hi,
                        local_frame: u_to_lf(hi),
                        is_source: true,
                        is_pre_jump: false,
                        is_bracket: true,
                    });
                }
            };
            let push_entering_boundary = |extra: &mut Vec<SampleKnot>,
                                          u_part: f32,
                                          u_non: f32,
                                          non_reg: TrimRegime| {
                let span_u = u_non - u_part;
                if span_u <= 2.5e-6 {
                    return;
                }
                let eps_u = base_eps_u.min(span_u * 0.1).max(1.5e-6);
                let fast_u = u_non - eps_u;
                let fast_lf = u_to_lf(fast_u);
                if eval_knot(fast_lf).2 == TrimRegime::Partial {
                    extra.push(SampleKnot {
                        u: fast_u,
                        local_frame: fast_lf,
                        is_source: true,
                        is_pre_jump: false,
                        is_bracket: true,
                    });
                    return;
                }
                let mut lo = u_part;
                let mut hi = fast_u;
                for _ in 0..16 {
                    let mid = 0.5 * (lo + hi);
                    if eval_knot(u_to_lf(mid)).2 == non_reg {
                        hi = mid;
                    } else {
                        lo = mid;
                    }
                }
                if hi - lo < 2.5e-6 {
                    let nudged = (hi - 2.5e-6).max(u_part);
                    if nudged > u_part + 1e-6 && eval_knot(u_to_lf(nudged)).2 == TrimRegime::Partial {
                        lo = nudged;
                    } else {
                        hi = (lo + 2.5e-6).min(u_non);
                    }
                }
                if lo > u_part + 1e-6 && lo < u_non - 1e-6 && eval_knot(u_to_lf(lo)).2 == TrimRegime::Partial
                {
                    extra.push(SampleKnot {
                        u: lo,
                        local_frame: u_to_lf(lo),
                        is_source: true,
                        is_pre_jump: false,
                        is_bracket: true,
                    });
                }
                if hi < u_non - 1e-6 && eval_knot(u_to_lf(hi)).2 == non_reg {
                    extra.push(SampleKnot {
                        u: hi,
                        local_frame: u_to_lf(hi),
                        is_source: true,
                        is_pre_jump: false,
                        is_bracket: false,
                    });
                }
            };
            for pair in knots.windows(2) {
                let (ka, kb) = (pair[0], pair[1]);
                let span_u = kb.u - ka.u;
                if ka.is_pre_jump || span_u <= 2.5e-6 {
                    continue;
                }
                let (_, _, ra) = eval_knot(ka.local_frame);
                let (_, _, rb) = eval_knot(kb.local_frame);
                if ra != TrimRegime::Partial && rb != TrimRegime::Partial && ra != rb {
                    // Direct `Zero <-> Full` across `(ka, kb)`: locate an interior `Partial` point
                    // and bracket both boundaries cleanly.
                    let mid_u = 0.5 * (ka.u + kb.u);
                    let mid_lf = u_to_lf(mid_u);
                    if eval_knot(mid_lf).2 == TrimRegime::Partial {
                        push_leaving_boundary(&mut extra, ka.u, mid_u, ra);
                        extra.push(SampleKnot {
                            u: mid_u,
                            local_frame: mid_lf,
                            is_source: true,
                            is_pre_jump: false,
                            is_bracket: false,
                        });
                        push_entering_boundary(&mut extra, mid_u, kb.u, rb);
                    } else {
                        let eps_u = base_eps_u.min(span_u * 0.1).max(1.5e-6);
                        let bu_a = ka.u + eps_u;
                        let bu_b = kb.u - eps_u;
                        if bu_a < bu_b {
                            let lf_a = u_to_lf(bu_a);
                            extra.push(SampleKnot {
                                u: bu_a,
                                local_frame: lf_a,
                                is_source: true,
                                is_pre_jump: false,
                                is_bracket: eval_knot(lf_a).2 == TrimRegime::Partial,
                            });
                            let lf_b = u_to_lf(bu_b);
                            extra.push(SampleKnot {
                                u: bu_b,
                                local_frame: lf_b,
                                is_source: true,
                                is_pre_jump: false,
                                is_bracket: eval_knot(lf_b).2 == TrimRegime::Partial,
                            });
                        }
                    }
                } else if ra != TrimRegime::Partial && rb == TrimRegime::Partial && !kb.is_bracket {
                    push_leaving_boundary(&mut extra, ka.u, kb.u, ra);
                } else if ra == TrimRegime::Partial && rb != TrimRegime::Partial && !ka.is_bracket {
                    push_entering_boundary(&mut extra, ka.u, kb.u, rb);
                }
            }
            if !extra.is_empty() {
                knots.extend(extra);
                knots.sort_by(|a, b| a.u.total_cmp(&b.u));
            }
        }

        let evaluated: Vec<([f32; 2], f32, TrimRegime)> =
            knots.iter().map(|k| eval_knot(k.local_frame)).collect();
        let mut dash_kfs = Vec::with_capacity(knots.len());
        let mut off_kfs = Vec::with_capacity(knots.len());
        let single_prop = if !dense && active_count == 1 {
            if tm.start.is_animated() {
                Some(&tm.start)
            } else if tm.end.is_animated() {
                Some(&tm.end)
            } else {
                Some(&tm.offset)
            }
        } else {
            None
        };

        let dur_ms = self.comp_dur_ms();
        let stretch_f64 = if time_stretch.abs() > 1e-5 {
            f64::from(time_stretch)
        } else {
            1.0
        };
        let ms_to_local_frame = |ms: u32| -> f32 {
            let u = if dur_ms > 0 {
                f64::from(ms) / f64::from(dur_ms)
            } else {
                0.0
            };
            (((f64::from(self.comp_ip) + u * (f64::from(self.comp_op) - f64::from(self.comp_ip)))
                - f64::from(time_offset))
                / stretch_f64) as f32
        };

        let mut prev_emitted_non_partial = false;
        for (i, knot) in knots.iter().enumerate() {
            let (mut dash_pair, mut off, regime) = evaluated[i];
            let entering_non_partial = knot.is_bracket
                && regime == TrimRegime::Partial
                && knots
                    .get(i + 1)
                    .is_some_and(|_| evaluated[i + 1].2 != TrimRegime::Partial);
            let leaving_non_partial = regime != TrimRegime::Partial
                && knots
                    .get(i + 1)
                    .is_some_and(|next| next.is_bracket && evaluated[i + 1].2 == TrimRegime::Partial);
            let next_regime_jump = entering_non_partial || leaving_non_partial;
            // Align `Zero`/`Full` sentinels to nearest integer ms (never bumped past their target
            // ms by a preceding `Discrete` bracket), and keep entering/leaving `Partial` knots
            // strictly separated by at least 1ms and monotonically non-decreasing.
            let prev_disc = dash_kfs
                .last()
                .is_some_and(|k: &IrKeyframe| matches!(k.easing, IrSegEasing::Discrete));
            let mut time_ms = if regime != TrimRegime::Partial {
                self.u_to_ms(f64::from(knot.u), false)
            } else {
                self.u_to_ms(f64::from(knot.u), prev_disc)
            };
            if regime != TrimRegime::Partial {
                // Ensure no preceding `Partial` knot shares `time_ms` and shadows this sentinel.
                while dash_kfs.last().is_some_and(|prev| prev.time_ms >= time_ms) {
                    dash_kfs.pop();
                    off_kfs.pop();
                }
                if let Some(pre_ms) = time_ms.checked_sub(1)
                    && dash_kfs.last().is_some_and(|prev| prev.time_ms < pre_ms)
                {
                    let (d_pre, off_pre, reg_pre) = eval_knot(ms_to_local_frame(pre_ms));
                    if reg_pre == TrimRegime::Partial {
                        dash_kfs.push(IrKeyframe {
                            time_ms: pre_ms,
                            value: IrTrackValue::FloatList(vec![d_pre[0], d_pre[1]]),
                            easing: IrSegEasing::Discrete,
                        });
                        off_kfs.push(IrKeyframe {
                            time_ms: pre_ms,
                            value: IrTrackValue::Scalar(off_pre),
                            easing: IrSegEasing::Discrete,
                        });
                    }
                }
                if let (Some(dp), Some(op)) = (dash_kfs.last_mut(), off_kfs.last_mut()) {
                    dp.easing = IrSegEasing::Discrete;
                    op.easing = IrSegEasing::Discrete;
                }
            } else {
                if prev_emitted_non_partial
                    && let Some(prev_kf) = dash_kfs.last()
                    && time_ms <= prev_kf.time_ms
                {
                    let next_ms = prev_kf.time_ms.saturating_add(1).min(dur_ms);
                    if next_ms == prev_kf.time_ms {
                        continue;
                    }
                    let (d_next, off_next, reg_next) = eval_knot(ms_to_local_frame(next_ms));
                    time_ms = next_ms;
                    if reg_next == TrimRegime::Partial {
                        dash_pair = d_next;
                        off = off_next;
                    }
                }
                if entering_non_partial {
                    let target_ms = self.u_to_ms(f64::from(knots[i + 1].u), false);
                    if time_ms >= target_ms {
                        let Some(pre_ms) = target_ms.checked_sub(1) else {
                            continue;
                        };
                        if dash_kfs.last().is_some_and(|prev| pre_ms <= prev.time_ms) {
                            continue;
                        }
                        let (d_pre, off_pre, reg_pre) = eval_knot(ms_to_local_frame(pre_ms));
                        time_ms = pre_ms;
                        if reg_pre == TrimRegime::Partial {
                            dash_pair = d_pre;
                            off = off_pre;
                        }
                    }
                }
                if dash_kfs.last().is_some_and(|prev| time_ms < prev.time_ms) {
                    continue;
                }
            }
            let easing = if knot.is_pre_jump || next_regime_jump {
                IrSegEasing::Discrete
            } else if let Some((p, next)) = single_prop.zip(knots.get(i + 1)) {
                p.easing_for_subinterval(knot.local_frame, next.local_frame)
                    .unwrap_or(IrSegEasing::Linear)
            } else {
                IrSegEasing::Linear
            };
            let [d, g] = dash_pair;
            dash_kfs.push(IrKeyframe {
                time_ms,
                value: IrTrackValue::FloatList(vec![d, g]),
                easing,
            });
            off_kfs.push(IrKeyframe {
                time_ms,
                value: IrTrackValue::Scalar(off),
                easing,
            });
            prev_emitted_non_partial = regime != TrimRegime::Partial;
        }

        self.tracks.push(IrTrack {
            target_node: shape_id,
            channel: IrChannel::StrokeDasharray,
            timing: self.comp_timing(),
            keyframes: dash_kfs,
        });
        self.tracks.push(IrTrack {
            target_node: shape_id,
            channel: IrChannel::StrokeDashoffset,
            timing: self.comp_timing(),
            keyframes: off_kfs,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_trim_to_fill(
        &mut self,
        shape_id: u32,
        shape: &mut IrShape,
        scope_geoms: &[LoweredGeom],
        scope_offset: usize,
        all_geoms: &[LoweredGeom],
        trims: &[TrimSpec],
        time_offset: f32,
        time_stretch: f32,
    ) {
        let eval_trimmed_subpath_sample = |j: usize, lf: Option<f32>| -> TrimFillSample {
            let global_j = scope_offset + j;
            let g = &scope_geoms[j];
            let mut cmds = lowered_geom_cmds_at(g, lf);
            if g.ccw {
                cmds = reverse_path_cmds(&cmds);
            }
            let is_closed = cmds.iter().any(|c| matches!(c, IrPathCmd::Close));
            let segs = collect_path_segs(&cmds);
            let my_len: f32 = segs.iter().map(|s| s.len()).sum();
            let start_pt = first_path_point(&cmds);
            let end_pt = last_path_point(&cmds).unwrap_or(start_pt);
            let Some(tm_cow) = compose_effective_trim(trims, global_j) else {
                let pieces = if cmds.is_empty() {
                    Vec::new()
                } else {
                    vec![(cmds, (0.0, my_len))]
                };
                return TrimFillSample {
                    total_len: my_len,
                    start_pt,
                    end_pt,
                    meet_pt: start_pt,
                    meet_at_seam: false,
                    pieces,
                };
            };
            let tm = tm_cow.as_ref();
            let (cum_before, total_len) = if tm.individually {
                let k = tm.geom_count.min(all_geoms.len());
                let ext_before: f32 = tm
                    .ext_before_geoms
                    .iter()
                    .map(|g| lowered_geom_len_at(g, lf))
                    .sum();
                let ext_after: f32 = tm
                    .ext_after_geoms
                    .iter()
                    .map(|g| lowered_geom_len_at(g, lf))
                    .sum();
                let mut before = ext_before;
                let mut total = 0.0f32;
                for (i, sg) in all_geoms[..k].iter().enumerate() {
                    let li = if i == global_j {
                        my_len
                    } else {
                        lowered_geom_len_at(sg, lf)
                    };
                    if i < global_j {
                        before += li;
                    }
                    total += li;
                }
                (before, ext_before + total + ext_after)
            } else {
                (0.0, my_len)
            };
            let (s_pct, e_pct, o_deg) = match lf {
                Some(f) => (tm.start.eval_at_frame(f), tm.end.eval_at_frame(f), tm.offset.eval_at_frame(f)),
                None => (tm.start.initial(), tm.end.initial(), tm.offset.initial()),
            };
            let (meet_dist, meet_at_seam) =
                eval_trim_meet_dist(my_len, cum_before, total_len, s_pct, e_pct, o_deg, is_closed);
            let meet_pt = point_at_arclen(&segs, meet_dist, start_pt);
            let iv = eval_trim_intervals(my_len, cum_before, total_len, s_pct, e_pct, o_deg);
            let pieces = trim_path_cmds_pieces(&cmds, &segs, my_len, is_closed, iv);
            TrimFillSample {
                total_len: my_len,
                start_pt,
                end_pt,
                meet_pt,
                meet_at_seam,
                pieces,
            }
        };

        let any_animated = scope_geoms.iter().enumerate().any(|(j, g)| {
            let global_j = scope_offset + j;
            g.morph.as_ref().is_some_and(|k| k.len() >= 2)
                || g.geom_anim.is_some()
                || compose_effective_trim(trims, global_j).is_some_and(|tm_cow| {
                    let tm = tm_cow.as_ref();
                    tm.start.is_animated()
                        || tm.end.is_animated()
                        || tm.offset.is_animated()
                        || (tm.individually
                            && all_geoms[..tm.geom_count.min(all_geoms.len())]
                                .iter()
                                .chain(&tm.ext_before_geoms)
                                .chain(&tm.ext_after_geoms)
                                .any(|sg| {
                                    sg.morph.as_ref().is_some_and(|k| k.len() >= 2) || sg.geom_anim.is_some()
                                }))
                })
        });

        if !any_animated || self.duration <= 1e-4 {
            let mut combined = Vec::new();
            for j in 0..scope_geoms.len() {
                let sample = eval_trimmed_subpath_sample(j, None);
                for (piece, _) in sample.pieces {
                    combined.extend(piece);
                }
            }
            if combined.len() > MAX_CMDS {
                self.payload_too_large = true;
                shape.fill = IrPaint::None;
                shape.geom = IrGeom::Path(Vec::new());
            } else if combined.is_empty() {
                shape.fill = IrPaint::None;
                shape.geom = IrGeom::Path(Vec::new());
            } else {
                shape.geom = IrGeom::Path(combined);
            }
            return;
        }

        // Fast path: all trimmed subpaths are statically zero-span across all frames.
        let all_static_zero = scope_geoms.iter().enumerate().all(|(j, _)| {
            let global_j = scope_offset + j;
            compose_effective_trim(trims, global_j)
                .is_some_and(|tm| trim_static_zero_or_full_pct(tm.as_ref()) == Some(TrimRegime::Zero))
        });
        if all_static_zero {
            shape.fill = IrPaint::None;
            shape.geom = IrGeom::Path(Vec::new());
            return;
        }

        let mut kf_lists: Vec<Vec<(f32, IrSegEasing)>> = Vec::new();
        let mut extra_fill_knots: Vec<(f32, IrSegEasing)> = Vec::new();
        let mut extra_budget = (MAX_KEYFRAMES / 4).min(512);
        for (j, g) in scope_geoms.iter().enumerate() {
            let global_j = scope_offset + j;
            if let Some(kfs) = &g.morph {
                kf_lists.push(kfs.iter().map(|k| (k.frame, k.easing)).collect());
            }
            if let Some(ga) = &g.geom_anim {
                ga.for_each_keyframe_list(&mut |list| kf_lists.push(list.to_vec()));
            }
            if let Some(tm_cow) = compose_effective_trim(trims, global_j) {
                let tm = tm_cow.as_ref();
                if tm.individually {
                    for sg in tm.ext_before_geoms.iter().chain(&tm.ext_after_geoms) {
                        if let Some(kfs) = &sg.morph {
                            kf_lists.push(kfs.iter().map(|k| (k.frame, k.easing)).collect());
                        }
                        if let Some(ga) = &sg.geom_anim {
                            ga.for_each_keyframe_list(&mut |list| kf_lists.push(list.to_vec()));
                        }
                    }
                }
                for (prop, step_thresh) in [(&tm.start, 5.0f32), (&tm.end, 5.0f32), (&tm.offset, 30.0f32)] {
                    kf_lists.push(prop.keyframes.iter().map(|k| (k.frame, k.easing)).collect());
                    // Subdivide fast `offset` rotations (e.g. 0->360 deg in 2 frames), large
                    // `start`/`end` sweeps, and modulo-360 wrap boundaries.
                    for pair in prop.keyframes.windows(2) {
                        let (a, b) = (&pair[0], &pair[1]);
                        if matches!(a.easing, IrSegEasing::Discrete) || (b.frame - a.frame).abs() <= 1e-5 {
                            continue;
                        }
                        let (y_lo, y_hi) = easing_value_range(a.easing);
                        let delta = (f64::from(b.value) - f64::from(a.value)).abs() * (y_hi - y_lo).max(1.0);
                        let needed = (delta / f64::from(step_thresh)).ceil() as usize;
                        let crosses_mod = step_thresh == 30.0
                            && (f64::from(a.value) / 360.0).floor() != (f64::from(b.value) / 360.0).floor();
                        let desired = if crosses_mod { needed.max(2) } else { needed };
                        if desired > 1 && extra_budget > 0 {
                            let steps = desired.min(32).min(extra_budget + 1);
                            for s in 1..steps {
                                if extra_budget == 0 {
                                    break;
                                }
                                extra_budget -= 1;
                                let sf = a.frame + (b.frame - a.frame) * (s as f32 / steps as f32);
                                extra_fill_knots.push((sf, IrSegEasing::Linear));
                            }
                        }
                    }
                }
                if tm.start.is_animated() || tm.end.is_animated() {
                    let stretch_abs = if time_stretch.abs() > 1e-5 {
                        time_stretch.abs()
                    } else {
                        1.0
                    };
                    let fill_eps = ((self.comp_op - self.comp_ip).abs() / stretch_abs * 1e-4).max(1e-3);
                    let mut dummy_brackets = Vec::new();
                    collect_dual_trim_zero_crossings(
                        &tm.start,
                        &tm.end,
                        1e-3,
                        lowered_geom_len_at(g, None),
                        fill_eps,
                        &mut extra_fill_knots,
                        &mut dummy_brackets,
                    );
                }
                if tm.individually {
                    let k_scope = tm.geom_count.min(all_geoms.len());
                    let eval_u_bounds = |f: f32| -> (f64, f64) {
                        let mut before = 0.0f32;
                        let mut total = 0.0f32;
                        let mut my_l = 0.0f32;
                        for (i, sg) in all_geoms[..k_scope].iter().enumerate() {
                            let li = lowered_geom_len_at(sg, Some(f));
                            if i < j {
                                before += li;
                            } else if i == j {
                                my_l = li;
                            }
                            total += li;
                        }
                        if total > 1e-4 {
                            (
                                f64::from(before) / f64::from(total),
                                f64::from(before + my_l) / f64::from(total),
                            )
                        } else {
                            (0.0, 0.0)
                        }
                    };
                    collect_m2_subpath_boundary_knots(tm, eval_u_bounds, &mut extra_fill_knots);
                    for sg in &all_geoms[..k_scope] {
                        if let Some(kfs) = &sg.morph {
                            kf_lists.push(kfs.iter().map(|k| (k.frame, k.easing)).collect());
                        }
                        if let Some(ga) = &sg.geom_anim {
                            ga.for_each_keyframe_list(&mut |list| kf_lists.push(list.to_vec()));
                        }
                    }
                } else if !lowered_geom_cmds_at(g, None)
                    .iter()
                    .any(|c| matches!(c, IrPathCmd::Close))
                {
                    // Sample open-path wrap crossings (`start+offset` / `end+offset` passing 0/1)
                    // so `Single -> Wrap -> Single` transitions never interpolate across the canvas.
                    collect_m2_subpath_boundary_knots(tm, |_| (0.0, 1.0), &mut extra_fill_knots);
                }
            }
        }
        if !extra_fill_knots.is_empty() {
            kf_lists.push(extra_fill_knots);
        }
        let refs: Vec<&[(f32, IrSegEasing)]> = kf_lists.iter().map(Vec::as_slice).collect();
        let knots = self.collect_sample_knots(&refs, time_offset, time_stretch, true);

        // Evaluate all knots first, then assign 2 fixed-identity slots per geometry by geometric
        // continuity across adjacent frames so Single<->Wrap transitions keep existing contours
        // in their original slot and Zero trims shrink to the actual meeting point on the path.
        const SAMPLES_PER_SLOT: usize = 24;
        let geom_count = scope_geoms.len();
        let knot_count = knots.len();
        let mut samples: Vec<Vec<TrimFillSample>> = Vec::with_capacity(knot_count);
        for knot in &knots {
            let mut row = Vec::with_capacity(geom_count);
            for j in 0..geom_count {
                row.push(eval_trimmed_subpath_sample(j, Some(knot.local_frame)));
            }
            samples.push(row);
        }

        // `slot_iv[k][j][s]` holds the arc-length interval assigned to slot `s`, and
        // `slot_piece_idx[k][j][s]` holds the index into `samples[k][j].pieces`.
        let mut slot_iv: Vec<Vec<[Option<(f32, f32)>; 2]>> = vec![vec![[None, None]; geom_count]; knot_count];
        let mut slot_piece_idx: Vec<Vec<[Option<usize>; 2]>> =
            vec![vec![[None, None]; geom_count]; knot_count];
        for j in 0..geom_count {
            let mut prev_iv: [Option<(f32, f32)>; 2] = [None, None];
            for k in 0..knot_count {
                if k > 0 && knots[k - 1].is_pre_jump {
                    prev_iv = [None, None];
                }
                let pieces = &samples[k][j].pieces;
                match pieces.len() {
                    0 => {
                        prev_iv = [None, None];
                    },
                    1 => {
                        let iv = pieces[0].1;
                        let s = match (prev_iv[0], prev_iv[1]) {
                            (Some((a0, b0)), Some((a1, b1))) => {
                                let d0 = (iv.0 - a0).abs() + (iv.1 - b0).abs();
                                let d1 = (iv.0 - a1).abs() + (iv.1 - b1).abs();
                                usize::from(d1 < d0)
                            },
                            (Some(_), None) => 0,
                            (None, Some(_)) => 1,
                            (None, None) => 0,
                        };
                        slot_iv[k][j][s] = Some(iv);
                        slot_piece_idx[k][j][s] = Some(0);
                        prev_iv = [None, None];
                        prev_iv[s] = Some(iv);
                    },
                    _ => {
                        let iv_head = pieces[0].1;
                        let iv_tail = pieces[1].1;
                        let cost_a = prev_iv[0]
                            .map_or(0.0, |(a, b)| (iv_head.0 - a).abs() + (iv_head.1 - b).abs())
                            + prev_iv[1].map_or(0.0, |(a, b)| (iv_tail.0 - a).abs() + (iv_tail.1 - b).abs());
                        let cost_b = prev_iv[0]
                            .map_or(0.0, |(a, b)| (iv_tail.0 - a).abs() + (iv_tail.1 - b).abs())
                            + prev_iv[1].map_or(0.0, |(a, b)| (iv_head.0 - a).abs() + (iv_head.1 - b).abs());
                        if cost_b < cost_a {
                            slot_iv[k][j] = [Some(iv_tail), Some(iv_head)];
                            slot_piece_idx[k][j] = [Some(1), Some(0)];
                            prev_iv = [Some(iv_tail), Some(iv_head)];
                        } else {
                            slot_iv[k][j] = [Some(iv_head), Some(iv_tail)];
                            slot_piece_idx[k][j] = [Some(0), Some(1)];
                            prev_iv = [Some(iv_head), Some(iv_tail)];
                        }
                    },
                }
            }
        }

        let mut morph_kfs = Vec::with_capacity(knot_count);
        let mut any_non_empty = false;
        for (k, knot) in knots.iter().enumerate() {
            let mut combined = Vec::with_capacity(geom_count * 2 * (SAMPLES_PER_SLOT + 1));
            let mut combined_after: Option<Vec<IrPathCmd>> = None;
            let resolve_empty_anchor = |sample: &TrimFillSample, s: usize, iv: Option<(f32, f32)>| {
                if sample.pieces.is_empty() {
                    if sample.meet_at_seam
                        && let Some((na, nb)) = iv
                    {
                        if na <= (sample.total_len - nb) {
                            sample.start_pt
                        } else {
                            sample.end_pt
                        }
                    } else {
                        sample.meet_pt
                    }
                } else {
                    match iv {
                        Some((na, nb)) => {
                            if na <= 1e-4 {
                                sample.start_pt
                            } else if nb >= sample.total_len - 1e-4 {
                                sample.end_pt
                            } else {
                                sample.meet_pt
                            }
                        },
                        None => {
                            if s == 0 {
                                sample.start_pt
                            } else {
                                sample.end_pt
                            }
                        },
                    }
                }
            };
            let mut needs_seam_split = false;
            for (j, sample) in samples[k].iter().enumerate() {
                if sample.pieces.is_empty() && sample.meet_at_seam {
                    for s in [0usize, 1] {
                        let prev_iv = if k > 0 && !knots[k - 1].is_pre_jump {
                            slot_iv[k - 1][j][s]
                        } else {
                            None
                        };
                        let next_iv = if !knot.is_pre_jump && k + 1 < knot_count {
                            slot_iv[k + 1][j][s]
                        } else {
                            None
                        };
                        if prev_iv.is_some() && next_iv.is_some() {
                            let p_pt = resolve_empty_anchor(sample, s, prev_iv);
                            let n_pt = resolve_empty_anchor(sample, s, next_iv);
                            if (p_pt.0 - n_pt.0).d_hypot(p_pt.1 - n_pt.1) > 1e-3 {
                                needs_seam_split = true;
                            }
                        }
                    }
                }
            }
            if needs_seam_split {
                combined_after = Some(Vec::with_capacity(geom_count * 2 * (SAMPLES_PER_SLOT + 1)));
            }
            for j in 0..geom_count {
                let sample = &samples[k][j];
                if !sample.pieces.is_empty() {
                    any_non_empty = true;
                }
                for s in 0..2 {
                    if let Some(pidx) = slot_piece_idx[k][j][s] {
                        resample_one_subpath(
                            &sample.pieces[pidx].0,
                            sample.meet_pt,
                            SAMPLES_PER_SLOT,
                            &mut combined,
                        );
                        if let Some(after) = combined_after.as_mut() {
                            resample_one_subpath(
                                &sample.pieces[pidx].0,
                                sample.meet_pt,
                                SAMPLES_PER_SLOT,
                                after,
                            );
                        }
                    } else {
                        let next_iv = if !knot.is_pre_jump && k + 1 < knot_count {
                            slot_iv[k + 1][j][s]
                        } else {
                            None
                        };
                        let prev_neighbor_iv = if k > 0 && !knots[k - 1].is_pre_jump {
                            slot_iv[k - 1][j][s]
                        } else {
                            None
                        };
                        if let Some(after) = combined_after.as_mut() {
                            let left_pt = resolve_empty_anchor(sample, s, prev_neighbor_iv.or(next_iv));
                            let right_pt = resolve_empty_anchor(sample, s, next_iv.or(prev_neighbor_iv));
                            resample_one_subpath(&[], left_pt, SAMPLES_PER_SLOT, &mut combined);
                            resample_one_subpath(&[], right_pt, SAMPLES_PER_SLOT, after);
                        } else {
                            let fallback_pt = resolve_empty_anchor(sample, s, next_iv.or(prev_neighbor_iv));
                            resample_one_subpath(&[], fallback_pt, SAMPLES_PER_SLOT, &mut combined);
                        }
                    }
                }
            }
            if combined.len() > MAX_CMDS {
                self.payload_too_large = true;
                shape.fill = IrPaint::None;
                return;
            }
            let prev_disc = morph_kfs
                .last()
                .is_some_and(|k: &IrKeyframe| matches!(k.easing, IrSegEasing::Discrete));
            let t_ms = self.u_to_ms(f64::from(knot.u), prev_disc);
            if let Some(after) = combined_after {
                morph_kfs.push(IrKeyframe {
                    time_ms: t_ms,
                    value: IrTrackValue::PathCmds(combined),
                    easing: IrSegEasing::Discrete,
                });
                morph_kfs.push(IrKeyframe {
                    time_ms: t_ms,
                    value: IrTrackValue::PathCmds(after),
                    easing: if knot.is_pre_jump {
                        IrSegEasing::Discrete
                    } else {
                        IrSegEasing::Linear
                    },
                });
            } else {
                morph_kfs.push(IrKeyframe {
                    time_ms: t_ms,
                    value: IrTrackValue::PathCmds(combined),
                    easing: if knot.is_pre_jump {
                        IrSegEasing::Discrete
                    } else {
                        IrSegEasing::Linear
                    },
                });
            }
        }
        if !any_non_empty {
            shape.fill = IrPaint::None;
            shape.geom = IrGeom::Path(Vec::new());
            return;
        }
        if let Some(IrKeyframe {
            value: IrTrackValue::PathCmds(first),
            ..
        }) = morph_kfs.first()
        {
            shape.geom = IrGeom::Path(first.clone());
        }
        if let Some(tr) = finalize_track(shape_id, IrChannel::PathMorph, self.comp_timing(), morph_kfs) {
            self.tracks.push(tr);
        }
    }

    pub(super) fn emit_geom_anim_tracks(
        &mut self,
        shape_id: u32,
        ga: &GeomAnim,
        time_offset: f32,
        time_stretch: f32,
    ) {
        if self.duration <= 1e-4 {
            return;
        }

        match ga {
            GeomAnim::Rect { p, s, r } => {
                // RectW / RectH depend solely on `s`; preserve exact per-axis easings when non-negative,
                // and insert exact zero-crossing knots whenever size crosses 0.
                if s.is_animated() {
                    let sx = s.axis_keyframes(0);
                    let sy = s.axis_keyframes(1);
                    let wk = self.build_clamped_nonneg_scalar_kfs(&sx, time_offset, time_stretch, |v| v);
                    if let Some(tr) = finalize_track(shape_id, IrChannel::RectW, self.comp_timing(), wk) {
                        self.tracks.push(tr);
                    }
                    let hk = self.build_clamped_nonneg_scalar_kfs(&sy, time_offset, time_stretch, |v| v);
                    if let Some(tr) = finalize_track(shape_id, IrChannel::RectH, self.comp_timing(), hk) {
                        self.tracks.push(tr);
                    }
                }

                // RectX / RectY: preserve exact per-axis easings when only one of `p` or `s` animates
                // without spatial Bezier tangents; otherwise sample at dense knots.
                if p.is_animated() && !s.is_animated() && !p.has_spatial() {
                    let [w0, h0] = s.initial();
                    let hw = w0.max(0.0) * 0.5;
                    let hh = h0.max(0.0) * 0.5;
                    let px = p.axis_keyframes(0);
                    let py = p.axis_keyframes(1);
                    let xk = self.clip_keyframes_to_window(
                        &px,
                        time_offset,
                        time_stretch,
                        |a, b, t| a + (b - a) * t,
                        |v| IrTrackValue::Scalar(*v - hw),
                    );
                    let yk = self.clip_keyframes_to_window(
                        &py,
                        time_offset,
                        time_stretch,
                        |a, b, t| a + (b - a) * t,
                        |v| IrTrackValue::Scalar(*v - hh),
                    );
                    if let Some(tr) = finalize_track(shape_id, IrChannel::RectX, self.comp_timing(), xk) {
                        self.tracks.push(tr);
                    }
                    if let Some(tr) = finalize_track(shape_id, IrChannel::RectY, self.comp_timing(), yk) {
                        self.tracks.push(tr);
                    }
                } else if s.is_animated() && !p.is_animated() {
                    let [cx0, cy0] = p.initial();
                    let sx = s.axis_keyframes(0);
                    let sy = s.axis_keyframes(1);
                    let xk = self
                        .build_clamped_nonneg_scalar_kfs(&sx, time_offset, time_stretch, |v| cx0 - v * 0.5);
                    let yk = self
                        .build_clamped_nonneg_scalar_kfs(&sy, time_offset, time_stretch, |v| cy0 - v * 0.5);
                    if let Some(tr) = finalize_track(shape_id, IrChannel::RectX, self.comp_timing(), xk) {
                        self.tracks.push(tr);
                    }
                    if let Some(tr) = finalize_track(shape_id, IrChannel::RectY, self.comp_timing(), yk) {
                        self.tracks.push(tr);
                    }
                } else if p.is_animated() {
                    let pk = p.sample_knot_pairs();
                    let sk = s.sample_knot_pairs();
                    let knots = self.collect_sample_knots(&[&pk, &sk], time_offset, time_stretch, true);
                    let mut xk = Vec::with_capacity(knots.len());
                    let mut yk = Vec::with_capacity(knots.len());
                    for knot in &knots {
                        let [cx, cy] = p.eval_at_frame(knot.local_frame);
                        let [w, h] = s.eval_at_frame(knot.local_frame);
                        let easing = if knot.is_pre_jump {
                            IrSegEasing::Discrete
                        } else {
                            IrSegEasing::Linear
                        };
                        let prev_disc = xk
                            .last()
                            .is_some_and(|k: &IrKeyframe| matches!(k.easing, IrSegEasing::Discrete));
                        let t_ms = self.u_to_ms(f64::from(knot.u), prev_disc);
                        xk.push(IrKeyframe {
                            time_ms: t_ms,
                            value: IrTrackValue::Scalar(cx - w.max(0.0) * 0.5),
                            easing,
                        });
                        yk.push(IrKeyframe {
                            time_ms: t_ms,
                            value: IrTrackValue::Scalar(cy - h.max(0.0) * 0.5),
                            easing,
                        });
                    }
                    if let Some(tr) = finalize_track(shape_id, IrChannel::RectX, self.comp_timing(), xk) {
                        self.tracks.push(tr);
                    }
                    if let Some(tr) = finalize_track(shape_id, IrChannel::RectY, self.comp_timing(), yk) {
                        self.tracks.push(tr);
                    }
                }

                // RectRx / RectRy: clamp uniformly to `min(w, h) * 0.5` AFTER interpolation.
                if r.is_animated() || (s.is_animated() && r.initial() > 1e-4) {
                    let [w0, h0] = s.initial();
                    let max_r0 = (w0.min(h0) * 0.5).max(0.0);
                    let r_stays_in_bounds =
                        !s.is_animated() && scalar_kfs_stay_in_range(&r.keyframes, 0.0, max_r0);
                    if r.is_animated() && r_stays_in_bounds {
                        let rk = self.clip_keyframes_to_window(
                            &r.keyframes,
                            time_offset,
                            time_stretch,
                            |a, b, t| a + (b - a) * t,
                            |v| IrTrackValue::Scalar(v.clamp(0.0, max_r0)),
                        );
                        if let Some(tr) =
                            finalize_track(shape_id, IrChannel::RectRx, self.comp_timing(), rk.clone())
                        {
                            self.tracks.push(tr);
                        }
                        if let Some(tr) = finalize_track(shape_id, IrChannel::RectRy, self.comp_timing(), rk)
                        {
                            self.tracks.push(tr);
                        }
                    } else {
                        let sk = s.sample_knot_pairs();
                        let mut rk_pairs: Vec<(f32, IrSegEasing)> =
                            r.keyframes.iter().map(|k| (k.frame, k.easing)).collect();
                        // Insert exact clamp-crossing frames for linear segments exceeding `max_r0`
                        // when size is static, so `min(lerp(0, 40, t), 20)` hits the knee exactly.
                        if !s.is_animated() && r.is_animated() {
                            for pair in r.keyframes.windows(2) {
                                let (a, b) = (&pair[0], &pair[1]);
                                if matches!(a.easing, IrSegEasing::Linear)
                                    && ((a.value < max_r0 && b.value > max_r0)
                                        || (a.value > max_r0 && b.value < max_r0))
                                {
                                    let frac = (max_r0 - a.value) / (b.value - a.value);
                                    let f_cross = a.frame + frac * (b.frame - a.frame);
                                    rk_pairs.push((f_cross, IrSegEasing::Linear));
                                }
                            }
                        } else if s.is_animated() {
                            // Insert exact `w == h` and `half_dim == r` crossing knots on linear
                            // size segments so `min(r, w/2, h/2)` hits the peak/knee frame cleanly.
                            for pair in s.keyframes.windows(2) {
                                let (a, b) = (&pair[0], &pair[1]);
                                if !matches!(a.easing, IrSegEasing::Linear) || b.frame <= a.frame {
                                    continue;
                                }
                                let da = a.value[0] - a.value[1];
                                let db = b.value[0] - b.value[1];
                                if (da < 0.0 && db > 0.0) || (da > 0.0 && db < 0.0) {
                                    let frac = da / (da - db);
                                    rk_pairs
                                        .push((a.frame + frac * (b.frame - a.frame), IrSegEasing::Linear));
                                }
                                let ra = r.eval_at_frame(a.frame);
                                let rb = r.eval_at_frame(b.frame);
                                for axis in 0..2 {
                                    let ca = a.value[axis] * 0.5 - ra;
                                    let cb = b.value[axis] * 0.5 - rb;
                                    if (ca < 0.0 && cb > 0.0) || (ca > 0.0 && cb < 0.0) {
                                        let frac = ca / (ca - cb);
                                        rk_pairs.push((
                                            a.frame + frac * (b.frame - a.frame),
                                            IrSegEasing::Linear,
                                        ));
                                    }
                                }
                            }
                        }
                        let knots =
                            self.collect_sample_knots(&[&sk, &rk_pairs], time_offset, time_stretch, true);
                        let mut rk = Vec::with_capacity(knots.len());
                        for knot in &knots {
                            let [w, h] = s.eval_at_frame(knot.local_frame);
                            let rad = r
                                .eval_at_frame(knot.local_frame)
                                .clamp(0.0, (w.max(0.0).min(h.max(0.0)) * 0.5).max(0.0));
                            let easing = if knot.is_pre_jump {
                                IrSegEasing::Discrete
                            } else {
                                IrSegEasing::Linear
                            };
                            let prev_disc = rk
                                .last()
                                .is_some_and(|k: &IrKeyframe| matches!(k.easing, IrSegEasing::Discrete));
                            rk.push(IrKeyframe {
                                time_ms: self.u_to_ms(f64::from(knot.u), prev_disc),
                                value: IrTrackValue::Scalar(rad),
                                easing,
                            });
                        }
                        if let Some(tr) =
                            finalize_track(shape_id, IrChannel::RectRx, self.comp_timing(), rk.clone())
                        {
                            self.tracks.push(tr);
                        }
                        if let Some(tr) = finalize_track(shape_id, IrChannel::RectRy, self.comp_timing(), rk)
                        {
                            self.tracks.push(tr);
                        }
                    }
                }
            },
            GeomAnim::Ellipse { p, s } => {
                // Ellipse center and radii are independent; preserve exact per-axis easings and discrete holds.
                if p.is_animated() {
                    if p.has_spatial() {
                        let pk = p.sample_knot_pairs();
                        let knots = self.collect_sample_knots(&[&pk], time_offset, time_stretch, true);
                        let mut cxk = Vec::with_capacity(knots.len());
                        let mut cyk = Vec::with_capacity(knots.len());
                        for knot in &knots {
                            let [cx, cy] = p.eval_at_frame(knot.local_frame);
                            let easing = if knot.is_pre_jump {
                                IrSegEasing::Discrete
                            } else {
                                IrSegEasing::Linear
                            };
                            let prev_disc = cxk
                                .last()
                                .is_some_and(|k: &IrKeyframe| matches!(k.easing, IrSegEasing::Discrete));
                            let t_ms = self.u_to_ms(f64::from(knot.u), prev_disc);
                            cxk.push(IrKeyframe {
                                time_ms: t_ms,
                                value: IrTrackValue::Scalar(cx),
                                easing,
                            });
                            cyk.push(IrKeyframe {
                                time_ms: t_ms,
                                value: IrTrackValue::Scalar(cy),
                                easing,
                            });
                        }
                        if let Some(tr) =
                            finalize_track(shape_id, IrChannel::EllipseCx, self.comp_timing(), cxk)
                        {
                            self.tracks.push(tr);
                        }
                        if let Some(tr) =
                            finalize_track(shape_id, IrChannel::EllipseCy, self.comp_timing(), cyk)
                        {
                            self.tracks.push(tr);
                        }
                    } else {
                        let px = p.axis_keyframes(0);
                        let py = p.axis_keyframes(1);
                        let cxk = self.clip_keyframes_to_window(
                            &px,
                            time_offset,
                            time_stretch,
                            |a, b, t| a + (b - a) * t,
                            |v| IrTrackValue::Scalar(*v),
                        );
                        let cyk = self.clip_keyframes_to_window(
                            &py,
                            time_offset,
                            time_stretch,
                            |a, b, t| a + (b - a) * t,
                            |v| IrTrackValue::Scalar(*v),
                        );
                        if let Some(tr) =
                            finalize_track(shape_id, IrChannel::EllipseCx, self.comp_timing(), cxk)
                        {
                            self.tracks.push(tr);
                        }
                        if let Some(tr) =
                            finalize_track(shape_id, IrChannel::EllipseCy, self.comp_timing(), cyk)
                        {
                            self.tracks.push(tr);
                        }
                    }
                }
                if s.is_animated() {
                    let sx = s.axis_keyframes(0);
                    let sy = s.axis_keyframes(1);
                    let rxk =
                        self.build_clamped_nonneg_scalar_kfs(&sx, time_offset, time_stretch, |v| v * 0.5);
                    let ryk =
                        self.build_clamped_nonneg_scalar_kfs(&sy, time_offset, time_stretch, |v| v * 0.5);
                    if let Some(tr) = finalize_track(shape_id, IrChannel::EllipseRx, self.comp_timing(), rxk)
                    {
                        self.tracks.push(tr);
                    }
                    if let Some(tr) = finalize_track(shape_id, IrChannel::EllipseRy, self.comp_timing(), ryk)
                    {
                        self.tracks.push(tr);
                    }
                }
            },
            GeomAnim::PolyStar { .. } => {
                let mut kf_lists: Vec<Vec<(f32, IrSegEasing)>> = Vec::new();
                ga.for_each_keyframe_list(&mut |list| kf_lists.push(list.to_vec()));
                let refs: Vec<&[(f32, IrSegEasing)]> = kf_lists.iter().map(Vec::as_slice).collect();
                let knots = self.collect_sample_knots(&refs, time_offset, time_stretch, true);
                let mut kfs: Vec<IrKeyframe> = Vec::with_capacity(knots.len());
                for knot in &knots {
                    let mut cmds = Vec::new();
                    ga.append_fixed_topology_cmds(knot.local_frame, &mut cmds);
                    if let Some(prev_kf) = kfs.last_mut()
                        && let IrTrackValue::PathCmds(prev_cmds) = &prev_kf.value
                        && (prev_cmds.len() != cmds.len() || !cmds_tags_match(prev_cmds, &cmds))
                    {
                        prev_kf.easing = IrSegEasing::Discrete;
                    }
                    let prev_disc = kfs
                        .last()
                        .is_some_and(|k: &IrKeyframe| matches!(k.easing, IrSegEasing::Discrete));
                    kfs.push(IrKeyframe {
                        time_ms: self.u_to_ms(f64::from(knot.u), prev_disc),
                        value: IrTrackValue::PathCmds(cmds),
                        easing: if knot.is_pre_jump {
                            IrSegEasing::Discrete
                        } else {
                            IrSegEasing::Linear
                        },
                    });
                }
                if let Some(tr) = finalize_track(shape_id, IrChannel::PathMorph, self.comp_timing(), kfs) {
                    self.tracks.push(tr);
                }
            },
        }
    }

    pub(super) fn collect_sample_knots(
        &self,
        lists: &[&[(f32, IrSegEasing)]],
        time_offset: f32,
        time_stretch: f32,
        dense: bool,
    ) -> Vec<SampleKnot> {
        let stretch = if time_stretch.abs() > 1e-5 {
            time_stretch
        } else {
            1.0
        };
        let u_to_lf = |u: f32| -> f32 {
            (((self.comp_ip as f64 + (u as f64) * (self.comp_op as f64 - self.comp_ip as f64))
                - time_offset as f64)
                / stretch as f64) as f32
        };
        let mut raw = vec![
            SampleKnot {
                u: 0.0,
                local_frame: u_to_lf(0.0),
                is_source: false,
                is_pre_jump: false,
                is_bracket: false,
            },
            SampleKnot {
                u: 1.0,
                local_frame: u_to_lf(1.0),
                is_source: false,
                is_pre_jump: false,
                is_bracket: false,
            },
        ];
        let rev_eps = self.reversed_discrete_eps();
        let rev_eps_f64 = f64::from(rev_eps);
        let curved_seg_count: usize = if dense {
            lists
                .iter()
                .map(|list| {
                    list.iter()
                        .enumerate()
                        .filter(|&(idx, &(f, easing))| {
                            matches!(easing, IrSegEasing::CubicBezier(_) | IrSegEasing::Steps(..))
                                && list.get(idx + 1).is_some_and(|&(next_f, _)| {
                                    let u = self.frame_to_u_f64(f, time_offset, time_stretch);
                                    let next_u = self.frame_to_u_f64(next_f, time_offset, time_stretch);
                                    u.max(next_u).min(1.0) - u.min(next_u).max(0.0) > 1e-5
                                })
                        })
                        .count()
                })
                .sum()
        } else {
            0
        };
        let mut curved_sub_budget = (MAX_KEYFRAMES / 4).min(512);
        let sub_steps = curved_sub_budget
            .checked_div(curved_seg_count)
            .map_or(0, |q| (q + 1).clamp(2, 8));
        for list in lists {
            for (idx, &(f, easing)) in list.iter().enumerate() {
                let u = self.frame_to_u_f64(f, time_offset, time_stretch);
                if (-1e-12..=1.0 + 1e-12).contains(&u) {
                    raw.push(SampleKnot {
                        u: u.clamp(0.0, 1.0) as f32,
                        local_frame: f,
                        is_source: true,
                        is_pre_jump: false,
                        is_bracket: false,
                    });
                }
                if dense
                    && sub_steps >= 2
                    && curved_sub_budget > 0
                    && matches!(easing, IrSegEasing::CubicBezier(_) | IrSegEasing::Steps(..))
                    && let Some(&(next_f, _)) = list.get(idx + 1)
                {
                    let next_u = self.frame_to_u_f64(next_f, time_offset, time_stretch);
                    let lo = u.min(next_u).max(0.0);
                    let hi = u.max(next_u).min(1.0);
                    if hi - lo > 1e-5 {
                        for s in 1..sub_steps {
                            if curved_sub_budget == 0 {
                                break;
                            }
                            curved_sub_budget -= 1;
                            let su = (lo + (hi - lo) * (s as f64 / sub_steps as f64)) as f32;
                            raw.push(SampleKnot {
                                u: su,
                                local_frame: u_to_lf(su),
                                is_source: false,
                                is_pre_jump: false,
                                is_bracket: false,
                            });
                        }
                    }
                }
                if matches!(easing, IrSegEasing::Discrete)
                    && let Some(&(next_f, _)) = list.get(idx + 1)
                {
                    let next_u = self.frame_to_u_f64(next_f, time_offset, time_stretch);
                    if stretch > 0.0 && next_u > rev_eps_f64 && next_u <= 1.0 + 1e-12 {
                        let pre_u = (next_u.clamp(0.0, 1.0) as f32 - rev_eps).max(u.clamp(0.0, 1.0) as f32);
                        let mut pre_lf = u_to_lf(pre_u).max(f);
                        if pre_lf >= next_f {
                            pre_lf = next_f.next_down().max(f);
                        }
                        raw.push(SampleKnot {
                            u: pre_u,
                            local_frame: pre_lf,
                            is_source: true,
                            is_pre_jump: true,
                            is_bracket: false,
                        });
                        raw.push(SampleKnot {
                            u: next_u.clamp(0.0, 1.0) as f32,
                            local_frame: next_f,
                            is_source: true,
                            is_pre_jump: false,
                            is_bracket: false,
                        });
                    } else if stretch < 0.0 && (-1e-12..1.0 - rev_eps_f64).contains(&next_u) {
                        let jump_u = next_u.clamp(0.0, 1.0) as f32;
                        let post_u = (jump_u + rev_eps).min(u.clamp(0.0, 1.0) as f32);
                        let mut post_lf = u_to_lf(post_u).max(f);
                        if post_lf >= next_f {
                            post_lf = next_f.next_down().max(f);
                        }
                        raw.push(SampleKnot {
                            u: jump_u,
                            local_frame: next_f,
                            is_source: true,
                            is_pre_jump: true,
                            is_bracket: false,
                        });
                        raw.push(SampleKnot {
                            u: post_u,
                            local_frame: post_lf,
                            is_source: true,
                            is_pre_jump: false,
                            is_bracket: false,
                        });
                    }
                }
            }
        }
        if dense {
            for i in 1..24 {
                let u = i as f32 / 24.0;
                raw.push(SampleKnot {
                    u,
                    local_frame: u_to_lf(u),
                    is_source: false,
                    is_pre_jump: false,
                    is_bracket: false,
                });
            }
        }
        raw.sort_by(|a, b| {
            a.u.total_cmp(&b.u)
                .then_with(|| b.is_pre_jump.cmp(&a.is_pre_jump))
                .then_with(|| b.is_source.cmp(&a.is_source))
        });
        let mut out: Vec<SampleKnot> = Vec::with_capacity(raw.len());
        for k in raw {
            if let Some(prev) = out.last_mut()
                && (k.u - prev.u).abs() < 1e-6
            {
                if (k.is_pre_jump && !prev.is_pre_jump)
                    || (k.is_pre_jump == prev.is_pre_jump && k.is_source && !prev.is_source)
                {
                    *prev = k;
                }
                continue;
            }
            out.push(k);
        }
        out
    }

    // ------------------------------------------------------------------------
    // Track builders (with analytical [0, duration] window clipping)
    // ------------------------------------------------------------------------

    pub(super) fn clip_keyframes_to_window<T: Clone>(
        &self,
        kfs_in: &[Kf<T>],
        time_offset: f32,
        time_stretch: f32,
        lerp: impl Fn(&T, &T, f32) -> T,
        to_val: impl Fn(&T) -> IrTrackValue,
    ) -> Vec<IrKeyframe> {
        if kfs_in.is_empty() || self.duration <= 1e-4 {
            return Vec::new();
        }
        let mut ordered: Vec<&Kf<T>> = kfs_in.iter().collect();
        ordered.sort_by(|a, b| a.frame.total_cmp(&b.frame));

        // 4th element is `rev_hold`: true when a forward `Discrete` hold was reversed by `sr < 0`,
        // meaning the value is `va` at `u == ua` and `vb` across `(ua, ub]`.
        let mapped: Vec<(f64, &T, IrSegEasing, bool)> = if time_stretch < 0.0 {
            // Reversed precomp (`sr < 0`): reverse chronological order and invert segment easings.
            let n = ordered.len();
            let mut rev = Vec::with_capacity(n);
            for rev_idx in 0..n {
                let src_idx = n - 1 - rev_idx;
                let kf = ordered[src_idx];
                let u = self.frame_to_u_f64(kf.frame, time_offset, time_stretch);
                let (seg_easing, rev_hold) = if src_idx > 0 {
                    let orig = ordered[src_idx - 1].easing;
                    if matches!(orig, IrSegEasing::Discrete) {
                        (IrSegEasing::Linear, true)
                    } else {
                        (reverse_easing(orig), false)
                    }
                } else {
                    (IrSegEasing::Linear, false)
                };
                rev.push((u, &kf.value, seg_easing, rev_hold));
            }
            rev
        } else {
            ordered
                .into_iter()
                .map(|kf| {
                    let u = self.frame_to_u_f64(kf.frame, time_offset, time_stretch);
                    (u, &kf.value, kf.easing, false)
                })
                .collect()
        };

        // Fast path: all keyframes already lie within [0.0, 1.0] and contain no reversed holds.
        let dur_ms = self.comp_dur_ms();
        let has_rev_hold = mapped.iter().any(|m| m.3);
        if !has_rev_hold && mapped[0].0 >= -1e-9 && mapped.last().unwrap().0 <= 1.0 + 1e-9 {
            let mut out = Vec::with_capacity(mapped.len());
            let mut prev_disc = false;
            for (u, v, easing, _) in mapped {
                let time_ms = self.u_to_ms(u, prev_disc);
                out.push(IrKeyframe {
                    time_ms,
                    value: to_val(v),
                    easing,
                });
                prev_disc = matches!(easing, IrSegEasing::Discrete);
            }
            return out;
        }

        // Completely before or after the composition window.
        if mapped.last().unwrap().0 <= 0.0 {
            return vec![IrKeyframe {
                time_ms: 0,
                value: to_val(mapped.last().unwrap().1),
                easing: IrSegEasing::Linear,
            }];
        }
        if mapped[0].0 >= 1.0 {
            return vec![IrKeyframe {
                time_ms: 0,
                value: to_val(mapped[0].1),
                easing: IrSegEasing::Linear,
            }];
        }

        let mut out: Vec<IrKeyframe> = Vec::with_capacity(mapped.len() + 8);
        let mut last_in_window: Option<(f64, &T, bool)> = None;

        for pair in mapped.windows(2) {
            let (ua, va, easing, rev_hold) = pair[0];
            let (ub, vb, _, _) = pair[1];
            if ub <= 0.0 || ua >= 1.0 {
                continue;
            }
            if rev_hold {
                // Reversed hold: `va` at `t_ms == start_ms`, then immediately `vb` on `(start_ms, hi_ms]`.
                let hi_ms = self.u_to_ms(ub.min(1.0), false);
                if ua < -1e-12 {
                    out.push(IrKeyframe {
                        time_ms: 0,
                        value: to_val(vb),
                        easing: IrSegEasing::Linear,
                    });
                } else {
                    let start_ms = self.u_to_ms(ua, false);
                    out.push(IrKeyframe {
                        time_ms: start_ms,
                        value: to_val(va),
                        easing: IrSegEasing::Discrete,
                    });
                    let after_ms = start_ms.saturating_add(1).min(hi_ms);
                    if after_ms > start_ms && after_ms < hi_ms {
                        out.push(IrKeyframe {
                            time_ms: after_ms,
                            value: to_val(vb),
                            easing: IrSegEasing::Linear,
                        });
                    }
                }
                if ub > 1.0 {
                    out.push(IrKeyframe {
                        time_ms: dur_ms,
                        value: to_val(vb),
                        easing: IrSegEasing::Linear,
                    });
                    last_in_window = None;
                } else {
                    last_in_window = Some((ub, vb, false));
                }
                continue;
            }
            if ua >= 0.0 && ub <= 1.0 {
                let prev_disc = out
                    .last()
                    .is_some_and(|k| matches!(k.easing, IrSegEasing::Discrete));
                out.push(IrKeyframe {
                    time_ms: self.u_to_ms(ua, prev_disc),
                    value: to_val(va),
                    easing,
                });
                last_in_window = Some((ub, vb, matches!(easing, IrSegEasing::Discrete)));
                continue;
            }
            // Segment crosses 0.0 and/or 1.0: clip analytically to [lo, hi].
            let lo = ua.max(0.0);
            let hi = ub.min(1.0);
            let span = ub - ua;
            if span <= 1e-12 {
                continue;
            }
            match easing {
                IrSegEasing::Linear => {
                    let t_lo = ((lo - ua) / span).clamp(0.0, 1.0) as f32;
                    let v_lo = lerp(va, vb, t_lo);
                    out.push(IrKeyframe {
                        time_ms: self.u_to_ms(lo, false),
                        value: to_val(&v_lo),
                        easing: IrSegEasing::Linear,
                    });
                    if ub > 1.0 {
                        let t_hi = ((1.0 - ua) / span).clamp(0.0, 1.0) as f32;
                        let v_hi = lerp(va, vb, t_hi);
                        out.push(IrKeyframe {
                            time_ms: dur_ms,
                            value: to_val(&v_hi),
                            easing: IrSegEasing::Linear,
                        });
                        last_in_window = None;
                    } else {
                        last_in_window = Some((ub, vb, false));
                    }
                },
                IrSegEasing::Discrete => {
                    out.push(IrKeyframe {
                        time_ms: self.u_to_ms(lo, false),
                        value: to_val(va),
                        easing: IrSegEasing::Discrete,
                    });
                    if ub > 1.0 {
                        out.push(IrKeyframe {
                            time_ms: dur_ms,
                            value: to_val(va),
                            easing: IrSegEasing::Linear,
                        });
                        last_in_window = None;
                    } else {
                        last_in_window = Some((ub, vb, true));
                    }
                },
                IrSegEasing::CubicBezier([x1, y1, x2, y2]) => {
                    let raw_lo = ((lo - ua) / span).clamp(0.0, 1.0);
                    let raw_hi = ((hi - ua) / span).clamp(0.0, 1.0);
                    if let Some((y_lo, y_hi, clipped_cb)) =
                        clip_cubic_bezier_easing(x1, y1, x2, y2, raw_lo, raw_hi)
                    {
                        let v_lo = lerp(va, vb, y_lo);
                        out.push(IrKeyframe {
                            time_ms: self.u_to_ms(lo, false),
                            value: to_val(&v_lo),
                            easing: IrSegEasing::CubicBezier(clipped_cb),
                        });
                        if ub > 1.0 {
                            let v_hi = lerp(va, vb, y_hi);
                            out.push(IrKeyframe {
                                time_ms: dur_ms,
                                value: to_val(&v_hi),
                                easing: IrSegEasing::Linear,
                            });
                            last_in_window = None;
                        } else {
                            last_in_window = Some((ub, vb, false));
                        }
                    } else {
                        const CLIP_STEPS: usize = 32;
                        for s in 0..CLIP_STEPS {
                            let u = lo + (hi - lo) * (s as f64 / CLIP_STEPS as f64);
                            let raw = ((u - ua) / span).clamp(0.0, 1.0) as f32;
                            let t = easing.evaluate(raw);
                            let v = lerp(va, vb, t);
                            out.push(IrKeyframe {
                                time_ms: self.u_to_ms(u, false),
                                value: to_val(&v),
                                easing: IrSegEasing::Linear,
                            });
                        }
                        if ub > 1.0 {
                            let raw = ((1.0 - ua) / span).clamp(0.0, 1.0) as f32;
                            let t = easing.evaluate(raw);
                            let v = lerp(va, vb, t);
                            out.push(IrKeyframe {
                                time_ms: dur_ms,
                                value: to_val(&v),
                                easing: IrSegEasing::Linear,
                            });
                            last_in_window = None;
                        } else {
                            last_in_window = Some((ub, vb, false));
                        }
                    }
                },
                IrSegEasing::Steps(..) => {
                    const CLIP_STEPS: usize = 16;
                    for s in 0..CLIP_STEPS {
                        let u = lo + (hi - lo) * (s as f64 / CLIP_STEPS as f64);
                        let raw = ((u - ua) / span).clamp(0.0, 1.0) as f32;
                        let t = easing.evaluate(raw);
                        let v = lerp(va, vb, t);
                        out.push(IrKeyframe {
                            time_ms: self.u_to_ms(u, false),
                            value: to_val(&v),
                            easing: IrSegEasing::Linear,
                        });
                    }
                    if ub > 1.0 {
                        let raw = ((1.0 - ua) / span).clamp(0.0, 1.0) as f32;
                        let t = easing.evaluate(raw);
                        let v = lerp(va, vb, t);
                        out.push(IrKeyframe {
                            time_ms: dur_ms,
                            value: to_val(&v),
                            easing: IrSegEasing::Linear,
                        });
                        last_in_window = None;
                    } else {
                        last_in_window = Some((ub, vb, false));
                    }
                },
            }
        }

        if let Some((u_end, v_end, after_disc)) = last_in_window {
            out.push(IrKeyframe {
                time_ms: self.u_to_ms(u_end, after_disc),
                value: to_val(v_end),
                easing: IrSegEasing::Linear,
            });
        }
        out
    }

    pub(super) fn build_scalar_track(
        &self,
        node_id: u32,
        channel: IrChannel,
        prop: &ScalarProp,
        scale: f32,
        time_offset: f32,
        time_stretch: f32,
    ) -> Option<IrTrack> {
        if !prop.is_animated() || self.duration <= 1e-4 {
            return None;
        }
        let kfs = self.clip_keyframes_to_window(
            &prop.keyframes,
            time_offset,
            time_stretch,
            |a, b, t| a + (b - a) * t,
            |v| IrTrackValue::Scalar(*v * scale),
        );
        finalize_track(node_id, channel, self.comp_timing(), kfs)
    }

    pub(super) fn build_translate_axis_track(
        &self,
        node_id: u32,
        prop: &ScalarProp,
        is_x: bool,
        time_offset: f32,
        time_stretch: f32,
    ) -> Option<IrTrack> {
        if !prop.is_animated() || self.duration <= 1e-4 {
            return None;
        }
        let kfs = self.clip_keyframes_to_window(
            &prop.keyframes,
            time_offset,
            time_stretch,
            |a, b, t| a + (b - a) * t,
            |v| IrTrackValue::Vec2(if is_x { [*v, 0.0] } else { [0.0, *v] }),
        );
        finalize_track(
            node_id,
            IrChannel::Transform {
                op: IrTransformOp::Translate,
                origin: [0.0, 0.0],
                additive: true,
            },
            self.comp_timing(),
            kfs,
        )
    }

    pub(super) fn emit_vec2_transform_tracks(
        &mut self,
        node_id: u32,
        op: IrTransformOp,
        prop: &Vec2Prop,
        scale: [f32; 2],
        time_offset: f32,
        time_stretch: f32,
    ) -> bool {
        if !prop.is_animated() || self.duration <= 1e-4 {
            return false;
        }
        if prop.has_spatial() {
            let pk = prop.sample_knot_pairs();
            let knots = self.collect_sample_knots(&[&pk], time_offset, time_stretch, true);
            let mut kfs = Vec::with_capacity(knots.len());
            for knot in &knots {
                let v = prop.eval_at_frame(knot.local_frame);
                let easing = if knot.is_pre_jump {
                    IrSegEasing::Discrete
                } else {
                    IrSegEasing::Linear
                };
                let prev_disc = kfs
                    .last()
                    .is_some_and(|k: &IrKeyframe| matches!(k.easing, IrSegEasing::Discrete));
                kfs.push(IrKeyframe {
                    time_ms: self.u_to_ms(f64::from(knot.u), prev_disc),
                    value: IrTrackValue::Vec2([v[0] * scale[0], v[1] * scale[1]]),
                    easing,
                });
            }
            if let Some(tr) = finalize_track(
                node_id,
                IrChannel::Transform {
                    op,
                    origin: [0.0, 0.0],
                    additive: true,
                },
                self.comp_timing(),
                kfs,
            ) {
                self.tracks.push(tr);
                return true;
            }
            return false;
        }
        if prop.has_split_easing() && matches!(op, IrTransformOp::Translate | IrTransformOp::Scale) {
            let neutral = if matches!(op, IrTransformOp::Scale) {
                1.0
            } else {
                0.0
            };
            let x_kfs = prop.axis_keyframes(0);
            let y_kfs = prop.axis_keyframes(1);
            let tx = self.clip_keyframes_to_window(
                &x_kfs,
                time_offset,
                time_stretch,
                |a, b, t| a + (b - a) * t,
                |v| IrTrackValue::Vec2([*v * scale[0], neutral]),
            );
            let ty = self.clip_keyframes_to_window(
                &y_kfs,
                time_offset,
                time_stretch,
                |a, b, t| a + (b - a) * t,
                |v| IrTrackValue::Vec2([neutral, *v * scale[1]]),
            );
            let mut emitted = false;
            if let Some(tr) = finalize_track(
                node_id,
                IrChannel::Transform {
                    op,
                    origin: [0.0, 0.0],
                    additive: true,
                },
                self.comp_timing(),
                tx,
            ) {
                self.tracks.push(tr);
                emitted = true;
            }
            if let Some(tr) = finalize_track(
                node_id,
                IrChannel::Transform {
                    op,
                    origin: [0.0, 0.0],
                    additive: true,
                },
                self.comp_timing(),
                ty,
            ) {
                self.tracks.push(tr);
                emitted = true;
            }
            return emitted;
        }
        let kfs = self.clip_keyframes_to_window(
            &prop.keyframes,
            time_offset,
            time_stretch,
            |a, b, t| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t],
            |v| IrTrackValue::Vec2([v[0] * scale[0], v[1] * scale[1]]),
        );
        if let Some(tr) = finalize_track(
            node_id,
            IrChannel::Transform {
                op,
                origin: [0.0, 0.0],
                additive: true,
            },
            self.comp_timing(),
            kfs,
        ) {
            self.tracks.push(tr);
            true
        } else {
            false
        }
    }

    pub(super) fn build_color_track(
        &self,
        node_id: u32,
        channel: IrChannel,
        prop: &ColorProp,
        time_offset: f32,
        time_stretch: f32,
    ) -> Option<IrTrack> {
        if !prop.is_animated() || self.duration <= 1e-4 {
            return None;
        }
        let kfs = self.clip_keyframes_to_window(
            &prop.keyframes,
            time_offset,
            time_stretch,
            |a, b, t| lerp_color(*a, *b, t),
            |v| IrTrackValue::Color(*v),
        );
        finalize_track(node_id, channel, self.comp_timing(), kfs)
    }

    pub(super) fn build_path_morph_track(
        &self,
        node_id: u32,
        kfs_in: &[Kf<Vec<IrPathCmd>>],
        time_offset: f32,
        time_stretch: f32,
    ) -> Option<IrTrack> {
        if kfs_in.len() < 2 || self.duration <= 1e-4 {
            return None;
        }
        let kfs = self.clip_keyframes_to_window(
            kfs_in,
            time_offset,
            time_stretch,
            |a, b, t| lerp_path_cmds(a, b, t),
            |v| IrTrackValue::PathCmds(v.clone()),
        );
        finalize_track(node_id, IrChannel::PathMorph, self.comp_timing(), kfs)
    }
}

pub(super) fn finalize_track(
    target_node: u32,
    channel: IrChannel,
    timing: IrTrackTiming,
    mut kfs: Vec<IrKeyframe>,
) -> Option<IrTrack> {
    if kfs.is_empty() {
        return None;
    }
    kfs.sort_by_key(|k| k.time_ms);
    if kfs[0].time_ms > 0 {
        let first = kfs[0].clone();
        kfs.insert(
            0,
            IrKeyframe {
                time_ms: 0,
                value: first.value,
                easing: IrSegEasing::Linear,
            },
        );
    }
    if kfs.last().unwrap().time_ms < timing.dur_ms {
        let last = kfs.last().unwrap().clone();
        kfs.push(IrKeyframe {
            time_ms: timing.dur_ms,
            value: last.value,
            easing: IrSegEasing::Linear,
        });
    }
    Some(IrTrack {
        target_node,
        channel,
        timing,
        keyframes: kfs,
    })
}
