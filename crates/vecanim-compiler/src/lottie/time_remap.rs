use super::parsers::*;
use super::props::*;
use super::*;

pub(super) struct JsonNumericKf {
    pub(super) t: f32,
    pub(super) vals: Vec<f32>,
    pub(super) easings: Vec<IrSegEasing>,
    pub(super) to: Option<Vec<f32>>,
    pub(super) ti: Option<Vec<f32>>,
}

pub(super) fn eval_json_numeric_kfs(kfs: &[Value], frame: f32) -> Option<Value> {
    let mut parsed: Vec<JsonNumericKf> = Vec::with_capacity(kfs.len());
    let mut is_scalar = false;
    for (idx, kf) in kfs.iter().enumerate() {
        let obj = kf.as_object()?;
        let t = f32_field(obj.get("t")).unwrap_or(0.0);
        let s_val = obj
            .get("s")
            .or_else(|| if idx > 0 { kfs[idx - 1].get("e") } else { None })?;
        let vals: Vec<f32> = if let Some(n) = f32_from_val(s_val) {
            is_scalar = true;
            vec![n]
        } else {
            let arr = s_val.as_array()?;
            arr.iter().filter_map(f32_from_val).collect()
        };
        if vals.is_empty() {
            return None;
        }
        let is_hold = obj.get("h").and_then(Value::as_i64) == Some(1);
        let easings: Vec<IrSegEasing> = (0..vals.len())
            .map(|axis| {
                if is_hold {
                    IrSegEasing::Discrete
                } else {
                    parse_kf_easing_axis(obj, axis)
                }
            })
            .collect();
        let to = obj
            .get("to")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(f32_from_val).collect::<Vec<f32>>())
            .filter(|v| v.iter().any(|x| x.abs() > 1e-6));
        let ti = obj
            .get("ti")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(f32_from_val).collect::<Vec<f32>>())
            .filter(|v| v.iter().any(|x| x.abs() > 1e-6));
        parsed.push(JsonNumericKf {
            t,
            vals,
            easings,
            to,
            ti,
        });
    }
    if parsed.is_empty() {
        return None;
    }
    let out_vec: Vec<f32> = if frame <= parsed[0].t || parsed.len() == 1 {
        parsed[0].vals.clone()
    } else if frame >= parsed.last().unwrap().t {
        parsed.last().unwrap().vals.clone()
    } else {
        let mut seg = 0usize;
        while seg + 2 < parsed.len() && frame >= parsed[seg + 1].t {
            seg += 1;
        }
        let a = &parsed[seg];
        let b = &parsed[seg + 1];
        let span = b.t - a.t;
        let len = a.vals.len().min(b.vals.len());
        let has_spatial = a.to.is_some() || a.ti.is_some();
        if has_spatial && len >= 2 {
            let u = if span.abs() <= 1e-6 {
                1.0
            } else {
                a.easings[0].evaluate_ratio_f64(f64::from(frame - a.t), f64::from(span))
            };
            let to = [
                a.to.as_ref().and_then(|v| v.first().copied()).unwrap_or(0.0),
                a.to.as_ref().and_then(|v| v.get(1).copied()).unwrap_or(0.0),
            ];
            let ti = [
                a.ti.as_ref().and_then(|v| v.first().copied()).unwrap_or(0.0),
                a.ti.as_ref().and_then(|v| v.get(1).copied()).unwrap_or(0.0),
            ];
            let pt2 = eval_spatial_cubic([a.vals[0], a.vals[1]], to, [b.vals[0], b.vals[1]], ti, u);
            let mut out = vec![pt2[0], pt2[1]];
            for i in 2..len {
                let ui = if span.abs() <= 1e-6 {
                    1.0
                } else {
                    a.easings[i].evaluate_ratio_f64(f64::from(frame - a.t), f64::from(span))
                };
                out.push(a.vals[i] + (b.vals[i] - a.vals[i]) * ui);
            }
            out
        } else {
            (0..len)
                .map(|i| {
                    let u = if span.abs() <= 1e-6 {
                        1.0
                    } else {
                        a.easings[i].evaluate_ratio_f64(f64::from(frame - a.t), f64::from(span))
                    };
                    a.vals[i] + (b.vals[i] - a.vals[i]) * u
                })
                .collect()
        }
    };
    if is_scalar && out_vec.len() == 1 {
        Some(serde_json::json!(out_vec[0]))
    } else {
        Some(serde_json::json!(out_vec))
    }
}

pub(super) fn eval_json_bezier_kfs(kfs: &[Value], frame: f32) -> Option<Value> {
    fn extract_bez(v: &Value) -> Option<&serde_json::Map<String, Value>> {
        if let Some(arr) = v.as_array() {
            arr.first()?.as_object()
        } else {
            v.as_object()
        }
    }
    let mut parsed: Vec<(f32, &serde_json::Map<String, Value>, IrSegEasing)> = Vec::with_capacity(kfs.len());
    for (idx, kf) in kfs.iter().enumerate() {
        let obj = kf.as_object()?;
        let t = f32_field(obj.get("t")).unwrap_or(0.0);
        let s_val = obj
            .get("s")
            .or_else(|| if idx > 0 { kfs[idx - 1].get("e") } else { None })?;
        let bez = extract_bez(s_val)?;
        if !bez.contains_key("v") {
            return None;
        }
        let easing = if obj.get("h").and_then(Value::as_i64) == Some(1) {
            IrSegEasing::Discrete
        } else {
            parse_kf_easing(obj)
        };
        parsed.push((t, bez, easing));
    }
    if parsed.is_empty() {
        return None;
    }
    if frame <= parsed[0].0 || parsed.len() == 1 {
        return Some(Value::Object(parsed[0].1.clone()));
    }
    if frame >= parsed.last().unwrap().0 {
        return Some(Value::Object(parsed.last().unwrap().1.clone()));
    }
    let mut seg = 0usize;
    while seg + 2 < parsed.len() && frame >= parsed[seg + 1].0 {
        seg += 1;
    }
    let (t0, b0, easing) = parsed[seg];
    let (t1, b1, _) = parsed[seg + 1];
    let span = t1 - t0;
    let u = if span.abs() <= 1e-6 {
        1.0
    } else {
        easing.evaluate_ratio_f64(f64::from(frame - t0), f64::from(span))
    };
    let lerp_pts = |k: &str| -> Option<Value> {
        let a = b0.get(k)?.as_array()?;
        let b = b1.get(k)?.as_array()?;
        if a.len() != b.len() {
            return Some(Value::Array(if u < 0.5 { a.clone() } else { b.clone() }));
        }
        let mut out = Vec::with_capacity(a.len());
        for (pa, pb) in a.iter().zip(b.iter()) {
            let xa = pa.get(0).and_then(f32_from_val).unwrap_or(0.0);
            let ya = pa.get(1).and_then(f32_from_val).unwrap_or(0.0);
            let xb = pb.get(0).and_then(f32_from_val).unwrap_or(0.0);
            let yb = pb.get(1).and_then(f32_from_val).unwrap_or(0.0);
            out.push(serde_json::json!([xa + (xb - xa) * u, ya + (yb - ya) * u]));
        }
        Some(Value::Array(out))
    };
    let mut res = b0.clone();
    if let Some(v) = lerp_pts("v") {
        res.insert("v".to_owned(), v);
    }
    if let Some(i) = lerp_pts("i") {
        res.insert("i".to_owned(), i);
    }
    if let Some(o) = lerp_pts("o") {
        res.insert("o".to_owned(), o);
    }
    Some(Value::Object(res))
}

pub(super) fn freeze_lottie_value(val: &mut Value, frame: f32, depth: u8) {
    if depth > 48 {
        return;
    }
    match val {
        Value::Object(map) => {
            if is_lottie_prop_animated(map)
                && let Some(k_arr) = map.get("k").and_then(Value::as_array)
                && k_arr.first().and_then(Value::as_object).is_some()
                && let Some(static_k) =
                    eval_json_numeric_kfs(k_arr, frame).or_else(|| eval_json_bezier_kfs(k_arr, frame))
            {
                map.insert("a".to_owned(), Value::from(0));
                map.insert("k".to_owned(), static_k);
                return;
            }
            for child in map.values_mut() {
                freeze_lottie_value(child, frame, depth + 1);
            }
        },
        Value::Array(arr) => {
            for item in arr {
                freeze_lottie_value(item, frame, depth + 1);
            }
        },
        _ => {},
    }
}

pub(super) fn freeze_layers_at_frame(
    layers: &[Value],
    target_lf: f32,
    comp_ip: f32,
    comp_op: f32,
    precomps: &HashMap<String, Vec<Value>>,
    fr: f32,
    depth: u8,
) -> Vec<Value> {
    if depth > MAX_TREE_DEPTH {
        return Vec::new();
    }
    // Collect parent `ind`s transitively referenced by any active or matte layer so inactive
    // parent layers are preserved as non-rendering Null (`ty: 3`) transform carriers.
    let mut by_ind: HashMap<i64, &Value> = HashMap::new();
    for layer in layers {
        if let Some(ind) = layer.get("ind").and_then(Value::as_i64) {
            by_ind.insert(ind, layer);
        }
    }
    let mut needed_parents: HashSet<i64> = HashSet::new();
    for layer in layers {
        let ty = layer.get("ty").and_then(Value::as_i64).unwrap_or(-1);
        let lip = f32_field(layer.get("ip")).unwrap_or(0.0);
        let lop = f32_field(layer.get("op")).unwrap_or(comp_op);
        let is_matte_src = layer.get("td").and_then(Value::as_i64).is_some_and(|v| v > 0);
        let active = lop > lip && target_lf >= lip - 1e-4 && target_lf < lop - 1e-4;
        if active || ty == 3 || is_matte_src {
            let mut cur_p = layer.get("parent").and_then(Value::as_i64);
            let mut guard = 0u8;
            while let Some(pid) = cur_p {
                guard += 1;
                if guard > 64 || !needed_parents.insert(pid) {
                    break;
                }
                cur_p = by_ind
                    .get(&pid)
                    .and_then(|pl| pl.get("parent").and_then(Value::as_i64));
            }
        }
    }

    let mut out = Vec::with_capacity(layers.len());
    for layer in layers {
        let ty = layer.get("ty").and_then(Value::as_i64).unwrap_or(-1);
        let lip = f32_field(layer.get("ip")).unwrap_or(0.0);
        let lop = f32_field(layer.get("op")).unwrap_or(comp_op);
        let is_null = ty == 3;
        let is_matte_src = layer.get("td").and_then(Value::as_i64).is_some_and(|v| v > 0);
        let is_needed_parent = layer
            .get("ind")
            .and_then(Value::as_i64)
            .is_some_and(|id| needed_parents.contains(&id));
        let active = lop > lip && target_lf >= lip - 1e-4 && target_lf < lop - 1e-4;
        if !active && !is_null && !is_matte_src && !is_needed_parent {
            continue;
        }
        let mut cloned = layer.clone();
        // If the layer uses auto-orient (`ao == 1`) with an animated position, bake the motion
        // tangent at `target_lf` into rotation before freezing `ks.p` to a static coordinate.
        if cloned.get("ao").and_then(Value::as_i64) == Some(1)
            && let Some(ks) = cloned.get("ks")
        {
            let (pos, pos_sep) = parse_position_prop(ks.get("p"));
            let pos_anim = pos.is_animated()
                || pos_sep
                    .as_ref()
                    .is_some_and(|(px, py)| px.is_animated() || py.is_animated());
            if pos_anim {
                let eval_p = |f: f32| -> [f32; 2] {
                    match &pos_sep {
                        Some((px, py)) => [px.eval_at_frame(f), py.eval_at_frame(f)],
                        None => pos.eval_at_frame(f),
                    }
                };
                let dt = 0.01_f32;
                // Match live `ao` corner semantics: sample outgoing (forward) tangent first,
                // falling back to incoming (backward) tangent only when stationary ahead.
                let p0 = eval_p(target_lf);
                let pf = eval_p(target_lf + dt);
                let mut dx = pf[0] - p0[0];
                let mut dy = pf[1] - p0[1];
                if dx.d_hypot(dy) <= 1e-5 {
                    let pf2 = eval_p(target_lf + dt * 4.0);
                    dx = pf2[0] - p0[0];
                    dy = pf2[1] - p0[1];
                    if dx.d_hypot(dy) <= 1e-5 {
                        let pb = eval_p(target_lf - dt);
                        dx = p0[0] - pb[0];
                        dy = p0[1] - pb[1];
                        if dx.d_hypot(dy) <= 1e-5 {
                            let pb2 = eval_p(target_lf - dt * 4.0);
                            dx = p0[0] - pb2[0];
                            dy = p0[1] - pb2[1];
                        }
                    }
                }
                if dx.d_hypot(dy) <= 1e-5 {
                    // When frozen after the last motion keyframe (or before the first), preserve
                    // the nearest non-zero motion segment's tangent just like the live `ao` path.
                    let mut kf_times: Vec<f32> = Vec::new();
                    match &pos_sep {
                        Some((px, py)) => {
                            kf_times.extend(px.keyframes.iter().map(|k| k.frame));
                            kf_times.extend(py.keyframes.iter().map(|k| k.frame));
                        },
                        None => {
                            kf_times.extend(pos.keyframes.iter().map(|k| k.frame));
                        },
                    }
                    kf_times.sort_by(|a, b| a.total_cmp(b));
                    kf_times.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
                    // Search backwards from `target_lf` first.
                    for &kf in kf_times.iter().rev() {
                        if kf > target_lf + 1e-4 {
                            continue;
                        }
                        let q1 = eval_p(kf);
                        let q0 = eval_p(kf - dt * 4.0);
                        let tx = q1[0] - q0[0];
                        let ty = q1[1] - q0[1];
                        if tx.d_hypot(ty) > 1e-5 {
                            dx = tx;
                            dy = ty;
                            break;
                        }
                    }
                    // If still stationary (e.g. frozen before first keyframe), search forwards.
                    if dx.d_hypot(dy) <= 1e-5 {
                        for &kf in &kf_times {
                            if kf < target_lf - 1e-4 {
                                continue;
                            }
                            let q0 = eval_p(kf);
                            let q1 = eval_p(kf + dt * 4.0);
                            let tx = q1[0] - q0[0];
                            let ty = q1[1] - q0[1];
                            if tx.d_hypot(ty) > 1e-5 {
                                dx = tx;
                                dy = ty;
                                break;
                            }
                        }
                    }
                }
                if dx.d_hypot(dy) > 1e-5 {
                    let ao_deg = dy.d_atan2(dx).to_degrees();
                    let rot_prop = parse_scalar_prop(ks.get("r").or_else(|| ks.get("rz")), 0.0);
                    let final_rot = rot_prop.eval_at_frame(target_lf) + ao_deg;
                    if let Some(ks_mut) = cloned.get_mut("ks").and_then(Value::as_object_mut) {
                        ks_mut.insert("r".to_owned(), serde_json::json!({ "a": 0, "k": final_rot }));
                    }
                    if let Some(obj) = cloned.as_object_mut() {
                        obj.insert("ao".to_owned(), serde_json::json!(0));
                    }
                }
            }
        }
        freeze_lottie_value(&mut cloned, target_lf, 0);
        if let Some(obj) = cloned.as_object_mut() {
            if !active && !is_null && !is_matte_src && is_needed_parent {
                // Keep inactive parent solely as a Null transform carrier.
                obj.insert("ty".to_owned(), serde_json::json!(3));
                obj.insert("ip".to_owned(), serde_json::json!(comp_ip));
                obj.insert("op".to_owned(), serde_json::json!(comp_op));
            } else if active || is_null {
                obj.insert("ip".to_owned(), serde_json::json!(comp_ip));
                obj.insert("op".to_owned(), serde_json::json!(comp_op));
            } else {
                // Hidden matte source remains inactive across composition.
                obj.insert("ip".to_owned(), serde_json::json!(comp_op + 1.0));
                obj.insert("op".to_owned(), serde_json::json!(comp_op + 1.0));
            }
            if ty == 0
                && !obj.contains_key("tm")
                && let Some(ref_id) = obj.get("refId").and_then(Value::as_str)
                && precomps.contains_key(ref_id)
            {
                let st = f32_field(obj.get("st")).unwrap_or(0.0);
                let sr = f32_field(obj.get("sr")).unwrap_or(1.0);
                let sub_lf = if sr.abs() > 1e-5 {
                    (target_lf - st) / sr
                } else {
                    0.0
                };
                obj.insert("tm".to_owned(), serde_json::json!({"a": 0, "k": sub_lf / fr}));
            }
        }
        out.push(cloned);
    }
    out
}

pub(super) fn remap_lottie_value_with_samples(val: &mut Value, samples: &[(f32, f32, bool)], depth: u8) {
    if depth > 48 {
        return;
    }
    match val {
        Value::Object(map) => {
            if is_lottie_prop_animated(map)
                && let Some(k_arr) = map.get("k").and_then(Value::as_array)
                && k_arr.first().and_then(Value::as_object).is_some()
            {
                let mut new_kfs = Vec::with_capacity(samples.len());
                let mut ok = true;
                let is_hold_at_local = |lf: f32| -> bool {
                    let mut active_h = false;
                    for kf in k_arr {
                        if let Some(kt) = f32_field(kf.get("t")) {
                            if kt <= lf + 1e-4 {
                                active_h = kf.get("h").and_then(Value::as_i64) == Some(1);
                            } else {
                                break;
                            }
                        }
                    }
                    active_h
                };
                for &(comp_f, local_f, is_tm_hold) in samples {
                    let Some(ev) = eval_json_numeric_kfs(k_arr, local_f)
                        .or_else(|| eval_json_bezier_kfs(k_arr, local_f))
                    else {
                        ok = false;
                        break;
                    };
                    let s_val = if ev.is_object() {
                        Value::Array(vec![ev])
                    } else {
                        ev
                    };
                    if is_tm_hold || is_hold_at_local(local_f) {
                        new_kfs.push(serde_json::json!({
                            "t": comp_f,
                            "s": s_val,
                            "h": 1,
                        }));
                    } else {
                        new_kfs.push(serde_json::json!({
                            "t": comp_f,
                            "s": s_val,
                            "i": {"x": [0.5], "y": [0.5]},
                            "o": {"x": [0.5], "y": [0.5]},
                        }));
                    }
                }
                if ok && !new_kfs.is_empty() {
                    map.insert("k".to_owned(), Value::Array(new_kfs));
                    return;
                }
            }
            for child in map.values_mut() {
                remap_lottie_value_with_samples(child, samples, depth + 1);
            }
        },
        Value::Array(arr) => {
            for item in arr {
                remap_lottie_value_with_samples(item, samples, depth + 1);
            }
        },
        _ => {},
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn remap_layers_with_tm(
    layers: &[Value],
    tm: &ScalarProp,
    precomps: &HashMap<String, Vec<Value>>,
    fr: f32,
    comp_ip: f32,
    comp_op: f32,
    time_offset: f32,
    time_stretch: f32,
) -> Vec<Value> {
    let span = (comp_op - comp_ip).max(1.0);
    let steps = (span.ceil() as usize).clamp(2, 96);
    let stretch = if time_stretch.abs() > 1e-5 {
        time_stretch
    } else {
        1.0
    };
    let eval_local_at_comp = |comp_f: f32| -> f32 {
        let precomp_outer_f = (comp_f - time_offset) / stretch;
        tm.eval_at_frame(precomp_outer_f) * fr
    };
    let is_tm_hold_at_comp = |comp_f: f32| -> bool {
        let precomp_outer_f = (comp_f - time_offset) / stretch;
        let mut active_h = false;
        for kf in &tm.keyframes {
            if kf.frame <= precomp_outer_f + 1e-4 {
                active_h = matches!(kf.easing, IrSegEasing::Discrete);
            } else {
                break;
            }
        }
        active_h
    };
    let mut comp_frames: Vec<f32> = (0..=steps)
        .map(|i| comp_ip + span * (i as f32 / steps as f32))
        .collect();
    // Include exact `tm` keyframe timestamps, pre-jump timestamps before `tm` hold transitions,
    // and dense interior subdivisions on overshoot Bezier `tm` segments.
    for (i, kf) in tm.keyframes.iter().enumerate() {
        let cf = kf.frame * stretch + time_offset;
        if cf >= comp_ip && cf <= comp_op {
            comp_frames.push(cf);
        }
        if let Some(next_kf) = tm.keyframes.get(i + 1) {
            let next_cf = next_kf.frame * stretch + time_offset;
            if matches!(kf.easing, IrSegEasing::Discrete) && next_cf > cf + 2e-3 {
                let pre = (next_cf - 1e-3).clamp(comp_ip, comp_op);
                if pre >= comp_ip && pre <= comp_op {
                    comp_frames.push(pre);
                }
            }
            if let IrSegEasing::CubicBezier([x1, y1, x2, y2]) = kf.easing
                && (y1 < 0.0 || y1 > 1.0 || y2 < 0.0 || y2 > 1.0)
                && next_cf > cf + 1e-3
            {
                // Include analytical local extrema (`dB_y/dt = 0`) so narrow overshoot peaks
                // are always present in `base_grid` before boundary crossing bisection.
                let qa = f64::from(1.0 - 3.0 * y2 + 3.0 * y1);
                let qb = f64::from(2.0 * y2 - 4.0 * y1);
                let qc = f64::from(y1);
                let mut ext_ts = [f64::NAN; 2];
                let mut ext_n = 0usize;
                if qa.abs() > 1e-12 {
                    let disc = qb * qb - 4.0 * qa * qc;
                    if disc >= 0.0 {
                        let s = disc.sqrt();
                        ext_ts[0] = (-qb - s) / (2.0 * qa);
                        ext_ts[1] = (-qb + s) / (2.0 * qa);
                        ext_n = 2;
                    }
                } else if qb.abs() > 1e-12 {
                    ext_ts[0] = -qc / qb;
                    ext_n = 1;
                }
                for &t in &ext_ts[..ext_n] {
                    if t > 1e-6 && t < 1.0 - 1e-6 {
                        let om = 1.0 - t;
                        let bx =
                            3.0 * om * om * t * f64::from(x1) + 3.0 * om * t * t * f64::from(x2) + t * t * t;
                        let f = cf + (next_cf - cf) * (bx.clamp(0.0, 1.0) as f32);
                        if f >= comp_ip && f <= comp_op {
                            comp_frames.push(f);
                        }
                    }
                }
                let sub_steps = 16usize;
                for s in 1..sub_steps {
                    let f = cf + (next_cf - cf) * (s as f32 / sub_steps as f32);
                    if f >= comp_ip && f <= comp_op {
                        comp_frames.push(f);
                    }
                }
            }
        }
    }
    comp_frames.sort_by(f32::total_cmp);
    comp_frames.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
    // Solve crossings where `tm(comp_f) * fr` enters or exits any sub-layer's `[ip, op)` window
    // so short-lived (e.g., 1-frame) sub-layers are never skipped by uniform coarse sampling.
    fn collect_local_kf_times(v: &Value, out: &mut Vec<f32>, depth: u8) {
        if depth > 24 || out.len() >= 2048 {
            return;
        }
        match v {
            Value::Object(map) => {
                if is_lottie_prop_animated(map)
                    && let Some(k_arr) = map.get("k").and_then(Value::as_array)
                {
                    for (idx, kf) in k_arr.iter().enumerate() {
                        if let Some(t) = f32_field(kf.get("t")) {
                            out.push(t);
                            if out.len() >= 2048 {
                                return;
                            }
                            if let Some(next_kf) = k_arr.get(idx + 1)
                                && let Some(t_next) = f32_field(next_kf.get("t"))
                                && t_next > t + 1e-3
                            {
                                let has_spatial =
                                    [kf.get("to"), kf.get("ti")].into_iter().flatten().any(|arr| {
                                        arr.as_array().is_some_and(|a| {
                                            a.iter().any(|v| v.as_f64().is_some_and(|x| x.abs() > 1e-4))
                                        })
                                    });
                                let has_curve_ease = kf.get("h").and_then(Value::as_i64) != Some(1)
                                    && (kf.get("o").is_some() || kf.get("i").is_some());
                                if has_spatial || has_curve_ease {
                                    let subdivs = if has_spatial { 8usize } else { 4usize };
                                    for step in 1..subdivs {
                                        if out.len() >= 2048 {
                                            return;
                                        }
                                        out.push(t + (t_next - t) * (step as f32 / subdivs as f32));
                                    }
                                }
                            }
                        }
                    }
                    return;
                }
                for child in map.values() {
                    collect_local_kf_times(child, out, depth + 1);
                }
            },
            Value::Array(arr) => {
                for item in arr {
                    collect_local_kf_times(item, out, depth + 1);
                }
            },
            _ => {},
        }
    }
    let mut vis_bounds: Vec<f32> = Vec::new();
    let mut kf_bounds: Vec<f32> = Vec::new();
    for layer in layers {
        let lip = f32_field(layer.get("ip")).unwrap_or(0.0);
        let lop = f32_field(layer.get("op")).unwrap_or(comp_op);
        if lop > lip {
            vis_bounds.push(lip);
            vis_bounds.push(lop);
            vis_bounds.push((lip + lop) * 0.5);
        }
        collect_local_kf_times(layer, &mut kf_bounds, 0);
    }
    vis_bounds.sort_by(f32::total_cmp);
    vis_bounds.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
    kf_bounds.sort_by(f32::total_cmp);
    kf_bounds.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
    let base_grid = comp_frames.clone();
    let mut extra_crossings: Vec<f32> = Vec::new();
    // Solve layer `[ip, op)` visibility crossings first, scaling the budget with the number of
    // layers so many brief sub-layers never starve later layers out of the sampling grid.
    let vis_budget = (layers.len().saturating_mul(24)).clamp(192, 4096);
    let kf_budget = vis_budget.saturating_add(128).min(4096);
    for (bounds, budget) in [(&vis_bounds, vis_budget), (&kf_bounds, kf_budget)] {
        for pair in base_grid.windows(2) {
            if extra_crossings.len() >= budget {
                break;
            }
            let (c0, c1) = (pair[0], pair[1]);
            let l0 = eval_local_at_comp(c0);
            let l1 = eval_local_at_comp(c1);
            let (lo_l, hi_l) = if l0 <= l1 { (l0, l1) } else { (l1, l0) };
            for &tb in bounds {
                if tb >= lo_l - 1e-4 && tb <= hi_l + 1e-4 && (l1 - l0).abs() > 1e-6 {
                    let mut a = c0;
                    let mut b = c1;
                    let inc = l1 > l0;
                    for _ in 0..16 {
                        let mid = 0.5 * (a + b);
                        let lm = eval_local_at_comp(mid);
                        if (lm < tb) == inc {
                            a = mid;
                        } else {
                            b = mid;
                        }
                    }
                    let c_cross = 0.5 * (a + b);
                    extra_crossings.push(c_cross);
                    // Add tight ±0.01-frame neighbors around every boundary crossing so half-open
                    // `[ip, op)` visibility (including reverse `tm` entering at `op - eps`) updates promptly.
                    let c_after = (c_cross + 1e-2).min(c1);
                    if c_after > c_cross + 1e-4 {
                        extra_crossings.push(c_after);
                    }
                    let c_before = (c_cross - 1e-2).max(c0);
                    if c_before < c_cross - 1e-4 {
                        extra_crossings.push(c_before);
                    }
                    if extra_crossings.len() >= budget {
                        break;
                    }
                }
            }
        }
    }
    comp_frames.extend(extra_crossings);
    comp_frames.sort_by(f32::total_cmp);
    comp_frames.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);

    let samples: Vec<(f32, f32, bool)> = comp_frames
        .into_iter()
        .map(|comp_f| (comp_f, eval_local_at_comp(comp_f), is_tm_hold_at_comp(comp_f)))
        .collect();
    let mut by_ind: HashMap<i64, &Value> = HashMap::new();
    for layer in layers {
        if let Some(ind) = layer.get("ind").and_then(Value::as_i64) {
            by_ind.insert(ind, layer);
        }
    }
    let mut needed_parents: HashSet<i64> = HashSet::new();
    for layer in layers {
        let lip = f32_field(layer.get("ip")).unwrap_or(0.0);
        let lop = f32_field(layer.get("op")).unwrap_or(comp_op);
        let any_vis = samples
            .iter()
            .any(|&(_, lf, _)| lop > lip && lf >= lip - 1e-4 && lf < lop - 1e-4);
        if any_vis {
            let mut cur_p = layer.get("parent").and_then(Value::as_i64);
            let mut guard = 0u8;
            while let Some(pid) = cur_p {
                guard += 1;
                if guard > 64 || !needed_parents.insert(pid) {
                    break;
                }
                cur_p = by_ind
                    .get(&pid)
                    .and_then(|pl| pl.get("parent").and_then(Value::as_i64));
            }
        }
    }
    let mut out = Vec::with_capacity(layers.len());
    for layer in layers {
        let lip = f32_field(layer.get("ip")).unwrap_or(0.0);
        let lop = f32_field(layer.get("op")).unwrap_or(comp_op);
        let ty = layer.get("ty").and_then(Value::as_i64).unwrap_or(-1);
        let is_needed_parent = layer
            .get("ind")
            .and_then(Value::as_i64)
            .is_some_and(|id| needed_parents.contains(&id));
        let mut cloned = layer.clone();
        remap_lottie_value_with_samples(&mut cloned, &samples, 0);
        if let Some(obj) = cloned.as_object_mut() {
            if ty != 3 {
                // Encode exact time-remapped `[lip, lop)` visibility into `ks.o` when needed.
                let vis_flags: Vec<bool> = samples
                    .iter()
                    .map(|&(_, lf, _)| lop > lip && lf >= lip - 1e-4 && lf < lop - 1e-4)
                    .collect();
                if vis_flags.iter().all(|&v| !v) {
                    if is_needed_parent {
                        obj.insert("ty".to_owned(), serde_json::json!(3));
                        obj.insert("ip".to_owned(), serde_json::json!(comp_ip));
                        obj.insert("op".to_owned(), serde_json::json!(comp_op));
                        out.push(cloned);
                    }
                    continue;
                }
                obj.insert("ip".to_owned(), serde_json::json!(comp_ip));
                obj.insert("op".to_owned(), serde_json::json!(comp_op));
                if ty == 0
                    && !obj.contains_key("tm")
                    && let Some(ref_id) = obj.get("refId").and_then(Value::as_str)
                    && precomps.contains_key(ref_id)
                {
                    let st = f32_field(obj.get("st")).unwrap_or(0.0);
                    let sr = f32_field(obj.get("sr")).unwrap_or(1.0);
                    let sr_eff = if sr.abs() > 1e-5 { sr } else { 1.0 };
                    let mut tm_kfs = Vec::with_capacity(samples.len());
                    for &(comp_f, local_f, is_tm_hold) in &samples {
                        let sub_sec = ((local_f - st) / sr_eff) / fr;
                        if is_tm_hold {
                            tm_kfs.push(serde_json::json!({
                                "t": comp_f,
                                "s": [sub_sec],
                                "h": 1,
                            }));
                        } else {
                            tm_kfs.push(serde_json::json!({
                                "t": comp_f,
                                "s": [sub_sec],
                                "i": {"x": [0.5], "y": [0.5]},
                                "o": {"x": [0.5], "y": [0.5]},
                            }));
                        }
                    }
                    obj.insert("tm".to_owned(), serde_json::json!({"a": 1, "k": tm_kfs}));
                    obj.insert("st".to_owned(), serde_json::json!(0.0));
                    obj.insert("sr".to_owned(), serde_json::json!(1.0));
                }
                if vis_flags.iter().any(|&v| !v) {
                    let ks = obj
                        .entry("ks".to_owned())
                        .or_insert_with(|| serde_json::json!({}));
                    if let Some(ks_obj) = ks.as_object_mut() {
                        let base_o = parse_scalar_prop(ks_obj.get("o"), 100.0);
                        let is_base_hold_at = |cf: f32| -> bool {
                            let mut active_h = false;
                            for kf in &base_o.keyframes {
                                if kf.frame <= cf + 1e-4 {
                                    active_h = matches!(kf.easing, IrSegEasing::Discrete);
                                } else {
                                    break;
                                }
                            }
                            active_h
                        };
                        let mut o_kfs: Vec<Value> = Vec::with_capacity(samples.len() * 2);
                        for idx_s in 0..samples.len() {
                            let (comp_f, _, _) = samples[idx_s];
                            let vis = vis_flags[idx_s];
                            let next_vis = vis_flags.get(idx_s + 1).copied();
                            let v = if vis { base_o.eval_at_frame(comp_f) } else { 0.0 };
                            let hold_here = is_base_hold_at(comp_f);
                            match (vis, next_vis) {
                                (true, Some(true)) => {
                                    if hold_here {
                                        o_kfs.push(serde_json::json!({
                                            "t": comp_f,
                                            "s": [v],
                                            "h": 1,
                                        }));
                                    } else {
                                        o_kfs.push(serde_json::json!({
                                            "t": comp_f,
                                            "s": [v],
                                            "i": {"x": [0.5], "y": [0.5]},
                                            "o": {"x": [0.5], "y": [0.5]},
                                        }));
                                    }
                                },
                                (true, Some(false)) => {
                                    let next_f = samples[idx_s + 1].0;
                                    let pre_f = (next_f - 1e-3).max(comp_f);
                                    if !hold_here && pre_f > comp_f + 1e-4 {
                                        o_kfs.push(serde_json::json!({
                                            "t": comp_f,
                                            "s": [v],
                                            "i": {"x": [0.5], "y": [0.5]},
                                            "o": {"x": [0.5], "y": [0.5]},
                                        }));
                                        let v_pre = base_o.eval_at_frame(pre_f);
                                        o_kfs.push(serde_json::json!({
                                            "t": pre_f,
                                            "s": [v_pre],
                                            "h": 1,
                                        }));
                                    } else {
                                        o_kfs.push(serde_json::json!({
                                            "t": comp_f,
                                            "s": [v],
                                            "h": 1,
                                        }));
                                    }
                                },
                                _ => {
                                    o_kfs.push(serde_json::json!({
                                        "t": comp_f,
                                        "s": [v],
                                        "h": 1,
                                    }));
                                },
                            }
                        }
                        ks_obj.insert("o".to_owned(), serde_json::json!({ "a": 1, "k": o_kfs }));
                    }
                }
            } else {
                obj.insert("ip".to_owned(), serde_json::json!(comp_ip));
                obj.insert("op".to_owned(), serde_json::json!(comp_op));
            }
        }
        out.push(cloned);
    }
    out
}
