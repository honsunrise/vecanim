mod trace;

use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use vecanim::{
    AssetRef, CellNode, CodecConfig, CompiledAsset, DEFAULT_GOP_SIZE, NodeOverride, OwnedStreamCodecScratch,
    PathCodec, RenderOptions, Rgb, Rgba8888Surface, render_stream, render_stream_with_codec,
};
use vecanim_ir::{
    AnimationSpec, AssetFlags, IDENTITY_TRANSFORM, IrAnimHeader, IrChannel, IrColor, IrDirection, IrGeom,
    IrKeyframe, IrLineCap, IrLineJoin, IrNode, IrPaint, IrPathCmd, IrPayload, IrScene, IrSegEasing, IrShape,
    IrTrack, IrTrackTiming, IrTrackValue, PlaybackMode, RestAnchor,
};

struct RawFrames {
    w: usize,
    h: usize,
    fps: u16,
    count: usize,
    data: Vec<u8>,
}

impl RawFrames {
    fn load(path: &Path) -> Self {
        let bytes = fs::read(path).unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        assert!(bytes.len() >= 10, "raw frames file too short");
        let w = u16::from_le_bytes([bytes[0], bytes[1]]) as usize;
        let h = u16::from_le_bytes([bytes[2], bytes[3]]) as usize;
        let fps = u16::from_le_bytes([bytes[4], bytes[5]]).max(1);
        let count = u32::from_le_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]) as usize;
        let expected = 10 + w * h * count;
        assert_eq!(
            bytes.len(),
            expected,
            "raw frames length mismatch: got {}, expected {}",
            bytes.len(),
            expected
        );
        Self {
            w,
            h,
            fps,
            count,
            data: bytes[10..].to_vec(),
        }
    }

    fn frame(&self, idx: usize) -> &[u8] {
        let sz = self.w * self.h;
        &self.data[idx * sz..(idx + 1) * sz]
    }
}

fn frame_has_midtones(frame: &[u8]) -> bool {
    let mut mid = 0usize;
    for &v in frame {
        if (48..=198).contains(&v) {
            mid += 1;
        }
    }
    // Emit a dedicated mid-gray vector layer only when >= 1.2% of pixels carry true shading
    // (shadows, smoke, fades, clocks), keeping pure B&W frames single-layer and compact.
    mid * 1000 >= frame.len() * 12
}

fn parse_codec_arg(s: &str) -> CodecConfig {
    match s {
        "raw" => CodecConfig::RAW,
        "qpath" => CodecConfig::QPATH_INTRA,
        "gop-1hop" => CodecConfig::QPATH_GOP_1HOP,
        "gop-chain" => CodecConfig::QPATH_GOP_CHAIN,
        "gop-1hop-lz4" => CodecConfig::QPATH_GOP_1HOP_LZ4,
        "gop-chain-lz4" => CodecConfig::QPATH_GOP_CHAIN_LZ4,
        other => {
            eprintln!(
                "Unknown codec '{other}'. Expected one of: raw, qpath, gop-1hop, gop-chain, gop-1hop-lz4, gop-chain-lz4"
            );
            std::process::exit(1);
        },
    }
}

struct TraceStats {
    dur_ms: u32,
    kf_len: usize,
    total_cmds: usize,
    kept_contours: usize,
    translated_contours: usize,
}

struct TraceConfig {
    start_frame: usize,
    frame_count: usize,
    eps: f32,
    min_area: f32,
    enable_midtone: bool,
    stabilize_drift: f32,
    gop_size: u8,
    codec_hint: CodecConfig,
}

fn build_bad_apple_asset(frames: &RawFrames, cfg: &TraceConfig) -> (CompiledAsset, TraceStats) {
    let start_frame = cfg.start_frame;
    let end_frame = (start_frame + cfg.frame_count).min(frames.count);
    let actual_frames = end_frame.saturating_sub(start_frame);
    assert!(actual_frames > 0, "empty frame range");

    let eps = cfg.eps;
    let min_area = cfg.min_area;
    let enable_midtone = cfg.enable_midtone;
    let stabilize_drift = cfg.stabilize_drift;
    let gop_n = usize::from(cfg.gop_size.max(1));
    let use_iframe_ref = matches!(cfg.codec_hint.path_codec, PathCodec::QPathGop1Hop);

    let w = frames.w as f32;
    let h = frames.h as f32;
    let dur_ms = ((actual_frames as u64) * 1000 / (frames.fps as u64)).max(1) as u32;

    let mut mid_keyframes: Vec<IrKeyframe> = Vec::new();
    let mut hi_keyframes: Vec<IrKeyframe> = Vec::with_capacity(actual_frames);
    let mut prev_mid: Option<Vec<IrPathCmd>> = None;
    let mut prev_hi: Option<Vec<IrPathCmd>> = None;
    let mut gop_mid_ref: Vec<IrPathCmd> = Vec::new();
    let mut gop_hi_ref: Vec<IrPathCmd> = Vec::new();
    let mut total_cmds = 0usize;
    let mut kept_contours = 0usize;
    let mut translated_contours = 0usize;
    let mut mid_active_frames = 0usize;

    for i in 0..actual_frames {
        let raw_f = frames.frame(start_frame + i);
        let time_ms = ((i as u64) * 1000 / (frames.fps as u64)).min(dur_ms as u64) as u32;
        let use_mid = enable_midtone && frame_has_midtones(raw_f);
        let (mut mid_cmds, mut hi_cmds) = if use_mid {
            mid_active_frames += 1;
            let mid =
                trace::trace_frame_contours_at(raw_f, frames.w, frames.h, 52, eps * 1.4, min_area * 2.5);
            let hi = trace::trace_frame_contours_at(raw_f, frames.w, frames.h, 178, eps, min_area);
            (mid, hi)
        } else {
            let hi = trace::trace_frame_contours_at(raw_f, frames.w, frames.h, 128, eps, min_area);
            (Vec::new(), hi)
        };

        let is_gop_start = hi_keyframes.len().is_multiple_of(gop_n);
        if stabilize_drift > 0.0 && !is_gop_start {
            let ref_hi_slice = if use_iframe_ref {
                gop_hi_ref.as_slice()
            } else {
                prev_hi.as_deref().unwrap_or(&[])
            };
            let (stab_hi, k_hi, t_hi) = trace::stabilize_contours(&hi_cmds, ref_hi_slice, stabilize_drift);
            hi_cmds = stab_hi;
            kept_contours += k_hi;
            translated_contours += t_hi;

            if use_mid {
                let ref_mid_slice = if use_iframe_ref {
                    gop_mid_ref.as_slice()
                } else {
                    prev_mid.as_deref().unwrap_or(&[])
                };
                let (stab_mid, k_mid, t_mid) =
                    trace::stabilize_contours(&mid_cmds, ref_mid_slice, stabilize_drift);
                mid_cmds = stab_mid;
                kept_contours += k_mid;
                translated_contours += t_mid;
            }
        }

        if is_gop_start {
            gop_hi_ref = hi_cmds.clone();
            gop_mid_ref = mid_cmds.clone();
        }

        if enable_midtone && (prev_mid.as_ref() != Some(&mid_cmds) || i + 1 == actual_frames) {
            total_cmds += mid_cmds.len();
            prev_mid = Some(mid_cmds.clone());
            mid_keyframes.push(IrKeyframe {
                time_ms,
                value: IrTrackValue::PathCmds(mid_cmds),
                easing: IrSegEasing::Discrete,
            });
        }

        if prev_hi.as_ref() != Some(&hi_cmds) || i + 1 == actual_frames {
            total_cmds += hi_cmds.len();
            prev_hi = Some(hi_cmds.clone());
            hi_keyframes.push(IrKeyframe {
                time_ms,
                value: IrTrackValue::PathCmds(hi_cmds),
                easing: IrSegEasing::Discrete,
            });
        }
    }

    let first_hi = match hi_keyframes.first() {
        Some(kf) => match &kf.value {
            IrTrackValue::PathCmds(c) => c.clone(),
            _ => Vec::new(),
        },
        None => Vec::new(),
    };
    let first_mid = match mid_keyframes.first() {
        Some(kf) => match &kf.value {
            IrTrackValue::PathCmds(c) => c.clone(),
            _ => Vec::new(),
        },
        None => Vec::new(),
    };

    let bg_rect = IrNode::Shape(IrShape {
        geom: IrGeom::Rect {
            x: 0.0,
            y: 0.0,
            w,
            h,
            rx: 0.0,
            ry: 0.0,
        },
        fill: IrPaint::Solid(IrColor::rgba(0x0A, 0x0A, 0x0C, 0xFF)),
        fill_opacity: 1.0,
        fill_rule_evenodd: false,
        paint_order_stroke_first: false,
        stroke: IrPaint::None,
        stroke_opacity: 1.0,
        stroke_width: 0.0,
        stroke_linecap: IrLineCap::Butt,
        stroke_linejoin: IrLineJoin::Miter,
        stroke_miterlimit: 4.0,
        stroke_dasharray: Vec::new(),
        stroke_dashoffset: 0.0,
        opacity: 1.0,
        visible: true,
        transform: IDENTITY_TRANSFORM,
        clip_id: None,
        mask_id: None,
    });

    let make_silhouette = |cmds: Vec<IrPathCmd>, fill_opacity: f32| {
        IrNode::Shape(IrShape {
            geom: IrGeom::Path(cmds),
            fill: IrPaint::Solid(IrColor::CurrentColor),
            fill_opacity,
            fill_rule_evenodd: true,
            paint_order_stroke_first: false,
            stroke: IrPaint::None,
            stroke_opacity: 1.0,
            stroke_width: 0.0,
            stroke_linecap: IrLineCap::Butt,
            stroke_linejoin: IrLineJoin::Miter,
            stroke_miterlimit: 4.0,
            stroke_dasharray: Vec::new(),
            stroke_dashoffset: 0.0,
            opacity: 1.0,
            visible: true,
            transform: IDENTITY_TRANSFORM,
            clip_id: None,
            mask_id: None,
        })
    };

    let timing = IrTrackTiming {
        begin_ms: 0,
        dur_ms,
        cycle_period_ms: None,
        active_dur_ms: None,
        fill_forwards: true,
        fill_backwards: true,
        open_start_closed_end: false,
        direction: IrDirection::Normal,
    };

    let kf_len = hi_keyframes.len();
    let (nodes, tracks) = if enable_midtone && mid_active_frames > 0 {
        (
            vec![
                bg_rect,
                make_silhouette(first_mid, 0.48),
                make_silhouette(first_hi, 1.0),
            ],
            vec![
                IrTrack {
                    target_node: 1,
                    channel: IrChannel::PathMorph,
                    timing,
                    keyframes: mid_keyframes,
                },
                IrTrack {
                    target_node: 2,
                    channel: IrChannel::PathMorph,
                    timing,
                    keyframes: hi_keyframes,
                },
            ],
        )
    } else {
        (
            vec![bg_rect, make_silhouette(first_hi, 1.0)],
            vec![IrTrack {
                target_node: 1,
                channel: IrChannel::PathMorph,
                timing,
                keyframes: hi_keyframes,
            }],
        )
    };
    let node_count = nodes.len() as u32;

    let scene = IrScene {
        gradients: Vec::new(),
        clip_paths: Vec::new(),
        masks: Vec::new(),
        nodes,
        root_children: 0..node_count,
        static_pose_time_ms: Some((dur_ms / 3).min(dur_ms)),
        static_overrides: Vec::new(),
        tracks,
    };

    let compiled = CompiledAsset {
        flags: AssetFlags(AssetFlags::ANIMATED | AssetFlags::LOOPS | AssetFlags::SUPPORTS_COLOR),
        view_box: [0.0, 0.0, w, h],
        width: Some(w),
        height: Some(h),
        anim: Some(IrAnimHeader {
            spec: AnimationSpec {
                mode: PlaybackMode::Loop {
                    duration_ms: dur_ms as f32,
                },
                frame_count: actual_frames,
            },
            loop_steady_offset_ms: 0,
            rest_anchor: RestAnchor::Start,
            bleed_fraction: 0.0,
        }),
        payload: IrPayload::Vector(scene),
    };

    (
        compiled,
        TraceStats {
            dur_ms,
            kf_len,
            total_cmds,
            kept_contours,
            translated_contours,
        },
    )
}

fn encode_and_verify(compiled: &CompiledAsset, codec: CodecConfig, gop_size: u8) -> Vec<u8> {
    let bytes = compiled.encode_with_codec(codec, gop_size);
    let parsed = AssetRef::parse(&bytes).expect("generated VA01 must parse for streaming");
    assert_eq!(parsed.codec, codec, "header codec roundtrip mismatch");
    assert!(
        !parsed.flags.contains(AssetFlags::NEEDS_RASTER),
        "Bad Apple VA01 must stay streamable"
    );
    bytes
}

fn cmd_pack(args: &[String]) {
    if args.is_empty() {
        eprintln!(
            "Usage: bad-apple pack <frames.bin> [--full-out PATH] [--clip-out PATH] [--codec gop-chain-lz4] [--clip-codec gop-1hop] [--gop-size 16] [--bench-codecs]"
        );
        std::process::exit(1);
    }
    let input = PathBuf::from(&args[0]);
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root");
    let mut full_out = repo_root.join("site/assets/va/bad_apple.va");
    let default_clip_out = repo_root.join("examples/assets/va/bad_apple_30s.va");
    let mut clip_out = default_clip_out.clone();
    let mut clip_start_sec: usize = 44;
    let mut clip_dur_sec: usize = 30;
    let mut eps: f32 = 0.36;
    let mut clip_eps: f32 = 0.65;
    let mut full_codec = CodecConfig {
        quant_shift: 3,
        ..CodecConfig::QPATH_GOP_CHAIN_LZ4
    };
    let mut clip_codec = CodecConfig::QPATH_GOP_1HOP;
    let mut gop_size: u8 = DEFAULT_GOP_SIZE;
    let mut stabilize_drift: f32 = 0.30;
    let mut bench_codecs = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--full-out" => {
                i += 1;
                full_out = PathBuf::from(&args[i]);
            },
            "--clip-out" => {
                i += 1;
                clip_out = PathBuf::from(&args[i]);
            },
            "--clip-start-sec" => {
                i += 1;
                clip_start_sec = args[i].parse().expect("clip-start-sec");
            },
            "--clip-dur-sec" => {
                i += 1;
                clip_dur_sec = args[i].parse().expect("clip-dur-sec");
            },
            "--eps" => {
                i += 1;
                eps = args[i].parse().expect("eps");
            },
            "--clip-eps" => {
                i += 1;
                clip_eps = args[i].parse().expect("clip-eps");
            },
            "--codec" => {
                i += 1;
                full_codec = parse_codec_arg(&args[i]);
            },
            "--clip-codec" => {
                i += 1;
                clip_codec = parse_codec_arg(&args[i]);
            },
            "--gop-size" => {
                i += 1;
                gop_size = args[i].parse().expect("gop-size");
            },
            "--stabilize-drift" => {
                i += 1;
                stabilize_drift = args[i].parse().expect("stabilize-drift");
            },
            "--bench-codecs" => {
                bench_codecs = true;
            },
            other => {
                eprintln!("Unknown option: {other}");
                std::process::exit(1);
            },
        }
        i += 1;
    }

    let frames = RawFrames::load(&input);
    println!(
        "Loaded {} frames ({}x{} @ {} fps, {:.1}s)",
        frames.count,
        frames.w,
        frames.h,
        frames.fps,
        frames.count as f64 / frames.fps as f64
    );

    let t0 = Instant::now();
    let (full_asset, full_stats) = build_bad_apple_asset(
        &frames,
        &TraceConfig {
            start_frame: 0,
            frame_count: frames.count,
            eps,
            min_area: 1.2,
            enable_midtone: true,
            stabilize_drift,
            gop_size,
            codec_hint: full_codec,
        },
    );
    let full_bytes = encode_and_verify(&full_asset, full_codec, gop_size);
    if let Some(p) = full_out.parent() {
        fs::create_dir_all(p).expect("mkdir full");
    }
    fs::write(&full_out, &full_bytes).expect("write full va");
    println!(
        "Full .va [v5 {}]: {} -> {:.1} KB ({} bytes) | {} ms | {} kfs | avg {:.1} cmds/kf | keep={} trans={} | {:.2}s",
        full_codec.label(),
        full_out.display(),
        full_bytes.len() as f64 / 1024.0,
        full_bytes.len(),
        full_stats.dur_ms,
        full_stats.kf_len,
        full_stats.total_cmds as f64 / full_stats.kf_len.max(1) as f64,
        full_stats.kept_contours,
        full_stats.translated_contours,
        t0.elapsed().as_secs_f64(),
    );

    let resolve_abs_path = |p: &Path| -> PathBuf {
        if let Ok(canon) = fs::canonicalize(p) {
            return canon;
        }
        let abs = if p.is_absolute() {
            p.to_path_buf()
        } else {
            env::current_dir().unwrap_or_default().join(p)
        };
        if let (Some(parent), Some(name)) = (abs.parent(), abs.file_name())
            && let Ok(canon_parent) = fs::canonicalize(parent)
        {
            return canon_parent.join(name);
        }
        abs
    };
    if resolve_abs_path(&clip_out) == resolve_abs_path(&default_clip_out)
        && clip_codec.requires_stream_scratch()
    {
        eprintln!(
            "Error: clip codec '{}' requires StreamCodecScratch, which Tab5's zero-scratch render_stream path does not supply. Use 'raw', 'intra', or 'gop-1hop', or specify a custom --clip-out path.",
            clip_codec.label()
        );
        std::process::exit(1);
    }

    let clip_start = (clip_start_sec * frames.fps as usize).min(frames.count.saturating_sub(1));
    let clip_frames = clip_dur_sec * frames.fps as usize;
    let (clip_asset, clip_stats) = build_bad_apple_asset(
        &frames,
        &TraceConfig {
            start_frame: clip_start,
            frame_count: clip_frames,
            eps: clip_eps,
            min_area: 2.5,
            enable_midtone: true,
            stabilize_drift,
            gop_size,
            codec_hint: clip_codec,
        },
    );
    let clip_bytes = encode_and_verify(&clip_asset, clip_codec, gop_size);
    if let Some(p) = clip_out.parent() {
        fs::create_dir_all(p).expect("mkdir clip");
    }
    fs::write(&clip_out, &clip_bytes).expect("write clip va");
    println!(
        "Clip .va ({}s..{}s) [v5 {}]: {} -> {:.1} KB ({} bytes) | {} ms | {} kfs | avg {:.1} cmds/kf | keep={} trans={}",
        clip_start_sec,
        clip_start_sec + clip_dur_sec,
        clip_codec.label(),
        clip_out.display(),
        clip_bytes.len() as f64 / 1024.0,
        clip_bytes.len(),
        clip_stats.dur_ms,
        clip_stats.kf_len,
        clip_stats.total_cmds as f64 / clip_stats.kf_len.max(1) as f64,
        clip_stats.kept_contours,
        clip_stats.translated_contours,
    );

    if bench_codecs {
        println!("\n=== VA01 v5 Codec Comparison (Full 3:39, gop={gop_size}) ===");
        let modes = [
            CodecConfig::RAW,
            CodecConfig::QPATH_INTRA,
            CodecConfig::QPATH_GOP_1HOP,
            CodecConfig::QPATH_GOP_CHAIN,
            CodecConfig::QPATH_GOP_1HOP_LZ4,
            CodecConfig::QPATH_GOP_CHAIN_LZ4,
        ];
        let mut raw_len = 1usize;
        for codec in modes {
            let b = encode_and_verify(&full_asset, codec, gop_size);
            if codec == CodecConfig::RAW {
                raw_len = b.len();
            }
            let ratio = raw_len as f64 / b.len().max(1) as f64;
            print!(
                "  {:24} | {:8.1} KB ({:5.2}x) | scratch={:<5} | ",
                codec.label(),
                b.len() as f64 / 1024.0,
                ratio,
                codec.requires_stream_scratch(),
            );
            bench_stream(&b, 240, 180, 60);
        }

        println!("\n=== VA01 v5 Codec Comparison (Clip 30s, gop={gop_size}) ===");
        let mut clip_raw_len = 1usize;
        for codec in modes {
            let b = encode_and_verify(&clip_asset, codec, gop_size);
            if codec == CodecConfig::RAW {
                clip_raw_len = b.len();
            }
            let ratio = clip_raw_len as f64 / b.len().max(1) as f64;
            print!(
                "  {:24} | {:8.1} KB ({:5.2}x) | scratch={:<5} | ",
                codec.label(),
                b.len() as f64 / 1024.0,
                ratio,
                codec.requires_stream_scratch(),
            );
            bench_stream(&b, 160, 120, 60);
        }
    } else {
        bench_stream(&full_bytes, 240, 180, 60);
        bench_stream(&clip_bytes, 160, 120, 60);
    }
}

fn bench_stream(bytes: &[u8], w: u32, h: u32, samples: u32) {
    let aref = AssetRef::parse(bytes).expect("parse AssetRef");
    let dur = aref
        .anim
        .map(|a| a.spec.duration_ms().round() as u32)
        .unwrap_or(1000)
        .max(1);
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    let mut cells = vec![CellNode::default(); 2048];
    let mut codec_scratch = OwnedStreamCodecScratch::new(256 * 1024, 16_384, 2_048);
    let mut non_blank = 0u32;

    let t0 = Instant::now();
    for s in 0..samples {
        let t_ms = ((s as u64 * dur as u64) / samples as u64) as u32;
        rgba.fill(0);
        let mut surf = Rgba8888Surface::new(w, h, &mut rgba).expect("surface");
        let opts = RenderOptions {
            time_ms: Some(t_ms),
            color: Some(Rgb::new(0xF4, 0xF3, 0xEE)),
            ..Default::default()
        };
        if aref.codec.requires_stream_scratch() {
            codec_scratch
                .with_scratch(|sc| {
                    let mut overrides = [NodeOverride::default(); 4];
                    render_stream_with_codec(
                        &aref,
                        opts,
                        &mut surf,
                        &mut cells,
                        &mut overrides,
                        None,
                        Some(sc),
                    )
                })
                .expect("render_stream_with_codec");
        } else {
            let mut overrides = [NodeOverride::default(); 4];
            render_stream(&aref, opts, &mut surf, &mut cells, &mut overrides, None).expect("render_stream");
        }
        if rgba.as_chunks::<4>().0.iter().any(|px| px[0] > 128) {
            non_blank += 1;
        }
    }
    let total_ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!(
        "stream({w}x{h}): {:.3} ms/f ({:.0} FPS), non-blank={non_blank}/{samples}",
        total_ms / samples as f64,
        (samples as f64 * 1000.0) / total_ms.max(0.001),
    );
}

fn cmd_play(args: &[String]) {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root");
    let mut path = repo_root.join("site/assets/va/bad_apple.va");
    let mut width: u32 = 80;
    let mut fps: u32 = 15;
    let mut bench_only = false;
    let mut color = Rgb::new(0xF4, 0xF3, 0xEE);

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--width" => {
                i += 1;
                width = args[i].parse().expect("width");
            },
            "--fps" => {
                i += 1;
                fps = args[i].parse::<u32>().expect("fps").max(1);
            },
            "--bench" => {
                bench_only = true;
            },
            "--color" => {
                i += 1;
                let hex = args[i].trim_start_matches('#');
                let v = u32::from_str_radix(hex, 16).expect("hex RGB e.g. FF6B2B");
                color = Rgb::new(((v >> 16) & 0xFF) as u8, ((v >> 8) & 0xFF) as u8, (v & 0xFF) as u8);
            },
            p if !p.starts_with('-') => {
                path = PathBuf::from(p);
            },
            other => {
                eprintln!("Unknown option: {other}");
                std::process::exit(1);
            },
        }
        i += 1;
    }

    let bytes = fs::read(&path).unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    let aref = AssetRef::parse(&bytes).expect("parse VA01");
    let dur_ms = aref
        .anim
        .map(|a| a.spec.duration_ms().round() as u32)
        .unwrap_or(10_000)
        .max(1);

    if bench_only {
        bench_stream(&bytes, 240, 180, 120);
        return;
    }

    let height = ((width * 3) / 4).max(2) & !1;
    let mut rgba = vec![0u8; (width * height * 4) as usize];
    let mut cells = vec![CellNode::default(); 2048];
    let mut codec_scratch = OwnedStreamCodecScratch::new(256 * 1024, 16_384, 2_048);
    let mut out = io::BufWriter::new(io::stdout().lock());

    let start = Instant::now();
    let frame_step = Duration::from_secs_f64(1.0 / fps as f64);
    let mut frame_idx = 0u64;

    let _ = write!(out, "\x1b[2J\x1b[?25l");
    loop {
        let elapsed_ms = start.elapsed().as_millis() as u32;
        if elapsed_ms >= dur_ms {
            break;
        }
        rgba.fill(0);
        let t0 = Instant::now();
        let mut surf = Rgba8888Surface::new(width, height, &mut rgba).expect("surface");
        let opts = RenderOptions {
            time_ms: Some(elapsed_ms),
            color: Some(color),
            ..Default::default()
        };
        if aref.codec.requires_stream_scratch() {
            codec_scratch
                .with_scratch(|sc| {
                    let mut overrides = [NodeOverride::default(); 4];
                    render_stream_with_codec(
                        &aref,
                        opts,
                        &mut surf,
                        &mut cells,
                        &mut overrides,
                        None,
                        Some(sc),
                    )
                })
                .expect("render_stream_with_codec");
        } else {
            let mut overrides = [NodeOverride::default(); 4];
            render_stream(&aref, opts, &mut surf, &mut cells, &mut overrides, None).expect("render_stream");
        }
        let render_us = t0.elapsed().as_micros();

        let mut buf = String::with_capacity((width as usize + 24) * (height as usize / 2 + 2));
        buf.push_str("\x1b[H");
        for y in (0..height as usize).step_by(2) {
            for x in 0..width as usize {
                let top = &rgba[(y * width as usize + x) * 4..];
                let bot = &rgba[((y + 1) * width as usize + x) * 4..];
                let _ = std::fmt::Write::write_fmt(
                    &mut buf,
                    format_args!(
                        "\x1b[38;2;{};{};{}m\x1b[48;2;{};{};{}m▀",
                        top[0], top[1], top[2], bot[0], bot[1], bot[2]
                    ),
                );
            }
            buf.push_str("\x1b[0m\n");
        }
        let _ = std::fmt::Write::write_fmt(
            &mut buf,
            format_args!(
                "Bad Apple!! pure-vector v{} [{}] ({:.1} KB) | {:02}:{:02}.{:01} / {:02}:{:02} | stream {:.2} ms\x1b[K\n",
                aref.version,
                aref.codec.label(),
                bytes.len() as f64 / 1024.0,
                elapsed_ms / 60_000,
                (elapsed_ms / 1000) % 60,
                (elapsed_ms % 1000) / 100,
                dur_ms / 60_000,
                (dur_ms / 1000) % 60,
                render_us as f64 / 1000.0,
            ),
        );
        if out.write_all(buf.as_bytes()).is_err() || out.flush().is_err() {
            break;
        }
        frame_idx += 1;
        let next_due = frame_step * frame_idx as u32;
        if let Some(sleep) = next_due.checked_sub(start.elapsed()) {
            thread::sleep(sleep);
        }
    }
    let _ = write!(out, "\x1b[0m\x1b[?25h");
    let _ = out.flush();
}

fn cmd_compare(args: &[String]) {
    if args.len() < 4 {
        eprintln!("Usage: bad-apple compare <frames.bin> <bad_apple.va> <out.ppm> <frame_idx>...");
        std::process::exit(1);
    }
    let frames = RawFrames::load(Path::new(&args[0]));
    let bytes = fs::read(&args[1]).expect("read va");
    let aref = AssetRef::parse(&bytes).expect("parse AssetRef");
    let out_path = Path::new(&args[2]);
    let idxs: Vec<usize> = args[3..]
        .iter()
        .map(|s| s.parse::<usize>().expect("frame idx"))
        .collect();

    let w = frames.w as u32;
    let h = frames.h as u32;
    let total_w = w as usize * 2;
    let total_h = h as usize * idxs.len();
    let mut rgb = vec![0u8; total_w * total_h * 3];
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    let mut cells = vec![CellNode::default(); 8192];
    let mut codec_scratch = OwnedStreamCodecScratch::new(256 * 1024, 16_384, 2_048);

    for (row, &fi) in idxs.iter().enumerate() {
        let orig = frames.frame(fi);
        let t_ms = ((fi as u64 * 1000) / frames.fps as u64) as u32;
        rgba.fill(0);
        let mut surf = Rgba8888Surface::new(w, h, &mut rgba).expect("surf");
        let opts = RenderOptions {
            time_ms: Some(t_ms),
            color: Some(Rgb::new(0xFF, 0xFF, 0xFF)),
            ..Default::default()
        };
        if aref.codec.requires_stream_scratch() {
            codec_scratch
                .with_scratch(|sc| {
                    let mut ov = [NodeOverride::default(); 4];
                    render_stream_with_codec(&aref, opts, &mut surf, &mut cells, &mut ov, None, Some(sc))
                })
                .expect("render");
        } else {
            let mut ov = [NodeOverride::default(); 4];
            render_stream(&aref, opts, &mut surf, &mut cells, &mut ov, None).expect("render");
        }
        let mut diff_sum = 0u64;
        for y in 0..h as usize {
            for x in 0..w as usize {
                let ov = orig[y * w as usize + x];
                let rv = rgba[(y * w as usize + x) * 4];
                diff_sum += (ov as i32 - rv as i32).unsigned_abs() as u64;
                let dst_l = ((row * h as usize + y) * total_w + x) * 3;
                rgb[dst_l] = ov;
                rgb[dst_l + 1] = ov;
                rgb[dst_l + 2] = ov;
                let dst_r = ((row * h as usize + y) * total_w + w as usize + x) * 3;
                rgb[dst_r] = rv;
                rgb[dst_r + 1] = rv;
                rgb[dst_r + 2] = rv;
            }
        }
        println!(
            "frame {:4} (t={:6} ms): MAE = {:.2}",
            fi,
            t_ms,
            diff_sum as f64 / (w as f64 * h as f64)
        );
    }
    let mut f = fs::File::create(out_path).expect("create ppm");
    write!(f, "P6\n{} {}\n255\n", total_w, total_h).expect("hdr");
    f.write_all(&rgb).expect("rgb");
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("pack") => cmd_pack(&args[1..]),
        Some("compare") => cmd_compare(&args[1..]),
        Some("play") => cmd_play(&args[1..]),
        _ => {
            eprintln!("Usage:");
            eprintln!(
                "  bad-apple pack <frames.bin> [--full-out PATH] [--clip-out PATH] [--codec gop-chain-lz4] [--clip-codec gop-1hop] [--gop-size 16] [--bench-codecs]"
            );
            eprintln!(
                "  bad-apple play [path/to/bad_apple.va] [--width 80] [--fps 15] [--color F4F3EE] [--bench]"
            );
            std::process::exit(1);
        },
    }
}
