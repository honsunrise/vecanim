use super::parsers::*;
use super::props::*;
use super::trim_and_tracks::*;
use super::*;

impl LowerCtx {
    pub(super) fn lower_shape_items(
        &mut self,
        items: &[Value],
        time_offset: f32,
        time_stretch: f32,
        depth: u8,
    ) -> Vec<TreeNode> {
        self.lower_shape_items_inner(items, None, time_offset, time_stretch, depth)
    }

    pub(super) fn lower_shape_items_inner(
        &mut self,
        items: &[Value],
        inherited_trim: Option<&TrimSpec>,
        time_offset: f32,
        time_stretch: f32,
        depth: u8,
    ) -> Vec<TreeNode> {
        if depth > MAX_TREE_DEPTH {
            return Vec::new();
        }

        // Handle Lottie Repeater (`ty: "rp"`) modifiers: duplicate all preceding items in the
        // group with cumulative repeater transform and start/end opacity interpolation.
        if let Some(rp_idx) = items.iter().rposition(|it| {
            it.get("hd").and_then(Value::as_bool) != Some(true)
                && it.get("ty").and_then(Value::as_str) == Some("rp")
        }) {
            return self.lower_shape_items_with_repeater(
                items,
                rp_idx,
                inherited_trim,
                time_offset,
                time_stretch,
                depth,
            );
        }

        enum StageItem<'a> {
            Subgroup {
                sub_items: &'a [Value],
                tr_val: Option<&'a Value>,
                item_idx: usize,
            },
            Paint {
                spec: PaintSpec,
                geom_count: usize,
                subgroup_count: usize,
                merge_op: Option<(i64, usize)>,
            },
        }

        let mut geoms: Vec<LoweredGeom> = Vec::new();
        let mut geom_item_indices: Vec<usize> = Vec::new();
        let mut subgroups: Vec<(&[Value], Option<&Value>)> = Vec::new();
        let mut subgroup_item_indices: Vec<usize> = Vec::new();
        let mut trims: Vec<TrimSpec> = Vec::new();
        let mut active_merge_op: Option<(i64, usize)> = None;
        let mut stage_items: Vec<StageItem<'_>> = Vec::new();

        // In Lottie, items in a group are stacked top-to-bottom:
        // geometry items and subgroups accumulate shapes, `tm` trims shapes, and each
        // `fl`/`st`/`gf`/`gs` paints all geometry items (including preceding subgroups) above it.
        for (item_idx, item) in items.iter().enumerate() {
            if item.get("hd").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let Some(ty) = item.get("ty").and_then(Value::as_str) else {
                continue;
            };
            match ty {
                "gr" => {
                    if let Some(sub_items) = item.get("it").and_then(Value::as_array) {
                        let tr_val = sub_items
                            .iter()
                            .find(|it| it.get("ty").and_then(Value::as_str) == Some("tr"));
                        if let Some(mut flat) = try_flatten_subgroup_geoms(
                            sub_items.as_slice(),
                            tr_val,
                            IDENTITY_TRANSFORM,
                            depth + 1,
                        ) {
                            geom_item_indices.resize(geom_item_indices.len() + flat.len(), item_idx);
                            geoms.append(&mut flat);
                        } else {
                            subgroups.push((sub_items.as_slice(), tr_val));
                            subgroup_item_indices.push(item_idx);
                        }
                        stage_items.push(StageItem::Subgroup {
                            sub_items: sub_items.as_slice(),
                            tr_val,
                            item_idx,
                        });
                    }
                },
                "sh" | "rc" | "el" | "sr" => {
                    if let Some(g) = parse_shape_geom_item(ty, item) {
                        geoms.push(g);
                        geom_item_indices.push(item_idx);
                    }
                },
                "mm" => {
                    let mm = item.get("mm").and_then(Value::as_i64).unwrap_or(1);
                    active_merge_op = Some((mm, item_idx));
                },
                "tm" => {
                    trims.push(TrimSpec {
                        start: parse_scalar_prop(item.get("s"), 0.0),
                        end: parse_scalar_prop(item.get("e"), 100.0),
                        offset: parse_scalar_prop(item.get("o"), 0.0),
                        individually: item.get("m").and_then(Value::as_i64) == Some(2),
                        geom_count: geoms.len(),
                        subgroup_count: subgroups.len(),
                        item_idx,
                        ext_before_geoms: Vec::new(),
                        ext_after_geoms: Vec::new(),
                    });
                },
                "fl" => {
                    let c = parse_color_prop(item.get("c"));
                    let o = parse_scalar_prop(item.get("o"), 100.0);
                    let even_odd = item.get("r").and_then(Value::as_i64) == Some(2);
                    stage_items.push(StageItem::Paint {
                        spec: PaintSpec::Fill {
                            color: c,
                            opacity: o,
                            even_odd,
                        },
                        geom_count: geoms.len(),
                        subgroup_count: subgroups.len(),
                        merge_op: active_merge_op,
                    });
                },
                "st" => {
                    self.has_stroke = true;
                    let c = parse_color_prop(item.get("c"));
                    let o = parse_scalar_prop(item.get("o"), 100.0);
                    let w = parse_scalar_prop(item.get("w"), 1.0);
                    let cap = match item.get("lc").and_then(Value::as_i64) {
                        Some(2) => IrLineCap::Round,
                        Some(3) => IrLineCap::Square,
                        _ => IrLineCap::Butt,
                    };
                    let join = match item.get("lj").and_then(Value::as_i64) {
                        Some(2) => IrLineJoin::Round,
                        Some(3) => IrLineJoin::Bevel,
                        _ => IrLineJoin::Miter,
                    };
                    let ml = f32_field(item.get("ml")).unwrap_or(4.0).max(1.0);
                    let (dasharray, dashoffset) = parse_lottie_dashes(item.get("d"));
                    stage_items.push(StageItem::Paint {
                        spec: PaintSpec::Stroke {
                            color: c,
                            opacity: o,
                            width: w,
                            cap,
                            join,
                            miter_limit: ml,
                            dasharray,
                            dashoffset,
                        },
                        geom_count: geoms.len(),
                        subgroup_count: subgroups.len(),
                        merge_op: active_merge_op,
                    });
                },
                "gf" => {
                    if let Some(gid) = self.lower_lottie_gradient(item) {
                        let o = parse_scalar_prop(item.get("o"), 100.0);
                        let even_odd = item.get("r").and_then(Value::as_i64) == Some(2);
                        stage_items.push(StageItem::Paint {
                            spec: PaintSpec::GradFill {
                                grad_id: gid,
                                opacity: o,
                                even_odd,
                            },
                            geom_count: geoms.len(),
                            subgroup_count: subgroups.len(),
                            merge_op: active_merge_op,
                        });
                    }
                },
                "gs" => {
                    self.has_stroke = true;
                    if let Some(gid) = self.lower_lottie_gradient(item) {
                        let o = parse_scalar_prop(item.get("o"), 100.0);
                        let w = parse_scalar_prop(item.get("w"), 1.0);
                        let cap = match item.get("lc").and_then(Value::as_i64) {
                            Some(2) => IrLineCap::Round,
                            Some(3) => IrLineCap::Square,
                            _ => IrLineCap::Butt,
                        };
                        let join = match item.get("lj").and_then(Value::as_i64) {
                            Some(2) => IrLineJoin::Round,
                            Some(3) => IrLineJoin::Bevel,
                            _ => IrLineJoin::Miter,
                        };
                        let ml = f32_field(item.get("ml")).unwrap_or(4.0).max(1.0);
                        let (dasharray, dashoffset) = parse_lottie_dashes(item.get("d"));
                        stage_items.push(StageItem::Paint {
                            spec: PaintSpec::GradStroke {
                                grad_id: gid,
                                opacity: o,
                                width: w,
                                cap,
                                join,
                                miter_limit: ml,
                                dasharray,
                                dashoffset,
                            },
                            geom_count: geoms.len(),
                            subgroup_count: subgroups.len(),
                            merge_op: active_merge_op,
                        });
                    }
                },
                _ => {},
            }
        }

        if let Some(it) = inherited_trim {
            trims.push(TrimSpec {
                start: it.start.clone(),
                end: it.end.clone(),
                offset: it.offset.clone(),
                individually: it.individually,
                geom_count: geoms.len(),
                subgroup_count: subgroups.len(),
                item_idx: usize::MAX,
                ext_before_geoms: it.ext_before_geoms.clone(),
                ext_after_geoms: it.ext_after_geoms.clone(),
            });
        }

        // Precompute sibling item geometries (direct shapes + subgroups, without double-counting)
        // for outer `m: 2` (individually) trims so animated sibling path lengths update live per frame.
        let mut item_geoms: Vec<(usize, Vec<LoweredGeom>)> = Vec::new();
        for (idx, item) in items.iter().enumerate() {
            if item.get("hd").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let Some(ty) = item.get("ty").and_then(Value::as_str) else {
                continue;
            };
            let mut sub_g = Vec::new();
            if ty == "gr" {
                if let Some(sub) = item.get("it").and_then(Value::as_array) {
                    collect_shape_items_geoms(sub, 0, &mut sub_g);
                }
            } else if let Some(g) = parse_shape_geom_item(ty, item) {
                sub_g.push(g);
            }
            if !sub_g.is_empty() {
                item_geoms.push((idx, sub_g));
            }
        }

        // Lottie renders shape items in reverse order (last item in array is at bottom).
        let mut out = Vec::new();

        for stage_item in stage_items.into_iter().rev() {
            let (paint, geom_count, subgroup_count, merge_op) = match stage_item {
                StageItem::Subgroup {
                    sub_items,
                    tr_val,
                    item_idx,
                } => {
                    let base_trim = compose_effective_trim_for_pred(&trims, |tm| item_idx < tm.item_idx)
                        .or_else(|| inherited_trim.map(std::borrow::Cow::Borrowed));
                    let scoped_trim_owned: Option<TrimSpec> = base_trim.as_deref().and_then(|tm| {
                        if !tm.individually {
                            return None;
                        }
                        let mut before_geoms = tm.ext_before_geoms.clone();
                        let mut after_geoms = tm.ext_after_geoms.clone();
                        for (si_idx, sgeoms) in &item_geoms {
                            if *si_idx < tm.item_idx {
                                if *si_idx < item_idx {
                                    before_geoms.extend(sgeoms.iter().cloned());
                                } else if *si_idx > item_idx {
                                    after_geoms.extend(sgeoms.iter().cloned());
                                }
                            }
                        }
                        if !before_geoms.is_empty() || !after_geoms.is_empty() {
                            let mut cloned = tm.clone();
                            cloned.ext_before_geoms = before_geoms;
                            cloned.ext_after_geoms = after_geoms;
                            Some(cloned)
                        } else {
                            None
                        }
                    });
                    let eff_trim = scoped_trim_owned.as_ref().or(base_trim.as_deref());
                    let children = self.lower_shape_items_inner(
                        sub_items,
                        eff_trim,
                        time_offset,
                        time_stretch,
                        depth + 1,
                    );
                    if !children.is_empty() {
                        let gid = self.alloc_prov_id();
                        let (transform, opacity) =
                            self.lower_transform(gid, tr_val, time_offset, time_stretch, true);
                        out.push(TreeNode {
                            prov_id: gid,
                            kind: TreeKind::Group {
                                transform,
                                opacity,
                                visible: true,
                                clip_id: None,
                                mask_id: None,
                                children,
                            },
                        });
                    }
                    continue;
                },
                StageItem::Paint {
                    spec,
                    geom_count,
                    subgroup_count,
                    merge_op,
                } => (spec, geom_count, subgroup_count, merge_op),
            };
            // When a shared outer fill paints both sibling geometry and animated-transform
            // subgroups (or when a parent gradient fill paints even a single animated subgroup),
            // flatten animated subgroups into world-space paths so fill-rule evaluation,
            // Merge Paths (`mm`), and parent-space gradient coordinates remain exact.
            let merged_fill_with_subgroups =
                if matches!(paint, PaintSpec::Fill { .. } | PaintSpec::GradFill { .. })
                    && subgroup_count > 0
                    && (geom_count > 0
                        || subgroup_count > 1
                        || matches!(paint, PaintSpec::GradFill { .. })
                        || merge_op.is_some())
                {
                    let mut entries: Vec<(usize, LoweredGeom)> = Vec::new();
                    for (g, &idx) in geoms[..geom_count].iter().zip(&geom_item_indices[..geom_count]) {
                        entries.push((idx, g.clone()));
                    }
                    let mut all_ok = true;
                    for (sg_idx, &(sub_items, tr_val)) in subgroups[..subgroup_count].iter().enumerate() {
                        let sg_item_idx = subgroup_item_indices[sg_idx];
                        if let Some(sub_geoms) = self.flatten_animated_subgroup_geoms(
                            sub_items,
                            tr_val,
                            time_offset,
                            time_stretch,
                            depth + 1,
                        ) {
                            for g in sub_geoms {
                                entries.push((sg_item_idx, g));
                            }
                        } else {
                            all_ok = false;
                            break;
                        }
                    }
                    if all_ok {
                        entries.sort_by_key(|(idx, _)| *idx);
                        let max_entry_idx = entries.last().map_or(0, |(idx, _)| *idx);
                        let mut remapped_trims: Vec<TrimSpec> = Vec::with_capacity(trims.len());
                        for tm in &trims {
                            let count = entries.iter().filter(|(idx, _)| *idx < tm.item_idx).count();
                            let mut cloned = tm.clone();
                            cloned.geom_count = count;
                            if cloned.individually {
                                for (si_idx, sgeoms) in &item_geoms {
                                    if *si_idx < tm.item_idx && *si_idx > max_entry_idx {
                                        cloned.ext_after_geoms.extend(sgeoms.iter().cloned());
                                    }
                                }
                            }
                            remapped_trims.push(cloned);
                        }
                        let combined_indices: Vec<usize> = entries.iter().map(|(idx, _)| *idx).collect();
                        let combined_geoms: Vec<LoweredGeom> = entries.into_iter().map(|(_, g)| g).collect();
                        Some((combined_geoms, combined_indices, remapped_trims))
                    } else {
                        None
                    }
                } else {
                    None
                };
            // Unified Merge Paths (`mm: 2..=5`) handling for fills (both direct geometry and
            // flattened animated subgroups), scoped strictly to geometry appearing BEFORE `mm`.
            if matches!(paint, PaintSpec::Fill { .. } | PaintSpec::GradFill { .. })
                && let Some((mm_mode, mm_idx)) = merge_op
                && matches!(mm_mode, 2..=5)
            {
                let (scope_geoms, scope_indices, scope_trims): (Vec<LoweredGeom>, Vec<usize>, Vec<TrimSpec>) =
                    if let Some((cg, ci, ct)) = &merged_fill_with_subgroups {
                        (cg.clone(), ci.clone(), ct.clone())
                    } else if subgroup_count == 0 {
                        (
                            geoms[..geom_count].to_vec(),
                            geom_item_indices[..geom_count].to_vec(),
                            trims.clone(),
                        )
                    } else {
                        (Vec::new(), Vec::new(), Vec::new())
                    };
                let mm_count = scope_indices.iter().filter(|&&idx| idx < mm_idx).count();
                if mm_count >= 2 && !scope_geoms.is_empty() {
                    let before_geoms = &scope_geoms[..mm_count];
                    let after_geoms = &scope_geoms[mm_count..];
                    match mm_mode {
                        5 => {
                            let mut eo_paint = paint.clone();
                            match &mut eo_paint {
                                PaintSpec::Fill { even_odd, .. } | PaintSpec::GradFill { even_odd, .. } => {
                                    *even_odd = true
                                },
                                _ => {},
                            }
                            self.paint_scope_geoms(
                                &eo_paint,
                                before_geoms,
                                &scope_geoms,
                                &scope_trims,
                                time_offset,
                                time_stretch,
                                &mut out,
                            );
                        },
                        2 => {
                            // Merge Paths Add (union): paint each closed path individually so
                            // opposite-winding subpaths union instead of canceling out, lifting
                            // semi-transparent fill opacity onto a shared compositing group.
                            let lifted_op = match &paint {
                                PaintSpec::Fill { opacity, .. } | PaintSpec::GradFill { opacity, .. }
                                    if opacity.is_animated() || opacity.initial() < 99.99 =>
                                {
                                    Some(opacity.clone())
                                },
                                _ => None,
                            };
                            let mut opaque_paint = paint.clone();
                            if lifted_op.is_some() {
                                match &mut opaque_paint {
                                    PaintSpec::Fill { opacity, .. } | PaintSpec::GradFill { opacity, .. } => {
                                        *opacity = ScalarProp {
                                            static_val: 100.0,
                                            keyframes: Vec::new(),
                                        };
                                    },
                                    _ => {},
                                }
                            }
                            let mut union_nodes = Vec::new();
                            for k in 0..mm_count {
                                self.paint_scope_geoms(
                                    &opaque_paint,
                                    &before_geoms[k..k + 1],
                                    &scope_geoms,
                                    &scope_trims,
                                    time_offset,
                                    time_stretch,
                                    &mut union_nodes,
                                );
                            }
                            if let Some(orig_op) = lifted_op
                                && !union_nodes.is_empty()
                            {
                                let gid = self.alloc_prov_id();
                                if let Some(tr) = self.build_scalar_track(
                                    gid,
                                    IrChannel::Opacity,
                                    &orig_op,
                                    0.01,
                                    time_offset,
                                    time_stretch,
                                ) {
                                    self.tracks.push(tr);
                                }
                                out.push(TreeNode {
                                    prov_id: gid,
                                    kind: TreeKind::Group {
                                        transform: IDENTITY_TRANSFORM,
                                        opacity: (orig_op.initial() * 0.01).clamp(0.0, 1.0),
                                        visible: true,
                                        clip_id: None,
                                        mask_id: None,
                                        children: union_nodes,
                                    },
                                });
                            } else {
                                out.extend(union_nodes);
                            }
                        },
                        3 | 4 => {
                            let mut base_nodes = Vec::new();
                            self.paint_scope_geoms(
                                &paint,
                                &before_geoms[..1],
                                &scope_geoms,
                                &scope_trims,
                                time_offset,
                                time_stretch,
                                &mut base_nodes,
                            );
                            if !base_nodes.is_empty() {
                                let mask_paint = PaintSpec::Fill {
                                    color: ColorProp {
                                        static_val: IrColor::rgba(255, 255, 255, 255),
                                        keyframes: Vec::new(),
                                    },
                                    opacity: ScalarProp {
                                        static_val: 100.0,
                                        keyframes: Vec::new(),
                                    },
                                    even_odd: false,
                                };
                                if mm_mode == 3 && self.masks.len() < MAX_NODES {
                                    let mut sub_nodes = Vec::new();
                                    for k in 1..mm_count {
                                        self.paint_scope_geoms(
                                            &mask_paint,
                                            &before_geoms[k..k + 1],
                                            &scope_geoms,
                                            &scope_trims,
                                            time_offset,
                                            time_stretch,
                                            &mut sub_nodes,
                                        );
                                    }
                                    if !sub_nodes.is_empty() {
                                        let mid = self.masks.len() as u16;
                                        self.masks.push(PendingMask {
                                            alpha_mask: true,
                                            inverted: true,
                                            children: sub_nodes,
                                        });
                                        let gid = self.alloc_prov_id();
                                        out.push(TreeNode {
                                            prov_id: gid,
                                            kind: TreeKind::Group {
                                                transform: IDENTITY_TRANSFORM,
                                                opacity: 1.0,
                                                visible: true,
                                                clip_id: None,
                                                mask_id: Some(mid),
                                                children: base_nodes,
                                            },
                                        });
                                    } else {
                                        out.extend(base_nodes);
                                    }
                                } else {
                                    let mut cur_nodes = base_nodes;
                                    for k in 1..mm_count {
                                        if self.masks.len() >= MAX_NODES {
                                            break;
                                        }
                                        let mut inter_nodes = Vec::new();
                                        self.paint_scope_geoms(
                                            &mask_paint,
                                            &before_geoms[k..k + 1],
                                            &scope_geoms,
                                            &scope_trims,
                                            time_offset,
                                            time_stretch,
                                            &mut inter_nodes,
                                        );
                                        if inter_nodes.is_empty() {
                                            cur_nodes.clear();
                                            break;
                                        }
                                        let mid = self.masks.len() as u16;
                                        self.masks.push(PendingMask {
                                            alpha_mask: true,
                                            inverted: false,
                                            children: inter_nodes,
                                        });
                                        let gid = self.alloc_prov_id();
                                        cur_nodes = vec![TreeNode {
                                            prov_id: gid,
                                            kind: TreeKind::Group {
                                                transform: IDENTITY_TRANSFORM,
                                                opacity: 1.0,
                                                visible: true,
                                                clip_id: None,
                                                mask_id: Some(mid),
                                                children: cur_nodes,
                                            },
                                        }];
                                    }
                                    out.extend(cur_nodes);
                                }
                            }
                        },
                        _ => {},
                    }
                    if !after_geoms.is_empty() {
                        self.paint_scope_geoms(
                            &paint,
                            after_geoms,
                            &scope_geoms,
                            &scope_trims,
                            time_offset,
                            time_stretch,
                            &mut out,
                        );
                    }
                    continue;
                }
            }
            if let Some((combined_geoms, _, remapped_trims)) = merged_fill_with_subgroups {
                self.paint_scope_geoms(
                    &paint,
                    &combined_geoms,
                    &combined_geoms,
                    &remapped_trims,
                    time_offset,
                    time_stretch,
                    &mut out,
                );
                continue;
            }
            // When an outer stroke paints animated-transform subgroups, flatten those subgroups
            // into world-space animated paths BEFORE deciding opacity hoisting so a single
            // animated subgroup containing multiple overlapping shapes still lifts semi-transparent
            // stroke opacity onto a shared compositing group.
            let flattened_stroke_scope =
                if matches!(paint, PaintSpec::Stroke { .. } | PaintSpec::GradStroke { .. })
                    && subgroup_count > 0
                {
                    let mut entries: Vec<(usize, LoweredGeom)> = Vec::new();
                    for (g, &idx) in geoms[..geom_count].iter().zip(&geom_item_indices[..geom_count]) {
                        entries.push((idx, g.clone()));
                    }
                    let mut all_ok = true;
                    for (sg_idx, &(sub_items, tr_val)) in subgroups[..subgroup_count].iter().enumerate() {
                        let sg_item_idx = subgroup_item_indices[sg_idx];
                        if let Some(sub_geoms) = self.flatten_animated_subgroup_geoms(
                            sub_items,
                            tr_val,
                            time_offset,
                            time_stretch,
                            depth + 1,
                        ) {
                            for g in sub_geoms {
                                entries.push((sg_item_idx, g));
                            }
                        } else {
                            all_ok = false;
                            break;
                        }
                    }
                    if all_ok {
                        entries.sort_by_key(|(idx, _)| *idx);
                        let max_entry_idx = entries.last().map_or(0, |(idx, _)| *idx);
                        let mut remapped_trims: Vec<TrimSpec> = Vec::with_capacity(trims.len());
                        for tm in &trims {
                            let count = entries.iter().filter(|(idx, _)| *idx < tm.item_idx).count();
                            let mut cloned = tm.clone();
                            cloned.geom_count = count;
                            if cloned.individually {
                                for (si_idx, sgeoms) in &item_geoms {
                                    if *si_idx < tm.item_idx && *si_idx > max_entry_idx {
                                        cloned.ext_after_geoms.extend(sgeoms.iter().cloned());
                                    }
                                }
                            }
                            remapped_trims.push(cloned);
                        }
                        let combined_geoms: Vec<LoweredGeom> = entries.into_iter().map(|(_, g)| g).collect();
                        Some((combined_geoms, remapped_trims))
                    } else {
                        None
                    }
                } else {
                    None
                };
            // When a single semi-transparent stroke paints multiple shapes/subgroups, lift its
            // opacity onto a shared compositing group so overlapping strokes do not double-blend.
            let effective_stroke_items = match &flattened_stroke_scope {
                Some((combined, _)) => combined.len(),
                None => geom_count + subgroup_count,
            };
            let lifted_stroke_opacity = if effective_stroke_items > 1 {
                match &paint {
                    PaintSpec::Stroke { opacity, .. } | PaintSpec::GradStroke { opacity, .. }
                        if opacity.is_animated() || opacity.initial() < 99.99 =>
                    {
                        Some(opacity.clone())
                    },
                    _ => None,
                }
            } else {
                None
            };
            let (eff_paint, target_out, mut lifted_children) = if lifted_stroke_opacity.is_some() {
                let mut opaque_paint = paint.clone();
                match &mut opaque_paint {
                    PaintSpec::Stroke { opacity, .. } | PaintSpec::GradStroke { opacity, .. } => {
                        *opacity = ScalarProp {
                            static_val: 100.0,
                            keyframes: Vec::new(),
                        };
                    },
                    _ => {},
                }
                (opaque_paint, true, Vec::new())
            } else {
                (paint, false, Vec::new())
            };
            let dst = if target_out {
                &mut lifted_children
            } else {
                &mut out
            };
            if let Some((combined_geoms, remapped_trims)) = flattened_stroke_scope {
                self.paint_scope_geoms(
                    &eff_paint,
                    &combined_geoms,
                    &combined_geoms,
                    &remapped_trims,
                    time_offset,
                    time_stretch,
                    dst,
                );
            } else {
                let has_m2_with_subgroups = trims.iter().any(|tm| {
                    tm.individually
                        && item_geoms.iter().any(|(si_idx, _)| {
                            *si_idx < tm.item_idx && !geom_item_indices[..geom_count].contains(si_idx)
                        })
                });
                if has_m2_with_subgroups
                    && matches!(eff_paint, PaintSpec::Stroke { .. } | PaintSpec::GradStroke { .. })
                {
                    for di in (0..geom_count).rev() {
                        let d_item_idx = geom_item_indices[di];
                        let mut per_trims: Vec<TrimSpec> = Vec::with_capacity(trims.len());
                        for tm in &trims {
                            if di >= tm.geom_count {
                                continue;
                            }
                            let mut cloned = tm.clone();
                            cloned.geom_count = 1;
                            if cloned.individually {
                                let mut before = cloned.ext_before_geoms.clone();
                                let mut after = cloned.ext_after_geoms.clone();
                                for (si_idx, sgeoms) in &item_geoms {
                                    if *si_idx < tm.item_idx {
                                        if *si_idx < d_item_idx {
                                            before.extend(sgeoms.iter().cloned());
                                        } else if *si_idx > d_item_idx {
                                            after.extend(sgeoms.iter().cloned());
                                        }
                                    }
                                }
                                cloned.ext_before_geoms = before;
                                cloned.ext_after_geoms = after;
                            }
                            per_trims.push(cloned);
                        }
                        self.paint_scope_geoms(
                            &eff_paint,
                            &geoms[di..di + 1],
                            &geoms[di..di + 1],
                            &per_trims,
                            time_offset,
                            time_stretch,
                            dst,
                        );
                    }
                } else {
                    self.paint_scope_geoms(
                        &eff_paint,
                        &geoms[..geom_count],
                        &geoms,
                        &trims,
                        time_offset,
                        time_stretch,
                        dst,
                    );
                }
                for (sg_idx, &(sub_items, tr_val)) in subgroups[..subgroup_count].iter().enumerate().rev() {
                    let sg_item_idx = subgroup_item_indices[sg_idx];
                    let base_outer_trim =
                        compose_effective_trim_for_pred(&trims, |tm| sg_idx < tm.subgroup_count);
                    let scoped_outer_trim: Option<TrimSpec> = base_outer_trim.as_deref().and_then(|tm| {
                        if !tm.individually {
                            return None;
                        }
                        let mut before_geoms = tm.ext_before_geoms.clone();
                        let mut after_geoms = tm.ext_after_geoms.clone();
                        for (si_idx, sgeoms) in &item_geoms {
                            if *si_idx < tm.item_idx {
                                if *si_idx < sg_item_idx {
                                    before_geoms.extend(sgeoms.iter().cloned());
                                } else if *si_idx > sg_item_idx {
                                    after_geoms.extend(sgeoms.iter().cloned());
                                }
                            }
                        }
                        if !before_geoms.is_empty() || !after_geoms.is_empty() {
                            let mut cloned = tm.clone();
                            cloned.ext_before_geoms = before_geoms;
                            cloned.ext_after_geoms = after_geoms;
                            Some(cloned)
                        } else {
                            None
                        }
                    });
                    let outer_trim = scoped_outer_trim.as_ref().or(base_outer_trim.as_deref());
                    if let Some(node) = self.lower_subgroup_with_outer_paint(
                        sub_items,
                        tr_val,
                        &eff_paint,
                        outer_trim,
                        time_offset,
                        time_stretch,
                        depth + 1,
                    ) {
                        dst.push(node);
                    }
                }
            }
            if let Some(orig_op) = lifted_stroke_opacity
                && !lifted_children.is_empty()
            {
                let gid = self.alloc_prov_id();
                if let Some(tr) = self.build_scalar_track(
                    gid,
                    IrChannel::Opacity,
                    &orig_op,
                    0.01,
                    time_offset,
                    time_stretch,
                ) {
                    self.tracks.push(tr);
                }
                out.push(TreeNode {
                    prov_id: gid,
                    kind: TreeKind::Group {
                        transform: IDENTITY_TRANSFORM,
                        opacity: (orig_op.initial() * 0.01).clamp(0.0, 1.0),
                        visible: true,
                        clip_id: None,
                        mask_id: None,
                        children: lifted_children,
                    },
                });
            }
        }

        out
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn lower_shape_items_with_repeater(
        &mut self,
        items: &[Value],
        rp_idx: usize,
        inherited_trim: Option<&TrimSpec>,
        time_offset: f32,
        time_stretch: f32,
        depth: u8,
    ) -> Vec<TreeNode> {
        let rp = &items[rp_idx];
        let copies_prop = parse_scalar_prop(rp.get("c"), 1.0);
        let offset_prop = parse_scalar_prop(rp.get("o"), 0.0);
        let composite_above = rp.get("m").and_then(Value::as_i64) == Some(2);
        let tr = rp.get("tr");
        let anchor = parse_vec2_prop(tr.and_then(|t| t.get("a")), [0.0, 0.0]);
        let (pos, pos_sep) = parse_position_prop(tr.and_then(|t| t.get("p")));
        let scale = parse_vec2_prop(tr.and_then(|t| t.get("s")), [100.0, 100.0]);
        let rot = parse_scalar_prop(tr.and_then(|t| t.get("r").or_else(|| t.get("rz"))), 0.0);
        let start_op = parse_scalar_prop(tr.and_then(|t| t.get("so")), 100.0);
        let end_op = parse_scalar_prop(tr.and_then(|t| t.get("eo")), 100.0);

        let mut max_c = copies_prop.initial();
        for kf in &copies_prop.keyframes {
            max_c = max_c.max(kf.value);
        }
        if copies_prop.is_animated() {
            let ck: Vec<(f32, IrSegEasing)> = copies_prop
                .keyframes
                .iter()
                .map(|k| (k.frame, k.easing))
                .collect();
            for knot in self.collect_sample_knots(&[&ck], time_offset, time_stretch, true) {
                max_c = max_c.max(copies_prop.eval_at_frame(knot.local_frame));
            }
        }
        let raw_max = max_c.ceil().max(0.0);
        if !raw_max.is_finite() || raw_max > MAX_NODES as f32 {
            self.payload_too_large = true;
            return Vec::new();
        }
        let max_copies = raw_max as usize;

        let before = &items[..rp_idx];
        let after = &items[rp_idx + 1..];
        let after_has_paint_or_trim = after.iter().any(|it| {
            it.get("hd").and_then(Value::as_bool) != Some(true)
                && matches!(it.get("ty").and_then(Value::as_str), Some("fl" | "st" | "gf" | "gs" | "tm"))
        });
        let repeated_items_owned: Vec<Value> = if after_has_paint_or_trim {
            let mut v = before.to_vec();
            for it in after {
                if it.get("hd").and_then(Value::as_bool) != Some(true)
                    && matches!(it.get("ty").and_then(Value::as_str), Some("fl" | "st" | "gf" | "gs" | "tm"))
                {
                    v.push(it.clone());
                }
            }
            v
        } else {
            Vec::new()
        };
        let repeated_slice: &[Value] = if after_has_paint_or_trim {
            &repeated_items_owned
        } else {
            before
        };

        let tf_animated = offset_prop.is_animated()
            || anchor.is_animated()
            || pos.is_animated()
            || pos_sep
                .as_ref()
                .is_some_and(|(px, py)| px.is_animated() || py.is_animated())
            || scale.is_animated()
            || rot.is_animated();
        let op_animated = copies_prop.is_animated() || start_op.is_animated() || end_op.is_animated();

        let eval_copy_mat = |copy_idx: usize, lf: f32| -> [f32; 6] {
            let k = copy_idx as f32 + offset_prop.eval_at_frame(lf);
            let a = anchor.eval_at_frame(lf);
            let p = match &pos_sep {
                Some((px, py)) => [px.eval_at_frame(lf), py.eval_at_frame(lf)],
                None => pos.eval_at_frame(lf),
            };
            let s = scale.eval_at_frame(lf);
            let r = rot.eval_at_frame(lf);
            let pow_signed = |base_pct: f32, exp: f32| -> f32 {
                let b = base_pct * 0.01;
                if b >= 0.0 {
                    b.d_powf(exp)
                } else {
                    let sign = if (exp.round() as i32).rem_euclid(2) != 0 {
                        -1.0
                    } else {
                        1.0
                    };
                    b.abs().d_powf(exp) * sign
                }
            };
            let sx = pow_signed(s[0], k) * 100.0;
            let sy = pow_signed(s[1], k) * 100.0;
            compose_lottie_matrix([p[0] * k + a[0], p[1] * k + a[1]], r * k, 0.0, 0.0, [sx, sy], a)
        };
        let eval_copy_op = |copy_idx: usize, lf: f32| -> f32 {
            let n = copies_prop.eval_at_frame(lf).max(0.0);
            let cov = (n - copy_idx as f32).clamp(0.0, 1.0);
            if cov <= 0.0 {
                return 0.0;
            }
            let frac = if n <= 1.0 {
                0.0
            } else {
                (copy_idx as f32 / (n - 1.0)).clamp(0.0, 1.0)
            };
            let so = start_op.eval_at_frame(lf);
            let eo = end_op.eval_at_frame(lf);
            ((so + (eo - so) * frac) * 0.01 * cov).clamp(0.0, 1.0)
        };

        let mut tf_kf_lists: Vec<Vec<(f32, IrSegEasing)>> = Vec::new();
        if tf_animated {
            for sp in [&offset_prop, &rot] {
                if sp.is_animated() {
                    tf_kf_lists.push(sp.keyframes.iter().map(|k| (k.frame, k.easing)).collect());
                }
            }
            for vp in [&anchor, &pos, &scale] {
                if vp.is_animated() {
                    tf_kf_lists.push(vp.sample_knot_pairs());
                }
            }
            if let Some((px, py)) = &pos_sep {
                if px.is_animated() {
                    tf_kf_lists.push(px.keyframes.iter().map(|k| (k.frame, k.easing)).collect());
                }
                if py.is_animated() {
                    tf_kf_lists.push(py.keyframes.iter().map(|k| (k.frame, k.easing)).collect());
                }
            }
        }
        let mut op_kf_lists: Vec<Vec<(f32, IrSegEasing)>> = Vec::new();
        if op_animated {
            for sp in [&copies_prop, &start_op, &end_op] {
                if sp.is_animated() {
                    op_kf_lists.push(sp.keyframes.iter().map(|k| (k.frame, k.easing)).collect());
                }
            }
        }

        let copy_order: Vec<usize> = if composite_above {
            (0..max_copies).collect()
        } else {
            (0..max_copies).rev().collect()
        };

        let mut out = Vec::with_capacity(max_copies + 2);
        // Items after `rp` in Lottie shape arrays sit below the repeated items, so emit them first.
        if !after.is_empty()
            && after.iter().any(|it| {
                it.get("hd").and_then(Value::as_bool) != Some(true)
                    && matches!(it.get("ty").and_then(Value::as_str), Some("gr" | "sh" | "rc" | "el" | "sr"))
            })
        {
            out.extend(self.lower_shape_items_inner(
                after,
                inherited_trim,
                time_offset,
                time_stretch,
                depth + 1,
            ));
        }
        for copy_idx in copy_order {
            if self.next_prov_id as usize >= MAX_NODES {
                self.payload_too_large = true;
                return Vec::new();
            }
            let children = self.lower_shape_items_inner(
                repeated_slice,
                inherited_trim,
                time_offset,
                time_stretch,
                depth + 1,
            );
            if children.is_empty() {
                continue;
            }
            let gid = self.alloc_prov_id();
            let init_f = self.comp_ip;
            let init_tf = eval_copy_mat(copy_idx, init_f);
            let init_op = eval_copy_op(copy_idx, init_f);

            if tf_animated && !tf_kf_lists.is_empty() {
                let refs: Vec<&[(f32, IrSegEasing)]> = tf_kf_lists.iter().map(Vec::as_slice).collect();
                let knots = self.collect_sample_knots(&refs, time_offset, time_stretch, true);
                if knots.len() >= 2 {
                    let mut ir_kfs = Vec::with_capacity(knots.len());
                    for k in &knots {
                        let prev_disc = ir_kfs
                            .last()
                            .is_some_and(|kf: &IrKeyframe| matches!(kf.easing, IrSegEasing::Discrete));
                        ir_kfs.push(IrKeyframe {
                            time_ms: self.u_to_ms(f64::from(k.u), prev_disc),
                            value: IrTrackValue::Mat6(eval_copy_mat(copy_idx, k.local_frame)),
                            easing: if k.is_pre_jump {
                                IrSegEasing::Discrete
                            } else {
                                IrSegEasing::Linear
                            },
                        });
                    }
                    if let Some(tr) = finalize_track(
                        gid,
                        IrChannel::Transform {
                            op: IrTransformOp::Matrix,
                            origin: [0.0, 0.0],
                            additive: false,
                        },
                        self.comp_timing(),
                        ir_kfs,
                    ) {
                        self.tracks.push(tr);
                    }
                }
            }
            if op_animated && !op_kf_lists.is_empty() {
                let refs: Vec<&[(f32, IrSegEasing)]> = op_kf_lists.iter().map(Vec::as_slice).collect();
                let knots = self.collect_sample_knots(&refs, time_offset, time_stretch, true);
                if knots.len() >= 2 {
                    let mut ir_kfs = Vec::with_capacity(knots.len());
                    for k in &knots {
                        let prev_disc = ir_kfs
                            .last()
                            .is_some_and(|kf: &IrKeyframe| matches!(kf.easing, IrSegEasing::Discrete));
                        ir_kfs.push(IrKeyframe {
                            time_ms: self.u_to_ms(f64::from(k.u), prev_disc),
                            value: IrTrackValue::Scalar(eval_copy_op(copy_idx, k.local_frame)),
                            easing: if k.is_pre_jump {
                                IrSegEasing::Discrete
                            } else {
                                IrSegEasing::Linear
                            },
                        });
                    }
                    if let Some(tr) = finalize_track(gid, IrChannel::Opacity, self.comp_timing(), ir_kfs) {
                        self.tracks.push(tr);
                    }
                }
            }
            out.push(TreeNode {
                prov_id: gid,
                kind: TreeKind::Group {
                    transform: init_tf,
                    opacity: init_op,
                    visible: true,
                    clip_id: None,
                    mask_id: None,
                    children,
                },
            });
        }
        out
    }

    pub(super) fn flatten_animated_subgroup_geoms(
        &mut self,
        sub_items: &[Value],
        tr_val: Option<&Value>,
        time_offset: f32,
        time_stretch: f32,
        depth: u8,
    ) -> Option<Vec<LoweredGeom>> {
        self.flatten_animated_subgroup_geoms_inner(
            sub_items,
            tr_val,
            time_offset,
            time_stretch,
            depth,
            false,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn flatten_animated_subgroup_geoms_inner(
        &mut self,
        sub_items: &[Value],
        tr_val: Option<&Value>,
        time_offset: f32,
        time_stretch: f32,
        depth: u8,
        ignore_self_opacity: bool,
        mut deferred_trims: Option<&mut Vec<TrimSpec>>,
    ) -> Option<Vec<LoweredGeom>> {
        if depth > MAX_TREE_DEPTH {
            return None;
        }
        if !ignore_self_opacity && let Some(ks) = tr_val {
            let op = parse_scalar_prop(ks.get("o"), 100.0);
            if op.is_animated() || (op.initial() * 0.01) < 0.9999 {
                return None;
            }
        }
        let mut raw_geoms: Vec<LoweredGeom> = Vec::new();
        let mut inner_trims: Vec<TrimSpec> = Vec::new();
        for item in sub_items {
            if item.get("hd").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let Some(ty) = item.get("ty").and_then(Value::as_str) else {
                continue;
            };
            match ty {
                "gr" => {
                    let nested = item.get("it").and_then(Value::as_array)?;
                    let nested_tr = nested
                        .iter()
                        .find(|it| it.get("ty").and_then(Value::as_str) == Some("tr"));
                    let mut nested_geoms = self.flatten_animated_subgroup_geoms(
                        nested.as_slice(),
                        nested_tr,
                        time_offset,
                        time_stretch,
                        depth + 1,
                    )?;
                    raw_geoms.append(&mut nested_geoms);
                },
                "sh" | "rc" | "el" | "sr" => {
                    if let Some(g) = parse_shape_geom_item(ty, item) {
                        raw_geoms.push(g);
                    }
                },
                "rp" => {
                    let copies_prop = parse_scalar_prop(item.get("c"), 1.0);
                    let offset_prop = parse_scalar_prop(item.get("o"), 0.0);
                    let tr = item.get("tr");
                    let anchor = parse_vec2_prop(tr.and_then(|t| t.get("a")), [0.0, 0.0]);
                    let (pos, pos_sep) = parse_position_prop(tr.and_then(|t| t.get("p")));
                    let scale = parse_vec2_prop(tr.and_then(|t| t.get("s")), [100.0, 100.0]);
                    let rot = parse_scalar_prop(tr.and_then(|t| t.get("r").or_else(|| t.get("rz"))), 0.0);
                    let start_op = parse_scalar_prop(tr.and_then(|t| t.get("so")), 100.0);
                    let end_op = parse_scalar_prop(tr.and_then(|t| t.get("eo")), 100.0);
                    if copies_prop.is_animated()
                        || offset_prop.is_animated()
                        || anchor.is_animated()
                        || pos.is_animated()
                        || pos_sep
                            .as_ref()
                            .is_some_and(|(px, py)| px.is_animated() || py.is_animated())
                        || scale.is_animated()
                        || rot.is_animated()
                        || start_op.is_animated()
                        || end_op.is_animated()
                        || start_op.initial() < 99.99
                        || end_op.initial() < 99.99
                    {
                        return None;
                    }
                    let raw_c = copies_prop.initial().ceil().max(0.0);
                    if !raw_c.is_finite() || raw_c > MAX_NODES as f32 {
                        return None;
                    }
                    let count = raw_c as usize;
                    let off = offset_prop.initial();
                    let a = anchor.initial();
                    let p = match &pos_sep {
                        Some((px, py)) => [px.initial(), py.initial()],
                        None => pos.initial(),
                    };
                    let s = scale.initial();
                    let r = rot.initial();
                    let base = std::mem::take(&mut raw_geoms);
                    let mut repeated = Vec::with_capacity(base.len().saturating_mul(count));
                    for copy_idx in 0..count {
                        let k = copy_idx as f32 + off;
                        let sx = (s[0] * 0.01).d_powf(k) * 100.0;
                        let sy = (s[1] * 0.01).d_powf(k) * 100.0;
                        let mat = compose_lottie_matrix(
                            [p[0] * k + a[0], p[1] * k + a[1]],
                            r * k,
                            0.0,
                            0.0,
                            [sx, sy],
                            a,
                        );
                        for g in &base {
                            repeated.push(transform_lowered_geom(g.clone(), mat)?);
                        }
                    }
                    raw_geoms = repeated;
                },
                "tm" => {
                    let tm = TrimSpec {
                        start: parse_scalar_prop(item.get("s"), 0.0),
                        end: parse_scalar_prop(item.get("e"), 100.0),
                        offset: parse_scalar_prop(item.get("o"), 0.0),
                        individually: item.get("m").and_then(Value::as_i64) == Some(2),
                        geom_count: raw_geoms.len(),
                        subgroup_count: 0,
                        item_idx: usize::MAX,
                        ext_before_geoms: Vec::new(),
                        ext_after_geoms: Vec::new(),
                    };
                    if trim_static_zero_or_full_pct(&tm) == Some(TrimRegime::Full) {
                        continue;
                    }
                    let is_anim = tm.start.is_animated() || tm.end.is_animated() || tm.offset.is_animated();
                    if !tm.individually || !is_anim || tm.geom_count <= 1 {
                        inner_trims.push(tm);
                    } else if let Some(ref mut out_trims) = deferred_trims {
                        out_trims.push(tm);
                    } else {
                        return None;
                    }
                },
                _ => {},
            }
        }
        let any_anim_trim = inner_trims
            .iter()
            .any(|tm| tm.start.is_animated() || tm.end.is_animated() || tm.offset.is_animated());
        if !inner_trims.is_empty() && !any_anim_trim {
            let mut tagged: Vec<(usize, LoweredGeom)> = raw_geoms.into_iter().enumerate().collect();
            for tm in &inner_trims {
                if trim_static_zero_or_full_pct(tm) == Some(TrimRegime::Full) {
                    continue;
                }
                if trim_static_zero_or_full_pct(tm) == Some(TrimRegime::Zero) {
                    tagged.retain(|(orig_j, _)| *orig_j >= tm.geom_count);
                    continue;
                }
                struct PreparedTrimGeom {
                    cmds: Vec<IrPathCmd>,
                    segs: Vec<PathSeg>,
                    my_len: f32,
                    is_closed: bool,
                }
                let mut total_len = 0.0_f32;
                let mut per_geom_prepared: Vec<Option<PreparedTrimGeom>> = Vec::with_capacity(tagged.len());
                for (orig_j, g) in &tagged {
                    if *orig_j >= tm.geom_count {
                        per_geom_prepared.push(None);
                        continue;
                    }
                    if g.morph.is_some() || g.geom_anim.is_some() {
                        return None;
                    }
                    let mut cmds = Vec::new();
                    append_geom_as_path_cmds(&g.geom, &mut cmds);
                    if g.ccw {
                        cmds = reverse_path_cmds(&cmds);
                    }
                    let is_closed = cmds.iter().any(|c| matches!(c, IrPathCmd::Close));
                    let segs = collect_path_segs(&cmds);
                    let my_len: f32 = segs.iter().map(|s| s.len()).sum();
                    total_len += my_len;
                    per_geom_prepared.push(Some(PreparedTrimGeom {
                        cmds,
                        segs,
                        my_len,
                        is_closed,
                    }));
                }
                let mut cum_before = 0.0_f32;
                let mut next_tagged = Vec::with_capacity(tagged.len());
                for ((orig_j, g), prep) in tagged.into_iter().zip(per_geom_prepared) {
                    let Some(PreparedTrimGeom {
                        cmds,
                        segs,
                        my_len,
                        is_closed,
                    }) = prep
                    else {
                        next_tagged.push((orig_j, g));
                        continue;
                    };
                    let iv = if tm.individually {
                        let iv = eval_trim_intervals(
                            total_len,
                            cum_before,
                            my_len,
                            tm.start.initial(),
                            tm.end.initial(),
                            tm.offset.initial(),
                        );
                        cum_before += my_len;
                        iv
                    } else {
                        eval_trim_intervals(
                            my_len,
                            0.0,
                            my_len,
                            tm.start.initial(),
                            tm.end.initial(),
                            tm.offset.initial(),
                        )
                    };
                    for (piece, _) in trim_path_cmds_pieces(&cmds, &segs, my_len, is_closed, iv) {
                        if !piece.is_empty() {
                            next_tagged.push((
                                orig_j,
                                LoweredGeom {
                                    geom: IrGeom::Path(piece),
                                    morph: None,
                                    geom_anim: None,
                                    ccw: false,
                                },
                            ));
                        }
                    }
                }
                tagged = next_tagged;
            }
            raw_geoms = tagged.into_iter().map(|(_, g)| g).collect();
        }
        if raw_geoms.is_empty() {
            return Some(Vec::new());
        }
        let static_tf_opt = parse_static_full_opacity_tr(tr_val);
        if !any_anim_trim && let Some(static_tf) = static_tf_opt {
            let mut out = Vec::with_capacity(raw_geoms.len());
            for g in raw_geoms {
                out.push(transform_lowered_geom(g, static_tf)?);
            }
            return Some(out);
        }

        let (anchor, pos, pos_sep, scale, rot, skew, skew_axis) = if static_tf_opt.is_some() {
            (
                parse_vec2_prop(None, [0.0, 0.0]),
                parse_vec2_prop(None, [0.0, 0.0]),
                None,
                parse_vec2_prop(None, [100.0, 100.0]),
                parse_scalar_prop(None, 0.0),
                parse_scalar_prop(None, 0.0),
                parse_scalar_prop(None, 0.0),
            )
        } else {
            let ks = tr_val?;
            let anchor = parse_vec2_prop(ks.get("a"), [0.0, 0.0]);
            let (pos, pos_sep) = parse_position_prop(ks.get("p"));
            let scale = parse_vec2_prop(ks.get("s"), [100.0, 100.0]);
            let rot = parse_scalar_prop(ks.get("r").or_else(|| ks.get("rz")), 0.0);
            let skew = parse_scalar_prop(ks.get("sk"), 0.0);
            let skew_axis = parse_scalar_prop(ks.get("sa"), 0.0);
            (anchor, pos, pos_sep, scale, rot, skew, skew_axis)
        };

        let eval_tr = |lf: f32| -> [f32; 6] {
            if let Some(stf) = static_tf_opt {
                return stf;
            }
            let p = match &pos_sep {
                Some((px, py)) => [px.eval_at_frame(lf), py.eval_at_frame(lf)],
                None => pos.eval_at_frame(lf),
            };
            compose_lottie_matrix(
                p,
                rot.eval_at_frame(lf),
                skew.eval_at_frame(lf),
                skew_axis.eval_at_frame(lf),
                scale.eval_at_frame(lf),
                anchor.eval_at_frame(lf),
            )
        };

        let mut tr_kfs: Vec<Vec<(f32, IrSegEasing)>> = Vec::new();
        for p in [&anchor, &pos, &scale] {
            if p.is_animated() {
                tr_kfs.push(p.keyframes.iter().map(|k| (k.frame, k.easing)).collect());
            }
        }
        if let Some((px, py)) = &pos_sep {
            if px.is_animated() {
                tr_kfs.push(px.keyframes.iter().map(|k| (k.frame, k.easing)).collect());
            }
            if py.is_animated() {
                tr_kfs.push(py.keyframes.iter().map(|k| (k.frame, k.easing)).collect());
            }
        }
        for s in [&rot, &skew, &skew_axis] {
            if s.is_animated() {
                tr_kfs.push(s.keyframes.iter().map(|k| (k.frame, k.easing)).collect());
            }
        }

        let mut out = Vec::with_capacity(raw_geoms.len());
        for (j, g) in raw_geoms.into_iter().enumerate() {
            let geom_anim_trim = if any_anim_trim {
                compose_effective_trim(&inner_trims, j)
            } else {
                None
            };
            if let Some(ref tm_cow) = geom_anim_trim
                && trim_static_zero_or_full_pct(tm_cow) == Some(TrimRegime::Zero)
            {
                continue;
            }
            let geom_has_trim = geom_anim_trim
                .as_ref()
                .is_some_and(|tm| trim_static_zero_or_full_pct(tm) != Some(TrimRegime::Full));
            if !geom_has_trim && let Some(stf) = static_tf_opt {
                out.push(transform_lowered_geom(g, stf)?);
                continue;
            }
            let mut kf_lists = tr_kfs.clone();
            if let Some(kfs) = &g.morph {
                kf_lists.push(kfs.iter().map(|k| (k.frame, k.easing)).collect());
            }
            if let Some(ga) = &g.geom_anim {
                ga.for_each_keyframe_list(&mut |list| kf_lists.push(list.to_vec()));
            }
            if geom_has_trim && let Some(ref tm_cow) = geom_anim_trim {
                for sp in [&tm_cow.start, &tm_cow.end, &tm_cow.offset] {
                    if sp.is_animated() {
                        kf_lists.push(sp.keyframes.iter().map(|k| (k.frame, k.easing)).collect());
                    }
                }
            }
            let refs: Vec<&[(f32, IrSegEasing)]> = kf_lists.iter().map(Vec::as_slice).collect();
            let knots = self.collect_sample_knots(&refs, time_offset, time_stretch, true);
            if geom_has_trim {
                let tm = geom_anim_trim.as_deref()?;
                let mut raw_knot_cubics: Vec<(f32, IrSegEasing, [f32; 2], Vec<[f32; 6]>)> =
                    Vec::with_capacity(knots.len());
                let mut max_cubics = 0usize;
                for knot in &knots {
                    let lf = knot.local_frame;
                    let mut cmds = Vec::new();
                    if let Some(kfs) = &g.morph {
                        if let Some(c) = eval_morphed_path_cmds(kfs, lf) {
                            cmds.extend(c);
                        }
                    } else if let Some(ga) = &g.geom_anim {
                        ga.append_fixed_topology_cmds(lf, &mut cmds);
                    } else {
                        append_geom_as_path_cmds(&g.geom, &mut cmds);
                    }
                    if g.ccw {
                        cmds = reverse_path_cmds(&cmds);
                    }
                    let is_closed = cmds.iter().any(|c| matches!(c, IrPathCmd::Close));
                    let segs = collect_path_segs(&cmds);
                    let my_len: f32 = segs.iter().map(|s| s.len()).sum();
                    let iv = eval_trim_intervals(
                        my_len,
                        0.0,
                        my_len,
                        tm.start.eval_at_frame(lf),
                        tm.end.eval_at_frame(lf),
                        tm.offset.eval_at_frame(lf),
                    );
                    let pieces = trim_path_cmds_pieces(&cmds, &segs, my_len, is_closed, iv);
                    if pieces.len() != 1 {
                        return None;
                    }
                    let tcmds = transform_path_cmds(&pieces[0].0, eval_tr(lf));
                    let (start_pt, cubics) = single_subpath_to_cubics(&tcmds)?;
                    max_cubics = max_cubics.max(cubics.len());
                    raw_knot_cubics.push((
                        lf,
                        if knot.is_pre_jump {
                            IrSegEasing::Discrete
                        } else {
                            IrSegEasing::Linear
                        },
                        start_pt,
                        cubics,
                    ));
                }
                if max_cubics == 0 || max_cubics + 1 > MAX_CMDS {
                    return None;
                }
                let mut morph_kfs: Vec<Kf<Vec<IrPathCmd>>> = Vec::with_capacity(raw_knot_cubics.len());
                for (lf, easing, start_pt, mut cubics) in raw_knot_cubics {
                    let end_pt = cubics.last().map(|c| [c[4], c[5]]).unwrap_or(start_pt);
                    while cubics.len() < max_cubics {
                        cubics.push([end_pt[0], end_pt[1], end_pt[0], end_pt[1], end_pt[0], end_pt[1]]);
                    }
                    let mut padded = Vec::with_capacity(max_cubics + 1);
                    padded.push(IrPathCmd::MoveTo(start_pt[0], start_pt[1]));
                    for c in cubics {
                        padded.push(IrPathCmd::CubicTo(c[0], c[1], c[2], c[3], c[4], c[5]));
                    }
                    morph_kfs.push(Kf {
                        frame: lf,
                        value: padded,
                        easing,
                    });
                }
                let init_cmds = morph_kfs.first()?.value.clone();
                out.push(LoweredGeom {
                    geom: IrGeom::Path(init_cmds),
                    morph: Some(morph_kfs),
                    geom_anim: None,
                    ccw: false,
                });
                continue;
            }
            let mut morph_kfs: Vec<Kf<Vec<IrPathCmd>>> = Vec::with_capacity(knots.len());
            let mut expected_len: Option<usize> = None;
            for knot in &knots {
                let lf = knot.local_frame;
                let mut cmds = Vec::new();
                if let Some(kfs) = &g.morph {
                    if let Some(c) = eval_morphed_path_cmds(kfs, lf) {
                        cmds.extend(c);
                    }
                } else if let Some(ga) = &g.geom_anim {
                    ga.append_fixed_topology_cmds(lf, &mut cmds);
                } else {
                    append_geom_as_path_cmds(&g.geom, &mut cmds);
                }
                let tcmds = transform_path_cmds(&cmds, eval_tr(lf));
                if tcmds.len() > MAX_CMDS {
                    return None;
                }
                if let Some(exp) = expected_len {
                    if tcmds.len() != exp {
                        return None;
                    }
                } else {
                    expected_len = Some(tcmds.len());
                }
                morph_kfs.push(Kf {
                    frame: lf,
                    value: tcmds,
                    easing: if knot.is_pre_jump {
                        IrSegEasing::Discrete
                    } else {
                        IrSegEasing::Linear
                    },
                });
            }
            let init_cmds = morph_kfs.first()?.value.clone();
            out.push(LoweredGeom {
                geom: IrGeom::Path(init_cmds),
                morph: Some(morph_kfs),
                geom_anim: None,
                ccw: g.ccw,
            });
        }
        Some(out)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn lower_subgroup_with_outer_paint(
        &mut self,
        sub_items: &[Value],
        tr_val: Option<&Value>,
        paint: &PaintSpec,
        outer_trim: Option<&TrimSpec>,
        time_offset: f32,
        time_stretch: f32,
        depth: u8,
    ) -> Option<TreeNode> {
        if depth > MAX_TREE_DEPTH {
            return None;
        }
        // For outer strokes or user-space gradient fills over a subgroup (including non-unit
        // opacity or animated multi-path `m: 2` trims), flatten the subgroup's geometry into world
        // space so stroke widths stay unscaled and gradient coordinates stay in outer space, then
        // wrap in an identity-transform group carrying only the subgroup's opacity.
        fn items_have_repeater(items: &[Value]) -> bool {
            items.iter().any(|it| {
                if it.get("hd").and_then(Value::as_bool) == Some(true) {
                    return false;
                }
                match it.get("ty").and_then(Value::as_str) {
                    Some("rp") => true,
                    Some("gr") => it
                        .get("it")
                        .and_then(Value::as_array)
                        .is_some_and(|sub| items_have_repeater(sub)),
                    _ => false,
                }
            })
        }
        let flattened_for_outer = if matches!(
            paint,
            PaintSpec::Stroke { .. } | PaintSpec::GradStroke { .. } | PaintSpec::GradFill { .. }
        ) || items_have_repeater(sub_items)
        {
            if let Some(flat_geoms) = self.flatten_animated_subgroup_geoms_inner(
                sub_items,
                tr_val,
                time_offset,
                time_stretch,
                depth + 1,
                true,
                None,
            ) {
                Some((flat_geoms, Vec::new()))
            } else {
                let mut deferred = Vec::new();
                self.flatten_animated_subgroup_geoms_inner(
                    sub_items,
                    tr_val,
                    time_offset,
                    time_stretch,
                    depth + 1,
                    true,
                    Some(&mut deferred),
                )
                .map(|flat_geoms| (flat_geoms, deferred))
            }
        } else {
            None
        };
        if let Some((flat_geoms, mut flat_trims)) = flattened_for_outer {
            if let Some(ot) = outer_trim
                && trim_static_zero_or_full_pct(ot) != Some(TrimRegime::Full)
            {
                let mut projected = ot.clone();
                projected.geom_count = flat_geoms.len();
                projected.subgroup_count = 0;
                flat_trims.push(projected);
            }
            let mut children = Vec::new();
            self.paint_scope_geoms(
                paint,
                &flat_geoms,
                &flat_geoms,
                &flat_trims,
                time_offset,
                time_stretch,
                &mut children,
            );
            if children.is_empty() {
                return None;
            }
            let gid = self.alloc_prov_id();
            let op_prop = parse_scalar_prop(tr_val.and_then(|ks| ks.get("o")), 100.0);
            if let Some(tr) =
                self.build_scalar_track(gid, IrChannel::Opacity, &op_prop, 0.01, time_offset, time_stretch)
            {
                self.tracks.push(tr);
            }
            return Some(TreeNode {
                prov_id: gid,
                kind: TreeKind::Group {
                    transform: IDENTITY_TRANSFORM,
                    opacity: (op_prop.initial() * 0.01).clamp(0.0, 1.0),
                    visible: true,
                    clip_id: None,
                    mask_id: None,
                    children,
                },
            });
        }
        let mut sub_geoms: Vec<LoweredGeom> = Vec::new();
        let mut sub_groups: Vec<(&[Value], Option<&Value>)> = Vec::new();
        let mut sub_trims: Vec<TrimSpec> = Vec::new();
        let mut sub_repeaters: Vec<&Value> = Vec::new();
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
                        sub_groups.push((nested.as_slice(), nested_tr));
                    }
                },
                "sh" | "rc" | "el" | "sr" => {
                    if let Some(g) = parse_shape_geom_item(ty, item) {
                        sub_geoms.push(g);
                    }
                },
                "rp" => {
                    sub_repeaters.push(item);
                },
                "tm" => {
                    sub_trims.push(TrimSpec {
                        start: parse_scalar_prop(item.get("s"), 0.0),
                        end: parse_scalar_prop(item.get("e"), 100.0),
                        offset: parse_scalar_prop(item.get("o"), 0.0),
                        individually: item.get("m").and_then(Value::as_i64) == Some(2),
                        geom_count: sub_geoms.len(),
                        subgroup_count: sub_groups.len(),
                        item_idx: usize::MAX,
                        ext_before_geoms: Vec::new(),
                        ext_after_geoms: Vec::new(),
                    });
                },
                _ => {},
            }
        }
        if let Some(ot) = outer_trim
            && trim_static_zero_or_full_pct(ot) != Some(TrimRegime::Full)
        {
            let mut projected = ot.clone();
            projected.geom_count = sub_geoms.len();
            projected.subgroup_count = sub_groups.len();
            sub_trims.push(projected);
        }

        let mut children = Vec::new();
        self.paint_scope_geoms(
            paint,
            &sub_geoms,
            &sub_geoms,
            &sub_trims,
            time_offset,
            time_stretch,
            &mut children,
        );
        for (sg_idx, &(nested_items, nested_tr)) in sub_groups.iter().enumerate().rev() {
            let nested_trim_cow =
                compose_effective_trim_for_pred(&sub_trims, |tm| sg_idx < tm.subgroup_count);
            let nested_trim = nested_trim_cow.as_deref().or(outer_trim);
            if let Some(node) = self.lower_subgroup_with_outer_paint(
                nested_items,
                nested_tr,
                paint,
                nested_trim,
                time_offset,
                time_stretch,
                depth + 1,
            ) {
                children.push(node);
            }
        }
        if !sub_repeaters.is_empty() && !children.is_empty() {
            fn clone_rep_subtree(
                node: &TreeNode,
                src_tracks: &[IrTrack],
                extra_tracks: &mut Vec<IrTrack>,
                next_id: &mut impl FnMut() -> u32,
            ) -> TreeNode {
                let prov_id = next_id();
                for tr in src_tracks {
                    if tr.target_node == node.prov_id {
                        let mut c = tr.clone();
                        c.target_node = prov_id;
                        extra_tracks.push(c);
                    }
                }
                let kind = match &node.kind {
                    TreeKind::Shape(s) => TreeKind::Shape(s.clone()),
                    TreeKind::Group {
                        transform,
                        opacity,
                        visible,
                        clip_id,
                        mask_id,
                        children,
                    } => TreeKind::Group {
                        transform: *transform,
                        opacity: *opacity,
                        visible: *visible,
                        clip_id: *clip_id,
                        mask_id: *mask_id,
                        children: children
                            .iter()
                            .map(|c| clone_rep_subtree(c, src_tracks, extra_tracks, next_id))
                            .collect(),
                    },
                };
                TreeNode { prov_id, kind }
            }
            for rp in sub_repeaters {
                let copies_prop = parse_scalar_prop(rp.get("c"), 1.0);
                let offset_prop = parse_scalar_prop(rp.get("o"), 0.0);
                let composite = rp.get("m").and_then(Value::as_i64).unwrap_or(1);
                let tr = rp.get("tr");
                let anchor = parse_vec2_prop(tr.and_then(|t| t.get("a")), [0.0, 0.0]);
                let (pos, pos_sep) = parse_position_prop(tr.and_then(|t| t.get("p")));
                let scale = parse_vec2_prop(tr.and_then(|t| t.get("s")), [100.0, 100.0]);
                let rot = parse_scalar_prop(tr.and_then(|t| t.get("r").or_else(|| t.get("rz"))), 0.0);
                let start_op = parse_scalar_prop(tr.and_then(|t| t.get("so")), 100.0);
                let end_op = parse_scalar_prop(tr.and_then(|t| t.get("eo")), 100.0);
                let count = copies_prop.initial().ceil().clamp(0.0, MAX_NODES as f32) as usize;
                let off = offset_prop.initial();
                let a = anchor.initial();
                let p = match &pos_sep {
                    Some((px, py)) => [px.initial(), py.initial()],
                    None => pos.initial(),
                };
                let s = scale.initial();
                let r = rot.initial();
                let so = start_op.initial();
                let eo = end_op.initial();
                let base_children = std::mem::take(&mut children);
                let mut repeated = Vec::with_capacity(count);
                let order: Vec<usize> = if composite == 2 {
                    (0..count).collect()
                } else {
                    (0..count).rev().collect()
                };
                for (emit_i, copy_idx) in order.into_iter().enumerate() {
                    let k = copy_idx as f32 + off;
                    let sx = (s[0] * 0.01).d_powf(k) * 100.0;
                    let sy = (s[1] * 0.01).d_powf(k) * 100.0;
                    let mat = compose_lottie_matrix(
                        [p[0] * k + a[0], p[1] * k + a[1]],
                        r * k,
                        0.0,
                        0.0,
                        [sx, sy],
                        a,
                    );
                    let op_pct = if count <= 1 {
                        so
                    } else {
                        let frac = copy_idx as f32 / (count - 1) as f32;
                        so + (eo - so) * frac
                    };
                    let copy_nodes = if emit_i == 0 {
                        base_children.clone()
                    } else {
                        let mut next_prov = self.next_prov_id;
                        let mut alloc_id = || {
                            let id = next_prov;
                            next_prov = next_prov.saturating_add(1);
                            id
                        };
                        let mut extra_tracks = Vec::new();
                        let cloned: Vec<TreeNode> = base_children
                            .iter()
                            .map(|n| clone_rep_subtree(n, &self.tracks, &mut extra_tracks, &mut alloc_id))
                            .collect();
                        self.next_prov_id = next_prov;
                        self.tracks.extend(extra_tracks);
                        cloned
                    };
                    let gid = self.alloc_prov_id();
                    repeated.push(TreeNode {
                        prov_id: gid,
                        kind: TreeKind::Group {
                            transform: mat,
                            opacity: (op_pct * 0.01).clamp(0.0, 1.0),
                            visible: true,
                            clip_id: None,
                            mask_id: None,
                            children: copy_nodes,
                        },
                    });
                }
                children = repeated;
            }
        }
        if children.is_empty() {
            return None;
        }
        let gid = self.alloc_prov_id();
        let (transform, opacity) = self.lower_transform(gid, tr_val, time_offset, time_stretch, true);
        Some(TreeNode {
            prov_id: gid,
            kind: TreeKind::Group {
                transform,
                opacity,
                visible: true,
                clip_id: None,
                mask_id: None,
                children,
            },
        })
    }
}
