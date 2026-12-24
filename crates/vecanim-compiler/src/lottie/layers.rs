use super::parsers::*;
use super::time_remap::*;
use super::*;

impl LowerCtx {
    pub(super) fn alloc_prov_id(&mut self) -> u32 {
        let id = self.next_prov_id;
        self.next_prov_id = self.next_prov_id.wrapping_add(1);
        id
    }

    pub(super) fn frame_to_u_f64(&self, frame: f32, time_offset: f32, time_stretch: f32) -> f64 {
        let stretch = if time_stretch.abs() > 1e-5 {
            f64::from(time_stretch)
        } else {
            1.0
        };
        let comp_span = (f64::from(self.comp_op) - f64::from(self.comp_ip)).max(1e-6);
        ((f64::from(frame) * stretch + f64::from(time_offset)) - f64::from(self.comp_ip)) / comp_span
    }

    pub(super) fn lower_layer_list(
        &mut self,
        layers: &[Value],
        time_offset: f32,
        time_stretch: f32,
        depth: u8,
    ) -> Vec<TreeNode> {
        if depth > MAX_TREE_DEPTH / 2 {
            return Vec::new();
        }
        // Map `ind -> &Value` for parent transform chains.
        let mut by_ind: HashMap<i64, &Value> = HashMap::new();
        for layer in layers {
            if let Some(ind) = layer.get("ind").and_then(Value::as_i64) {
                by_ind.insert(ind, layer);
            }
        }

        // Identify matte source layers (which should NOT be rendered directly on stage).
        let mut matte_consumed = vec![false; layers.len()];
        let mut matte_for_layer: Vec<Option<(usize, i64)>> = vec![None; layers.len()];
        for (i, layer) in layers.iter().enumerate() {
            if layer.get("hd").and_then(Value::as_bool) == Some(true)
                && layer.get("td").and_then(Value::as_i64) != Some(1)
            {
                continue;
            }
            if let Some(tt) = layer.get("tt").and_then(Value::as_i64)
                && (1..=4).contains(&tt)
            {
                // Lottie 5.9+ `tp` matte target layer `ind`, or legacy previous layer `i - 1`.
                // When `tp` is explicitly specified, never fall back to `i - 1` if missing, and
                // keep the matte source layer visible on stage unless it declares `hd: true` or `td: 1`.
                let explicit_tp = layer.get("tp").and_then(Value::as_i64);
                let src_idx = if let Some(tp) = explicit_tp {
                    layers
                        .iter()
                        .position(|l| l.get("ind").and_then(Value::as_i64) == Some(tp))
                } else if i > 0 {
                    Some(i - 1)
                } else {
                    None
                };
                if let Some(si) = src_idx
                    && si != i
                {
                    if explicit_tp.is_none() {
                        matte_consumed[si] = true;
                    }
                    matte_for_layer[i] = Some((si, tt));
                }
            }
        }

        // Lottie renders bottom-to-top (`layers.len() - 1` down to `0`).
        let mut out = Vec::new();
        let mut visiting = vec![false; layers.len()];
        for i in (0..layers.len()).rev() {
            if matte_consumed[i] {
                continue;
            }
            let layer = &layers[i];
            if layer.get("hd").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            if layer.get("td").and_then(Value::as_i64) == Some(1) {
                continue;
            }

            let (mask_id, hidden_by_empty_matte) = if let Some((matte_idx, tt)) = matte_for_layer[i] {
                self.lower_matte_mask(
                    matte_idx,
                    tt,
                    layers,
                    &by_ind,
                    &matte_for_layer,
                    &mut visiting,
                    time_offset,
                    time_stretch,
                    depth + 1,
                )
            } else {
                (None, false)
            };
            if hidden_by_empty_matte {
                continue;
            }

            if let Some(node) =
                self.lower_single_layer(layer, &by_ind, mask_id, time_offset, time_stretch, depth + 1)
            {
                out.push(node);
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn lower_matte_mask(
        &mut self,
        matte_idx: usize,
        tt: i64,
        layers: &[Value],
        by_ind: &HashMap<i64, &Value>,
        matte_for_layer: &[Option<(usize, i64)>],
        visiting: &mut [bool],
        time_offset: f32,
        time_stretch: f32,
        depth: u8,
    ) -> (Option<u16>, bool) {
        let inverted = tt == 2 || tt == 4;
        if depth > MAX_TREE_DEPTH / 2 || visiting[matte_idx] {
            return (None, false);
        }
        visiting[matte_idx] = true;
        let (inner_mask_id, inner_hidden) = if let Some((outer_idx, outer_tt)) = matte_for_layer[matte_idx] {
            self.lower_matte_mask(
                outer_idx,
                outer_tt,
                layers,
                by_ind,
                matte_for_layer,
                visiting,
                time_offset,
                time_stretch,
                depth + 1,
            )
        } else {
            (None, false)
        };
        let result = if inner_hidden {
            (None, !inverted)
        } else if let Some(matte_node) = self.lower_single_layer(
            &layers[matte_idx],
            by_ind,
            inner_mask_id,
            time_offset,
            time_stretch,
            depth + 1,
        ) {
            let mid = self.masks.len() as u16;
            self.masks.push(PendingMask {
                alpha_mask: tt == 1 || tt == 2,
                inverted,
                children: vec![matte_node],
            });
            (Some(mid), false)
        } else {
            // Normal Alpha/Luma matte with an empty source hides the target; inverted passes 100%.
            (None, !inverted)
        };
        visiting[matte_idx] = false;
        result
    }

    pub(super) fn lower_single_layer(
        &mut self,
        layer: &Value,
        by_ind: &HashMap<i64, &Value>,
        mask_id: Option<u16>,
        time_offset: f32,
        time_stretch: f32,
        depth: u8,
    ) -> Option<TreeNode> {
        let ty = layer.get("ty").and_then(Value::as_i64)?;
        let mut precomp_clip_id: Option<u16> = None;
        let children = match ty {
            // Shape layer
            4 => {
                let shapes = layer.get("shapes").and_then(Value::as_array)?;
                self.lower_shape_items(shapes, time_offset, time_stretch, depth + 1)
            },
            // Solid color layer
            1 => {
                let sw = f32_field(layer.get("sw")).unwrap_or(0.0);
                let sh = f32_field(layer.get("sh")).unwrap_or(0.0);
                let color = layer
                    .get("sc")
                    .and_then(Value::as_str)
                    .and_then(parse_hex_rgba)
                    .unwrap_or(IrColor::Rgba(0x0000_00ff));
                if sw <= 0.0 || sh <= 0.0 {
                    Vec::new()
                } else {
                    vec![TreeNode {
                        prov_id: self.alloc_prov_id(),
                        kind: TreeKind::Shape(IrShape {
                            geom: IrGeom::Rect {
                                x: 0.0,
                                y: 0.0,
                                w: sw,
                                h: sh,
                                rx: 0.0,
                                ry: 0.0,
                            },
                            fill: IrPaint::Solid(color),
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
                        }),
                    }]
                }
            },
            // Precomp layer
            0 => {
                let ref_id = layer.get("refId").and_then(Value::as_str)?;
                let sub_layers = self.precomps.get(ref_id)?.clone();
                if let (Some(pw), Some(ph)) = (
                    f32_field(layer.get("w")).filter(|v| v.is_finite() && *v > 0.0),
                    f32_field(layer.get("h")).filter(|v| v.is_finite() && *v > 0.0),
                ) {
                    if self.clip_paths.len() < MAX_NODES {
                        let cid = self.clip_paths.len() as u16;
                        self.clip_paths.push(IrClipPath {
                            user_space_on_use: true,
                            transform: IDENTITY_TRANSFORM,
                            items: vec![IrClipItem {
                                geom: IrGeom::Rect {
                                    x: 0.0,
                                    y: 0.0,
                                    w: pw,
                                    h: ph,
                                    rx: 0.0,
                                    ry: 0.0,
                                },
                                even_odd: false,
                                transform: IDENTITY_TRANSFORM,
                            }],
                        });
                        precomp_clip_id = Some(cid);
                    } else {
                        self.payload_too_large = true;
                    }
                }
                let st = f32_field(layer.get("st")).unwrap_or(0.0);
                let sr = f32_field(layer.get("sr")).unwrap_or(1.0);
                if let Some(tm_val) = layer.get("tm") {
                    let tm = parse_scalar_prop(Some(tm_val), 0.0);
                    let outer_stretch = if time_stretch.abs() > 1e-5 {
                        time_stretch
                    } else {
                        1.0
                    };
                    let w0 = (self.comp_ip - time_offset) / outer_stretch;
                    let w1 = (self.comp_op - time_offset) / outer_stretch;
                    let (win_lo, win_hi) = if w0 <= w1 { (w0, w1) } else { (w1, w0) };
                    if !tm.is_animated() {
                        let frozen_lf = tm.initial() * self.fr;
                        let frozen = freeze_layers_at_frame(
                            &sub_layers,
                            frozen_lf,
                            self.comp_ip,
                            self.comp_op,
                            &self.precomps,
                            self.fr,
                            0,
                        );
                        self.lower_layer_list(&frozen, 0.0, 1.0, depth + 1)
                    } else if tm.keyframes.len() == 2
                        && matches!(tm.keyframes[0].easing, IrSegEasing::Linear)
                        && (tm.keyframes[1].frame - tm.keyframes[0].frame).abs() > 1e-5
                        && tm.keyframes[0].frame <= win_lo + 1e-4
                        && tm.keyframes[1].frame >= win_hi - 1e-4
                    {
                        let f0 = tm.keyframes[0].frame;
                        let f1 = tm.keyframes[1].frame;
                        let v0 = tm.keyframes[0].value * self.fr;
                        let v1 = tm.keyframes[1].value * self.fr;
                        let rate = (v1 - v0) / (f1 - f0);
                        if rate.abs() <= 1e-5 {
                            let frozen = freeze_layers_at_frame(
                                &sub_layers,
                                v0,
                                self.comp_ip,
                                self.comp_op,
                                &self.precomps,
                                self.fr,
                                0,
                            );
                            self.lower_layer_list(&frozen, 0.0, 1.0, depth + 1)
                        } else {
                            let sub_stretch = time_stretch / rate;
                            let sub_offset = time_offset + (f0 - v0 / rate) * time_stretch;
                            self.lower_layer_list(&sub_layers, sub_offset, sub_stretch, depth + 1)
                        }
                    } else {
                        let remapped = remap_layers_with_tm(
                            &sub_layers,
                            &tm,
                            &self.precomps,
                            self.fr,
                            self.comp_ip,
                            self.comp_op,
                            time_offset,
                            time_stretch,
                        );
                        self.lower_layer_list(&remapped, 0.0, 1.0, depth + 1)
                    }
                } else {
                    self.lower_layer_list(
                        &sub_layers,
                        time_offset + st * time_stretch,
                        time_stretch * sr,
                        depth + 1,
                    )
                }
            },
            // Null layer (`ty == 3`) or unsupported layer types (images/text)
            _ => return None,
        };

        if children.is_empty() {
            return None;
        }

        // Layer's own transform, opacity, and in/out visibility.
        let prov_id = self.alloc_prov_id();
        let auto_orient = layer.get("ao").and_then(Value::as_i64) == Some(1);
        let (transform, opacity) = self.lower_transform_inner(
            prov_id,
            layer.get("ks"),
            time_offset,
            time_stretch,
            true,
            auto_orient,
        );

        let layer_ip = f32_field(layer.get("ip")).unwrap_or(self.comp_ip);
        let layer_op = f32_field(layer.get("op")).unwrap_or(self.comp_op);
        let reversed = time_stretch < 0.0;
        let stretch_f64 = if time_stretch.abs() > 1e-5 {
            f64::from(time_stretch)
        } else {
            1.0
        };
        let mut visible = true;
        if layer_op < layer_ip {
            visible = false;
        } else if self.duration <= 1e-4 {
            let lf0 = (f64::from(self.comp_ip) - f64::from(time_offset)) / stretch_f64;
            if (layer_op - layer_ip).abs() <= 1e-6 {
                if (lf0 - f64::from(layer_ip)).abs() > 1e-9 {
                    visible = false;
                }
            } else if lf0 < f64::from(layer_ip) - 1e-9 || lf0 >= f64::from(layer_op) - 1e-12 {
                visible = false;
            }
        } else {
            let fr_64 = f64::from(self.fr);
            let comp_dur_64 = (f64::from(self.comp_op) - f64::from(self.comp_ip)).max(0.0) / fr_64;
            let t_a = ((f64::from(layer_ip) * stretch_f64 + f64::from(time_offset))
                - f64::from(self.comp_ip))
                / fr_64;
            let t_b = ((f64::from(layer_op) * stretch_f64 + f64::from(time_offset))
                - f64::from(self.comp_ip))
                / fr_64;
            let (t_in, t_out) = if reversed { (t_b, t_a) } else { (t_a, t_b) };
            let hidden_at_start = if reversed { t_in >= -1e-12 } else { t_in > 1e-12 };
            let hidden_at_end = t_out < comp_dur_64 - 1e-12;
            let empty_in_comp = if reversed {
                t_out <= t_in || t_out < -1e-12 || t_in >= comp_dur_64 - 1e-12
            } else {
                t_out <= t_in || t_out <= 1e-12 || t_in >= comp_dur_64 - 1e-12
            };
            if empty_in_comp {
                visible = false;
            } else if hidden_at_start || hidden_at_end {
                // Local-time Visibility track(s) in integer milliseconds, rounded consistently
                // with `secs_to_ms_round` query timestamps so frame boundaries align cleanly:
                // - Forward layers: `[round(t_in), round(t_out))`.
                // - Reversed layers: `(round(t_in), round(t_out)]`.
                let comp_dur_ms = self.comp_dur_ms();
                if reversed && self.loops && !hidden_at_start && hidden_at_end {
                    let win_end_ms =
                        vecanim_ir::secs_to_ms_round(t_out.clamp(0.0, comp_dur_64)).min(comp_dur_ms);
                    if win_end_ms > 0 {
                        visible = true;
                        if comp_dur_ms > win_end_ms {
                            self.tracks.push(IrTrack {
                                target_node: prov_id,
                                channel: IrChannel::Visibility,
                                timing: IrTrackTiming {
                                    begin_ms: win_end_ms.min(i32::MAX as u32) as i32,
                                    dur_ms: comp_dur_ms - win_end_ms,
                                    cycle_period_ms: Some(comp_dur_ms),
                                    active_dur_ms: Some(comp_dur_ms - win_end_ms),
                                    fill_forwards: false,
                                    fill_backwards: false,
                                    open_start_closed_end: true,
                                    direction: IrDirection::Normal,
                                },
                                keyframes: vec![IrKeyframe {
                                    time_ms: 0,
                                    value: IrTrackValue::Scalar(0.0),
                                    easing: IrSegEasing::Discrete,
                                }],
                            });
                        }
                        self.tracks.push(IrTrack {
                            target_node: prov_id,
                            channel: IrChannel::Visibility,
                            timing: IrTrackTiming {
                                begin_ms: 0,
                                dur_ms: win_end_ms,
                                cycle_period_ms: Some(comp_dur_ms),
                                active_dur_ms: Some(win_end_ms),
                                fill_forwards: false,
                                fill_backwards: false,
                                open_start_closed_end: false,
                                direction: IrDirection::Normal,
                            },
                            keyframes: vec![IrKeyframe {
                                time_ms: 0,
                                value: IrTrackValue::Scalar(1.0),
                                easing: IrSegEasing::Discrete,
                            }],
                        });
                    } else {
                        // Visible only at cycle start `t_ms == k * comp_dur_ms`.
                        visible = false;
                        self.tracks.push(IrTrack {
                            target_node: prov_id,
                            channel: IrChannel::Visibility,
                            timing: self.comp_timing(),
                            keyframes: vec![
                                IrKeyframe {
                                    time_ms: 0,
                                    value: IrTrackValue::Scalar(1.0),
                                    easing: IrSegEasing::Discrete,
                                },
                                IrKeyframe {
                                    time_ms: 1.min(comp_dur_ms),
                                    value: IrTrackValue::Scalar(0.0),
                                    easing: IrSegEasing::Discrete,
                                },
                            ],
                        });
                    }
                } else if reversed && self.loops && hidden_at_start && !hidden_at_end {
                    let win_start_ms = vecanim_ir::secs_to_ms_round(t_in.max(0.0)).min(comp_dur_ms);
                    visible = false;
                    if comp_dur_ms > win_start_ms {
                        self.tracks.push(IrTrack {
                            target_node: prov_id,
                            channel: IrChannel::Visibility,
                            timing: IrTrackTiming {
                                begin_ms: win_start_ms.min(i32::MAX as u32) as i32,
                                dur_ms: comp_dur_ms - win_start_ms,
                                cycle_period_ms: Some(comp_dur_ms),
                                active_dur_ms: Some(comp_dur_ms - win_start_ms),
                                fill_forwards: false,
                                fill_backwards: false,
                                open_start_closed_end: true,
                                direction: IrDirection::Normal,
                            },
                            keyframes: vec![IrKeyframe {
                                time_ms: 0,
                                value: IrTrackValue::Scalar(1.0),
                                easing: IrSegEasing::Discrete,
                            }],
                        });
                        if win_start_ms > 0 {
                            self.tracks.push(IrTrack {
                                target_node: prov_id,
                                channel: IrChannel::Visibility,
                                timing: IrTrackTiming {
                                    begin_ms: 0,
                                    dur_ms: win_start_ms,
                                    cycle_period_ms: Some(comp_dur_ms),
                                    active_dur_ms: Some(win_start_ms),
                                    fill_forwards: false,
                                    fill_backwards: false,
                                    open_start_closed_end: false,
                                    direction: IrDirection::Normal,
                                },
                                keyframes: vec![IrKeyframe {
                                    time_ms: 0,
                                    value: IrTrackValue::Scalar(0.0),
                                    easing: IrSegEasing::Discrete,
                                }],
                            });
                        } else {
                            self.tracks.push(IrTrack {
                                target_node: prov_id,
                                channel: IrChannel::Visibility,
                                timing: self.comp_timing(),
                                keyframes: vec![
                                    IrKeyframe {
                                        time_ms: 0,
                                        value: IrTrackValue::Scalar(0.0),
                                        easing: IrSegEasing::Discrete,
                                    },
                                    IrKeyframe {
                                        time_ms: 1.min(comp_dur_ms),
                                        value: IrTrackValue::Scalar(1.0),
                                        easing: IrSegEasing::Discrete,
                                    },
                                ],
                            });
                        }
                    }
                } else {
                    visible = false;
                    if reversed {
                        // Reversed `(t_in, t_out]`: when `!hidden_at_start`, `t = 0ms` is visible
                        // too (`[0, round(t_out)]`), otherwise `(round(t_in), round(t_out)]`.
                        let win_end_ms = if hidden_at_end {
                            vecanim_ir::secs_to_ms_round(t_out.clamp(0.0, comp_dur_64)).min(comp_dur_ms)
                        } else {
                            comp_dur_ms
                        };
                        if !hidden_at_start {
                            // Visible on `[0, win_end_ms]` (closed on both ends).
                            let active_len = win_end_ms.saturating_add(1);
                            self.tracks.push(IrTrack {
                                target_node: prov_id,
                                channel: IrChannel::Visibility,
                                timing: IrTrackTiming {
                                    begin_ms: 0,
                                    dur_ms: active_len,
                                    cycle_period_ms: if self.loops { Some(comp_dur_ms) } else { None },
                                    active_dur_ms: Some(active_len),
                                    fill_forwards: !hidden_at_end && !self.loops,
                                    fill_backwards: false,
                                    open_start_closed_end: false,
                                    direction: IrDirection::Normal,
                                },
                                keyframes: vec![IrKeyframe {
                                    time_ms: 0,
                                    value: IrTrackValue::Scalar(1.0),
                                    easing: IrSegEasing::Discrete,
                                }],
                            });
                        } else {
                            let win_start_ms = vecanim_ir::secs_to_ms_round(t_in.max(0.0)).min(comp_dur_ms);
                            if win_end_ms > win_start_ms {
                                let len = win_end_ms - win_start_ms;
                                self.tracks.push(IrTrack {
                                    target_node: prov_id,
                                    channel: IrChannel::Visibility,
                                    timing: IrTrackTiming {
                                        begin_ms: win_start_ms.min(i32::MAX as u32) as i32,
                                        dur_ms: len,
                                        cycle_period_ms: if self.loops { Some(comp_dur_ms) } else { None },
                                        active_dur_ms: Some(len),
                                        fill_forwards: !hidden_at_end && !self.loops,
                                        fill_backwards: false,
                                        open_start_closed_end: true,
                                        direction: IrDirection::Normal,
                                    },
                                    keyframes: vec![IrKeyframe {
                                        time_ms: 0,
                                        value: IrTrackValue::Scalar(1.0),
                                        easing: IrSegEasing::Discrete,
                                    }],
                                });
                            }
                        }
                    } else {
                        let win_start_ms = if hidden_at_start {
                            vecanim_ir::secs_to_ms_round(t_in.max(0.0)).min(comp_dur_ms)
                        } else {
                            0
                        };
                        let mut win_end_ms = if hidden_at_end {
                            vecanim_ir::secs_to_ms_round(t_out.clamp(0.0, comp_dur_64)).min(comp_dur_ms)
                        } else {
                            comp_dur_ms
                        };
                        if t_out > t_in && win_end_ms <= win_start_ms && win_start_ms < comp_dur_ms {
                            win_end_ms = win_start_ms + 1;
                        }
                        if win_end_ms > win_start_ms {
                            let len = win_end_ms - win_start_ms;
                            self.tracks.push(IrTrack {
                                target_node: prov_id,
                                channel: IrChannel::Visibility,
                                timing: IrTrackTiming {
                                    begin_ms: win_start_ms.min(i32::MAX as u32) as i32,
                                    dur_ms: len,
                                    cycle_period_ms: if self.loops { Some(comp_dur_ms) } else { None },
                                    active_dur_ms: Some(len),
                                    fill_forwards: !hidden_at_end && !self.loops,
                                    fill_backwards: false,
                                    open_start_closed_end: false,
                                    direction: IrDirection::Normal,
                                },
                                keyframes: vec![IrKeyframe {
                                    time_ms: 0,
                                    value: IrTrackValue::Scalar(1.0),
                                    easing: IrSegEasing::Discrete,
                                }],
                            });
                        }
                    }
                }
            }
        }

        let mut layer_children = children;
        let layer_mask_ids = self.lower_layer_masks(layer, time_offset, time_stretch);
        let mut primary_layer_mask: Option<u16> = None;
        if let Some((&first_mid, rest_mids)) = layer_mask_ids.split_first() {
            primary_layer_mask = Some(first_mid);
            for &extra_mid in rest_mids {
                let wrap_id = self.alloc_prov_id();
                layer_children = vec![TreeNode {
                    prov_id: wrap_id,
                    kind: TreeKind::Group {
                        transform: IDENTITY_TRANSFORM,
                        opacity: 1.0,
                        visible: true,
                        clip_id: None,
                        mask_id: Some(extra_mid),
                        children: layer_children,
                    },
                }];
            }
        }

        let mut node = TreeNode {
            prov_id,
            kind: TreeKind::Group {
                transform,
                opacity,
                visible,
                clip_id: precomp_clip_id,
                mask_id: primary_layer_mask,
                children: layer_children,
            },
        };

        // Wrap in ancestor parent transform groups (inherits transform only, NOT opacity).
        let mut cur_parent = layer.get("parent").and_then(Value::as_i64);
        let mut chain_guard = 0u8;
        while let Some(p_ind) = cur_parent {
            chain_guard += 1;
            if chain_guard > 64 {
                break;
            }
            let Some(p_layer) = by_ind.get(&p_ind) else {
                break;
            };
            let wrap_id = self.alloc_prov_id();
            let p_auto_orient = p_layer.get("ao").and_then(Value::as_i64) == Some(1);
            let (p_ts, _) = self.lower_transform_inner(
                wrap_id,
                p_layer.get("ks"),
                time_offset,
                time_stretch,
                false,
                p_auto_orient,
            );
            node = TreeNode {
                prov_id: wrap_id,
                kind: TreeKind::Group {
                    transform: p_ts,
                    opacity: 1.0,
                    visible: true,
                    clip_id: None,
                    mask_id: None,
                    children: vec![node],
                },
            };
            cur_parent = p_layer.get("parent").and_then(Value::as_i64);
        }

        // Track mattes operate in composition space alongside the matted layer.
        if let Some(mid) = mask_id {
            node = TreeNode {
                prov_id: self.alloc_prov_id(),
                kind: TreeKind::Group {
                    transform: IDENTITY_TRANSFORM,
                    opacity: 1.0,
                    visible: true,
                    clip_id: None,
                    mask_id: Some(mid),
                    children: vec![node],
                },
            };
        }

        Some(node)
    }

    pub(super) fn reversed_discrete_eps(&self) -> f32 {
        let comp_frames = (self.comp_op - self.comp_ip).abs().max(1.0);
        (0.25 / comp_frames).clamp(2.5e-6, 2e-5)
    }

    pub(super) fn comp_dur_ms(&self) -> u32 {
        vecanim_ir::secs_to_ms_round(
            (self.comp_op as f64 - self.comp_ip as f64).max(0.0) / f64::from(self.fr),
        )
    }

    pub(super) fn u_to_ms(&self, u: f64, after_discrete: bool) -> u32 {
        let dur_ms = self.comp_dur_ms();
        let raw = u.clamp(0.0, 1.0) * f64::from(dur_ms);
        if after_discrete {
            ((raw - 1e-9).ceil().max(0.0) as u32).min(dur_ms)
        } else {
            (raw.round().max(0.0) as u32).min(dur_ms)
        }
    }

    pub(super) fn comp_timing(&self) -> IrTrackTiming {
        let dur_ms = self.comp_dur_ms();
        IrTrackTiming {
            begin_ms: 0,
            dur_ms,
            cycle_period_ms: None,
            active_dur_ms: if self.loops { None } else { Some(dur_ms) },
            fill_forwards: !self.loops,
            fill_backwards: true,
            open_start_closed_end: false,
            direction: IrDirection::Normal,
        }
    }

    /// Lowers a Lottie `ks` or `tr` transform object onto `node_id`.
    ///
    /// Returns `(static_transform, static_opacity)`. If any transform component is animated,
    /// returns `IDENTITY_TRANSFORM` and emits additive tracks in exact Lottie order
    /// `T(pos) * R(rot) * S(scale) * T(-anchor)`.
    pub(super) fn lower_transform(
        &mut self,
        node_id: u32,
        ks: Option<&Value>,
        time_offset: f32,
        time_stretch: f32,
        include_opacity: bool,
    ) -> ([f32; 6], f32) {
        self.lower_transform_inner(node_id, ks, time_offset, time_stretch, include_opacity, false)
    }

    pub(super) fn lower_transform_inner(
        &mut self,
        node_id: u32,
        ks: Option<&Value>,
        time_offset: f32,
        time_stretch: f32,
        include_opacity: bool,
        auto_orient: bool,
    ) -> ([f32; 6], f32) {
        let Some(ks) = ks.and_then(Value::as_object) else {
            return (IDENTITY_TRANSFORM, 1.0);
        };

        let opacity = if include_opacity {
            let op_prop = parse_scalar_prop(ks.get("o"), 100.0);
            if let Some(track) = self.build_scalar_track(
                node_id,
                IrChannel::Opacity,
                &op_prop,
                0.01,
                time_offset,
                time_stretch,
            ) {
                self.tracks.push(track);
            }
            (op_prop.initial() * 0.01).clamp(0.0, 1.0)
        } else {
            1.0
        };

        let anchor = parse_vec2_prop(ks.get("a"), [0.0, 0.0]);
        let (pos, pos_sep) = parse_position_prop(ks.get("p"));
        let scale = parse_vec2_prop(ks.get("s"), [100.0, 100.0]);
        let mut rot = parse_scalar_prop(ks.get("r").or_else(|| ks.get("rz")), 0.0);
        if auto_orient
            && (pos.is_animated()
                || pos_sep
                    .as_ref()
                    .is_some_and(|(x, y)| x.is_animated() || y.is_animated()))
        {
            rot = combine_rot_with_auto_orient(&rot, &pos, pos_sep.as_ref(), self.comp_ip, self.comp_op);
        }
        let skew = parse_scalar_prop(ks.get("sk"), 0.0);
        let skew_axis = parse_scalar_prop(ks.get("sa"), 0.0);

        let any_anim = self.duration > 1e-4
            && (anchor.is_animated()
                || pos.is_animated()
                || pos_sep
                    .as_ref()
                    .is_some_and(|(x, y)| x.is_animated() || y.is_animated())
                || scale.is_animated()
                || rot.is_animated()
                || skew.is_animated()
                || skew_axis.is_animated());

        if !any_anim {
            let p0 = match &pos_sep {
                Some((px, py)) => [px.initial(), py.initial()],
                None => pos.initial(),
            };
            let a0 = anchor.initial();
            let s0 = scale.initial();
            let r0 = rot.initial();
            let m = compose_lottie_matrix(p0, r0, skew.initial(), skew_axis.initial(), s0, a0);
            return (m, opacity);
        }

        // Emit exact additive transform chain: T(pos) * R(rot) * Skew * S(scale) * T(-anchor).
        if let Some((px, py)) = pos_sep {
            if let Some(tr) = self.build_translate_axis_track(node_id, &px, true, time_offset, time_stretch) {
                self.tracks.push(tr);
            } else if px.initial().abs() > 1e-5 {
                self.push_const_transform(
                    node_id,
                    IrTransformOp::Translate,
                    IrTrackValue::Vec2([px.initial(), 0.0]),
                );
            }
            if let Some(tr) = self.build_translate_axis_track(node_id, &py, false, time_offset, time_stretch)
            {
                self.tracks.push(tr);
            } else if py.initial().abs() > 1e-5 {
                self.push_const_transform(
                    node_id,
                    IrTransformOp::Translate,
                    IrTrackValue::Vec2([0.0, py.initial()]),
                );
            }
        } else if !self.emit_vec2_transform_tracks(
            node_id,
            IrTransformOp::Translate,
            &pos,
            [1.0, 1.0],
            time_offset,
            time_stretch,
        ) {
            let p0 = pos.initial();
            if p0[0].abs() > 1e-5 || p0[1].abs() > 1e-5 {
                self.push_const_transform(node_id, IrTransformOp::Translate, IrTrackValue::Vec2(p0));
            }
        }

        if let Some(tr) = self.build_scalar_track(
            node_id,
            IrChannel::Transform {
                op: IrTransformOp::Rotate,
                origin: [0.0, 0.0],
                additive: true,
            },
            &rot,
            1.0,
            time_offset,
            time_stretch,
        ) {
            self.tracks.push(tr);
        } else if rot.initial().abs() > 1e-5 {
            self.push_const_transform(node_id, IrTransformOp::Rotate, IrTrackValue::Scalar(rot.initial()));
        }

        if skew.is_animated() || skew_axis.is_animated() {
            let has_axis = skew_axis.is_animated() || skew_axis.initial().abs() > 1e-5;
            if has_axis {
                if let Some(tr) = self.build_scalar_track(
                    node_id,
                    IrChannel::Transform {
                        op: IrTransformOp::Rotate,
                        origin: [0.0, 0.0],
                        additive: true,
                    },
                    &skew_axis,
                    -1.0,
                    time_offset,
                    time_stretch,
                ) {
                    self.tracks.push(tr);
                } else {
                    self.push_const_transform(
                        node_id,
                        IrTransformOp::Rotate,
                        IrTrackValue::Scalar(-skew_axis.initial()),
                    );
                }
            }
            if let Some(tr) = self.build_scalar_track(
                node_id,
                IrChannel::Transform {
                    op: IrTransformOp::SkewX,
                    origin: [0.0, 0.0],
                    additive: true,
                },
                &skew,
                -1.0,
                time_offset,
                time_stretch,
            ) {
                self.tracks.push(tr);
            } else if skew.initial().abs() > 1e-5 {
                self.push_const_transform(
                    node_id,
                    IrTransformOp::SkewX,
                    IrTrackValue::Scalar(-skew.initial()),
                );
            }
            if has_axis {
                if let Some(tr) = self.build_scalar_track(
                    node_id,
                    IrChannel::Transform {
                        op: IrTransformOp::Rotate,
                        origin: [0.0, 0.0],
                        additive: true,
                    },
                    &skew_axis,
                    1.0,
                    time_offset,
                    time_stretch,
                ) {
                    self.tracks.push(tr);
                } else {
                    self.push_const_transform(
                        node_id,
                        IrTransformOp::Rotate,
                        IrTrackValue::Scalar(skew_axis.initial()),
                    );
                }
            }
        } else if skew.initial().abs() > 1e-5 {
            let sk_mat = lottie_skew_matrix(skew.initial(), skew_axis.initial());
            self.push_const_transform(node_id, IrTransformOp::Matrix, IrTrackValue::Mat6(sk_mat));
        }

        if !self.emit_vec2_transform_tracks(
            node_id,
            IrTransformOp::Scale,
            &scale,
            [0.01, 0.01],
            time_offset,
            time_stretch,
        ) {
            let s0 = scale.initial();
            if (s0[0] - 100.0).abs() > 1e-4 || (s0[1] - 100.0).abs() > 1e-4 {
                self.push_const_transform(
                    node_id,
                    IrTransformOp::Scale,
                    IrTrackValue::Vec2([s0[0] * 0.01, s0[1] * 0.01]),
                );
            }
        }

        if !self.emit_vec2_transform_tracks(
            node_id,
            IrTransformOp::Translate,
            &anchor,
            [-1.0, -1.0],
            time_offset,
            time_stretch,
        ) {
            let a0 = anchor.initial();
            if a0[0].abs() > 1e-5 || a0[1].abs() > 1e-5 {
                self.push_const_transform(
                    node_id,
                    IrTransformOp::Translate,
                    IrTrackValue::Vec2([-a0[0], -a0[1]]),
                );
            }
        }

        (IDENTITY_TRANSFORM, opacity)
    }

    pub(super) fn push_const_transform(&mut self, node_id: u32, op: IrTransformOp, value: IrTrackValue) {
        self.tracks.push(IrTrack {
            target_node: node_id,
            channel: IrChannel::Transform {
                op,
                origin: [0.0, 0.0],
                additive: true,
            },
            timing: self.comp_timing(),
            keyframes: vec![IrKeyframe {
                time_ms: 0,
                value,
                easing: IrSegEasing::Linear,
            }],
        });
    }

    // ------------------------------------------------------------------------
    // Shape item list lowering (shapes + modifiers + fills/strokes)
    // ------------------------------------------------------------------------
}

impl LowerCtx {
    pub(super) fn lower_layer_masks(
        &mut self,
        layer: &Value,
        time_offset: f32,
        time_stretch: f32,
    ) -> Vec<u16> {
        let Some(masks) = layer.get("masksProperties").and_then(Value::as_array) else {
            return Vec::new();
        };
        let mut out_ids: Vec<u16> = Vec::new();
        let mut pending_add_children: Vec<TreeNode> = Vec::new();
        let flush_add =
            |masks_vec: &mut Vec<PendingMask>, out_ids: &mut Vec<u16>, buf: &mut Vec<TreeNode>| {
                if !buf.is_empty() && masks_vec.len() < MAX_NODES {
                    let mid = masks_vec.len() as u16;
                    masks_vec.push(PendingMask {
                        alpha_mask: true,
                        inverted: false,
                        children: std::mem::take(buf),
                    });
                    out_ids.push(mid);
                }
            };

        for mask in masks {
            let mode = mask.get("mode").and_then(Value::as_str).unwrap_or("a");
            if mode == "n" {
                continue;
            }
            let Some(g) = parse_bezier_geom(mask.get("pt")) else {
                continue;
            };
            let inv = mask.get("inv").and_then(Value::as_bool).unwrap_or(false);
            let op = parse_scalar_prop(mask.get("o"), 100.0);
            let op_is_partial = op.is_animated() || (op.initial() * 0.01) < 0.9999;
            // When an inverted mask also has opacity < 100%, Lottie computes `(1 - C) * O`,
            // NOT `1 - C * O`. Represent `(1 - C) * O` as a full-bounds cover rect carrying `O`
            // masked by an inverted 100%-opacity copy of the mask shape.
            let sid = self.alloc_prov_id();
            let shape = IrShape {
                geom: g.geom,
                fill: IrPaint::Solid(IrColor::rgba(255, 255, 255, 255)),
                fill_opacity: if inv && op_is_partial {
                    1.0
                } else {
                    (op.initial() * 0.01).clamp(0.0, 1.0)
                },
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
            if let Some(ref kfs) = g.morph
                && let Some(tr) = self.build_path_morph_track(sid, kfs, time_offset, time_stretch)
            {
                self.tracks.push(tr);
            }
            if !(inv && op_is_partial)
                && let Some(tr) =
                    self.build_scalar_track(sid, IrChannel::FillOpacity, &op, 0.01, time_offset, time_stretch)
            {
                self.tracks.push(tr);
            }
            let shape_node = TreeNode {
                prov_id: sid,
                kind: TreeKind::Shape(shape),
            };
            let (eff_node, eff_inv) = if inv && op_is_partial && self.masks.len() < MAX_NODES {
                let inv_mid = self.masks.len() as u16;
                self.masks.push(PendingMask {
                    alpha_mask: true,
                    inverted: true,
                    children: vec![shape_node],
                });
                let cover_sid = self.alloc_prov_id();
                if let Some(tr) = self.build_scalar_track(
                    cover_sid,
                    IrChannel::FillOpacity,
                    &op,
                    0.01,
                    time_offset,
                    time_stretch,
                ) {
                    self.tracks.push(tr);
                }
                (
                    TreeNode {
                        prov_id: cover_sid,
                        kind: TreeKind::Shape(IrShape {
                            geom: IrGeom::Rect {
                                x: -1_000_000.0,
                                y: -1_000_000.0,
                                w: 2_000_000.0,
                                h: 2_000_000.0,
                                rx: 0.0,
                                ry: 0.0,
                            },
                            fill: IrPaint::Solid(IrColor::rgba(255, 255, 255, 255)),
                            fill_opacity: (op.initial() * 0.01).clamp(0.0, 1.0),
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
                            mask_id: Some(inv_mid),
                        }),
                    },
                    false,
                )
            } else {
                (shape_node, inv)
            };
            if mode == "a" && !out_ids.is_empty() && self.masks.len() < MAX_NODES {
                // Earlier Subtract/Intersect masks produced `out_ids`; preserve `prev ∪ new_add`
                // by baking the prior mask stack onto a full-bounds cover rect inside the Add union.
                let mut prior_cover = TreeNode {
                    prov_id: self.alloc_prov_id(),
                    kind: TreeKind::Shape(IrShape {
                        geom: IrGeom::Rect {
                            x: -1_000_000.0,
                            y: -1_000_000.0,
                            w: 2_000_000.0,
                            h: 2_000_000.0,
                            rx: 0.0,
                            ry: 0.0,
                        },
                        fill: IrPaint::Solid(IrColor::rgba(255, 255, 255, 255)),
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
                    }),
                };
                for mid in out_ids.drain(..) {
                    prior_cover = TreeNode {
                        prov_id: self.alloc_prov_id(),
                        kind: TreeKind::Group {
                            transform: IDENTITY_TRANSFORM,
                            opacity: 1.0,
                            visible: true,
                            clip_id: None,
                            mask_id: Some(mid),
                            children: vec![prior_cover],
                        },
                    };
                }
                pending_add_children.push(prior_cover);
            }
            if mode == "a" && !eff_inv {
                pending_add_children.push(eff_node);
            } else if mode == "a" && eff_inv {
                let has_other_add = !pending_add_children.is_empty()
                    || masks
                        .iter()
                        .filter(|m| m.get("mode").and_then(Value::as_str).unwrap_or("a") == "a")
                        .count()
                        > 1;
                if has_other_add && self.masks.len() < MAX_NODES {
                    let inv_mid = self.masks.len() as u16;
                    self.masks.push(PendingMask {
                        alpha_mask: true,
                        inverted: true,
                        children: vec![eff_node],
                    });
                    let cover_sid = self.alloc_prov_id();
                    pending_add_children.push(TreeNode {
                        prov_id: cover_sid,
                        kind: TreeKind::Shape(IrShape {
                            geom: IrGeom::Rect {
                                x: -1_000_000.0,
                                y: -1_000_000.0,
                                w: 2_000_000.0,
                                h: 2_000_000.0,
                                rx: 0.0,
                                ry: 0.0,
                            },
                            fill: IrPaint::Solid(IrColor::rgba(255, 255, 255, 255)),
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
                            mask_id: Some(inv_mid),
                        }),
                    });
                } else {
                    flush_add(&mut self.masks, &mut out_ids, &mut pending_add_children);
                    if self.masks.len() < MAX_NODES {
                        let mid = self.masks.len() as u16;
                        self.masks.push(PendingMask {
                            alpha_mask: true,
                            inverted: true,
                            children: vec![eff_node],
                        });
                        out_ids.push(mid);
                    }
                }
            } else if mode == "f" && !eff_inv && !pending_add_children.is_empty() {
                let mut merged_single = false;
                if !op_is_partial
                    && g.morph.is_none()
                    && pending_add_children.len() == 1
                    && !self
                        .tracks
                        .iter()
                        .any(|tr| tr.target_node == pending_add_children[0].prov_id)
                    && let TreeKind::Shape(ref mut prev_sh) = pending_add_children[0].kind
                    && let TreeKind::Shape(ref cur_sh) = eff_node.kind
                    && prev_sh.fill_opacity >= 0.9999
                    && prev_sh.mask_id.is_none()
                {
                    let mut merged = Vec::new();
                    append_geom_as_path_cmds(&prev_sh.geom, &mut merged);
                    append_geom_as_path_cmds(&cur_sh.geom, &mut merged);
                    if merged.len() <= MAX_CMDS {
                        prev_sh.geom = IrGeom::Path(merged);
                        prev_sh.fill_rule_evenodd = true;
                        merged_single = true;
                    }
                }
                if !merged_single {
                    fn clone_with_tracks(
                        node: &TreeNode,
                        src_tracks: &[IrTrack],
                        cloned_tracks: &mut Vec<IrTrack>,
                        next_id: &mut impl FnMut() -> u32,
                    ) -> TreeNode {
                        let prov_id = next_id();
                        for tr in src_tracks {
                            if tr.target_node == node.prov_id {
                                let mut c = tr.clone();
                                c.target_node = prov_id;
                                cloned_tracks.push(c);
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
                                    .map(|c| clone_with_tracks(c, src_tracks, cloned_tracks, next_id))
                                    .collect(),
                            },
                        };
                        TreeNode { prov_id, kind }
                    }
                    if self.masks.len() + 2 <= MAX_NODES {
                        // Exact `A XOR B = (A \ B) U (B \ A)` supporting multiple, overlapping,
                        // partial-opacity, and animated Add/Difference masks.
                        let prev_add = std::mem::take(&mut pending_add_children);
                        let mut next_prov = self.next_prov_id;
                        let mut alloc_id = || {
                            let id = next_prov;
                            next_prov = next_prov.saturating_add(1);
                            id
                        };
                        let mut extra_tracks = Vec::new();
                        let b_clone =
                            clone_with_tracks(&eff_node, &self.tracks, &mut extra_tracks, &mut alloc_id);
                        let a_clones: Vec<TreeNode> = prev_add
                            .iter()
                            .map(|n| clone_with_tracks(n, &self.tracks, &mut extra_tracks, &mut alloc_id))
                            .collect();
                        let g1_id = alloc_id();
                        let g2_id = alloc_id();
                        self.next_prov_id = next_prov;
                        self.tracks.extend(extra_tracks);

                        let mask_not_b = self.masks.len() as u16;
                        self.masks.push(PendingMask {
                            alpha_mask: true,
                            inverted: true,
                            children: vec![b_clone],
                        });
                        let mask_not_a = self.masks.len() as u16;
                        self.masks.push(PendingMask {
                            alpha_mask: true,
                            inverted: true,
                            children: a_clones,
                        });
                        pending_add_children.push(TreeNode {
                            prov_id: g1_id,
                            kind: TreeKind::Group {
                                transform: IDENTITY_TRANSFORM,
                                opacity: 1.0,
                                visible: true,
                                clip_id: None,
                                mask_id: Some(mask_not_b),
                                children: prev_add,
                            },
                        });
                        pending_add_children.push(TreeNode {
                            prov_id: g2_id,
                            kind: TreeKind::Group {
                                transform: IDENTITY_TRANSFORM,
                                opacity: 1.0,
                                visible: true,
                                clip_id: None,
                                mask_id: Some(mask_not_a),
                                children: vec![eff_node],
                            },
                        });
                    } else {
                        flush_add(&mut self.masks, &mut out_ids, &mut pending_add_children);
                    }
                }
            } else {
                flush_add(&mut self.masks, &mut out_ids, &mut pending_add_children);
                let inverted = match mode {
                    "s" => !eff_inv,
                    _ => eff_inv,
                };
                if self.masks.len() < MAX_NODES {
                    let mid = self.masks.len() as u16;
                    self.masks.push(PendingMask {
                        alpha_mask: true,
                        inverted,
                        children: vec![eff_node],
                    });
                    out_ids.push(mid);
                }
            }
        }
        flush_add(&mut self.masks, &mut out_ids, &mut pending_add_children);
        out_ids
    }
}
