use super::parsers::*;
use super::props::*;
use super::trim_and_tracks::*;
use super::*;

impl LowerCtx {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn paint_scope_geoms(
        &mut self,
        paint: &PaintSpec,
        scope_geoms: &[LoweredGeom],
        geoms: &[LoweredGeom],
        trims: &[TrimSpec],
        time_offset: f32,
        time_stretch: f32,
        out: &mut Vec<TreeNode>,
    ) {
        if scope_geoms.is_empty() {
            return;
        }
        let is_fill = matches!(paint, PaintSpec::Fill { .. } | PaintSpec::GradFill { .. });
        let has_active_fill_trim = is_fill
            && scope_geoms.iter().enumerate().any(|(j, _)| {
                compose_effective_trim(trims, j)
                    .is_some_and(|tm| trim_static_zero_or_full_pct(&tm) != Some(TrimRegime::Full))
            });
        if has_active_fill_trim {
            let sid = self.alloc_prov_id();
            let mut shape = IrShape {
                geom: IrGeom::Path(Vec::new()),
                fill: IrPaint::None,
                fill_opacity: 1.0,
                fill_rule_evenodd: false,
                stroke: IrPaint::None,
                stroke_opacity: 1.0,
                stroke_width: 0.0,
                stroke_linecap: IrLineCap::Butt,
                stroke_linejoin: IrLineJoin::Miter,
                stroke_miterlimit: 4.0,
                stroke_dasharray: Vec::new(),
                stroke_dashoffset: 0.0,
                paint_order_stroke_first: false,
                transform: IDENTITY_TRANSFORM,
                opacity: 1.0,
                visible: true,
                clip_id: None,
                mask_id: None,
            };
            match paint {
                PaintSpec::Fill {
                    color,
                    opacity,
                    even_odd,
                } => {
                    shape.fill = IrPaint::Solid(color.initial());
                    shape.fill_opacity = (opacity.initial() * 0.01).clamp(0.0, 1.0);
                    shape.fill_rule_evenodd = *even_odd;
                    if let Some(tr) =
                        self.build_color_track(sid, IrChannel::FillColor, color, time_offset, time_stretch)
                    {
                        self.tracks.push(tr);
                    }
                    if let Some(tr) = self.build_scalar_track(
                        sid,
                        IrChannel::FillOpacity,
                        opacity,
                        0.01,
                        time_offset,
                        time_stretch,
                    ) {
                        self.tracks.push(tr);
                    }
                },
                PaintSpec::GradFill {
                    grad_id,
                    opacity,
                    even_odd,
                } => {
                    shape.fill = IrPaint::Gradient(*grad_id);
                    shape.fill_opacity = (opacity.initial() * 0.01).clamp(0.0, 1.0);
                    shape.fill_rule_evenodd = *even_odd;
                    if let Some(tr) = self.build_scalar_track(
                        sid,
                        IrChannel::FillOpacity,
                        opacity,
                        0.01,
                        time_offset,
                        time_stretch,
                    ) {
                        self.tracks.push(tr);
                    }
                },
                _ => {},
            }
            self.apply_trim_to_fill(sid, &mut shape, scope_geoms, 0, geoms, trims, time_offset, time_stretch);
            out.push(TreeNode {
                prov_id: sid,
                kind: TreeKind::Shape(shape),
            });
            return;
        }
        let merged_fill = if is_fill && scope_geoms.len() > 1 {
            self.build_compound_fill_geom(scope_geoms, time_offset, time_stretch)
        } else {
            None
        };
        let merged_holder = merged_fill.as_ref().map(|(geom, _)| LoweredGeom {
            geom: geom.clone(),
            morph: None,
            geom_anim: None,
            ccw: false,
        });
        let merged_morph_track = merged_fill.and_then(|(_, kfs)| kfs);
        let geom_slice: &[LoweredGeom] = match &merged_holder {
            Some(merged) => std::slice::from_ref(merged),
            None => scope_geoms,
        };

        for (geom_idx, geom) in geom_slice.iter().enumerate() {
            let active_static_m1: Vec<&TrimSpec> = if !is_fill
                && geom.morph.is_none()
                && geom.geom_anim.is_none()
                && trims.iter().all(|tm| {
                    geom_idx >= tm.geom_count
                        || trim_static_zero_or_full_pct(tm) == Some(TrimRegime::Full)
                        || (!tm.individually
                            && !tm.start.is_animated()
                            && !tm.end.is_animated()
                            && !tm.offset.is_animated())
                }) {
                trims
                    .iter()
                    .filter(|tm| {
                        geom_idx < tm.geom_count && trim_static_zero_or_full_pct(tm) != Some(TrimRegime::Full)
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let pretrimmed_cmds = if active_static_m1.len() >= 2 {
                apply_sequential_static_trims(&geom.geom, geom.ccw, &active_static_m1)
            } else {
                None
            };
            if let Some(ref cmds) = pretrimmed_cmds
                && cmds.is_empty()
            {
                continue;
            }
            let trim_cow = if pretrimmed_cmds.is_some() {
                None
            } else {
                compose_effective_trim(trims, geom_idx)
            };
            let trim = trim_cow.as_deref();
            let sid = self.alloc_prov_id();
            let mut shape = IrShape {
                geom: match pretrimmed_cmds {
                    Some(cmds) => IrGeom::Path(cmds),
                    None => geom.geom.clone(),
                },
                fill: IrPaint::None,
                fill_opacity: 1.0,
                fill_rule_evenodd: false,
                stroke: IrPaint::None,
                stroke_opacity: 1.0,
                stroke_width: 0.0,
                stroke_linecap: IrLineCap::Butt,
                stroke_linejoin: IrLineJoin::Miter,
                stroke_miterlimit: 4.0,
                stroke_dasharray: Vec::new(),
                stroke_dashoffset: 0.0,
                paint_order_stroke_first: false,
                transform: IDENTITY_TRANSFORM,
                opacity: 1.0,
                visible: true,
                clip_id: None,
                mask_id: None,
            };

            let dashed_stroke_geom_trim = matches!(
                paint,
                PaintSpec::Stroke { dasharray, .. } | PaintSpec::GradStroke { dasharray, .. }
                    if !dasharray.is_empty()
            ) && trim
                .is_some_and(|tm| trim_static_zero_or_full_pct(tm) != Some(TrimRegime::Full));

            let needs_oriented_path = !is_fill
                && !dashed_stroke_geom_trim
                && trim.is_some()
                && (geom.ccw || matches!(geom.geom, IrGeom::Ellipse { .. } | IrGeom::Rect { .. }));
            let mut oriented_morph: Option<Vec<Kf<Vec<IrPathCmd>>>> = None;
            let mut emitted_oriented_anim = false;

            if needs_oriented_path {
                if let Some(morph_kfs) = &geom.morph {
                    if geom.ccw {
                        let rev_kfs: Vec<Kf<Vec<IrPathCmd>>> = morph_kfs
                            .iter()
                            .map(|kf| Kf {
                                frame: kf.frame,
                                value: reverse_path_cmds(&kf.value),
                                easing: kf.easing,
                            })
                            .collect();
                        if let Some(first) = rev_kfs.first()
                            && first.value.len() <= MAX_CMDS
                        {
                            shape.geom = IrGeom::Path(first.value.clone());
                            oriented_morph = Some(rev_kfs);
                        }
                    }
                } else if let Some(ga) = &geom.geom_anim {
                    let trim_allows_exact = trim.is_none_or(|tm| {
                        (!tm.individually || tm.geom_count.min(geoms.len()) <= 1)
                            && (ga.has_constant_perimeter()
                                || (!(tm.start.is_animated()
                                    || tm.end.is_animated()
                                    || tm.offset.is_animated())
                                    && (trim_static_zero_or_full_pct(tm).is_some()
                                        || ga.exact_partial_trim_perimeter_kfs(tm).is_some())))
                    });
                    if let Some((init_geom, window_kfs)) = self.build_oriented_geom_anim(
                        ga,
                        geom.ccw,
                        trim_allows_exact,
                        time_offset,
                        time_stretch,
                    ) {
                        shape.geom = init_geom;
                        if let Some(kfs) = window_kfs
                            && let Some(tr) =
                                finalize_track(sid, IrChannel::PathMorph, self.comp_timing(), kfs)
                        {
                            self.tracks.push(tr);
                        }
                        emitted_oriented_anim = true;
                    }
                } else {
                    let mut cmds = Vec::new();
                    append_geom_as_path_cmds(&geom.geom, &mut cmds);
                    if geom.ccw {
                        cmds = reverse_path_cmds(&cmds);
                    }
                    if !cmds.is_empty() && cmds.len() <= MAX_CMDS {
                        shape.geom = IrGeom::Path(cmds);
                    }
                }
            }

            let active_morph = oriented_morph.as_deref().or(geom.morph.as_deref());
            if !dashed_stroke_geom_trim {
                if let Some(window_kfs) = merged_morph_track.as_ref() {
                    if let Some(tr) =
                        finalize_track(sid, IrChannel::PathMorph, self.comp_timing(), window_kfs.clone())
                    {
                        self.tracks.push(tr);
                    }
                } else if let Some(morph_kfs) = active_morph
                    && let Some(tr) = self.build_path_morph_track(sid, morph_kfs, time_offset, time_stretch)
                {
                    self.tracks.push(tr);
                }
                if !emitted_oriented_anim && let Some(ga) = &geom.geom_anim {
                    self.emit_geom_anim_tracks(sid, ga, time_offset, time_stretch);
                }
            }

            match paint {
                PaintSpec::Fill {
                    color,
                    opacity,
                    even_odd,
                } => {
                    shape.fill = IrPaint::Solid(color.initial());
                    shape.fill_opacity = (opacity.initial() * 0.01).clamp(0.0, 1.0);
                    shape.fill_rule_evenodd = *even_odd;
                    if let Some(tr) =
                        self.build_color_track(sid, IrChannel::FillColor, color, time_offset, time_stretch)
                    {
                        self.tracks.push(tr);
                    }
                    if let Some(tr) = self.build_scalar_track(
                        sid,
                        IrChannel::FillOpacity,
                        opacity,
                        0.01,
                        time_offset,
                        time_stretch,
                    ) {
                        self.tracks.push(tr);
                    }
                },
                PaintSpec::GradFill {
                    grad_id,
                    opacity,
                    even_odd,
                } => {
                    shape.fill = IrPaint::Gradient(*grad_id);
                    shape.fill_opacity = (opacity.initial() * 0.01).clamp(0.0, 1.0);
                    shape.fill_rule_evenodd = *even_odd;
                    if let Some(tr) = self.build_scalar_track(
                        sid,
                        IrChannel::FillOpacity,
                        opacity,
                        0.01,
                        time_offset,
                        time_stretch,
                    ) {
                        self.tracks.push(tr);
                    }
                },
                PaintSpec::Stroke {
                    color,
                    opacity,
                    width,
                    cap,
                    join,
                    miter_limit,
                    dasharray,
                    dashoffset,
                } => {
                    shape.stroke = IrPaint::Solid(color.initial());
                    shape.stroke_opacity = (opacity.initial() * 0.01).clamp(0.0, 1.0);
                    shape.stroke_width = width.initial().max(0.0);
                    shape.stroke_linecap = *cap;
                    shape.stroke_linejoin = *join;
                    shape.stroke_miterlimit = *miter_limit;
                    shape.stroke_dasharray = dasharray.iter().map(|p| p.initial().max(0.0)).collect();
                    shape.stroke_dashoffset = dashoffset.initial();

                    if let Some(tr) =
                        self.build_color_track(sid, IrChannel::StrokeColor, color, time_offset, time_stretch)
                    {
                        self.tracks.push(tr);
                    }
                    if let Some(tr) = self.build_scalar_track(
                        sid,
                        IrChannel::StrokeOpacity,
                        opacity,
                        0.01,
                        time_offset,
                        time_stretch,
                    ) {
                        self.tracks.push(tr);
                    }
                    if let Some(tr) = self.build_scalar_track(
                        sid,
                        IrChannel::StrokeWidth,
                        width,
                        1.0,
                        time_offset,
                        time_stretch,
                    ) {
                        self.tracks.push(tr);
                    }
                    self.emit_stroke_dash_tracks(sid, dasharray, dashoffset, trim, time_offset, time_stretch);
                    if let Some(tm) = trim {
                        if dashed_stroke_geom_trim {
                            // Trim path geometry directly so the authored stroke dasharray is preserved.
                            self.apply_trim_to_fill(
                                sid,
                                &mut shape,
                                std::slice::from_ref(geom),
                                geom_idx,
                                geoms,
                                std::slice::from_ref(tm),
                                time_offset,
                                time_stretch,
                            );
                        } else {
                            let m2_scope = if tm.individually {
                                Some((&geoms[..tm.geom_count.min(geoms.len())], geom_idx))
                            } else {
                                None
                            };
                            self.apply_trim_path(
                                sid,
                                &mut shape,
                                active_morph,
                                geom.geom_anim.as_ref(),
                                tm,
                                m2_scope,
                                time_offset,
                                time_stretch,
                            );
                        }
                    }
                },
                PaintSpec::GradStroke {
                    grad_id,
                    opacity,
                    width,
                    cap,
                    join,
                    miter_limit,
                    dasharray,
                    dashoffset,
                } => {
                    shape.stroke = IrPaint::Gradient(*grad_id);
                    shape.stroke_opacity = (opacity.initial() * 0.01).clamp(0.0, 1.0);
                    shape.stroke_width = width.initial().max(0.0);
                    shape.stroke_linecap = *cap;
                    shape.stroke_linejoin = *join;
                    shape.stroke_miterlimit = *miter_limit;
                    shape.stroke_dasharray = dasharray.iter().map(|p| p.initial().max(0.0)).collect();
                    shape.stroke_dashoffset = dashoffset.initial();
                    if let Some(tr) = self.build_scalar_track(
                        sid,
                        IrChannel::StrokeOpacity,
                        opacity,
                        0.01,
                        time_offset,
                        time_stretch,
                    ) {
                        self.tracks.push(tr);
                    }
                    if let Some(tr) = self.build_scalar_track(
                        sid,
                        IrChannel::StrokeWidth,
                        width,
                        1.0,
                        time_offset,
                        time_stretch,
                    ) {
                        self.tracks.push(tr);
                    }
                    self.emit_stroke_dash_tracks(sid, dasharray, dashoffset, trim, time_offset, time_stretch);
                    if let Some(tm) = trim {
                        if dashed_stroke_geom_trim {
                            // Trim path geometry directly so the authored stroke dasharray is preserved.
                            self.apply_trim_to_fill(
                                sid,
                                &mut shape,
                                std::slice::from_ref(geom),
                                geom_idx,
                                geoms,
                                std::slice::from_ref(tm),
                                time_offset,
                                time_stretch,
                            );
                        } else {
                            let m2_scope = if tm.individually {
                                Some((&geoms[..tm.geom_count.min(geoms.len())], geom_idx))
                            } else {
                                None
                            };
                            self.apply_trim_path(
                                sid,
                                &mut shape,
                                active_morph,
                                geom.geom_anim.as_ref(),
                                tm,
                                m2_scope,
                                time_offset,
                                time_stretch,
                            );
                        }
                    }
                },
            }

            out.push(TreeNode {
                prov_id: sid,
                kind: TreeKind::Shape(shape),
            });
        }
    }

    pub(super) fn emit_stroke_dash_tracks(
        &mut self,
        sid: u32,
        dasharray: &[ScalarProp],
        dashoffset: &ScalarProp,
        trim: Option<&TrimSpec>,
        time_offset: f32,
        time_stretch: f32,
    ) {
        if dasharray.is_empty()
            && !trim.is_none_or(|tm| trim_static_zero_or_full_pct(tm) == Some(TrimRegime::Full))
        {
            return;
        }
        if let Some(tr) = self.build_scalar_track(
            sid,
            IrChannel::StrokeDashoffset,
            dashoffset,
            1.0,
            time_offset,
            time_stretch,
        ) {
            self.tracks.push(tr);
        }
        if !dasharray.iter().any(ScalarProp::is_animated) || self.duration <= 1e-4 {
            return;
        }
        let mut lists: Vec<Vec<(f32, IrSegEasing)>> = Vec::with_capacity(dasharray.len());
        for prop in dasharray {
            if prop.is_animated() {
                let mut pairs: Vec<(f32, IrSegEasing)> =
                    prop.keyframes.iter().map(|k| (k.frame, k.easing)).collect();
                append_scalar_zero_crossing_knots(&prop.keyframes, &mut pairs);
                lists.push(pairs);
            }
        }
        let refs: Vec<&[(f32, IrSegEasing)]> = lists.iter().map(Vec::as_slice).collect();
        let knots = self.collect_sample_knots(&refs, time_offset, time_stretch, true);
        let mut kfs: Vec<IrKeyframe> = Vec::with_capacity(knots.len());
        for knot in &knots {
            let vals: Vec<f32> = dasharray
                .iter()
                .map(|p| p.eval_at_frame(knot.local_frame).max(0.0))
                .collect();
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
                value: IrTrackValue::FloatList(vals),
                easing,
            });
        }
        if let Some(tr) = finalize_track(sid, IrChannel::StrokeDasharray, self.comp_timing(), kfs) {
            self.tracks.push(tr);
        }
    }

    pub(super) fn build_clamped_nonneg_scalar_kfs(
        &self,
        kfs: &[Kf<f32>],
        time_offset: f32,
        time_stretch: f32,
        map: impl Fn(f32) -> f32,
    ) -> Vec<IrKeyframe> {
        if scalar_kfs_stay_in_range(kfs, 0.0, f32::INFINITY) {
            return self.clip_keyframes_to_window(
                kfs,
                time_offset,
                time_stretch,
                |a, b, t| a + (b - a) * t,
                |v| IrTrackValue::Scalar(map(v.max(0.0))),
            );
        }
        let mut pairs: Vec<(f32, IrSegEasing)> = kfs.iter().map(|k| (k.frame, k.easing)).collect();
        append_scalar_zero_crossing_knots(kfs, &mut pairs);
        let knots = self.collect_sample_knots(&[&pairs], time_offset, time_stretch, true);
        let prop = ScalarProp {
            static_val: kfs.first().map(|k| k.value).unwrap_or(0.0),
            keyframes: kfs.to_vec(),
        };
        let mut out = Vec::with_capacity(knots.len());
        for knot in &knots {
            let val = map(prop.eval_at_frame(knot.local_frame).max(0.0));
            let easing = if knot.is_pre_jump {
                IrSegEasing::Discrete
            } else {
                IrSegEasing::Linear
            };
            let prev_disc = out
                .last()
                .is_some_and(|k: &IrKeyframe| matches!(k.easing, IrSegEasing::Discrete));
            out.push(IrKeyframe {
                time_ms: self.u_to_ms(f64::from(knot.u), prev_disc),
                value: IrTrackValue::Scalar(val),
                easing,
            });
        }
        out
    }

    pub(super) fn build_oriented_geom_anim(
        &self,
        ga: &GeomAnim,
        ccw: bool,
        allow_exact: bool,
        time_offset: f32,
        time_stretch: f32,
    ) -> Option<(IrGeom, Option<Vec<IrKeyframe>>)> {
        let orient = |mut cmds: Vec<IrPathCmd>| -> Option<Vec<IrPathCmd>> {
            if ccw {
                cmds = reverse_path_cmds(&cmds);
            }
            (cmds.len() <= MAX_CMDS).then_some(cmds)
        };
        if self.duration <= 1e-4 {
            let mut cmds = Vec::new();
            ga.append_fixed_topology_cmds(self.comp_ip, &mut cmds);
            return Some((IrGeom::Path(orient(cmds)?), None));
        }

        // Exact single-property fast path: when only one linear parameter animates (and radius/size
        // stays within geometric bounds, and Trim Path perimeter stays synchronized), every path
        // vertex/control point is affine in that parameter, so `clip_keyframes_to_window` preserves
        // exact source CubicBezier/Steps/Discrete easings.
        let build_exact_kfs =
            |path_kfs: Vec<Kf<Vec<IrPathCmd>>>| -> Option<(IrGeom, Option<Vec<IrKeyframe>>)> {
                let init = path_kfs.first()?.value.clone();
                let clipped = self.clip_keyframes_to_window(
                    &path_kfs,
                    time_offset,
                    time_stretch,
                    |a, b, t| lerp_path_cmds(a, b, t),
                    |v| IrTrackValue::PathCmds(v.clone()),
                );
                Some((IrGeom::Path(init), Some(clipped)))
            };
        if allow_exact {
            match ga {
                GeomAnim::Ellipse { p, s } => {
                    if p.is_animated() && !s.is_animated() && !p.has_split_easing() && !p.has_spatial() {
                        let [w0, h0] = s.initial();
                        let rx = (w0 * 0.5).max(0.0);
                        let ry = (h0 * 0.5).max(0.0);
                        let mut path_kfs = Vec::with_capacity(p.keyframes.len());
                        for kf in &p.keyframes {
                            let mut cmds = Vec::new();
                            append_ellipse_cmds(kf.value[0], kf.value[1], rx, ry, &mut cmds);
                            path_kfs.push(Kf {
                                frame: kf.frame,
                                value: orient(cmds)?,
                                easing: kf.easing,
                            });
                        }
                        return build_exact_kfs(path_kfs);
                    }
                    if s.is_animated()
                        && !p.is_animated()
                        && !s.has_split_easing()
                        && !s.has_spatial()
                        && vec2_kfs_stay_in_min(&s.keyframes, 0.0)
                    {
                        let [cx0, cy0] = p.initial();
                        let mut path_kfs = Vec::with_capacity(s.keyframes.len());
                        for kf in &s.keyframes {
                            let mut cmds = Vec::new();
                            append_ellipse_cmds(cx0, cy0, kf.value[0] * 0.5, kf.value[1] * 0.5, &mut cmds);
                            path_kfs.push(Kf {
                                frame: kf.frame,
                                value: orient(cmds)?,
                                easing: kf.easing,
                            });
                        }
                        return build_exact_kfs(path_kfs);
                    }
                },
                GeomAnim::Rect { p, s, r } => {
                    if p.is_animated()
                        && !s.is_animated()
                        && !r.is_animated()
                        && !p.has_split_easing()
                        && !p.has_spatial()
                    {
                        let [w0, h0] = s.initial();
                        let w = w0.max(0.0);
                        let h = h0.max(0.0);
                        let rad = r.initial().clamp(0.0, (w.min(h) * 0.5).max(0.0));
                        let mut path_kfs = Vec::with_capacity(p.keyframes.len());
                        for kf in &p.keyframes {
                            let mut cmds = Vec::new();
                            append_fixed_topology_rect_cmds(
                                kf.value[0] - w * 0.5,
                                kf.value[1] - h * 0.5,
                                w,
                                h,
                                rad,
                                &mut cmds,
                            );
                            path_kfs.push(Kf {
                                frame: kf.frame,
                                value: orient(cmds)?,
                                easing: kf.easing,
                            });
                        }
                        return build_exact_kfs(path_kfs);
                    }
                    if s.is_animated()
                        && !p.is_animated()
                        && !r.is_animated()
                        && !s.has_split_easing()
                        && !s.has_spatial()
                        && r.initial() >= 0.0
                        && vec2_kfs_stay_in_min(&s.keyframes, r.initial() * 2.0)
                    {
                        let [cx0, cy0] = p.initial();
                        let rad = r.initial();
                        let mut path_kfs = Vec::with_capacity(s.keyframes.len());
                        for kf in &s.keyframes {
                            let mut cmds = Vec::new();
                            append_fixed_topology_rect_cmds(
                                cx0 - kf.value[0] * 0.5,
                                cy0 - kf.value[1] * 0.5,
                                kf.value[0],
                                kf.value[1],
                                rad,
                                &mut cmds,
                            );
                            path_kfs.push(Kf {
                                frame: kf.frame,
                                value: orient(cmds)?,
                                easing: kf.easing,
                            });
                        }
                        return build_exact_kfs(path_kfs);
                    }
                    if r.is_animated() && !p.is_animated() && !s.is_animated() {
                        let [cx0, cy0] = p.initial();
                        let [w0, h0] = s.initial();
                        let w = w0.max(0.0);
                        let h = h0.max(0.0);
                        let max_r0 = (w.min(h) * 0.5).max(0.0);
                        if scalar_kfs_stay_in_range(&r.keyframes, 0.0, max_r0) {
                            let mut path_kfs = Vec::with_capacity(r.keyframes.len());
                            for kf in &r.keyframes {
                                let mut cmds = Vec::new();
                                append_fixed_topology_rect_cmds(
                                    cx0 - w * 0.5,
                                    cy0 - h * 0.5,
                                    w,
                                    h,
                                    kf.value,
                                    &mut cmds,
                                );
                                path_kfs.push(Kf {
                                    frame: kf.frame,
                                    value: orient(cmds)?,
                                    easing: kf.easing,
                                });
                            }
                            return build_exact_kfs(path_kfs);
                        }
                    }
                },
                GeomAnim::PolyStar { .. } => {},
            }
        }

        let mut kf_lists: Vec<Vec<(f32, IrSegEasing)>> = Vec::new();
        ga.for_each_keyframe_list(&mut |list| kf_lists.push(list.to_vec()));
        let refs: Vec<&[(f32, IrSegEasing)]> = kf_lists.iter().map(Vec::as_slice).collect();
        let knots = self.collect_sample_knots(&refs, time_offset, time_stretch, true);

        let mut ir_kfs: Vec<IrKeyframe> = Vec::with_capacity(knots.len());
        let mut initial_cmds: Option<Vec<IrPathCmd>> = None;
        for knot in &knots {
            let mut cmds = Vec::new();
            ga.append_fixed_topology_cmds(knot.local_frame, &mut cmds);
            let cmds = orient(cmds)?;
            if let Some(prev_kf) = ir_kfs.last_mut()
                && let IrTrackValue::PathCmds(prev_cmds) = &prev_kf.value
                && (prev_cmds.len() != cmds.len() || !cmds_tags_match(prev_cmds, &cmds))
            {
                prev_kf.easing = IrSegEasing::Discrete;
            }
            if initial_cmds.is_none() {
                initial_cmds = Some(cmds.clone());
            }
            let prev_disc = ir_kfs
                .last()
                .is_some_and(|k: &IrKeyframe| matches!(k.easing, IrSegEasing::Discrete));
            ir_kfs.push(IrKeyframe {
                time_ms: self.u_to_ms(f64::from(knot.u), prev_disc),
                value: IrTrackValue::PathCmds(cmds),
                easing: if knot.is_pre_jump {
                    IrSegEasing::Discrete
                } else {
                    IrSegEasing::Linear
                },
            });
        }
        Some((IrGeom::Path(initial_cmds?), Some(ir_kfs)))
    }

    pub(super) fn build_compound_fill_geom(
        &mut self,
        scope_geoms: &[LoweredGeom],
        time_offset: f32,
        time_stretch: f32,
    ) -> Option<(IrGeom, Option<Vec<IrKeyframe>>)> {
        let all_static = scope_geoms
            .iter()
            .all(|g| g.morph.is_none() && g.geom_anim.is_none());
        if all_static || self.duration <= 1e-4 {
            let mut cmds = Vec::new();
            for g in scope_geoms {
                let start_idx = cmds.len();
                append_geom_as_path_cmds(&g.geom, &mut cmds);
                if g.ccw {
                    let rev = reverse_path_cmds(&cmds[start_idx..]);
                    cmds.truncate(start_idx);
                    cmds.extend(rev);
                }
            }
            if cmds.len() > MAX_CMDS {
                self.payload_too_large = true;
                return None;
            }
            return Some((IrGeom::Path(cmds), None));
        }

        // Animated compound fill: sample fixed-topology combined subpaths across composition-window
        // knots (preserving exact source frames and discrete holds without re-reversing in clip).
        let mut kf_lists: Vec<Vec<(f32, IrSegEasing)>> = Vec::new();
        for g in scope_geoms {
            if let Some(kfs) = &g.morph {
                kf_lists.push(kfs.iter().map(|k| (k.frame, k.easing)).collect());
            }
            if let Some(ga) = &g.geom_anim {
                ga.for_each_keyframe_list(&mut |list| kf_lists.push(list.to_vec()));
            }
        }
        let refs: Vec<&[(f32, IrSegEasing)]> = kf_lists.iter().map(Vec::as_slice).collect();
        let knots = self.collect_sample_knots(&refs, time_offset, time_stretch, true);

        let mut ir_kfs = Vec::with_capacity(knots.len());
        let mut expected_len: Option<usize> = None;
        let mut initial_cmds: Option<Vec<IrPathCmd>> = None;
        for knot in &knots {
            let lf = knot.local_frame;
            let mut combined = Vec::new();
            for g in scope_geoms {
                let start_idx = combined.len();
                if let Some(kfs) = &g.morph {
                    if let Some(cmds) = eval_morphed_path_cmds(kfs, lf) {
                        combined.extend(cmds);
                    }
                } else if let Some(ga) = &g.geom_anim {
                    ga.append_fixed_topology_cmds(lf, &mut combined);
                } else {
                    append_geom_as_path_cmds(&g.geom, &mut combined);
                }
                if g.ccw {
                    let rev = reverse_path_cmds(&combined[start_idx..]);
                    combined.truncate(start_idx);
                    combined.extend(rev);
                }
            }
            if combined.len() > MAX_CMDS {
                return None;
            }
            if let Some(exp) = expected_len {
                if combined.len() != exp {
                    return None;
                }
            } else {
                expected_len = Some(combined.len());
            }
            if initial_cmds.is_none() {
                initial_cmds = Some(combined.clone());
            }
            let prev_disc = ir_kfs
                .last()
                .is_some_and(|k: &IrKeyframe| matches!(k.easing, IrSegEasing::Discrete));
            ir_kfs.push(IrKeyframe {
                time_ms: self.u_to_ms(f64::from(knot.u), prev_disc),
                value: IrTrackValue::PathCmds(combined),
                easing: if knot.is_pre_jump {
                    IrSegEasing::Discrete
                } else {
                    IrSegEasing::Linear
                },
            });
        }

        let initial = initial_cmds?;
        Some((IrGeom::Path(initial), Some(ir_kfs)))
    }

    pub(super) fn lower_lottie_gradient(&mut self, item: &Value) -> Option<u16> {
        let gtype = item.get("t").and_then(Value::as_i64).unwrap_or(1);
        let start = parse_vec2_prop(item.get("s"), [0.0, 0.0]).initial();
        let end = parse_vec2_prop(item.get("e"), [100.0, 0.0]).initial();
        let g = item.get("g")?.as_object()?;
        let raw_stop_count = g.get("p").and_then(Value::as_u64).unwrap_or(0);
        let Ok(stop_count) = usize::try_from(raw_stop_count) else {
            return None;
        };
        if stop_count == 0 || stop_count > MAX_STOPS {
            return None;
        }
        let k_raw = g.get("k")?.get("k").or_else(|| g.get("k"))?.as_array()?;
        // Handle both static stop arrays and animated gradient keyframes (use first keyframe's `s`).
        let k_arr = if k_raw.first().and_then(Value::as_object).is_some() {
            k_raw.first()?.get("s")?.as_array()?
        } else {
            k_raw
        };
        let vals: Vec<f32> = k_arr.iter().filter_map(f32_from_val).collect();
        let needed = stop_count.checked_mul(4)?;
        if vals.len() < needed {
            return None;
        }

        let mut rgb_stops: Vec<(f32, [f32; 3])> = Vec::with_capacity(stop_count);
        for i in 0..stop_count {
            let off = vals[i * 4].clamp(0.0, 1.0);
            let r = lottie_channel_to_u8(vals[i * 4 + 1]) as f32;
            let g_c = lottie_channel_to_u8(vals[i * 4 + 2]) as f32;
            let b = lottie_channel_to_u8(vals[i * 4 + 3]) as f32;
            rgb_stops.push((off, [r, g_c, b]));
        }
        rgb_stops.sort_by(|a, b| a.0.total_cmp(&b.0));

        // Parse optional trailing alpha stops `[offset, alpha, ...]` and merge all stop offsets.
        let alpha_vals = &vals[stop_count * 4..];
        let mut alpha_stops: Vec<(f32, f32)> = Vec::new();
        for pair in alpha_vals.as_chunks::<2>().0 {
            alpha_stops.push((pair[0].clamp(0.0, 1.0), pair[1].clamp(0.0, 1.0)));
        }
        alpha_stops.sort_by(|a, b| a.0.total_cmp(&b.0));

        let mut offsets: Vec<f32> = rgb_stops
            .iter()
            .map(|s| s.0)
            .chain(alpha_stops.iter().map(|s| s.0))
            .collect();
        offsets.sort_by(|a, b| a.total_cmp(b));
        offsets.dedup_by(|a, b| (*a - *b).abs() < 1e-4);
        if offsets.len() > MAX_STOPS {
            let n = offsets.len();
            let subsampled: Vec<f32> = (0..MAX_STOPS)
                .map(|i| offsets[i * (n - 1) / (MAX_STOPS - 1)])
                .collect();
            offsets = subsampled;
        }

        let mut stops = Vec::with_capacity(offsets.len().min(MAX_STOPS));
        let last_idx = offsets.len().saturating_sub(1);
        for (idx, off) in offsets.iter().copied().enumerate() {
            if stops.len() >= MAX_STOPS {
                break;
            }
            // Reserve the last slot for the final endpoint stop so hard-stop expansion never drops it.
            if idx < last_idx && stops.len() + 1 == MAX_STOPS {
                continue;
            }
            let [rl, gl, bl] = sample_rgb_stops_side(&rgb_stops, off, false);
            let op_l = sample_alpha_stops_side(&alpha_stops, off, false);
            let [rr, gr, br] = sample_rgb_stops_side(&rgb_stops, off, true);
            let op_r = sample_alpha_stops_side(&alpha_stops, off, true);
            stops.push(IrGradientStop {
                offset: off,
                color: IrColor::rgba(rl, gl, bl, 255),
                opacity: op_l,
            });
            let reserved_for_end = usize::from(idx < last_idx);
            if ([rl, gl, bl] != [rr, gr, br] || (op_l - op_r).abs() > 1e-4)
                && stops.len() + reserved_for_end < MAX_STOPS
            {
                stops.push(IrGradientStop {
                    offset: off,
                    color: IrColor::rgba(rr, gr, br, 255),
                    opacity: op_r,
                });
            }
        }

        let kind = if gtype == 2 {
            let dx = end[0] - start[0];
            let dy = end[1] - start[1];
            let r = dx.d_hypot(dy).max(1e-4);
            let h = parse_scalar_prop(item.get("h"), 0.0).initial();
            let a = parse_scalar_prop(item.get("a"), 0.0).initial();
            let (fx, fy) = if h.abs() > 1e-4 {
                let theta = dy.d_atan2(dx) + a.to_radians();
                let fd = (h * 0.01).clamp(-0.99, 0.99) * r;
                (start[0] + fd * theta.d_cos(), start[1] + fd * theta.d_sin())
            } else {
                (start[0], start[1])
            };
            IrGradientKind::Radial {
                cx: start[0],
                cy: start[1],
                r,
                fx,
                fy,
            }
        } else {
            IrGradientKind::Linear {
                x1: start[0],
                y1: start[1],
                x2: end[0],
                y2: end[1],
            }
        };

        let id = self.gradients.len() as u16;
        self.gradients.push(IrGradient {
            kind,
            user_space_on_use: true,
            spread: IrSpreadMethod::Pad,
            transform: IDENTITY_TRANSFORM,
            stops,
        });
        Some(id)
    }
}
