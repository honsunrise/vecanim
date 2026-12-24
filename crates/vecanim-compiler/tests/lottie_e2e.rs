//! End-to-end Lottie JSON -> VA01 -> vecanim (alloc + zero-alloc Flash streaming) integration tests.

use vecanim::{
    AssetRef, CellNode, CompiledAsset, NodeOverride, RenderOptions, Rgba8888Surface, rasterize_rgba,
    render_stream,
};
use vecanim_compiler::{LottieOptions, compile_lottie_to_bytes};

fn count_opaque_pixels(rgba: &[u8]) -> usize {
    rgba.as_chunks::<4>().0.iter().filter(|p| p[3] >= 128).count()
}

fn pixel_at(rgba: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * w + x) * 4) as usize;
    [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
}

#[test]
fn lottie_transform_cubic_bezier_and_zero_alloc_streaming() {
    // 100x100 comp, 1s (60 frames), red 20x20 square moving from (20,50) -> (80,50)
    // with cubic-bezier ease-in-out and 0 -> 90 deg rotation.
    let json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 100,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 60,
            "ks": {
                "o": {"a": 0, "k": 100},
                "a": {"a": 0, "k": [0, 0]},
                "s": {"a": 0, "k": [100, 100]},
                "p": {
                    "a": 1,
                    "k": [
                        {"t": 0, "s": [20, 50], "o": {"x": [0.42], "y": [0]}, "i": {"x": [0.58], "y": [1]}},
                        {"t": 60, "s": [80, 50]}
                    ]
                },
                "r": {
                    "a": 1,
                    "k": [
                        {"t": 0, "s": [0]},
                        {"t": 60, "s": [90]}
                    ]
                }
            },
            "shapes": [{
                "ty": "gr",
                "it": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [20, 20]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}},
                    {"ty": "tr", "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}, "o": {"a": 0, "k": 100}}
                ]
            }]
        }]
    }"#;

    let bytes = compile_lottie_to_bytes(json, LottieOptions::default()).expect("compile lottie");
    let asset = CompiledAsset::decode(&bytes).expect("decode VA01");
    let stream_ref = AssetRef::parse(&bytes).expect("parse zero-alloc");
    assert!(asset.is_animated());

    // At t = 0.0: square centred at (20, 50)
    let f0 = rasterize_rgba(
        &asset,
        100,
        100,
        RenderOptions {
            time_secs: Some(0.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&f0, 100, 20, 50), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&f0, 100, 80, 50)[3], 0);

    // At t = 0.5: square centred at (50, 50) — verify both alloc and zero-alloc stream!
    let f_mid = rasterize_rgba(
        &asset,
        100,
        100,
        RenderOptions {
            time_secs: Some(0.5),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&f_mid, 100, 50, 50), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&f_mid, 100, 20, 50)[3], 0);

    let mut fb = [0u8; 100 * 100 * 4];
    let mut cells = [CellNode::default(); 256];
    let mut overrides = [NodeOverride::default(); 8];
    {
        let mut s = Rgba8888Surface::new(100, 100, &mut fb).unwrap();
        render_stream(
            &stream_ref,
            RenderOptions {
                time_secs: Some(0.5),
                ..Default::default()
            },
            &mut s,
            &mut cells,
            &mut overrides,
            None,
        )
        .unwrap();
        s.unpremultiply_in_place();
    }
    assert_eq!(f_mid, fb, "zero-alloc Lottie stream must match alloc output identically");

    // At t = 0.99: square near (80, 50)
    let f_end = rasterize_rgba(
        &asset,
        100,
        100,
        RenderOptions {
            time_secs: Some(0.99),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&f_end, 100, 80, 50), [255, 0, 0, 255]);
}

#[test]
fn lottie_trim_path_stroke_draw_in_and_bezier_morph() {
    // Line from (10,50) to (90,50) with Trim Paths `e` animating 0% -> 100% over 1s.
    let json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 100,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 60,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {
                    "ty": "sh",
                    "ks": {
                        "a": 1,
                        "k": [
                            {"t": 0, "s": [{"v": [[10, 50], [90, 50]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]], "c": false}]},
                            {"t": 60, "s": [{"v": [[10, 30], [90, 70]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]], "c": false}]}
                        ]
                    }
                },
                {
                    "ty": "tm",
                    "s": {"a": 0, "k": 0},
                    "e": {"a": 1, "k": [{"t": 0, "s": [0]}, {"t": 60, "s": [100]}]},
                    "o": {"a": 0, "k": 0}
                },
                {
                    "ty": "st",
                    "c": {"a": 0, "k": [0, 0.5, 1, 1]},
                    "o": {"a": 0, "k": 100},
                    "w": {"a": 0, "k": 6},
                    "lc": 1, "lj": 1
                }
            ]
        }]
    }"#;

    let bytes = compile_lottie_to_bytes(
        json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let asset = CompiledAsset::decode(&bytes).unwrap();

    let c0 = count_opaque_pixels(
        &rasterize_rgba(
            &asset,
            100,
            100,
            RenderOptions {
                time_secs: Some(0.0),
                ..Default::default()
            },
        )
        .unwrap(),
    );
    let c5 = count_opaque_pixels(
        &rasterize_rgba(
            &asset,
            100,
            100,
            RenderOptions {
                time_secs: Some(0.5),
                ..Default::default()
            },
        )
        .unwrap(),
    );
    let c10 = count_opaque_pixels(
        &rasterize_rgba(
            &asset,
            100,
            100,
            RenderOptions {
                time_secs: Some(1.0),
                ..Default::default()
            },
        )
        .unwrap(),
    );

    assert_eq!(c0, 0, "trim=0% should draw nothing");
    assert!(
        c5 > 150 && c5 < c10,
        "trim=50% ({c5}) should be strictly between 0 and trim=100% ({c10})"
    );
    assert!(c10 > 350, "trim=100% ({c10}) should draw full 80x6 stroke");
}

#[test]
fn lottie_parent_null_precomp_gradient_and_track_matte() {
    // Tests:
    // - Null parent (ind=10) translating by (+20, +10)
    // - Matte layer (ind=2, white circle at 50,50 r=20)
    // - Matted shape layer (ind=3, tt=2 AlphaInverted, gradient fill covering 0..100)
    //   -> outside circle should be filled, inside circle should be punched out!
    let json = r##"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 100,
        "assets": [{
            "id": "comp_0",
            "layers": [{
                "ty": 1, "ind": 1, "ip": 0, "op": 60, "sc": "#22c55e", "sw": 10, "sh": 10,
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [5, 5]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
            }]
        }],
        "layers": [
            {
                "ty": 0, "ind": 11, "refId": "comp_0", "parent": 10, "ip": 0, "op": 60, "st": 0, "sr": 1,
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
            },
            {
                "ty": 3, "ind": 10, "ip": 0, "op": 60,
                "ks": {"o": {"a": 0, "k": 50}, "p": {"a": 0, "k": [20, 10]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
            },
            {
                "ty": 4, "ind": 2, "td": 1, "ip": 0, "op": 60,
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [50, 50]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
                "shapes": [
                    {"ty": "el", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [40, 40]}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 1, 1, 1]}, "o": {"a": 0, "k": 100}}
                ]
            },
            {
                "ty": 4, "ind": 3, "tt": 2, "ip": 0, "op": 60,
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [50, 50]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
                    {"ty": "gf", "t": 1, "s": {"a": 0, "k": [-50, 0]}, "e": {"a": 0, "k": [50, 0]}, "o": {"a": 0, "k": 100},
                     "g": {"p": 2, "k": {"a": 0, "k": [0, 1, 0, 0, 1, 0, 0, 1]}}}
                ]
            }
        ]
    }"##;

    let bytes = compile_lottie_to_bytes(json, LottieOptions::default()).unwrap();
    let asset = CompiledAsset::decode(&bytes).unwrap();
    let img = rasterize_rgba(&asset, 100, 100, RenderOptions::default()).unwrap();

    // Centre (50, 50) is punched out by the AlphaInverted circle matte!
    assert_eq!(pixel_at(&img, 100, 50, 50)[3], 0, "inverted matte centre must be transparent");

    // Left edge (5, 50) should be red from the gradient, right edge (95, 50) blue.
    let left = pixel_at(&img, 100, 5, 50);
    let right = pixel_at(&img, 100, 95, 50);
    assert!(left[0] > 200 && left[2] < 40 && left[3] == 255, "left={left:?}");
    assert!(right[2] > 200 && right[0] < 40 && right[3] == 255, "right={right:?}");

    // Precomp solid layer at (5,5) + Null parent (20,10) = (25..35, 15..25) should be opaque green #22c55e!
    // (Verifies parent transform inherited AND parent's 50% opacity did NOT leak onto child!)
    let child_px = pixel_at(&img, 100, 28, 18);
    assert_eq!(child_px, [0x22, 0xc5, 0x5e, 255], "parented precomp pixel={child_px:?}");

    // P2-13: SVG export preserves inverted mask via feColorMatrix filter.
    let svg = vecanim::emit_svg(&asset, RenderOptions::default());
    assert!(svg.contains("feColorMatrix"), "inverted mask should emit invert filter in SVG");
}

#[test]
fn lottie_overshoot_parity_compound_evenodd_animated_ellipse_and_gradient_alpha() {
    // Tests:
    // - P1-2: Cubic-bezier overshoot y=1.5 matches between alloc and zero-alloc stream
    // - P1-3: Compound even-odd fill (outer rect + inner circle) punches hole in centre
    // - P2-9: Animated ellipse size grows over time
    // - P2-10: Gradient with independent alpha stop (0.5 -> alpha 0) becomes transparent in middle
    let json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 100,
        "layers": [
            {
                "ty": 4, "ind": 1, "ip": 0, "op": 60,
                "ks": {
                    "o": {"a": 0, "k": 100}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0},
                    "p": {
                        "a": 1,
                        "k": [
                            {"t": 0, "s": [10, 10], "o": {"x": [0.5], "y": [1.5]}, "i": {"x": [0.5], "y": [1.5]}},
                            {"t": 60, "s": [50, 10]}
                        ]
                    }
                },
                "shapes": [
                    {"ty": "el", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 1, "k": [{"t": 0, "s": [8, 8]}, {"t": 60, "s": [16, 16]}]}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            },
            {
                "ty": 4, "ind": 2, "ip": 0, "op": 60,
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [50, 60]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [60, 40]}, "r": {"a": 0, "k": 0}},
                    {"ty": "el", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [20, 20]}},
                    {"ty": "fl", "c": {"a": 0, "k": [0, 0, 1, 1]}, "o": {"a": 0, "k": 100}, "r": 2}
                ]
            },
            {
                "ty": 4, "ind": 3, "ip": 0, "op": 60,
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 90]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [50, 0]}, "s": {"a": 0, "k": [100, 10]}, "r": {"a": 0, "k": 0}},
                    {"ty": "gf", "t": 1, "s": {"a": 0, "k": [0, 0]}, "e": {"a": 0, "k": [100, 0]}, "o": {"a": 0, "k": 100},
                     "g": {"p": 2, "k": {"a": 0, "k": [0, 0, 1, 0, 1, 0, 1, 0, 0, 1, 0.5, 0, 1, 1]}}}
                ]
            }
        ]
    }"#;

    let bytes = compile_lottie_to_bytes(json, LottieOptions::default()).unwrap();
    let asset = CompiledAsset::decode(&bytes).unwrap();
    let stream_ref = AssetRef::parse(&bytes).unwrap();
    let opts = RenderOptions {
        time_secs: Some(0.5),
        ..Default::default()
    };

    let alloc_img = rasterize_rgba(&asset, 100, 100, opts).unwrap();
    let mut stream_fb = [0u8; 100 * 100 * 4];
    let mut cells = [CellNode::default(); 256];
    let mut overrides = [NodeOverride::default(); 16];
    {
        let mut s = Rgba8888Surface::new(100, 100, &mut stream_fb).unwrap();
        render_stream(&stream_ref, opts, &mut s, &mut cells, &mut overrides, None).unwrap();
        s.unpremultiply_in_place();
    }
    // P1-2: Overshoot x = 10 + 40 * 1.25 = 60 must match identically in both modes!
    assert_eq!(alloc_img, stream_fb, "alloc vs zero-alloc stream diverged on overshoot bezier");
    assert_eq!(pixel_at(&alloc_img, 100, 60, 10), [255, 0, 0, 255]);

    // P1-3: Even-odd hole at (50, 60) must be transparent while ring at (25, 60) is blue.
    assert_eq!(
        pixel_at(&alloc_img, 100, 50, 60)[3],
        0,
        "compound even-odd centre must be a hole"
    );
    assert_eq!(pixel_at(&alloc_img, 100, 25, 60), [0, 0, 255, 255]);

    // P2-10: Gradient independent alpha stop at x=50 (offset=0.5) must be transparent; x=5 opaque green.
    assert!(pixel_at(&alloc_img, 100, 50, 90)[3] < 20, "mid alpha stop must be transparent");
    assert!(pixel_at(&alloc_img, 100, 5, 90)[3] > 200, "start alpha stop must be opaque");
}

#[test]
fn lottie_scoped_paints_and_animated_compound_evenodd_hole() {
    // Regressions A2 & A4:
    // - Layer 1: [Rect A (left), Fill Red, Rect B (right), Fill Blue] -> A is red, B is blue (Fill Red does not bleed onto B).
    // - Layer 2: [Outer Rect, Animated Inner Ellipse (0 -> 24), Fill Green (even-odd)] -> hole opens smoothly in single pass.
    let json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 100,
        "layers": [
            {
                "ty": 4, "ind": 1, "ip": 0, "op": 60,
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [25, 25]}, "s": {"a": 0, "k": [30, 30]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}},
                    {"ty": "rc", "p": {"a": 0, "k": [75, 25]}, "s": {"a": 0, "k": [30, 30]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [0, 0, 1, 1]}, "o": {"a": 0, "k": 100}}
                ]
            },
            {
                "ty": 4, "ind": 2, "ip": 0, "op": 60,
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [50, 72]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [60, 40]}, "r": {"a": 0, "k": 0}},
                    {"ty": "el", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 1, "k": [{"t": 0, "s": [0, 0]}, {"t": 60, "s": [24, 24]}]}},
                    {"ty": "fl", "c": {"a": 0, "k": [0, 1, 0, 1]}, "o": {"a": 0, "k": 100}, "r": 2}
                ]
            }
        ]
    }"#;

    let bytes = compile_lottie_to_bytes(
        json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let asset = CompiledAsset::decode(&bytes).unwrap();

    let f0 = rasterize_rgba(
        &asset,
        100,
        100,
        RenderOptions {
            time_secs: Some(0.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&f0, 100, 25, 25), [255, 0, 0, 255], "Rect A must be red");
    assert_eq!(
        pixel_at(&f0, 100, 75, 25),
        [0, 0, 255, 255],
        "Rect B must be blue (unpainted by Fill Red)"
    );
    assert_eq!(
        pixel_at(&f0, 100, 50, 72),
        [0, 255, 0, 255],
        "t=0 inner hole has radius 0 so centre is green"
    );

    let f1 = rasterize_rgba(
        &asset,
        100,
        100,
        RenderOptions {
            time_secs: Some(1.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&f1, 100, 50, 72)[3],
        0,
        "t=1 animated compound even-odd hole must punch out centre"
    );
    assert_eq!(
        pixel_at(&f1, 100, 28, 72),
        [0, 255, 0, 255],
        "t=1 outer green ring remains filled"
    );
}

#[test]
fn lottie_out_of_window_keyframes_and_precomp_visibility() {
    // Regression A3: comp window [30, 90] (1s at 60fps), keyframes at t=0 (x=0) and t=120 (x=120).
    // At time_secs=0 (frame 30) square must be at x=30, at 0.5s (frame 60) x=60, at 1.0s (frame 90) x=90.
    let window_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 30, "op": 90, "w": 120, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 120,
            "ks": {
                "o": {"a": 0, "k": 100}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0},
                "p": {"a": 1, "k": [{"t": 0, "s": [0, 20]}, {"t": 120, "s": [120, 20]}]}
            },
            "shapes": [
                {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [12, 12]}, "r": {"a": 0, "k": 0}},
                {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
            ]
        }]
    }"#;
    let bytes = compile_lottie_to_bytes(
        window_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let asset = CompiledAsset::decode(&bytes).unwrap();

    let f0 = rasterize_rgba(
        &asset,
        120,
        40,
        RenderOptions {
            time_secs: Some(0.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&f0, 120, 30, 20), [255, 0, 0, 255], "frame 30 must be at x=30");
    assert_eq!(pixel_at(&f0, 120, 4, 20)[3], 0, "frame 30 must NOT be clamped to x=0");

    let f_mid = rasterize_rgba(
        &asset,
        120,
        40,
        RenderOptions {
            time_secs: Some(0.5),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&f_mid, 120, 60, 20), [255, 0, 0, 255], "frame 60 must be at x=60");

    let f1 = rasterize_rgba(
        &asset,
        120,
        40,
        RenderOptions {
            time_secs: Some(1.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&f1, 120, 90, 20), [255, 0, 0, 255], "frame 90 must be at x=90");
    assert_eq!(pixel_at(&f1, 120, 115, 20)[3], 0, "frame 90 must NOT be clamped to x=120");

    // Regression A8: precomp shifted by st=20 containing child layer ip=0, op=20 -> visible only on frames [20, 40).
    let precomp_json = r##"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 40, "h": 40,
        "assets": [{
            "id": "pc",
            "layers": [{
                "ty": 1, "ind": 1, "ip": 0, "op": 20, "sc": "#22c55e", "sw": 40, "sh": 40,
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
            }]
        }],
        "layers": [{
            "ty": 0, "ind": 1, "refId": "pc", "ip": 0, "op": 60, "st": 20, "sr": 1,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
        }]
    }"##;
    let pc_bytes = compile_lottie_to_bytes(
        precomp_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let pc_asset = CompiledAsset::decode(&pc_bytes).unwrap();
    let before = rasterize_rgba(
        &pc_asset,
        40,
        40,
        RenderOptions {
            time_secs: Some(0.1),
            ..Default::default()
        },
    )
    .unwrap();
    let during = rasterize_rgba(
        &pc_asset,
        40,
        40,
        RenderOptions {
            time_secs: Some(0.5),
            ..Default::default()
        },
    )
    .unwrap();
    let after = rasterize_rgba(
        &pc_asset,
        40,
        40,
        RenderOptions {
            time_secs: Some(0.8),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&before, 40, 20, 20)[3], 0, "precomp child must be hidden before st=20");
    assert_eq!(
        pixel_at(&during, 40, 20, 20),
        [0x22, 0xc5, 0x5e, 255],
        "precomp child must be visible during [20, 40)"
    );
    assert_eq!(
        pixel_at(&after, 40, 20, 20)[3],
        0,
        "precomp child must be hidden after frame 40"
    );
}

#[test]
fn lottie_discrete_geom_hold_animated_trim_static_anim_and_hidden_matte() {
    // Regression A9 (discrete `h: 1` ellipse size hold) + A10 (animated rect + 50% trim path) + Self-3 (hidden tt layer)
    let json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 100,
        "layers": [
            {
                "ty": 4, "ind": 1, "ip": 0, "op": 60,
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [50, 25]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
                "shapes": [
                    {"ty": "el", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 1, "k": [{"t": 0, "s": [10, 10], "h": 1}, {"t": 60, "s": [40, 40]}]}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            },
            {
                "ty": 4, "ind": 2, "ip": 0, "op": 60,
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [50, 75]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 1, "k": [{"t": 0, "s": [20, 20]}, {"t": 60, "s": [60, 40]}]}, "r": {"a": 0, "k": 0}},
                    {"ty": "tm", "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 50}, "o": {"a": 0, "k": 0}},
                    {"ty": "st", "c": {"a": 0, "k": [0, 0, 1, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 4}, "lc": 1, "lj": 1}
                ]
            },
            {
                "ty": 4, "ind": 3, "ip": 0, "op": 60,
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [10, 10]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [12, 12]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [0, 1, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            },
            {
                "ty": 4, "ind": 4, "hd": true, "tt": 1, "ip": 0, "op": 60,
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [10, 10]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [12, 12]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 1, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            }
        ]
    }"#;
    let bytes = compile_lottie_to_bytes(
        json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let asset = CompiledAsset::decode(&bytes).unwrap();

    let f_mid = rasterize_rgba(
        &asset,
        100,
        100,
        RenderOptions {
            time_secs: Some(0.5),
            ..Default::default()
        },
    )
    .unwrap();
    let f_end = rasterize_rgba(
        &asset,
        100,
        100,
        RenderOptions {
            time_secs: Some(1.0),
            ..Default::default()
        },
    )
    .unwrap();

    // A9: discrete hold stays radius 5 at t=0.5 (x=65 transparent) and snaps to radius 20 at t=1.0 (x=65 red).
    assert_eq!(pixel_at(&f_mid, 100, 65, 25)[3], 0, "discrete hold must not ramp at t=0.5");
    assert_eq!(
        pixel_at(&f_end, 100, 65, 25),
        [255, 0, 0, 255],
        "discrete hold must snap at t=1.0"
    );

    // A10: at t=1.0, rect is 60x40 centered at (50, 75) => x in [20, 80], y in [55, 95].
    // Lottie CW 50% trim starts at top-right (80,55) -> right edge (40) + bottom edge (60) = 100 = 50% of 200 perimeter.
    // So right edge (80, 75) and bottom edge (50, 95) must be drawn blue, while top edge (50, 55) is trimmed off.
    assert_eq!(
        pixel_at(&f_end, 100, 80, 75),
        [0, 0, 255, 255],
        "50% trim right edge must be stroked"
    );
    assert_eq!(
        pixel_at(&f_end, 100, 50, 95),
        [0, 0, 255, 255],
        "50% trim bottom edge must reach full width using animated perimeter"
    );
    assert_eq!(
        pixel_at(&f_end, 100, 50, 55)[3],
        0,
        "50% trim top edge must remain trimmed/empty"
    );

    // Self-3: hidden layer with tt=1 must NOT consume visible green square at (10, 10)!
    assert_eq!(
        pixel_at(&f_mid, 100, 10, 10),
        [0, 255, 0, 255],
        "hidden matte consumer must not suppress preceding layer"
    );

    // Regression Self-2: static Lottie (ip == op) with `a: 1` transform keyframes retains initial transform.
    let static_anim_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 0, "w": 100, "h": 100,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 0,
            "ks": {
                "o": {"a": 0, "k": 100}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0},
                "p": {"a": 1, "k": [{"t": 0, "s": [70, 50]}, {"t": 30, "s": [20, 50]}]}
            },
            "shapes": [
                {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [20, 20]}, "r": {"a": 0, "k": 0}},
                {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
            ]
        }]
    }"#;
    let static_bytes = compile_lottie_to_bytes(static_anim_json, LottieOptions::default()).unwrap();
    let static_asset = CompiledAsset::decode(&static_bytes).unwrap();
    let static_img = rasterize_rgba(&static_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&static_img, 100, 70, 50),
        [255, 0, 0, 255],
        "static Lottie with a:1 transform must preserve initial position"
    );
}

#[test]
fn lottie_round3_reversed_precomp_exact_hold_empty_matte_gp_guard_rect_radius_and_scoped_trim() {
    // Regression P1 #4: negative time_stretch (`sr = -1`, `st = 60`) precomp remains visible and plays in reverse.
    let rev_precomp_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 40,
        "assets": [{
            "id": "rev_pc",
            "layers": [{
                "ty": 4, "ind": 1, "ip": 0, "op": 61,
                "ks": {
                    "o": {"a": 0, "k": 100}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0},
                    "p": {"a": 1, "k": [{"t": 0, "s": [20, 20]}, {"t": 60, "s": [80, 20]}]}
                },
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [14, 14]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            }]
        }],
        "layers": [{
            "ty": 0, "ind": 1, "refId": "rev_pc", "ip": 0, "op": 60, "st": 60, "sr": -1,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
        }]
    }"#;
    let rev_bytes = compile_lottie_to_bytes(
        rev_precomp_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let rev_asset = CompiledAsset::decode(&rev_bytes).unwrap();
    let r0 = rasterize_rgba(
        &rev_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(0.0),
            ..Default::default()
        },
    )
    .unwrap();
    let r1 = rasterize_rgba(
        &rev_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(1.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&r0, 100, 80, 20),
        [255, 0, 0, 255],
        "sr=-1 precomp at t=0 must start at frame 60 (x=80)"
    );
    assert_eq!(
        pixel_at(&r1, 100, 20, 20),
        [255, 0, 0, 255],
        "sr=-1 precomp at t=1 must end at frame 0 (x=20)"
    );

    // Regression P1 #5: Discrete hold at frame 63 on op=120 must NOT drift below 63 via f32 round-trip.
    let hold63_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 120, "w": 100, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 120,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"v": [[10, 20], [90, 20]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]], "c": false}}},
                {"ty": "tm", "s": {"a": 0, "k": 0}, "e": {"a": 1, "k": [{"t": 0, "s": [0], "h": 1}, {"t": 63, "s": [100]}]}, "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [0, 0, 1, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 6}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let h63_bytes = compile_lottie_to_bytes(
        hold63_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let h63_asset = CompiledAsset::decode(&h63_bytes).unwrap();
    let before63 = rasterize_rgba(
        &h63_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(1.0),
            ..Default::default()
        },
    )
    .unwrap();
    let at90 = rasterize_rgba(
        &h63_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(1.5),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(count_opaque_pixels(&before63), 0, "before frame 63 hold must remain 0%");
    assert_eq!(
        pixel_at(&at90, 100, 85, 20),
        [0, 0, 255, 255],
        "after frame 63 hold must be 100% complete (not ramped)"
    );

    // Regression P1 #6: Empty matte source hides normal matte (tt=1), passes inverted matte (tt=2).
    let empty_matte_json = r##"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 60, "h": 40,
        "layers": [
            {"ty": 4, "ind": 1, "td": 1, "ip": 0, "op": 60,
             "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
             "shapes": []},
            {"ty": 1, "ind": 2, "tt": 1, "ip": 0, "op": 60, "sc": "#ff0000", "sw": 20, "sh": 20,
             "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [5, 10]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}},
            {"ty": 4, "ind": 3, "td": 1, "ip": 0, "op": 60,
             "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
             "shapes": []},
            {"ty": 1, "ind": 4, "tt": 2, "ip": 0, "op": 60, "sc": "#00ff00", "sw": 20, "sh": 20,
             "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [35, 10]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}}
        ]
    }"##;
    let em_bytes = compile_lottie_to_bytes(empty_matte_json, LottieOptions::default()).unwrap();
    let em_asset = CompiledAsset::decode(&em_bytes).unwrap();
    let em_img = rasterize_rgba(&em_asset, 60, 40, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&em_img, 60, 15, 20)[3],
        0,
        "normal matte with empty source must hide layer"
    );
    assert_eq!(
        pixel_at(&em_img, 60, 45, 20),
        [0, 255, 0, 255],
        "inverted matte with empty source must pass layer"
    );

    // Regression P1 #7: Huge gradient stop count `g.p` must not overflow or panic.
    let huge_gp_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 32, "h": 32,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 60,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "rc", "p": {"a": 0, "k": [16, 16]}, "s": {"a": 0, "k": [20, 20]}, "r": {"a": 0, "k": 0}},
                {"ty": "gf", "t": 1, "s": {"a": 0, "k": [0, 0]}, "e": {"a": 0, "k": [32, 0]}, "o": {"a": 0, "k": 100},
                 "g": {"p": 4611686018427387904, "k": {"a": 0, "k": [0, 1, 0, 0, 1, 0, 0, 1]}}}
            ]
        }]
    }"#;
    let _ = compile_lottie_to_bytes(huge_gp_json, LottieOptions::default()).expect("huge g.p must not panic");

    // Regression P2 #9 (rect radius clamped after interpolation) + P2 #11 (scoped trim path):
    let rad_trim_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 100,
        "layers": [
            {
                "ty": 4, "ind": 1, "ip": 0, "op": 60,
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [50, 20]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 40]},
                     "r": {"a": 1, "k": [{"t": 0, "s": [0]}, {"t": 60, "s": [40]}]}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            },
            {
                "ty": 4, "ind": 2, "ip": 0, "op": 60,
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
                "shapes": [
                    {"ty": "sh", "ks": {"a": 0, "k": {"v": [[10, 60], [90, 60]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]], "c": false}}},
                    {"ty": "tm", "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 50}, "o": {"a": 0, "k": 0}},
                    {"ty": "sh", "ks": {"a": 0, "k": {"v": [[10, 80], [90, 80]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]], "c": false}}},
                    {"ty": "st", "c": {"a": 0, "k": [0, 0, 1, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 6}, "lc": 1, "lj": 1}
                ]
            }
        ]
    }"#;
    let rt_bytes = compile_lottie_to_bytes(
        rad_trim_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let rt_asset = CompiledAsset::decode(&rt_bytes).unwrap();
    let rt_mid = rasterize_rgba(
        &rt_asset,
        100,
        100,
        RenderOptions {
            time_secs: Some(0.5),
            ..Default::default()
        },
    )
    .unwrap();
    // At t=0.5, raw radius is 20 (clamped to min(100,40)/2 = 20). Corner arc touches (5.86, 5.86),
    // so pixel (4,4) is completely outside (alpha 0); if pre-clamped to 10 (arc at 2.93), (4,4) would be 255!
    assert_eq!(
        pixel_at(&rt_mid, 100, 4, 4)[3],
        0,
        "midpoint radius must be 20 (not pre-clamped 10)"
    );
    // Scoped trim: top line (Path A) trimmed to 50% (x=70 empty); bottom line (Path B) untrimmed (x=70 blue)!
    assert_eq!(
        pixel_at(&rt_mid, 100, 30, 60),
        [0, 0, 255, 255],
        "Path A first half must be stroked"
    );
    assert_eq!(pixel_at(&rt_mid, 100, 70, 60)[3], 0, "Path A second half must be trimmed");
    assert_eq!(
        pixel_at(&rt_mid, 100, 70, 80),
        [0, 0, 255, 255],
        "Path B after Trim must NOT be trimmed"
    );

    // Regression P2 #10: single-property out-of-window CubicBezier trim preserves non-linear curvature.
    let oow_trim_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 30, "op": 90, "w": 100, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 120,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"v": [[0, 20], [100, 20]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]], "c": false}}},
                {"ty": "tm", "s": {"a": 0, "k": 0}, "o": {"a": 0, "k": 0},
                 "e": {"a": 1, "k": [
                     {"t": 0, "s": [0], "o": {"x": [0.05], "y": [0.95]}, "i": {"x": [0.1], "y": [1.0]}},
                     {"t": 120, "s": [100]}
                 ]}},
                {"ty": "st", "c": {"a": 0, "k": [0, 0, 1, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 6}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let oow_bytes = compile_lottie_to_bytes(
        oow_trim_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let oow_asset = CompiledAsset::decode(&oow_bytes).unwrap();
    let oow_mid = rasterize_rgba(
        &oow_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(0.5),
            ..Default::default()
        },
    )
    .unwrap();
    // With strong ease-out cubic bezier on [0..120], at frame 60 (t=0.5s) trim is > 90%, well past linear 50%!
    assert_eq!(
        pixel_at(&oow_mid, 100, 88, 20),
        [0, 0, 255, 255],
        "out-of-window cubic trim must preserve curve"
    );
}

#[test]
fn lottie_round4_reversed_hold_compound_ip_op_knot_sync_and_crossing_trim() {
    // Regression P1 #3: reversed precomp (`sr = -1`) with Hold keyframe holds the earlier frame's value on (0, 1].
    let rev_hold_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 40,
        "assets": [{
            "id": "pre_hold",
            "layers": [{
                "ty": 4, "ind": 1, "ip": 0, "op": 61,
                "ks": {
                    "o": {"a": 0, "k": 100},
                    "p": {"a": 1, "k": [{"t": 0, "s": [20, 20], "h": 1}, {"t": 60, "s": [80, 20]}]},
                    "a": {"a": 0, "k": [0, 0]},
                    "s": {"a": 0, "k": [100, 100]},
                    "r": {"a": 0, "k": 0}
                },
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [16, 16]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            }]
        }],
        "layers": [{
            "ty": 0, "ind": 1, "refId": "pre_hold", "ip": 0, "op": 60, "st": 60, "sr": -1,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
        }]
    }"#;
    let rh_bytes = compile_lottie_to_bytes(
        rev_hold_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let rh_asset = CompiledAsset::decode(&rh_bytes).unwrap();
    let rh_0 = rasterize_rgba(
        &rh_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(0.0),
            ..Default::default()
        },
    )
    .unwrap();
    let rh_mid = rasterize_rgba(
        &rh_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(0.5),
            ..Default::default()
        },
    )
    .unwrap();
    let rh_end = rasterize_rgba(
        &rh_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(1.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&rh_0, 100, 80, 20),
        [255, 0, 0, 255],
        "at t=0 (local frame 60) must be at x=80"
    );
    assert_eq!(
        pixel_at(&rh_mid, 100, 20, 20),
        [255, 0, 0, 255],
        "at t=0.5 (local frame 30) must hold x=20"
    );
    assert_eq!(pixel_at(&rh_mid, 100, 80, 20)[3], 0, "at t=0.5 must NOT hold x=80");
    assert_eq!(
        pixel_at(&rh_end, 100, 20, 20),
        [255, 0, 0, 255],
        "at t=1.0 (local frame 0) must be at x=20"
    );

    // Regression P1 #4: reversed precomp with compound fill + Hold keyframe must not double-reverse Discrete.
    let rev_compound_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 100,
        "assets": [{
            "id": "pre_cmp",
            "layers": [{
                "ty": 4, "ind": 1, "ip": 0, "op": 60,
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [50, 50]}, "s": {"a": 0, "k": [80, 80]}, "r": {"a": 0, "k": 0}},
                    {"ty": "rc", "p": {"a": 0, "k": [50, 50]}, "s": {"a": 1, "k": [
                        {"t": 0, "s": [10, 10], "h": 1},
                        {"t": 30, "s": [40, 40]},
                        {"t": 60, "s": [60, 60]}
                    ]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [0, 0, 1, 1]}, "o": {"a": 0, "k": 100}, "r": 2}
                ]
            }]
        }],
        "layers": [{
            "ty": 0, "ind": 1, "refId": "pre_cmp", "ip": 0, "op": 60, "st": 60, "sr": -1,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
        }]
    }"#;
    let rc_bytes = compile_lottie_to_bytes(
        rev_compound_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let rc_asset = CompiledAsset::decode(&rc_bytes).unwrap();
    // At t=0.25s (local frame 45, in [30..60] linear ramp): hole size is 50x50 (x in [25..75]), so (28,50) is inside hole (alpha 0).
    let rc_q1 = rasterize_rgba(
        &rc_asset,
        100,
        100,
        RenderOptions {
            time_secs: Some(0.25),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&rc_q1, 100, 28, 50)[3], 0, "at t=0.25s (lf=45) hole must be 50x50");
    // At t=0.75s (local frame 15, in [0..30) hold): hole size is 10x10 (x in [45..55]), so (35,50) is solid blue.
    let rc_q3 = rasterize_rgba(
        &rc_asset,
        100,
        100,
        RenderOptions {
            time_secs: Some(0.75),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&rc_q3, 100, 35, 50),
        [0, 0, 255, 255],
        "at t=0.75s (lf=15) hole must hold 10x10"
    );

    // Regression P1 #6: Hold pre-jump knot uses synchronized local frame for coupled properties (`RectX` from `p` + `s`).
    let sync_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 2000, "w": 160, "h": 60,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 2000,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "rc",
                 "p": {"a": 1, "k": [{"t": 0, "s": [80, 30], "h": 1}, {"t": 2000, "s": [120, 30]}]},
                 "s": {"a": 1, "k": [{"t": 0, "s": [20, 20]}, {"t": 1998, "s": [20, 20]}, {"t": 2000, "s": [100, 20]}]},
                 "r": {"a": 0, "k": 0}},
                {"ty": "fl", "c": {"a": 0, "k": [0, 1, 0, 1]}, "o": {"a": 0, "k": 100}}
            ]
        }]
    }"#;
    let sy_bytes = compile_lottie_to_bytes(
        sync_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let sy_asset = CompiledAsset::decode(&sy_bytes).unwrap();
    // At frame 1999: center=80, width=60 -> rect covers x in [50..110], so x=55 is green (would be empty if left edge drifted to 70!).
    let sy_1999 = rasterize_rgba(
        &sy_asset,
        160,
        60,
        RenderOptions {
            time_secs: Some(1999.0 / 60.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&sy_1999, 160, 55, 30),
        [0, 255, 0, 255],
        "frame 1999 left edge must be 50 (not 70)"
    );
    assert_eq!(
        pixel_at(&sy_1999, 160, 105, 30),
        [0, 255, 0, 255],
        "frame 1999 right edge must be 110"
    );

    // Regression P2 #8: reversed precomp `ip`/`op` half-open boundary `[10, 40)` maps to `(20/60, 50/60]`.
    let rev_ipop_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 40, "h": 40,
        "assets": [{
            "id": "pre_ipop",
            "layers": [{
                "ty": 4, "ind": 1, "ip": 10, "op": 40,
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [20, 20]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [20, 20]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            }]
        }],
        "layers": [{
            "ty": 0, "ind": 1, "refId": "pre_ipop", "ip": 0, "op": 60, "st": 60, "sr": -1,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
        }]
    }"#;
    let io_bytes = compile_lottie_to_bytes(
        rev_ipop_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let io_asset = CompiledAsset::decode(&io_bytes).unwrap();
    let at_f = |f: f32| {
        rasterize_rgba(
            &io_asset,
            40,
            40,
            RenderOptions {
                time_secs: Some(f / 60.0),
                ..Default::default()
            },
        )
        .unwrap()
    };
    assert_eq!(
        pixel_at(&at_f(20.0), 40, 20, 20)[3],
        0,
        "root frame 20 -> local op=40 must be hidden"
    );
    assert_eq!(
        pixel_at(&at_f(21.0), 40, 20, 20),
        [255, 0, 0, 255],
        "root frame 21 -> local 39 must be visible"
    );
    assert_eq!(
        pixel_at(&at_f(50.0), 40, 20, 20),
        [255, 0, 0, 255],
        "root frame 50 -> local ip=10 must be visible"
    );
    assert_eq!(
        pixel_at(&at_f(51.0), 40, 20, 20)[3],
        0,
        "root frame 51 -> local 9 must be hidden"
    );

    // Regression P2 #10: single-property Trim Path where `start` crosses static `end` shrinks to zero at midpoint.
    let cross_trim_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 60,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"v": [[0, 20], [100, 20]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]], "c": false}}},
                {"ty": "tm",
                 "s": {"a": 1, "k": [{"t": 0, "s": [0]}, {"t": 60, "s": [100]}]},
                 "e": {"a": 0, "k": 50},
                 "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [0, 0, 1, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 6}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let ct_bytes = compile_lottie_to_bytes(
        cross_trim_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let ct_asset = CompiledAsset::decode(&ct_bytes).unwrap();
    let ct_q1 = rasterize_rgba(
        &ct_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(0.25),
            ..Default::default()
        },
    )
    .unwrap();
    let ct_mid = rasterize_rgba(
        &ct_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(0.5),
            ..Default::default()
        },
    )
    .unwrap();
    let ct_q3 = rasterize_rgba(
        &ct_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(0.75),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&ct_q1, 100, 10, 20)[3], 0, "at t=0.25 [25..50] x=10 must be empty");
    assert_eq!(
        pixel_at(&ct_q1, 100, 38, 20),
        [0, 0, 255, 255],
        "at t=0.25 [25..50] x=38 must be blue"
    );
    assert!(
        ct_mid.as_chunks::<4>().0.iter().all(|p| p[3] == 0),
        "at t=0.5 (start=end=50%) entire stroke must vanish"
    );
    assert_eq!(
        pixel_at(&ct_q3, 100, 62, 20),
        [0, 0, 255, 255],
        "at t=0.75 [50..75] x=62 must be blue"
    );
    assert_eq!(pixel_at(&ct_q3, 100, 90, 20)[3], 0, "at t=0.75 [50..75] x=90 must be empty");
}

#[test]
fn lottie_round5_trim_easing_zero_span_end_long_reversed_and_ccw_nonzero_hole() {
    // Regression R5 #3: linear crossing on segment 1 must preserve CubicBezier easing on segment 0.
    let trim_ease_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 60,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"v": [[0, 20], [100, 20]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]], "c": false}}},
                {"ty": "tm",
                 "s": {"a": 1, "k": [
                     {"t": 0, "s": [0], "o": {"x": [0.333333], "y": [1.0]}, "i": {"x": [0.666667], "y": [1.0]}},
                     {"t": 30, "s": [40]},
                     {"t": 60, "s": [80]}
                 ]},
                 "e": {"a": 0, "k": 50},
                 "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [0, 0, 1, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 6}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let te_bytes = compile_lottie_to_bytes(
        trim_ease_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let te_asset = CompiledAsset::decode(&te_bytes).unwrap();
    // At frame 15 (t=0.25s), cubic ease-out pushes start to ~35%, so x=25 is empty while x=42 is blue.
    let te_15 = rasterize_rgba(
        &te_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(15.0 / 60.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&te_15, 100, 25, 20)[3],
        0,
        "frame 15 must preserve CubicBezier easing (start ~35%)"
    );
    assert_eq!(
        pixel_at(&te_15, 100, 42, 20),
        [0, 0, 255, 255],
        "frame 15 [35..50] must be stroked"
    );
    // At frame 37.5 (crossing point start=end=50%), stroke vanishes completely.
    let te_cross = rasterize_rgba(
        &te_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(37.5 / 60.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        te_cross.as_chunks::<4>().0.iter().all(|p| p[3] == 0),
        "frame 37.5 crossing must vanish"
    );

    // Regression R5 #5: animated `end` leaving zero-span (`start=50, end: 50 -> 100`) strokes [50..75] at midpoint.
    let end_zero_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 60,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"v": [[0, 20], [100, 20]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]], "c": false}}},
                {"ty": "tm",
                 "s": {"a": 0, "k": 50},
                 "e": {"a": 1, "k": [{"t": 0, "s": [50]}, {"t": 60, "s": [100]}]},
                 "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [0, 0, 1, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 6}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let ez_bytes = compile_lottie_to_bytes(
        end_zero_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let ez_asset = CompiledAsset::decode(&ez_bytes).unwrap();
    let ez_0 = rasterize_rgba(
        &ez_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(0.0),
            ..Default::default()
        },
    )
    .unwrap();
    let ez_mid = rasterize_rgba(
        &ez_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(0.5),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        ez_0.as_chunks::<4>().0.iter().all(|p| p[3] == 0),
        "at t=0 (s=e=50%) stroke must be empty"
    );
    assert_eq!(pixel_at(&ez_mid, 100, 35, 20)[3], 0, "at t=0.5 [50..75] x=35 must be empty");
    assert_eq!(
        pixel_at(&ez_mid, 100, 62, 20),
        [0, 0, 255, 255],
        "at t=0.5 [50..75] x=62 must be blue"
    );

    // Regression R5 #6: long 60,000-frame reversed precomp switches visibility on exact frame 30,001 without 1-frame lag.
    let long_rev_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60000, "w": 40, "h": 40,
        "assets": [{
            "id": "pre_long",
            "layers": [{
                "ty": 4, "ind": 1, "ip": 15000, "op": 30000,
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [20, 20]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [20, 20]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            }]
        }],
        "layers": [{
            "ty": 0, "ind": 1, "refId": "pre_long", "ip": 0, "op": 60000, "st": 60000, "sr": -1,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
        }]
    }"#;
    let lr_bytes = compile_lottie_to_bytes(
        long_rev_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let lr_asset = CompiledAsset::decode(&lr_bytes).unwrap();
    let lr_30000 = rasterize_rgba(
        &lr_asset,
        40,
        40,
        RenderOptions {
            time_secs: Some(30000.0 / 60.0),
            ..Default::default()
        },
    )
    .unwrap();
    let lr_30001 = rasterize_rgba(
        &lr_asset,
        40,
        40,
        RenderOptions {
            time_secs: Some(30001.0 / 60.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&lr_30000, 40, 20, 20)[3],
        0,
        "root frame 30000 -> local op=30000 must be hidden"
    );
    assert_eq!(
        pixel_at(&lr_30001, 40, 20, 20),
        [255, 0, 0, 255],
        "root frame 30001 -> local 29999 must be visible"
    );

    // Regression R5 #9: CCW (`d: 3`) inner rectangle punches a NonZero (`r: 1`) winding hole in compound fill.
    let ccw_hole_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 100,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 60,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "rc", "d": 1, "p": {"a": 0, "k": [50, 50]}, "s": {"a": 0, "k": [80, 80]}, "r": {"a": 0, "k": 0}},
                {"ty": "rc", "d": 3, "p": {"a": 0, "k": [50, 50]}, "s": {"a": 0, "k": [40, 40]}, "r": {"a": 0, "k": 0}},
                {"ty": "fl", "r": 1, "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
            ]
        }]
    }"#;
    let cw_bytes = compile_lottie_to_bytes(ccw_hole_json, LottieOptions::default()).unwrap();
    let cw_asset = CompiledAsset::decode(&cw_bytes).unwrap();
    let cw_rgba = rasterize_rgba(&cw_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(pixel_at(&cw_rgba, 100, 20, 50), [255, 0, 0, 255], "outer ring must be red");
    assert_eq!(
        pixel_at(&cw_rgba, 100, 50, 50)[3],
        0,
        "CCW inner rect must punch NonZero hole at center"
    );
}

#[test]
fn lottie_round6_fullspan_trim_rev_hold_op0_compound_long_and_ccw_ellipse_trim() {
    // Regression R6 #2: zero-span -> full-span trim with non-zero offset (o=180, s: 100->0, e: 100)
    // must keep continuous dashoffset across interior frames without drifting toward 0.0.
    let fullspan_trim_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 60,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"v": [[0, 20], [100, 20]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]], "c": false}}},
                {"ty": "tm",
                 "s": {"a": 1, "k": [{"t": 0, "s": [100]}, {"t": 60, "s": [0]}]},
                 "e": {"a": 0, "k": 100},
                 "o": {"a": 0, "k": 180}},
                {"ty": "st", "c": {"a": 0, "k": [0, 0, 1, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 6}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let fs_bytes = compile_lottie_to_bytes(
        fullspan_trim_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let fs_asset = CompiledAsset::decode(&fs_bytes).unwrap();
    let fs_0 = rasterize_rgba(
        &fs_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(0.0),
            ..Default::default()
        },
    )
    .unwrap();
    let fs_mid = rasterize_rgba(
        &fs_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(0.5),
            ..Default::default()
        },
    )
    .unwrap();
    let fs_end = rasterize_rgba(
        &fs_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(1.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        fs_0.as_chunks::<4>().0.iter().all(|p| p[3] == 0),
        "at t=0 (s=e=100%) stroke must vanish"
    );
    // At t=0.5 (s=50%, e=100%, o=180 deg): shift = (0.5 + 0.5)*100 = 100 -> wrapped to [0..50].
    assert_eq!(
        pixel_at(&fs_mid, 100, 25, 20),
        [0, 0, 255, 255],
        "at t=0.5 with o=180 [0..50] must be painted"
    );
    assert_eq!(
        pixel_at(&fs_mid, 100, 75, 20)[3],
        0,
        "at t=0.5 with o=180 [50..100] must be empty"
    );
    assert_eq!(
        pixel_at(&fs_end, 100, 25, 20),
        [0, 0, 255, 255],
        "at t=1.0 full-span must cover left half"
    );
    assert_eq!(
        pixel_at(&fs_end, 100, 75, 20),
        [0, 0, 255, 255],
        "at t=1.0 full-span must cover right half"
    );

    // Regression R6 #7: reversed hold ending 1 full frame before comp window on a 120k-frame comp
    // must already hold the earlier keyframe value at root frame 0.
    let long_rev_hold_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 120000, "w": 100, "h": 40,
        "assets": [{
            "id": "pre_long_hold",
            "layers": [{
                "ty": 4, "ind": 1, "ip": 0, "op": 120010,
                "ks": {
                    "o": {"a": 0, "k": 100},
                    "p": {"a": 1, "k": [{"t": 0, "s": [20, 20], "h": 1}, {"t": 120001, "s": [80, 20]}]},
                    "a": {"a": 0, "k": [0, 0]},
                    "s": {"a": 0, "k": [100, 100]},
                    "r": {"a": 0, "k": 0}
                },
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [16, 16]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            }]
        }],
        "layers": [{
            "ty": 0, "ind": 1, "refId": "pre_long_hold", "ip": 0, "op": 120000, "st": 120000, "sr": -1,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
        }]
    }"#;
    let lrh_bytes = compile_lottie_to_bytes(
        long_rev_hold_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let lrh_asset = CompiledAsset::decode(&lrh_bytes).unwrap();
    let lrh_0 = rasterize_rgba(
        &lrh_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(0.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&lrh_0, 100, 20, 20),
        [255, 0, 0, 255],
        "root frame 0 -> local 120000 (< 120001) must already hold x=20"
    );
    assert_eq!(pixel_at(&lrh_0, 100, 80, 20)[3], 0, "root frame 0 must NOT flash x=80");

    // Regression R6 #8: reversed precomp whose child `op` maps exactly to root frame 0 (`t_in == 0.0`)
    // must be hidden at root frame 0 and visible from root frame 1 onward.
    let rev_op0_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 40, "h": 40,
        "assets": [{
            "id": "pre_op0",
            "layers": [{
                "ty": 4, "ind": 1, "ip": 0, "op": 60,
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [20, 20]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [20, 20]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            }]
        }],
        "layers": [{
            "ty": 0, "ind": 1, "refId": "pre_op0", "ip": 0, "op": 60, "st": 60, "sr": -1,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
        }]
    }"#;
    let op0_bytes = compile_lottie_to_bytes(
        rev_op0_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let op0_asset = CompiledAsset::decode(&op0_bytes).unwrap();
    let op0_f0 = rasterize_rgba(
        &op0_asset,
        40,
        40,
        RenderOptions {
            time_secs: Some(0.0),
            ..Default::default()
        },
    )
    .unwrap();
    let op0_f1 = rasterize_rgba(
        &op0_asset,
        40,
        40,
        RenderOptions {
            time_secs: Some(1.0 / 60.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&op0_f0, 40, 20, 20)[3],
        0,
        "root frame 0 -> local op=60 must be hidden"
    );
    assert_eq!(
        pixel_at(&op0_f1, 40, 20, 20),
        [255, 0, 0, 255],
        "root frame 1 -> local 59 must be visible"
    );

    // Regression R6 #9: long 60,000-frame reversed precomp compound fill Hold jump switches cleanly on next frame.
    let long_rev_cmp_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60000, "w": 100, "h": 100,
        "assets": [{
            "id": "pre_long_cmp",
            "layers": [{
                "ty": 4, "ind": 1, "ip": 0, "op": 60001,
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [50, 50]}, "s": {"a": 0, "k": [80, 80]}, "r": {"a": 0, "k": 0}},
                    {"ty": "rc", "p": {"a": 0, "k": [50, 50]}, "s": {"a": 1, "k": [
                        {"t": 0, "s": [10, 10], "h": 1},
                        {"t": 30000, "s": [60, 60]}
                    ]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [0, 0, 1, 1]}, "o": {"a": 0, "k": 100}, "r": 2}
                ]
            }]
        }],
        "layers": [{
            "ty": 0, "ind": 1, "refId": "pre_long_cmp", "ip": 0, "op": 60000, "st": 60000, "sr": -1,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
        }]
    }"#;
    let lrc_bytes = compile_lottie_to_bytes(
        long_rev_cmp_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let lrc_asset = CompiledAsset::decode(&lrc_bytes).unwrap();
    // Root frame 30000 -> local 30000 (hole 60x60 => x in [20..80] empty).
    let lrc_30000 = rasterize_rgba(
        &lrc_asset,
        100,
        100,
        RenderOptions {
            time_secs: Some(30000.0 / 60.0),
            ..Default::default()
        },
    )
    .unwrap();
    // Root frame 30001 -> local 29999 (hole 10x10 => x=30 solid blue).
    let lrc_30001 = rasterize_rgba(
        &lrc_asset,
        100,
        100,
        RenderOptions {
            time_secs: Some(30001.0 / 60.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&lrc_30000, 100, 30, 50)[3],
        0,
        "root frame 30000 must still have 60x60 hole"
    );
    assert_eq!(
        pixel_at(&lrc_30001, 100, 30, 50),
        [0, 0, 255, 255],
        "root frame 30001 must immediately snap to 10x10 hole"
    );

    // Regression R6 #10: stroked ellipse with Trim Path starts at 12 o'clock (CW for d=1, CCW for d=3).
    let ellipse_trim_json = |d: i32| {
        format!(
            r#"{{
                "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 100,
                "layers": [{{
                    "ty": 4, "ind": 1, "ip": 0, "op": 60,
                    "ks": {{"o": {{"a": 0, "k": 100}}, "p": {{"a": 0, "k": [0, 0]}}, "a": {{"a": 0, "k": [0, 0]}}, "s": {{"a": 0, "k": [100, 100]}}, "r": {{"a": 0, "k": 0}}}},
                    "shapes": [
                        {{"ty": "el", "d": {d}, "p": {{"a": 0, "k": [50, 50]}}, "s": {{"a": 0, "k": [60, 60]}}}},
                        {{"ty": "tm", "s": {{"a": 0, "k": 0}}, "e": {{"a": 0, "k": 25}}, "o": {{"a": 0, "k": 0}}}},
                        {{"ty": "st", "c": {{"a": 0, "k": [1, 0, 0, 1]}}, "o": {{"a": 0, "k": 100}}, "w": {{"a": 0, "k": 6}}, "lc": 1, "lj": 1}}
                    ]
                }}]
            }}"#
        )
    };
    let cw_el_bytes = compile_lottie_to_bytes(&ellipse_trim_json(1), LottieOptions::default()).unwrap();
    let cw_el_asset = CompiledAsset::decode(&cw_el_bytes).unwrap();
    let cw_el = rasterize_rgba(&cw_el_asset, 100, 100, RenderOptions::default()).unwrap();
    // CW 0..25% from 12 o'clock covers top-right quadrant (50 + 21, 50 - 21) = (71, 29), NOT top-left (29, 29) or bottom-right (71, 71).
    assert_eq!(
        pixel_at(&cw_el, 100, 71, 29),
        [255, 0, 0, 255],
        "CW ellipse 0..25% must paint top-right quadrant"
    );
    assert_eq!(
        pixel_at(&cw_el, 100, 29, 29)[3],
        0,
        "CW ellipse 0..25% must NOT paint top-left quadrant"
    );
    assert_eq!(
        pixel_at(&cw_el, 100, 71, 71)[3],
        0,
        "CW ellipse 0..25% must NOT paint bottom-right quadrant"
    );

    let ccw_el_bytes = compile_lottie_to_bytes(&ellipse_trim_json(3), LottieOptions::default()).unwrap();
    let ccw_el_asset = CompiledAsset::decode(&ccw_el_bytes).unwrap();
    let ccw_el = rasterize_rgba(&ccw_el_asset, 100, 100, RenderOptions::default()).unwrap();
    // CCW 0..25% from 12 o'clock covers top-left quadrant (29, 29), NOT top-right (71, 29).
    assert_eq!(
        pixel_at(&ccw_el, 100, 29, 29),
        [255, 0, 0, 255],
        "CCW ellipse 0..25% must paint top-left quadrant"
    );
    assert_eq!(
        pixel_at(&ccw_el, 100, 71, 29)[3],
        0,
        "CCW ellipse 0..25% must NOT paint top-right quadrant"
    );
}

#[test]
fn lottie_round7_eased_trimmed_ellipse_short_dual_trim_rect_start_and_frac_op0() {
    // Regression R7 #2: animated ellipse with Trim Path preserves CubicBezier easing on short segment in long comp.
    let eased_el_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 600, "w": 120, "h": 80,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 600,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "el", "d": 1,
                 "p": {"a": 1, "k": [
                     {"t": 0, "s": [20, 40], "o": {"x": [0.5, 0.5], "y": [0, 0]}, "i": {"x": [0.5, 0.5], "y": [0, 0]}},
                     {"t": 10, "s": [100, 40]}
                 ]},
                 "s": {"a": 0, "k": [20, 20]}},
                {"ty": "tm", "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 100}, "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 4}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let ee_bytes = compile_lottie_to_bytes(
        eased_el_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let ee_asset = CompiledAsset::decode(&ee_bytes).unwrap();
    // At frame 5, cubic bezier value is 0.125 -> center x = 30 (stroke at x=20 and x=40), NOT linear x=60 (stroke at x=50/70).
    let ee_f5 = rasterize_rgba(
        &ee_asset,
        120,
        80,
        RenderOptions {
            time_secs: Some(5.0 / 60.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&ee_f5, 120, 30, 30),
        [255, 0, 0, 255],
        "eased trimmed ellipse top at frame 5 must be at x=30"
    );
    assert_eq!(
        pixel_at(&ee_f5, 120, 60, 30)[3],
        0,
        "eased trimmed ellipse must NOT drift to linear x=60"
    );

    // Regression R7 #3: simultaneous animated `s` (50->0) and `e` (50->100) over 4 frames of a 600-frame comp
    // expands smoothly at frame 2 instead of snapping discretely.
    let short_dual_trim_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 600, "w": 100, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 600,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"v": [[0, 20], [100, 20]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]], "c": false}}},
                {"ty": "tm",
                 "s": {"a": 1, "k": [{"t": 0, "s": [50]}, {"t": 4, "s": [0]}]},
                 "e": {"a": 1, "k": [{"t": 0, "s": [50]}, {"t": 4, "s": [100]}]},
                 "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [0, 0, 1, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 6}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let sd_bytes = compile_lottie_to_bytes(
        short_dual_trim_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let sd_asset = CompiledAsset::decode(&sd_bytes).unwrap();
    let sd_f2 = rasterize_rgba(
        &sd_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(2.0 / 60.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&sd_f2, 100, 50, 20),
        [0, 0, 255, 255],
        "frame 2 center [25..75] must be painted"
    );
    assert_eq!(pixel_at(&sd_f2, 100, 10, 20)[3], 0, "frame 2 outside [25..75] must be empty");

    // Regression R7 #4: Lottie rect Trim Path starts at top-right (CW paints right edge first, CCW paints top edge first).
    let rect_trim_json = |d: i32| {
        format!(
            r#"{{
                "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 100,
                "layers": [{{
                    "ty": 4, "ind": 1, "ip": 0, "op": 60,
                    "ks": {{"o": {{"a": 0, "k": 100}}, "p": {{"a": 0, "k": [0, 0]}}, "a": {{"a": 0, "k": [0, 0]}}, "s": {{"a": 0, "k": [100, 100]}}, "r": {{"a": 0, "k": 0}}}},
                    "shapes": [
                        {{"ty": "rc", "d": {d}, "p": {{"a": 0, "k": [50, 50]}}, "s": {{"a": 0, "k": [60, 60]}}, "r": {{"a": 0, "k": 0}}}},
                        {{"ty": "tm", "s": {{"a": 0, "k": 0}}, "e": {{"a": 0, "k": 25}}, "o": {{"a": 0, "k": 0}}}},
                        {{"ty": "st", "c": {{"a": 0, "k": [1, 0, 0, 1]}}, "o": {{"a": 0, "k": 100}}, "w": {{"a": 0, "k": 4}}, "lc": 1, "lj": 1}}
                    ]
                }}]
            }}"#
        )
    };
    let ccw_rc = rasterize_rgba(
        &CompiledAsset::decode(
            &compile_lottie_to_bytes(&rect_trim_json(3), LottieOptions::default()).unwrap(),
        )
        .unwrap(),
        100,
        100,
        RenderOptions::default(),
    )
    .unwrap();
    assert_eq!(
        pixel_at(&ccw_rc, 100, 50, 20),
        [255, 0, 0, 255],
        "CCW rect 0..25% must paint top edge"
    );
    assert_eq!(pixel_at(&ccw_rc, 100, 20, 50)[3], 0, "CCW rect 0..25% must NOT paint left edge");
    let cw_rc = rasterize_rgba(
        &CompiledAsset::decode(
            &compile_lottie_to_bytes(&rect_trim_json(1), LottieOptions::default()).unwrap(),
        )
        .unwrap(),
        100,
        100,
        RenderOptions::default(),
    )
    .unwrap();
    assert_eq!(
        pixel_at(&cw_rc, 100, 80, 50),
        [255, 0, 0, 255],
        "CW rect 0..25% must paint right edge"
    );
    assert_eq!(pixel_at(&cw_rc, 100, 50, 20)[3], 0, "CW rect 0..25% must NOT paint top edge");

    // Regression R7 #7: reversed precomp child with fractional `op = 60.00390625` is strictly visible at root frame 0.
    let frac_op_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 40, "h": 40,
        "assets": [{
            "id": "pre_frac",
            "layers": [{
                "ty": 4, "ind": 1, "ip": 0, "op": 60.00390625,
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [20, 20]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [20, 20]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            }]
        }],
        "layers": [{
            "ty": 0, "ind": 1, "refId": "pre_frac", "ip": 0, "op": 60, "st": 60, "sr": -1,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
        }]
    }"#;
    let fo_bytes = compile_lottie_to_bytes(
        frac_op_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let fo_asset = CompiledAsset::decode(&fo_bytes).unwrap();
    let fo_f0 = rasterize_rgba(
        &fo_asset,
        40,
        40,
        RenderOptions {
            time_secs: Some(0.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&fo_f0, 40, 20, 20),
        [255, 0, 0, 255],
        "root frame 0 (local 60 < 60.00390625) must be visible"
    );
}

#[test]
fn lottie_round8_tiny_vis_interval_clamped_trim_rect_and_bezier_radius_overshoot() {
    // Regression R8 #1: sub-`1e-6` visibility interval (`op=0.00390625` on `op=6000`) is visible
    // at frame 0 and hidden at t=1.0s instead of leaking visible for the whole comp.
    let tiny_vis_json = r##"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 6000, "w": 40, "h": 40,
        "layers": [{
            "ty": 1, "ind": 1, "ip": 0, "op": 0.00390625, "sw": 40, "sh": 40, "sc": "#ff0000",
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
        }]
    }"##;
    let tv_bytes = compile_lottie_to_bytes(
        tiny_vis_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let tv_asset = CompiledAsset::decode(&tv_bytes).unwrap();
    let tv_0 = rasterize_rgba(
        &tv_asset,
        40,
        40,
        RenderOptions {
            time_secs: Some(0.0),
            ..Default::default()
        },
    )
    .unwrap();
    let tv_1 = rasterize_rgba(
        &tv_asset,
        40,
        40,
        RenderOptions {
            time_secs: Some(1.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&tv_0, 40, 20, 20),
        [255, 0, 0, 255],
        "frame 0 inside [0, 0.00390625) must be visible"
    );
    assert_eq!(
        pixel_at(&tv_1, 40, 20, 20)[3],
        0,
        "t=1s after tiny visibility interval must be hidden"
    );

    // Regression R8 #2: CW trimmed rect with `r: 0 -> 80` on 80x80 over frames 0..10 of 600-frame comp
    // hits the exact radius clamp knee `r=40` (full circle) at frame 5, leaving corner (90, 30) empty.
    let clamp_knee_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 600, "w": 100, "h": 100,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 600,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "rc", "d": 1, "p": {"a": 0, "k": [50, 50]}, "s": {"a": 0, "k": [80, 80]},
                 "r": {"a": 1, "k": [{"t": 0, "s": [0]}, {"t": 10, "s": [80]}]}},
                {"ty": "tm", "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 100}, "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 2}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let ck_bytes = compile_lottie_to_bytes(
        clamp_knee_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let ck_asset = CompiledAsset::decode(&ck_bytes).unwrap();
    let ck_f5 = rasterize_rgba(
        &ck_asset,
        100,
        100,
        RenderOptions {
            time_secs: Some(5.0 / 60.0),
            ..Default::default()
        },
    )
    .unwrap();
    // Circle of radius 40 centered at (50, 50) passes through (90, 50) and NOT (90, 30) (which lies on r=20's straight right edge).
    let ck_px = pixel_at(&ck_f5, 100, 90, 50);
    assert!(
        ck_px[0] == 255 && ck_px[1] == 0 && ck_px[2] == 0 && ck_px[3] > 200,
        "frame 5 circle must pass through (90, 50), got {ck_px:?}"
    );
    assert_eq!(
        pixel_at(&ck_f5, 100, 90, 30)[3],
        0,
        "frame 5 must clamp to full r=40 circle, NOT r=20 straight edge at (90, 30)"
    );

    // Regression R8 #3: CubicBezier overshoot (`y=2`) on trimmed rect radius `0 -> 40` must clamp at `40`
    // rather than inverting right edge segments `(90, 75) -> (90, 25)`.
    let overshoot_r_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 100,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 60,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "rc", "d": 1, "p": {"a": 0, "k": [50, 50]}, "s": {"a": 0, "k": [80, 80]},
                 "r": {"a": 1, "k": [
                     {"t": 0, "s": [0], "o": {"x": [0.5], "y": [2.0]}, "i": {"x": [0.5], "y": [2.0]}},
                     {"t": 60, "s": [40]}
                 ]}},
                {"ty": "tm", "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 100}, "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 2}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let ov_bytes = compile_lottie_to_bytes(
        overshoot_r_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let ov_asset = CompiledAsset::decode(&ov_bytes).unwrap();
    let ov_f30 = rasterize_rgba(
        &ov_asset,
        100,
        100,
        RenderOptions {
            time_secs: Some(0.5),
            ..Default::default()
        },
    )
    .unwrap();
    // Clamped r=40 circle passes through (90, 50), and MUST NOT draw an inverted vertical edge through (90, 30) or (90, 70).
    let ov_px = pixel_at(&ov_f30, 100, 90, 50);
    assert!(
        ov_px[0] == 255 && ov_px[1] == 0 && ov_px[2] == 0 && ov_px[3] > 200,
        "frame 30 clamped circle must pass through (90, 50), got {ov_px:?}"
    );
    assert_eq!(
        pixel_at(&ov_f30, 100, 90, 30)[3],
        0,
        "frame 30 must NOT draw inverted overshoot edge at (90, 30)"
    );
    assert_eq!(
        pixel_at(&ov_f30, 100, 90, 70)[3],
        0,
        "frame 30 must NOT draw inverted overshoot edge at (90, 70)"
    );
}

#[test]
fn lottie_round9_overshoot_ellipse_exact_vis_boundary_and_eased_zero_trim() {
    // Regression R9 #1: overshooting Bézier on trimmed ellipse size (`20->60`, y=2) stays strictly
    // positive and preserves exact analytical CubicBezier easing at frame 1 (right edge x=82.8).
    let ov_el_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 600, "w": 100, "h": 100,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 600,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "el", "d": 1, "p": {"a": 0, "k": [50, 50]},
                 "s": {"a": 1, "k": [
                     {"t": 0, "s": [20, 20], "o": {"x": [0, 0], "y": [2, 2]}, "i": {"x": [0, 0], "y": [2, 2]}},
                     {"t": 64, "s": [60, 60]}
                 ]}},
                {"ty": "tm", "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 100}, "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 4}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let oe_bytes = compile_lottie_to_bytes(
        ov_el_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let oe_asset = CompiledAsset::decode(&oe_bytes).unwrap();
    let oe_f1 = rasterize_rgba(
        &oe_asset,
        100,
        100,
        RenderOptions {
            time_secs: Some(1.0 / 60.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&oe_f1, 100, 82, 50),
        [255, 0, 0, 255],
        "frame 1 overshooting ellipse must reach x=82"
    );
    assert_eq!(
        pixel_at(&oe_f1, 100, 64, 50)[3],
        0,
        "frame 1 ellipse must NOT degrade to linear x=64"
    );

    // Regression R9 #2: 1ms-wide visibility intervals `[59.94, 60)` (`[999ms, 1000ms)`) and
    // comp-end `[6000, 6000.06)` (`[100_000ms, 100_001ms)`) on `op=6000.12` (`100_002ms`).
    let exact_end_vis_json = r##"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 6000, "w": 40, "h": 40,
        "layers": [{
            "ty": 1, "ind": 1, "ip": 59.94, "op": 60, "sw": 40, "sh": 40, "sc": "#ff0000",
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
        }]
    }"##;
    let ev_bytes = compile_lottie_to_bytes(
        exact_end_vis_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let ev_asset = CompiledAsset::decode(&ev_bytes).unwrap();
    let ev_in = rasterize_rgba(
        &ev_asset,
        40,
        40,
        RenderOptions {
            time_ms: Some(999),
            ..Default::default()
        },
    )
    .unwrap();
    let ev_out = rasterize_rgba(
        &ev_asset,
        40,
        40,
        RenderOptions {
            time_ms: Some(1000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&ev_in, 40, 20, 20), [255, 0, 0, 255], "999ms must be visible");
    assert_eq!(pixel_at(&ev_out, 40, 20, 20)[3], 0, "exclusive end 1000ms must be hidden");

    let tail_vis_json = r##"{
        "v": "5.7.4", "fr": 1000, "ip": 0, "op": 100002, "w": 40, "h": 40,
        "layers": [{
            "ty": 1, "ind": 1, "ip": 100000, "op": 100001, "sw": 40, "sh": 40, "sc": "#ff0000",
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
        }]
    }"##;
    let tail_bytes = compile_lottie_to_bytes(
        tail_vis_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let tail_asset = CompiledAsset::decode(&tail_bytes).unwrap();
    let tail_on = rasterize_rgba(
        &tail_asset,
        40,
        40,
        RenderOptions {
            time_ms: Some(100_000),
            ..Default::default()
        },
    )
    .unwrap();
    let tail_off = rasterize_rgba(
        &tail_asset,
        40,
        40,
        RenderOptions {
            time_ms: Some(100_001),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&tail_on, 40, 20, 20),
        [255, 0, 0, 255],
        "tail frame 6000 (100000ms) must be visible"
    );
    assert_eq!(
        pixel_at(&tail_off, 40, 20, 20)[3],
        0,
        "past tail window (100001ms) must be hidden"
    );

    // Regression R9 #3: nonlinear ease-in trim leaving zero-span with o=180 must keep dashoffset
    // at -50 (starting at x=50) on frame 1 instead of interpolating sentinel +1.0 to x=25.
    let ease_zero_trim_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 60,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"v": [[0, 20], [100, 20]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]], "c": false}}},
                {"ty": "tm",
                 "s": {"a": 0, "k": 0},
                 "e": {"a": 1, "k": [
                     {"t": 0, "s": [0], "o": {"x": [0.33333333], "y": [0]}, "i": {"x": [0.66666667], "y": [1]}},
                     {"t": 16, "s": [100]}
                 ]},
                 "o": {"a": 0, "k": 180}},
                {"ty": "st", "c": {"a": 0, "k": [0, 0, 1, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 6}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let ez_bytes = compile_lottie_to_bytes(
        ease_zero_trim_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let ez_asset = CompiledAsset::decode(&ez_bytes).unwrap();
    let ez_f1 = rasterize_rgba(
        &ez_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(1.0 / 60.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&ez_f1, 100, 50, 20),
        [0, 0, 255, 255],
        "frame 1 eased zero-span trim with o=180 must paint x=50"
    );
    assert_eq!(
        pixel_at(&ez_f1, 100, 25, 20)[3],
        0,
        "frame 1 must NOT interpolate sentinel offset to x=25"
    );
}

#[test]
fn lottie_round10_frac_rev_vis_synced_partial_ellipse_trim_and_stable_bezier_extrema() {
    // Regression R10 #1: fractional reversed precomp (`sr = -0.875`, child `[7, 31)`) maps to
    // root `(32.875, 53.875]` -> frame 33 must be visible and frame 54 must be hidden.
    let frac_rev_vis_json = r##"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 40, "h": 40,
        "assets": [{
            "id": "pc",
            "layers": [{
                "ty": 1, "ind": 1, "ip": 7, "op": 31, "sw": 40, "sh": 40, "sc": "#ff0000",
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
            }]
        }],
        "layers": [{
            "ty": 0, "ind": 1, "refId": "pc", "ip": 0, "op": 60, "st": 60, "sr": -0.875,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
        }]
    }"##;
    let frv_bytes = compile_lottie_to_bytes(
        frac_rev_vis_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let frv_asset = CompiledAsset::decode(&frv_bytes).unwrap();
    let frv_32 = rasterize_rgba(
        &frv_asset,
        40,
        40,
        RenderOptions {
            time_secs: Some(32.0 / 60.0),
            ..Default::default()
        },
    )
    .unwrap();
    let frv_33 = rasterize_rgba(
        &frv_asset,
        40,
        40,
        RenderOptions {
            time_secs: Some(33.0 / 60.0),
            ..Default::default()
        },
    )
    .unwrap();
    let frv_53 = rasterize_rgba(
        &frv_asset,
        40,
        40,
        RenderOptions {
            time_secs: Some(53.0 / 60.0),
            ..Default::default()
        },
    )
    .unwrap();
    let frv_54 = rasterize_rgba(
        &frv_asset,
        40,
        40,
        RenderOptions {
            time_secs: Some(54.0 / 60.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&frv_32, 40, 20, 20)[3], 0, "frame 32 (< 32.875) must be hidden");
    assert_eq!(
        pixel_at(&frv_33, 40, 20, 20),
        [255, 0, 0, 255],
        "frame 33 (> 32.875) must be visible"
    );
    assert_eq!(
        pixel_at(&frv_53, 40, 20, 20),
        [255, 0, 0, 255],
        "frame 53 (<= 53.875) must be visible"
    );
    assert_eq!(pixel_at(&frv_54, 40, 20, 20)[3], 0, "frame 54 (> 53.875) must be hidden");

    // Regression R10 #2: partial 0..50% trimmed overshooting ellipse keeps dash length synchronized
    // with analytical PathMorph at frame 1 (right semicircle painted through (82, 50), left empty).
    let partial_ov_el_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 600, "w": 100, "h": 100,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 600,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "el", "d": 1, "p": {"a": 0, "k": [50, 50]},
                 "s": {"a": 1, "k": [
                     {"t": 0, "s": [20, 20], "o": {"x": [0, 0], "y": [2, 2]}, "i": {"x": [0, 0], "y": [2, 2]}},
                     {"t": 64, "s": [60, 60]}
                 ]}},
                {"ty": "tm", "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 50}, "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 4}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let po_bytes = compile_lottie_to_bytes(
        partial_ov_el_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let po_asset = CompiledAsset::decode(&po_bytes).unwrap();
    let po_f1 = rasterize_rgba(
        &po_asset,
        100,
        100,
        RenderOptions {
            time_secs: Some(1.0 / 60.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&po_f1, 100, 82, 50),
        [255, 0, 0, 255],
        "frame 1 50% trimmed ellipse right edge (82, 50) must be painted"
    );
    assert_eq!(
        pixel_at(&po_f1, 100, 18, 50)[3],
        0,
        "frame 1 50% trimmed ellipse left edge (18, 50) must be empty"
    );

    // Regression R10 #3: near-quadratic CubicBezier overshoot (`a ~ 5e-7`) detects exact peak > 300
    // using f64 Citardauq root formula and clamps rect radius cleanly without inverted right edge.
    let cancel_ov_json = r#"{
        "v": "5.7.4", "fr": 64, "ip": 0, "op": 64, "w": 640, "h": 640,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 64,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "rc", "d": 1, "p": {"a": 0, "k": [320, 320]}, "s": {"a": 0, "k": [600, 600]},
                 "r": {"a": 1, "k": [
                     {"t": 0, "s": [0], "o": {"x": [0.33333333], "y": [1.6666665]}, "i": {"x": [0.66666667], "y": [1.99999964]}},
                     {"t": 64, "s": [200]}
                 ]}},
                {"ty": "tm", "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 100}, "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 4}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let co_bytes = compile_lottie_to_bytes(
        cancel_ov_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let co_asset = CompiledAsset::decode(&co_bytes).unwrap();
    let co_f40 = rasterize_rgba(
        &co_asset,
        640,
        640,
        RenderOptions {
            time_secs: Some(0.625),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&co_f40, 640, 620, 320),
        [255, 0, 0, 255],
        "frame 40 clamped circle must pass through (620, 320)"
    );
    let co_svg = vecanim::emit_svg(
        &co_asset,
        RenderOptions {
            time_secs: Some(0.625),
            ..Default::default()
        },
    );
    assert!(
        co_svg.contains("M620 320 L620 320") || co_svg.contains("M620 320L620 320"),
        "frame 40 right edge must clamp to zero length at (620, 320), got svg: {co_svg}"
    );
}

#[test]
fn lottie_round11_looped_rev_vis_pos_anim_trim_small_span_zero_dash_and_aspect_ratio() {
    // Regression R11 #1: looping reversed precomp (`(0.5, 0.75]`) preserves exact boundaries on
    // loop 0 AND loop 4 (`t=4.5` hidden, `t=4.75` visible) without ULP collapse.
    let loop_rev_vis_json = r##"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 40, "h": 40,
        "assets": [{
            "id": "pc_loop",
            "layers": [{
                "ty": 1, "ind": 1, "ip": 15, "op": 30, "sw": 40, "sh": 40, "sc": "#ff0000",
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
            }]
        }],
        "layers": [{
            "ty": 0, "ind": 1, "refId": "pc_loop", "ip": 0, "op": 60, "st": 60, "sr": -1,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
        }]
    }"##;
    let lrv_bytes = compile_lottie_to_bytes(
        loop_rev_vis_json,
        LottieOptions {
            loops: true,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let lrv_asset = CompiledAsset::decode(&lrv_bytes).unwrap();
    for base in [0.0f32, 4.0f32] {
        let at_in = rasterize_rgba(
            &lrv_asset,
            40,
            40,
            RenderOptions {
                time_secs: Some(base + 0.5),
                ..Default::default()
            },
        )
        .unwrap();
        let at_out = rasterize_rgba(
            &lrv_asset,
            40,
            40,
            RenderOptions {
                time_secs: Some(base + 0.75),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            pixel_at(&at_in, 40, 20, 20)[3],
            0,
            "at t={} (local op=30) must be hidden",
            base + 0.5
        );
        assert_eq!(
            pixel_at(&at_out, 40, 20, 20),
            [255, 0, 0, 255],
            "at t={} (local ip=15) must be visible",
            base + 0.75
        );
    }

    // Regression R11 #2: position-only eased ellipse keeps exact CubicBezier easing even with animated Trim Path.
    let pos_trim_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 600, "w": 100, "h": 100,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 600,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "el", "d": 1, "s": {"a": 0, "k": [20, 20]},
                 "p": {"a": 1, "k": [
                     {"t": 0, "s": [20, 50], "o": {"x": [0, 0], "y": [1, 1]}, "i": {"x": [0, 0], "y": [1, 1]}},
                     {"t": 64, "s": [60, 50]}
                 ]}},
                {"ty": "tm", "s": {"a": 0, "k": 0}, "e": {"a": 1, "k": [{"t": 0, "s": [50]}, {"t": 64, "s": [60]}]}, "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 4}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let pt_bytes = compile_lottie_to_bytes(
        pos_trim_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let pt_asset = CompiledAsset::decode(&pt_bytes).unwrap();
    let pt_f1 = rasterize_rgba(
        &pt_asset,
        100,
        100,
        RenderOptions {
            time_secs: Some(1.0 / 60.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&pt_f1, 100, 53, 50),
        [255, 0, 0, 255],
        "frame 1 eased position ellipse right edge must be at x=53"
    );
    assert_eq!(
        pixel_at(&pt_f1, 100, 34, 50)[3],
        0,
        "frame 1 ellipse must NOT drift to linear x=34"
    );

    // Regression R11 #3: static 1% trim on rect growing from tiny `[0.001, 0.001]` to `[10, 10]`
    // must NOT interpolate zero-span sentinel offset=+1.0 into frame 30.
    let tiny_pct_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 20, "h": 20,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 60,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "rc", "d": 1, "p": {"a": 0, "k": [10, 10]}, "r": {"a": 0, "k": 0},
                 "s": {"a": 1, "k": [{"t": 0, "s": [0.001, 0.001]}, {"t": 60, "s": [10, 10]}]}},
                {"ty": "tm", "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 1}, "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 0.4}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let tp_bytes = compile_lottie_to_bytes(
        tiny_pct_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let tp_asset = CompiledAsset::decode(&tp_bytes).unwrap();
    let tp_f30 = rasterize_rgba(
        &tp_asset,
        200,
        200,
        RenderOptions {
            time_secs: Some(0.5),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        tp_f30.as_chunks::<4>().0.iter().any(|p| p[0] > 0 && p[3] > 0),
        "frame 30 1% trim must remain visible"
    );

    // Regression R11 #4: static zero-span trim on round-capped stroke with animated stroke dashoffset
    // must NOT leak a stray round dot when dashoffset crosses 0.
    let zero_dash_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 100,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 60,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "el", "d": 1, "p": {"a": 0, "k": [50, 50]},
                 "s": {"a": 1, "k": [{"t": 0, "s": [20, 20]}, {"t": 60, "s": [40, 40]}]}},
                {"ty": "tm", "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 0}, "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 6}, "lc": 2, "lj": 1,
                 "d": [
                     {"n": "d", "v": {"a": 0, "k": 4}},
                     {"n": "g", "v": {"a": 0, "k": 4}},
                     {"n": "o", "v": {"a": 1, "k": [{"t": 0, "s": [-5]}, {"t": 60, "s": [5]}]}}
                 ]}
            ]
        }]
    }"#;
    let zd_bytes = compile_lottie_to_bytes(
        zero_dash_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let zd_asset = CompiledAsset::decode(&zd_bytes).unwrap();
    let zd_f30 = rasterize_rgba(
        &zd_asset,
        100,
        100,
        RenderOptions {
            time_secs: Some(0.5),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        zd_f30.as_chunks::<4>().0.iter().all(|p| p[3] == 0),
        "zero-span trim must stay completely invisible even with animated stroke dashoffset"
    );

    // Regression R11 #5: non-uniform ellipse scaling preceded by huge first keyframe `[1e6, 1e6]`
    // must NOT be misclassified as uniform ratio (frame 45 is circle r=27.5, 50% trim covers right semicircle only).
    let huge_nonuniform_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 100,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 30, "op": 60,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "el", "d": 1, "p": {"a": 0, "k": [50, 50]},
                 "s": {"a": 1, "k": [
                     {"t": 0, "s": [1000000, 1000000]},
                     {"t": 30, "s": [100, 10]},
                     {"t": 60, "s": [10, 100]}
                 ]}},
                {"ty": "tm", "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 50}, "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 4}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let hn_bytes = compile_lottie_to_bytes(
        huge_nonuniform_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let hn_asset = CompiledAsset::decode(&hn_bytes).unwrap();
    let hn_f45 = rasterize_rgba(
        &hn_asset,
        100,
        100,
        RenderOptions {
            time_secs: Some(0.75),
            ..Default::default()
        },
    )
    .unwrap();
    // Circle r=27.5 centered at (50, 50): right side (77, 50) painted, bottom-left (38, 75) MUST be empty!
    assert_eq!(
        pixel_at(&hn_f45, 100, 77, 50),
        [255, 0, 0, 255],
        "frame 45 right semicircle must be painted"
    );
    assert_eq!(
        pixel_at(&hn_f45, 100, 38, 75)[3],
        0,
        "frame 45 50% trim must NOT spill into bottom-left arc"
    );
}

#[test]
fn lottie_round12_exact_rev_vis_overshoot_trim_small_partial_len_large_zero_and_tiny_loop_rev() {
    // Regression R12 #1: long-comp reversed precomp with `op = 30.06` (`t_in = 499ms`) stays
    // hidden at `499ms` and visible at root frame 30 (`500ms`, 1ms past open start on 60s comp).
    let long_rev_exact_json = r##"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 3600, "w": 40, "h": 40,
        "assets": [{
            "id": "pc_exact",
            "layers": [{
                "ty": 1, "ind": 1, "ip": 15, "op": 30.06, "sw": 40, "sh": 40, "sc": "#ff0000",
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
            }]
        }],
        "layers": [{
            "ty": 0, "ind": 1, "refId": "pc_exact", "ip": 0, "op": 60, "st": 60, "sr": -1,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
        }]
    }"##;
    let lre_bytes = compile_lottie_to_bytes(
        long_rev_exact_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let lre_asset = CompiledAsset::decode(&lre_bytes).unwrap();
    let lre_499 = rasterize_rgba(
        &lre_asset,
        40,
        40,
        RenderOptions {
            time_ms: Some(499),
            ..Default::default()
        },
    )
    .unwrap();
    let lre_05 = rasterize_rgba(
        &lre_asset,
        40,
        40,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&lre_499, 40, 20, 20)[3], 0, "499ms (open start) must be hidden");
    assert_eq!(
        pixel_at(&lre_05, 40, 20, 20),
        [255, 0, 0, 255],
        "500ms (frame 30) must be visible"
    );

    // Regression R12 #2: position-only ellipse + overshooting Trim Path (`s: 20->40, y=2`, `e=50`)
    // must NOT produce negative dash (which painted the entire ellipse solid); at t=0.5s only [50..52.5%] paints.
    let ov_trim_pos_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 100,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 60,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "el", "d": 1, "s": {"a": 0, "k": [40, 40]},
                 "p": {"a": 1, "k": [{"t": 0, "s": [40, 50]}, {"t": 60, "s": [60, 50]}]}},
                {"ty": "tm",
                 "s": {"a": 1, "k": [
                     {"t": 0, "s": [20], "o": {"x": [0.5], "y": [2.0]}, "i": {"x": [0.5], "y": [2.0]}},
                     {"t": 60, "s": [40]}
                 ]},
                 "e": {"a": 0, "k": 50},
                 "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 4}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let otp_bytes = compile_lottie_to_bytes(
        ov_trim_pos_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let otp_asset = CompiledAsset::decode(&otp_bytes).unwrap();
    let otp_mid = rasterize_rgba(
        &otp_asset,
        100,
        100,
        RenderOptions {
            time_secs: Some(0.5),
            ..Default::default()
        },
    )
    .unwrap();
    // Center is (50, 50), radius 20; 50%..52.5% is just past 6 o'clock (50, 70), so top (50, 30) and right (70, 50) MUST be empty!
    assert_eq!(
        pixel_at(&otp_mid, 100, 50, 30)[3],
        0,
        "top of ellipse must NOT be painted solid"
    );
    assert_eq!(
        pixel_at(&otp_mid, 100, 70, 50)[3],
        0,
        "right of ellipse must NOT be painted solid"
    );

    // Regression R12 #3: static 5% trim on eased ellipse starting at `[0.001, 0.001]` (span = 0.000157 > 1e-4)
    // keeps exact analytical CubicBezier PathMorph at frame 1 (top Y ≈ 45.3, NOT linear 73.4).
    let small_start_el_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 600, "w": 160, "h": 160,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 600,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "el", "d": 1, "p": {"a": 0, "k": [80, 80]},
                 "s": {"a": 1, "k": [
                     {"t": 0, "s": [0.001, 0.001], "o": {"x": [0, 0], "y": [1, 1]}, "i": {"x": [0, 0], "y": [1, 1]}},
                     {"t": 64, "s": [120, 120]}
                 ]}},
                {"ty": "tm", "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 5}, "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 4}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let sse_bytes = compile_lottie_to_bytes(
        small_start_el_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let sse_asset = CompiledAsset::decode(&sse_bytes).unwrap();
    let sse_f1 = rasterize_rgba(
        &sse_asset,
        160,
        160,
        RenderOptions {
            time_secs: Some(1.0 / 60.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&sse_f1, 160, 82, 45),
        [255, 0, 0, 255],
        "frame 1 eased ellipse top arc must be at y=45"
    );
    assert_eq!(
        pixel_at(&sse_f1, 160, 80, 73)[3],
        0,
        "frame 1 ellipse must NOT degrade to linear y=73"
    );

    // Regression R12 #4: large `800x800` position-animated ellipse with static zero-span trim and round caps
    // must stay completely transparent with no stray end dot.
    let large_zero_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 1000, "h": 1000,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 60,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "el", "d": 1, "s": {"a": 0, "k": [800, 800]},
                 "p": {"a": 1, "k": [{"t": 0, "s": [500, 500]}, {"t": 60, "s": [510, 500]}]}},
                {"ty": "tm", "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 0}, "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 8}, "lc": 2, "lj": 1}
            ]
        }]
    }"#;
    let lz_bytes = compile_lottie_to_bytes(
        large_zero_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let lz_asset = CompiledAsset::decode(&lz_bytes).unwrap();
    let lz_0 = rasterize_rgba(
        &lz_asset,
        200,
        200,
        RenderOptions {
            time_secs: Some(0.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        lz_0.as_chunks::<4>().0.iter().all(|p| p[3] == 0),
        "large zero-span trimmed ellipse must be completely transparent"
    );

    // Regression R12 #5: 1ms reversed visibility interval `[30, 30.06)` (`(499ms, 500ms]`) on looped
    // comp stays hidden at `499ms`/`501ms` and visible at inclusive end `500ms` AND `1500ms` (2nd loop).
    let tiny_loop_rev_json = r##"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 40, "h": 40,
        "assets": [{
            "id": "pc_tiny_loop",
            "layers": [{
                "ty": 1, "ind": 1, "ip": 30, "op": 30.06, "sw": 40, "sh": 40, "sc": "#ff0000",
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
            }]
        }],
        "layers": [{
            "ty": 0, "ind": 1, "refId": "pc_tiny_loop", "ip": 0, "op": 60, "st": 60, "sr": -1,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
        }]
    }"##;
    let tlr_bytes = compile_lottie_to_bytes(
        tiny_loop_rev_json,
        LottieOptions {
            loops: true,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let tlr_asset = CompiledAsset::decode(&tlr_bytes).unwrap();
    let tlr_499 = rasterize_rgba(
        &tlr_asset,
        40,
        40,
        RenderOptions {
            time_ms: Some(499),
            ..Default::default()
        },
    )
    .unwrap();
    let tlr_05 = rasterize_rgba(
        &tlr_asset,
        40,
        40,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    let tlr_501 = rasterize_rgba(
        &tlr_asset,
        40,
        40,
        RenderOptions {
            time_ms: Some(501),
            ..Default::default()
        },
    )
    .unwrap();
    let tlr_15 = rasterize_rgba(
        &tlr_asset,
        40,
        40,
        RenderOptions {
            time_ms: Some(1500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&tlr_499, 40, 20, 20)[3], 0, "499ms open start must be hidden");
    assert_eq!(
        pixel_at(&tlr_05, 40, 20, 20),
        [255, 0, 0, 255],
        "500ms inclusive end must be visible"
    );
    assert_eq!(pixel_at(&tlr_501, 40, 20, 20)[3], 0, "501ms past end must be hidden");
    assert_eq!(
        pixel_at(&tlr_15, 40, 20, 20),
        [255, 0, 0, 255],
        "1500ms (2nd loop) inclusive end must be visible"
    );
}

#[test]
fn lottie_round13_rev_frame_boundary_tiny_op_per_seg_trim_and_long_static_trim() {
    // Regression R13 #1: reversed precomp (`op=80, st=80, sr=-1, child [64, 72)`) must stay visible
    // at inclusive integer frame 16 (`16.0_f32 / 60.0`) and stay hidden at exclusive frame 8 (`8.0_f32 / 60.0`),
    // in both alloc and zero-alloc streaming (verifying VA01 `open_start_closed_end` round-trip).
    let rev_80_json = r##"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 80, "w": 40, "h": 40,
        "assets": [{
            "id": "pc_80",
            "layers": [{
                "ty": 1, "ind": 1, "ip": 64, "op": 72, "sw": 40, "sh": 40, "sc": "#ff0000",
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
            }]
        }],
        "layers": [{
            "ty": 0, "ind": 1, "refId": "pc_80", "ip": 0, "op": 80, "st": 80, "sr": -1,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
        }]
    }"##;
    let r80_bytes = compile_lottie_to_bytes(
        rev_80_json,
        LottieOptions {
            loops: true,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let r80_asset = CompiledAsset::decode(&r80_bytes).unwrap();
    let t_f8 = 8.0_f32 / 60.0;
    let t_f16 = 16.0_f32 / 60.0;
    let t_f17 = 17.0_f32 / 60.0;
    let r80_f8 = rasterize_rgba(
        &r80_asset,
        40,
        40,
        RenderOptions {
            time_secs: Some(t_f8),
            ..Default::default()
        },
    )
    .unwrap();
    let r80_f16 = rasterize_rgba(
        &r80_asset,
        40,
        40,
        RenderOptions {
            time_secs: Some(t_f16),
            ..Default::default()
        },
    )
    .unwrap();
    let r80_f17 = rasterize_rgba(
        &r80_asset,
        40,
        40,
        RenderOptions {
            time_secs: Some(t_f17),
            ..Default::default()
        },
    )
    .unwrap();
    let r80_loop1_f16 = rasterize_rgba(
        &r80_asset,
        40,
        40,
        RenderOptions {
            time_secs: Some(96.0_f32 / 60.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&r80_f8, 40, 20, 20)[3], 0, "frame 8 (exclusive op=72) must be hidden");
    assert_eq!(
        pixel_at(&r80_f16, 40, 20, 20),
        [255, 0, 0, 255],
        "frame 16 (inclusive ip=64) must be visible"
    );
    assert_eq!(pixel_at(&r80_f17, 40, 20, 20)[3], 0, "frame 17 must be hidden");
    assert_eq!(
        pixel_at(&r80_loop1_f16, 40, 20, 20),
        [255, 0, 0, 255],
        "loop 1 frame 16 must be visible"
    );
    let mut r80_stream = [0u8; 40 * 40 * 4];
    let mut r80_cells = [CellNode::default(); 256];
    let mut r80_ov = [NodeOverride::default(); 8];
    {
        let mut s = Rgba8888Surface::new(40, 40, &mut r80_stream).unwrap();
        render_stream(
            &AssetRef::parse(&r80_bytes).unwrap(),
            RenderOptions {
                time_secs: Some(t_f16),
                ..Default::default()
            },
            &mut s,
            &mut r80_cells,
            &mut r80_ov,
            None,
        )
        .unwrap();
        s.unpremultiply_in_place();
    }
    assert_eq!(r80_f16, r80_stream, "reversed frame 16 stream must match alloc");

    // Regression R13 #2: tiny reversed child `[29.999969482421875, 30)` on `op=3600` must remain hidden
    // at exclusive `op = 30` (`t = 0.5`).
    let rev_tiny_op_json = r##"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 3600, "w": 40, "h": 40,
        "assets": [{
            "id": "pc_tiny_op",
            "layers": [{
                "ty": 1, "ind": 1, "ip": 29.999969482421875, "op": 30, "sw": 40, "sh": 40, "sc": "#ff0000",
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
            }]
        }],
        "layers": [{
            "ty": 0, "ind": 1, "refId": "pc_tiny_op", "ip": 0, "op": 60, "st": 60, "sr": -1,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
        }]
    }"##;
    let rto_bytes = compile_lottie_to_bytes(
        rev_tiny_op_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let rto_asset = CompiledAsset::decode(&rto_bytes).unwrap();
    let rto_05 = rasterize_rgba(
        &rto_asset,
        40,
        40,
        RenderOptions {
            time_secs: Some(0.5),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&rto_05, 40, 20, 20)[3], 0, "t=0.5 (exclusive op=30) must be hidden");

    // Regression R13 #3: overshoot on segment 1 (`t=64..128`) must NOT degrade segment 0 (`t=0..64`,
    // `cubic(0,1,0,1)`) to coarse linear substeps; at frame 1, `s` ≈ 23.125 so `(15, 20)` is unpainted
    // and `(30, 20)` is painted red.
    let per_seg_trim_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 600, "w": 100, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 600,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 20], [100, 20]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}},
                {"ty": "tm",
                 "s": {"a": 1, "k": [
                     {"t": 0, "s": [0], "o": {"x": [0], "y": [1]}, "i": {"x": [0], "y": [1]}},
                     {"t": 64, "s": [40], "o": {"x": [0.5], "y": [2.0]}, "i": {"x": [0.5], "y": [2.0]}},
                     {"t": 128, "s": [48]}
                 ]},
                 "e": {"a": 0, "k": 50},
                 "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 6}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let pst_bytes = compile_lottie_to_bytes(
        per_seg_trim_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let pst_asset = CompiledAsset::decode(&pst_bytes).unwrap();
    let pst_f1 = rasterize_rgba(
        &pst_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(1.0 / 60.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&pst_f1, 100, 15, 20)[3],
        0,
        "seg 0 cubic(0,1,0,1) at frame 1 must start at x≈23.1, not x≈4.4"
    );
    assert_eq!(
        pixel_at(&pst_f1, 100, 30, 20),
        [255, 0, 0, 255],
        "seg 0 at frame 1 must paint x=30"
    );

    // Regression R13 #5: static Trim Path `s=0.0045, e=0.0054` on a 999,999-unit line has span ≈ 9.0
    // user units across x=[45..54] and must NOT be deleted as zero-span.
    let long_static_trim_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 60,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 20], [999999, 20]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}},
                {"ty": "tm", "s": {"a": 0, "k": 0.0045}, "e": {"a": 0, "k": 0.0054}, "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 6}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let lst_bytes = compile_lottie_to_bytes(
        long_static_trim_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let lst_asset = CompiledAsset::decode(&lst_bytes).unwrap();
    let lst_0 = rasterize_rgba(
        &lst_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(0.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&lst_0, 100, 50, 20),
        [255, 0, 0, 255],
        "9-unit trimmed stroke on long line must render at x=50"
    );
    assert_eq!(
        pixel_at(&lst_0, 100, 20, 20)[3],
        0,
        "x=20 outside [45..54] must remain transparent"
    );
}

#[test]
fn lottie_round14_overshoot_zero_root_budget_rev_frame0_fill_trim_and_m2_individually() {
    // Regression R14 #2: CubicBezier overshoot (`0 -> 40` with `cubic(0.25, 1.5, 0.25, 1.5)`, `e=50`)
    // crosses `50` at exact frame 20 (`fr=32` -> `t = 625ms`, `B_x(0.5)=0.3125, B_y(0.5)=1.25 -> s=50`)
    // and must be completely transparent there.
    let ov_zero_root_json = r#"{
        "v": "5.7.4", "fr": 32, "ip": 0, "op": 80, "w": 100, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 80,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 20], [100, 20]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}},
                {"ty": "tm",
                 "s": {"a": 1, "k": [
                     {"t": 0, "s": [0], "o": {"x": [0.25], "y": [1.5]}, "i": {"x": [0.25], "y": [1.5]}},
                     {"t": 64, "s": [40]}
                 ]},
                 "e": {"a": 0, "k": 50},
                 "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 6}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let ozr_bytes = compile_lottie_to_bytes(
        ov_zero_root_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let ozr_asset = CompiledAsset::decode(&ozr_bytes).unwrap();
    let ozr_f20 = rasterize_rgba(
        &ozr_asset,
        100,
        40,
        RenderOptions {
            time_ms: Some(625),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&ozr_f20, 100, 49, 20)[3],
        0,
        "overshoot zero-span root at frame 20 must be transparent"
    );
    assert_eq!(
        pixel_at(&ozr_f20, 100, 50, 20)[3],
        0,
        "overshoot zero-span root at frame 20 must be transparent"
    );

    // Regression R14 #3: 8 nonlinear split segments must not exhaust subdivision budget and linearize
    // the 8th overshooting segment (`t=448..512`, midpoint `frame 480` has `s=53` -> paints `[50..53]`).
    let eight_seg_json = r#"{
        "v": "5.7.4", "fr": 64, "ip": 0, "op": 576, "w": 100, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 576,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 20], [100, 20]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}},
                {"ty": "tm",
                 "s": {"a": 1, "k": [
                     {"t": 0,   "s": [60], "o": {"x": [0.5], "y": [0.0]}, "i": {"x": [0.5], "y": [1.0]}},
                     {"t": 64,  "s": [40], "o": {"x": [0.5], "y": [0.0]}, "i": {"x": [0.5], "y": [1.0]}},
                     {"t": 128, "s": [60], "o": {"x": [0.5], "y": [0.0]}, "i": {"x": [0.5], "y": [1.0]}},
                     {"t": 192, "s": [40], "o": {"x": [0.5], "y": [0.0]}, "i": {"x": [0.5], "y": [1.0]}},
                     {"t": 256, "s": [60], "o": {"x": [0.5], "y": [0.0]}, "i": {"x": [0.5], "y": [1.0]}},
                     {"t": 320, "s": [40], "o": {"x": [0.5], "y": [0.0]}, "i": {"x": [0.5], "y": [1.0]}},
                     {"t": 384, "s": [60], "o": {"x": [0.5], "y": [0.0]}, "i": {"x": [0.5], "y": [1.0]}},
                     {"t": 448, "s": [40], "o": {"x": [0.5], "y": [2.0]}, "i": {"x": [0.5], "y": [2.0]}},
                     {"t": 512, "s": [48]}
                 ]},
                 "e": {"a": 0, "k": 50},
                 "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 6}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let es_bytes = compile_lottie_to_bytes(
        eight_seg_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let es_asset = CompiledAsset::decode(&es_bytes).unwrap();
    let es_f480 = rasterize_rgba(
        &es_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(480.0 / 64.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&es_f480, 100, 51, 20),
        [255, 0, 0, 255],
        "8th segment overshoot at frame 480 must paint x=51"
    );
    assert_eq!(
        pixel_at(&es_f480, 100, 46, 20)[3],
        0,
        "8th segment overshoot must NOT linearize to x=46"
    );

    // Regression R14 #5: reversed precomp (`st=30, sr=-1`, child `[30, 40)`) ends exactly at root
    // frame 0 (`(-10/60, 0]`) and must be visible at `t=0` and hidden at `t=1/60`.
    let rev_end0_json = r##"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 20, "h": 20,
        "assets": [{
            "id": "pc",
            "layers": [{
                "ty": 1, "ind": 1, "ip": 30, "op": 40, "sw": 20, "sh": 20, "sc": "#ff0000",
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
            }]
        }],
        "layers": [{
            "ty": 0, "ind": 1, "refId": "pc", "ip": 0, "op": 60, "st": 30, "sr": -1,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
        }]
    }"##;
    let re0_bytes = compile_lottie_to_bytes(
        rev_end0_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let re0_asset = CompiledAsset::decode(&re0_bytes).unwrap();
    let re0_t0 = rasterize_rgba(
        &re0_asset,
        20,
        20,
        RenderOptions {
            time_secs: Some(0.0),
            ..Default::default()
        },
    )
    .unwrap();
    let re0_f1 = rasterize_rgba(
        &re0_asset,
        20,
        20,
        RenderOptions {
            time_secs: Some(1.0 / 60.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&re0_t0, 20, 10, 10),
        [255, 0, 0, 255],
        "reversed layer ending at t=0 must be visible at frame 0"
    );
    assert_eq!(
        pixel_at(&re0_f1, 20, 10, 10)[3],
        0,
        "reversed layer ending at t=0 must hide at frame 1"
    );

    // Regression R14 #6: zero-length Trim Path on a filled rectangle must produce no fill pixels.
    let zero_fill_trim_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 40, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 60,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "rc", "p": {"a": 0, "k": [20, 20]}, "s": {"a": 0, "k": [20, 20]}, "r": {"a": 0, "k": 0}},
                {"ty": "tm", "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 0}, "o": {"a": 0, "k": 0}, "m": 1},
                {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
            ]
        }]
    }"#;
    let zft_bytes = compile_lottie_to_bytes(
        zero_fill_trim_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let zft_asset = CompiledAsset::decode(&zft_bytes).unwrap();
    let zft_0 = rasterize_rgba(
        &zft_asset,
        40,
        40,
        RenderOptions {
            time_secs: Some(0.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&zft_0, 40, 20, 20)[3],
        0,
        "zero-length trim path on fill must render transparent"
    );

    // Regression R14 #7: Trim Path `m=2` (Individually) allocates 50% across cumulative length of
    // two 100-unit lines -> first line is 100% painted (x=75,y=10 red), second line is 0% (empty).
    let m2_trim_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 60,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 10], [100, 10]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}},
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 30], [100, 30]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}},
                {"ty": "tm", "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 50}, "o": {"a": 0, "k": 0}, "m": 2},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 4}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let m2_bytes = compile_lottie_to_bytes(
        m2_trim_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let m2_asset = CompiledAsset::decode(&m2_bytes).unwrap();
    let m2_0 = rasterize_rgba(
        &m2_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(0.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&m2_0, 100, 75, 10),
        [255, 0, 0, 255],
        "m=2 50% trim must paint entire first line including x=75"
    );
    assert_eq!(pixel_at(&m2_0, 100, 25, 30)[3], 0, "m=2 50% trim must leave second line empty");
    assert_eq!(pixel_at(&m2_0, 100, 75, 30)[3], 0, "m=2 50% trim must leave second line empty");
}

#[test]
fn lottie_round15_reparam_trim_m2_scope_crossings_and_fill_wrap_rotation() {
    // Regression R15 #3: double-crossing overshoot peak (`s: 0->40`, `cubic(0,4,0,-1)`, `e=56`)
    // must keep interior peak knot and reparameterized Bezier so frame 1 paints `[56..62.5]` at `(60,20)`.
    let double_peak_json = r#"{
        "v": "5.7.4", "fr": 64, "ip": 0, "op": 80, "w": 100, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 80,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 20], [100, 20]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}},
                {"ty": "tm",
                 "s": {"a": 1, "k": [
                     {"t": 0, "s": [0], "o": {"x": [0], "y": [4]}, "i": {"x": [0], "y": [-1]}},
                     {"t": 64, "s": [40]}
                 ]},
                 "e": {"a": 0, "k": 56},
                 "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 6}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let dp_bytes = compile_lottie_to_bytes(
        double_peak_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let dp_asset = CompiledAsset::decode(&dp_bytes).unwrap();
    let dp_f1 = rasterize_rgba(
        &dp_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(1.0 / 64.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&dp_f1, 100, 60, 20),
        [255, 0, 0, 255],
        "frame 1 overshoot peak s=62.5 must paint (60,20)"
    );

    // Regression R15 #4: 206 crossing keyframes must not degrade segment 0 easing via budget exhaustion;
    // at frame 1, `s ≈ 42.12` so `(43, 20)` must be red.
    let mut kfs_json = String::new();
    for i in 0..=205 {
        if i > 0 {
            kfs_json.push(',');
        }
        let val = if i % 2 == 0 { 40 } else { 60 };
        if i < 205 {
            kfs_json.push_str(&format!(
                r#"{{"t":{},"s":[{}],"o":{{"x":[0.5],"y":[0]}},"i":{{"x":[0.5],"y":[1]}}}}"#,
                i * 4,
                val
            ));
        } else {
            kfs_json.push_str(&format!(r#"{{"t":{},"s":[{}]}}"#, i * 4, val));
        }
    }
    let many_cross_json = format!(
        r#"{{
            "v": "5.7.4", "fr": 64, "ip": 0, "op": 820, "w": 100, "h": 40,
            "layers": [{{
                "ty": 4, "ind": 1, "ip": 0, "op": 820,
                "ks": {{"o": {{"a": 0, "k": 100}}, "p": {{"a": 0, "k": [0, 0]}}, "a": {{"a": 0, "k": [0, 0]}}, "s": {{"a": 0, "k": [100, 100]}}, "r": {{"a": 0, "k": 0}}}},
                "shapes": [
                    {{"ty": "sh", "ks": {{"a": 0, "k": {{"c": false, "v": [[0, 20], [100, 20]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}}}}},
                    {{"ty": "tm", "s": {{"a": 1, "k": [{kfs_json}]}}, "e": {{"a": 0, "k": 50}}, "o": {{"a": 0, "k": 0}}}},
                    {{"ty": "st", "c": {{"a": 0, "k": [1, 0, 0, 1]}}, "o": {{"a": 0, "k": 100}}, "w": {{"a": 0, "k": 6}}, "lc": 1, "lj": 1}}
                ]
            }}]
        }}"#
    );
    let mc_bytes = compile_lottie_to_bytes(
        &many_cross_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let mc_asset = CompiledAsset::decode(&mc_bytes).unwrap();
    let mc_f1 = rasterize_rgba(
        &mc_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(1.0 / 64.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&mc_f1, 100, 43, 20),
        [255, 0, 0, 255],
        "206-keyframe crossing trim must keep exact seg 0 easing at (43,20)"
    );

    // Regression R15 #5: `m=2` Trim Path crossing `s=e=20` at frame 1 must render completely transparent.
    let m2_cross_json = r#"{
        "v": "5.7.4", "fr": 32, "ip": 0, "op": 96, "w": 100, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 96,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 10], [100, 10]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}},
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 30], [100, 30]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}},
                {"ty": "tm", "m": 2, "s": {"a": 1, "k": [{"t": 0, "s": [0]}, {"t": 2, "s": [40]}]}, "e": {"a": 0, "k": 20}, "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 4}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let m2c_bytes = compile_lottie_to_bytes(
        m2_cross_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let m2c_asset = CompiledAsset::decode(&m2c_bytes).unwrap();
    let m2c_f1 = rasterize_rgba(
        &m2c_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(1.0 / 32.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&m2c_f1, 100, 40, 10)[3],
        0,
        "m=2 zero-span crossing at frame 1 must be transparent"
    );

    // Regression R15 #6: `m=2` cumulative length uses Trim Path's geom_count (both A and B = 200),
    // NOT Red Stroke's geom_count (= 1), so Line A is 100% painted red including `(75, 10)`.
    let m2_scope_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 60,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 10], [100, 10]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 4}, "lc": 1, "lj": 1},
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 30], [100, 30]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}},
                {"ty": "tm", "m": 2, "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 50}, "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [0, 0, 1, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 8}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let m2s_bytes = compile_lottie_to_bytes(
        m2_scope_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let m2s_asset = CompiledAsset::decode(&m2s_bytes).unwrap();
    let m2s_0 = rasterize_rgba(
        &m2s_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(0.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&m2s_0, 100, 75, 10),
        [255, 0, 0, 255],
        "Red stroke on Line A must cover full 100 units under m=2 total=200"
    );

    // Regression R15 #7: static filled closed rect wrapping across start vertex (`o=270, s=0, e=50`)
    // must keep one continuous contour `(10,10)->(30,10)->(30,30)` filling `(25,15)` red.
    let static_wrap_fill_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 40, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 60,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "rc", "p": {"a": 0, "k": [20, 20]}, "s": {"a": 0, "k": [20, 20]}, "r": {"a": 0, "k": 0}},
                {"ty": "tm", "m": 1, "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 50}, "o": {"a": 0, "k": 270}},
                {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
            ]
        }]
    }"#;
    let swf_bytes = compile_lottie_to_bytes(
        static_wrap_fill_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let swf_asset = CompiledAsset::decode(&swf_bytes).unwrap();
    let swf_0 = rasterize_rgba(
        &swf_asset,
        40,
        40,
        RenderOptions {
            time_secs: Some(0.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&swf_0, 40, 25, 15),
        [255, 0, 0, 255],
        "wrapped closed rect fill must paint upper-right triangle (25,15)"
    );

    // Regression R15 #8: animated fill on open path with wrapped trim (`o: 270->280`) must keep
    // two disconnected horizontal line pieces with zero fill area at frame 0 (`(15,20)` transparent).
    let open_wrap_fill_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 40, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 60,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[10, 10], [30, 10], [30, 30], [10, 30]], "i": [[0,0],[0,0],[0,0],[0,0]], "o": [[0,0],[0,0],[0,0],[0,0]]}}},
                {"ty": "tm", "m": 1, "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 50},
                 "o": {"a": 1, "k": [{"t": 0, "s": [270]}, {"t": 60, "s": [280]}]}},
                {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
            ]
        }]
    }"#;
    let owf_bytes = compile_lottie_to_bytes(
        open_wrap_fill_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let owf_asset = CompiledAsset::decode(&owf_bytes).unwrap();
    let owf_0 = rasterize_rgba(
        &owf_asset,
        40,
        40,
        RenderOptions {
            time_secs: Some(0.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&owf_0, 40, 15, 20)[3],
        0,
        "open-path animated wrap fill must not bridge disconnected subpaths"
    );

    // Regression R15 #9: fast 2-frame `offset: 0 -> 360` rotation on filled rect must subdivide
    // before modulo normalization so frame 1 (`o=180`) fills the upper-left triangle `(15,15)`.
    let fast_rot_fill_json = r#"{
        "v": "5.7.4", "fr": 32, "ip": 0, "op": 96, "w": 40, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 96,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "rc", "p": {"a": 0, "k": [20, 20]}, "s": {"a": 0, "k": [20, 20]}, "r": {"a": 0, "k": 0}},
                {"ty": "tm", "m": 1, "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 50},
                 "o": {"a": 1, "k": [{"t": 0, "s": [0]}, {"t": 2, "s": [360]}]}},
                {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
            ]
        }]
    }"#;
    let frf_bytes = compile_lottie_to_bytes(
        fast_rot_fill_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let frf_asset = CompiledAsset::decode(&frf_bytes).unwrap();
    let frf_f1 = rasterize_rgba(
        &frf_asset,
        40,
        40,
        RenderOptions {
            time_secs: Some(1.0 / 32.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&frf_f1, 40, 15, 15),
        [255, 0, 0, 255],
        "frame 1 (offset=180) must fill upper-left triangle (15,15)"
    );
}

#[test]
fn lottie_round16_unclamped_reparam_loop_period0_dual_trim_open_coincident_and_slot_wrap() {
    // Regression R16 #1: monotonic CubicBezier(1, 1/3, 0, 2/3) split at crossing has `nx1 ≈ 1.189 > 1.0`
    // and must NOT clamp `nx1` to `1.0`; at frame 49, `s ≈ 36.43`, so `(40, 20)` must be red.
    let unclamped_reparam_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 100, "w": 100, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 100,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 20], [100, 20]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}},
                {"ty": "tm",
                 "s": {"a": 1, "k": [
                     {"t": 0, "s": [0], "o": {"x": [1.0], "y": [0.33333334]}, "i": {"x": [0.0], "y": [0.6666667]}},
                     {"t": 100, "s": [100]}
                 ]},
                 "e": {"a": 0, "k": 60},
                 "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 6}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let ur_bytes = compile_lottie_to_bytes(
        unclamped_reparam_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let ur_asset = CompiledAsset::decode(&ur_bytes).unwrap();
    let ur_f49 = rasterize_rgba(
        &ur_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(49.0 / 60.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&ur_f49, 100, 40, 20),
        [255, 0, 0, 255],
        "unclamped reparam cubic at frame 49 must paint (40,20)"
    );

    // Regression R16 #2: looping reversed precomp (`fr=60, op=6`, period `0.1s`, child `[30, 40)`,
    // `st=30, sr=-1`) visible only at cycle start must stay visible at BOTH `t=0.0` AND `t=0.1_f32`.
    let loop_01_rev_json = r##"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 6, "w": 20, "h": 20,
        "assets": [{
            "id": "pc",
            "layers": [{
                "ty": 1, "ind": 1, "ip": 30, "op": 40, "sw": 20, "sh": 20, "sc": "#ff0000",
                "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
            }]
        }],
        "layers": [{
            "ty": 0, "ind": 1, "refId": "pc", "ip": 0, "op": 6, "st": 30, "sr": -1,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
        }]
    }"##;
    let l01_bytes = compile_lottie_to_bytes(
        loop_01_rev_json,
        LottieOptions {
            loops: true,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let l01_asset = CompiledAsset::decode(&l01_bytes).unwrap();
    let l01_0 = rasterize_rgba(
        &l01_asset,
        20,
        20,
        RenderOptions {
            time_secs: Some(0.0),
            ..Default::default()
        },
    )
    .unwrap();
    let l01_01 = rasterize_rgba(
        &l01_asset,
        20,
        20,
        RenderOptions {
            time_secs: Some(0.1_f32),
            ..Default::default()
        },
    )
    .unwrap();
    let l01_mid = rasterize_rgba(
        &l01_asset,
        20,
        20,
        RenderOptions {
            time_secs: Some(1.0 / 60.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&l01_0, 20, 10, 10), [255, 0, 0, 255], "t=0.0 must be visible");
    assert_eq!(
        pixel_at(&l01_01, 20, 10, 10),
        [255, 0, 0, 255],
        "t=0.1_f32 (cycle 1 start) must be visible"
    );
    assert_eq!(pixel_at(&l01_mid, 20, 10, 10)[3], 0, "t=1/60 must be hidden");

    // Regression R16 #3: simultaneously animated `s: 0->40` and `e: 40->0` over frames 0..2 (`m=2`)
    // must detect exact crossing `s=e=20` at frame 1 and render completely transparent.
    let dual_cross_m2_json = r#"{
        "v": "5.7.4", "fr": 32, "ip": 0, "op": 96, "w": 100, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 96,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 10], [100, 10]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}},
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 30], [100, 30]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}},
                {"ty": "tm", "m": 2,
                 "s": {"a": 1, "k": [{"t": 0, "s": [0]}, {"t": 2, "s": [40]}]},
                 "e": {"a": 1, "k": [{"t": 0, "s": [40]}, {"t": 2, "s": [0]}]},
                 "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 4}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let dcm_bytes = compile_lottie_to_bytes(
        dual_cross_m2_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let dcm_asset = CompiledAsset::decode(&dcm_bytes).unwrap();
    let dcm_f1 = rasterize_rgba(
        &dcm_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(1.0 / 32.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&dcm_f1, 100, 40, 10)[3],
        0,
        "simultaneous start/end crossing at frame 1 must be transparent"
    );

    // Regression R16 #4: open path (`c=false`) whose start and end vertices coincide at `(10,10)`
    // must NOT merge wrapped segments into a filled triangle (`(15,15)` stays transparent).
    let open_coincident_json = r#"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 40, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 60,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[10,10],[30,10],[30,30],[10,30],[10,10]], "i": [[0,0],[0,0],[0,0],[0,0],[0,0]], "o": [[0,0],[0,0],[0,0],[0,0],[0,0]]}}},
                {"ty": "tm", "m": 1, "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 50}, "o": {"a": 0, "k": 270}},
                {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
            ]
        }]
    }"#;
    let oc_bytes = compile_lottie_to_bytes(
        open_coincident_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let oc_asset = CompiledAsset::decode(&oc_bytes).unwrap();
    let oc_0 = rasterize_rgba(
        &oc_asset,
        40,
        40,
        RenderOptions {
            time_secs: Some(0.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&oc_0, 40, 15, 15)[3],
        0,
        "open path with coincident endpoints must stay disconnected under wrap trim"
    );

    // Regression R16 #5: open path animated fill crossing `o: 350 -> 360` over frames 0..2 must keep
    // head/tail slot correspondence so frame 1 (`o=355`) fills upper-right triangle covering `(90,15)`.
    let open_slot_wrap_json = r#"{
        "v": "5.7.4", "fr": 32, "ip": 0, "op": 96, "w": 100, "h": 100,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 96,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0,0],[100,0],[100,100],[0,100]], "i": [[0,0],[0,0],[0,0],[0,0]], "o": [[0,0],[0,0],[0,0],[0,0]]}}},
                {"ty": "tm", "m": 1, "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 50},
                 "o": {"a": 1, "k": [{"t": 0, "s": [350]}, {"t": 2, "s": [360]}]}},
                {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
            ]
        }]
    }"#;
    let osw_bytes = compile_lottie_to_bytes(
        open_slot_wrap_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let osw_asset = CompiledAsset::decode(&osw_bytes).unwrap();
    let osw_f1 = rasterize_rgba(
        &osw_asset,
        100,
        100,
        RenderOptions {
            time_secs: Some(1.0 / 32.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&osw_f1, 100, 90, 15),
        [255, 0, 0, 255],
        "open path crossing 360 deg at frame 1 must paint (90,15)"
    );
}

#[test]
fn lottie_round17_open_single_slot_double_dual_cross_fill_cross_m2_rot_and_exact_hold() {
    // Regression R17 #1: open path `Single` trim reaching endpoint (`s=25, e: 98->100`) must stay
    // in slot 0 without jumping to slot 1 so frame 1 paints `(90, 80)` red.
    let open_end_slot_json = r#"{
        "v": "5.7.4", "fr": 32, "ip": 0, "op": 96, "w": 100, "h": 100,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 96,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0,0],[100,0],[100,100],[0,100]], "i": [[0,0],[0,0],[0,0],[0,0]], "o": [[0,0],[0,0],[0,0],[0,0]]}}},
                {"ty": "tm", "m": 1, "s": {"a": 0, "k": 25},
                 "e": {"a": 1, "k": [{"t": 0, "s": [98]}, {"t": 2, "s": [100]}]},
                 "o": {"a": 0, "k": 0}},
                {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
            ]
        }]
    }"#;
    let oes_bytes = compile_lottie_to_bytes(
        open_end_slot_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let oes_asset = CompiledAsset::decode(&oes_bytes).unwrap();
    let oes_f1 = rasterize_rgba(
        &oes_asset,
        100,
        100,
        RenderOptions {
            time_secs: Some(1.0 / 32.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&oes_f1, 100, 90, 80),
        [255, 0, 0, 255],
        "open path single trim reaching 100% must stay in slot 0 and paint (90,80)"
    );

    // Regression R17 #2: dual-animated Trim Path with narrow double crossing (`s=1+80u^2, e=21u`
    // crossing at frames 1.0 and 3.2 inside quarter [0, 4]) must be transparent at frame 1.
    let double_dual_json = r#"{
        "v": "5.7.4", "fr": 32, "ip": 0, "op": 96, "w": 800, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 96,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 20], [800, 20]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}},
                {"ty": "tm",
                 "s": {"a": 1, "k": [
                     {"t": 0, "s": [1], "o": {"x": [0.33333334], "y": [0]}, "i": {"x": [0.6666667], "y": [0.33333334]}},
                     {"t": 16, "s": [81]}
                 ]},
                 "e": {"a": 1, "k": [{"t": 0, "s": [0]}, {"t": 16, "s": [21]}]},
                 "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 4}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let dd_bytes = compile_lottie_to_bytes(
        double_dual_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let dd_asset = CompiledAsset::decode(&dd_bytes).unwrap();
    let dd_f1 = rasterize_rgba(
        &dd_asset,
        800,
        40,
        RenderOptions {
            time_secs: Some(1.0 / 32.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&dd_f1, 800, 11, 20)[3],
        0,
        "narrow double-crossing dual trim at frame 1 must be transparent"
    );

    // Regression R17 #3: dual-animated Trim Path on Fill (`s: 45->55, e: 55->45` over frames 0..2)
    // must detect zero-span crossing at frame 1 and leave `(97, 2)` transparent.
    let fill_dual_cross_json = r#"{
        "v": "5.7.4", "fr": 32, "ip": 0, "op": 96, "w": 100, "h": 100,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 96,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0,0],[100,0],[100,100]], "i": [[0,0],[0,0],[0,0]], "o": [[0,0],[0,0],[0,0]]}}},
                {"ty": "tm", "m": 1,
                 "s": {"a": 1, "k": [{"t": 0, "s": [45]}, {"t": 2, "s": [55]}]},
                 "e": {"a": 1, "k": [{"t": 0, "s": [55]}, {"t": 2, "s": [45]}]},
                 "o": {"a": 0, "k": 0}},
                {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
            ]
        }]
    }"#;
    let fdc_bytes = compile_lottie_to_bytes(
        fill_dual_cross_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let fdc_asset = CompiledAsset::decode(&fdc_bytes).unwrap();
    let fdc_f1 = rasterize_rgba(
        &fdc_asset,
        100,
        100,
        RenderOptions {
            time_secs: Some(1.0 / 32.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&fdc_f1, 100, 97, 2)[3],
        0,
        "fill dual-trim zero crossing at frame 1 must be transparent"
    );

    // Regression R17 #4: `m=2` stroke with fast 2-frame `offset: 0 -> 360` rotation must paint ONLY
    // the second line at frame 1 (`o = 180`: `(50, 10)` transparent, `(50, 30)` red).
    let m2_fast_rot_json = r#"{
        "v": "5.7.4", "fr": 32, "ip": 0, "op": 96, "w": 100, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 96,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 10], [100, 10]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}},
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 30], [100, 30]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}},
                {"ty": "tm", "m": 2, "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 50},
                 "o": {"a": 1, "k": [{"t": 0, "s": [0]}, {"t": 2, "s": [360]}]}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 4}, "lc": 1, "lj": 1}
            ]
        }]
    }"#;
    let m2r_bytes = compile_lottie_to_bytes(
        m2_fast_rot_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let m2r_asset = CompiledAsset::decode(&m2r_bytes).unwrap();
    let m2r_f1 = rasterize_rgba(
        &m2r_asset,
        100,
        40,
        RenderOptions {
            time_secs: Some(1.0 / 32.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&m2r_f1, 100, 50, 10)[3],
        0,
        "m=2 offset=180 at frame 1 must hide line 0"
    );
    assert_eq!(
        pixel_at(&m2r_f1, 100, 50, 30),
        [255, 0, 0, 255],
        "m=2 offset=180 at frame 1 must paint line 1"
    );

    // Regression R17 #6: discrete hold keyframe ending at `t = 32.00006103515625` (`offset = 0.25 + 4.77e-7`)
    // must stay at 0% opacity at exact frame 32 (`t = 1.0`, `progress = 0.25`) in both alloc and stream.
    let exact_hold_json = r##"{
        "v": "5.7.4", "fr": 32, "ip": 0, "op": 128, "w": 20, "h": 20,
        "layers": [{
            "ty": 1, "ind": 1, "ip": 0, "op": 128, "sw": 20, "sh": 20, "sc": "#ff0000",
            "ks": {
                "o": {"a": 1, "k": [
                    {"t": 0, "s": [0], "h": 1},
                    {"t": 32.00006103515625, "s": [100]}
                ]},
                "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}
            }
        }]
    }"##;
    let eh_bytes = compile_lottie_to_bytes(
        exact_hold_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let eh_asset = CompiledAsset::decode(&eh_bytes).unwrap();
    let eh_10 = rasterize_rgba(
        &eh_asset,
        20,
        20,
        RenderOptions {
            time_secs: Some(1.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&eh_10, 20, 10, 10)[3],
        0,
        "hold keyframe must not trigger early before t=32.00006103515625"
    );
    let mut eh_stream = [0u8; 20 * 20 * 4];
    let mut eh_cells = [CellNode::default(); 256];
    let mut eh_ov = [NodeOverride::default(); 8];
    {
        let mut s = Rgba8888Surface::new(20, 20, &mut eh_stream).unwrap();
        render_stream(
            &AssetRef::parse(&eh_bytes).unwrap(),
            RenderOptions {
                time_secs: Some(1.0),
                ..Default::default()
            },
            &mut s,
            &mut eh_cells,
            &mut eh_ov,
            None,
        )
        .unwrap();
        s.unpremultiply_in_place();
    }
    assert_eq!(eh_10, eh_stream, "exact hold stream must match alloc");
}

#[test]
fn lottie_round18_single_wrap_slot_zero_meet_triple_cross_m2_window_and_exact_discrete() {
    // 1. Regression R18 #1: open-path Trim Fill transitioning from `Single(75,300)` into `Wrap(3,78)`
    // must keep the existing body contour in the same slot so mid-frame 1 covers `(90, 80)` red.
    let single_to_wrap_json = r##"{
        "v": "5.7.4", "fr": 32, "ip": 0, "op": 96, "w": 100, "h": 100,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 96,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {
                    "c": false,
                    "v": [[0, 0], [100, 0], [100, 100], [0, 100]],
                    "i": [[0, 0], [0, 0], [0, 0], [0, 0]],
                    "o": [[0, 0], [0, 0], [0, 0], [0, 0]]
                }}},
                {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}},
                {"ty": "tm", "m": 1,
                    "s": {"a": 0, "k": 25},
                    "e": {"a": 0, "k": 100},
                    "o": {"a": 1, "k": [
                        {"t": 0, "s": [0]},
                        {"t": 2, "s": [3.6]}
                    ]}
                }
            ]
        }]
    }"##;
    let sw_bytes = compile_lottie_to_bytes(
        single_to_wrap_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let sw_asset = CompiledAsset::decode(&sw_bytes).unwrap();
    let sw_f1 = rasterize_rgba(
        &sw_asset,
        100,
        100,
        RenderOptions {
            time_secs: Some(1.0 / 32.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        pixel_at(&sw_f1, 100, 90, 80)[0] > 200,
        "open-path Single->Wrap must keep main contour at (90,80)"
    );

    // 2. Regression R18 #2: open-path Trim Fill shrinking to zero at a source keyframe `(100, 0)`
    // must collapse toward the actual meeting point `(100, 0)`, not path start `(0, 0)`.
    let zero_meet_json = r##"{
        "v": "5.7.4", "fr": 32, "ip": 0, "op": 96, "w": 100, "h": 100,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 96,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {
                    "c": false,
                    "v": [[0, 0], [100, 0], [100, 100]],
                    "i": [[0, 0], [0, 0], [0, 0]],
                    "o": [[0, 0], [0, 0], [0, 0]]
                }}},
                {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}},
                {"ty": "tm", "m": 1,
                    "s": {"a": 1, "k": [{"t": 0, "s": [40]}, {"t": 2, "s": [50]}]},
                    "e": {"a": 1, "k": [{"t": 0, "s": [60]}, {"t": 2, "s": [50]}]},
                    "o": {"a": 0, "k": 0}
                }
            ]
        }]
    }"##;
    let zm_bytes = compile_lottie_to_bytes(
        zero_meet_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let zm_asset = CompiledAsset::decode(&zm_bytes).unwrap();
    let zm_f1 = rasterize_rgba(
        &zm_asset,
        100,
        100,
        RenderOptions {
            time_secs: Some(1.0 / 32.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        pixel_at(&zm_f1, 100, 97, 2)[0] > 200,
        "Trim Fill shrinking to zero at (100,0) must cover (97,2) at f=1"
    );

    // 3. Regression R18 #3: dual-animated Trim Path with 3 crossings inside one opposite-sign
    // probe interval `[0, 4]` (`f = 1.0, 1.5, 3.25`) must isolate all 3 roots so `f = 1` is empty.
    let triple_cross_json = r##"{
        "v": "5.7.4", "fr": 32, "ip": 0, "op": 96, "w": 80, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 96,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {
                    "c": false,
                    "v": [[0, 20], [3200, 20]],
                    "i": [[0, 0], [0, 0]],
                    "o": [[0, 0], [0, 0]]
                }}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 4}, "lc": 1},
                {"ty": "tm",
                    "s": {"a": 1, "k": [
                        {"t": 0, "s": [0.84765625], "o": {"x": [0.33333334], "y": [0.045045044]}, "i": {"x": [0.6666667], "y": [-0.07163261]}},
                        {"t": 16, "s": [95.66015625]}
                    ]},
                    "e": {"a": 1, "k": [
                        {"t": 0, "s": [1]},
                        {"t": 16, "s": [9]}
                    ]},
                    "o": {"a": 0, "k": 0}
                }
            ]
        }]
    }"##;
    let tc_bytes = compile_lottie_to_bytes(
        triple_cross_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let tc_asset = CompiledAsset::decode(&tc_bytes).unwrap();
    let tc_f1 = rasterize_rgba(
        &tc_asset,
        80,
        40,
        RenderOptions {
            time_secs: Some(1.0 / 32.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&tc_f1, 80, 46, 20)[3],
        0,
        "triple-crossing dual trim must vanish at f=1"
    );

    // 4. Regression R18 #4: `m=2` (Individually) offset sweep passing completely across a short
    // middle subpath (`[490, 510]`) between two Zero endpoints must sample its visible window at f=1.
    let m2_short_mid_json = r##"{
        "v": "5.7.4", "fr": 32, "ip": 0, "op": 96, "w": 60, "h": 60,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 96,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 10], [490, 10]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}},
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 30], [20, 30]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}},
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 50], [490, 50]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 4}, "lc": 1},
                {"ty": "tm", "m": 2,
                    "s": {"a": 0, "k": 0},
                    "e": {"a": 0, "k": 2},
                    "o": {"a": 1, "k": [{"t": 0, "s": [162]}, {"t": 2, "s": [192]}]}
                }
            ]
        }]
    }"##;
    let m2s_bytes = compile_lottie_to_bytes(
        m2_short_mid_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let m2s_asset = CompiledAsset::decode(&m2s_bytes).unwrap();
    let m2s_f1 = rasterize_rgba(
        &m2s_asset,
        60,
        60,
        RenderOptions {
            time_secs: Some(1.0 / 32.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        pixel_at(&m2s_f1, 60, 10, 30)[0] > 200,
        "m=2 offset sweep must render short middle subpath at f=1"
    );

    // 5. `Discrete` hold from frame 11 to frame 120 (`2000ms`) stays transparent at `1999ms`
    // and flips to opaque at `2000ms` identically in both alloc and zero-alloc streaming.
    let ulp_hold_json = r##"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 240, "w": 20, "h": 20,
        "layers": [{
            "ty": 1, "ind": 1, "ip": 0, "op": 240, "sw": 20, "sh": 20, "sc": "#ff0000",
            "ks": {
                "o": {"a": 1, "k": [
                    {"t": 11, "s": [0], "h": 1},
                    {"t": 120, "s": [100]}
                ]},
                "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}
            }
        }]
    }"##;
    let uh_bytes = compile_lottie_to_bytes(
        ulp_hold_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    let uh_asset = CompiledAsset::decode(&uh_bytes).unwrap();
    let uh_rgba = rasterize_rgba(
        &uh_asset,
        20,
        20,
        RenderOptions {
            time_ms: Some(1999),
            ..Default::default()
        },
    )
    .unwrap();
    let uh_at = rasterize_rgba(
        &uh_asset,
        20,
        20,
        RenderOptions {
            time_ms: Some(2000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&uh_rgba, 20, 10, 10)[3],
        0,
        "Discrete hold must stay transparent at 1999ms"
    );
    assert_eq!(
        pixel_at(&uh_at, 20, 10, 10),
        [255, 0, 0, 255],
        "Discrete hold must become opaque at 2000ms"
    );
    let mut uh_stream = [0u8; 20 * 20 * 4];
    let mut uh_cells = [CellNode::default(); 256];
    let mut uh_ov = [NodeOverride::default(); 8];
    {
        let mut s = Rgba8888Surface::new(20, 20, &mut uh_stream).unwrap();
        render_stream(
            &AssetRef::parse(&uh_bytes).unwrap(),
            RenderOptions {
                time_ms: Some(1999),
                ..Default::default()
            },
            &mut s,
            &mut uh_cells,
            &mut uh_ov,
            None,
        )
        .unwrap();
        s.unpremultiply_in_place();
    }
    assert_eq!(uh_rgba, uh_stream, "1ms-before discrete hold stream must match alloc");

    // 6. Regression R19: `m=2` trim window crossing quarter-probe endpoints (`504, 16, 504`),
    // open-path 100% meet collapse, open-path Single->Wrap->Single crossing, and endpoint-zero
    // dual-trim second root (`D(u) = 48u^2 - 3u`).
    let m2_q_json = r##"{
        "v": "5.7.4", "fr": 32, "ip": 0, "op": 96, "w": 60, "h": 60,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 96,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 10], [504, 10]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}},
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 30], [16, 30]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}},
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 50], [504, 50]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 4}, "lc": 1},
                {"ty": "tm", "m": 2,
                    "s": {"a": 0, "k": 0},
                    "e": {"a": 0, "k": 1.5625},
                    "o": {"a": 1, "k": [{"t": 0, "s": [165.9375]}, {"t": 2, "s": [188.4375]}]}
                }
            ]
        }]
    }"##;
    let m2q_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(
            m2_q_json,
            LottieOptions {
                loops: false,
                static_pose_secs: None,
            },
        )
        .unwrap(),
    )
    .unwrap();
    let m2q_f1 = rasterize_rgba(
        &m2q_asset,
        60,
        60,
        RenderOptions {
            time_secs: Some(1.0 / 32.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        pixel_at(&m2q_f1, 60, 8, 30)[0] > 200,
        "m=2 quarter-point crossing must draw middle subpath at f=1"
    );

    let meet100_json = r##"{
        "v": "5.7.4", "fr": 32, "ip": 0, "op": 96, "w": 480, "h": 32,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 96,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 0], [468, 0], [468, 12]], "i": [[0, 0], [0, 0], [0, 0]], "o": [[0, 0], [0, 0], [0, 0]]}}},
                {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}},
                {"ty": "tm", "m": 1,
                    "s": {"a": 1, "k": [{"t": 0, "s": [90]}, {"t": 2, "s": [100]}]},
                    "e": {"a": 0, "k": 100},
                    "o": {"a": 0, "k": 0}
                }
            ]
        }]
    }"##;
    let m100_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(
            meet100_json,
            LottieOptions {
                loops: false,
                static_pose_secs: None,
            },
        )
        .unwrap(),
    )
    .unwrap();
    let m100_f1 = rasterize_rgba(
        &m100_asset,
        480,
        32,
        RenderOptions {
            time_secs: Some(1.0 / 32.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        pixel_at(&m100_f1, 480, 466, 2)[0] > 200,
        "open-path 100% meet must fill right end at (466,2)"
    );
    assert_eq!(
        pixel_at(&m100_f1, 480, 232, 2)[3],
        0,
        "open-path 100% meet must not drift toward start at (232,2)"
    );

    let wrap_jump_json = r##"{
        "v": "5.7.4", "fr": 32, "ip": 0, "op": 96, "w": 560, "h": 32,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 96,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 0], [0, 24], [552, 24], [552, 0]], "i": [[0, 0], [0, 0], [0, 0], [0, 0]], "o": [[0, 0], [0, 0], [0, 0], [0, 0]]}}},
                {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}},
                {"ty": "tm", "m": 1,
                    "s": {"a": 0, "k": 94},
                    "e": {"a": 0, "k": 98},
                    "o": {"a": 1, "k": [{"t": 0, "s": [0]}, {"t": 2, "s": [28.8]}]}
                }
            ]
        }]
    }"##;
    let wj_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(
            wrap_jump_json,
            LottieOptions {
                loops: false,
                static_pose_secs: None,
            },
        )
        .unwrap(),
    )
    .unwrap();
    let wj_f1 = rasterize_rgba(
        &wj_asset,
        560,
        32,
        RenderOptions {
            time_secs: Some(1.0 / 32.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&wj_f1, 560, 276, 20)[3],
        0,
        "open-path Single->Wrap->Single must not sweep fill across canvas center"
    );

    let ep_root_json = r##"{
        "v": "5.7.4", "fr": 32, "ip": 0, "op": 96, "w": 80, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 96,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 20], [3200, 20]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 4}, "lc": 1},
                {"ty": "tm",
                    "s": {"a": 1, "k": [
                        {"t": 0, "s": [0], "o": {"x": [0.33333334], "y": [0]}, "i": {"x": [0.6666667], "y": [0.33333334]}},
                        {"t": 16, "s": [48]}
                    ]},
                    "e": {"a": 1, "k": [{"t": 0, "s": [0]}, {"t": 16, "s": [3]}]},
                    "o": {"a": 0, "k": 0}
                }
            ]
        }]
    }"##;
    let epr_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(
            ep_root_json,
            LottieOptions {
                loops: false,
                static_pose_secs: None,
            },
        )
        .unwrap(),
    )
    .unwrap();
    let epr_f1 = rasterize_rgba(
        &epr_asset,
        80,
        40,
        RenderOptions {
            time_secs: Some(1.0 / 32.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&epr_f1, 80, 8, 20)[3],
        0,
        "endpoint-zero dual trim must still find second root at f=1"
    );

    // 7. Regression R20: seam zero expanding from 0% (`s=50, e: 50->55, o=180`), open-path Wrap
    // midpoint sampling (`s=95.3125, e=98.4375, o: 0->22.5`), and unique-time budget for repeated m=2 sweeps.
    let seam_expand_json = r##"{
        "v": "5.7.4", "fr": 32, "ip": 0, "op": 96, "w": 480, "h": 24,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 96,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 0], [0, 12], [468, 12]], "i": [[0, 0], [0, 0], [0, 0]], "o": [[0, 0], [0, 0], [0, 0]]}}},
                {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}},
                {"ty": "tm", "m": 1,
                    "s": {"a": 0, "k": 50},
                    "e": {"a": 1, "k": [{"t": 0, "s": [50]}, {"t": 2, "s": [55]}]},
                    "o": {"a": 0, "k": 180}
                }
            ]
        }]
    }"##;
    let se_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(
            seam_expand_json,
            LottieOptions {
                loops: false,
                static_pose_secs: None,
            },
        )
        .unwrap(),
    )
    .unwrap();
    let se_f1 = rasterize_rgba(
        &se_asset,
        480,
        24,
        RenderOptions {
            time_secs: Some(1.0 / 32.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&se_f1, 480, 200, 10)[3],
        0,
        "seam zero expanding from start must not fill canvas center"
    );

    let wrap_mid_json = r##"{
        "v": "5.7.4", "fr": 32, "ip": 0, "op": 96, "w": 750, "h": 24,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 96,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 0], [0, 12], [744, 12], [744, 0]], "i": [[0, 0], [0, 0], [0, 0], [0, 0]], "o": [[0, 0], [0, 0], [0, 0], [0, 0]]}}},
                {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}},
                {"ty": "tm", "m": 1,
                    "s": {"a": 0, "k": 95.3125},
                    "e": {"a": 0, "k": 98.4375},
                    "o": {"a": 1, "k": [{"t": 0, "s": [0]}, {"t": 2, "s": [22.5]}]}
                }
            ]
        }]
    }"##;
    let wm_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(
            wrap_mid_json,
            LottieOptions {
                loops: false,
                static_pose_secs: None,
            },
        )
        .unwrap(),
    )
    .unwrap();
    let wm_f1 = rasterize_rgba(
        &wm_asset,
        750,
        24,
        RenderOptions {
            time_secs: Some(1.0 / 32.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&wm_f1, 750, 372, 10)[3],
        0,
        "open-path Wrap midpoint must be sampled so center stays transparent"
    );

    let mut o_kfs = Vec::new();
    for idx in 0..=14 {
        let val = if idx % 2 == 0 { 165.9375 } else { 188.4375 };
        o_kfs.push(format!(r#"{{"t": {}, "s": [{}]}}"#, idx * 2, val));
    }
    o_kfs.push(r#"{"t": 31, "s": [182.8125]}"#.to_string());
    let m2_budget_json = format!(
        r##"{{
            "v": "5.7.4", "fr": 32, "ip": 0, "op": 96, "w": 60, "h": 60,
            "layers": [{{
                "ty": 4, "ind": 1, "ip": 0, "op": 96,
                "ks": {{"o": {{"a": 0, "k": 100}}, "p": {{"a": 0, "k": [0, 0]}}, "a": {{"a": 0, "k": [0, 0]}}, "s": {{"a": 0, "k": [100, 100]}}, "r": {{"a": 0, "k": 0}}}},
                "shapes": [
                    {{"ty": "sh", "ks": {{"a": 0, "k": {{"c": false, "v": [[0, 10], [504, 10]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}}}}},
                    {{"ty": "sh", "ks": {{"a": 0, "k": {{"c": false, "v": [[0, 30], [16, 30]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}}}}},
                    {{"ty": "sh", "ks": {{"a": 0, "k": {{"c": false, "v": [[0, 50], [504, 50]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}}}}},
                    {{"ty": "st", "c": {{"a": 0, "k": [1, 0, 0, 1]}}, "o": {{"a": 0, "k": 100}}, "w": {{"a": 0, "k": 4}}, "lc": 1}},
                    {{"ty": "tm", "m": 2,
                        "s": {{"a": 0, "k": 0}},
                        "e": {{"a": 0, "k": 1.5625}},
                        "o": {{"a": 1, "k": [{}]}}
                    }}
                ]
            }}]
        }}"##,
        o_kfs.join(",")
    );
    let m2b_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(
            &m2_budget_json,
            LottieOptions {
                loops: false,
                static_pose_secs: None,
            },
        )
        .unwrap(),
    )
    .unwrap();
    let m2b_f30 = rasterize_rgba(
        &m2b_asset,
        60,
        60,
        RenderOptions {
            time_secs: Some(30.0 / 32.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        pixel_at(&m2b_f30, 60, 8, 30)[0] > 200,
        "unique-time budget must still sample final m=2 sweep at f=30"
    );

    // 8. Regression R21: two-sided seam zero at f=2 (`(46.875,50) -> (50,50) -> (50,53.125)`, o=180)
    // must shrink to end_pt on [0..2] and expand from start_pt on [2..4] without crossing center.
    let two_sided_seam_json = r##"{
        "v": "5.7.4", "fr": 32, "ip": 0, "op": 96, "w": 480, "h": 24,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 96,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 0], [0, 12], [468, 12]], "i": [[0, 0], [0, 0], [0, 0]], "o": [[0, 0], [0, 0], [0, 0]]}}},
                {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}},
                {"ty": "tm", "m": 1,
                    "s": {"a": 1, "k": [{"t": 0, "s": [46.875]}, {"t": 2, "s": [50]}, {"t": 4, "s": [50]}]},
                    "e": {"a": 1, "k": [{"t": 0, "s": [50]}, {"t": 2, "s": [50]}, {"t": 4, "s": [53.125]}]},
                    "o": {"a": 0, "k": 180}
                }
            ]
        }]
    }"##;
    let tss_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(
            two_sided_seam_json,
            LottieOptions {
                loops: false,
                static_pose_secs: None,
            },
        )
        .unwrap(),
    )
    .unwrap();
    let tss_f1 = rasterize_rgba(
        &tss_asset,
        480,
        24,
        RenderOptions {
            time_secs: Some(1.0 / 32.0),
            ..Default::default()
        },
    )
    .unwrap();
    let tss_f3 = rasterize_rgba(
        &tss_asset,
        480,
        24,
        RenderOptions {
            time_secs: Some(3.0 / 32.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&tss_f1, 480, 200, 10)[3],
        0,
        "two-sided seam zero must shrink to end_pt on [0..2]"
    );
    assert_eq!(
        pixel_at(&tss_f3, 480, 200, 10)[3],
        0,
        "two-sided seam zero must expand from start_pt on [2..4]"
    );

    // 9. Reversed precomp hold at non-integer-ms frame (`fr=60, op=80, st=80, sr=-1`, hold at f=64 ->
    // comp frame 16 = 266.67ms -> rounds to 267ms): querying `16.0/60.0` (`267ms`) must see the
    // hold start value (`opacity=100`), and `268ms` must see the held value (`opacity=0`), with
    // strictly non-decreasing keyframe timestamps.
    let rev_hold_frac_json = r##"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 80, "w": 20, "h": 20,
        "assets": [{
            "id": "pc_rh",
            "layers": [{
                "ty": 1, "ind": 1, "ip": 0, "op": 80, "sw": 20, "sh": 20, "sc": "#ff0000",
                "ks": {
                    "o": {"a": 1, "k": [
                        {"t": 0, "s": [0], "h": 1},
                        {"t": 64, "s": [100]}
                    ]},
                    "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}
                }
            }]
        }],
        "layers": [{
            "ty": 0, "ind": 1, "refId": "pc_rh", "ip": 0, "op": 80, "st": 80, "sr": -1,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}}
        }]
    }"##;
    let rhf_asset = vecanim_compiler::compile_lottie(
        rev_hold_frac_json,
        LottieOptions {
            loops: false,
            static_pose_secs: None,
        },
    )
    .unwrap();
    if let vecanim_ir::IrPayload::Vector(ref sc) = rhf_asset.payload {
        for tr in &sc.tracks {
            for w in tr.keyframes.windows(2) {
                assert!(w[0].time_ms <= w[1].time_ms, "track keyframes must be non-decreasing");
            }
        }
    }
    let rhf_f16 = rasterize_rgba(
        &rhf_asset,
        20,
        20,
        RenderOptions {
            time_secs: Some(16.0 / 60.0),
            ..Default::default()
        },
    )
    .unwrap();
    let rhf_268 = rasterize_rgba(
        &rhf_asset,
        20,
        20,
        RenderOptions {
            time_ms: Some(268),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&rhf_f16, 20, 10, 10),
        [255, 0, 0, 255],
        "rev_hold at exact frame 16 (267ms) must remain opaque"
    );
    assert_eq!(
        pixel_at(&rhf_268, 20, 10, 10)[3],
        0,
        "rev_hold at 268ms (after 267ms) must switch to transparent"
    );
}

#[test]
fn lottie_round19_full_trim_dash_skew_discrete_morph_outer_fill_spatial_and_split_easing() {
    // 1. Static full-span Trim Path (`s:0, e:100, o:0`) preserves existing `[10, 10]` dasharray
    // and animates `dashoffset`.
    let full_trim_dash_json = r##"{
        "v": "5.7.4", "fr": 30, "ip": 0, "op": 30, "w": 100, "h": 20,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 30,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0, 10], [100, 10]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 4},
                 "d": [
                    {"n": "d", "v": {"a": 0, "k": 10}},
                    {"n": "g", "v": {"a": 0, "k": 10}},
                    {"n": "o", "v": {"a": 1, "k": [{"t": 0, "s": [0], "h": 1}, {"t": 15, "s": [10]}]}}
                 ]},
                {"ty": "tm", "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 100}, "o": {"a": 0, "k": 0}, "m": 1}
            ]
        }]
    }"##;
    let ftd_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(full_trim_dash_json, LottieOptions::default()).unwrap(),
    )
    .unwrap();
    let ftd_0 = rasterize_rgba(
        &ftd_asset,
        100,
        20,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let ftd_500 = rasterize_rgba(
        &ftd_asset,
        100,
        20,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&ftd_0, 100, 5, 10), [255, 0, 0, 255], "dash [0..10] drawn at t=0");
    assert_eq!(
        pixel_at(&ftd_0, 100, 15, 10)[3],
        0,
        "gap [10..20] must stay open under full-span trim"
    );
    assert_eq!(pixel_at(&ftd_500, 100, 5, 10)[3], 0, "dashoffset=10 shifts gap to [0..10]");
    assert_eq!(
        pixel_at(&ftd_500, 100, 15, 10),
        [255, 0, 0, 255],
        "dashoffset=10 shifts dash to [10..20]"
    );

    // 2. Animated skew `sk` (`0 -> 45` hold at frame 15) visibly skews the shape at frame 15+.
    let anim_skew_json = r##"{
        "v": "5.7.4", "fr": 30, "ip": 0, "op": 30, "w": 200, "h": 200,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 30,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [{
                "ty": "gr",
                "it": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [40, 40]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}},
                    {"ty": "tr", "p": {"a": 0, "k": [100, 100]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}, "o": {"a": 0, "k": 100},
                     "sk": {"a": 1, "k": [{"t": 0, "s": [0], "h": 1}, {"t": 15, "s": [45], "h": 1}, {"t": 30, "s": [45]}]},
                     "sa": {"a": 0, "k": 0}}
                ]
            }]
        }]
    }"##;
    let sk_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(anim_skew_json, LottieOptions::default()).unwrap())
            .unwrap();
    let sk_0 = rasterize_rgba(
        &sk_asset,
        200,
        200,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let sk_500 = rasterize_rgba(
        &sk_asset,
        200,
        200,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    // At skew=45°, y=-15 (screen y=85) shifts x by +15 -> rect spans x in [95, 135] so (130, 85) is red; at skew=0° it is empty.
    assert_eq!(
        pixel_at(&sk_0, 200, 130, 85)[3],
        0,
        "unskewed rect at t=0 must not cover (130, 85)"
    );
    assert_eq!(
        pixel_at(&sk_500, 200, 130, 85),
        [255, 0, 0, 255],
        "45-deg skewed rect at t=500ms must cover (130, 85)"
    );

    // 3. Discrete (`h: 1`) PathMorph switching from 2 vertices to 3 vertices.
    let disc_morph_json = r##"{
        "v": "5.7.4", "fr": 30, "ip": 0, "op": 60, "w": 120, "h": 120,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 60,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "sh", "ks": {"a": 1, "k": [
                    {"t": 0, "h": 1, "s": [{"c": false, "v": [[10, 10], [100, 10]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]]}]},
                    {"t": 30, "s": [{"c": false, "v": [[10, 10], [100, 10], [100, 100]], "i": [[0, 0], [0, 0], [0, 0]], "o": [[0, 0], [0, 0], [0, 0]]}]}
                ]}},
                {"ty": "st", "c": {"a": 0, "k": [0, 0, 1, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 6}}
            ]
        }]
    }"##;
    let dm_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(disc_morph_json, LottieOptions::default()).unwrap())
            .unwrap();
    let dm_0 = rasterize_rgba(
        &dm_asset,
        120,
        120,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let dm_1000 = rasterize_rgba(
        &dm_asset,
        120,
        120,
        RenderOptions {
            time_ms: Some(1000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&dm_0, 120, 100, 60)[3], 0, "2-vertex path at t=0 has no vertical leg");
    assert_eq!(
        pixel_at(&dm_1000, 120, 100, 60),
        [0, 0, 255, 255],
        "3-vertex discrete hold at t=1000ms must draw vertical leg"
    );

    // 4. Outer fill (`fl`) applies to preceding subgroup (`gr`) geometry with subgroup transform.
    let outer_fill_gr_json = r##"{
        "v": "5.7.4", "fr": 30, "ip": 0, "op": 30, "w": 100, "h": 100,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 30,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "gr", "it": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [40, 40]}, "r": {"a": 0, "k": 0}},
                    {"ty": "tr", "p": {"a": 0, "k": [60, 50]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}, "o": {"a": 0, "k": 100}}
                ]},
                {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
            ]
        }]
    }"##;
    let ofg_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(outer_fill_gr_json, LottieOptions::default()).unwrap(),
    )
    .unwrap();
    let ofg_px = rasterize_rgba(&ofg_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&ofg_px, 100, 60, 50),
        [255, 0, 0, 255],
        "outer fill must paint subgroup geometry at subgroup transform (60, 50)"
    );
    assert_eq!(
        pixel_at(&ofg_px, 100, 10, 10)[3],
        0,
        "outer fill must respect subgroup transform"
    );

    // 5. Spatial Bezier tangents `to`/`ti` on `ks.p` follow curved arch through (50, 75) at frame 30.
    let spatial_pos_json = r##"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 120, "h": 120,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 60,
            "ks": {
                "o": {"a": 0, "k": 100}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0},
                "p": {"a": 1, "k": [
                    {"t": 0, "s": [10, 10, 0], "e": [110, 10, 0], "to": [0, 100, 0], "ti": [0, 100, 0], "o": {"x": 0.333333, "y": 0.333333}, "i": {"x": 0.666667, "y": 0.666667}},
                    {"t": 60, "s": [110, 10, 0]}
                ]}
            },
            "shapes": [
                {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [14, 14]}, "r": {"a": 0, "k": 0}},
                {"ty": "fl", "c": {"a": 0, "k": [0, 1, 0, 1]}, "o": {"a": 0, "k": 100}}
            ]
        }]
    }"##;
    let sp_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(spatial_pos_json, LottieOptions::default()).unwrap())
            .unwrap();
    let sp_mid = rasterize_rgba(
        &sp_asset,
        120,
        120,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    // P0=(10,10), P1=(10,110), P2=(110,110), P3=(110,10) -> midpoint at s=0.5 is (60, 85).
    assert_eq!(
        pixel_at(&sp_mid, 120, 60, 85),
        [0, 255, 0, 255],
        "spatial Bezier midpoint must pass through (60, 85)"
    );
    assert_eq!(
        pixel_at(&sp_mid, 120, 60, 10)[3],
        0,
        "spatial Bezier must curve away from straight chord (60, 10)"
    );

    // 6. Per-axis Vec2 easing (`o`/`i` arrays with distinct X linear and Y cubic t^3 curves).
    let split_ease_json = r##"{
        "v": "5.7.4", "fr": 60, "ip": 0, "op": 60, "w": 120, "h": 120,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 60,
            "ks": {"o": {"a": 0, "k": 100}, "p": {"a": 0, "k": [10, 10]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
            "shapes": [
                {"ty": "el",
                 "p": {"a": 1, "k": [
                    {"t": 0, "s": [0, 0], "o": {"x": [0.333333, 0.333333], "y": [0.333333, 0]}, "i": {"x": [0.666667, 0.666667], "y": [0.666667, 0]}},
                    {"t": 60, "s": [100, 100]}
                 ]},
                 "s": {"a": 0, "k": [16, 16]}},
                {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
            ]
        }]
    }"##;
    let se_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(split_ease_json, LottieOptions::default()).unwrap())
            .unwrap();
    let se_mid = rasterize_rgba(
        &se_asset,
        120,
        120,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    // At frame 30 (t=0.5): X = 10 + 50 = 60, Y = 10 + 12.5 = 22.5 (NOT 60!).
    assert_eq!(
        pixel_at(&se_mid, 120, 60, 22),
        [255, 0, 0, 255],
        "split Vec2 easing must place ellipse at (60, 22.5)"
    );
    assert_eq!(
        pixel_at(&se_mid, 120, 60, 60)[3],
        0,
        "split Vec2 easing must NOT apply X linear easing to Y axis"
    );

    // 7. Outer even-odd fill across multiple subgroups preserves the inner cutout hole.
    let outer_evenodd_gr_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 30, "w": 100, "h": 100,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 30, "ks": {},
            "shapes": [
                {"ty": "gr", "it": [
                    {"ty": "rc", "p": {"a": 0, "k": [50, 50]}, "s": {"a": 0, "k": [80, 80]}, "r": {"a": 0, "k": 0}},
                    {"ty": "tr"}
                ]},
                {"ty": "gr", "it": [
                    {"ty": "rc", "p": {"a": 0, "k": [50, 50]}, "s": {"a": 0, "k": [40, 40]}, "r": {"a": 0, "k": 0}},
                    {"ty": "tr"}
                ]},
                {"ty": "fl", "r": 2, "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
            ]
        }]
    }"##;
    let oeg_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(outer_evenodd_gr_json, LottieOptions::default()).unwrap(),
    )
    .unwrap();
    let oeg_px = rasterize_rgba(&oeg_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(pixel_at(&oeg_px, 100, 20, 50), [255, 0, 0, 255], "outer ring must be red");
    assert_eq!(
        pixel_at(&oeg_px, 100, 50, 50)[3],
        0,
        "inner even-odd hole across subgroups must stay transparent"
    );

    // 8. Outer `tm` (`m: 2` Individually, 0%..50%) across two subgroups draws one full line and hides the other.
    let outer_m2_gr_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 30, "w": 120, "h": 60,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 30, "ks": {},
            "shapes": [
                {"ty": "gr", "it": [
                    {"ty": "sh", "ks": {"a": 0, "k": {"v": [[10, 15], [110, 15]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]], "c": false}}},
                    {"ty": "tr"}
                ]},
                {"ty": "gr", "it": [
                    {"ty": "sh", "ks": {"a": 0, "k": {"v": [[10, 45], [110, 45]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]], "c": false}}},
                    {"ty": "tr"}
                ]},
                {"ty": "tm", "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 50}, "o": {"a": 0, "k": 0}, "m": 2},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 4}, "lc": 1, "lj": 1}
            ]
        }]
    }"##;
    let om2_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(outer_m2_gr_json, LottieOptions::default()).unwrap())
            .unwrap();
    let om2_px = rasterize_rgba(&om2_asset, 120, 60, RenderOptions::default()).unwrap();
    let line1_a = pixel_at(&om2_px, 120, 90, 15)[3];
    let line2_a = pixel_at(&om2_px, 120, 30, 45)[3];
    assert!(
        (line1_a == 255 && line2_a == 0) || (line1_a == 0 && line2_a == 255),
        "m=2 0..50% across two subgroups must draw one full path and hide the other, got line1={line1_a} line2={line2_a}"
    );

    // 9. Outer zero-span `tm` overrides subgroup with partial local `tm`, hiding both ellipses.
    let local_plus_outer_tm_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 30, "w": 120, "h": 60,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 30, "ks": {},
            "shapes": [
                {"ty": "gr", "it": [
                    {"ty": "el", "p": {"a": 0, "k": [30, 30]}, "s": {"a": 0, "k": [30, 30]}},
                    {"ty": "tm", "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 50}, "o": {"a": 0, "k": 0}, "m": 1},
                    {"ty": "el", "p": {"a": 0, "k": [90, 30]}, "s": {"a": 0, "k": [30, 30]}},
                    {"ty": "tr"}
                ]},
                {"ty": "tm", "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 0}, "o": {"a": 0, "k": 0}, "m": 1},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 4}}
            ]
        }]
    }"##;
    let lpo_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(local_plus_outer_tm_json, LottieOptions::default()).unwrap(),
    )
    .unwrap();
    let lpo_px = rasterize_rgba(&lpo_asset, 120, 60, RenderOptions::default()).unwrap();
    assert!(
        lpo_px.iter().all(|&b| b == 0),
        "outer zero-span trim must hide all shapes inside subgroup even with local trim"
    );
}

#[test]
fn lottie_round20_full_review_regressions() {
    // 1. Explicit `tp` referencing a missing layer `ind` must NOT hijack layer `i - 1`.
    let missing_tp_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 30, "w": 60, "h": 60,
        "layers": [
            {
                "ty": 4, "ind": 1, "ip": 0, "op": 30, "ks": {},
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [15, 30]}, "s": {"a": 0, "k": [20, 20]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [0, 1, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            },
            {
                "ty": 4, "ind": 2, "tt": 1, "tp": 999, "ip": 0, "op": 30, "ks": {},
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [45, 30]}, "s": {"a": 0, "k": [20, 20]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            }
        ]
    }"##;
    let mtp_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(missing_tp_json, LottieOptions::default()).unwrap())
            .unwrap();
    let mtp_px = rasterize_rgba(&mtp_asset, 60, 60, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&mtp_px, 60, 15, 30),
        [0, 255, 0, 255],
        "layer 1 must NOT be consumed as matte when layer 2 has missing explicit tp=999"
    );

    // 2. Static full-span Trim Path on morph-animated path preserves authored stroke dashes.
    let full_trim_morph_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 30, "w": 100, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 30, "ks": {},
            "shapes": [
                {"ty": "sh", "ks": {"a": 1, "k": [
                    {"t": 0, "s": [{"v": [[10, 20], [90, 20]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]], "c": false}]},
                    {"t": 30, "s": [{"v": [[10, 20], [70, 20]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]], "c": false}]}
                ]}},
                {"ty": "tm", "s": {"a": 0, "k": 0}, "e": {"a": 0, "k": 100}, "o": {"a": 0, "k": 0}},
                {"ty": "st", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 6},
                 "d": [{"n": "d", "v": {"a": 0, "k": 10}}, {"n": "g", "v": {"a": 0, "k": 10}}]}
            ]
        }]
    }"##;
    let ftm_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(full_trim_morph_json, LottieOptions::default()).unwrap(),
    )
    .unwrap();
    let ftm_px = rasterize_rgba(
        &ftm_asset,
        100,
        40,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&ftm_px, 100, 15, 20), [255, 0, 0, 255], "first dash must be visible");
    assert_eq!(
        pixel_at(&ftm_px, 100, 25, 20)[3],
        0,
        "gap of authored dash must be preserved under static full-span trim on morph"
    );

    // 3. Hard-stop gradient preserves discontinuity at offset 0.5.
    let hard_stop_grad_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 30, "w": 100, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 30, "ks": {},
            "shapes": [
                {"ty": "rc", "p": {"a": 0, "k": [50, 20]}, "s": {"a": 0, "k": [100, 40]}, "r": {"a": 0, "k": 0}},
                {"ty": "gf", "t": 1, "s": {"a": 0, "k": [0, 20]}, "e": {"a": 0, "k": [100, 20]},
                 "g": {"p": 4, "k": {"a": 0, "k": [
                    0.0, 1, 0, 0,
                    0.5, 1, 0, 0,
                    0.5, 0, 0, 1,
                    1.0, 0, 0, 1
                 ]}}, "o": {"a": 0, "k": 100}}
            ]
        }]
    }"##;
    let hsg_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(hard_stop_grad_json, LottieOptions::default()).unwrap(),
    )
    .unwrap();
    let hsg_px = rasterize_rgba(&hsg_asset, 100, 40, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&hsg_px, 100, 45, 20),
        [255, 0, 0, 255],
        "left of hard stop must be pure red"
    );
    assert_eq!(
        pixel_at(&hsg_px, 100, 55, 20),
        [0, 0, 255, 255],
        "right of hard stop must be pure blue"
    );

    // 4. Radial gradient highlight `h` and `a` shift focal point toward +x.
    let radial_hl_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 30, "w": 100, "h": 100,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 30, "ks": {},
            "shapes": [
                {"ty": "el", "p": {"a": 0, "k": [50, 50]}, "s": {"a": 0, "k": [80, 80]}},
                {"ty": "gf", "t": 2, "s": {"a": 0, "k": [50, 50]}, "e": {"a": 0, "k": [90, 50]},
                 "h": {"a": 0, "k": 75}, "a": {"a": 0, "k": 0},
                 "g": {"p": 2, "k": {"a": 0, "k": [0.0, 1, 1, 1, 1.0, 0, 0, 0]}},
                 "o": {"a": 0, "k": 100}}
            ]
        }]
    }"##;
    let rhl_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(radial_hl_json, LottieOptions::default()).unwrap())
            .unwrap();
    let rhl_px = rasterize_rgba(&rhl_asset, 100, 100, RenderOptions::default()).unwrap();
    // Focal point is at (50 + 0.75 * 40, 50) = (80, 50), so (80, 50) must be much brighter than (20, 50).
    let bright_r = pixel_at(&rhl_px, 100, 80, 50)[0];
    let dark_r = pixel_at(&rhl_px, 100, 20, 50)[0];
    assert!(
        bright_r > 230 && dark_r < 120,
        "radial highlight h=75 must brighten (80,50)={bright_r} over (20,50)={dark_r}"
    );

    // 5. Spatial Bezier `ks.p` with 10 curved segments (>7) still curves on the 10th segment.
    let mut kfs_json = Vec::new();
    for i in 0..=10 {
        let t = i * 10;
        let x = 10 + i * 10;
        kfs_json.push(format!(
            r#"{{"t": {t}, "s": [{x}, 50], "to": [0, -35], "ti": [0, -35], "o": {{"x": [0.4], "y": [0.0]}}, "i": {{"x": [0.6], "y": [1.0]}}}}"#
        ));
    }
    let spatial10_json = format!(
        r##"{{
            "v": "5.12.2", "fr": 100, "ip": 0, "op": 100, "w": 130, "h": 100,
            "layers": [{{
                "ty": 4, "ind": 1, "ip": 0, "op": 100,
                "ks": {{"p": {{"a": 1, "k": [{}]}}}},
                "shapes": [
                    {{"ty": "rc", "p": {{"a": 0, "k": [0, 0]}}, "s": {{"a": 0, "k": [10, 10]}}, "r": {{"a": 0, "k": 0}}}},
                    {{"ty": "fl", "c": {{"a": 0, "k": [1, 0, 0, 1]}}, "o": {{"a": 0, "k": 100}}}}
                ]
            }}]
        }}"##,
        kfs_json.join(",")
    );
    let sp10_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(&spatial10_json, LottieOptions::default()).unwrap())
            .unwrap();
    // At t=950ms (midpoint of 10th segment, frame 95), spatial cubic arcs upward around y ≈ 24 (not y=50 chord).
    let sp10_px = rasterize_rgba(
        &sp10_asset,
        130,
        100,
        RenderOptions {
            time_ms: Some(950),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&sp10_px, 130, 105, 24),
        [255, 0, 0, 255],
        "10th spatial arc must curve upward through y=24"
    );
    assert_eq!(
        pixel_at(&sp10_px, 130, 105, 50)[3],
        0,
        "10th spatial arc must not collapse to chord y=50"
    );

    // 6. Mixed discrete + continuous `sh` PathMorph (3-vert -> hold -> 4-vert -> linear morph).
    let mixed_morph_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 30, "w": 100, "h": 100,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 30, "ks": {},
            "shapes": [
                {"ty": "sh", "ks": {"a": 1, "k": [
                    {"t": 0, "h": 1, "s": [{"v": [[10, 10], [30, 10], [20, 30]], "i": [[0,0],[0,0],[0,0]], "o": [[0,0],[0,0],[0,0]], "c": true}]},
                    {"t": 15, "s": [{"v": [[50, 50], [70, 50], [70, 70], [50, 70]], "i": [[0,0],[0,0],[0,0],[0,0]], "o": [[0,0],[0,0],[0,0],[0,0]], "c": true}]},
                    {"t": 30, "s": [{"v": [[50, 50], [90, 50], [90, 90], [50, 90]], "i": [[0,0],[0,0],[0,0],[0,0]], "o": [[0,0],[0,0],[0,0],[0,0]], "c": true}]}
                ]}},
                {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
            ]
        }]
    }"##;
    let mm_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(mixed_morph_json, LottieOptions::default()).unwrap())
            .unwrap();
    let mm_t0 = rasterize_rgba(
        &mm_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(200),
            ..Default::default()
        },
    )
    .unwrap();
    let mm_t750 = rasterize_rgba(
        &mm_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(750),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&mm_t0, 100, 20, 15),
        [255, 0, 0, 255],
        "discrete hold keeps triangle at t=200ms"
    );
    assert_eq!(pixel_at(&mm_t0, 100, 60, 60)[3], 0);
    // At t=750ms (halfway between 15 and 30), quad has expanded to [50..80, 50..80].
    assert_eq!(
        pixel_at(&mm_t750, 100, 75, 75),
        [255, 0, 0, 255],
        "linear morph expands 4-vert quad to x=75 at t=750ms"
    );
    assert_eq!(pixel_at(&mm_t750, 100, 85, 85)[3], 0, "quad must not reach x=85 yet at t=750ms");

    // 7. Animated `sr` polystar (outer radius grows from 10 to 40 and points change 3 -> 6).
    let anim_sr_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 30, "w": 100, "h": 100,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 30, "ks": {},
            "shapes": [
                {"ty": "sr", "sy": 2,
                 "pt": {"a": 1, "k": [{"t": 0, "s": [3]}, {"t": 30, "s": [6]}]},
                 "p": {"a": 0, "k": [50, 50]},
                 "r": {"a": 0, "k": 0},
                 "or": {"a": 1, "k": [{"t": 0, "s": [10]}, {"t": 30, "s": [40]}]}},
                {"ty": "fl", "c": {"a": 0, "k": [0, 0, 1, 1]}, "o": {"a": 0, "k": 100}}
            ]
        }]
    }"##;
    let sr_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(anim_sr_json, LottieOptions::default()).unwrap())
            .unwrap();
    let sr_t0 = rasterize_rgba(
        &sr_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let sr_t900 = rasterize_rgba(
        &sr_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(900),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&sr_t0, 100, 50, 50), [0, 0, 255, 255], "polystar center filled at t=0");
    assert_eq!(
        pixel_at(&sr_t0, 100, 50, 20)[3],
        0,
        "polystar radius=10 does not reach y=20 at t=0"
    );
    assert_eq!(
        pixel_at(&sr_t900, 100, 50, 20),
        [0, 0, 255, 255],
        "animated polystar radius~37 reaches y=20 at t=900ms"
    );

    // 8. Rapid linear 0..180 deg polystar rotation inside a short 2% window must not collapse at midpoint.
    let fast_rot_sr_json = r##"{
        "v": "5.12.2", "fr": 100, "ip": 0, "op": 100, "w": 100, "h": 100,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 100, "ks": {},
            "shapes": [
                {"ty": "sr", "sy": 2,
                 "pt": {"a": 0, "k": 4},
                 "p": {"a": 0, "k": [50, 50]},
                 "r": {"a": 1, "k": [{"t": 0, "s": [0]}, {"t": 2, "s": [180]}]},
                 "or": {"a": 0, "k": 30}},
                {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
            ]
        }]
    }"##;
    let fr_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(fast_rot_sr_json, LottieOptions::default()).unwrap())
            .unwrap();
    // At t=10ms (frame 1 = 90 deg midpoint), square must still span radius 30 without collapsing to center.
    let fr_mid = rasterize_rgba(
        &fr_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(10),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&fr_mid, 100, 50, 25),
        [255, 0, 0, 255],
        "rapid 0..180 deg polystar rotation must not shrink at 90 deg midpoint"
    );
}

#[test]
fn lottie_round21_unified_pipeline_and_aot_expressions() {
    // 1. Gradient stroke (`gs`) with animated dashes (`d`).
    let gs_dash_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 30, "w": 120, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 30, "ks": {},
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"v": [[10, 20], [110, 20]], "i": [[0, 0], [0, 0]], "o": [[0, 0], [0, 0]], "c": false}}},
                {"ty": "gs", "t": 1, "s": {"a": 0, "k": [10, 20]}, "e": {"a": 0, "k": [110, 20]},
                 "g": {"p": 2, "k": {"a": 0, "k": [0.0, 1, 0, 0, 1.0, 0, 0, 1]}},
                 "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 8}, "lc": 1, "lj": 1,
                 "d": [
                    {"n": "d", "v": {"a": 1, "k": [{"t": 0, "s": [10]}, {"t": 30, "s": [30]}]}},
                    {"n": "g", "v": {"a": 0, "k": 20}}
                 ]}
            ]
        }]
    }"##;
    let gs_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(
            gs_dash_json,
            LottieOptions {
                loops: false,
                ..Default::default()
            },
        )
        .unwrap(),
    )
    .unwrap();
    let gs_t0 = rasterize_rgba(
        &gs_asset,
        120,
        40,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let gs_t1 = rasterize_rgba(
        &gs_asset,
        120,
        40,
        RenderOptions {
            time_ms: Some(1000),
            ..Default::default()
        },
    )
    .unwrap();
    // At t=0: dash=10, gap=20 => x=15 is painted, x=25 is gap (transparent).
    assert!(pixel_at(&gs_t0, 120, 15, 20)[3] == 255, "gs dash at t=0 must paint x=15");
    assert_eq!(pixel_at(&gs_t0, 120, 25, 20)[3], 0, "gs gap at t=0 must leave x=25 transparent");
    // At t=1000ms: dash=30, gap=20 => x=10..40 is painted, so x=35 is now opaque!
    assert!(
        pixel_at(&gs_t1, 120, 35, 20)[3] == 255,
        "animated gs dash=30 at t=1s must paint x=35"
    );
    assert_eq!(
        pixel_at(&gs_t1, 120, 48, 20)[3],
        0,
        "animated gs gap at t=1s must leave x=48 transparent"
    );

    // 2. Ellipse width crossing zero (-100 -> 100) must have radius == 0 at midpoint (not 25).
    let zero_cross_el_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 30, "w": 120, "h": 120,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 30, "ks": {},
            "shapes": [
                {"ty": "el", "p": {"a": 0, "k": [60, 60]},
                 "s": {"a": 1, "k": [{"t": 0, "s": [-100, 40]}, {"t": 30, "s": [100, 40]}]}},
                {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
            ]
        }]
    }"##;
    let zce_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(
            zero_cross_el_json,
            LottieOptions {
                loops: false,
                ..Default::default()
            },
        )
        .unwrap(),
    )
    .unwrap();
    let zce_mid = rasterize_rgba(
        &zce_asset,
        120,
        120,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&zce_mid, 120, 60, 60)[3],
        0,
        "ellipse crossing -100 -> 100 must have zero width at midpoint"
    );
    let zce_end = rasterize_rgba(
        &zce_asset,
        120,
        120,
        RenderOptions {
            time_ms: Some(1000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&zce_end, 120, 95, 60),
        [255, 0, 0, 255],
        "ellipse reaches rx=50 at t=1s"
    );

    // 3. Nested Track Matte (layer 1 mattes layer 2; layer 2 mattes layer 3).
    let nested_matte_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 30, "w": 100, "h": 100,
        "layers": [
            {
                "ty": 4, "ind": 1, "td": 1, "ip": 0, "op": 30, "ks": {},
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [30, 50]}, "s": {"a": 0, "k": [60, 100]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 1, 1, 1]}, "o": {"a": 0, "k": 100}}
                ]
            },
            {
                "ty": 4, "ind": 2, "td": 1, "tt": 1, "ip": 0, "op": 30, "ks": {},
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [50, 50]}, "s": {"a": 0, "k": [60, 100]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 1, 1, 1]}, "o": {"a": 0, "k": 100}}
                ]
            },
            {
                "ty": 4, "ind": 3, "tt": 1, "ip": 0, "op": 30, "ks": {},
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [50, 50]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            }
        ]
    }"##;
    let nm_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(nested_matte_json, LottieOptions::default()).unwrap())
            .unwrap();
    let nm_px = rasterize_rgba(&nm_asset, 100, 100, RenderOptions::default()).unwrap();
    // Layer 1 covers x=[0..60], Layer 2 covers x=[20..80]; intersection is x=[20..60].
    assert_eq!(
        pixel_at(&nm_px, 100, 10, 50)[3],
        0,
        "x=10 outside layer 2 matte must be transparent"
    );
    assert_eq!(
        pixel_at(&nm_px, 100, 40, 50),
        [255, 0, 0, 255],
        "x=40 inside both mattes must be red"
    );
    assert_eq!(
        pixel_at(&nm_px, 100, 70, 50)[3],
        0,
        "x=70 outside layer 1 matte must be transparent"
    );

    // 4. Gradient with >MAX_STOPS (1024) merged RGB+alpha stops preserves the 1.0 endpoint stop color (blue).
    let mut grad_k = Vec::new();
    let stop_n = 700usize;
    for i in 0..stop_n {
        let off = i as f32 / (stop_n - 1) as f32;
        let is_blue = off >= 0.95;
        let r = if is_blue { 0.0 } else { 1.0 };
        let b = if is_blue { 1.0 } else { 0.0 };
        grad_k.extend_from_slice(&[off, r, 0.0, b]);
    }
    // Add 500 staggered alpha stops so merged `offsets.len()` exceeds `MAX_STOPS` (1024).
    for i in 0..500usize {
        let off = ((i as f32) + 0.37) / 500.0;
        grad_k.extend_from_slice(&[off.clamp(0.0, 1.0), 1.0]);
    }
    let many_stops_json = serde_json::json!({
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 30, "w": 100, "h": 20,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 30, "ks": {},
            "shapes": [
                {"ty": "rc", "p": {"a": 0, "k": [50, 10]}, "s": {"a": 0, "k": [100, 20]}, "r": {"a": 0, "k": 0}},
                {"ty": "gf", "t": 1, "s": {"a": 0, "k": [0, 10]}, "e": {"a": 0, "k": [100, 10]},
                 "g": {"p": stop_n, "k": {"a": 0, "k": grad_k}}, "o": {"a": 0, "k": 100}}
            ]
        }]
    })
    .to_string();
    let ms_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(&many_stops_json, LottieOptions::default()).unwrap())
            .unwrap();
    let ms_px = rasterize_rgba(&ms_asset, 100, 20, RenderOptions::default()).unwrap();
    assert_eq!(pixel_at(&ms_px, 100, 0, 10), [255, 0, 0, 255], "start stop must stay red");
    assert!(
        pixel_at(&ms_px, 100, 99, 10)[2] > 200,
        "final endpoint stop (1.0) must preserve blue even when >MAX_STOPS"
    );

    // 5. AOT Lottie JS Expressions:
    // 5a. `time * 360` rotation expression (`r.x`) rotates an off-center rect from right (+x) at t=0 to bottom (+y) at t=250ms.
    let expr_rot_json = r##"{
        "v": "5.12.2", "fr": 60, "ip": 0, "op": 60, "w": 100, "h": 100,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 60,
            "ks": {
                "p": {"a": 0, "k": [50, 50]},
                "r": {"a": 0, "k": 0, "x": "time * 360"}
            },
            "shapes": [
                {"ty": "rc", "p": {"a": 0, "k": [30, 0]}, "s": {"a": 0, "k": [16, 16]}, "r": {"a": 0, "k": 0}},
                {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
            ]
        }]
    }"##;
    let er_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(expr_rot_json, LottieOptions::default()).unwrap())
            .unwrap();
    let er_t0 = rasterize_rgba(
        &er_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let er_t250 = rasterize_rgba(
        &er_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(250),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&er_t0, 100, 80, 50),
        [255, 0, 0, 255],
        "t=0 at 0 deg must be at (80,50)"
    );
    assert_eq!(
        pixel_at(&er_t250, 100, 50, 80),
        [255, 0, 0, 255],
        "t=250ms at 90 deg must rotate to (50,80)"
    );

    // 5b. `loopOut("pingpong")` bounces position 20 -> 80 -> 20 across 0..2s.
    let expr_loop_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 60, "w": 100, "h": 40,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 60,
            "ks": {
                "p": {
                    "a": 1,
                    "k": [
                        {"t": 0, "s": [20, 20]},
                        {"t": 30, "s": [80, 20]}
                    ],
                    "x": "loopOut('pingpong')"
                }
            },
            "shapes": [
                {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [14, 14]}, "r": {"a": 0, "k": 0}},
                {"ty": "fl", "c": {"a": 0, "k": [0, 1, 0, 1]}, "o": {"a": 0, "k": 100}}
            ]
        }]
    }"##;
    let el_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(
            expr_loop_json,
            LottieOptions {
                loops: false,
                ..Default::default()
            },
        )
        .unwrap(),
    )
    .unwrap();
    let el_t1000 = rasterize_rgba(
        &el_asset,
        100,
        40,
        RenderOptions {
            time_ms: Some(1000),
            ..Default::default()
        },
    )
    .unwrap();
    let el_t1500 = rasterize_rgba(
        &el_asset,
        100,
        40,
        RenderOptions {
            time_ms: Some(1500),
            ..Default::default()
        },
    )
    .unwrap();
    let el_t2000 = rasterize_rgba(
        &el_asset,
        100,
        40,
        RenderOptions {
            time_ms: Some(2000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&el_t1000, 100, 80, 20),
        [0, 255, 0, 255],
        "pingpong reaches x=80 at t=1s"
    );
    assert_eq!(
        pixel_at(&el_t1500, 100, 50, 20),
        [0, 255, 0, 255],
        "pingpong bounces back through x=50 at t=1.5s"
    );
    assert_eq!(
        pixel_at(&el_t2000, 100, 20, 20),
        [0, 255, 0, 255],
        "pingpong returns to x=20 at t=2s"
    );

    // 5c. `wiggle(2, 20)` produces deterministic motion away from rest position [50, 50].
    let expr_wiggle_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 30, "w": 100, "h": 100,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 30,
            "ks": {
                "p": {"a": 0, "k": [50, 50], "x": "wiggle(2, 20)"}
            },
            "shapes": [
                {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [10, 10]}, "r": {"a": 0, "k": 0}},
                {"ty": "fl", "c": {"a": 0, "k": [0, 0, 1, 1]}, "o": {"a": 0, "k": 100}}
            ]
        }]
    }"##;
    let wig_b1 = compile_lottie_to_bytes(expr_wiggle_json, LottieOptions::default()).unwrap();
    let wig_b2 = compile_lottie_to_bytes(expr_wiggle_json, LottieOptions::default()).unwrap();
    assert_eq!(
        wig_b1, wig_b2,
        "AOT wiggle() must be bit-identical deterministic across compilations"
    );
    let wig_asset = CompiledAsset::decode(&wig_b1).unwrap();
    let wig_t0 = rasterize_rgba(
        &wig_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let wig_t500 = rasterize_rgba(
        &wig_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_ne!(wig_t0, wig_t500, "wiggle(2, 20) must animate position over time");

    // 5d. Bodymovin `$bm_rt = mul(value, 2);` + cross-layer `thisComp.layer("Ctrl").effect("Slider")("Slider")`.
    let expr_bm_and_ctrl_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 30, "w": 100, "h": 100,
        "layers": [
            {
                "ty": 3, "ind": 1, "nm": "Ctrl", "ip": 0, "op": 30, "ks": {},
                "ef": [{
                    "ty": 5, "nm": "Slider",
                    "ef": [{
                        "ty": 0, "nm": "Slider",
                        "v": {"a": 1, "k": [{"t": 0, "s": [0]}, {"t": 30, "s": [100]}]}
                    }]
                }]
            },
            {
                "ty": 4, "ind": 2, "nm": "Box", "ip": 0, "op": 30,
                "ks": {
                    "p": {"a": 0, "k": [50, 50]},
                    "s": {"a": 0, "k": [100, 100], "x": "var $bm_rt; $bm_rt = mul(value, 2);"},
                    "o": {"a": 0, "k": 100, "x": "thisComp.layer('Ctrl').effect('Slider')('Slider')"}
                },
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [20, 20]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            }
        ]
    }"##;
    let bc_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(
            expr_bm_and_ctrl_json,
            LottieOptions {
                loops: false,
                ..Default::default()
            },
        )
        .unwrap(),
    )
    .unwrap();
    let bc_t0 = rasterize_rgba(
        &bc_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let bc_t1 = rasterize_rgba(
        &bc_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(1000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&bc_t0, 100, 50, 50)[3], 0, "Ctrl slider=0 at t=0 hides Box");
    // Scale doubled 20x20 -> 40x40 centered at (50,50) => covers [30..70, 30..70].
    assert_eq!(
        pixel_at(&bc_t1, 100, 68, 50),
        [255, 0, 0, 255],
        "$bm_rt=mul(value,2) scales box to x=68 and slider=100 makes it opaque"
    );

    // 5e. Infinite loop in expression hits Boa RuntimeLimits and returns CompileError cleanly without hanging.
    let expr_inf_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 30, "w": 64, "h": 64,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 30,
            "ks": {"r": {"a": 0, "k": 0, "x": "while (true) {}"}},
            "shapes": [
                {"ty": "rc", "p": {"a": 0, "k": [32, 32]}, "s": {"a": 0, "k": [20, 20]}, "r": {"a": 0, "k": 0}},
                {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
            ]
        }]
    }"##;
    assert!(
        compile_lottie_to_bytes(expr_inf_json, LottieOptions::default()).is_err(),
        "infinite loop in Lottie JS expression must fail cleanly with CompileError"
    );

    // 5f. Post-fix review regressions in `lottie_expr.rs`:
    // - `const`/`let` across multi-frame expressions
    // - Global var isolation across properties/layers
    // - Cross-layer reference observing another layer's expression-baked value
    // - Precomp using its own `w`/`h` and local time window
    // - `seedRandom(seed, false)` varying over time vs `timeless=true` staying constant
    // - Multi-axis independent cubic easing inside `valueAtTime(time)`
    let expr_review_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 30, "w": 200, "h": 100,
        "assets": [{
            "id": "pre1", "w": 80, "h": 40,
            "layers": [{
                "ty": 4, "ind": 1, "ip": 0, "op": 30,
                "ks": {
                    "p": {"a": 0, "k": [0, 0], "x": "const cx = thisComp.width / 2; [cx, 20];"}
                },
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [12, 12]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [0, 1, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            }]
        }],
        "layers": [
            {
                "ty": 0, "ind": 1, "refId": "pre1", "ip": 0, "op": 30, "w": 80, "h": 40,
                "ks": {"p": {"a": 0, "k": [0, 0]}}
            },
            {
                "ty": 4, "ind": 2, "nm": "Src", "ip": 0, "op": 30,
                "ks": {
                    "p": {"a": 0, "k": [140, 20]},
                    "r": {"a": 0, "k": 15, "x": "var leaked = 99; value * 3;"}
                },
                "shapes": []
            },
            {
                "ty": 4, "ind": 3, "nm": "Dst", "ip": 0, "op": 30,
                "ks": {
                    "p": {
                        "a": 0,
                        "k": [0, 70],
                        "x": "const isolated = (typeof leaked === 'undefined') ? 1 : 0; [thisComp.layer('Src').transform.rotation.value * isolated, 70];"
                    }
                },
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [12, 12]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            }
        ]
    }"##;
    let rev_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(
            expr_review_json,
            LottieOptions {
                loops: false,
                ..Default::default()
            },
        )
        .unwrap(),
    )
    .unwrap();
    let rev_px = rasterize_rgba(
        &rev_asset,
        200,
        100,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    // Precomp width is 80 -> cx = 40 (NOT root 200/2 = 100).
    assert_eq!(
        pixel_at(&rev_px, 200, 40, 20),
        [0, 255, 0, 255],
        "precomp thisComp.width/2 must use precomp width 80 -> x=40"
    );
    assert_eq!(pixel_at(&rev_px, 200, 100, 20)[3], 0, "precomp must not use root width 200");
    // Src rotation = 15 * 3 = 45, and `leaked` must be undefined in Dst -> isolated = 1 -> Dst at (45, 70).
    assert_eq!(
        pixel_at(&rev_px, 200, 45, 70),
        [255, 0, 0, 255],
        "Dst must see Src baked rotation 45 and not leaked var"
    );

    // 5g. `seedRandom(42, false)` varies per frame; `seedRandom(42, true)` stays constant;
    // multi-axis cubic easing in `valueAtTime(time)` preserves independent Y easing.
    let rand_and_axis_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 30, "w": 120, "h": 120,
        "layers": [
            {
                "ty": 4, "ind": 1, "ip": 0, "op": 30,
                "ks": {
                    "p": {"a": 0, "k": [0, 10], "x": "seedRandom(42, false); [10 + random(0, 80), 10];"}
                },
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [8, 8]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            },
            {
                "ty": 4, "ind": 2, "ip": 0, "op": 30,
                "ks": {
                    "p": {
                        "a": 1,
                        "k": [
                            {"t": 0, "s": [10, 10], "o": {"x": [0.333333, 0.333333], "y": [0.333333, 0.0]}, "i": {"x": [0.666667, 0.666667], "y": [0.666667, 0.0]}},
                            {"t": 30, "s": [110, 110]}
                        ],
                        "x": "valueAtTime(time)"
                    }
                },
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [10, 10]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [0, 0, 1, 1]}, "o": {"a": 0, "k": 100}}
                ]
            }
        ]
    }"##;
    let ra_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(
            rand_and_axis_json,
            LottieOptions {
                loops: false,
                ..Default::default()
            },
        )
        .unwrap(),
    )
    .unwrap();
    let ra_t0 = rasterize_rgba(
        &ra_asset,
        120,
        120,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let ra_t500 = rasterize_rgba(
        &ra_asset,
        120,
        120,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    // Layer 1 (red row y=10) must differ between t=0 and t=500ms because timeless=false.
    assert_ne!(
        &ra_t0[10 * 120 * 4..11 * 120 * 4],
        &ra_t500[10 * 120 * 4..11 * 120 * 4],
        "seedRandom(42, false) must vary across frames"
    );
    // Layer 2 (blue) at midpoint t=500ms: X eases linearly to ~60, Y eases cubically to ~22.5 (NOT ~60).
    assert_eq!(
        pixel_at(&ra_t500, 120, 60, 22),
        [0, 0, 255, 255],
        "independent Y cubic easing must place blue box near (60, 22)"
    );
    assert_eq!(
        pixel_at(&ra_t500, 120, 60, 60)[3],
        0,
        "blue box must not fall on linear diagonal (60, 60)"
    );

    // 5h. Multi-hop cross-layer chain (`A -> B -> C` declared in reverse order A, B, C) AND per-frame
    // `var` isolation (`var n = (typeof n === 'undefined' ? 0 : n) + 1; n;` stays constant `1`).
    let chain_and_var_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 30, "w": 120, "h": 60,
        "layers": [
            {
                "ty": 4, "ind": 1, "nm": "A", "ip": 0, "op": 30,
                "ks": {
                    "p": {"a": 0, "k": [0, 30], "x": "var n = (typeof n === 'undefined' ? 0 : n) + 1; [thisComp.layer('B').transform.rotation.value * n, 30];"}
                },
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [10, 10]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            },
            {
                "ty": 4, "ind": 2, "nm": "B", "ip": 0, "op": 30,
                "ks": {"r": {"a": 0, "k": 0, "x": "thisComp.layer('C').transform.rotation.value + 30"}},
                "shapes": []
            },
            {
                "ty": 4, "ind": 3, "nm": "C", "ip": 0, "op": 30,
                "ks": {"r": {"a": 0, "k": 20, "x": "value * 2"}},
                "shapes": []
            }
        ]
    }"##;
    let cv_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(
            chain_and_var_json,
            LottieOptions {
                loops: false,
                ..Default::default()
            },
        )
        .unwrap(),
    )
    .unwrap();
    // C = 20 * 2 = 40; B = C + 30 = 70; A = B * n = 70 * 1 = 70 at ALL frames (n never increments across frames).
    let cv_t0 = rasterize_rgba(
        &cv_asset,
        120,
        60,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let cv_t500 = rasterize_rgba(
        &cv_asset,
        120,
        60,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&cv_t0, 120, 70, 30),
        [255, 0, 0, 255],
        "3-hop chain A->B->C must resolve to x=70 at t=0"
    );
    assert_eq!(
        pixel_at(&cv_t500, 120, 70, 30),
        [255, 0, 0, 255],
        "per-frame var isolation keeps n=1 and x=70 at t=500ms"
    );
}

#[test]
fn lottie_round22_full_review_p1_p2_regressions() {
    // 1. Legacy 0..255 RGB `[255, 1, 0]` scales all three channels together (`#FF0100`, not `#FFFF00`).
    // 2. Forward layer visibility `[ip=1, op=4]` at 30fps uses `round` (`33ms` visible, `133ms` hidden).
    let color_and_vis_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 30, "w": 60, "h": 40,
        "layers": [
            {
                "ty": 4, "ind": 1, "ip": 0, "op": 30,
                "ks": {"p": {"a": 0, "k": [15, 20]}},
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [20, 20]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [255, 1, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            },
            {
                "ty": 4, "ind": 2, "ip": 1, "op": 4,
                "ks": {"p": {"a": 0, "k": [45, 20]}},
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [20, 20]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [0, 1, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            }
        ]
    }"##;
    let cv_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(
            color_and_vis_json,
            LottieOptions {
                loops: false,
                ..Default::default()
            },
        )
        .unwrap(),
    )
    .unwrap();
    let cv_t33 = rasterize_rgba(
        &cv_asset,
        60,
        40,
        RenderOptions {
            time_ms: Some(33),
            ..Default::default()
        },
    )
    .unwrap();
    let cv_t133 = rasterize_rgba(
        &cv_asset,
        60,
        40,
        RenderOptions {
            time_ms: Some(133),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&cv_t33, 60, 15, 20),
        [255, 1, 0, 255],
        "legacy [255, 1, 0] must render #FF0100, not #FFFF00"
    );
    assert_eq!(
        pixel_at(&cv_t33, 60, 45, 20),
        [0, 255, 0, 255],
        "forward visibility ip=1 at 30fps must be visible at round(33.33ms)=33ms"
    );
    assert_eq!(
        pixel_at(&cv_t133, 60, 45, 20)[3],
        0,
        "forward visibility op=4 at 30fps must be hidden at round(133.33ms)=133ms"
    );

    // 3. Intra-layer dependency: `o` reads `thisLayer.rotation.value` baked from `r` expression `45`.
    // 4. Separated position `p: { s: true, x, y }` read by `thisLayer.position.value[0]`.
    // 5. Spatial Bezier (`to`/`ti`) evaluated faithfully inside identity expression `"value"`.
    let intra_split_spatial_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 30, "w": 160, "h": 120,
        "layers": [
            {
                "ty": 4, "ind": 1, "nm": "Intra", "ip": 0, "op": 30,
                "ks": {
                    "p": {"a": 0, "k": [20, 20]},
                    "o": {"a": 0, "k": 0, "x": "thisLayer.rotation.value"},
                    "r": {"a": 0, "k": 0, "x": "45"}
                },
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [20, 20]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            },
            {
                "ty": 4, "ind": 2, "nm": "SplitPos", "ip": 0, "op": 30,
                "ks": {
                    "p": {
                        "s": true,
                        "x": {"a": 0, "k": 120},
                        "y": {"a": 0, "k": 20}
                    },
                    "o": {"a": 0, "k": 0, "x": "thisLayer.position.value[0] / 2"}
                },
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [20, 20]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [0, 1, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            },
            {
                "ty": 4, "ind": 3, "nm": "Spatial", "ip": 0, "op": 30,
                "ks": {
                    "p": {
                        "a": 1,
                        "k": [
                            {"t": 0, "s": [10, 20], "to": [0, 100], "ti": [0, 100]},
                            {"t": 30, "s": [90, 20]}
                        ],
                        "x": "value"
                    }
                },
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [12, 12]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [0, 0, 1, 1]}, "o": {"a": 0, "k": 100}}
                ]
            }
        ]
    }"##;
    let iss_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(
            intra_split_spatial_json,
            LottieOptions {
                loops: false,
                ..Default::default()
            },
        )
        .unwrap(),
    )
    .unwrap();
    let iss_mid = rasterize_rgba(
        &iss_asset,
        160,
        120,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    let intra_a = pixel_at(&iss_mid, 160, 20, 20)[3];
    assert!(
        (intra_a as i32 - 115).abs() <= 4,
        "same-layer o reading baked r=45 must produce ~45% alpha (115), got {intra_a}"
    );
    let split_a = pixel_at(&iss_mid, 160, 120, 20)[3];
    assert!(
        (split_a as i32 - 153).abs() <= 4,
        "separated position x=120 -> o=60% alpha (~153), got {split_a}"
    );
    // Spatial Bezier P0=(10,20), C1=(10,120), C2=(90,120), P1=(90,20): midpoint at t=0.5 is (50, 95), NOT straight line (50, 20).
    assert_eq!(
        pixel_at(&iss_mid, 160, 50, 95),
        [0, 0, 255, 255],
        "spatial Bezier curve midpoint must pass through (50, 95)"
    );
    assert_eq!(
        pixel_at(&iss_mid, 160, 50, 20)[3],
        0,
        "spatial Bezier curve must not fall on straight chord (50, 20)"
    );

    // 6. Whitespace before `(` in `thisComp.layer (2)` + cross-layer `numKeys`/`key()` preserving original unsimplified keyframes
    //    + `/* $bm_rt */ 75` comment + static single-element `[10]` scalar arithmetic.
    let expr_edge_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 30, "w": 160, "h": 120,
        "layers": [
            {
                "ty": 4, "ind": 1, "nm": "Reader", "ip": 0, "op": 30,
                "ks": {
                    "p": {
                        "a": 0, "k": [0, 20],
                        "x": "var r = thisComp.layer (2).rotation; [r.numKeys * 10 + r.key(2).value, 20];"
                    },
                    "o": {"a": 0, "k": 10, "x": "/* $bm_rt */ 80"}
                },
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [14, 14]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            },
            {
                "ty": 4, "ind": 2, "nm": "CollinearSrc", "ip": 0, "op": 30,
                "ks": {
                    "r": {
                        "a": 1,
                        "k": [
                            {"t": 0, "s": [0]},
                            {"t": 15, "s": [45]},
                            {"t": 30, "s": [90]}
                        ],
                        "x": "value"
                    }
                },
                "shapes": []
            },
            {
                "ty": 4, "ind": 3, "nm": "ScalarArr", "ip": 0, "op": 30,
                "ks": {
                    "p": {"a": 0, "k": [100, 80]},
                    "o": {"a": 0, "k": [40], "x": "value + 20"}
                },
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [20, 20]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [0, 0, 1, 1]}, "o": {"a": 0, "k": 100}}
                ]
            }
        ]
    }"##;
    let ee_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(
            expr_edge_json,
            LottieOptions {
                loops: false,
                ..Default::default()
            },
        )
        .unwrap(),
    )
    .unwrap();
    let ee_mid = rasterize_rgba(
        &ee_asset,
        160,
        120,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    // Reader: r.numKeys == 3, r.key(2).value == 45 -> x = 3 * 10 + 45 = 75; opacity = 80% (~204).
    let reader_px = pixel_at(&ee_mid, 160, 75, 20);
    assert_eq!(reader_px[0], 255, "Reader must land at x=75 from numKeys=3 and key(2)=45");
    assert!(
        (reader_px[3] as i32 - 204).abs() <= 4,
        "/* $bm_rt */ 80 must evaluate to 80% alpha (~204), got {}",
        reader_px[3]
    );
    // ScalarArr: static [40] + 20 = 60% alpha (~153), not "4020" -> 100% (255).
    let scalar_a = pixel_at(&ee_mid, 160, 100, 80)[3];
    assert!(
        (scalar_a as i32 - 153).abs() <= 4,
        "static single-element [40] + 20 must yield 60% alpha (~153), got {scalar_a}"
    );

    // 7. Separated position `key()` / `nearestKey()` / `numKeys` merges X and Y keyframe timestamps
    //    (static X + animated Y with 2 keyframes at t=1s, t=2s -> key(2).time == 2, nearestKey(1.9).time == 2).
    let split_keys_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 60, "w": 120, "h": 60,
        "layers": [
            {
                "ty": 4, "ind": 1, "nm": "Reader", "ip": 0, "op": 60,
                "ks": {
                    "p": {
                        "a": 0, "k": [0, 30],
                        "x": "var p = thisComp.layer('Target').position; [p.key(2).time * 20 + p.nearestKey(1.9).value[1], 30];"
                    }
                },
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [14, 14]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            },
            {
                "ty": 4, "ind": 2, "nm": "Target", "ip": 0, "op": 60,
                "ks": {
                    "p": {
                        "s": true,
                        "x": {"a": 0, "k": 10},
                        "y": {"a": 1, "k": [{"t": 30, "s": [20]}, {"t": 60, "s": [40]}]}
                    }
                },
                "shapes": []
            }
        ]
    }"##;
    let sk_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(
            split_keys_json,
            LottieOptions {
                loops: false,
                ..Default::default()
            },
        )
        .unwrap(),
    )
    .unwrap();
    let sk_px = rasterize_rgba(
        &sk_asset,
        120,
        60,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    // key(2).time = 2.0, nearestKey(1.9).value[1] = 40 -> x = 2 * 20 + 40 = 80.
    assert_eq!(
        pixel_at(&sk_px, 120, 80, 30),
        [255, 0, 0, 255],
        "separated position key(2).time & nearestKey(1.9) must use merged Y keyframe times"
    );
}

#[test]
fn lottie_round23_full_review_p1_p2_regressions() {
    use vecanim_compiler::CompileError;
    use vecanim_ir::{IrGeom, IrNode, IrPathCmd, IrPayload, MAX_CMDS};

    // 1. Precomp layer `ty: 0` clips its children to its own `[0..w, 0..h]` bounds.
    let precomp_clip_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 30, "w": 60, "h": 40,
        "assets": [{
            "id": "A",
            "layers": [{"ty": 1, "sw": 60, "sh": 40, "sc": "#ff0000", "ip": 0, "op": 30}]
        }],
        "layers": [
            {"ty": 0, "refId": "A", "w": 20, "h": 20, "ip": 0, "op": 30}
        ]
    }"##;
    let pc_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(
            precomp_clip_json,
            LottieOptions {
                loops: false,
                ..Default::default()
            },
        )
        .unwrap(),
    )
    .unwrap();
    let pc_px = rasterize_rgba(
        &pc_asset,
        60,
        40,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&pc_px, 60, 10, 10),
        [255, 0, 0, 255],
        "inside precomp 20x20 bounds must be red"
    );
    assert_eq!(
        pixel_at(&pc_px, 60, 30, 10)[3],
        0,
        "outside precomp 20x20 bounds must be clipped"
    );

    // 2. Outer Trim Paths trims stroke inside preceding subgroup `gr` even when outer group has no paint.
    let sub_trim_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 30, "w": 60, "h": 60,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 30,
            "shapes": [
                {
                    "ty": "gr",
                    "it": [
                        {"ty": "rc", "p": {"k": [30, 30]}, "s": {"k": [40, 40]}, "r": {"k": 0}},
                        {"ty": "st", "c": {"k": [1, 0, 0, 1]}, "w": {"k": 4}, "o": {"k": 100}},
                        {"ty": "tr", "o": {"k": 100}}
                    ]
                },
                {"ty": "tm", "s": {"k": 0}, "e": {"k": 0}, "o": {"k": 0}, "m": 1}
            ]
        }]
    }"##;
    let st_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(
            sub_trim_json,
            LottieOptions {
                loops: false,
                ..Default::default()
            },
        )
        .unwrap(),
    )
    .unwrap();
    let st_px = rasterize_rgba(
        &st_asset,
        60,
        60,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&st_px, 60, 30, 10)[3],
        0,
        "outer 0% Trim Paths must hide inner subgroup stroke"
    );

    // 3. Compound fill exceeding MAX_CMDS returns Err(PayloadTooLarge) instead of dropping holes.
    let verts_each = MAX_CMDS / 2 + 4;
    let make_poly = |r: f32| -> String {
        let mut pts = Vec::with_capacity(verts_each);
        let mut zeros = Vec::with_capacity(verts_each);
        for i in 0..verts_each {
            let a = (i as f32) * std::f32::consts::TAU / (verts_each as f32);
            pts.push(format!("[{:.2},{:.2}]", 50.0 + a.cos() * r, 50.0 + a.sin() * r));
            zeros.push("[0,0]");
        }
        format!(
            r#"{{"ty":"sh","ks":{{"a":0,"k":{{"c":true,"v":[{}],"i":[{}],"o":[{}]}}}}}}"#,
            pts.join(","),
            zeros.join(","),
            zeros.join(","),
        )
    };
    let overflow_fill_json = format!(
        r#"{{"v":"5.12.2","fr":30,"ip":0,"op":30,"w":100,"h":100,"layers":[{{"ty":4,"ind":1,"ip":0,"op":30,"shapes":[{},{},{{"ty":"fl","r":2,"c":{{"k":[1,0,0,1]}},"o":{{"k":100}}}}]}}]}}"#,
        make_poly(40.0),
        make_poly(20.0),
    );
    let ov_err = compile_lottie_to_bytes(&overflow_fill_json, LottieOptions::default());
    assert!(
        matches!(ov_err, Err(CompileError::PayloadTooLarge)),
        "overflowing compound fill must return PayloadTooLarge, got {ov_err:?}"
    );

    // 4. Polystar `sr` with non-zero `os`/`is` emits curved CubicTo commands and renders rounded star.
    let rounded_star_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 30, "w": 100, "h": 100,
        "layers": [{
            "ty": 4, "ind": 1, "ip": 0, "op": 30,
            "shapes": [
                {"ty": "sr", "sy": 1, "pt": {"a": 0, "k": 5}, "p": {"a": 0, "k": [50, 50]}, "r": {"a": 0, "k": 0}, "or": {"a": 0, "k": 40}, "ir": {"a": 0, "k": 20}, "os": {"a": 0, "k": 80}, "is": {"a": 0, "k": 80}},
                {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
            ]
        }]
    }"##;
    let rs_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(
            rounded_star_json,
            LottieOptions {
                loops: false,
                ..Default::default()
            },
        )
        .unwrap(),
    )
    .unwrap();
    let has_cubic = match &rs_asset.payload {
        IrPayload::Vector(sc) => sc.nodes.iter().any(|n| {
            matches!(n, IrNode::Shape(s) if matches!(&s.geom, IrGeom::Path(cmds) if cmds.iter().any(|c| matches!(c, IrPathCmd::CubicTo(..)))))
        }),
        _ => false,
    };
    assert!(has_cubic, "rounded polystar os=80,is=80 must emit CubicTo commands");

    // 5. Intra-layer effect dependency (`ef` A -> `ef` B -> `ks.o`) + separated position raw `key(1)` + `timeToFrames(..., true)` + long-comp hold keyframe.
    let expr_fixes_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 480, "w": 160, "h": 80,
        "layers": [
            {
                "ty": 4, "ind": 1, "ip": 0, "op": 480,
                "ef": [
                    {"nm": "A", "ef": [{"nm": "Slider", "v": {"a": 0, "k": 10, "x": "40"}}]},
                    {"nm": "B", "ef": [{"nm": "Slider", "v": {"a": 0, "k": 0, "x": "thisLayer.effect('A')('Slider').value * 2"}}]}
                ],
                "ks": {
                    "p": {"a": 0, "k": [20, 40]},
                    "o": {"a": 0, "k": 100, "x": "thisLayer.effect('B')('Slider').value"}
                },
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [20, 20]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            },
            {
                "ty": 4, "ind": 2, "ip": 0, "op": 480,
                "ks": {
                    "p": {
                        "s": true,
                        "x": {"a": 1, "k": [{"t": 0, "s": [10]}, {"t": 30, "s": [20]}], "x": "value * 3"},
                        "y": {"a": 0, "k": 40}
                    },
                    "o": {"a": 0, "k": 100, "x": "thisLayer.position.key(1).value[0] * 3 + timeToFrames(0.05, 30, true) * 10"}
                },
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [20, 20]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [0, 1, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            },
            {
                "ty": 4, "ind": 3, "ip": 0, "op": 480,
                "ks": {
                    "p": {"a": 0, "k": [120, 40]},
                    "o": {"a": 1, "k": [{"t": 0, "s": [0], "h": 1}, {"t": 120, "s": [100]}], "x": "value"}
                },
                "shapes": [
                    {"ty": "rc", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [20, 20]}, "r": {"a": 0, "k": 0}},
                    {"ty": "fl", "c": {"a": 0, "k": [0, 0, 1, 1]}, "o": {"a": 0, "k": 100}}
                ]
            }
        ]
    }"##;
    let ef_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(
            expr_fixes_json,
            LottieOptions {
                loops: false,
                ..Default::default()
            },
        )
        .unwrap(),
    )
    .unwrap();
    let ef_f0 = rasterize_rgba(
        &ef_asset,
        160,
        80,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let ef_f119 = rasterize_rgba(
        &ef_asset,
        160,
        80,
        RenderOptions {
            time_secs: Some(119.0 / 30.0),
            ..Default::default()
        },
    )
    .unwrap();
    let ef_f120 = rasterize_rgba(
        &ef_asset,
        160,
        80,
        RenderOptions {
            time_secs: Some(120.0 / 30.0),
            ..Default::default()
        },
    )
    .unwrap();
    // Layer 1 (x=10..30): A=40, B=80 -> 80% alpha (~204) at non-overlapping (15, 40).
    let l1_a = pixel_at(&ef_f0, 160, 15, 40)[3];
    assert!(
        (l1_a as i32 - 204).abs() <= 4,
        "intra-layer ef chain A->B must yield 80% alpha (~204), got {l1_a}"
    );
    // Layer 2 (x=20..40): x baked at 10*3=30, key(1).value[0] raw=10 -> 10*3 + timeToFrames(0.05, 30, true)=2*10 = 50% alpha (~128) at non-overlapping (35, 40).
    let l2_a = pixel_at(&ef_f0, 160, 35, 40)[3];
    assert!(
        (l2_a as i32 - 128).abs() <= 4,
        "split key(1) raw=10 + timeToFrames(isDuration=true)=2 -> 50% alpha (~128), got {l2_a}"
    );
    // Layer 3: long 480f comp with hold keyframe at t=0..120 must stay 0 at frame 119 and jump to 255 at frame 120.
    assert_eq!(
        pixel_at(&ef_f119, 160, 120, 40)[3],
        0,
        "hold keyframe under expression must stay 0 at frame 119"
    );
    assert_eq!(
        pixel_at(&ef_f120, 160, 120, 40)[3],
        255,
        "hold keyframe under expression must jump to 255 at frame 120"
    );

    // 6. Animated polystar `os: 0 -> 80` keeps uniform CubicTo topology across keyframes + `timeToFrames(0.01, 30, true) == 1`.
    let anim_round_poly_json = r##"{
        "v": "5.12.2", "fr": 30, "ip": 0, "op": 30, "w": 100, "h": 100,
        "layers": [
            {
                "ty": 4, "ind": 1, "ip": 0, "op": 30,
                "ks": {"o": {"a": 0, "k": 100, "x": "timeToFrames(0.01, 30, true) * 50"}},
                "shapes": [
                    {"ty": "sr", "sy": 2, "pt": {"a": 0, "k": 5}, "p": {"a": 0, "k": [50, 50]}, "r": {"a": 0, "k": 0}, "or": {"a": 0, "k": 40}, "os": {"a": 1, "k": [{"t": 0, "s": [0]}, {"t": 30, "s": [80]}]}},
                    {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
                ]
            }
        ]
    }"##;
    let arp_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(
            anim_round_poly_json,
            LottieOptions {
                loops: false,
                ..Default::default()
            },
        )
        .unwrap(),
    )
    .unwrap();
    let arp_t0 = rasterize_rgba(
        &arp_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let arp_t1000 = rasterize_rgba(
        &arp_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(1000),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        (pixel_at(&arp_t0, 100, 50, 50)[3] as i32 - 128).abs() <= 4,
        "timeToFrames(0.01, 30, true) must round away from zero to 1 -> 50% alpha (~128)"
    );
    assert_ne!(
        arp_t0, arp_t1000,
        "animated polystar roundness os 0->80 must produce distinct morph frames"
    );
}

#[test]
fn lottie_round24_full_review_p1_p2_regressions() {
    // 1. Cyclic object `.value` expression must return CompileError instead of stack overflow.
    let cyclic_expr = r##"{
        "w": 50, "h": 50, "fr": 30, "ip": 0, "op": 15,
        "layers": [{
            "ty": 1, "sw": 50, "sh": 50, "sc": "#ff0000", "ip": 0, "op": 15,
            "ks": {"r": {"a": 0, "k": 0, "x": "var a = {}; a.value = a; a;"}}
        }]
    }"##;
    assert!(
        compile_lottie_to_bytes(cyclic_expr, LottieOptions::default()).is_err(),
        "cyclic .value expression must fail cleanly with CompileError"
    );

    // 2. Intra-layer effect->transform, effect->effect forward ref, escaped quote layer name, and reversed clamp().
    let expr_deps = r##"{
        "w": 200, "h": 50, "fr": 30, "ip": 0, "op": 15,
        "layers": [
            {
                "ty": 1, "ind": 1, "nm": "EfFromTr", "sw": 40, "sh": 50, "sc": "#ff0000", "ip": 0, "op": 15,
                "ks": {
                    "a": {"a": 0, "k": [20, 25]},
                    "p": {"a": 0, "k": [20, 25]},
                    "r": {"a": 0, "k": 10, "x": "60"},
                    "o": {"a": 0, "k": 100, "x": "thisLayer.effect('A')('Slider').value"}
                },
                "ef": [{"nm": "A", "ef": [{"nm": "Slider", "v": {"a": 0, "k": 0, "x": "thisLayer.rotation.value"}}]}]
            },
            {
                "ty": 1, "ind": 2, "nm": "EfForward", "sw": 40, "sh": 50, "sc": "#00ff00", "ip": 0, "op": 15,
                "ks": {
                    "p": {"a": 0, "k": [50, 0]},
                    "o": {"a": 0, "k": 100, "x": "thisLayer.effect('A')('Slider').value"}
                },
                "ef": [
                    {"nm": "A", "ef": [{"nm": "Slider", "v": {"a": 0, "k": 0, "x": "thisLayer.effect('B')('Slider').value"}}]},
                    {"nm": "B", "ef": [{"nm": "Slider", "v": {"a": 0, "k": 10, "x": "80"}}]}
                ]
            },
            {
                "ty": 1, "ind": 3, "nm": "EscConsumer", "sw": 40, "sh": 50, "sc": "#0000ff", "ip": 0, "op": 15,
                "ks": {
                    "p": {"a": 0, "k": [100, 0]},
                    "o": {"a": 0, "k": 100, "x": "thisComp.layer('Bob\\'s').rotation.value"}
                }
            },
            {
                "ty": 1, "ind": 4, "nm": "Bob's", "sw": 1, "sh": 1, "sc": "#000000", "ip": 0, "op": 15,
                "ks": {"r": {"a": 0, "k": 10, "x": "75"}}
            },
            {
                "ty": 1, "ind": 5, "nm": "ClampRev", "sw": 40, "sh": 50, "sc": "#ff00ff", "ip": 0, "op": 15,
                "ks": {
                    "p": {"a": 0, "k": [150, 0]},
                    "o": {"a": 0, "k": 100, "x": "clamp(40, 80, 20)"}
                }
            }
        ]
    }"##;
    let ed_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(expr_deps, LottieOptions::default()).unwrap())
            .unwrap();
    let ed_px = rasterize_rgba(
        &ed_asset,
        200,
        50,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let a1 = pixel_at(&ed_px, 200, 20, 25)[3];
    let a2 = pixel_at(&ed_px, 200, 70, 25)[3];
    let a3 = pixel_at(&ed_px, 200, 120, 25)[3];
    let a5 = pixel_at(&ed_px, 200, 170, 25)[3];
    assert!(
        (a1 as i32 - 153).abs() <= 4,
        "effect reading same-layer rotation expr -> 60% (~153), got {a1}"
    );
    assert!(
        (a2 as i32 - 204).abs() <= 4,
        "effect A forward-reading effect B -> 80% (~204), got {a2}"
    );
    assert!(
        (a3 as i32 - 191).abs() <= 4,
        "escaped quote layer('Bob\\'s') -> 75% (~191), got {a3}"
    );
    assert!((a5 as i32 - 102).abs() <= 4, "clamp(40, 80, 20) -> 40% (~102), got {a5}");

    // 3. Layer own `masksProperties` (Add mask clips right half).
    let layer_mask_json = r##"{
        "w": 100, "h": 100, "fr": 30, "ip": 0, "op": 30,
        "layers": [{
            "ty": 1, "sw": 100, "sh": 100, "sc": "#ff0000", "ip": 0, "op": 30,
            "hasMask": true,
            "masksProperties": [{
                "mode": "a", "inv": false,
                "o": {"a": 0, "k": 100},
                "pt": {"a": 0, "k": {
                    "c": true,
                    "v": [[0,0],[50,0],[50,100],[0,100]],
                    "i": [[0,0],[0,0],[0,0],[0,0]],
                    "o": [[0,0],[0,0],[0,0],[0,0]]
                }}
            }]
        }]
    }"##;
    let lm_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(layer_mask_json, LottieOptions::default()).unwrap())
            .unwrap();
    let lm_px = rasterize_rgba(
        &lm_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&lm_px, 100, 25, 50),
        [255, 0, 0, 255],
        "left half inside Add layer mask must be red"
    );
    assert_eq!(
        pixel_at(&lm_px, 100, 75, 50)[3],
        0,
        "right half outside Add layer mask must be transparent"
    );

    // 4. Precomp time remapping `tm` (static freeze at 0s keeps [0,15) sub-layer visible at frame 24).
    let tm_json = r##"{
        "w": 100, "h": 100, "fr": 30, "ip": 0, "op": 30,
        "assets": [{
            "id": "sub",
            "layers": [{
                "ty": 1, "sw": 100, "sh": 100, "sc": "#ff0000",
                "ip": 0, "op": 15
            }]
        }],
        "layers": [{
            "ty": 0, "refId": "sub", "w": 100, "h": 100,
            "ip": 0, "op": 30, "st": 0, "sr": 1,
            "tm": {"a": 0, "k": 0}
        }]
    }"##;
    let tm_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(tm_json, LottieOptions::default()).unwrap()).unwrap();
    let tm_f24 = rasterize_rgba(
        &tm_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(800),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&tm_f24, 100, 50, 50),
        [255, 0, 0, 255],
        "static tm=0 must keep sub-layer visible at frame 24 (800ms)"
    );

    // 5. Same semi-transparent stroke over two overlapping shapes must render at 50% alpha (not 75%).
    let overlap_stroke = r##"{
        "w": 100, "h": 100, "fr": 30, "ip": 0, "op": 30,
        "layers": [{
            "ty": 4, "ip": 0, "op": 30,
            "shapes": [
                {"ty": "rc", "p": {"k": [50, 50]}, "s": {"k": [60, 60]}, "r": {"k": 0}},
                {"ty": "rc", "p": {"k": [50, 50]}, "s": {"k": [60, 60]}, "r": {"k": 0}},
                {"ty": "st", "c": {"k": [1, 0, 0, 1]}, "o": {"k": 50}, "w": {"k": 10}}
            ]
        }]
    }"##;
    let os_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(overlap_stroke, LottieOptions::default()).unwrap())
            .unwrap();
    let os_px = rasterize_rgba(
        &os_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let os_a = pixel_at(&os_px, 100, 50, 20)[3];
    assert!(
        (os_a as i32 - 128).abs() <= 4,
        "overlapping shapes under single 50% stroke must composite once (~128), got {os_a}"
    );

    // 6. Animated subgroup + sibling geometry sharing even-odd fill cuts out center hole.
    let anim_eo = r##"{
        "w": 100, "h": 100, "fr": 30, "ip": 0, "op": 30,
        "layers": [{
            "ty": 4, "ip": 0, "op": 30,
            "shapes": [
                {"ty": "rc", "p": {"k": [50, 50]}, "s": {"k": [90, 90]}, "r": {"k": 0}},
                {"ty": "gr", "it": [
                    {"ty": "rc", "p": {"k": [50, 50]}, "s": {"k": [30, 30]}, "r": {"k": 0}},
                    {"ty": "tr", "p": {"a": 1, "k": [{"t": 0, "s": [0, 0], "h": 1}, {"t": 15, "s": [5, 0]}]}}
                ]},
                {"ty": "fl", "r": 2, "c": {"k": [1, 0, 0, 1]}, "o": {"k": 100}}
            ]
        }]
    }"##;
    let aeo_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(anim_eo, LottieOptions::default()).unwrap()).unwrap();
    let aeo_px = rasterize_rgba(
        &aeo_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&aeo_px, 100, 50, 50)[3],
        0,
        "even-odd center hole with animated subgroup must be transparent"
    );
    assert_eq!(pixel_at(&aeo_px, 100, 15, 50), [255, 0, 0, 255], "outer border must remain red");

    // 7. Polygon non-integer `pt: 4.75` floors to 4-sided diamond (not 5-sided pentagon).
    let poly_frac = r##"{
        "w": 200, "h": 200, "fr": 30, "ip": 0, "op": 30,
        "layers": [{
            "ty": 4, "ip": 0, "op": 30,
            "shapes": [
                {"ty": "sr", "sy": 2, "pt": {"a": 0, "k": 4.75}, "p": {"a": 0, "k": [100, 100]}, "or": {"a": 0, "k": 80}, "r": {"a": 0, "k": 0}, "os": {"a": 0, "k": 0}},
                {"ty": "fl", "c": {"a": 0, "k": [1, 0, 0, 1]}, "o": {"a": 0, "k": 100}}
            ]
        }]
    }"##;
    let pf_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(poly_frac, LottieOptions::default()).unwrap())
            .unwrap();
    let pf_px = rasterize_rgba(
        &pf_asset,
        200,
        200,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    // For a 4-gon centered at (100,100) radius 80 with rot=-90deg, vertices are (100,20),(180,100),(100,180),(20,100):
    // point (100, 175) is inside the bottom vertex of a 4-gon, whereas for a 5-gon the bottom edge is at y = 100 + 80*cos(36deg) = 164.7 (< 175)!
    assert_eq!(
        pixel_at(&pf_px, 200, 100, 175)[3],
        255,
        "pt=4.75 must floor to 4-gon covering (100,175)"
    );
}

#[test]
fn lottie_round25_full_review_p1_p2_regressions() {
    // 1. 2-keyframe linear `tm` covering only [10, 20] must clamp (not extrapolate) at frame 0 and frame 25.
    let tm_clamp_json = r##"{
        "w": 100, "h": 100, "fr": 30, "ip": 0, "op": 30,
        "assets": [{
            "id": "sub",
            "layers": [{
                "ty": 1, "sw": 100, "sh": 100, "sc": "#ff0000",
                "ip": 0, "op": 30,
                "ks": {
                    "o": {"a": 1, "k": [{"t": 0, "s": [0]}, {"t": 15, "s": [100]}, {"t": 30, "s": [0]}]}
                }
            }]
        }],
        "layers": [{
            "ty": 0, "refId": "sub", "w": 100, "h": 100,
            "ip": 0, "op": 30, "st": 0, "sr": 1,
            "tm": {"a": 1, "k": [
                {"t": 10, "s": [0.5], "e": [0.5]},
                {"t": 20, "s": [0.5]}
            ]}
        }]
    }"##;
    let tc_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(tm_clamp_json, LottieOptions::default()).unwrap())
            .unwrap();
    let tc_f0 = rasterize_rgba(
        &tc_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let tc_f25 = rasterize_rgba(
        &tc_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(833),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&tc_f0, 100, 50, 50)[3],
        255,
        "tm before first keyframe must clamp at 0.5s (100% opacity)"
    );
    assert_eq!(
        pixel_at(&tc_f25, 100, 50, 50)[3],
        255,
        "tm after last keyframe must clamp at 0.5s (100% opacity)"
    );

    // 2. Partial trim path on dashed stroke preserves authored dasharray gaps.
    let dashed_trim_json = r##"{
        "w": 100, "h": 20, "fr": 30, "ip": 0, "op": 30,
        "layers": [{
            "ty": 4, "ip": 0, "op": 30,
            "shapes": [
                {"ty": "sh", "ks": {"a": 0, "k": {"c": false, "v": [[0,10],[100,10]], "i": [[0,0],[0,0]], "o": [[0,0],[0,0]]}}},
                {"ty": "st", "c": {"k": [1,0,0,1]}, "o": {"k": 100}, "w": {"k": 6}, "d": [{"n": "d", "v": {"k": 10}}, {"n": "g", "v": {"k": 10}}]},
                {"ty": "tm", "s": {"k": 0}, "e": {"k": 50}, "o": {"k": 0}}
            ]
        }]
    }"##;
    let dt_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(dashed_trim_json, LottieOptions::default()).unwrap())
            .unwrap();
    let dt_px = rasterize_rgba(
        &dt_asset,
        100,
        20,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&dt_px, 100, 5, 10)[3], 255, "first dash [0,10] must be painted");
    assert_eq!(
        pixel_at(&dt_px, 100, 15, 10)[3],
        0,
        "first gap [10,20] must stay transparent under partial trim"
    );
    assert_eq!(pixel_at(&dt_px, 100, 25, 10)[3], 255, "second dash [20,30] must be painted");
    assert_eq!(
        pixel_at(&dt_px, 100, 70, 10)[3],
        0,
        "trimmed tail [50,100] must stay transparent"
    );

    // 3. Multiple `mode: "a"` layer masks where one has `inv: true` must union (A U ~A = full layer).
    let inv_add_masks = r##"{
        "w": 100, "h": 100, "fr": 30, "ip": 0, "op": 30,
        "layers": [{
            "ty": 1, "sw": 100, "sh": 100, "sc": "#ff0000", "ip": 0, "op": 30,
            "hasMask": true,
            "masksProperties": [
                {
                    "mode": "a", "inv": false, "o": {"a": 0, "k": 100},
                    "pt": {"a": 0, "k": {"c": true, "v": [[0,0],[50,0],[50,100],[0,100]], "i": [[0,0],[0,0],[0,0],[0,0]], "o": [[0,0],[0,0],[0,0],[0,0]]}}
                },
                {
                    "mode": "a", "inv": true, "o": {"a": 0, "k": 100},
                    "pt": {"a": 0, "k": {"c": true, "v": [[0,0],[50,0],[50,100],[0,100]], "i": [[0,0],[0,0],[0,0],[0,0]], "o": [[0,0],[0,0],[0,0],[0,0]]}}
                }
            ]
        }]
    }"##;
    let iam_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(inv_add_masks, LottieOptions::default()).unwrap())
            .unwrap();
    let iam_px = rasterize_rgba(
        &iam_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&iam_px, 100, 25, 50), [255, 0, 0, 255], "A U ~A left half must be red");
    assert_eq!(
        pixel_at(&iam_px, 100, 75, 50),
        [255, 0, 0, 255],
        "A U ~A right half must be red"
    );

    // 4. `tm` precomp with spatial bezier `to`/`ti` curved position & per-axis easing.
    let tm_spatial_json = r##"{
        "w": 100, "h": 100, "fr": 30, "ip": 0, "op": 30,
        "assets": [{
            "id": "sub",
            "layers": [{
                "ty": 4, "ip": 0, "op": 30,
                "ks": {
                    "p": {"a": 1, "k": [
                        {"t": 0, "s": [10, 50], "e": [90, 50], "to": [0, -80], "ti": [0, -80]},
                        {"t": 30, "s": [90, 50]}
                    ]}
                },
                "shapes": [
                    {"ty": "rc", "p": {"k": [0, 0]}, "s": {"k": [16, 16]}, "r": {"k": 0}},
                    {"ty": "fl", "c": {"k": [1, 0, 0, 1]}, "o": {"k": 100}}
                ]
            }]
        }],
        "layers": [{
            "ty": 0, "refId": "sub", "w": 100, "h": 100,
            "ip": 0, "op": 30, "st": 0, "sr": 1,
            "tm": {"a": 0, "k": 0.5}
        }]
    }"##;
    let ts_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(tm_spatial_json, LottieOptions::default()).unwrap())
            .unwrap();
    let ts_px = rasterize_rgba(
        &ts_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    // At t=0.5 along cubic (10,50)->(10,-30)->(90,-30)->(90,50): y = 50 + 0.75*(-80) = -10? Wait: P(0.5) = 0.125*50 + 0.375*(-30) + 0.375*(-30) + 0.125*50 = 12.5 - 22.5 = -10 -> check at y=50 is empty!
    assert_eq!(
        pixel_at(&ts_px, 100, 50, 50)[3],
        0,
        "curved spatial tangent under tm=0.5 must pull box off straight line y=50"
    );

    // 5. Frozen precomp (`tm` static) preserves inactive parent layer's transform.
    let frozen_parent_json = r##"{
        "w": 100, "h": 100, "fr": 30, "ip": 0, "op": 30,
        "assets": [{
            "id": "sub",
            "layers": [
                {
                    "ind": 1, "ty": 3, "ip": 20, "op": 30,
                    "ks": {"p": {"a": 0, "k": [60, 0]}}
                },
                {
                    "ind": 2, "parent": 1, "ty": 4, "ip": 0, "op": 30,
                    "shapes": [
                        {"ty": "rc", "p": {"k": [20, 50]}, "s": {"k": [20, 20]}, "r": {"k": 0}},
                        {"ty": "fl", "c": {"k": [1, 0, 0, 1]}, "o": {"k": 100}}
                    ]
                }
            ]
        }],
        "layers": [{
            "ty": 0, "refId": "sub", "w": 100, "h": 100,
            "ip": 0, "op": 30, "st": 0, "sr": 1,
            "tm": {"a": 0, "k": 0}
        }]
    }"##;
    let fp_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(frozen_parent_json, LottieOptions::default()).unwrap(),
    )
    .unwrap();
    let fp_px = rasterize_rgba(
        &fp_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&fp_px, 100, 80, 50),
        [255, 0, 0, 255],
        "frozen precomp child must inherit inactive parent x+60 -> x=80"
    );
    assert_eq!(pixel_at(&fp_px, 100, 20, 50)[3], 0, "untranslated x=20 must be empty");

    // 6. 1-frame visible sub-layer inside a long 200-frame `tm` precomp is not skipped.
    let flash_tm_json = r##"{
        "w": 100, "h": 100, "fr": 30, "ip": 0, "op": 200,
        "assets": [{
            "id": "sub",
            "layers": [{
                "ty": 1, "sw": 100, "sh": 100, "sc": "#ff0000",
                "ip": 100, "op": 101
            }]
        }],
        "layers": [{
            "ty": 0, "refId": "sub", "w": 100, "h": 100,
            "ip": 0, "op": 200, "st": 0, "sr": 1,
            "tm": {"a": 1, "k": [
                {"t": 0, "s": [0], "e": [3.3333333], "o": {"x": [0.5], "y": [0.5]}, "i": {"x": [0.5], "y": [0.5]}},
                {"t": 100, "s": [3.3333333], "e": [6.6666667], "o": {"x": [0.5], "y": [0.5]}, "i": {"x": [0.5], "y": [0.5]}},
                {"t": 200, "s": [6.6666667]}
            ]}
        }]
    }"##;
    let ft_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(flash_tm_json, LottieOptions::default()).unwrap())
            .unwrap();
    // Frame 100.5 at 30fps = 3350ms
    let ft_on = rasterize_rgba(
        &ft_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(3350),
            ..Default::default()
        },
    )
    .unwrap();
    let ft_off = rasterize_rgba(
        &ft_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(1000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&ft_on, 100, 50, 50),
        [255, 0, 0, 255],
        "1-frame sub-layer under 200-frame tm must appear at frame 100.5"
    );
    assert_eq!(
        pixel_at(&ft_off, 100, 50, 50)[3],
        0,
        "1-frame sub-layer must be hidden outside [100,101)"
    );

    // 7. Expression `thisComp.layer(index + 1)` and dynamic `layer(idx)` topological evaluation.
    let rel_expr_json = r##"{
        "w": 100, "h": 50, "fr": 30, "ip": 0, "op": 30,
        "layers": [
            {
                "ind": 1, "ty": 4, "ip": 0, "op": 30,
                "ks": {"o": {"a": 0, "k": 10, "x": "thisComp.layer(index + 1).transform.opacity"}},
                "shapes": [
                    {"ty": "rc", "p": {"k": [25, 25]}, "s": {"k": [30, 30]}, "r": {"k": 0}},
                    {"ty": "fl", "c": {"k": [1, 0, 0, 1]}, "o": {"k": 100}}
                ]
            },
            {
                "ind": 2, "ty": 4, "ip": 0, "op": 30,
                "ks": {"o": {"a": 0, "k": 10, "x": "var k = 3; thisComp.layer(k).transform.opacity"}},
                "shapes": [
                    {"ty": "rc", "p": {"k": [75, 25]}, "s": {"k": [30, 30]}, "r": {"k": 0}},
                    {"ty": "fl", "c": {"k": [0, 0, 1, 1]}, "o": {"k": 100}}
                ]
            },
            {
                "ind": 3, "ty": 4, "ip": 0, "op": 30,
                "ks": {"o": {"a": 0, "k": 10, "x": "80"}},
                "shapes": []
            }
        ]
    }"##;
    let re_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(rel_expr_json, LottieOptions::default()).unwrap())
            .unwrap();
    let re_px = rasterize_rgba(
        &re_asset,
        100,
        50,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let re_a2 = pixel_at(&re_px, 100, 75, 25)[3];
    assert!(
        (re_a2 as i32 - 204).abs() <= 4,
        "dynamic layer(k) reading baked layer 3 must get 80% (~204), got {re_a2}"
    );
    let re_a1 = pixel_at(&re_px, 100, 25, 25)[3];
    // Note: Layer 1 statically depends on Layer 2; Layer 2 has dynamic `layer(k)` so Layer 2 runs
    // in pass 2 (after Layer 3 bakes to 80). Verify Layer 1 -> Layer 2 -> Layer 3 chain!
    assert!(
        (re_a1 as i32 - 204).abs() <= 4,
        "layer(index + 1) reading layer 2 -> layer 3 must get 80% (~204), got {re_a1}"
    );
}

#[test]
fn lottie_round26_full_review_p1_p2_regressions() {
    // 1. Subtract mask followed by Add mask on the same region must union (~A U A = full red).
    let sub_add_mask = r##"{
        "w": 100, "h": 100, "fr": 30, "ip": 0, "op": 30,
        "layers": [{
            "ty": 1, "sw": 100, "sh": 100, "sc": "#ff0000", "ip": 0, "op": 30,
            "hasMask": true,
            "masksProperties": [
                {"mode": "s", "pt": {"k": {"c": true, "v": [[0,0],[50,0],[50,100],[0,100]], "i": [[0,0],[0,0],[0,0],[0,0]], "o": [[0,0],[0,0],[0,0],[0,0]]}}},
                {"mode": "a", "pt": {"k": {"c": true, "v": [[0,0],[50,0],[50,100],[0,100]], "i": [[0,0],[0,0],[0,0],[0,0]], "o": [[0,0],[0,0],[0,0],[0,0]]}}}
            ]
        }]
    }"##;
    let sam_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(sub_add_mask, LottieOptions::default()).unwrap())
            .unwrap();
    let sam_px = rasterize_rgba(
        &sam_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&sam_px, 100, 25, 50),
        [255, 0, 0, 255],
        "Subtract then Add left half must be red"
    );
    assert_eq!(
        pixel_at(&sam_px, 100, 75, 50),
        [255, 0, 0, 255],
        "Subtract then Add right half must be red"
    );

    // 2. Multiple Trim Paths where first is zero-span (0..0) followed by 0..50 must render empty.
    let multi_tm = r##"{
        "w": 120, "h": 40, "fr": 30, "ip": 0, "op": 30,
        "layers": [{
            "ty": 4, "ip": 0, "op": 30,
            "shapes": [
                {"ty": "sh", "ks": {"k": {"c": false, "v": [[10,20],[110,20]], "i": [[0,0],[0,0]], "o": [[0,0],[0,0]]}}},
                {"ty": "st", "c": {"k": [1,0,0,1]}, "w": {"k": 4}},
                {"ty": "tm", "m": 1, "s": {"k": 0}, "e": {"k": 0}, "o": {"k": 0}},
                {"ty": "tm", "m": 1, "s": {"k": 0}, "e": {"k": 50}, "o": {"k": 0}}
            ]
        }]
    }"##;
    let mtm_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(multi_tm, LottieOptions::default()).unwrap()).unwrap();
    let mtm_px = rasterize_rgba(
        &mtm_asset,
        120,
        40,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&mtm_px, 120, 30, 20)[3],
        0,
        "zero-span trim followed by 0..50 trim must stay empty"
    );

    // 3. Low positive fr=0.0005 keeps consistent time scale between header and layer visibility.
    let low_fr = r##"{
        "w": 40, "h": 40, "fr": 0.0005, "ip": 0, "op": 2,
        "layers": [{"ty": 1, "sw": 40, "sh": 40, "sc": "#ff0000", "ip": 1, "op": 2}]
    }"##;
    let lfr_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(low_fr, LottieOptions::default()).unwrap()).unwrap();
    let lfr_1500s = rasterize_rgba(
        &lfr_asset,
        40,
        40,
        RenderOptions {
            time_ms: Some(1_500_000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&lfr_1500s, 40, 20, 20)[3],
        0,
        "fr=0.0005 layer ip=1 (2000s) must be hidden at 1500s"
    );

    // 4. `tm` preserves hold (`h: 1`) position keyframes AND continuous opacity ramps while visible,
    // plus spatial bezier arc-length parameterization on frozen `tm`.
    let tm_hold_and_op = r##"{
        "w": 120, "h": 40, "fr": 16, "ip": 0, "op": 192,
        "assets": [{
            "id": "sub",
            "layers": [{
                "ty": 4, "ip": 0, "op": 320,
                "ks": {
                    "p": {"a": 1, "k": [{"t": 0, "s": [20, 20], "h": 1}, {"t": 4, "s": [100, 20]}]},
                    "o": {"a": 1, "k": [{"t": 0, "s": [100]}, {"t": 4, "s": [0]}]}
                },
                "shapes": [
                    {"ty": "rc", "p": {"k": [0, 0]}, "s": {"k": [20, 20]}, "r": {"k": 0}},
                    {"ty": "fl", "c": {"k": [1, 0, 0, 1]}, "o": {"k": 100}}
                ]
            }]
        }],
        "layers": [{
            "ty": 0, "refId": "sub", "w": 120, "h": 40, "ip": 0, "op": 192, "st": 0, "sr": 1,
            "tm": {"a": 1, "k": [
                {"t": 0, "s": [0], "e": [12], "o": {"x": [0.5], "y": [0.5]}, "i": {"x": [0.5], "y": [0.5]}},
                {"t": 96, "s": [12], "e": [24], "o": {"x": [0.5], "y": [0.5]}, "i": {"x": [0.5], "y": [0.5]}},
                {"t": 192, "s": [24]}
            ]}
        }]
    }"##;
    let tho_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(tm_hold_and_op, LottieOptions::default()).unwrap())
            .unwrap();
    // Comp frame 1 = 62.5ms -> local frame 2: position holds at [20,20], opacity smoothly ramps to 50% (~128).
    let tho_f1 = rasterize_rgba(
        &tho_asset,
        120,
        40,
        RenderOptions {
            time_ms: Some(63),
            ..Default::default()
        },
    )
    .unwrap();
    let a_hold = pixel_at(&tho_f1, 120, 20, 20)[3];
    assert!(
        (a_hold as i32 - 128).abs() <= 16,
        "tm at comp frame 1 must hold pos=[20,20] with ~50% opacity (~128), got {a_hold}"
    );
    assert_eq!(
        pixel_at(&tho_f1, 120, 60, 20)[3],
        0,
        "hold pos must not linearly interpolate to x=60"
    );

    let tm_spatial_arc = r##"{
        "w": 120, "h": 40, "fr": 20, "ip": 0, "op": 20,
        "assets": [{
            "id": "sub",
            "layers": [{
                "ty": 4, "ip": 0, "op": 20,
                "ks": {"p": {"a": 1, "k": [{"t": 0, "s": [10, 20], "to": [100, 0], "ti": [0, 0]}, {"t": 20, "s": [110, 20]}]}},
                "shapes": [
                    {"ty": "rc", "p": {"k": [0, 0]}, "s": {"k": [14, 14]}, "r": {"k": 0}},
                    {"ty": "fl", "c": {"k": [1, 0, 0, 1]}, "o": {"k": 100}}
                ]
            }]
        }],
        "layers": [{
            "ty": 0, "refId": "sub", "w": 120, "h": 40, "ip": 0, "op": 20, "st": 0, "sr": 1,
            "tm": {"a": 0, "k": 0.5}
        }]
    }"##;
    let tsa_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(tm_spatial_arc, LottieOptions::default()).unwrap())
            .unwrap();
    let tsa_px = rasterize_rgba(
        &tsa_asset,
        120,
        40,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&tsa_px, 120, 60, 20)[3],
        255,
        "frozen spatial bezier must use arc-length midpoint x=60"
    );
    assert_eq!(
        pixel_at(&tsa_px, 120, 97, 20)[3],
        0,
        "frozen spatial bezier must not jump to naive cubic t=0.5 x=97.5"
    );

    // 5. Expression: string-concat `layer('Tar'+'get')`, 3-hop dynamic `layer(n)`, and `position[0]` direct indexing.
    let expr_r26 = r##"{
        "w": 150, "h": 40, "fr": 30, "ip": 0, "op": 30,
        "layers": [
            {
                "ty": 4, "ind": 1, "nm": "A", "ip": 0, "op": 30,
                "ks": {"o": {"a": 0, "k": 0, "x": "var n=index+1; thisComp.layer(n).opacity.value"}},
                "shapes": [{"ty": "rc", "p": {"k": [25, 20]}, "s": {"k": [30, 30]}, "r": {"k": 0}}, {"ty": "fl", "c": {"k": [1,0,0,1]}, "o": {"k": 100}}]
            },
            {
                "ty": 4, "ind": 2, "nm": "B", "ip": 0, "op": 30,
                "ks": {"o": {"a": 0, "k": 0, "x": "thisComp.layer('Tar' + 'get').opacity.value"}},
                "shapes": [{"ty": "rc", "p": {"k": [75, 20]}, "s": {"k": [30, 30]}, "r": {"k": 0}}, {"ty": "fl", "c": {"k": [0,1,0,1]}, "o": {"k": 100}}]
            },
            {
                "ty": 4, "ind": 3, "nm": "Target", "ip": 0, "op": 30,
                "ks": {
                    "p": {"a": 0, "k": [80, 20]},
                    "o": {"a": 0, "k": 0, "x": "thisLayer.transform.position[0]"}
                },
                "shapes": [{"ty": "rc", "p": {"k": [45, 0]}, "s": {"k": [30, 30]}, "r": {"k": 0}}, {"ty": "fl", "c": {"k": [0,0,1,1]}, "o": {"k": 100}}]
            }
        ]
    }"##;
    let e26_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(expr_r26, LottieOptions::default()).unwrap()).unwrap();
    let e26_px = rasterize_rgba(
        &e26_asset,
        150,
        40,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        (pixel_at(&e26_px, 150, 125, 20)[3] as i32 - 204).abs() <= 4,
        "position[0] direct indexing -> 80% (~204)"
    );
    assert!(
        (pixel_at(&e26_px, 150, 75, 20)[3] as i32 - 204).abs() <= 4,
        "layer('Tar'+'get') -> 80% (~204)"
    );
    assert!(
        (pixel_at(&e26_px, 150, 25, 20)[3] as i32 - 204).abs() <= 4,
        "multi-hop dynamic layer(n) -> 80% (~204)"
    );
}

#[test]
fn lottie_round27_full_review_p1_p2_regressions() {
    // 1. Inverted mask with 50% opacity computes (1 - C) * 0.5 (left transparent, right 50% red).
    let inv_op50 = r##"{
        "w": 100, "h": 100, "fr": 30, "ip": 0, "op": 30,
        "layers": [{
            "ty": 1, "sw": 100, "sh": 100, "sc": "#ff0000", "ip": 0, "op": 30,
            "hasMask": true,
            "masksProperties": [{
                "mode": "a", "inv": true, "o": {"k": 50},
                "pt": {"k": {"c": true, "v": [[0,0],[50,0],[50,100],[0,100]], "i": [[0,0],[0,0],[0,0],[0,0]], "o": [[0,0],[0,0],[0,0],[0,0]]}}
            }]
        }]
    }"##;
    let io_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(inv_op50, LottieOptions::default()).unwrap()).unwrap();
    let io_px = rasterize_rgba(
        &io_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&io_px, 100, 25, 50)[3],
        0,
        "inverted mask o=50 left half must be transparent"
    );
    let io_r = pixel_at(&io_px, 100, 75, 50)[3];
    assert!(
        (io_r as i32 - 128).abs() <= 4,
        "inverted mask o=50 right half must be ~50% alpha (~128), got {io_r}"
    );

    // 2. Fill with zero-span Trim Path followed by full-span Trim Path must stay empty.
    let fill_zero_full_tm = r##"{
        "w": 100, "h": 100, "fr": 30, "ip": 0, "op": 30,
        "layers": [{
            "ty": 4, "ip": 0, "op": 30,
            "shapes": [
                {"ty": "rc", "p": {"k": [50, 50]}, "s": {"k": [80, 80]}, "r": {"k": 0}},
                {"ty": "tm", "s": {"k": 0}, "e": {"k": 0}, "o": {"k": 0}, "m": 1},
                {"ty": "tm", "s": {"k": 0}, "e": {"k": 100}, "o": {"k": 0}, "m": 1},
                {"ty": "fl", "c": {"k": [1, 0, 0, 1]}, "o": {"k": 100}}
            ]
        }]
    }"##;
    let fzf_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(fill_zero_full_tm, LottieOptions::default()).unwrap())
            .unwrap();
    let fzf_px = rasterize_rgba(
        &fzf_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&fzf_px, 100, 50, 50)[3],
        0,
        "fill with 0..0 then 0..100 trim must be transparent"
    );

    // 3. Non-zero winding fill with animated opposite-winding subgroup cuts center hole.
    let nz_sub_hole = r##"{
        "w": 100, "h": 100, "fr": 30, "ip": 0, "op": 30,
        "layers": [{
            "ty": 4, "ip": 0, "op": 30,
            "shapes": [
                {"ty": "sh", "ks": {"k": {"c": true, "v": [[10,10],[90,10],[90,90],[10,90]], "i": [[0,0],[0,0],[0,0],[0,0]], "o": [[0,0],[0,0],[0,0],[0,0]]}}},
                {"ty": "gr", "it": [
                    {"ty": "sh", "ks": {"k": {"c": true, "v": [[30,30],[30,70],[70,70],[70,30]], "i": [[0,0],[0,0],[0,0],[0,0]], "o": [[0,0],[0,0],[0,0],[0,0]]}}},
                    {"ty": "tr", "p": {"a": 1, "k": [{"t": 0, "s": [0,0], "e": [10,0]}, {"t": 30, "s": [10,0]}]}}
                ]},
                {"ty": "fl", "r": 1, "c": {"k": [1,0,0,1]}, "o": {"k": 100}}
            ]
        }]
    }"##;
    let nzh_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(nz_sub_hole, LottieOptions::default()).unwrap())
            .unwrap();
    let nzh_px = rasterize_rgba(
        &nzh_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&nzh_px, 100, 50, 50)[3],
        0,
        "non-zero animated subgroup opposite winding must cut center hole"
    );
    assert_eq!(pixel_at(&nzh_px, 100, 15, 50), [255, 0, 0, 255], "outer border must remain red");

    // 4. Auto-orient `ao: 1` rotates 40x10 bar moving along +Y by 90deg.
    let ao_json = r##"{
        "w": 100, "h": 100, "fr": 30, "ip": 0, "op": 30,
        "layers": [{
            "ty": 1, "sw": 40, "sh": 10, "sc": "#ff0000", "ao": 1, "ip": 0, "op": 30,
            "ks": {
                "a": {"k": [20, 5]},
                "p": {"a": 1, "k": [{"t": 0, "s": [50, 10], "e": [50, 90]}, {"t": 30, "s": [50, 90]}]},
                "r": {"k": 0}, "s": {"k": [100, 100]}, "o": {"k": 100}
            }
        }]
    }"##;
    let ao_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(ao_json, LottieOptions::default()).unwrap()).unwrap();
    let ao_mid = rasterize_rgba(
        &ao_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&ao_mid, 100, 50, 35)[3],
        255,
        "ao:1 +Y bar must cover (50,35) vertically"
    );
    assert_eq!(
        pixel_at(&ao_mid, 100, 35, 50)[3],
        0,
        "ao:1 +Y bar must not cover (35,50) horizontally"
    );

    // 5. Reverse `tm` crossing `op` shows layer promptly at comp frame 321 (local frame 159),
    // and partial-visibility `tm` preserves opacity hold keyframe `h: 1`.
    let rev_tm_op = r##"{
        "w": 40, "h": 40, "fr": 16, "ip": 0, "op": 480,
        "assets": [{"id": "sub", "layers": [{"ty": 1, "sw": 40, "sh": 40, "sc": "#ff0000", "ip": 80, "op": 160}]}],
        "layers": [{
            "ty": 0, "refId": "sub", "w": 40, "h": 40, "ip": 0, "op": 480, "st": 0, "sr": 1,
            "tm": {"a": 1, "k": [
                {"t": 0, "s": [30], "e": [15], "o": {"x": [0.5], "y": [0.5]}, "i": {"x": [0.5], "y": [0.5]}},
                {"t": 240, "s": [15], "e": [0], "o": {"x": [0.5], "y": [0.5]}, "i": {"x": [0.5], "y": [0.5]}},
                {"t": 480, "s": [0]}
            ]}
        }]
    }"##;
    let rto_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(rev_tm_op, LottieOptions::default()).unwrap())
            .unwrap();
    // Frame 321 at 16fps = 20062.5ms -> 20063ms
    let rto_f321 = rasterize_rgba(
        &rto_asset,
        40,
        40,
        RenderOptions {
            time_ms: Some(20063),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&rto_f321, 40, 20, 20),
        [255, 0, 0, 255],
        "reverse tm must show sub-layer at comp frame 321 (local 159)"
    );

    // 6. Expressions: split position `[0]`, cross-layer `layer('B').position[0]` no false intra-layer cycle,
    // and solid layer `thisLayer.width/height` reading `sw`/`sh`.
    let expr_r27 = r##"{
        "w": 200, "h": 60, "fr": 30, "ip": 0, "op": 30,
        "layers": [
            {
                "ty": 4, "ind": 1, "nm": "A", "ip": 0, "op": 30,
                "ks": {
                    "p": {"a": 0, "k": [0, 30], "x": "[thisLayer.opacity.value, 30]"},
                    "o": {"a": 0, "k": 10, "x": "thisComp.layer('B').position[0]"}
                },
                "shapes": [{"ty": "rc", "p": {"k": [0, 0]}, "s": {"k": [20, 20]}, "r": {"k": 0}}, {"ty": "fl", "c": {"k": [1,0,0,1]}, "o": {"k": 100}}]
            },
            {
                "ty": 4, "ind": 2, "nm": "B", "ip": 0, "op": 30,
                "ks": {
                    "p": {"s": true, "x": {"a": 0, "k": 80}, "y": {"a": 0, "k": 20}}
                },
                "shapes": []
            },
            {
                "ty": 1, "ind": 3, "sw": 40, "sh": 20, "sc": "#0000ff", "ip": 0, "op": 30,
                "ks": {
                    "a": {"k": [20, 10]},
                    "p": {"a": 0, "k": [0, 0], "x": "[120 + thisLayer.width / 2, 20 + thisLayer.height / 2]"}
                }
            }
        ]
    }"##;
    let e27_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(expr_r27, LottieOptions::default()).unwrap()).unwrap();
    let e27_px = rasterize_rgba(
        &e27_asset,
        200,
        60,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let a_red = pixel_at(&e27_px, 200, 80, 30);
    assert!(
        a_red[0] > 200 && (a_red[3] as i32 - 204).abs() <= 4,
        "split position[0] + no false cycle must place A at x=80 with 80% alpha, got {a_red:?}"
    );
    let a_blue = pixel_at(&e27_px, 200, 140, 30);
    assert_eq!(
        a_blue,
        [0, 0, 255, 255],
        "solid layer width/height must read sw=40,sh=20 placing center at (140,30)"
    );
}

#[test]
fn lottie_round28_full_review_p1_p2_regressions() {
    // 1. Parent layer `ao: 1` propagates auto-orient rotation to child layer.
    let parent_ao = r##"{
        "w": 120, "h": 120, "fr": 30, "ip": 0, "op": 60,
        "layers": [
            {
                "ty": 3, "ind": 1, "ao": 1, "ip": 0, "op": 60,
                "ks": {"p": {"a": 1, "k": [
                    {"t": 0, "s": [50, 20], "e": [50, 80], "o": {"x": 0.33, "y": 0.33}, "i": {"x": 0.67, "y": 0.67}},
                    {"t": 60, "s": [50, 80]}
                ]}}
            },
            {
                "ty": 1, "ind": 2, "parent": 1, "ip": 0, "op": 60,
                "sw": 10, "sh": 10, "sc": "#ff0000",
                "ks": {"p": {"k": [30, 0]}}
            }
        ]
    }"##;
    let pao_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(parent_ao, LottieOptions::default()).unwrap())
            .unwrap();
    let pao_mid = rasterize_rgba(
        &pao_asset,
        120,
        120,
        RenderOptions {
            time_ms: Some(1000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&pao_mid, 120, 45, 85),
        [255, 0, 0, 255],
        "parent ao=1 must rotate child +30x to +30y around (50,50)"
    );
    assert_eq!(
        pixel_at(&pao_mid, 120, 85, 55)[3],
        0,
        "child must not remain unrotated at (85,55)"
    );

    // 2. Inner trim 50% + outer trim 0% hides path.
    let nested_tm_zero = r##"{
        "w": 120, "h": 40, "fr": 30, "ip": 0, "op": 30,
        "layers": [{"ty": 4, "ip": 0, "op": 30, "shapes": [
            {"ty": "gr", "it": [
                {"ty": "sh", "ks": {"k": {"v": [[10,20],[110,20]], "i": [[0,0],[0,0]], "o": [[0,0],[0,0]], "c": false}}},
                {"ty": "st", "c": {"k": [1,0,0,1]}, "w": {"k": 4}},
                {"ty": "tm", "s": {"k": 0}, "e": {"k": 50}, "o": {"k": 0}, "m": 1},
                {"ty": "tr"}
            ]},
            {"ty": "tm", "s": {"k": 0}, "e": {"k": 0}, "o": {"k": 0}, "m": 1}
        ]}]
    }"##;
    let ntz_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(nested_tm_zero, LottieOptions::default()).unwrap())
            .unwrap();
    let ntz_px = rasterize_rgba(
        &ntz_asset,
        120,
        40,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(ntz_px.iter().all(|&b| b == 0), "outer 0% trim must override inner 50% trim");

    // 3. Outer m=2 trim across 2 sibling subgroups distributes cumulative length.
    let cross_sub_m2 = r##"{
        "w": 120, "h": 80, "fr": 30, "ip": 0, "op": 30,
        "layers": [{"ty": 4, "ip": 0, "op": 30, "shapes": [
            {"ty": "gr", "it": [
                {"ty": "sh", "ks": {"k": {"v": [[10,20],[110,20]], "i": [[0,0],[0,0]], "o": [[0,0],[0,0]], "c": false}}},
                {"ty": "st", "c": {"k": [1,0,0,1]}, "w": {"k": 4}},
                {"ty": "tr"}
            ]},
            {"ty": "gr", "it": [
                {"ty": "sh", "ks": {"k": {"v": [[10,60],[110,60]], "i": [[0,0],[0,0]], "o": [[0,0],[0,0]], "c": false}}},
                {"ty": "st", "c": {"k": [1,0,0,1]}, "w": {"k": 4}},
                {"ty": "tr"}
            ]},
            {"ty": "tm", "s": {"k": 0}, "e": {"k": 50}, "o": {"k": 0}, "m": 2}
        ]}]
    }"##;
    let csm_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(cross_sub_m2, LottieOptions::default()).unwrap())
            .unwrap();
    let csm_px = rasterize_rgba(
        &csm_asset,
        120,
        80,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&csm_px, 120, 90, 20),
        [255, 0, 0, 255],
        "first subgroup full 100px must render"
    );
    assert_eq!(
        pixel_at(&csm_px, 120, 30, 60)[3],
        0,
        "second subgroup must be hidden at 50% m=2 trim"
    );

    // 4. Dynamic `tm` with `"h": 1` hold keyframe holds position at frame 11 (t=550ms).
    let tm_hold = r##"{
        "w": 100, "h": 40, "fr": 20, "ip": 0, "op": 40,
        "assets": [{"id": "pc", "layers": [{
            "ty": 1, "ip": 0, "op": 180, "sw": 10, "sh": 10, "sc": "#ff0000",
            "ks": {"p": {"a": 1, "k": [{"t": 0, "s": [0, 15]}, {"t": 120, "s": [120, 15]}]}}
        }]}],
        "layers": [{
            "ty": 0, "refId": "pc", "ip": 0, "op": 40, "st": 0, "sr": 1,
            "tm": {"a": 1, "k": [{"t": 0, "s": [1], "h": 1}, {"t": 12, "s": [2]}]}
        }]
    }"##;
    let tmh_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(tm_hold, LottieOptions::default()).unwrap()).unwrap();
    let tmh_11 = rasterize_rgba(
        &tmh_asset,
        100,
        40,
        RenderOptions {
            time_ms: Some(550),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&tmh_11, 100, 25, 20),
        [255, 0, 0, 255],
        "tm hold must keep x=20 at frame 11"
    );
    assert_eq!(pixel_at(&tmh_11, 100, 35, 20)[3], 0, "tm hold must not interpolate toward x=30");

    // 5. Dynamic `tm` with overshoot Bezier (`y=1.5`) hits short `[24, 26)` visibility window at frame 1 (50ms).
    let tm_over = r##"{
        "w": 40, "h": 40, "fr": 20, "ip": 0, "op": 192,
        "assets": [{"id": "pc", "layers": [{
            "ty": 1, "ip": 24, "op": 26, "sw": 20, "sh": 20, "sc": "#ff0000",
            "ks": {"p": {"k": [10, 10]}}
        }]}],
        "layers": [{
            "ty": 0, "refId": "pc", "ip": 0, "op": 192, "st": 0, "sr": 1,
            "tm": {"a": 1, "k": [
                {"t": 0, "s": [0], "o": {"x": 0.33, "y": 1.5}, "i": {"x": 0.67, "y": 1.5}},
                {"t": 2, "s": [1]}
            ]}
        }]
    }"##;
    let tmo_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(tm_over, LottieOptions::default()).unwrap()).unwrap();
    let tmo_1 = rasterize_rgba(
        &tmo_asset,
        40,
        40,
        RenderOptions {
            time_ms: Some(50),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&tmo_1, 40, 20, 20),
        [255, 0, 0, 255],
        "overshoot tm must show [24,26) layer at frame 1"
    );

    // 6. Dynamic `tm` propagates to nested precomp (`ty: 0`).
    let tm_nested = r##"{
        "w": 200, "h": 40, "fr": 20, "ip": 0, "op": 192,
        "assets": [
            {"id": "inner", "layers": [{
                "ty": 1, "ip": 0, "op": 300, "sw": 10, "sh": 10, "sc": "#00ff00",
                "ks": {"p": {"a": 1, "k": [{"t": 0, "s": [0, 15]}, {"t": 192, "s": [192, 15]}]}}
            }]},
            {"id": "outer", "layers": [{
                "ty": 0, "refId": "inner", "ip": 0, "op": 300, "st": 0, "sr": 1
            }]}
        ],
        "layers": [{
            "ty": 0, "refId": "outer", "ip": 0, "op": 192, "st": 0, "sr": 1,
            "tm": {"a": 1, "k": [{"t": 0, "s": [0]}, {"t": 96, "s": [2.4]}, {"t": 192, "s": [9.6]}]}
        }]
    }"##;
    let tmn_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(tm_nested, LottieOptions::default()).unwrap())
            .unwrap();
    let tmn_96 = rasterize_rgba(
        &tmn_asset,
        200,
        40,
        RenderOptions {
            time_ms: Some(4800),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&tmn_96, 200, 52, 20),
        [0, 255, 0, 255],
        "nested precomp must track outer tm -> x=48 at frame 96"
    );
    assert_eq!(
        pixel_at(&tmn_96, 200, 100, 20)[3],
        0,
        "nested precomp must not run un-remapped at x=96"
    );

    // 7. Auto-orient preserves rotation `"h": 1` hold keyframe at frame 31.
    let ao_hold = r##"{
        "w": 200, "h": 100, "fr": 32, "ip": 0, "op": 128,
        "layers": [{
            "ty": 1, "ao": 1, "ip": 0, "op": 128, "sw": 40, "sh": 10, "sc": "#ff0000",
            "ks": {
                "a": {"k": [0, 5]},
                "p": {"a": 1, "k": [{"t": 0, "s": [20, 50]}, {"t": 128, "s": [148, 50]}]},
                "r": {"a": 1, "k": [{"t": 0, "s": [0], "h": 1}, {"t": 32, "s": [90]}]}
            }
        }]
    }"##;
    let aoh_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(ao_hold, LottieOptions::default()).unwrap()).unwrap();
    // Frame 31 = 31/32 s = 968.75ms -> 969ms. Position ~(51, 50), rotation still 0deg -> horizontal bar to x=91.
    let aoh_31 = rasterize_rgba(
        &aoh_asset,
        200,
        100,
        RenderOptions {
            time_ms: Some(969),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&aoh_31, 200, 80, 50),
        [255, 0, 0, 255],
        "ao=1 must preserve held 0deg rotation at frame 31"
    );
    assert_eq!(pixel_at(&aoh_31, 200, 51, 80)[3], 0, "ao=1 must not pre-rotate before frame 32");

    // 8. Polystar with nonlinear rapid end-rotation preserves radius (~100px) at frame 94 (4700ms).
    let poly_nl = r##"{
        "w": 240, "h": 240, "fr": 20, "ip": 0, "op": 96,
        "layers": [{"ty": 4, "ip": 0, "op": 96, "shapes": [
            {"ty": "sr", "sy": 2, "pt": {"a": 0, "k": 5}, "p": {"a": 0, "k": [120, 120]}, "or": {"a": 0, "k": 100},
             "r": {"a": 1, "k": [{"t": 0, "s": [0], "o": {"x": 1, "y": 0}, "i": {"x": 1, "y": 0}}, {"t": 96, "s": [180]}]}},
            {"ty": "fl", "c": {"k": [1, 0, 0, 1]}, "o": {"k": 100}}
        ]}]
    }"##;
    let pnl_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(poly_nl, LottieOptions::default()).unwrap()).unwrap();
    let pnl_94 = rasterize_rgba(
        &pnl_asset,
        240,
        240,
        RenderOptions {
            time_ms: Some(4700),
            ..Default::default()
        },
    )
    .unwrap();
    let lit_px = pnl_94.as_chunks::<4>().0.iter().filter(|p| p[3] > 200).count();
    // Area of regular pentagon with R=100 is ~23776 px; shrunk R=42.4 would be ~4275 px.
    assert!(lit_px > 20_000, "eased polystar must not shrink at frame 94, lit_px={lit_px}");

    // 9. Expressions: self `layer(index)`, referenced hold jump, `length(thisLayer.position)`,
    //    bare `effect(...)`, and dynamic `effect(1+1)`.
    let expr_r28 = r##"{
        "w": 160, "h": 80, "fr": 10, "ip": 0, "op": 10,
        "layers": [
            {
                "ty": 1, "ind": 1, "sw": 10, "sh": 10, "sc": "#ff0000", "ip": 0, "op": 10,
                "ks": {
                    "a": {"k": [5, 5]},
                    "p": {"a": 0, "k": [0, 15], "x": "[thisComp.layer(index).opacity.value, 15]"},
                    "o": {"a": 0, "k": 10, "x": "100"}
                }
            },
            {
                "ty": 1, "ind": 2, "sw": 10, "sh": 10, "sc": "#00ff00", "ip": 0, "op": 10,
                "ks": {
                    "a": {"k": [5, 5]},
                    "r": {"a": 1, "k": [{"t": 0, "s": [0], "h": 1}, {"t": 5, "s": [100]}]},
                    "o": {"a": 0, "k": 0, "x": "thisLayer.rotation.value"},
                    "p": {"a": 0, "k": [20, 35], "x": "[20 + thisLayer.opacity.valueAtTime(0.45), 35]"}
                }
            },
            {
                "ty": 1, "ind": 3, "sw": 10, "sh": 10, "sc": "#0000ff", "ip": 0, "op": 10,
                "ef": [{"nm": "Fade", "ty": 5, "ef": [{"nm": "Slider", "ty": 0, "v": {"a": 0, "k": 50}}]}],
                "ks": {
                    "a": {"k": [5, 5]},
                    "p": {"a": 0, "k": [30, 40]},
                    "o": {"a": 0, "k": 100, "x": "(length(thisLayer.position) + effect('Fade')('Slider').value) / 2"}
                }
            },
            {
                "ty": 1, "ind": 4, "sw": 10, "sh": 10, "sc": "#ffff00", "ip": 0, "op": 10,
                "ef": [
                    {"nm": "A", "ef": [{"nm": "Slider", "v": {"a": 0, "k": 0, "x": "thisLayer.effect(1+1)(1).value"}}]},
                    {"nm": "B", "ef": [{"nm": "Slider", "v": {"a": 0, "k": 10, "x": "80"}}]}
                ],
                "ks": {
                    "a": {"k": [5, 5]},
                    "p": {"k": [80, 60]},
                    "o": {"a": 0, "k": 100, "x": "thisLayer.effect(1)(1).value"}
                }
            }
        ]
    }"##;
    let e28_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(expr_r28, LottieOptions::default()).unwrap()).unwrap();
    let e28_0 = rasterize_rgba(
        &e28_asset,
        160,
        80,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&e28_0, 160, 100, 15),
        [255, 0, 0, 255],
        "self layer(index).opacity must bake opacity=100 before position"
    );
    let e28_600 = rasterize_rgba(
        &e28_asset,
        160,
        80,
        RenderOptions {
            time_ms: Some(600),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&e28_600, 160, 20, 35),
        [0, 255, 0, 255],
        "opacity.valueAtTime(0.45) must stay 0 before rotation hold jump at frame 5"
    );
    let blue_px = pixel_at(&e28_0, 160, 30, 40);
    assert!(
        blue_px[2] > 200 && (blue_px[3] as i32 - 128).abs() <= 4,
        "length(thisLayer.position)=50 + bare effect('Fade')=50 -> 50% alpha, got {blue_px:?}"
    );
    let yellow_px = pixel_at(&e28_0, 160, 80, 60);
    assert!(
        yellow_px[0] > 200 && yellow_px[1] > 200 && (yellow_px[3] as i32 - 204).abs() <= 4,
        "dynamic effect(1+1) must bake B=80 before A -> 80% alpha, got {yellow_px:?}"
    );
}

#[test]
fn lottie_round29_full_review_p1_p2_regressions() {
    // 1. Cross-subgroup `m: 2` trim updates live when sibling subgroup path shrinks at frame 15.
    let m2_anim_sib = r##"{
        "w": 200, "h": 100, "fr": 30, "ip": 0, "op": 30,
        "layers": [{
            "ty": 4,
            "shapes": [
                {"ty":"gr","it":[
                    {"ty":"rc","p":{"k":[50,50]},"s":{"a":1,"k":[
                        {"t":0,"s":[80,80],"h":1},
                        {"t":15,"s":[20,20]}
                    ]},"r":{"k":0}},
                    {"ty":"st","c":{"k":[1,0,0,1]},"w":{"k":4}}
                ]},
                {"ty":"gr","it":[
                    {"ty":"rc","p":{"k":[150,50]},"s":{"k":[80,80]},"r":{"k":0}},
                    {"ty":"st","c":{"k":[0,0,1,1]},"w":{"k":4}}
                ]},
                {"ty":"tm","m":2,"s":{"k":0},"e":{"k":50},"o":{"k":0}}
            ]
        }]
    }"##;
    let m2_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(m2_anim_sib, LottieOptions::default()).unwrap())
            .unwrap();
    let m2_0 = rasterize_rgba(
        &m2_asset,
        200,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let m2_600 = rasterize_rgba(
        &m2_asset,
        200,
        100,
        RenderOptions {
            time_ms: Some(600),
            ..Default::default()
        },
    )
    .unwrap();
    let count_blue = |buf: &[u8]| {
        buf.as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[2] > 200 && p[0] < 40 && p[3] > 200)
            .count()
    };
    assert_eq!(count_blue(&m2_0), 0, "at frame 0 blue rect must be hidden");
    assert!(
        count_blue(&m2_600) > 200,
        "after frame 15 blue rect must show ~120px stroke, got {}",
        count_blue(&m2_600)
    );

    // 2. Multiple Trim Paths on same subgroup: leading 0%..0% trim keeps path hidden even with later 0%..50% trim.
    let multi_tm = r##"{
        "w": 100, "h": 100, "fr": 30, "ip": 0, "op": 30,
        "layers": [{
            "ty": 4,
            "shapes": [
                {"ty":"gr","it":[
                    {"ty":"el","p":{"k":[50,50]},"s":{"k":[80,80]}},
                    {"ty":"st","c":{"k":[1,0,0,1]},"w":{"k":6}}
                ]},
                {"ty":"tm","m":1,"s":{"k":0},"e":{"k":0},"o":{"k":0}},
                {"ty":"tm","m":1,"s":{"k":0},"e":{"k":50},"o":{"k":0}}
            ]
        }]
    }"##;
    let mt_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(multi_tm, LottieOptions::default()).unwrap()).unwrap();
    let mt_px = rasterize_rgba(&mt_asset, 100, 100, RenderOptions::default()).unwrap();
    assert!(
        mt_px.as_chunks::<4>().0.iter().all(|p| p[3] == 0),
        "leading 0%..0% trim must keep subgroup empty"
    );

    // 3. Unclosed `layer(` inside JS comment must not panic; comment with `position` must not create cyclic dep.
    let comment_expr = r##"{
        "w": 160, "h": 80, "fr": 30, "ip": 0, "op": 30,
        "layers": [
            {
                "ty": 1, "ind": 1, "ip": 0, "op": 30, "sw": 20, "sh": 20, "sc": "#ff0000",
                "ks": {
                    "a": {"a":0,"k":[10,10]},
                    "p": {"a":0,"k":[30,30]},
                    "o": {"a":0,"k":0,"x":"100; // thisComp.layer("}
                }
            },
            {
                "ty": 1, "ind": 2, "ip": 0, "op": 30, "sw": 20, "sh": 20, "sc": "#00ff00",
                "ks": {
                    "a": {"a":0,"k":[10,10]},
                    "p": {"a":0,"k":[0,60],"x":"$bm_rt = [thisLayer.opacity.value, 60];"},
                    "o": {"a":0,"k":0,"x":"$bm_rt = 100; // drives position"}
                }
            }
        ]
    }"##;
    let ce_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(comment_expr, LottieOptions::default()).unwrap())
            .unwrap();
    let ce_px = rasterize_rgba(&ce_asset, 160, 80, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&ce_px, 160, 30, 30),
        [255, 0, 0, 255],
        "commented `thisComp.layer(` must not panic and must yield opacity 100"
    );
    assert_eq!(
        pixel_at(&ce_px, 160, 100, 60),
        [0, 255, 0, 255],
        "commented `position` must not create false cycle -> green rect at x=100"
    );

    // 4. Path identity expression `$bm_rt = value;` preserves Bezier triangle shape.
    let path_expr = r##"{
        "w": 100, "h": 100, "fr": 30, "ip": 0, "op": 30,
        "layers": [{
            "ty": 4, "ip": 0, "op": 30,
            "shapes": [
                {
                    "ty":"sh",
                    "ks":{
                        "a":0,
                        "k":{"v":[[10,10],[90,10],[50,90]],"i":[[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0]],"c":true},
                        "x":"$bm_rt = value;"
                    }
                },
                {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}
            ]
        }]
    }"##;
    let pe_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(path_expr, LottieOptions::default()).unwrap())
            .unwrap();
    let pe_px = rasterize_rgba(&pe_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&pe_px, 100, 50, 40),
        [255, 0, 0, 255],
        "path identity expression must preserve red triangle"
    );

    // 5. Precomp asset without `w`/`h` inherits dimensions from referencing `ty == 0` layer.
    let precomp_dims = r##"{
        "v":"5.12.2","w":400,"h":400,"fr":30,"ip":0,"op":30,
        "assets":[{
            "id":"A",
            "layers":[{
                "ty":1,"ind":1,"ip":0,"op":30,"sw":20,"sh":20,"sc":"#ff0000",
                "ks":{"a":{"a":0,"k":[10,10]},"p":{"a":0,"k":[0,0],"x":"$bm_rt = [thisComp.width/2, thisComp.height/2];"}}
            }]
        }],
        "layers":[{
            "ty":0,"ind":1,"refId":"A","w":100,"h":100,"ip":0,"op":30,"st":0,"sr":1,"ks":{}
        }]
    }"##;
    let pd_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(precomp_dims, LottieOptions::default()).unwrap())
            .unwrap();
    let pd_px = rasterize_rgba(&pd_asset, 400, 400, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&pd_px, 400, 50, 50),
        [255, 0, 0, 255],
        "precomp asset inheriting w=100,h=100 must place solid at (50,50)"
    );
    assert_eq!(
        pixel_at(&pd_px, 400, 200, 200)[3],
        0,
        "must not place solid at root comp center (200,200)"
    );

    // 6. Two-point star (`sy: 1, pt: 2`) renders 4-vertex diamond instead of 3-point star.
    let star2 = r##"{
        "w": 100, "h": 100, "fr": 30, "ip": 0, "op": 30,
        "layers": [{
            "ty": 4, "ip": 0, "op": 30,
            "shapes": [
                {"ty":"sr","sy":1,"pt":{"a":0,"k":2},"p":{"a":0,"k":[50,50]},"r":{"a":0,"k":0},"or":{"a":0,"k":40},"ir":{"a":0,"k":20},"os":{"a":0,"k":0},"is":{"a":0,"k":0}},
                {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}
            ]
        }]
    }"##;
    let s2_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(star2, LottieOptions::default()).unwrap()).unwrap();
    let s2_px = rasterize_rgba(&s2_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&s2_px, 100, 50, 85),
        [255, 0, 0, 255],
        "2-point star diamond bottom tip at (50,85) must be red"
    );
    assert_eq!(
        pixel_at(&s2_px, 100, 80, 67)[3],
        0,
        "2-point star must not have 3-point star bottom-right tip at (80,67)"
    );
}

#[test]
fn lottie_round30_full_review_p1_p2_regressions() {
    // 1. Sequential multiple Trim Paths (50% then 50% -> 25% = 25px ending at x=35).
    let seq_tm = r##"{
        "w":120,"h":40,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ip":0,"op":30,"ks":{},
            "shapes":[
                {"ty":"sh","ks":{"a":0,"k":{"c":false,"v":[[10,20],[110,20]],"i":[[0,0],[0,0]],"o":[[0,0],[0,0]]}}},
                {"ty":"tm","m":1,"s":{"k":0},"e":{"k":50},"o":{"k":0}},
                {"ty":"tm","m":1,"s":{"k":0},"e":{"k":50},"o":{"k":0}},
                {"ty":"st","c":{"k":[1,0,0,1]},"o":{"k":100},"w":{"k":6}}
            ]
        }]
    }"##;
    let st_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(seq_tm, LottieOptions::default()).unwrap()).unwrap();
    let st_px = rasterize_rgba(&st_asset, 120, 40, RenderOptions::default()).unwrap();
    assert_eq!(pixel_at(&st_px, 120, 25, 20), [255, 0, 0, 255], "first 25px must be red");
    assert_eq!(pixel_at(&st_px, 120, 45, 20)[3], 0, "beyond 25% (x=35) must be transparent");

    // 2. Outer stroke keeps unscaled width=10px when painting animated-scale subgroup.
    let outer_st = r##"{
        "w":360,"h":160,"fr":30,"ip":0,"op":60,
        "layers":[{
            "ty":4,"ip":0,"op":60,"ks":{},
            "shapes":[
                {"ty":"gr","it":[
                    {"ty":"sh","ks":{"a":0,"k":{"c":false,"v":[[10,30],[110,30]],"i":[[0,0],[0,0]],"o":[[0,0],[0,0]]}}},
                    {"ty":"tr","p":{"k":[0,0]},"a":{"k":[0,0]},
                     "s":{"a":1,"k":[
                       {"t":0,"s":[100,100],"e":[300,300],"o":{"x":[0.33],"y":[0.33]},"i":{"x":[0.67],"y":[0.67]}},
                       {"t":30,"s":[300,300]}
                     ]},"r":{"k":0},"o":{"k":100}}
                ]},
                {"ty":"st","c":{"k":[1,0,0,1]},"o":{"k":100},"w":{"k":10}}
            ]
        }]
    }"##;
    let os_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(outer_st, LottieOptions::default()).unwrap()).unwrap();
    let os_1000 = rasterize_rgba(
        &os_asset,
        360,
        160,
        RenderOptions {
            time_ms: Some(1000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&os_1000, 360, 180, 90),
        [255, 0, 0, 255],
        "scaled stroke center y=90 must be red"
    );
    assert_eq!(
        pixel_at(&os_1000, 360, 180, 78)[3],
        0,
        "unscaled 10px stroke must not extend to y=78"
    );

    // 3. `m: 2` trim between direct path and animated subgroup accumulates both 100px lengths.
    let m2_direct_sub = r##"{
        "w":180,"h":120,"fr":30,"ip":0,"op":60,
        "layers":[{
            "ty":4,"ip":0,"op":60,"ks":{},
            "shapes":[
                {"ty":"sh","ks":{"a":0,"k":{"c":false,"v":[[10,30],[110,30]],"i":[[0,0],[0,0]],"o":[[0,0],[0,0]]}}},
                {"ty":"gr","it":[
                    {"ty":"sh","ks":{"a":0,"k":{"c":false,"v":[[10,90],[110,90]],"i":[[0,0],[0,0]],"o":[[0,0],[0,0]]}}},
                    {"ty":"tr","p":{"a":1,"k":[
                      {"t":0,"s":[0,0],"e":[40,0],"o":{"x":[0.33],"y":[0.33]},"i":{"x":[0.67],"y":[0.67]}},
                      {"t":30,"s":[40,0]}
                    ]},"a":{"k":[0,0]},"s":{"k":[100,100]},"r":{"k":0},"o":{"k":100}}
                ]},
                {"ty":"tm","m":2,"s":{"k":0},"e":{"k":50},"o":{"k":0}},
                {"ty":"st","c":{"k":[1,0,0,1]},"o":{"k":100},"w":{"k":6}}
            ]
        }]
    }"##;
    let md_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(m2_direct_sub, LottieOptions::default()).unwrap())
            .unwrap();
    let md_px = rasterize_rgba(
        &md_asset,
        180,
        120,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&md_px, 180, 95, 30),
        [255, 0, 0, 255],
        "first 100px path must be fully visible"
    );
    assert_eq!(
        pixel_at(&md_px, 180, 30, 90)[3],
        0,
        "second 100px path must be hidden at 50% m:2 trim"
    );

    // 4. Animated Bezier path identity expression `$bm_rt = value;` interpolates midframe.
    let anim_path_expr = r##"{
        "w":200,"h":100,"fr":25,"ip":0,"op":20,
        "layers":[{
            "ty":4,"ind":1,"ip":0,"op":20,"ks":{},
            "shapes":[
                {"ty":"sh","ks":{"a":1,"x":"$bm_rt = value;","k":[
                    {"t":0,"s":[{"c":true,"v":[[0,0],[80,0],[0,80]],"i":[[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0]]}]},
                    {"t":10,"s":[{"c":true,"v":[[0,0],[160,0],[0,80]],"i":[[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0]]}]}
                ]}},
                {"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}
            ]
        }]
    }"##;
    let ape_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(anim_path_expr, LottieOptions::default()).unwrap())
            .unwrap();
    let ape_200 = rasterize_rgba(
        &ape_asset,
        200,
        100,
        RenderOptions {
            time_ms: Some(200),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&ape_200, 200, 100, 5),
        [255, 0, 0, 255],
        "animated path identity expr at frame 5 must extend past x=100"
    );

    // 5. Polystar changing `pt` 3 -> 4 keeps `p` smoothly moving at frame 5 (x=180).
    let poly_move = r##"{
        "w":400,"h":160,"fr":25,"ip":0,"op":240,
        "layers":[{
            "ty":4,"ind":1,"ip":0,"op":240,"ks":{},
            "shapes":[
                {"ty":"sr","sy":2,"pt":{"a":1,"k":[{"t":0,"s":[3]},{"t":10,"s":[4]}]},
                 "p":{"a":1,"k":[{"t":0,"s":[60,80]},{"t":10,"s":[300,80]}]},
                 "or":{"k":40},"r":{"k":0},"os":{"k":0}},
                {"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}
            ]
        }]
    }"##;
    let pm_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(poly_move, LottieOptions::default()).unwrap())
            .unwrap();
    let pm_200 = rasterize_rgba(
        &pm_asset,
        400,
        160,
        RenderOptions {
            time_ms: Some(200),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&pm_200, 400, 180, 80),
        [255, 0, 0, 255],
        "polystar center at frame 5 must be at (180,80), not frozen at (60,80)"
    );

    // 6. Clipped out-of-window steep CubicBezier preserves initial speed at frame 3 (~x=389).
    let steep_clip = r##"{
        "w":1100,"h":200,"fr":25,"ip":0,"op":240,
        "layers":[{
            "ty":4,"ind":1,"ip":0,"op":240,"ks":{"p":{"k":[0,0]}},
            "shapes":[
                {"ty":"el","p":{"a":1,"k":[
                    {"t":0,"s":[40,100],"o":{"x":0.01,"y":1},"i":{"x":0.1,"y":1}},
                    {"t":300,"s":[1040,100]}
                ]},"s":{"k":[80,20]}},
                {"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}
            ]
        }]
    }"##;
    let sc_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(steep_clip, LottieOptions::default()).unwrap())
            .unwrap();
    let sc_120 = rasterize_rgba(
        &sc_asset,
        1100,
        200,
        RenderOptions {
            time_ms: Some(120),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&sc_120, 1100, 389, 100),
        [255, 0, 0, 255],
        "clipped steep cubic bezier at frame 3 must reach x=389"
    );

    // 7. Expressions: bare `transform.position[0]`, split `xPosition`, identifier boundary `positionRatio`.
    let expr_r30 = r##"{
        "w":300,"h":120,"fr":25,"ip":0,"op":100,
        "layers":[
            {
                "ty":1,"ind":1,"ip":0,"op":100,"sw":20,"sh":20,"sc":"#ff0000",
                "ks":{"a":{"k":[10,10]},"p":{"k":[100,20]},"o":{"a":0,"k":0,"x":"$bm_rt = transform.position[0];"}}
            },
            {
                "ty":1,"ind":2,"ip":0,"op":100,"sw":20,"sh":20,"sc":"#00ff00",
                "ks":{"a":{"k":[10,10]},"p":{"s":true,"x":{"a":0,"k":100},"y":{"a":0,"k":55}},"o":{"a":0,"k":0,"x":"$bm_rt = thisLayer.transform.xPosition;"}}
            },
            {
                "ty":1,"ind":3,"ip":0,"op":100,"sw":20,"sh":20,"sc":"#0000ff",
                "ks":{
                    "a":{"k":[10,10]},
                    "p":{"a":0,"k":[10,90],"x":"$bm_rt = [thisLayer.opacity.value * 2, 90];"},
                    "o":{"a":0,"k":0,"x":"var positionRatio = time / thisComp.duration; $bm_rt = 100 * positionRatio;"}
                }
            }
        ]
    }"##;
    let e30_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(expr_r30, LottieOptions::default()).unwrap()).unwrap();
    let e30_2000 = rasterize_rgba(
        &e30_asset,
        300,
        120,
        RenderOptions {
            time_ms: Some(2000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&e30_2000, 300, 100, 20),
        [255, 0, 0, 255],
        "bare transform.position[0] must yield opacity 100"
    );
    assert_eq!(
        pixel_at(&e30_2000, 300, 100, 55),
        [0, 255, 0, 255],
        "thisLayer.transform.xPosition must yield opacity 100"
    );
    let bpx = pixel_at(&e30_2000, 300, 100, 90);
    assert!(
        bpx[2] > 200 && (i32::from(bpx[3]) - 128).abs() <= 6,
        "positionRatio must not create false cycle -> blue at x=100, 50% alpha: {bpx:?}"
    );

    // 8. Auto-orient (`ao: 1`) before first position keyframe adopts initial motion tangent (90deg downward).
    let ao_pre = r##"{
        "w":400,"h":400,"fr":25,"ip":0,"op":100,
        "layers":[{
            "ty":4,"ind":1,"ao":1,"ip":0,"op":100,
            "ks":{"p":{"a":1,"k":[{"t":30,"s":[200,100]},{"t":60,"s":[200,300]}]},"r":{"k":0},"s":{"k":[100,100]},"a":{"k":[0,0]},"o":{"k":100}},
            "shapes":[
                {"ty":"el","p":{"k":[0,0]},"s":{"k":[80,20]}},
                {"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}
            ]
        }]
    }"##;
    let ao_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(ao_pre, LottieOptions::default()).unwrap()).unwrap();
    let ao_0 = rasterize_rgba(
        &ao_asset,
        400,
        400,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&ao_0, 400, 200, 130),
        [255, 0, 0, 255],
        "ao=1 before frame 30 must orient 90deg vertically covering (200,130)"
    );
    assert_eq!(
        pixel_at(&ao_0, 400, 230, 100)[3],
        0,
        "ao=1 before frame 30 must not stay horizontal at (230,100)"
    );
}

#[test]
fn lottie_round31_full_review_p1_p2_regressions() {
    // 1. Multiple trims with non-zero offset compose sequentially (50..100 + 0..50@90deg -> [62.5%, 87.5%]).
    let multi_off_trim = r##"{
        "w":200,"h":40,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ind":1,"ip":0,"op":30,"ks":{"p":{"k":[0,0]}},
            "shapes":[
                {"ty":"sh","ks":{"a":0,"k":{"v":[[0,20],[200,20]],"i":[[0,0],[0,0]],"o":[[0,0],[0,0]],"c":false}}},
                {"ty":"st","c":{"k":[1,0,0,1]},"o":{"k":100},"w":{"k":10}},
                {"ty":"tm","s":{"k":50},"e":{"k":100},"o":{"k":0},"m":1},
                {"ty":"tm","s":{"k":0},"e":{"k":50},"o":{"k":90},"m":1}
            ]
        }]
    }"##;
    let mot_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(multi_off_trim, LottieOptions::default()).unwrap())
            .unwrap();
    let mot_px = rasterize_rgba(&mot_asset, 200, 40, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&mot_px, 200, 80, 20)[3],
        0,
        "composed offset trim must skip x=80 (40%)"
    );
    assert_eq!(
        pixel_at(&mot_px, 200, 150, 20),
        [255, 0, 0, 255],
        "composed offset trim must paint x=150 (75%)"
    );

    // 2. trim_fill with trailing static 0..100% trim still animates earlier animated trim.
    let trailing_full_fill = r##"{
        "w":100,"h":100,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ind":1,"ip":0,"op":30,"ks":{"p":{"k":[0,0]}},
            "shapes":[
                {"ty":"rc","p":{"k":[50,50]},"s":{"k":[80,80]},"r":{"k":0}},
                {"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}},
                {"ty":"tm","s":{"k":0},"e":{"a":1,"k":[{"t":0,"s":[0]},{"t":30,"s":[100]}]},"o":{"k":0},"m":1},
                {"ty":"tm","s":{"k":0},"e":{"k":100},"o":{"k":0},"m":1}
            ]
        }]
    }"##;
    let tff_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(trailing_full_fill, LottieOptions::default()).unwrap(),
    )
    .unwrap();
    let tff_0 = rasterize_rgba(
        &tff_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let tff_900 = rasterize_rgba(
        &tff_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(900),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&tff_0, 100, 50, 50)[3],
        0,
        "trailing full trim must not hide animated trim at t=0"
    );
    assert_eq!(
        pixel_at(&tff_900, 100, 50, 50),
        [255, 0, 0, 255],
        "animated trim must fill rect at t=900ms"
    );

    // 3. Parent gradient fill stays anchored in parent space when painting a single animated subgroup.
    let grad_single_sg = r##"{
        "w":100,"h":40,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ind":1,"ip":0,"op":30,"ks":{"p":{"k":[0,0]}},
            "shapes":[
                {
                    "ty":"gr",
                    "it":[
                        {"ty":"rc","p":{"k":[20,20]},"s":{"k":[40,40]},"r":{"k":0}},
                        {"ty":"tr","p":{"a":1,"k":[{"t":0,"s":[0,0]},{"t":30,"s":[60,0]}]}}
                    ]
                },
                {
                    "ty":"gf","t":1,"o":{"k":100},"s":{"k":[0,20]},"e":{"k":[100,20]},
                    "g":{"p":2,"k":{"k":[0,1,0,0,1,0,0,1]}}
                }
            ]
        }]
    }"##;
    let gsg_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(grad_single_sg, LottieOptions::default()).unwrap())
            .unwrap();
    let gsg_900 = rasterize_rgba(
        &gsg_asset,
        100,
        40,
        RenderOptions {
            time_ms: Some(900),
            ..Default::default()
        },
    )
    .unwrap();
    let p_right = pixel_at(&gsg_900, 100, 74, 20);
    assert!(
        p_right[2] > p_right[0] + 50,
        "parent gradient at x=74 must be predominantly blue, not moved red: {p_right:?}"
    );

    // 4. Outer stroke over scaled subgroup with inner static trim keeps outer stroke unscaled.
    let inner_trim_outer_st = r##"{
        "w":100,"h":100,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ind":1,"ip":0,"op":30,"ks":{"p":{"k":[0,0]}},
            "shapes":[
                {
                    "ty":"gr",
                    "it":[
                        {"ty":"sh","ks":{"a":0,"k":{"v":[[0,0],[20,0]],"i":[[0,0],[0,0]],"o":[[0,0],[0,0]],"c":false}}},
                        {"ty":"tm","s":{"k":0},"e":{"k":50},"o":{"k":0},"m":1},
                        {"ty":"tr","p":{"k":[10,50]},"s":{"a":1,"k":[{"t":0,"s":[500,500]},{"t":30,"s":[500,500]}]}}
                    ]
                },
                {"ty":"st","c":{"k":[1,0,0,1]},"o":{"k":100},"w":{"k":4}}
            ]
        }]
    }"##;
    let itos_asset = CompiledAsset::decode(
        &compile_lottie_to_bytes(inner_trim_outer_st, LottieOptions::default()).unwrap(),
    )
    .unwrap();
    let itos_px = rasterize_rgba(&itos_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&itos_px, 100, 35, 50),
        [255, 0, 0, 255],
        "trimmed line midpoint x=35 must be painted"
    );
    assert_eq!(
        pixel_at(&itos_px, 100, 35, 44)[3],
        0,
        "outer stroke width=4 must stay unscaled (not 20px)"
    );

    // 5. Auto-orient (`ao: 1`) sharp 90deg corner stays 0deg on horizontal leg and 90deg on vertical leg.
    let ao_corner = r##"{
        "w":400,"h":400,"fr":30,"ip":0,"op":960,
        "layers":[{
            "ty":4,"ind":1,"ao":1,"ip":0,"op":960,
            "ks":{
                "p":{"a":1,"k":[{"t":0,"s":[100,100]},{"t":15,"s":[250,100]},{"t":30,"s":[250,250]}]},
                "r":{"k":0},"s":{"k":[100,100]},"a":{"k":[0,0]},"o":{"k":100}
            },
            "shapes":[
                {"ty":"rc","p":{"k":[0,0]},"s":{"k":[60,12]},"r":{"k":0}},
                {"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}
            ]
        }]
    }"##;
    let aoc_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(ao_corner, LottieOptions::default()).unwrap())
            .unwrap();
    let aoc_333 = rasterize_rgba(
        &aoc_asset,
        400,
        400,
        RenderOptions {
            time_ms: Some(333),
            ..Default::default()
        },
    )
    .unwrap();
    // At frame 10 (333ms), pos is (200, 100), orientation must be 0deg (horizontal, so (220, 100) is red and (200, 120) is transparent).
    assert_eq!(
        pixel_at(&aoc_333, 400, 220, 100),
        [255, 0, 0, 255],
        "horizontal leg at frame 10 must orient 0deg"
    );
    assert_eq!(
        pixel_at(&aoc_333, 400, 200, 120)[3],
        0,
        "horizontal leg at frame 10 must not rotate toward 45deg"
    );

    // 6. Expressions: split xPosition -> yPosition, cross-layer acyclic property chain (A.p -> B.r -> A.o), $bm_sum string concat.
    let expr_r31 = r##"{
        "w":300,"h":300,"fr":30,"ip":0,"op":30,
        "layers":[
            {
                "ty":1,"ind":1,"nm":"SplitPos","ip":0,"op":30,"sw":20,"sh":20,"sc":"#ff0000",
                "ks":{
                    "a":{"k":[10,10]},
                    "p":{"s":true,"x":{"a":0,"k":0,"x":"$bm_rt = 200;"},"y":{"a":0,"k":0,"x":"$bm_rt = thisLayer.transform.xPosition.value;"}}
                }
            },
            {
                "ty":1,"ind":2,"nm":"A","ip":0,"op":30,"sw":20,"sh":20,"sc":"#00ff00",
                "ks":{
                    "a":{"k":[10,10]},
                    "p":{"a":0,"k":[100,50]},
                    "o":{"a":0,"k":0,"x":"$bm_rt = thisComp.layer('B').rotation.value;"}
                }
            },
            {
                "ty":3,"ind":3,"nm":"B","ip":0,"op":30,
                "ks":{"r":{"a":0,"k":0,"x":"$bm_rt = thisComp.layer('A').position[0];"}}
            },
            {
                "ty":1,"ind":4,"nm":"Output","ip":0,"op":30,"sw":20,"sh":20,"sc":"#0000ff",
                "ks":{
                    "a":{"k":[10,10]},
                    "p":{"k":[50,150]},
                    "o":{"a":0,"k":100,"x":"$bm_rt = thisComp.layer($bm_sum('Control ', index)).opacity.value;"}
                }
            },
            {
                "ty":3,"ind":5,"nm":"Control 4","ip":0,"op":30,
                "ks":{"o":{"a":0,"k":0}}
            }
        ]
    }"##;
    let e31_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(expr_r31, LottieOptions::default()).unwrap()).unwrap();
    let e31_px = rasterize_rgba(&e31_asset, 300, 300, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&e31_px, 300, 200, 200),
        [255, 0, 0, 255],
        "split yPosition reading baked xPosition must place layer at (200,200)"
    );
    assert_eq!(
        pixel_at(&e31_px, 300, 100, 50),
        [0, 255, 0, 255],
        "acyclic cross-layer A.p->B.r->A.o must yield A opacity 100"
    );
    assert_eq!(
        pixel_at(&e31_px, 300, 50, 150)[3],
        0,
        "$bm_sum('Control ', index) must match 'Control 4' with opacity 0"
    );
}

#[test]
fn lottie_round32_full_review_p1_p2_regressions() {
    // 1. Subgroup with opacity=50% and scale=300% under outer stroke keeps stroke width unscaled (8px, not 24px).
    let op_scaled_st = r##"{
        "w":120,"h":120,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ind":1,"ip":0,"op":30,"ks":{"p":{"k":[0,0]}},
            "shapes":[
                {
                    "ty":"gr",
                    "it":[
                        {"ty":"rc","p":{"k":[20,20]},"s":{"k":[20,20]},"r":{"k":0}},
                        {"ty":"tr","s":{"k":[300,300]},"o":{"k":50}}
                    ]
                },
                {"ty":"st","c":{"k":[1,0,0,1]},"w":{"k":8},"o":{"k":100}}
            ]
        }]
    }"##;
    let oss_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(op_scaled_st, LottieOptions::default()).unwrap())
            .unwrap();
    let oss_px = rasterize_rgba(&oss_asset, 120, 120, RenderOptions::default()).unwrap();
    let p_edge = pixel_at(&oss_px, 120, 30, 60);
    assert!(
        p_edge[0] > 180 && (i32::from(p_edge[3]) - 128).abs() <= 10,
        "subgroup edge at (30,60) must be ~50% red: {p_edge:?}"
    );
    assert_eq!(
        pixel_at(&oss_px, 120, 22, 60)[3],
        0,
        "outer stroke width=8 must stay unscaled so (22,60) is transparent"
    );

    // 2. Shared even-odd fill across direct rect + animated subgroup with partial trim cancels overlap.
    let eo_trim_sg = r##"{
        "w":120,"h":120,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ind":1,"ip":0,"op":30,"ks":{"p":{"k":[0,0]}},
            "shapes":[
                {"ty":"rc","p":{"k":[60,60]},"s":{"k":[80,80]},"r":{"k":0}},
                {
                    "ty":"gr",
                    "it":[
                        {"ty":"rc","p":{"k":[60,60]},"s":{"k":[80,80]},"r":{"k":0}},
                        {"ty":"tr","p":{"a":1,"k":[{"t":0,"s":[0,0],"h":1},{"t":15,"s":[10,0]}]}}
                    ]
                },
                {"ty":"tm","s":{"k":0},"e":{"k":75},"o":{"k":0},"m":1},
                {"ty":"fl","r":2,"c":{"k":[1,0,0,1]},"o":{"k":100}}
            ]
        }]
    }"##;
    let ets_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(eo_trim_sg, LottieOptions::default()).unwrap())
            .unwrap();
    let ets_0 = rasterize_rgba(
        &ets_asset,
        120,
        120,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&ets_0, 120, 60, 60)[3],
        0,
        "coincident trimmed rects under shared even-odd fill must cancel at t=0"
    );

    // 3. Outer m:2 (individually) trim includes unflattened subgroup length when trimming direct path.
    let m2_direct_sg = r##"{
        "w":120,"h":120,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ind":1,"ip":0,"op":30,"ks":{"p":{"k":[0,0]}},
            "shapes":[
                {"ty":"sh","ks":{"k":{"c":false,"v":[[20,30],[100,30]],"i":[[0,0],[0,0]],"o":[[0,0],[0,0]]}}},
                {
                    "ty":"gr",
                    "it":[
                        {"ty":"sh","ks":{"k":{"c":false,"v":[[20,90],[100,90]],"i":[[0,0],[0,0]],"o":[[0,0],[0,0]]}}},
                        {"ty":"tr","o":{"k":50}}
                    ]
                },
                {"ty":"tm","s":{"k":0},"e":{"k":50},"o":{"k":0},"m":2},
                {"ty":"st","c":{"k":[1,0,0,1]},"w":{"k":8},"o":{"k":100}}
            ]
        }]
    }"##;
    let m2d_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(m2_direct_sg, LottieOptions::default()).unwrap())
            .unwrap();
    let m2d_px = rasterize_rgba(&m2d_asset, 120, 120, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&m2d_px, 120, 90, 30),
        [255, 0, 0, 255],
        "first line must be 100% painted (80/160 = 50% total)"
    );
    assert_eq!(pixel_at(&m2d_px, 120, 50, 90)[3], 0, "second line must be trimmed out");

    // 4. Multiple trims where one is static (0..50%) and one is animated (0..50% -> 80%) compose sequentially.
    let static_anim_trim = r##"{
        "w":120,"h":100,"fr":30,"ip":0,"op":60,
        "layers":[{
            "ty":4,"ind":1,"ip":0,"op":60,"ks":{"p":{"k":[0,0]}},
            "shapes":[
                {"ty":"sh","ks":{"a":0,"k":{"v":[[10,50],[110,50]],"i":[[0,0],[0,0]],"o":[[0,0],[0,0]],"c":false}}},
                {"ty":"tm","m":1,"s":{"k":0},"e":{"k":50},"o":{"k":0}},
                {"ty":"tm","m":1,"s":{"k":0},"e":{"a":1,"k":[{"t":0,"s":[50]},{"t":60,"s":[80]}]},"o":{"k":0}},
                {"ty":"st","c":{"k":[1,0,0,1]},"o":{"k":100},"w":{"k":6},"lc":1}
            ]
        }]
    }"##;
    let sat_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(static_anim_trim, LottieOptions::default()).unwrap())
            .unwrap();
    let sat_0 = rasterize_rgba(
        &sat_asset,
        120,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&sat_0, 120, 25, 50),
        [255, 0, 0, 255],
        "composed trim at t=0 covers [10, 35]"
    );
    assert_eq!(
        pixel_at(&sat_0, 120, 45, 50)[3],
        0,
        "composed trim at t=0 must stop at x=35 (25px), not x=60"
    );

    // 5. Auto-orient preserves eased rotation keyframe curve inside long comp (frame 5 in 0..640).
    let ao_eased_rot = r##"{
        "w":200,"h":200,"fr":50,"ip":0,"op":640,
        "layers":[{
            "ty":4,"ind":1,"ao":1,"ip":0,"op":640,
            "ks":{
                "p":{"a":1,"k":[{"t":0,"s":[100,100]},{"t":640,"s":[100,200]}]},
                "r":{"a":1,"k":[{"t":0,"s":[0],"o":{"x":[0.25],"y":[0]},"i":{"x":[0.75],"y":[0]}},{"t":10,"s":[180]}]},
                "s":{"k":[100,100]},"a":{"k":[0,0]},"o":{"k":100}
            },
            "shapes":[
                {"ty":"rc","p":{"k":[40,0]},"s":{"k":[40,12]},"r":{"k":0}},
                {"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}
            ]
        }]
    }"##;
    let aer_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(ao_eased_rot, LottieOptions::default()).unwrap())
            .unwrap();
    let aer_100 = rasterize_rgba(
        &aer_asset,
        200,
        200,
        RenderOptions {
            time_ms: Some(100),
            ..Default::default()
        },
    )
    .unwrap();
    // At frame 5 (100ms), total angle ~ 90 + 22.5 = 112.5deg (pointing down-left: (85, 138)), NOT 180deg (pointing straight left: (60, 101)).
    assert_eq!(
        pixel_at(&aer_100, 200, 85, 138),
        [255, 0, 0, 255],
        "eased rotation at frame 5 must orient near 112.5deg"
    );
    assert_eq!(
        pixel_at(&aer_100, 200, 60, 101)[3],
        0,
        "eased rotation at frame 5 must not jump linearly to 180deg"
    );

    // 6. Expressions: local variable `ctrl.position[0]`, `key(1)[0]`, and bare `inPoint`/`outPoint`.
    let expr_r32 = r##"{
        "w":200,"h":120,"fr":30,"ip":0,"op":90,
        "layers":[
            {
                "ty":4,"ind":1,"ip":0,"op":90,
                "ks":{
                    "p":{"a":0,"k":[0,0],"x":"$bm_rt = [transform.rotation.value, 30];"},
                    "r":{"a":0,"k":20,"x":"var ctrl = thisComp.layer('Control'); $bm_rt = ctrl.position[0];"}
                },
                "shapes":[{"ty":"el","p":{"k":[0,0]},"s":{"k":[16,16]}},{"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}]
            },
            {
                "ty":3,"ind":2,"nm":"Control","ip":0,"op":90,
                "ks":{"p":{"a":0,"k":[120,30]}}
            },
            {
                "ty":1,"ind":3,"ip":0,"op":90,"sw":16,"sh":16,"sc":"#00ff00",
                "ks":{
                    "a":{"k":[8,8]},
                    "p":{"a":1,"k":[{"t":0,"s":[120,60]},{"t":90,"s":[180,90]}],"x":"$bm_rt = [key(1)[0], value[1]];"}
                }
            },
            {
                "ty":1,"ind":4,"ip":30,"op":90,"sw":20,"sh":20,"sc":"#0000ff",
                "ks":{
                    "a":{"k":[10,10]},
                    "p":{"k":[50,90]},
                    "o":{"a":0,"k":100,"x":"$bm_rt = linear(time, inPoint, outPoint, 0, 100);"}
                }
            }
        ]
    }"##;
    let e32_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(expr_r32, LottieOptions::default()).unwrap()).unwrap();
    let e32_2000 = rasterize_rgba(
        &e32_asset,
        200,
        120,
        RenderOptions {
            time_ms: Some(2000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&e32_2000, 200, 120, 30),
        [255, 0, 0, 255],
        "local var ctrl.position[0] must converge r=120 -> p=(120,30)"
    );
    assert_eq!(
        pixel_at(&e32_2000, 200, 120, 80),
        [0, 255, 0, 255],
        "key(1)[0] must preserve x=120 at t=2s (y=80)"
    );
    let blue_mid = pixel_at(&e32_2000, 200, 50, 90);
    assert!(
        blue_mid[2] > 200 && (i32::from(blue_mid[3]) - 128).abs() <= 8,
        "bare inPoint/outPoint linear fade at frame 60 must be ~50% blue: {blue_mid:?}"
    );
}

#[test]
fn lottie_round33_full_review_p1_p2_regressions() {
    // 1. Explicit `tp` referencing a visible matte source layer (no `td:1` / `hd:true`) keeps source visible on stage.
    let tp_visible = r##"{
        "w":100,"h":100,"fr":30,"ip":0,"op":30,
        "layers":[
            {"ty":1,"ind":1,"sw":50,"sh":100,"sc":"#0000ff","tt":1,"tp":2},
            {"ty":1,"ind":2,"sw":100,"sh":100,"sc":"#ff0000"}
        ]
    }"##;
    let tp_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(tp_visible, LottieOptions::default()).unwrap())
            .unwrap();
    let tp_px = rasterize_rgba(
        &tp_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&tp_px, 100, 25, 50), [0, 0, 255, 255], "left half must be blue");
    assert_eq!(
        pixel_at(&tp_px, 100, 75, 50),
        [255, 0, 0, 255],
        "right half must show visible tp matte source in red"
    );

    // 2. Subgroup with animated `m:1` trim path + static 4x scale under outer even-odd fill & 2px stroke.
    let sub_anim_tm = r##"{
        "w":100,"h":100,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,
            "shapes":[
                {"ty":"el","p":{"k":[50,50]},"s":{"k":[90,90]}},
                {"ty":"gr","it":[
                    {"ty":"el","p":{"k":[0,0]},"s":{"k":[10,10]}},
                    {"ty":"tm","m":1,"s":{"k":0},"o":{"k":0},
                     "e":{"a":1,"k":[{"t":0,"s":[100],"h":1},{"t":15,"s":[50],"h":1}]}},
                    {"ty":"tr","p":{"k":[50,50]},"s":{"k":[400,400]}}
                ]},
                {"ty":"st","c":{"k":[0,0,0,1]},"w":{"k":2}},
                {"ty":"fl","r":2,"c":{"k":[1,0,0,1]}}
            ]
        }]
    }"##;
    let sat_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(sub_anim_tm, LottieOptions::default()).unwrap())
            .unwrap();
    let sat_f0 = rasterize_rgba(
        &sat_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&sat_f0, 100, 50, 50)[3],
        0,
        "even-odd center hole must be transparent at frame 0"
    );
    // Ring radius 20..45 -> (50, 18) is red fill; (50, 27) is 3px inside the 20px inner ring (must NOT be 8px black stroke!).
    assert_eq!(pixel_at(&sat_f0, 100, 50, 18), [255, 0, 0, 255], "ring body must be red");
    assert_eq!(
        pixel_at(&sat_f0, 100, 50, 27),
        [255, 0, 0, 255],
        "inner stroke must be 2px (not scaled to 8px)"
    );

    // 3. `m:2` trim accounts for subsequent animated-transform subgroup appearing after first stroke.
    let m2_after = r##"{
        "w":120,"h":100,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,
            "shapes":[
                {"ty":"sh","ks":{"k":{"c":false,"v":[[10,25],[90,25]],"i":[[0,0],[0,0]],"o":[[0,0],[0,0]]}}},
                {"ty":"st","c":{"k":[1,0,0,1]},"w":{"k":4}},
                {"ty":"gr","it":[
                    {"ty":"sh","ks":{"k":{"c":false,"v":[[10,75],[90,75]],"i":[[0,0],[0,0]],"o":[[0,0],[0,0]]}}},
                    {"ty":"st","c":{"k":[0,0,1,1]},"w":{"k":4}},
                    {"ty":"tr","p":{"a":1,"k":[{"t":0,"s":[0,0],"h":1},{"t":15,"s":[10,0],"h":1}]}}
                ]},
                {"ty":"tm","m":2,"s":{"k":0},"e":{"k":50},"o":{"k":0}}
            ]
        }]
    }"##;
    let m2_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(m2_after, LottieOptions::default()).unwrap()).unwrap();
    let m2_f0 = rasterize_rgba(
        &m2_asset,
        120,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&m2_f0, 120, 80, 25),
        [255, 0, 0, 255],
        "first red line must extend past x=50 to x=90"
    );
    assert_eq!(
        pixel_at(&m2_f0, 120, 50, 75)[3],
        0,
        "second blue line must be trimmed out at 50%"
    );

    // 4. CCW ellipse (`d:3`) inside animated-transform subgroup with static `m:1` trim reverses BEFORE trimming.
    let ccw_sub = r##"{
        "w":120,"h":100,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,
            "shapes":[
                {"ty":"gr","it":[
                    {"ty":"el","d":3,"p":{"k":[50,50]},"s":{"k":[80,80]}},
                    {"ty":"tm","m":1,"s":{"k":0},"e":{"k":25},"o":{"k":0}},
                    {"ty":"tr","p":{"a":1,"k":[{"t":0,"s":[0,0],"h":1},{"t":15,"s":[10,0],"h":1}]}}
                ]},
                {"ty":"st","c":{"k":[1,0,0,1]},"w":{"k":6}}
            ]
        }]
    }"##;
    let cs_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(ccw_sub, LottieOptions::default()).unwrap()).unwrap();
    let cs_f0 = rasterize_rgba(
        &cs_asset,
        120,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    // Circle center (50,50) r=40: top-left 45deg point is ~(22, 22), top-right 45deg point is ~(78, 22).
    assert_eq!(
        pixel_at(&cs_f0, 120, 22, 22),
        [255, 0, 0, 255],
        "CCW 25% trim must draw top-left arc"
    );
    assert_eq!(pixel_at(&cs_f0, 120, 78, 22)[3], 0, "CCW 25% trim must not draw top-right arc");

    // 5. Two linear animated trims (`0->100` and `100->0`) subdivide so midframe 15 displays 25% arc.
    let dual_lin = r##"{
        "w":200,"h":200,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,
            "shapes":[
                {"ty":"el","p":{"k":[100,100]},"s":{"k":[160,160]}},
                {"ty":"tm","m":1,"s":{"k":0},"o":{"k":0},"e":{"a":1,"k":[{"t":0,"s":[0]},{"t":30,"s":[100]}]}},
                {"ty":"tm","m":1,"s":{"k":0},"o":{"k":0},"e":{"a":1,"k":[{"t":0,"s":[100]},{"t":30,"s":[0]}]}},
                {"ty":"st","c":{"k":[1,0,0,1]},"o":{"k":100},"w":{"k":8}}
            ]
        }]
    }"##;
    let dl_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(dual_lin, LottieOptions::default()).unwrap()).unwrap();
    let dl_f15 = rasterize_rgba(
        &dl_asset,
        200,
        200,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    // Center (100,100) r=80: top-right 45deg point ~(157, 43) is inside first 25% clockwise quadrant.
    assert_eq!(
        pixel_at(&dl_f15, 200, 157, 43),
        [255, 0, 0, 255],
        "dual linear trims at frame 15 must show 25% arc"
    );

    // 6. Two static wrapping trims (`s=0,e=50,o=270` twice) produce 25% total length (not 50% from dropping first trim).
    let dual_wrap = r##"{
        "w":200,"h":200,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,
            "shapes":[
                {"ty":"el","p":{"k":[100,100]},"s":{"k":[160,160]}},
                {"ty":"tm","m":1,"s":{"k":0},"e":{"k":50},"o":{"k":270}},
                {"ty":"tm","m":1,"s":{"k":0},"e":{"k":50},"o":{"k":270}},
                {"ty":"st","c":{"k":[1,0,0,1]},"o":{"k":100},"w":{"k":8}}
            ]
        }]
    }"##;
    let dw_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(dual_wrap, LottieOptions::default()).unwrap())
            .unwrap();
    let dw_f0 = rasterize_rgba(
        &dw_asset,
        200,
        200,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    // Top center (100, 20) is at 50% of the top-half arc, which tm2 (0..25% and 75..100% of top-half) cuts out!
    assert_eq!(
        pixel_at(&dw_f0, 200, 100, 20)[3],
        0,
        "top center must be cut out by second wrapping trim"
    );
    // Bottom center (100, 180) was already cut out by first trim.
    assert_eq!(pixel_at(&dw_f0, 200, 100, 180)[3], 0, "bottom center must remain cut out");
    // Left side near 9:30 (~22.5deg above horizontal: x=100-74=26, y=100-31=69) is in [0.75..0.875] -> visible!
    assert_eq!(
        pixel_at(&dw_f0, 200, 26, 69),
        [255, 0, 0, 255],
        "first remaining 12.5% arc must be visible"
    );

    // 7. Overshoot CubicBezier time-remapping finds analytical extremum at comp frame 15 -> precomp frame 150 in [149,151).
    let overshoot_tm = r##"{
        "v":"5.12.2","w":100,"h":100,"fr":30,"ip":0,"op":192,
        "assets":[{
            "id":"pc",
            "layers":[{
                "ty":1,"ind":1,"ip":149,"op":151,"st":0,
                "sw":100,"sh":100,"sc":"#ff0000","ks":{}
            }]
        }],
        "layers":[{
            "ty":0,"ind":1,"refId":"pc","ip":0,"op":192,"st":0,"sr":1,"w":100,"h":100,"ks":{},
            "tm":{"a":1,"k":[
                {"t":0,"s":[0],"o":{"x":[0.75],"y":[2]},"i":{"x":[0.166666667],"y":[1]}},
                {"t":32,"s":[4]}
            ]}
        }]
    }"##;
    let otm_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(overshoot_tm, LottieOptions::default()).unwrap())
            .unwrap();
    let otm_f15 = rasterize_rgba(
        &otm_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&otm_f15, 100, 50, 50),
        [255, 0, 0, 255],
        "overshoot peak at comp frame 15 must reveal red layer in [149,151)"
    );

    // 8. AE global `position[0]` AND bracket access `thisComp['layer'](2)` resolve cleanly.
    let expr_r33 = r##"{
        "w":100,"h":100,"fr":30,"ip":0,"op":30,
        "layers":[
            {
                "ty":1,"ind":1,"ip":0,"op":30,"sw":50,"sh":100,"sc":"#ff0000",
                "ks":{
                    "p":{"a":0,"k":[50,0,0]},
                    "o":{"a":0,"k":100,"x":"$bm_rt = thisComp['layer'](2).transform.opacity.value;"}
                }
            },
            {
                "ty":1,"ind":2,"ip":0,"op":30,"sw":50,"sh":100,"sc":"#0000ff",
                "ks":{
                    "p":{"a":0,"k":[100,50,0]},
                    "a":{"a":0,"k":[100,50,0]},
                    "o":{"a":0,"k":0,"x":"$bm_rt = position[0];"}
                }
            }
        ]
    }"##;
    let e33_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(expr_r33, LottieOptions::default()).unwrap()).unwrap();
    let e33_f0 = rasterize_rgba(
        &e33_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&e33_f0, 100, 25, 50),
        [0, 0, 255, 255],
        "layer 2 bare global position[0]=100 must yield 100% opaque blue"
    );
    assert_eq!(
        pixel_at(&e33_f0, 100, 75, 50),
        [255, 0, 0, 255],
        "layer 1 thisComp['layer'](2) must read converged layer 2 opacity=100 -> opaque red"
    );
}

#[test]
fn lottie_round34_full_review_p1_p2_regressions() {
    // 1. Flattened outer stroke scope with `m:2` trim accounts for subsequent path after stroke.
    let m2_flat_after = r##"{
        "w":320,"h":120,"fr":30,"ip":0,"op":30,
        "layers":[{"ty":4,"ip":0,"op":30,"shapes":[
            {"ty":"gr","it":[
                {"ty":"sh","ks":{"k":{"c":false,"v":[[10,20],[110,20]],"i":[[0,0],[0,0]],"o":[[0,0],[0,0]]}}},
                {"ty":"tr","p":{"a":1,"k":[{"t":0,"s":[0,0],"h":1},{"t":15,"s":[0,10],"h":1}]}}
            ]},
            {"ty":"st","c":{"k":[1,0,0,1]},"w":{"k":10}},
            {"ty":"sh","ks":{"k":{"c":false,"v":[[10,60],[310,60]],"i":[[0,0],[0,0]],"o":[[0,0],[0,0]]}}},
            {"ty":"st","c":{"k":[0,0,1,1]},"w":{"k":4}},
            {"ty":"tm","m":2,"s":{"k":30},"e":{"k":70},"o":{"k":0}}
        ]}]
    }"##;
    let m2f_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(m2_flat_after, LottieOptions::default()).unwrap())
            .unwrap();
    let m2f_f0 = rasterize_rgba(
        &m2f_asset,
        320,
        120,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&m2f_f0, 320, 60, 20)[3],
        0,
        "first 100px path must be completely trimmed out by m:2 [120..280] of 400px"
    );
    assert_eq!(
        pixel_at(&m2f_f0, 320, 100, 60),
        [0, 0, 255, 255],
        "second 300px path must be blue in trimmed range"
    );

    // 2. Subgroup with static `m:2` trim + 2x scale flattens so outer stroke stays 6px and outer gradient uses world coords.
    let sub_m2_grad = r##"{
        "w":320,"h":120,"fr":30,"ip":0,"op":30,
        "layers":[{"ty":4,"ip":0,"op":30,"shapes":[
            {"ty":"gr","it":[
                {"ty":"el","d":1,"p":{"k":[25,25]},"s":{"k":[40,40]}},
                {"ty":"tm","m":2,"s":{"k":0},"e":{"k":75},"o":{"k":0}},
                {"ty":"tr","s":{"k":[200,200]},"p":{"a":1,"k":[{"t":0,"s":[100,0],"h":1},{"t":15,"s":[120,0],"h":1}]}}
            ]},
            {"ty":"st","c":{"k":[0,0,0,1]},"w":{"k":6}},
            {"ty":"gf","t":1,"s":{"k":[0,0]},"e":{"k":[100,0]},"g":{"p":2,"k":{"k":[0,1,0,0,1,0,0,1]}}}
        ]}]
    }"##;
    let sm2_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(sub_m2_grad, LottieOptions::default()).unwrap())
            .unwrap();
    let sm2_f0 = rasterize_rgba(
        &sm2_asset,
        320,
        120,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    // Circle center at world (150, 50) -> x >= 100 -> gradient fill must be pure blue!
    assert_eq!(
        pixel_at(&sm2_f0, 320, 150, 50),
        [0, 0, 255, 255],
        "outer gradient fill at world (150,50) must be pure blue, not local x=25 purple"
    );

    // 3. Nested subgroup with inner zero-span trim (`s=0, e=0`) stays empty despite outer `e=75` trim.
    let nested_zero_tm = r##"{
        "w":100,"h":100,"fr":30,"ip":0,"op":30,
        "layers":[{"ty":4,"ip":0,"op":30,"shapes":[
            {"ty":"gr","it":[
                {"ty":"gr","it":[
                    {"ty":"el","d":1,"p":{"k":[50,50]},"s":{"k":[80,80]}},
                    {"ty":"tr","p":{"k":[0,0]}}
                ]},
                {"ty":"tm","m":1,"s":{"k":0},"e":{"k":0},"o":{"k":0}},
                {"ty":"tr","p":{"a":1,"k":[{"t":0,"s":[0,0],"h":1},{"t":15,"s":[20,0],"h":1}]}}
            ]},
            {"ty":"tm","m":1,"s":{"k":0},"e":{"k":75},"o":{"k":0}},
            {"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}
        ]}]
    }"##;
    let nzt_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(nested_zero_tm, LottieOptions::default()).unwrap())
            .unwrap();
    let nzt_f0 = rasterize_rgba(
        &nzt_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        nzt_f0.iter().all(|&b| b == 0),
        "inner zero-span trim must hide nested subgroup even under outer 75% trim"
    );

    // 4. Multiple trims where `s` crosses `e` at frame 30 collapses to zero span at frame 30.
    let cross_tm = r##"{
        "w":120,"h":40,"fr":30,"ip":0,"op":60,
        "layers":[{"ty":4,"ip":0,"op":60,"shapes":[
            {"ty":"sh","ks":{"k":{"c":false,"v":[[10,20],[110,20]],"i":[[0,0],[0,0]],"o":[[0,0],[0,0]]}}},
            {"ty":"tm","m":1,"s":{"a":1,"k":[{"t":0,"s":[0]},{"t":60,"s":[100]}]},"e":{"a":0,"k":50},"o":{"a":0,"k":0}},
            {"ty":"tm","m":1,"s":{"a":0,"k":0},"e":{"a":0,"k":50},"o":{"a":0,"k":0}},
            {"ty":"st","c":{"k":[1,0,0,1]},"w":{"k":8}}
        ]}]
    }"##;
    let ct_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(cross_tm, LottieOptions::default()).unwrap()).unwrap();
    let ct_f30 = rasterize_rgba(
        &ct_asset,
        120,
        40,
        RenderOptions {
            time_ms: Some(1000),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        ct_f30.iter().all(|&b| b == 0),
        "crossing trim s=e=50% at frame 30 must produce empty stroke"
    );

    // 5. Time-remapped precomp with 23 brief sub-layers does not starve layer 23 out of visibility crossings.
    let mut sub_layers = Vec::new();
    for i in 0..23 {
        let ip = 5 * i + 1;
        let op = 5 * i + 4;
        sub_layers.push(format!(
            r##"{{"ty":1,"ind":{},"sw":100,"sh":100,"sc":"#ff0000","ip":{},"op":{},"st":0,"sr":1,"ks":{{}}}}"##,
            i + 1,
            ip,
            op
        ));
    }
    let many_tm = format!(
        r##"{{"v":"5.12.2","w":100,"h":100,"fr":24,"ip":0,"op":480,"layers":[{{"ty":0,"ind":1,"refId":"A","ip":0,"op":480,"st":0,"sr":1,"ks":{{}},"tm":{{"a":1,"k":[{{"t":0,"s":[0]}},{{"t":240,"s":[10]}},{{"t":480,"s":[0]}}]}}}}],"assets":[{{"id":"A","layers":[{}]}}]}}"##,
        sub_layers.join(",")
    );
    let mtm_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(&many_tm, LottieOptions::default()).unwrap()).unwrap();
    // Layer 23 is [111,114) at 24fps -> frame 112.5 is 4687.5ms; reversed (366,369] -> frame 367.5 is 15312.5ms.
    let mtm_fwd = rasterize_rgba(
        &mtm_asset,
        40,
        40,
        RenderOptions {
            time_ms: Some(4688),
            ..Default::default()
        },
    )
    .unwrap();
    let mtm_rev = rasterize_rgba(
        &mtm_asset,
        40,
        40,
        RenderOptions {
            time_ms: Some(15313),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&mtm_fwd, 40, 20, 20),
        [255, 0, 0, 255],
        "23rd brief sub-layer must be visible on forward pass"
    );
    assert_eq!(
        pixel_at(&mtm_rev, 40, 20, 20),
        [255, 0, 0, 255],
        "23rd brief sub-layer must be visible on reverse pass"
    );

    // 6. `$bm_sum(vector, 0)` keeps `[100, 80]` AND global `velocityAtTime(time)` compiles & evaluates to 90.
    let expr_r34 = r##"{
        "w":200,"h":120,"fr":30,"ip":0,"op":30,
        "layers":[
            {
                "ty":1,"ind":1,"ip":0,"op":30,"sw":20,"sh":20,"sc":"#ff0000",
                "ks":{
                    "a":{"k":[10,10]},
                    "p":{"a":0,"k":[100,80],"x":"$bm_rt = $bm_sum(value, 0);"}
                }
            },
            {
                "ty":1,"ind":2,"ip":0,"op":30,"sw":20,"sh":20,"sc":"#0000ff",
                "ks":{
                    "a":{"k":[10,10]},
                    "p":{"k":[40,40]},
                    "o":{"a":1,"k":[{"t":0,"s":[0]},{"t":30,"s":[90]}],"x":"$bm_rt = velocityAtTime(time);"}
                }
            }
        ]
    }"##;
    let e34_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(expr_r34, LottieOptions::default()).unwrap()).unwrap();
    let e34_f15 = rasterize_rgba(
        &e34_asset,
        200,
        120,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&e34_f15, 200, 100, 80),
        [255, 0, 0, 255],
        "$bm_sum([100,80], 0) must keep red rect at (100,80)"
    );
    let blue_vel = pixel_at(&e34_f15, 200, 40, 40);
    assert!(
        blue_vel[2] > 200 && (i32::from(blue_vel[3]) - 230).abs() <= 6,
        "velocityAtTime(time) on 0->90 over 1s must yield ~90% alpha (~230): {blue_vel:?}"
    );
}

#[test]
fn lottie_round35_full_review_p1_p2_regressions() {
    // 1. Subgroup with 2 paths + animated `m: 2` trim + animated scale + outer stroke keeps unscaled 6px width.
    let sub_m2_st = r##"{
        "w":300,"h":300,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,
            "shapes":[
                {"ty":"gr","it":[
                    {"ty":"rc","p":{"k":[35,35]},"s":{"k":[40,40]},"r":{"k":0}},
                    {"ty":"rc","p":{"k":[95,35]},"s":{"k":[40,40]},"r":{"k":0}},
                    {"ty":"tm","m":2,"s":{"k":0},"o":{"k":0},"e":{"a":1,"k":[{"t":0,"s":[100],"e":[50]},{"t":30,"s":[50]}]}},
                    {"ty":"tr","s":{"a":1,"k":[{"t":0,"s":[200,200],"e":[250,250]},{"t":30,"s":[250,250]}]}}
                ]},
                {"ty":"st","c":{"k":[1,0,0,1]},"w":{"k":6},"o":{"k":100}}
            ]
        }]
    }"##;
    let m2_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(sub_m2_st, LottieOptions::default()).unwrap())
            .unwrap();
    let m2_f0 = rasterize_rgba(
        &m2_asset,
        300,
        300,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    // Rect 1 scaled 200% has top edge at y=30 (x=30..110), 6px stroke spans y=27..33 (NOT 12px y=24..36).
    assert_eq!(
        pixel_at(&m2_f0, 300, 70, 30),
        [255, 0, 0, 255],
        "top edge of scaled rect 1 must be stroked"
    );
    assert_eq!(
        pixel_at(&m2_f0, 300, 70, 25),
        [0, 0, 0, 0],
        "6px outer stroke must not expand to y=25 (which 12px scaled stroke would hit)"
    );

    // 2. Semi-transparent subgroup (`o: 50`) with animated transform + outer `gf` keeps gradient in outer space.
    let semi_gf = r##"{
        "w":300,"h":100,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,
            "shapes":[
                {"ty":"gr","it":[
                    {"ty":"rc","p":{"k":[50,50]},"s":{"k":[100,80]},"r":{"k":0}},
                    {"ty":"tr","p":{"a":1,"k":[{"t":0,"s":[100,0],"e":[150,0]},{"t":30,"s":[150,0]}]},"o":{"k":50}}
                ]},
                {"ty":"gf","t":1,"s":{"k":[100,0]},"e":{"k":[200,0]},"o":{"k":100},"g":{"p":2,"k":{"k":[0,1,0,0,1,0,0,1]}}}
            ]
        }]
    }"##;
    let sg_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(semi_gf, LottieOptions::default()).unwrap()).unwrap();
    let sg_f0 = rasterize_rgba(
        &sg_asset,
        300,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let px_right = pixel_at(&sg_f0, 300, 175, 50);
    assert!(
        px_right[2] > px_right[0] * 2 && px_right[3] > 100 && px_right[3] < 160,
        "outer gradient at (175,50) must be blue-dominant at ~50% alpha: {px_right:?}"
    );

    // 3. Repeater (`ty: "rp"`, `c: 3`, `p: [50, 0]`) renders all 3 copies at x=20, 70, 120.
    let rep_json = r##"{
        "w":160,"h":50,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,
            "shapes":[
                {"ty":"rc","p":{"k":[20,25]},"s":{"k":[20,20]},"r":{"k":0}},
                {"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}},
                {"ty":"rp","c":{"k":3},"o":{"k":0},"m":1,"tr":{"a":{"k":[0,0]},"p":{"k":[50,0]},"s":{"k":[100,100]},"r":{"k":0},"so":{"k":100},"eo":{"k":100}}}
            ]
        }]
    }"##;
    let rp_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(rep_json, LottieOptions::default()).unwrap()).unwrap();
    let rp_f0 = rasterize_rgba(&rp_asset, 160, 50, RenderOptions::default()).unwrap();
    for cx in [20, 70, 120] {
        assert_eq!(
            pixel_at(&rp_f0, 160, cx, 25),
            [255, 0, 0, 255],
            "repeater copy at x={cx} must be rendered"
        );
    }
    assert_eq!(
        pixel_at(&rp_f0, 160, 45, 25),
        [0, 0, 0, 0],
        "gap between repeater copies must be empty"
    );

    // 4. Auto-orient (`ao: 1`) on short spatial bezier segment `t=0..18` inside `op=1280`.
    let ao_short = r##"{
        "w":260,"h":200,"fr":30,"ip":0,"op":1280,
        "layers":[{
            "ty":4,"ao":1,
            "ks":{
                "r":{"a":0,"k":0},
                "p":{"a":1,"k":[
                    {"t":0,"s":[20,100],"to":[0,-100],"ti":[0,100],"o":{"x":0.33,"y":0.33},"i":{"x":0.67,"y":0.67}},
                    {"t":18,"s":[220,100]}
                ]}
            },
            "shapes":[
                {"ty":"rc","p":{"k":[20,0]},"s":{"k":[40,6]},"r":{"k":0}},
                {"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}
            ]
        }]
    }"##;
    let ao_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(ao_short, LottieOptions::default()).unwrap()).unwrap();
    // At frame 9 (t = 300ms), midpoint is (120, 100) with tangent ~+26.57 deg -> bar extends down-right toward (145, 112), NOT upward toward (120, 75).
    let ao_f9 = rasterize_rgba(
        &ao_asset,
        260,
        200,
        RenderOptions {
            time_ms: Some(300),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&ao_f9, 260, 145, 112),
        [255, 0, 0, 255],
        "auto-orient at frame 9 must rotate to ~26.57deg (down-right)"
    );
    assert_eq!(
        pixel_at(&ao_f9, 260, 120, 75),
        [0, 0, 0, 0],
        "auto-orient at frame 9 must not stay at -90deg (upward)"
    );

    // 5. Two composed Trim Paths where first has full-cycle `o: 0 -> 360`.
    let dual_tm_off = r##"{
        "w":120,"h":40,"fr":30,"ip":0,"op":60,
        "layers":[{
            "ty":4,
            "shapes":[
                {"ty":"sh","ks":{"k":{"v":[[10,20],[110,20]],"i":[[0,0],[0,0]],"o":[[0,0],[0,0]],"c":false}}},
                {"ty":"tm","m":1,"s":{"a":0,"k":0},"e":{"a":0,"k":50},"o":{"a":1,"k":[{"t":0,"s":[0],"o":{"x":0.33,"y":0.33},"i":{"x":0.67,"y":0.67}},{"t":60,"s":[360]}]}},
                {"ty":"tm","m":1,"s":{"a":0,"k":0},"e":{"a":0,"k":50},"o":{"a":0,"k":0}},
                {"ty":"st","c":{"k":[1,0,0,1]},"w":{"k":8},"o":{"k":100}}
            ]
        }]
    }"##;
    let dtm_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(dual_tm_off, LottieOptions::default()).unwrap())
            .unwrap();
    let dtm_f30 = rasterize_rgba(
        &dtm_asset,
        120,
        40,
        RenderOptions {
            time_ms: Some(1000),
            ..Default::default()
        },
    )
    .unwrap();
    // At frame 30 (1000ms), visible span is [50%, 75%] of x=10..110 => x=60..85.
    assert_eq!(
        pixel_at(&dtm_f30, 120, 72, 20),
        [255, 0, 0, 255],
        "composed dual trim offset at frame 30 must cover x=60..85"
    );
    assert_eq!(
        pixel_at(&dtm_f30, 120, 22, 20),
        [0, 0, 0, 0],
        "composed dual trim offset at frame 30 must not stay at x=10..35"
    );

    // 6. Expression `effect('ADBE Slider Control')(1).value` matching by `mn` (matchName).
    let expr_mn = r##"{
        "w":60,"h":60,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ind":1,
            "ef":[{
                "ty":5,"nm":"Strength","mn":"ADBE Slider Control","ix":1,
                "ef":[{"ty":0,"nm":"Slider","mn":"ADBE Slider Control-0001","ix":1,"v":{"a":0,"k":100}}]
            }],
            "ks":{
                "o":{"a":0,"k":100,"x":"$bm_rt = effect('ADBE Slider Control')(1).value;"}
            },
            "shapes":[
                {"ty":"rc","p":{"k":[30,30]},"s":{"k":[40,40]},"r":{"k":0}},
                {"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}
            ]
        }]
    }"##;
    let emn_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(expr_mn, LottieOptions::default()).unwrap()).unwrap();
    let emn_f0 = rasterize_rgba(&emn_asset, 60, 60, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&emn_f0, 60, 30, 30),
        [255, 0, 0, 255],
        "effect('ADBE Slider Control') must resolve via matchName `mn` to opacity 100"
    );
}

#[test]
fn lottie_round36_full_review_p1_p2_regressions() {
    // 1. Repeater with >64 copies (100 copies) renders all 100 ticks without silently truncating at 64.
    let rep_100 = r##"{
        "w":400,"h":20,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ip":0,"op":30,
            "shapes":[
                {"ty":"rc","p":{"k":[2,10]},"s":{"k":[2,16]},"r":{"k":0}},
                {"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}},
                {"ty":"rp","c":{"k":100},"o":{"k":0},"m":1,"tr":{"p":{"k":[4,0]},"s":{"k":[100,100]},"r":{"k":0},"so":{"k":100},"eo":{"k":100}}}
            ]
        }]
    }"##;
    let r100_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(rep_100, LottieOptions::default()).unwrap()).unwrap();
    let r100_f0 = rasterize_rgba(&r100_asset, 400, 20, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&r100_f0, 400, 398, 10),
        [255, 0, 0, 255],
        "100th repeater copy at x=398 must be rendered"
    );

    // 2. Trailing `tm` after `rp` trims all repeated copies to zero length.
    let rep_tm = r##"{
        "w":100,"h":50,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ip":0,"op":30,
            "shapes":[
                {"ty":"el","p":{"k":[25,25]},"s":{"k":[30,30]}},
                {"ty":"st","c":{"k":[1,0,0,1]},"o":{"k":100},"w":{"k":4}},
                {"ty":"rp","c":{"k":2},"o":{"k":0},"m":1,"tr":{"p":{"k":[50,0]},"s":{"k":[100,100]},"r":{"k":0},"so":{"k":100},"eo":{"k":100}}},
                {"ty":"tm","s":{"k":0},"e":{"k":0},"o":{"k":0},"m":1}
            ]
        }]
    }"##;
    let rtm_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(rep_tm, LottieOptions::default()).unwrap()).unwrap();
    let rtm_f0 = rasterize_rgba(&rtm_asset, 100, 50, RenderOptions::default()).unwrap();
    assert!(
        rtm_f0.as_chunks::<4>().0.iter().all(|px| px[3] == 0),
        "trailing zero trim after repeater must leave canvas empty"
    );

    // 3. Independent `gr` after `rp` paints underneath the repeated shapes (red on top of blue at (75,25)).
    let rep_order = r##"{
        "w":100,"h":50,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ip":0,"op":30,
            "shapes":[
                {"ty":"rc","p":{"k":[25,25]},"s":{"k":[40,40]},"r":{"k":0}},
                {"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}},
                {"ty":"rp","c":{"k":2},"o":{"k":0},"m":1,"tr":{"p":{"k":[50,0]},"s":{"k":[100,100]},"r":{"k":0},"so":{"k":100},"eo":{"k":100}}},
                {"ty":"gr","it":[
                    {"ty":"rc","p":{"k":[75,25]},"s":{"k":[40,40]},"r":{"k":0}},
                    {"ty":"fl","c":{"k":[0,0,1,1]},"o":{"k":100}},
                    {"ty":"tr","o":{"k":100},"s":{"k":[100,100]}}
                ]}
            ]
        }]
    }"##;
    let ro_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(rep_order, LottieOptions::default()).unwrap())
            .unwrap();
    let ro_f0 = rasterize_rgba(&ro_asset, 100, 50, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&ro_f0, 100, 75, 25),
        [255, 0, 0, 255],
        "repeated red rect must paint on top of later blue group at (75,25)"
    );

    // 4. Path expression shifting topology-changing hold keyframe via `valueAtTime(time - 0.5)`.
    let path_expr_topo = r##"{
        "w":120,"h":120,"fr":20,"ip":0,"op":40,
        "layers":[{
            "ty":4,"ip":0,"op":40,
            "shapes":[
                {"ty":"sh","ks":{
                    "a":1,
                    "x":"$bm_rt = valueAtTime(time - 0.5);",
                    "k":[
                        {"t":0,"h":1,"s":[{"v":[[0,0],[100,0],[0,100]],"i":[[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0]],"c":true}]},
                        {"t":10,"s":[{"v":[[0,0],[100,0],[100,100],[0,100]],"i":[[0,0],[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0],[0,0]],"c":true}]}
                    ]
                }},
                {"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}
            ]
        }]
    }"##;
    let pet_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(path_expr_topo, LottieOptions::default()).unwrap())
            .unwrap();
    let pet_f10 = rasterize_rgba(
        &pet_asset,
        120,
        120,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    let pet_f30 = rasterize_rgba(
        &pet_asset,
        120,
        120,
        RenderOptions {
            time_ms: Some(1500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&pet_f10, 120, 80, 80),
        [0, 0, 0, 0],
        "at frame 10 delayed path must still be triangle (empty at 80,80)"
    );
    assert_eq!(
        pixel_at(&pet_f30, 120, 80, 80),
        [255, 0, 0, 255],
        "at frame 30 delayed path must jump to square (filled at 80,80)"
    );

    // 5. Aliased `thisComp.layer.bind(thisComp)` dependency resolution regardless of layer array order.
    let bind_dep = r##"{
        "w":140,"h":100,"fr":30,"ip":0,"op":30,
        "layers":[
            {
                "ty":4,"ind":1,"nm":"Follower",
                "ks":{"p":{"a":0,"k":[0,50],"x":"var getLayer = thisComp.layer.bind(thisComp); $bm_rt = [getLayer('Driver').opacity.value, 50];"}},
                "shapes":[{"ty":"rc","p":{"k":[0,0]},"s":{"k":[20,20]},"r":{"k":0}},{"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}]
            },
            {
                "ty":4,"ind":2,"nm":"Driver",
                "ks":{"o":{"a":0,"k":0,"x":"$bm_rt = 100;"}},
                "shapes":[]
            }
        ]
    }"##;
    let bd_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(bind_dep, LottieOptions::default()).unwrap()).unwrap();
    let bd_f0 = rasterize_rgba(&bd_asset, 140, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&bd_f0, 140, 100, 50),
        [255, 0, 0, 255],
        "aliased thisComp.layer.bind must read Driver's evaluated opacity=100"
    );

    // 6. `wiggle(0, 100)` keeps constant noise offset across time (does not coerce freq=0 to 1 Hz).
    let wig_zero = r##"{
        "w":400,"h":400,"fr":30,"ip":0,"op":60,
        "layers":[{
            "ty":4,"ip":0,"op":60,
            "ks":{"p":{"a":0,"k":[200,200],"x":"$bm_rt = wiggle(0, 100);"}},
            "shapes":[{"ty":"rc","p":{"k":[0,0]},"s":{"k":[20,20]},"r":{"k":0}},{"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}]
        }]
    }"##;
    let wz_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(wig_zero, LottieOptions::default()).unwrap()).unwrap();
    let wz_f0 = rasterize_rgba(
        &wz_asset,
        400,
        400,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let wz_f30 = rasterize_rgba(
        &wz_asset,
        400,
        400,
        RenderOptions {
            time_ms: Some(1000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(wz_f0, wz_f30, "wiggle(0, 100) must produce identical frames at t=0 and t=1s");
}

#[test]
fn lottie_round37_full_review_p1_p2_regressions() {
    // 1. Repeater copies `c` cubic-bezier overshoot (>10 copies at frame 30) must allocate enough copy nodes.
    let rep_overshoot = r##"{
        "w":200,"h":40,"fr":30,"ip":0,"op":60,
        "layers":[{
            "ty":4,"ip":0,"op":60,
            "shapes":[
                {"ty":"el","p":{"k":[10,20]},"s":{"k":[8,8]}},
                {"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}},
                {"ty":"rp",
                 "c":{"a":1,"k":[
                     {"t":0,"s":[2],"o":{"x":[0.33],"y":[2.0]},"i":{"x":[0.67],"y":[2.0]}},
                     {"t":60,"s":[10]}
                 ]},
                 "o":{"k":0},"m":1,
                 "tr":{"p":{"k":[10,0]},"s":{"k":[100,100]},"r":{"k":0},"so":{"k":100},"eo":{"k":100}}}
            ]
        }]
    }"##;
    let ro_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(rep_overshoot, LottieOptions::default()).unwrap())
            .unwrap();
    let ro_f30 = rasterize_rgba(
        &ro_asset,
        200,
        40,
        RenderOptions {
            time_ms: Some(1000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&ro_f30, 200, 130, 20),
        [255, 0, 0, 255],
        "cubic-bezier overshoot must render copy 12 at (130,20)"
    );

    // 2. Subgroup with `el` + `rp` + animated `tr` painted by outer `st` must render all 3 stroked circles.
    let sub_rp_outer_st = r##"{
        "w":140,"h":60,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ip":0,"op":30,
            "shapes":[
                {"ty":"gr","it":[
                    {"ty":"el","p":{"k":[20,30]},"s":{"k":[16,16]}},
                    {"ty":"rp","c":{"k":3},"o":{"k":0},"m":1,"tr":{"p":{"k":[30,0]},"s":{"k":[100,100]},"r":{"k":0},"so":{"k":100},"eo":{"k":100}}},
                    {"ty":"tr","p":{"a":1,"k":[{"t":0,"s":[0,0]},{"t":30,"s":[20,0]}]}}
                ]},
                {"ty":"st","c":{"k":[1,0,0,1]},"o":{"k":100},"w":{"k":4}}
            ]
        }]
    }"##;
    let sros_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(sub_rp_outer_st, LottieOptions::default()).unwrap())
            .unwrap();
    let sros_f0 = rasterize_rgba(
        &sros_asset,
        140,
        60,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    for cx in [20u32, 50, 80] {
        assert_eq!(
            pixel_at(&sros_f0, 140, cx + 8, 30),
            [255, 0, 0, 255],
            "stroked repeated circle at cx={cx} must be visible"
        );
    }

    // 3. Difference (`mode: "f"`) mask over identical `mode: "a"` mask cancels the overlap via even-odd fill.
    let diff_mask = r##"{
        "w":100,"h":100,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":1,"sw":100,"sh":100,"sc":"#ff0000","ip":0,"op":30,
            "hasMask":true,
            "masksProperties":[
                {"mode":"a","inv":false,"o":{"k":100},"pt":{"k":{"c":true,"v":[[0,0],[100,0],[100,100],[0,100]],"i":[[0,0],[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0],[0,0]]}}},
                {"mode":"f","inv":false,"o":{"k":100},"pt":{"k":{"c":true,"v":[[25,25],[75,25],[75,75],[25,75]],"i":[[0,0],[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0],[0,0]]}}}
            ]
        }]
    }"##;
    let dm_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(diff_mask, LottieOptions::default()).unwrap())
            .unwrap();
    let dm_f0 = rasterize_rgba(&dm_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&dm_f0, 100, 10, 10),
        [255, 0, 0, 255],
        "outer border outside difference mask must stay red"
    );
    assert_eq!(
        pixel_at(&dm_f0, 100, 50, 50)[3],
        0,
        "inner region overlapped by mode=f mask must be transparent"
    );

    // 4. Time-remapped precomp with >128 `ks.o` keyframes must preserve opaque spike at local frame 135.
    let mut kfs = Vec::new();
    for f in 0..140 {
        let v = if f == 135 { 100 } else { 0 };
        kfs.push(format!(r#"{{"t":{f},"s":[{v}],"h":1}}"#));
    }
    let many_kf_tm = format!(
        r##"{{"w":40,"h":40,"fr":30,"ip":0,"op":70,"assets":[{{"id":"sub","layers":[{{"ty":1,"sw":40,"sh":40,"sc":"#ff0000","ip":0,"op":140,"ks":{{"o":{{"a":1,"k":[{}]}}}}}}]}}],"layers":[{{"ty":0,"refId":"sub","w":40,"h":40,"ip":0,"op":70,"tm":{{"a":1,"k":[{{"t":0,"s":[0]}},{{"t":70,"s":[4.6666667]}}]}}}}]}}"##,
        kfs.join(",")
    );
    let mkt_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(&many_kf_tm, LottieOptions::default()).unwrap())
            .unwrap();
    let mkt_spike = rasterize_rgba(
        &mkt_asset,
        40,
        40,
        RenderOptions {
            time_ms: Some(2258),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&mkt_spike, 40, 20, 20),
        [255, 0, 0, 255],
        "time-remapped precomp with 140 opacity keyframes must hit opaque spike at local frame 135"
    );

    // 5. Static time-remapped precomp (`tm: 0.5`) preserves `ao: 1` vertical motion tangent (90deg rotation).
    let static_tm_ao = r##"{
        "w":100,"h":100,"fr":30,"ip":0,"op":30,
        "assets":[{
            "id":"sub",
            "layers":[{
                "ty":4,"ip":0,"op":30,"ao":1,
                "ks":{"p":{"a":1,"k":[{"t":0,"s":[50,0]},{"t":30,"s":[50,100]}]}},
                "shapes":[
                    {"ty":"rc","p":{"k":[0,0]},"s":{"k":[40,6]},"r":{"k":0}},
                    {"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}
                ]
            }]
        }],
        "layers":[{
            "ty":0,"refId":"sub","w":100,"h":100,"ip":0,"op":30,
            "tm":{"a":0,"k":0.5}
        }]
    }"##;
    let sta_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(static_tm_ao, LottieOptions::default()).unwrap())
            .unwrap();
    let sta_f0 = rasterize_rgba(&sta_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&sta_f0, 100, 50, 65),
        [255, 0, 0, 255],
        "static tm=0.5 with ao=1 must orient horizontal bar vertically to cover (50,65)"
    );
    assert_eq!(
        pixel_at(&sta_f0, 100, 65, 50)[3],
        0,
        "static tm=0.5 with ao=1 must not stay horizontal at (65,50)"
    );

    // 6. `thisComp.layer(rotation.value).position.value` must evaluate same-layer `rotation` first.
    let dyn_layer_idx = r##"{
        "w":100,"h":100,"fr":30,"ip":0,"op":30,
        "layers":[
            {
                "ty":4,"ind":1,"nm":"L1","ip":0,"op":30,
                "ks":{
                    "p":{"a":0,"k":[20,50],"x":"$bm_rt = thisComp.layer(rotation.value).position.value;"},
                    "r":{"a":0,"k":1,"x":"$bm_rt = 2;"}
                },
                "shapes":[{"ty":"rc","p":{"k":[0,0]},"s":{"k":[16,16]},"r":{"k":0}},{"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}]
            },
            {
                "ty":4,"ind":2,"nm":"L2","ip":0,"op":30,
                "ks":{"p":{"a":0,"k":[75,50]}},
                "shapes":[]
            }
        ]
    }"##;
    let dli_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(dyn_layer_idx, LottieOptions::default()).unwrap())
            .unwrap();
    let dli_f0 = rasterize_rgba(&dli_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&dli_f0, 100, 75, 50),
        [255, 0, 0, 255],
        "thisComp.layer(rotation.value) must resolve L2 at (75,50)"
    );
    assert_eq!(
        pixel_at(&dli_f0, 100, 20, 50)[3],
        0,
        "must not read stale base rotation=1 at (20,50)"
    );

    // 7. Independent `p.x` and `p.y` calling `random(20, 180)` on the same layer must get distinct seeds (`x != y`).
    let sep_rand = r##"{
        "w":200,"h":200,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ind":1,"ip":0,"op":30,
            "ks":{
                "p":{
                    "s":true,
                    "x":{"a":0,"k":100,"x":"$bm_rt = random(20, 180);"},
                    "y":{"a":0,"k":100,"x":"$bm_rt = random(20, 180);"}
                }
            },
            "shapes":[{"ty":"rc","p":{"k":[0,0]},"s":{"k":[10,10]},"r":{"k":0}},{"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}]
        }]
    }"##;
    let sr_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(sep_rand, LottieOptions::default()).unwrap()).unwrap();
    let sr_f0 = rasterize_rgba(&sr_asset, 200, 200, RenderOptions::default()).unwrap();
    let mut sum_x = 0u64;
    let mut sum_y = 0u64;
    let mut cnt = 0u64;
    for y in 0..200u32 {
        for x in 0..200u32 {
            if pixel_at(&sr_f0, 200, x, y)[3] > 200 {
                sum_x += u64::from(x);
                sum_y += u64::from(y);
                cnt += 1;
            }
        }
    }
    assert!(cnt >= 50, "random box must be rendered");
    let cx = (sum_x / cnt) as i32;
    let cy = (sum_y / cnt) as i32;
    assert!(
        (cx - cy).abs() >= 3,
        "p.x and p.y random() must use distinct property seeds (cx={cx}, cy={cy})"
    );
}

#[test]
fn lottie_round38_full_review_p1_p2_regressions() {
    // 1. Multiple Add masks followed by Difference (`mode: "f"`) computes `(Left U Right) XOR Left = Right`.
    let multi_add_diff = r##"{
        "w":100,"h":50,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":1,"sw":100,"sh":50,"sc":"#ff0000","ip":0,"op":30,
            "hasMask":true,
            "masksProperties":[
                {"mode":"a","pt":{"k":{"c":true,"v":[[0,0],[40,0],[40,50],[0,50]],"i":[[0,0],[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0],[0,0]]}}},
                {"mode":"a","pt":{"k":{"c":true,"v":[[60,0],[100,0],[100,50],[60,50]],"i":[[0,0],[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0],[0,0]]}}},
                {"mode":"f","pt":{"k":{"c":true,"v":[[0,0],[40,0],[40,50],[0,50]],"i":[[0,0],[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0],[0,0]]}}}
            ]
        }]
    }"##;
    let mad_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(multi_add_diff, LottieOptions::default()).unwrap())
            .unwrap();
    let mad_f0 = rasterize_rgba(&mad_asset, 100, 50, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&mad_f0, 100, 20, 25)[3],
        0,
        "left rect must be cancelled by Difference mask"
    );
    assert_eq!(pixel_at(&mad_f0, 100, 80, 25), [255, 0, 0, 255], "right rect must remain red");

    // 2. Outer solid fill `fl` over animated subgroup containing Repeater `rp` renders all 3 copies.
    let sub_rp_fl = r##"{
        "w":120,"h":40,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ip":0,"op":30,
            "shapes":[
                {"ty":"gr","it":[
                    {"ty":"rc","p":{"k":[15,20]},"s":{"k":[20,20]},"r":{"k":0}},
                    {"ty":"rp","c":{"k":3},"o":{"k":0},"tr":{"p":{"k":[35,0]},"s":{"k":[100,100]},"r":{"k":0},"so":{"k":100},"eo":{"k":100}}},
                    {"ty":"tr","p":{"a":1,"k":[{"t":0,"s":[0,0],"h":1},{"t":15,"s":[5,0],"h":1}]}}
                ]},
                {"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}
            ]
        }]
    }"##;
    let srf_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(sub_rp_fl, LottieOptions::default()).unwrap())
            .unwrap();
    let srf_f0 = rasterize_rgba(
        &srf_asset,
        120,
        40,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    for cx in [15u32, 50, 85] {
        assert_eq!(
            pixel_at(&srf_f0, 120, cx, 20),
            [255, 0, 0, 255],
            "repeated filled rect at cx={cx} must render"
        );
    }

    // 3. Single animated subgroup with 2 overlapping shapes under 50% outer stroke composites at ~50% alpha (not 75%).
    let sub_overlap_st = r##"{
        "w":80,"h":60,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ip":0,"op":30,
            "shapes":[
                {"ty":"gr","it":[
                    {"ty":"rc","p":{"k":[30,30]},"s":{"k":[40,40]},"r":{"k":0}},
                    {"ty":"rc","p":{"k":[30,30]},"s":{"k":[40,40]},"r":{"k":0}},
                    {"ty":"tr","p":{"a":1,"k":[{"t":0,"s":[0,0],"h":1},{"t":15,"s":[10,0],"h":1}]}}
                ]},
                {"ty":"st","c":{"k":[1,0,0,1]},"o":{"k":50},"w":{"k":8}}
            ]
        }]
    }"##;
    let sos_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(sub_overlap_st, LottieOptions::default()).unwrap())
            .unwrap();
    let sos_f0 = rasterize_rgba(
        &sos_asset,
        80,
        60,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let sos_a = pixel_at(&sos_f0, 80, 30, 10)[3];
    assert!(
        (sos_a as i32 - 128).abs() <= 4,
        "single animated subgroup with 2 overlapping shapes under 50% outer stroke must composite once (~128), got {sos_a}"
    );

    // 4. Merge Paths Intersect (`mm: 4`) fills only overlap `[40,50] x [10,50]`.
    let mm_intersect = r##"{
        "w":100,"h":60,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ip":0,"op":30,
            "shapes":[
                {"ty":"rc","p":{"k":[30,30]},"s":{"k":[40,40]},"r":{"k":0}},
                {"ty":"rc","p":{"k":[60,30]},"s":{"k":[40,40]},"r":{"k":0}},
                {"ty":"mm","mm":4},
                {"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100},"r":1}
            ]
        }]
    }"##;
    let mmi_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(mm_intersect, LottieOptions::default()).unwrap())
            .unwrap();
    let mmi_f0 = rasterize_rgba(&mmi_asset, 100, 60, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&mmi_f0, 100, 45, 30),
        [255, 0, 0, 255],
        "intersect region (45,30) must be red"
    );
    assert_eq!(
        pixel_at(&mmi_f0, 100, 20, 30)[3],
        0,
        "left non-overlap (20,30) must be transparent"
    );
    assert_eq!(
        pixel_at(&mmi_f0, 100, 70, 30)[3],
        0,
        "right non-overlap (70,30) must be transparent"
    );

    // 5. Crossing animated rect size `[20,200] -> [200,20]` with `r=100` reaches circle (`r=55`) at frame 5.
    let cross_rect = r##"{
        "w":240,"h":240,"fr":30,"ip":0,"op":240,
        "layers":[{
            "ty":4,"ip":0,"op":240,
            "shapes":[
                {"ty":"rc","p":{"a":0,"k":[120,120]},"s":{"a":1,"k":[{"t":1,"s":[20,200]},{"t":9,"s":[200,20]}]},"r":{"a":0,"k":100}},
                {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}
            ]
        }]
    }"##;
    let cr_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(cross_rect, LottieOptions::default()).unwrap())
            .unwrap();
    let cr_f5 = rasterize_rgba(
        &cr_asset,
        240,
        240,
        RenderOptions {
            time_secs: Some(5.0 / 30.0),
            ..Default::default()
        },
    )
    .unwrap();
    // At frame 5, 110x110 centered at (120,120) with r=55 is a circle: corner (72,72) is outside circle (dist ~67.9 > 55) whereas r=10 square covers it!
    assert_eq!(
        pixel_at(&cr_f5, 240, 120, 120),
        [255, 0, 0, 255],
        "center of crossing rect at frame 5 must be red"
    );
    assert_eq!(
        pixel_at(&cr_f5, 240, 72, 72)[3],
        0,
        "corner (72,72) must be rounded off by r=55 circle at frame 5"
    );

    // 6. Static `tm: 1.0` freezing `ao: 1` layer AFTER motion ended (`t: 0..15`) preserves 90deg vertical orientation.
    let frozen_ao_after = r##"{
        "w":200,"h":200,"fr":30,"ip":0,"op":60,
        "assets":[{
            "id":"A",
            "layers":[{
                "ty":4,"ind":1,"ip":0,"op":60,"ao":1,
                "ks":{"p":{"a":1,"k":[{"t":0,"s":[100,20]},{"t":15,"s":[100,120]}]},"r":{"a":0,"k":0}},
                "shapes":[
                    {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[80,10]},"r":{"a":0,"k":0}},
                    {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}
                ]
            }]
        }],
        "layers":[{"ty":0,"refId":"A","w":200,"h":200,"ip":0,"op":60,"tm":{"a":0,"k":1}}]
    }"##;
    let faa_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(frozen_ao_after, LottieOptions::default()).unwrap())
            .unwrap();
    let faa_f0 = rasterize_rgba(&faa_asset, 200, 200, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&faa_f0, 200, 100, 150),
        [255, 0, 0, 255],
        "frozen post-motion ao=1 must stay vertical at (100,150)"
    );
    assert_eq!(
        pixel_at(&faa_f0, 200, 130, 120)[3],
        0,
        "frozen post-motion ao=1 must not revert to horizontal at (130,120)"
    );

    // 7. `thisComp.layer(thisLayer.name).transform.opacity.value` sees same-layer evaluated `opacity = 100`.
    let self_name_expr = r##"{
        "w":140,"h":100,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ind":1,"nm":"Badge","ip":0,"op":30,
            "ks":{
                "p":{"a":0,"k":[0,50],"x":"$bm_rt = [thisComp.layer(thisLayer.name).transform.opacity.value, 50];"},
                "o":{"a":0,"k":0,"x":"$bm_rt = 100;"}
            },
            "shapes":[
                {"ty":"el","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[20,20]}},
                {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}
            ]
        }]
    }"##;
    let sne_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(self_name_expr, LottieOptions::default()).unwrap())
            .unwrap();
    let sne_f0 = rasterize_rgba(&sne_asset, 140, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&sne_f0, 140, 100, 50),
        [255, 0, 0, 255],
        "thisComp.layer(thisLayer.name) must read evaluated opacity=100 -> (100,50)"
    );
}

#[test]
fn lottie_round39_full_review_p1_p2_regressions() {
    // 1. Merge Paths Intersect (`mm: 4`) with animated subgroup + post-`mm` third rect + Merge Paths Add (`mm: 2`) opposite-winding union.
    let mm_sub_and_after = r##"{
        "w":100,"h":60,"fr":30,"ip":0,"op":60,
        "layers":[{
            "ty":4,"ip":0,"op":60,
            "shapes":[
                {"ty":"rc","p":{"k":[30,30]},"s":{"k":[40,40]},"r":{"k":0}},
                {"ty":"gr","it":[
                    {"ty":"rc","p":{"k":[50,30]},"s":{"k":[40,40]},"r":{"k":0}},
                    {"ty":"tr","p":{"a":1,"k":[{"t":0,"s":[0,0],"h":1},{"t":30,"s":[10,0],"h":1}]}}
                ]},
                {"ty":"mm","mm":4},
                {"ty":"rc","p":{"k":[90,30]},"s":{"k":[10,40]},"r":{"k":0}},
                {"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}
            ]
        }]
    }"##;
    let msa_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(mm_sub_and_after, LottieOptions::default()).unwrap())
            .unwrap();
    let msa_f0 = rasterize_rgba(
        &msa_asset,
        100,
        60,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&msa_f0, 100, 40, 30),
        [255, 0, 0, 255],
        "intersect region x=30..50 must be red"
    );
    assert_eq!(
        pixel_at(&msa_f0, 100, 20, 30)[3],
        0,
        "left non-overlap x=20 must be transparent"
    );
    assert_eq!(
        pixel_at(&msa_f0, 100, 90, 30),
        [255, 0, 0, 255],
        "post-mm rect at x=90 must remain red"
    );

    let mm_add_rev = r##"{
        "w":100,"h":60,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ip":0,"op":30,
            "shapes":[
                {"ty":"sh","ks":{"k":{"c":true,"v":[[10,10],[90,10],[90,50],[10,50]],"i":[[0,0],[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0],[0,0]]}}},
                {"ty":"sh","ks":{"k":{"c":true,"v":[[30,50],[70,50],[70,10],[30,10]],"i":[[0,0],[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0],[0,0]]}}},
                {"ty":"mm","mm":2},
                {"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}
            ]
        }]
    }"##;
    let mar_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(mm_add_rev, LottieOptions::default()).unwrap())
            .unwrap();
    let mar_f0 = rasterize_rgba(&mar_asset, 100, 60, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&mar_f0, 100, 50, 30),
        [255, 0, 0, 255],
        "mm=2 Add union must fill center despite reversed inner winding"
    );

    // 2. Animated opacity Add + Difference (`mode: "f"`) masks preserve both disjoint regions and animated opacity.
    let anim_diff_mask = r##"{
        "w":100,"h":60,"fr":30,"ip":0,"op":60,
        "layers":[{
            "ty":1,"sw":100,"sh":60,"sc":"#ff0000","ip":0,"op":60,
            "hasMask":true,
            "masksProperties":[
                {"mode":"a","pt":{"k":{"c":true,"v":[[10,10],[40,10],[40,50],[10,50]],"i":[[0,0],[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0],[0,0]]}},"o":{"a":1,"k":[{"t":0,"s":[100],"h":1},{"t":30,"s":[50],"h":1}]}},
                {"mode":"f","pt":{"k":{"c":true,"v":[[60,10],[90,10],[90,50],[60,50]],"i":[[0,0],[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0],[0,0]]}},"o":{"k":100}}
            ]
        }]
    }"##;
    let adm_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(anim_diff_mask, LottieOptions::default()).unwrap())
            .unwrap();
    let adm_f0 = rasterize_rgba(
        &adm_asset,
        100,
        60,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let adm_f30 = rasterize_rgba(
        &adm_asset,
        100,
        60,
        RenderOptions {
            time_ms: Some(1000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&adm_f0, 100, 75, 30),
        [255, 0, 0, 255],
        "disjoint Difference mask right rect must stay opaque at f0"
    );
    assert_eq!(
        pixel_at(&adm_f30, 100, 75, 30),
        [255, 0, 0, 255],
        "disjoint Difference mask right rect must stay opaque at f30"
    );
    assert!(
        (pixel_at(&adm_f30, 100, 25, 30)[3] as i32 - 128).abs() <= 4,
        "animated Add mask left rect must be ~50% alpha at f30"
    );

    // 3. Outer stroke over subgroup containing Repeater with `so=100, eo=50` renders all 3 copies with decreasing opacity.
    let rp_eo_outer_st = r##"{
        "w":100,"h":60,"fr":30,"ip":0,"op":60,
        "layers":[{
            "ty":4,"ip":0,"op":60,
            "shapes":[
                {"ty":"gr","it":[
                    {"ty":"rc","p":{"k":[15,30]},"s":{"k":[10,20]},"r":{"k":0}},
                    {"ty":"rp","c":{"k":3},"o":{"k":0},"tr":{"p":{"k":[30,0]},"s":{"k":[100,100]},"so":{"k":100},"eo":{"k":50}}},
                    {"ty":"tr","p":{"a":1,"k":[{"t":0,"s":[0,0],"h":1},{"t":30,"s":[10,0],"h":1}]}}
                ]},
                {"ty":"st","c":{"k":[1,0,0,1]},"w":{"k":3},"o":{"k":100}}
            ]
        }]
    }"##;
    let reo_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(rp_eo_outer_st, LottieOptions::default()).unwrap())
            .unwrap();
    let reo_f0 = rasterize_rgba(
        &reo_asset,
        100,
        60,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        pixel_at(&reo_f0, 100, 15, 20)[3] > 240,
        "copy 0 stroke at (15,20) must be opaque"
    );
    assert!(
        (pixel_at(&reo_f0, 100, 45, 20)[3] as i32 - 191).abs() <= 10,
        "copy 1 stroke at (45,20) must be ~75% alpha"
    );
    assert!(
        (pixel_at(&reo_f0, 100, 75, 20)[3] as i32 - 128).abs() <= 10,
        "copy 2 stroke at (75,20) must be ~50% alpha"
    );

    // 4. Decreasing polygon `pt: 5 -> 4` over [0, 20] renders 4-gon at frame 10 (covering bottom vertex `(100, 175)`).
    let dec_poly = r##"{
        "w":200,"h":200,"fr":25,"ip":0,"op":480,
        "layers":[{
            "ty":4,"ip":0,"op":480,
            "shapes":[
                {"ty":"sr","sy":2,"pt":{"a":1,"k":[{"t":0,"s":[5]},{"t":20,"s":[4]}]},"p":{"k":[100,100]},"or":{"k":80},"r":{"k":0},"os":{"k":0}},
                {"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}
            ]
        }]
    }"##;
    let dp_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(dec_poly, LottieOptions::default()).unwrap()).unwrap();
    let dp_f10 = rasterize_rgba(
        &dp_asset,
        200,
        200,
        RenderOptions {
            time_secs: Some(10.0 / 25.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&dp_f10, 200, 100, 175)[3],
        255,
        "decreasing pt 5->4 at frame 10 must be 4-gon covering (100,175)"
    );

    // 5. Dynamic `tm` preserves short spatial Bezier curve arc midpoint `(120, 200)` at main frame 2.
    let tm_short_curve = r##"{
        "w":240,"h":240,"fr":25,"ip":0,"op":480,
        "assets":[{
            "id":"sub",
            "layers":[{
                "ty":4,"ip":0,"op":100,
                "ks":{"p":{"a":1,"k":[{"t":0,"s":[20,20],"to":[0,240],"ti":[0,240]},{"t":4,"s":[220,20]}]}},
                "shapes":[{"ty":"rc","p":{"k":[0,0]},"s":{"k":[16,16]},"r":{"k":0}},{"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}]
            }]
        }],
        "layers":[{
            "ty":0,"refId":"sub","w":240,"h":240,"ip":0,"op":480,
            "tm":{"a":1,"k":[{"t":0,"s":[0]},{"t":25,"s":[1]},{"t":50,"s":[0]}]}
        }]
    }"##;
    let tsc_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(tm_short_curve, LottieOptions::default()).unwrap())
            .unwrap();
    let tsc_f2 = rasterize_rgba(
        &tsc_asset,
        240,
        240,
        RenderOptions {
            time_secs: Some(2.0 / 25.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&tsc_f2, 240, 120, 200),
        [255, 0, 0, 255],
        "time-remapped short spatial Bezier must pass through midpoint (120,200)"
    );
    assert_eq!(
        pixel_at(&tsc_f2, 240, 120, 20)[3],
        0,
        "must not flatten to straight chord (120,20)"
    );

    // 6. Static `tm: 1.0` freezing `ao: 1` at right-angle corner uses outgoing 90deg tangent (vertical, not 45deg).
    let frozen_ao_corner = r##"{
        "w":200,"h":200,"fr":25,"ip":0,"op":75,
        "assets":[{
            "id":"A",
            "layers":[{
                "ty":4,"ip":0,"op":75,"ao":1,
                "ks":{"p":{"a":1,"k":[{"t":0,"s":[20,20]},{"t":25,"s":[120,20]},{"t":50,"s":[120,120]}]},"r":{"k":0}},
                "shapes":[{"ty":"rc","p":{"k":[0,0]},"s":{"k":[80,10]},"r":{"k":0}},{"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}]
            }]
        }],
        "layers":[{"ty":0,"refId":"A","w":200,"h":200,"ip":0,"op":75,"tm":{"a":0,"k":1}}]
    }"##;
    let fac_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(frozen_ao_corner, LottieOptions::default()).unwrap())
            .unwrap();
    let fac_f0 = rasterize_rgba(&fac_asset, 200, 200, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&fac_f0, 200, 120, 50),
        [255, 0, 0, 255],
        "frozen ao=1 at corner must orient vertically (90deg) covering (120,50)"
    );
    assert_eq!(
        pixel_at(&fac_f0, 200, 140, 40)[3],
        0,
        "must not average to 45deg diagonal at (140,40)"
    );

    // 7. Expression RDP simplification preserves quadratic slider `time*time/400` AND dynamic `transform[thisLayer.name]` reads evaluated opacity=100.
    let expr_rdp_and_dyn = r##"{
        "w":900,"h":120,"fr":25,"ip":0,"op":200,
        "layers":[
            {
                "ty":4,"ind":1,"nm":"Quad","ip":0,"op":200,
                "ef":[{"ty":5,"nm":"Progress","ef":[{"ty":0,"nm":"Slider","v":{"a":0,"k":0,"x":"time*time/400"}}]}],
                "ks":{"p":{"a":0,"k":[20,20],"x":"linear(effect('Progress')('Slider').value,0,0.16,[20,20],[820,20])"}},
                "shapes":[{"ty":"rc","p":{"k":[0,0]},"s":{"k":[20,20]},"r":{"k":0}},{"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}]
            },
            {
                "ty":4,"ind":2,"nm":"opacity","ip":0,"op":200,
                "ks":{
                    "p":{"a":0,"k":[20,80],"x":"[20+2*thisLayer.transform[thisLayer.name].value,80]"},
                    "o":{"a":0,"k":0,"x":"100"}
                },
                "shapes":[{"ty":"rc","p":{"k":[0,0]},"s":{"k":[20,20]},"r":{"k":0}},{"ty":"fl","c":{"k":[0,0,1,1]},"o":{"k":100}}]
            }
        ]
    }"##;
    let erd_asset =
        CompiledAsset::decode(&compile_lottie_to_bytes(expr_rdp_and_dyn, LottieOptions::default()).unwrap())
            .unwrap();
    let erd_f100 = rasterize_rgba(
        &erd_asset,
        900,
        120,
        RenderOptions {
            time_secs: Some(4.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&erd_f100, 900, 220, 20),
        [255, 0, 0, 255],
        "RDP simplified quadratic slider must keep red box at x=220 at t=4s"
    );
    assert_eq!(pixel_at(&erd_f100, 900, 420, 20)[3], 0, "must not drift linearly to x=420");
    assert_eq!(
        pixel_at(&erd_f100, 900, 220, 80),
        [0, 0, 255, 255],
        "thisLayer.transform[thisLayer.name] must read evaluated opacity=100 -> x=220"
    );
}

#[test]
fn lottie_real_asset_expression_and_mask_regressions() {
    // 1. `$bm_neg`, `$bm_isInstanceOfArray`, `sum`, `mod`, `comp(...)`, and Lottie 4.x omitted `"a"` keyframes.
    let bm_helpers_and_comp = r##"{
        "nm":"RootComp","w":200,"h":120,"fr":30,"ip":0,"op":30,
        "assets":[{
            "id":"pre_ctrl","nm":"_ctrl","w":100,"h":100,
            "layers":[{
                "ty":3,"ind":1,"nm":"Palette","ip":0,"op":30,
                "ef":[{"ty":5,"nm":"ColorCtrl","ef":[{"ty":2,"nm":"Color","v":{"a":0,"k":[0,1,0,1]}}]}],
                "ks":{"p":{"a":0,"k":[50,50]}}
            }]
        }],
        "layers":[{
            "ty":4,"ind":1,"nm":"Box","ip":0,"op":30,
            "ks":{
                "p":{
                    "k":[{"t":0,"s":[20,60],"i":{"x":[0.5],"y":[0.5]},"o":{"x":[0.5],"y":[0.5]}},{"t":30,"s":[100,60]}],
                    "x":"var $bm_rt; var v = value; $bm_rt = $bm_isInstanceOfArray(v) ? sum(v, [$bm_neg(-mod(400, 360)), 0]) : v;"
                }
            },
            "shapes":[
                {"ty":"rc","p":{"k":[0,0]},"s":{"k":[30,30]},"r":{"k":0}},
                {"ty":"fl","c":{"a":0,"k":[1,0,0,1],"x":"var $bm_rt = comp('_ctrl').layer('Palette').effect('ColorCtrl')('Color');"},"o":{"k":100}}
            ]
        }]
    }"##;
    let bhc = CompiledAsset::decode(
        &compile_lottie_to_bytes(bm_helpers_and_comp, LottieOptions::default()).unwrap(),
    )
    .unwrap();
    let bhc_0 = rasterize_rgba(
        &bhc,
        200,
        120,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let bhc_mid = rasterize_rgba(
        &bhc,
        200,
        120,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    // Base x goes 20 -> 100 (omitted `"a"` keyframed!), + (-(-40)) = +40 => 60 -> 140 (100 at t=500ms); color from comp('_ctrl') is green.
    assert_eq!(pixel_at(&bhc_0, 200, 60, 60), [0, 255, 0, 255], "t=0 box must be green at x=60");
    assert_eq!(
        pixel_at(&bhc_mid, 200, 100, 60),
        [0, 255, 0, 255],
        "t=500ms omitted-a keyframe + $bm_neg/mod must move box to x=100"
    );

    // 2. AE "Create Nulls From Paths" pattern: Layer Control (`ty: 10`), `createPath`, `points()`, `toComp()`, `fromCompToSurface()`.
    let nulls_from_path = r##"{
        "w":120,"h":120,"fr":30,"ip":0,"op":30,
        "layers":[
            {"ty":3,"ind":1,"nm":"Null0","ip":0,"op":30,"ks":{"p":{"a":0,"k":[20,20]},"a":{"a":0,"k":[0,0]}}},
            {"ty":3,"ind":2,"nm":"Null1","ip":0,"op":30,"ks":{"p":{"a":0,"k":[100,20]},"a":{"a":0,"k":[0,0]}}},
            {"ty":3,"ind":3,"nm":"Null2","ip":0,"op":30,"ks":{"p":{"a":0,"k":[100,100]},"a":{"a":0,"k":[0,0]}}},
            {"ty":3,"ind":4,"nm":"Null3","ip":0,"op":30,"ks":{"p":{"a":0,"k":[20,100]},"a":{"a":0,"k":[0,0]}}},
            {
                "ty":4,"ind":5,"nm":"Driven","ip":0,"op":30,
                "ef":[
                    {"ty":5,"nm":"P0","ef":[{"ty":10,"nm":"Layer","mn":"ADBE Layer Control-0001","ix":1,"v":{"a":0,"k":1}}]},
                    {"ty":5,"nm":"P1","ef":[{"ty":10,"nm":"Layer","mn":"ADBE Layer Control-0001","ix":1,"v":{"a":0,"k":2}}]},
                    {"ty":5,"nm":"P2","ef":[{"ty":10,"nm":"Layer","mn":"ADBE Layer Control-0001","ix":1,"v":{"a":0,"k":3}}]},
                    {"ty":5,"nm":"P3","ef":[{"ty":10,"nm":"Layer","mn":"ADBE Layer Control-0001","ix":1,"v":{"a":0,"k":4}}]}
                ],
                "ks":{"p":{"a":0,"k":[0,0]},"a":{"a":0,"k":[0,0]}},
                "shapes":[
                    {
                        "ty":"sh","nm":"Path 1",
                        "ks":{
                            "a":0,
                            "k":{"v":[[0,0],[1,0],[1,1],[0,1]],"i":[[0,0],[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0],[0,0]],"c":true},
                            "x":"var $bm_rt; var names=['P0','P1','P2','P3']; var pts=thisProperty.points(); var it=thisProperty.inTangents(); var ot=thisProperty.outTangents(); for (var i=0;i<names.length;i++){ var l=effect(names[i])('ADBE Layer Control-0001'); if (l!=null && l.index!=thisLayer.index) pts[i]=fromCompToSurface(l.toComp(l.anchorPoint)); } $bm_rt=createPath(pts,it,ot,thisProperty.isClosed());"
                        }
                    },
                    {"ty":"fl","c":{"k":[0,0,1,1]},"o":{"k":100}}
                ]
            }
        ]
    }"##;
    let nfp =
        CompiledAsset::decode(&compile_lottie_to_bytes(nulls_from_path, LottieOptions::default()).unwrap())
            .unwrap();
    let nfp_px = rasterize_rgba(&nfp, 120, 120, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&nfp_px, 120, 60, 60),
        [0, 0, 255, 255],
        "Layer Control + createPath must fill [20..100]^2 blue"
    );
    assert_eq!(pixel_at(&nfp_px, 120, 5, 5)[3], 0, "outside null quad must stay transparent");

    // 3. Shape group `Contents` accessor + `pointOnPath` + `parent`/`hasParent` + `propertyGroup(1)`.
    let path_follow = r##"{
        "w":120,"h":120,"fr":30,"ip":0,"op":30,
        "layers":[
            {
                "ty":4,"ind":1,"nm":"Track","ip":0,"op":30,
                "ks":{"p":{"a":0,"k":[0,0]},"a":{"a":0,"k":[0,0]}},
                "shapes":[{
                    "ty":"gr","nm":"Simple Path",
                    "it":[
                        {"ty":"sh","nm":"Path 1","ks":{"a":0,"k":{"v":[[10,60],[110,60]],"i":[[0,0],[0,0]],"o":[[0,0],[0,0]],"c":false}}},
                        {"ty":"tr","p":{"k":[0,0]},"a":{"k":[0,0]},"s":{"k":[100,100]},"r":{"k":0},"o":{"k":100}}
                    ]
                }]
            },
            {
                "ty":4,"ind":2,"nm":"Dot","parent":1,"ip":0,"op":30,
                "ks":{
                    "p":{"a":0,"k":[0,0],"x":"var $bm_rt; var p = parent.content('Simple Path')('Contents')('Path 1')('Path').pointOnPath(0.5); $bm_rt = hasParent ? parent.fromComp(parent.toComp(p)) : p;"},
                    "a":{"a":0,"k":[0,0]}
                },
                "shapes":[
                    {"ty":"rc","p":{"k":[0,0]},"s":{"k":[20,20]},"r":{"k":0}},
                    {"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}
                ]
            }
        ]
    }"##;
    let pf = CompiledAsset::decode(&compile_lottie_to_bytes(path_follow, LottieOptions::default()).unwrap())
        .unwrap();
    let pf_px = rasterize_rgba(&pf, 120, 120, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&pf_px, 120, 60, 60),
        [255, 0, 0, 255],
        "pointOnPath(0.5) via Contents accessor must place red dot at (60,60)"
    );
}
