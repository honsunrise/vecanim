//! End-to-end regression suite running 20 real open-source Lottie animations through
//! full AOT compilation -> VA01 binary roundtrip -> finite-value audit -> multi-frame
//! rasterization -> zero-alloc `render_stream` parity -> `emit_svg` vs `resvg` pixel parity.
//!
//! Fixture provenance & licenses:
//! - `android_*.json`: Airbnb `lottie-android` test suite (Apache-2.0)
//! - `ios_*.json`: Airbnb `lottie-ios` test suite (Apache-2.0)
//! - `rlottie_*.json`: Samsung `rlottie` example resources (MIT)

use vecanim::{
    AssetRef, CellNode, CompiledAsset, NodeOverride, RenderOptions, Rgba8888Surface, emit_svg,
    rasterize_rgba, render_stream,
};
use vecanim_compiler::{LottieOptions, compile_lottie_to_bytes};
use vecanim_ir::{IrGradientKind, IrNode, IrPaint, IrPayload, IrScene, PlaybackMode};

struct RealFixture {
    name: &'static str,
    json: &'static str,
    max_emit_mae: f64,
}

const FIXTURES: &[RealFixture] = &[
    RealFixture {
        name: "android_ellipse_direction",
        json: include_str!("fixtures/lottie/android_ellipse_direction.json"),
        max_emit_mae: 2.0,
    },
    RealFixture {
        name: "android_star_skew",
        json: include_str!("fixtures/lottie/android_star_skew.json"),
        max_emit_mae: 2.0,
    },
    RealFixture {
        name: "android_reversed_star",
        json: include_str!("fixtures/lottie/android_reversed_star.json"),
        max_emit_mae: 2.0,
    },
    RealFixture {
        name: "android_time_stretch_precomp",
        json: include_str!("fixtures/lottie/android_time_stretch_precomp.json"),
        max_emit_mae: 2.0,
    },
    RealFixture {
        name: "android_remap",
        json: include_str!("fixtures/lottie/android_remap.json"),
        max_emit_mae: 2.0,
    },
    RealFixture {
        name: "android_repeater",
        json: include_str!("fixtures/lottie/android_repeater.json"),
        max_emit_mae: 2.0,
    },
    RealFixture {
        name: "android_gradient_opacity",
        json: include_str!("fixtures/lottie/android_gradient_opacity.json"),
        max_emit_mae: 2.0,
    },
    RealFixture {
        name: "android_dynamic_gradient",
        json: include_str!("fixtures/lottie/android_dynamic_gradient.json"),
        max_emit_mae: 2.0,
    },
    RealFixture {
        name: "android_miter_limit",
        json: include_str!("fixtures/lottie/android_miter_limit.json"),
        max_emit_mae: 2.0,
    },
    RealFixture {
        name: "android_2parents_matte",
        json: include_str!("fixtures/lottie/android_2parents_matte.json"),
        max_emit_mae: 2.0,
    },
    RealFixture {
        name: "android_matte_parent_alpha",
        json: include_str!("fixtures/lottie/android_matte_parent_alpha.json"),
        max_emit_mae: 2.0,
    },
    RealFixture {
        name: "android_matte_time_stretch",
        json: include_str!("fixtures/lottie/android_matte_time_stretch.json"),
        max_emit_mae: 2.0,
    },
    RealFixture {
        name: "ios_repeater_opacity",
        json: include_str!("fixtures/lottie/ios_repeater_opacity.json"),
        max_emit_mae: 2.0,
    },
    RealFixture {
        name: "ios_pr_1699_scaled_masks",
        json: include_str!("fixtures/lottie/ios_pr_1699_scaled_masks.json"),
        max_emit_mae: 2.0,
    },
    RealFixture {
        name: "ios_issue_1744_merge_paths",
        json: include_str!("fixtures/lottie/ios_issue_1744_merge_paths.json"),
        max_emit_mae: 2.0,
    },
    RealFixture {
        name: "ios_issue_2150_precomp_masks",
        json: include_str!("fixtures/lottie/ios_issue_2150_precomp_masks.json"),
        max_emit_mae: 2.0,
    },
    RealFixture {
        name: "rlottie_mask",
        json: include_str!("fixtures/lottie/rlottie_mask.json"),
        max_emit_mae: 2.0,
    },
    RealFixture {
        name: "rlottie_static_dynamic_dash",
        json: include_str!("fixtures/lottie/rlottie_static_dynamic_dash.json"),
        max_emit_mae: 2.0,
    },
    RealFixture {
        name: "rlottie_leap_frog_expr",
        json: include_str!("fixtures/lottie/rlottie_leap_frog_expr.json"),
        max_emit_mae: 2.0,
    },
    RealFixture {
        name: "rlottie_dna_expr",
        json: include_str!("fixtures/lottie/rlottie_dna_expr.json"),
        max_emit_mae: 2.0,
    },
];

fn render_resvg_rgba(svg: &str, width: u32, height: u32) -> Vec<u8> {
    let opt = resvg::usvg::Options::default();
    let tree =
        resvg::usvg::Tree::from_str(svg, &opt, &resvg::usvg::Resolvers::default()).expect("resvg parse");
    let mut pm = resvg::tiny_skia::Pixmap::new(width, height).expect("pixmap");
    let sx = width as f32 / tree.size().width();
    let sy = height as f32 / tree.size().height();
    let s = sx.min(sy);
    let tx = (width as f32 - tree.size().width() * s) * 0.5;
    let ty = (height as f32 - tree.size().height() * s) * 0.5;
    let ts = resvg::tiny_skia::Transform::from_row(s, 0.0, 0.0, s, tx, ty);
    resvg::render(&tree, ts, &mut pm.as_mut());
    let mut data = pm.take();
    for px in data.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a > 0 && a < 255 {
            let au = a as u32;
            px[0] = ((px[0] as u32 * 255 + au / 2) / au).min(255) as u8;
            px[1] = ((px[1] as u32 * 255 + au / 2) / au).min(255) as u8;
            px[2] = ((px[2] as u32 * 255 + au / 2) / au).min(255) as u8;
        }
    }
    data
}

fn premul_mae(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    let pm = |p: &[u8]| -> [u8; 4] {
        let af = p[3] as u32;
        [
            ((p[0] as u32 * af + 127) / 255) as u8,
            ((p[1] as u32 * af + 127) / 255) as u8,
            ((p[2] as u32 * af + 127) / 255) as u8,
            p[3],
        ]
    };
    let mut sum = 0u64;
    for (pa, pb) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0.iter()) {
        let ca = pm(pa);
        let cb = pm(pb);
        for i in 0..4 {
            sum += ca[i].abs_diff(cb[i]) as u64;
        }
    }
    sum as f64 / a.len() as f64
}

fn assert_scene_finite(name: &str, scene: &IrScene) {
    for (i, n) in scene.nodes.iter().enumerate() {
        match n {
            IrNode::Group(g) => {
                assert!(g.opacity.is_finite(), "{name}: non-finite group opacity #{i}");
                assert!(
                    g.transform.iter().all(|v| v.is_finite()),
                    "{name}: non-finite group transform #{i}"
                );
            }
            IrNode::Shape(s) => {
                assert!(
                    s.opacity.is_finite()
                        && s.fill_opacity.is_finite()
                        && s.stroke_opacity.is_finite()
                        && s.stroke_width.is_finite()
                        && s.stroke_miterlimit.is_finite()
                        && s.stroke_dashoffset.is_finite()
                        && s.transform.iter().all(|v| v.is_finite())
                        && s.stroke_dasharray.iter().all(|v| v.is_finite()),
                    "{name}: non-finite shape #{i}"
                );
            }
        }
    }
    for (i, g) in scene.gradients.iter().enumerate() {
        assert!(
            g.transform.iter().all(|v| v.is_finite())
                && g.stops.iter().all(|st| st.offset.is_finite()),
            "{name}: non-finite gradient #{i}"
        );
        match g.kind {
            IrGradientKind::Linear { x1, y1, x2, y2 } => {
                assert!(x1.is_finite() && y1.is_finite() && x2.is_finite() && y2.is_finite());
            }
            IrGradientKind::Radial { cx, cy, r, fx, fy } => {
                assert!(
                    cx.is_finite()
                        && cy.is_finite()
                        && r.is_finite()
                        && fx.is_finite()
                        && fy.is_finite()
                );
            }
        }
    }
}

fn scene_needs_offscreen(scene: &IrScene) -> bool {
    scene.nodes.iter().any(|n| match n {
        IrNode::Group(g) => g.opacity < 0.999 || g.clip_id.is_some() || g.mask_id.is_some(),
        IrNode::Shape(s) => {
            s.clip_id.is_some()
                || s.mask_id.is_some()
                || (s.opacity < 0.999
                    && !matches!(s.fill, IrPaint::None)
                    && !matches!(s.stroke, IrPaint::None))
        }
    }) || scene.tracks.iter().any(|t| {
        matches!(t.channel, vecanim_ir::IrChannel::Opacity)
            && matches!(scene.nodes.get(t.target_node as usize), Some(IrNode::Group(_)))
    })
}

#[test]
fn real_open_source_lottie_fixtures_end_to_end() {
    const SIZE: u32 = 96;
    for fx in FIXTURES {
        let bytes = compile_lottie_to_bytes(fx.json, LottieOptions::default())
            .unwrap_or_else(|e| panic!("{}: compile failed: {e}", fx.name));
        let asset = CompiledAsset::decode(&bytes)
            .unwrap_or_else(|e| panic!("{}: VA01 decode failed: {e:?}", fx.name));
        let IrPayload::Vector(scene) = &asset.payload else {
            panic!("{}: Lottie must compile to Vector IR", fx.name);
        };
        assert_scene_finite(fx.name, scene);

        let dur_ms = asset
            .anim
            .map(|a| match a.spec.mode {
                PlaybackMode::Loop { duration_ms } | PlaybackMode::OneShot { duration_ms, .. } => {
                    duration_ms.round() as u32
                }
                PlaybackMode::IntroLoop {
                    intro_ms, loop_ms, ..
                } => (intro_ms + loop_ms).round() as u32,
                _ => 0,
            })
            .unwrap_or(0);
        let sample_times: Vec<u32> = if dur_ms > 0 {
            vec![0, dur_ms * 37 / 100, dur_ms * 73 / 100]
        } else {
            vec![0]
        };

        let needs_offscreen = scene_needs_offscreen(scene);
        let asset_ref = AssetRef::parse(&bytes).expect("AssetRef::parse");
        let mut cells = vec![CellNode::default(); 8192];
        let mut overrides = vec![NodeOverride::default(); scene.nodes.len().max(1)];
        let mut any_non_blank = false;

        for &t_ms in &sample_times {
            let opts = RenderOptions {
                time_ms: Some(t_ms),
                apply_bleed: false,
                ..Default::default()
            };
            let alloc_px = rasterize_rgba(&asset, SIZE, SIZE, opts)
                .unwrap_or_else(|| panic!("{}: rasterize_rgba returned None at {t_ms}ms", fx.name));
            if alloc_px.as_chunks::<4>().0.iter().any(|p| p[3] > 0) {
                any_non_blank = true;
            }

            // Verify zero-alloc Flash streaming succeeds on every real fixture (and matches alloc pixel-for-pixel when no offscreen group effects exist).
            let mut sbuf = vec![0u8; (SIZE * SIZE * 4) as usize];
            let mut surf = Rgba8888Surface::new(SIZE, SIZE, &mut sbuf).expect("surface");
            render_stream(&asset_ref, opts, &mut surf, &mut cells, &mut overrides, None)
                .unwrap_or_else(|e| panic!("{}: render_stream failed at {t_ms}ms: {e:?}", fx.name));
            surf.unpremultiply_in_place();
            if !needs_offscreen {
                let smae = premul_mae(&alloc_px, &sbuf);
                assert!(
                    smae <= 0.25,
                    "{} at {t_ms}ms: render_stream diverged from alloc (MAE={smae:.3})",
                    fx.name
                );
            }

            // Verify `emit_svg` rendered by `resvg` matches `vecanim`'s rasterizer.
            let svg = emit_svg(&asset, opts);
            let resvg_px = render_resvg_rgba(&svg, SIZE, SIZE);
            let mae = premul_mae(&alloc_px, &resvg_px);
            assert!(
                mae <= fx.max_emit_mae,
                "{} at {t_ms}ms: emit_svg vs rasterizer MAE {mae:.3} > {}",
                fx.name,
                fx.max_emit_mae
            );
        }
        assert!(any_non_blank, "{}: rendered all blank across sampled timestamps", fx.name);
    }
}
