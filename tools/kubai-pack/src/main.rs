#![recursion_limit = "256"]

mod puppets;
mod sora_builder;

use std::fs;
use std::path::{Path, PathBuf};

use nsh_icons_kubai as kubai;
use vecanim::{
    AssetRef, CellNode, CompiledAsset, NodeOverride, RenderOptions, Rgba8888Surface, rasterize_rgba,
    render_stream,
};
use vecanim_compiler::{CompileOptions, LottieOptions, compile_lottie, compile_svg};
use vecanim_ir::{
    AnimationSpec, AssetFlags, IDENTITY_TRANSFORM, IrAnimHeader, IrChannel, IrColor, IrDirection, IrGeom,
    IrGroup, IrKeyframe, IrNode, IrPaint, IrPathCmd, IrPayload, IrScene, IrSegEasing, IrTrack, IrTrackTiming,
    IrTrackValue, IrTransformOp, PlaybackMode, RestAnchor, mul_affine,
};

#[derive(Clone, Copy)]
enum KubaiStyle {
    Layered,
    Duotone,
    Line,
}

impl KubaiStyle {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Layered => "layered",
            Self::Duotone => "duotone",
            Self::Line => "line",
        }
    }

    const fn enum_variant(self) -> &'static str {
        match self {
            Self::Layered => "IconStyleKind::Layered",
            Self::Duotone => "IconStyleKind::Duotone",
            Self::Line => "IconStyleKind::Line",
        }
    }
}

struct IconEntry {
    id: &'static str,
    name: &'static str,
    label: &'static str,
    category: &'static str,
    style: KubaiStyle,
    accent: [u8; 3],
    recolorable: bool,
    tab5_fps: Option<&'static str>,
    tab5_ms: Option<&'static str>,
}

const CURATED_ICONS: &[IconEntry] = &[
    // Layered (6) — multi-layer vector motion with gradients & depth
    IconEntry {
        id: "layered_folder",
        name: "folder",
        label: "Folder",
        category: "Files",
        style: KubaiStyle::Layered,
        accent: [0xFF, 0x6B, 0x2B],
        recolorable: false,
        tab5_fps: Some("83–85 FPS"),
        tab5_ms: Some("9.0 ms"),
    },
    IconEntry {
        id: "layered_calendar_check",
        name: "calendar-check",
        label: "Calendar",
        category: "Schedule",
        style: KubaiStyle::Layered,
        accent: [0x38, 0xBD, 0xF8],
        recolorable: false,
        tab5_fps: Some("68–70 FPS"),
        tab5_ms: Some("11.9 ms"),
    },
    IconEntry {
        id: "layered_bell_ring",
        name: "bell-ring",
        label: "Bell Ring",
        category: "Alerts",
        style: KubaiStyle::Layered,
        accent: [0xF5, 0x9E, 0x0B],
        recolorable: false,
        tab5_fps: Some("97–99 FPS"),
        tab5_ms: Some("6.8 ms"),
    },
    IconEntry {
        id: "layered_cloud_sun",
        name: "cloud-sun",
        label: "Cloud Sun",
        category: "Weather",
        style: KubaiStyle::Layered,
        accent: [0x60, 0xA5, 0xFA],
        recolorable: false,
        tab5_fps: Some("97–100 FPS"),
        tab5_ms: Some("6.1 ms"),
    },
    IconEntry {
        id: "layered_camera",
        name: "camera",
        label: "Camera",
        category: "Media",
        style: KubaiStyle::Layered,
        accent: [0xA7, 0x8B, 0xFA],
        recolorable: false,
        tab5_fps: Some("128–131 FPS"),
        tab5_ms: Some("4.2 ms"),
    },
    IconEntry {
        id: "layered_alarm_clock",
        name: "alarm-clock",
        label: "Alarm",
        category: "Chrono",
        style: KubaiStyle::Layered,
        accent: [0xFB, 0x71, 0x85],
        recolorable: false,
        tab5_fps: Some("81–93 FPS"),
        tab5_ms: Some("9.2 ms"),
    },
    // Duotone (6) — two-tone solid 16x16 with overshoot spring motion
    IconEntry {
        id: "duotone_cloud_lightning",
        name: "cloud-lightning",
        label: "Storm",
        category: "Weather",
        style: KubaiStyle::Duotone,
        accent: [0xFB, 0xBF, 0x24],
        recolorable: false,
        tab5_fps: Some("128 FPS"),
        tab5_ms: Some("5.1 ms"),
    },
    IconEntry {
        id: "duotone_battery_charging",
        name: "battery-charging",
        label: "Charging",
        category: "Power",
        style: KubaiStyle::Duotone,
        accent: [0x34, 0xD3, 0x99],
        recolorable: false,
        tab5_fps: Some("131 FPS"),
        tab5_ms: Some("1.7 ms"),
    },
    IconEntry {
        id: "duotone_compass",
        name: "compass",
        label: "Compass",
        category: "Nav",
        style: KubaiStyle::Duotone,
        accent: [0x38, 0xBD, 0xF8],
        recolorable: false,
        tab5_fps: Some("131 FPS"),
        tab5_ms: Some("2.4 ms"),
    },
    IconEntry {
        id: "duotone_cpu",
        name: "cpu",
        label: "Processor",
        category: "Hardware",
        style: KubaiStyle::Duotone,
        accent: [0xFF, 0x6B, 0x2B],
        recolorable: false,
        tab5_fps: Some("129 FPS"),
        tab5_ms: Some("4.4 ms"),
    },
    IconEntry {
        id: "duotone_flame",
        name: "flame",
        label: "Flame",
        category: "Energy",
        style: KubaiStyle::Duotone,
        accent: [0xF9, 0x73, 0x16],
        recolorable: false,
        tab5_fps: Some("131 FPS"),
        tab5_ms: Some("2.1 ms"),
    },
    IconEntry {
        id: "duotone_coffee",
        name: "coffee",
        label: "Coffee",
        category: "Studio",
        style: KubaiStyle::Duotone,
        accent: [0xE2, 0xB8, 0x87],
        recolorable: false,
        tab5_fps: Some("129 FPS"),
        tab5_ms: Some("3.8 ms"),
    },
    // Line (6) — 24x24 optical strokes, currentColor runtime recolorable
    IconEntry {
        id: "line_bluetooth_searching",
        name: "bluetooth-searching",
        label: "Bluetooth",
        category: "Radio",
        style: KubaiStyle::Line,
        accent: [0x38, 0xBD, 0xF8],
        recolorable: true,
        tab5_fps: None,
        tab5_ms: None,
    },
    IconEntry {
        id: "line_bell_ring",
        name: "bell-ring",
        label: "Alert",
        category: "Alerts",
        style: KubaiStyle::Line,
        accent: [0xFF, 0x6B, 0x2B],
        recolorable: true,
        tab5_fps: None,
        tab5_ms: None,
    },
    IconEntry {
        id: "line_clock",
        name: "clock",
        label: "Clock",
        category: "Chrono",
        style: KubaiStyle::Line,
        accent: [0xF4, 0xF3, 0xEE],
        recolorable: true,
        tab5_fps: None,
        tab5_ms: None,
    },
    IconEntry {
        id: "line_brush",
        name: "brush",
        label: "Brush",
        category: "Design",
        style: KubaiStyle::Line,
        accent: [0xF4, 0x72, 0xB6],
        recolorable: true,
        tab5_fps: None,
        tab5_ms: None,
    },
    IconEntry {
        id: "line_cloud_sync",
        name: "cloud-sync",
        label: "Cloud Sync",
        category: "Network",
        style: KubaiStyle::Line,
        accent: [0x34, 0xD3, 0x99],
        recolorable: true,
        tab5_fps: None,
        tab5_ms: None,
    },
    IconEntry {
        id: "line_calendar_days",
        name: "calendar-days",
        label: "Schedule",
        category: "Calendar",
        style: KubaiStyle::Line,
        accent: [0xFB, 0xBF, 0x24],
        recolorable: true,
        tab5_fps: None,
        tab5_ms: None,
    },
];

fn approx_eq(a: f32, b: f32) -> bool {
    (a - b).abs() <= 1e-4
}

fn mat_eq(a: [f32; 6], b: [f32; 6]) -> bool {
    a.iter().zip(b.iter()).all(|(x, y)| approx_eq(*x, *y))
}

fn cmds_same_tags(a: &[IrPathCmd], b: &[IrPathCmd]) -> bool {
    if a.len() != b.len() {
        return false;
    }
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

fn cmds_eq(a: &[IrPathCmd], b: &[IrPathCmd]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b.iter()).all(|(x, y)| match (x, y) {
        (IrPathCmd::MoveTo(x1, y1), IrPathCmd::MoveTo(x2, y2))
        | (IrPathCmd::LineTo(x1, y1), IrPathCmd::LineTo(x2, y2)) => {
            approx_eq(*x1, *x2) && approx_eq(*y1, *y2)
        },
        (IrPathCmd::QuadTo(a1, a2, a3, a4), IrPathCmd::QuadTo(b1, b2, b3, b4)) => {
            approx_eq(*a1, *b1) && approx_eq(*a2, *b2) && approx_eq(*a3, *b3) && approx_eq(*a4, *b4)
        },
        (IrPathCmd::CubicTo(a1, a2, a3, a4, a5, a6), IrPathCmd::CubicTo(b1, b2, b3, b4, b5, b6)) => {
            approx_eq(*a1, *b1)
                && approx_eq(*a2, *b2)
                && approx_eq(*a3, *b3)
                && approx_eq(*a4, *b4)
                && approx_eq(*a5, *b5)
                && approx_eq(*a6, *b6)
        },
        (IrPathCmd::Close, IrPathCmd::Close) => true,
        _ => false,
    })
}

fn make_timing(dur_ms: u32, alternate: bool) -> IrTrackTiming {
    IrTrackTiming {
        begin_ms: 0,
        dur_ms,
        cycle_period_ms: None,
        active_dur_ms: None,
        fill_forwards: true,
        fill_backwards: true,
        open_start_closed_end: false,
        direction: if alternate {
            IrDirection::Alternate
        } else {
            IrDirection::Normal
        },
    }
}

fn push_keyframes_dedup<T: Clone>(
    times: &[u32],
    values: &[T],
    eq: impl Fn(&T, &T) -> bool,
    wrap: impl Fn(&T) -> IrTrackValue,
) -> Vec<IrKeyframe> {
    let mut kfs = Vec::with_capacity(times.len());
    for i in 0..times.len() {
        let keep = i == 0
            || i + 1 == times.len()
            || !eq(&values[i - 1], &values[i])
            || !eq(&values[i], &values[i + 1]);
        if keep {
            kfs.push(IrKeyframe {
                time_ms: times[i],
                easing: IrSegEasing::Linear,
                value: wrap(&values[i]),
            });
        }
    }
    kfs
}

fn convert_to_current_color(scene: &mut IrScene, target_rgb: [u8; 3]) {
    let target = IrColor::rgba(target_rgb[0], target_rgb[1], target_rgb[2], 255);
    for node in &mut scene.nodes {
        if let IrNode::Shape(s) = node {
            if s.fill == IrPaint::Solid(target) {
                s.fill = IrPaint::Solid(IrColor::CurrentColor);
            }
            if s.stroke == IrPaint::Solid(target) {
                s.stroke = IrPaint::Solid(IrColor::CurrentColor);
            }
        }
    }
    for track in &mut scene.tracks {
        for kf in &mut track.keyframes {
            if let IrTrackValue::Color(c) = &mut kf.value
                && *c == target
            {
                *c = IrColor::CurrentColor;
            }
        }
    }
}

fn strip_svg_filters(svg: &str) -> String {
    // Kubai Layered SVGs include an optional `<filter>...</filter>` drop-shadow in `<defs>`
    // and `filter="url(...)"` on layers. Strip those so vecanim-compiler lowers to pure
    // native `IrPayload::Vector` scenes suitable for `#![no_std]` MCU rasterization.
    let mut out = String::with_capacity(svg.len());
    let mut rest = svg;
    while let Some(start) = rest.find("<filter") {
        out.push_str(&rest[..start]);
        if let Some(end) = rest[start..].find("</filter>") {
            rest = &rest[start + end + "</filter>".len()..];
        } else {
            break;
        }
    }
    out.push_str(rest);

    let mut clean = String::with_capacity(out.len());
    let mut cur = out.as_str();
    while let Some(pos) = cur.find(" filter=\"url(") {
        clean.push_str(&cur[..pos]);
        let after = &cur[pos + " filter=\"".len()..];
        if let Some(q) = after.find('"') {
            cur = &after[q + 1..];
        } else {
            cur = after;
            break;
        }
    }
    clean.push_str(cur);
    clean
}

fn flatten_scene_transforms(scene: &IrScene, flatten_multi: bool) -> IrScene {
    // When Kubai emits identity `<g>` on frame 0 and `<g transform="...">` on frame k,
    // `compile_svg` may omit the wrapper group on frame 0. Flatten wrapper groups
    // into their children's affine matrix so every frame shares an identical topology.
    let mut out_nodes = Vec::with_capacity(scene.nodes.len());
    let mut out_masks = scene.masks.clone();

    fn emit_range(
        src: &[IrNode],
        range: std::ops::Range<u32>,
        parent_xf: [f32; 6],
        parent_op: f32,
        parent_vis: bool,
        flatten_multi: bool,
        out: &mut Vec<IrNode>,
    ) -> std::ops::Range<u32> {
        let mut children_temp: Vec<IrNode> = Vec::new();
        #[allow(clippy::too_many_arguments)]
        fn collect(
            src: &[IrNode],
            range: std::ops::Range<u32>,
            xf: [f32; 6],
            op: f32,
            vis: bool,
            flatten_multi: bool,
            bucket: &mut Vec<IrNode>,
            out: &mut Vec<IrNode>,
        ) {
            for idx in range {
                match &src[idx as usize] {
                    IrNode::Group(g) => {
                        let combined_xf = mul_affine(xf, g.transform);
                        let combined_op = op * g.opacity;
                        let combined_vis = vis && g.visible;
                        let is_pure_wrapper = g.clip_id.is_none()
                            && g.mask_id.is_none()
                            && (flatten_multi || g.children.len() <= 1);
                        if is_pure_wrapper {
                            collect(
                                src,
                                g.children.clone(),
                                combined_xf,
                                combined_op,
                                combined_vis,
                                flatten_multi,
                                bucket,
                                out,
                            );
                        } else {
                            let child_range = emit_range(
                                src,
                                g.children.clone(),
                                IDENTITY_TRANSFORM,
                                1.0,
                                true,
                                flatten_multi,
                                out,
                            );
                            bucket.push(IrNode::Group(IrGroup {
                                transform: combined_xf,
                                opacity: combined_op,
                                visible: combined_vis,
                                clip_id: g.clip_id,
                                mask_id: g.mask_id,
                                children: child_range,
                            }));
                        }
                    },
                    IrNode::Shape(s) => {
                        let mut sh = s.clone();
                        sh.transform = mul_affine(xf, s.transform);
                        sh.opacity *= op;
                        sh.visible = sh.visible && vis;
                        bucket.push(IrNode::Shape(sh));
                    },
                }
            }
        }
        collect(
            src,
            range,
            parent_xf,
            parent_op,
            parent_vis,
            flatten_multi,
            &mut children_temp,
            out,
        );
        let start = out.len() as u32;
        out.extend(children_temp);
        let end = out.len() as u32;
        start..end
    }

    for mask in &mut out_masks {
        mask.children = emit_range(
            &scene.nodes,
            mask.children.clone(),
            IDENTITY_TRANSFORM,
            1.0,
            true,
            flatten_multi,
            &mut out_nodes,
        );
    }
    let root_children = emit_range(
        &scene.nodes,
        scene.root_children.clone(),
        IDENTITY_TRANSFORM,
        1.0,
        true,
        flatten_multi,
        &mut out_nodes,
    );

    IrScene {
        gradients: scene.gradients.clone(),
        clip_paths: scene.clip_paths.clone(),
        masks: out_masks,
        nodes: out_nodes,
        root_children,
        static_pose_time_ms: scene.static_pose_time_ms,
        static_overrides: Vec::new(),
        tracks: Vec::new(),
    }
}

fn line_frames_continuous(icon: kubai::line::Icon, style: kubai::line::IconStyle) -> (Vec<String>, u32) {
    let span = icon.duration_ms(style.variant).max(1.0);
    let dur = (span.round() as u32).clamp(540, 1200);
    // Evaluate t = 0..60 continuously without the artificial rest-pose snap at i == 60,
    // which otherwise snaps 180-degree symmetric rotations (e.g. cloud-sync) back to 0 deg.
    let frames = (0..=60)
        .map(|i| {
            if i == 0 {
                icon.svg(style)
            } else if i == 60 {
                icon.svg_at(style, span * 0.9999)
            } else {
                icon.svg_at(style, span * (i as f64 / 60.0))
            }
        })
        .collect();
    (frames, dur)
}

/// Detects whether a sequence of 2D affine matrices represents a pure rigid rotation around a
/// constant pivot `(cx, cy)`. If so, returns `(cx, cy, unwrapped_degrees_per_frame)` so the
/// compiler can emit `IrTransformOp::Rotate` instead of linearly interpolating `Mat6` entries.
fn try_decompose_pure_rotation(mats: &[[f32; 6]]) -> Option<(f32, f32, Vec<f32>)> {
    let mut best_k = None;
    let mut best_det = 0.0f32;
    for (k, m) in mats.iter().enumerate() {
        let [a, b, c, d, _, _] = *m;
        if (a - d).abs() > 2e-3 || (b + c).abs() > 2e-3 || (a * a + b * b - 1.0).abs() > 4e-3 {
            return None;
        }
        let det = (1.0 - a) * (1.0 - a) + b * b;
        if det > best_det {
            best_det = det;
            best_k = Some(k);
        }
    }
    let k = best_k?;
    if best_det < 1e-4 {
        return None;
    }
    let [a, b, c, d, e, f] = mats[k];
    // Solve: (1 - a)*cx - c*cy = e, -b*cx + (1 - d)*cy = f
    let det = (1.0 - a) * (1.0 - d) - b * c;
    if det.abs() < 1e-5 {
        return None;
    }
    let cx = (e * (1.0 - d) + c * f) / det;
    let cy = ((1.0 - a) * f + b * e) / det;

    let mut angles = Vec::with_capacity(mats.len());
    let mut prev_deg = 0.0f32;
    for (i, m) in mats.iter().enumerate() {
        let [ma, mb, mc, md, me, mf] = *m;
        let exp_e = cx - (ma * cx + mc * cy);
        let exp_f = cy - (mb * cx + md * cy);
        if (me - exp_e).abs() > 2e-2 || (mf - exp_f).abs() > 2e-2 {
            return None;
        }
        let mut deg = mb.atan2(ma).to_degrees();
        if i > 0 {
            while deg - prev_deg > 180.0 {
                deg -= 360.0;
            }
            while deg - prev_deg < -180.0 {
                deg += 360.0;
            }
        }
        prev_deg = deg;
        angles.push(deg);
    }
    Some((cx, cy, angles))
}

fn compile_kubai_frames_to_va01(
    svgs: &[String],
    dur_ms: u32,
    alternate: bool,
    recolor_rgb: Option<[u8; 3]>,
) -> Result<(CompiledAsset, usize), String> {
    let indices: Vec<usize> = (0..svgs.len()).collect();
    let mut raw_scenes: Vec<(u32, CompiledAsset)> = Vec::with_capacity(indices.len());
    let last_k = (indices.len() - 1).max(1) as u32;
    for (k, &frame_idx) in indices.iter().enumerate() {
        let svg = strip_svg_filters(&svgs[frame_idx]);
        let compiled = compile_svg(&svg, CompileOptions::default())
            .map_err(|e| format!("compile_svg frame {frame_idx}: {e:?}"))?;
        if !matches!(compiled.payload, IrPayload::Vector(_)) {
            return Err(format!(
                "frame {frame_idx} lowered to BakedFrames (len={}): {}",
                svg.len(),
                &svg[..svg.len().min(300)]
            ));
        }
        let t_ms = ((k as u64 * dur_ms as u64 + (last_k as u64 / 2)) / last_k as u64) as u32;
        raw_scenes.push((t_ms, compiled));
    }

    let apply_flatten = |flatten_multi: bool| -> Vec<(u32, CompiledAsset)> {
        raw_scenes
            .iter()
            .map(|(t, a)| {
                let mut cloned = a.clone();
                if let IrPayload::Vector(scene) = &a.payload {
                    cloned.payload = IrPayload::Vector(flatten_scene_transforms(scene, flatten_multi));
                }
                (*t, cloned)
            })
            .collect()
    };

    let mut scenes = apply_flatten(false);
    let base_len = match &scenes[0].1.payload {
        IrPayload::Vector(s) => s.nodes.len(),
        _ => unreachable!(),
    };
    if !scenes
        .iter()
        .all(|(_, a)| matches!(&a.payload, IrPayload::Vector(s) if s.nodes.len() == base_len))
    {
        scenes = apply_flatten(true);
    }

    let base_asset = scenes[0].1.clone();
    let IrPayload::Vector(mut base_scene) = base_asset.payload else {
        unreachable!()
    };

    let node_count = base_scene.nodes.len();
    let all_same_len = scenes.iter().all(|(_, a)| match &a.payload {
        IrPayload::Vector(s) => s.nodes.len() == node_count,
        _ => false,
    });
    if !all_same_len {
        return Err(format!("frame node counts differ (base={node_count})"));
    }

    let times: Vec<u32> = scenes.iter().map(|(t, _)| *t).collect();
    let timing = make_timing(dur_ms, alternate);

    let mut tracks = Vec::new();
    for node_idx in 0..node_count {
        let same_kind = scenes.iter().all(|(_, a)| {
            let IrPayload::Vector(s) = &a.payload else {
                return false;
            };
            matches!(
                (&base_scene.nodes[node_idx], &s.nodes[node_idx]),
                (IrNode::Group(_), IrNode::Group(_)) | (IrNode::Shape(_), IrNode::Shape(_))
            )
        });
        if !same_kind {
            continue;
        }

        // Transform matrix
        let mats: Vec<[f32; 6]> = scenes
            .iter()
            .map(|(_, a)| {
                let IrPayload::Vector(s) = &a.payload else {
                    unreachable!()
                };
                match &s.nodes[node_idx] {
                    IrNode::Group(g) => g.transform,
                    IrNode::Shape(sh) => sh.transform,
                }
            })
            .collect();
        if mats.iter().any(|m| !mat_eq(*m, mats[0])) {
            if let Some((cx, cy, angles)) = try_decompose_pure_rotation(&mats) {
                tracks.push(IrTrack {
                    target_node: node_idx as u32,
                    channel: IrChannel::Transform {
                        op: IrTransformOp::Rotate,
                        origin: [cx, cy],
                        additive: false,
                    },
                    timing,
                    keyframes: push_keyframes_dedup(
                        &times,
                        &angles,
                        |a, b| (a - b).abs() <= 1e-3,
                        |deg| IrTrackValue::Scalar(*deg),
                    ),
                });
            } else {
                tracks.push(IrTrack {
                    target_node: node_idx as u32,
                    channel: IrChannel::Transform {
                        op: IrTransformOp::Matrix,
                        origin: [0.0, 0.0],
                        additive: false,
                    },
                    timing,
                    keyframes: push_keyframes_dedup(
                        &times,
                        &mats,
                        |a, b| mat_eq(*a, *b),
                        |m| IrTrackValue::Mat6(*m),
                    ),
                });
            }
        }

        // Node opacity
        let opacities: Vec<f32> = scenes
            .iter()
            .map(|(_, a)| {
                let IrPayload::Vector(s) = &a.payload else {
                    unreachable!()
                };
                match &s.nodes[node_idx] {
                    IrNode::Group(g) => g.opacity,
                    IrNode::Shape(sh) => sh.opacity,
                }
            })
            .collect();
        if opacities.iter().any(|o| !approx_eq(*o, opacities[0])) {
            tracks.push(IrTrack {
                target_node: node_idx as u32,
                channel: IrChannel::Opacity,
                timing,
                keyframes: push_keyframes_dedup(
                    &times,
                    &opacities,
                    |a, b| approx_eq(*a, *b),
                    |v| IrTrackValue::Scalar(*v),
                ),
            });
        }

        // Node visibility
        let vis: Vec<f32> = scenes
            .iter()
            .map(|(_, a)| {
                let IrPayload::Vector(s) = &a.payload else {
                    unreachable!()
                };
                let v = match &s.nodes[node_idx] {
                    IrNode::Group(g) => g.visible,
                    IrNode::Shape(sh) => sh.visible,
                };
                if v { 1.0 } else { 0.0 }
            })
            .collect();
        if vis.iter().any(|v| !approx_eq(*v, vis[0])) {
            tracks.push(IrTrack {
                target_node: node_idx as u32,
                channel: IrChannel::Visibility,
                timing,
                keyframes: push_keyframes_dedup(
                    &times,
                    &vis,
                    |a, b| approx_eq(*a, *b),
                    |v| IrTrackValue::Scalar(*v),
                ),
            });
        }

        if let IrNode::Shape(base_sh) = &base_scene.nodes[node_idx] {
            // Path morphing
            if let IrGeom::Path(base_cmds) = &base_sh.geom {
                let mut all_paths: Vec<Vec<IrPathCmd>> = Vec::with_capacity(scenes.len());
                let mut morphable = true;
                for (_, a) in &scenes {
                    let IrPayload::Vector(s) = &a.payload else {
                        unreachable!()
                    };
                    if let IrNode::Shape(sh) = &s.nodes[node_idx]
                        && let IrGeom::Path(cmds) = &sh.geom
                        && cmds_same_tags(base_cmds, cmds)
                    {
                        all_paths.push(cmds.clone());
                    } else {
                        morphable = false;
                        break;
                    }
                }
                if morphable && all_paths.iter().any(|p| !cmds_eq(p, &all_paths[0])) {
                    tracks.push(IrTrack {
                        target_node: node_idx as u32,
                        channel: IrChannel::PathMorph,
                        timing,
                        keyframes: push_keyframes_dedup(
                            &times,
                            &all_paths,
                            |a, b| cmds_eq(a, b),
                            |p| IrTrackValue::PathCmds(p.clone()),
                        ),
                    });
                }
            }

            // Stroke dashoffset
            let dashoffs: Vec<f32> = scenes
                .iter()
                .map(|(_, a)| {
                    let IrPayload::Vector(s) = &a.payload else {
                        unreachable!()
                    };
                    let IrNode::Shape(sh) = &s.nodes[node_idx] else {
                        unreachable!()
                    };
                    sh.stroke_dashoffset
                })
                .collect();
            if dashoffs.iter().any(|d| !approx_eq(*d, dashoffs[0])) {
                tracks.push(IrTrack {
                    target_node: node_idx as u32,
                    channel: IrChannel::StrokeDashoffset,
                    timing,
                    keyframes: push_keyframes_dedup(
                        &times,
                        &dashoffs,
                        |a, b| approx_eq(*a, *b),
                        |v| IrTrackValue::Scalar(*v),
                    ),
                });
            }

            // Stroke dasharray
            let dasharrs: Vec<Vec<f32>> = scenes
                .iter()
                .map(|(_, a)| {
                    let IrPayload::Vector(s) = &a.payload else {
                        unreachable!()
                    };
                    let IrNode::Shape(sh) = &s.nodes[node_idx] else {
                        unreachable!()
                    };
                    sh.stroke_dasharray.clone()
                })
                .collect();
            if dasharrs.iter().any(|d| d != &dasharrs[0]) {
                tracks.push(IrTrack {
                    target_node: node_idx as u32,
                    channel: IrChannel::StrokeDasharray,
                    timing,
                    keyframes: push_keyframes_dedup(
                        &times,
                        &dasharrs,
                        |a, b| a == b,
                        |v| IrTrackValue::FloatList(v.clone()),
                    ),
                });
            }

            // Fill / stroke opacity
            let fill_ops: Vec<f32> = scenes
                .iter()
                .map(|(_, a)| {
                    let IrPayload::Vector(s) = &a.payload else {
                        unreachable!()
                    };
                    let IrNode::Shape(sh) = &s.nodes[node_idx] else {
                        unreachable!()
                    };
                    sh.fill_opacity
                })
                .collect();
            if fill_ops.iter().any(|v| !approx_eq(*v, fill_ops[0])) {
                tracks.push(IrTrack {
                    target_node: node_idx as u32,
                    channel: IrChannel::FillOpacity,
                    timing,
                    keyframes: push_keyframes_dedup(
                        &times,
                        &fill_ops,
                        |a, b| approx_eq(*a, *b),
                        |v| IrTrackValue::Scalar(*v),
                    ),
                });
            }

            let stroke_ops: Vec<f32> = scenes
                .iter()
                .map(|(_, a)| {
                    let IrPayload::Vector(s) = &a.payload else {
                        unreachable!()
                    };
                    let IrNode::Shape(sh) = &s.nodes[node_idx] else {
                        unreachable!()
                    };
                    sh.stroke_opacity
                })
                .collect();
            if stroke_ops.iter().any(|v| !approx_eq(*v, stroke_ops[0])) {
                tracks.push(IrTrack {
                    target_node: node_idx as u32,
                    channel: IrChannel::StrokeOpacity,
                    timing,
                    keyframes: push_keyframes_dedup(
                        &times,
                        &stroke_ops,
                        |a, b| approx_eq(*a, *b),
                        |v| IrTrackValue::Scalar(*v),
                    ),
                });
            }

            // Primitive geometry channels (circle/rect/ellipse/line)
            match &base_sh.geom {
                IrGeom::Circle { .. } => {
                    for (channel, extract) in [
                        (
                            IrChannel::CircleCx,
                            (|g: &IrGeom| match g {
                                IrGeom::Circle { cx, .. } => *cx,
                                _ => 0.0,
                            }) as fn(&IrGeom) -> f32,
                        ),
                        (IrChannel::CircleCy, |g| match g {
                            IrGeom::Circle { cy, .. } => *cy,
                            _ => 0.0,
                        }),
                        (IrChannel::CircleR, |g| match g {
                            IrGeom::Circle { r, .. } => *r,
                            _ => 0.0,
                        }),
                    ] {
                        let vals: Vec<f32> = scenes
                            .iter()
                            .map(|(_, a)| {
                                let IrPayload::Vector(s) = &a.payload else {
                                    unreachable!()
                                };
                                let IrNode::Shape(sh) = &s.nodes[node_idx] else {
                                    unreachable!()
                                };
                                extract(&sh.geom)
                            })
                            .collect();
                        if vals.iter().any(|v| !approx_eq(*v, vals[0])) {
                            tracks.push(IrTrack {
                                target_node: node_idx as u32,
                                channel,
                                timing,
                                keyframes: push_keyframes_dedup(
                                    &times,
                                    &vals,
                                    |a, b| approx_eq(*a, *b),
                                    |v| IrTrackValue::Scalar(*v),
                                ),
                            });
                        }
                    }
                },
                IrGeom::Rect { .. } => {
                    for (channel, extract) in [
                        (
                            IrChannel::RectX,
                            (|g: &IrGeom| match g {
                                IrGeom::Rect { x, .. } => *x,
                                _ => 0.0,
                            }) as fn(&IrGeom) -> f32,
                        ),
                        (IrChannel::RectY, |g| match g {
                            IrGeom::Rect { y, .. } => *y,
                            _ => 0.0,
                        }),
                        (IrChannel::RectW, |g| match g {
                            IrGeom::Rect { w, .. } => *w,
                            _ => 0.0,
                        }),
                        (IrChannel::RectH, |g| match g {
                            IrGeom::Rect { h, .. } => *h,
                            _ => 0.0,
                        }),
                    ] {
                        let vals: Vec<f32> = scenes
                            .iter()
                            .map(|(_, a)| {
                                let IrPayload::Vector(s) = &a.payload else {
                                    unreachable!()
                                };
                                let IrNode::Shape(sh) = &s.nodes[node_idx] else {
                                    unreachable!()
                                };
                                extract(&sh.geom)
                            })
                            .collect();
                        if vals.iter().any(|v| !approx_eq(*v, vals[0])) {
                            tracks.push(IrTrack {
                                target_node: node_idx as u32,
                                channel,
                                timing,
                                keyframes: push_keyframes_dedup(
                                    &times,
                                    &vals,
                                    |a, b| approx_eq(*a, *b),
                                    |v| IrTrackValue::Scalar(*v),
                                ),
                            });
                        }
                    }
                },
                _ => {},
            }
        }
    }

    let track_count = tracks.len();
    base_scene.tracks = tracks;
    base_scene.static_pose_time_ms = Some(0);

    let mut flags = base_asset.flags;
    if track_count > 0 {
        flags.insert(AssetFlags::ANIMATED);
        flags.insert(AssetFlags::LOOPS);
    }
    if let Some(rgb) = recolor_rgb {
        convert_to_current_color(&mut base_scene, rgb);
        flags.insert(AssetFlags::SUPPORTS_COLOR);
        flags.insert(AssetFlags::MIXED_CURRENT_COLOR);
    }

    let cycle_ms = if alternate { dur_ms * 2 } else { dur_ms };
    let compiled = CompiledAsset {
        flags,
        view_box: base_asset.view_box,
        width: base_asset.width,
        height: base_asset.height,
        anim: Some(IrAnimHeader {
            spec: AnimationSpec {
                mode: PlaybackMode::Loop {
                    duration_ms: cycle_ms as f32,
                },
                frame_count: 60,
            },
            loop_steady_offset_ms: 0,
            rest_anchor: RestAnchor::Start,
            bleed_fraction: 0.0,
        }),
        payload: IrPayload::Vector(base_scene),
    };
    Ok((compiled, track_count))
}

fn verify_va01(name: &str, bytes: &[u8], dur_ms: u32) -> (bool, usize) {
    let decoded = CompiledAsset::decode(bytes).expect("decode va01");
    let _stream_ref = AssetRef::parse(bytes).expect("parse streaming AssetRef");
    let f0 = rasterize_rgba(
        &decoded,
        64,
        64,
        RenderOptions {
            time_ms: Some(0),
            color: Some(vecanim::Rgb::new(0xFF, 0x6B, 0x2B)),
            ..Default::default()
        },
    )
    .expect("rasterize frame 0");
    let mut max_diff = 0usize;
    for frac in [20u32, 40, 60, 80, 100] {
        let f = rasterize_rgba(
            &decoded,
            64,
            64,
            RenderOptions {
                time_ms: Some((dur_ms * frac) / 100),
                color: Some(vecanim::Rgb::new(0xFF, 0x6B, 0x2B)),
                ..Default::default()
            },
        )
        .expect("rasterize sample frame");
        let diff = f0.iter().zip(f.iter()).filter(|(a, b)| a != b).count();
        if diff > max_diff {
            max_diff = diff;
        }
    }
    let non_zero = f0.iter().filter(|&&b| b != 0).count();
    assert!(non_zero > 0, "{name}: rendered blank frame!");

    // Only advertise zero-alloc streaming when the scene fits within the fixed 64-override stack
    // budget, requires no clip/mask buffers, and renders identically to full alloc compositing.
    let mut zero_alloc_ok = !decoded.needs_raster();
    if zero_alloc_ok
        && let IrPayload::Vector(scene) = &decoded.payload
        && (scene.nodes.len() > 64 || !scene.clip_paths.is_empty() || !scene.masks.is_empty())
    {
        zero_alloc_ok = false;
    }
    if zero_alloc_ok {
        let sample_t = dur_ms / 4;
        let opts = RenderOptions {
            time_ms: Some(sample_t),
            color: Some(vecanim::Rgb::new(0xFF, 0x6B, 0x2B)),
            ..Default::default()
        };
        let ref_rgba = rasterize_rgba(&decoded, 64, 64, opts).expect("rasterize ref frame");
        let mut stream_rgba = vec![0u8; 64 * 64 * 4];
        let mut cells = vec![CellNode::default(); 2048];
        let mut overrides = [NodeOverride::default(); 64];
        let mut surf = Rgba8888Surface::new(64, 64, &mut stream_rgba).expect("stream surface");
        let stream_ok =
            render_stream(&_stream_ref, opts, &mut surf, &mut cells, &mut overrides, None).is_ok();
        if stream_ok {
            surf.unpremultiply_in_place();
            let max_ch_diff = ref_rgba
                .iter()
                .zip(stream_rgba.iter())
                .map(|(&a, &b)| a.abs_diff(b))
                .max()
                .unwrap_or(0);
            if max_ch_diff > 2 {
                zero_alloc_ok = false;
            }
        } else {
            zero_alloc_ok = false;
        }
    }
    (zero_alloc_ok, max_diff)
}

fn main() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root");
    let tab5_va_dir = repo_root.join("examples/assets/va");
    let site_va_dir = repo_root.join("site/assets/va");
    fs::create_dir_all(&tab5_va_dir).expect("create tab5 va dir");
    fs::create_dir_all(&site_va_dir).expect("create site va dir");

    let mut rust_entries = Vec::new();
    let mut site_manifest_entries = Vec::new();

    for entry in CURATED_ICONS {
        let (frames, dur_ms, alternate, static_svg_len) = match entry.style {
            KubaiStyle::Layered => {
                let icon = kubai::Icon::from_name(entry.name)
                    .unwrap_or_else(|| panic!("unknown layered icon: {}", entry.name));
                let style = kubai::IconStyle {
                    accent: kubai::Rgb::new(entry.accent[0], entry.accent[1], entry.accent[2]),
                    variant: kubai::Variant::Color,
                    badge: kubai::BadgeColor::Semantic,
                };
                let static_svg = icon.svg(style);
                let frames = icon.frames(style);
                (frames, 720u32, true, static_svg.len())
            },
            KubaiStyle::Duotone => {
                let icon = kubai::duotone::Icon::from_name(entry.name)
                    .unwrap_or_else(|| panic!("unknown duotone icon: {}", entry.name));
                let style = kubai::duotone::IconStyle {
                    accent: kubai::Rgb::new(entry.accent[0], entry.accent[1], entry.accent[2]),
                    light: None,
                    badge: kubai::BadgeColor::Semantic,
                };
                let static_svg = icon.svg(style);
                let dur = (icon.duration_ms().round() as u32).clamp(480, 1000);
                let frames = icon.frames(style);
                (frames, dur, true, static_svg.len())
            },
            KubaiStyle::Line => {
                let icon = kubai::line::Icon::from_name(entry.name)
                    .unwrap_or_else(|| panic!("unknown line icon: {}", entry.name));
                let style = kubai::line::IconStyle {
                    color: kubai::Rgb::new(entry.accent[0], entry.accent[1], entry.accent[2]),
                    background: kubai::Rgb::new(0x16, 0x17, 0x1A),
                    stroke_width: 2.0,
                    variant: kubai::line::Variant::LineDuo,
                    badge: kubai::BadgeColor::Semantic,
                };
                let static_svg = icon.svg(style);
                let (frames, dur) = line_frames_continuous(icon, style);
                (frames, dur, false, static_svg.len())
            },
        };

        let recolor_rgb = if entry.recolorable {
            Some(entry.accent)
        } else {
            None
        };
        let (compiled, track_count) = compile_kubai_frames_to_va01(&frames, dur_ms, alternate, recolor_rgb)
            .unwrap_or_else(|e| panic!("failed to compile {}: {e}", entry.id));
        let va01_bytes = compiled.encode();
        let cycle_ms = if alternate { dur_ms * 2 } else { dur_ms };
        let (zero_alloc_ok, pixel_diff) = verify_va01(entry.id, &va01_bytes, dur_ms);

        let filename = format!("{}.va", entry.id);
        fs::write(tab5_va_dir.join(&filename), &va01_bytes).expect("write tab5 va");

        println!(
            "{:<26} style={:<7} tracks={:<2} va={:>5} B  svg61={:>7} B  zero_alloc={:<5} diff={}",
            entry.id,
            entry.style.as_str(),
            track_count,
            va01_bytes.len(),
            frames.iter().map(String::len).sum::<usize>(),
            zero_alloc_ok,
            pixel_diff,
        );

        rust_entries.push(format!(
            "    KubaiAsset {{\n        id: {:?},\n        label: {:?},\n        category: {:?},\n        style: {},\n        accent: [{:#04X}, {:#04X}, {:#04X}],\n        recolorable: {},\n        cycle_ms: {},\n        source_bytes: {},\n        zero_alloc: {},\n        va01: include_bytes!(\"../../assets/va/{}\"),\n    }},",
            entry.id,
            entry.label,
            entry.category,
            entry.style.enum_variant(),
            entry.accent[0],
            entry.accent[1],
            entry.accent[2],
            entry.recolorable,
            cycle_ms,
            static_svg_len,
            zero_alloc_ok,
            filename,
        ));

        // Export all 18 curated Kubai icons to the web Pages gallery so `site/index.html` and
        // `examples/tab5-kubai` stay byte-identical and reproducible.
        fs::write(site_va_dir.join(&filename), &va01_bytes).expect("write site va");
        let extra_bench = match (entry.tab5_fps, entry.tab5_ms) {
            (Some(fps), Some(ms)) => {
                format!(",\n    \"tab5Fps\": {:?},\n    \"tab5Ms\": {:?}", fps, ms)
            },
            _ => String::new(),
        };
        site_manifest_entries.push(format!(
            "  {{\n    \"id\": {:?},\n    \"title\": {:?},\n    \"kind\": \"kubai\",\n    \"style\": {:?},\n    \"sourceFormat\": \"Kubai {} SVG\",\n    \"file\": \"assets/va/{}\",\n    \"va01Bytes\": {},\n    \"sourceBytes\": {},\n    \"durationMs\": {},\n    \"accent\": [{}, {}, {}],\n    \"recolorable\": {},\n    \"zeroAlloc\": {}{}\n  }}",
            entry.id,
            entry.label,
            entry.style.as_str(),
            entry.style.as_str(),
            filename,
            va01_bytes.len(),
            static_svg_len,
            cycle_ms,
            entry.accent[0],
            entry.accent[1],
            entry.accent[2],
            entry.recolorable,
            zero_alloc_ok,
            extra_bench
        ));
    }

    // Also compile 3 real Lottie fixtures from crates/vecanim-compiler/tests/fixtures/lottie/
    // for the Pages live WASM showcase!
    let lottie_dir = repo_root.join("crates/vecanim-compiler/tests/fixtures/lottie");
    for (id, title, source_format, accent, fname) in [
        (
            "lottie_dna",
            "Lottie DNA",
            "Lottie JSON (AOT JS)",
            [56u8, 189, 248],
            "rlottie_dna_expr.json",
        ),
        (
            "lottie_leapfrog",
            "Lottie Leap",
            "Lottie JSON (AOT JS)",
            [52u8, 211, 153],
            "rlottie_leap_frog_expr.json",
        ),
        (
            "lottie_repeater",
            "Lottie Repeater",
            "Lottie JSON",
            [255u8, 107, 43],
            "android_repeater.json",
        ),
    ] {
        let json = fs::read_to_string(lottie_dir.join(fname)).expect("read lottie fixture");
        let asset = compile_lottie(&json, LottieOptions::default()).expect("compile lottie");
        let va01 = asset.encode();
        let dur_ms = asset
            .animation_spec()
            .map(|s| (s.duration_ms().round() as u32).max(1000))
            .unwrap_or(2000);
        let (zero_alloc_ok, _diff) = verify_va01(id, &va01, dur_ms);
        let out_name = format!("{id}.va");
        fs::write(site_va_dir.join(&out_name), &va01).expect("write lottie va");
        println!(
            "{:<26} style=lottie  va={:>5} B  json={:>6} B  dur={} ms  zero_alloc={}",
            id,
            va01.len(),
            json.len(),
            dur_ms,
            zero_alloc_ok
        );
        site_manifest_entries.push(format!(
            "  {{\n    \"id\": {:?},\n    \"title\": {:?},\n    \"kind\": \"lottie\",\n    \"style\": \"lottie\",\n    \"sourceFormat\": {:?},\n    \"file\": \"assets/va/{}\",\n    \"va01Bytes\": {},\n    \"sourceBytes\": {},\n    \"durationMs\": {},\n    \"accent\": [{}, {}, {}],\n    \"recolorable\": false,\n    \"zeroAlloc\": {}\n  }}",
            id,
            title,
            source_format,
            out_name,
            va01.len(),
            json.len(),
            dur_ms,
            accent[0],
            accent[1],
            accent[2],
            zero_alloc_ok
        ));
    }

    // Also compile a bespoke animated `vecanim` brand mark (pure zero-alloc SMIL vector emblem).
    // Every track duration divides the 2400 ms cycle evenly so t = 0 ms and t = 2400 ms are identical.
    let brand_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 120" fill="none">
      <circle cx="60" cy="60" r="50" stroke="#2c2f36" stroke-width="1.4" stroke-dasharray="3 6"/>
      <g>
        <animateTransform attributeName="transform" type="rotate" from="0 60 60" to="360 60 60" dur="2.4s" repeatCount="indefinite"/>
        <circle cx="60" cy="60" r="42" stroke="currentColor" stroke-width="1.8" stroke-dasharray="52 212" stroke-linecap="round" opacity="0.88"/>
        <circle cx="102" cy="60" r="3.4" fill="currentColor"/>
      </g>
      <path d="M26 36 C38 36 46 84 60 84 C74 84 82 36 94 36" stroke="#3c3f48" stroke-width="6.5" stroke-linecap="round"/>
      <path d="M26 36 C38 36 46 84 60 84 C74 84 82 36 94 36" stroke="#f3f2ee" stroke-width="4.0" stroke-linecap="round" opacity="0.92"/>
      <path d="M26 36 C38 36 46 84 60 84 C74 84 82 36 94 36" stroke="currentColor" stroke-width="4.4" stroke-linecap="round" stroke-dasharray="44 196" stroke-dashoffset="0">
        <animate attributeName="stroke-dashoffset" values="240;0" dur="2.4s" repeatCount="indefinite"/>
      </path>
      <circle cx="26" cy="36" r="4.5" fill="#18191b" stroke="#f3f2ee" stroke-width="2"/>
      <circle cx="94" cy="36" r="4.5" fill="#18191b" stroke="#f3f2ee" stroke-width="2"/>
      <circle cx="60" cy="84" r="5.0" fill="currentColor">
        <animate attributeName="r" values="4.3;6.3;4.3" dur="1.2s" repeatCount="indefinite"/>
      </circle>
    </svg>"##;
    let brand_asset = compile_svg(brand_svg, CompileOptions::default()).expect("compile brand");
    let brand_va01 = brand_asset.encode();
    let (brand_zero_alloc, _) = verify_va01("vecanim_brand", &brand_va01, 2400);
    fs::write(site_va_dir.join("vecanim_brand.va"), &brand_va01).expect("write brand va");
    site_manifest_entries.insert(
        0,
        format!(
            "  {{\n    \"id\": \"vecanim_brand\",\n    \"title\": \"vecanim Emblem\",\n    \"kind\": \"smil\",\n    \"style\": \"smil\",\n    \"sourceFormat\": \"SVG + SMIL (Zero-Alloc)\",\n    \"file\": \"assets/va/vecanim_brand.va\",\n    \"va01Bytes\": {},\n    \"sourceBytes\": {},\n    \"durationMs\": 2400,\n    \"accent\": [255, 107, 43],\n    \"recolorable\": true,\n    \"zeroAlloc\": {}\n  }}",
            brand_va01.len(),
            brand_svg.len(),
            brand_zero_alloc
        ),
    );

    // Also compile a custom SVG/SMIL orbital Bezier instrument scene (pure zero-alloc!)
    let smil_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 120" fill="none">
      <circle cx="60" cy="60" r="46" stroke="#3c3f45" stroke-width="1.5" stroke-dasharray="4 6"/>
      <circle cx="60" cy="60" r="30" stroke="currentColor" stroke-width="2" stroke-dasharray="94 94" stroke-dashoffset="0">
        <animate attributeName="stroke-dashoffset" values="0;188" dur="2.4s" repeatCount="indefinite"/>
      </circle>
      <g>
        <animateTransform attributeName="transform" type="rotate" from="0 60 60" to="360 60 60" dur="2.4s" repeatCount="indefinite"/>
        <line x1="60" y1="60" x2="60" y2="14" stroke="#f3f2ee" stroke-width="2" stroke-linecap="round"/>
        <circle cx="60" cy="14" r="5" fill="currentColor"/>
      </g>
      <path d="M22 92 C42 92, 52 28, 98 28" stroke="#7c8089" stroke-width="1.5" stroke-linecap="round" opacity="0.7"/>
      <circle cx="60" cy="60" r="6" fill="#18191b" stroke="#f3f2ee" stroke-width="2.2"/>
    </svg>"##;
    let smil_asset = compile_svg(smil_svg, CompileOptions::default()).expect("compile smil");
    let smil_va01 = smil_asset.encode();
    let (smil_zero_alloc, _) = verify_va01("smil_orbital", &smil_va01, 2400);
    fs::write(site_va_dir.join("smil_orbital.va"), &smil_va01).expect("write smil va");
    site_manifest_entries.insert(
        0,
        format!(
            "  {{\n    \"id\": \"smil_orbital\",\n    \"title\": \"Orbital Gauge\",\n    \"kind\": \"smil\",\n    \"style\": \"smil\",\n    \"sourceFormat\": \"SVG + SMIL\",\n    \"file\": \"assets/va/smil_orbital.va\",\n    \"va01Bytes\": {},\n    \"sourceBytes\": {},\n    \"durationMs\": 2400,\n    \"accent\": [255, 107, 43],\n    \"recolorable\": true,\n    \"zeroAlloc\": {}\n  }}",
            smil_va01.len(),
            smil_svg.len(),
            smil_zero_alloc
        ),
    );

    // Preserve the full-length Bad Apple!! pure-vector stream asset in manifest.json when present.
    let bad_apple_path = site_va_dir.join("bad_apple.va");
    if let Ok(bad_apple_bytes) = fs::read(&bad_apple_path)
        && let Ok(aref) = AssetRef::parse(&bad_apple_bytes)
    {
        let dur_ms = aref
            .anim
            .map(|a| a.spec.duration_ms().round() as u32)
            .unwrap_or(219_066);
        let kf_count = aref.anim.map(|a| a.spec.frame_count).unwrap_or(3202);
        let codec_label = aref.codec.label();
        site_manifest_entries.push(format!(
            "  {{\n    \"id\": \"bad_apple\",\n    \"title\": \"Bad Apple!! (3:39)\",\n    \"kind\": \"video\",\n    \"style\": \"silhouette\",\n    \"sourceFormat\": \"{kf_count}-frame 3-Tone Bezier ({codec_label})\",\n    \"file\": \"assets/va/bad_apple.va\",\n    \"va01Bytes\": {},\n    \"sourceBytes\": 9820855,\n    \"durationMs\": {dur_ms},\n    \"accent\": [244, 243, 238],\n    \"recolorable\": true,\n    \"zeroAlloc\": true,\n    \"lazy\": true\n  }}",
            bad_apple_bytes.len()
        ));
    }

    // Generate Route A (pure vector) and Route B (Inochi2D .inp ArtMesh) interactive puppets as .va
    let puppets = puppets::generate_puppets(&site_va_dir, &tab5_va_dir);
    site_manifest_entries.push(format!(
        "  {{\n    \"id\": \"puppet_vector\",\n    \"title\": \"Sora · Vector Rig (A)\",\n    \"kind\": \"rig\",\n    \"style\": \"vector-rig\",\n    \"sourceFormat\": \"17-Layer Cel-Vector Anime Rig + WarpGrid\",\n    \"file\": \"assets/va/puppet_vector.va\",\n    \"va01Bytes\": {},\n    \"sourceBytes\": 6291456,\n    \"durationMs\": 4000,\n    \"accent\": [56, 189, 248],\n    \"recolorable\": false,\n    \"zeroAlloc\": false,\n    \"rigged\": true\n  }}",
        puppets.vector_site_bytes
    ));
    site_manifest_entries.push(format!(
        "  {{\n    \"id\": \"puppet_mesh\",\n    \"title\": \"Aka · Inochi2D (B)\",\n    \"kind\": \"rig\",\n    \"style\": \"mesh-rig\",\n    \"sourceFormat\": \"Inochi2D Aka.inx · 76 Parts · 19 Physics (CC-BY 4.0)\",\n    \"file\": \"assets/va/puppet_mesh.va\",\n    \"va01Bytes\": {},\n    \"sourceBytes\": 17731911,\n    \"durationMs\": 4000,\n    \"accent\": [255, 107, 43],\n    \"recolorable\": false,\n    \"zeroAlloc\": false,\n    \"rigged\": true,\n    \"lazy\": true\n  }}",
        puppets.mesh_site_bytes
    ));
    let _ = (puppets.vector_tab5_bytes, puppets.mesh_tab5_bytes);

    // Emit Tab5 Rust catalog
    let rust_code = format!(
        "// Generated by tools/kubai-pack. Do not edit by hand.\n\n\
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]\n\
        pub enum IconStyleKind {{\n\
            Layered,\n\
            Duotone,\n\
            Line,\n\
        }}\n\n\
        impl IconStyleKind {{\n\
            pub const fn label(self) -> &'static str {{\n\
                match self {{\n\
                    Self::Layered => \"LAYERED\",\n\
                    Self::Duotone => \"DUOTONE\",\n\
                    Self::Line => \"LINE\",\n\
                }}\n\
            }}\n\
        }}\n\n\
        pub struct KubaiAsset {{\n\
            pub id: &'static str,\n\
            pub label: &'static str,\n\
            pub category: &'static str,\n\
            pub style: IconStyleKind,\n\
            pub accent: [u8; 3],\n\
            pub recolorable: bool,\n\
            pub cycle_ms: u32,\n\
            pub source_bytes: usize,\n\
            pub zero_alloc: bool,\n\
            pub va01: &'static [u8],\n\
        }}\n\n\
        pub const KUBAI_ASSETS: &[KubaiAsset] = &[\n{}\n];\n",
        rust_entries.join("\n")
    );
    write_file_checked(&repo_root.join("examples/tab5-kubai/src/kubai_assets.rs"), &rust_code);

    // Emit site manifest JSON
    let manifest_json = format!("[\n{}\n]\n", site_manifest_entries.join(",\n"));
    write_file_checked(&site_va_dir.join("manifest.json"), &manifest_json);
    println!(
        "Generated {} Tab5 assets and {} site demo assets.",
        CURATED_ICONS.len(),
        site_manifest_entries.len()
    );
}

fn write_file_checked(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dir");
    }
    fs::write(path, content).expect("write file");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnose_all_kubai_icons_against_source_frames() {
        for entry in CURATED_ICONS {
            let (frames, dur_ms, alternate) = match entry.style {
                KubaiStyle::Layered => {
                    let icon = kubai::Icon::from_name(entry.name).unwrap();
                    let style = kubai::IconStyle {
                        accent: kubai::Rgb::new(entry.accent[0], entry.accent[1], entry.accent[2]),
                        variant: kubai::Variant::Color,
                        badge: kubai::BadgeColor::Semantic,
                    };
                    (icon.frames(style), 720u32, true)
                },
                KubaiStyle::Duotone => {
                    let icon = kubai::duotone::Icon::from_name(entry.name).unwrap();
                    let style = kubai::duotone::IconStyle {
                        accent: kubai::Rgb::new(entry.accent[0], entry.accent[1], entry.accent[2]),
                        light: None,
                        badge: kubai::BadgeColor::Semantic,
                    };
                    let dur = (icon.duration_ms().round() as u32).clamp(480, 1000);
                    (icon.frames(style), dur, true)
                },
                KubaiStyle::Line => {
                    let icon = kubai::line::Icon::from_name(entry.name).unwrap();
                    let style = kubai::line::IconStyle {
                        color: kubai::Rgb::new(entry.accent[0], entry.accent[1], entry.accent[2]),
                        background: kubai::Rgb::new(0x16, 0x17, 0x1A),
                        stroke_width: 2.0,
                        variant: kubai::line::Variant::LineDuo,
                        badge: kubai::BadgeColor::Semantic,
                    };
                    let (frames, dur) = line_frames_continuous(icon, style);
                    (frames, dur, false)
                },
            };

            let recolor_rgb = if entry.recolorable {
                Some(entry.accent)
            } else {
                None
            };
            let (compiled, tracks) =
                compile_kubai_frames_to_va01(&frames, dur_ms, alternate, recolor_rgb).unwrap();
            let color = Some(vecanim::Rgb::new(entry.accent[0], entry.accent[1], entry.accent[2]));
            let mut worst_diff_px = 0usize;
            let mut worst_frame = 0usize;
            let last_f = frames.len() - 1;
            for f_idx in (0..last_f).step_by(5) {
                let ref_svg = strip_svg_filters(&frames[f_idx]);
                let ref_asset = compile_svg(&ref_svg, CompileOptions::default()).unwrap();
                let ref_rgba = rasterize_rgba(
                    &ref_asset,
                    64,
                    64,
                    RenderOptions {
                        time_ms: Some(0),
                        color,
                        ..Default::default()
                    },
                )
                .unwrap();
                let t_ms = ((f_idx as u64 * dur_ms as u64 + (last_f as u64 / 2)) / last_f as u64) as u32;
                let va_rgba = rasterize_rgba(
                    &compiled,
                    64,
                    64,
                    RenderOptions {
                        time_ms: Some(t_ms),
                        color,
                        ..Default::default()
                    },
                )
                .unwrap();
                let diff_px = ref_rgba
                    .chunks_exact(4)
                    .zip(va_rgba.chunks_exact(4))
                    .filter(|(a, b)| {
                        a[0].abs_diff(b[0]) > 16
                            || a[1].abs_diff(b[1]) > 16
                            || a[2].abs_diff(b[2]) > 16
                            || a[3].abs_diff(b[3]) > 16
                    })
                    .count();
                if diff_px > worst_diff_px {
                    worst_diff_px = diff_px;
                    worst_frame = f_idx;
                }
            }
            println!(
                "{:<26} tracks={:<2} alternate={:<5} worst_diff_px={:>4} (at frame {:>2})",
                entry.id, tracks, alternate, worst_diff_px, worst_frame
            );
            assert!(
                worst_diff_px <= 20,
                "{}: animation frame {} diverged from nsh-icons-kubai by {} px",
                entry.id,
                worst_frame,
                worst_diff_px
            );
        }
    }
}
