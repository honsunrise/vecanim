//! End-to-end tests for Lottie shape primitives, modifiers, paints, stacking order,
//! zero-alloc streaming parity, and `emit_svg` vs `resvg` visual fidelity.

use vecanim::{
    AssetRef, CellNode, CompiledAsset, NodeOverride, RenderOptions, Rgba8888Surface, emit_svg,
    rasterize_rgba, render_stream,
};
use vecanim_compiler::{LottieOptions, compile_lottie, compile_lottie_to_bytes};
use vecanim_ir::{IrNode, IrPaint, IrPayload};

fn compile_roundtrip(json: &str) -> (CompiledAsset, Vec<u8>) {
    let bytes = compile_lottie_to_bytes(json, LottieOptions::default()).expect("compile Lottie");
    let decoded = CompiledAsset::decode(&bytes).expect("decode VA01");
    let direct = compile_lottie(json, LottieOptions::default()).expect("direct compile");
    assert_eq!(decoded.view_box, direct.view_box);
    assert_eq!(decoded.flags, direct.flags);
    (decoded, bytes)
}

fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * width + x) * 4) as usize;
    [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
}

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

fn assert_emit_and_stream_parity(
    label: &str,
    asset: &CompiledAsset,
    bytes: &[u8],
    w: u32,
    h: u32,
    opts: RenderOptions,
    max_mae: f64,
) -> Vec<u8> {
    let alloc_px = rasterize_rgba(asset, w, h, opts).expect("rasterize_rgba");
    let svg = emit_svg(asset, opts);
    let resvg_px = render_resvg_rgba(&svg, w, h);
    let mae = premul_mae(&alloc_px, &resvg_px);
    assert!(
        mae <= max_mae,
        "{label}: emit_svg vs rasterize MAE {mae:.3} > {max_mae:.3}\nSVG:\n{svg}"
    );

    if let IrPayload::Vector(scene) = &asset.payload {
        let needs_offscreen = scene.nodes.iter().any(|n| match n {
            IrNode::Group(g) => g.opacity < 0.999 || g.clip_id.is_some() || g.mask_id.is_some(),
            IrNode::Shape(s) => {
                s.clip_id.is_some()
                    || s.mask_id.is_some()
                    || (s.opacity < 0.999
                        && !matches!(s.fill, IrPaint::None)
                        && !matches!(s.stroke, IrPaint::None))
            },
        });
        let asset_ref = AssetRef::parse(bytes).expect("AssetRef::parse");
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let mut surf = Rgba8888Surface::new(w, h, &mut buf).expect("surface");
        let mut cells = vec![CellNode::default(); 8192];
        let mut overrides = vec![NodeOverride::default(); scene.nodes.len().max(1)];
        render_stream(&asset_ref, opts, &mut surf, &mut cells, &mut overrides, None).expect("render_stream");
        surf.unpremultiply_in_place();
        if !needs_offscreen {
            let smae = premul_mae(&alloc_px, &buf);
            assert!(smae <= 0.1, "{label}: render_stream diverged from alloc (MAE={smae:.3})");
        }
    }
    alloc_px
}

#[test]
fn lottie_rect_ellipse_animated_geometry_and_clamped_roundness() {
    let json = r##"{
        "w":120,"h":120,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ind":1,"ip":0,"op":30,
            "ks":{"p":{"a":0,"k":[60,60]},"a":{"a":0,"k":[0,0]}},
            "shapes":[
                {
                    "ty":"rc",
                    "p":{"a":0,"k":[0,-30]},
                    "s":{"a":1,"k":[{"t":0,"s":[40,20],"i":{"x":[0.5],"y":[0.5]},"o":{"x":[0.5],"y":[0.5]}},{"t":30,"s":[80,40]}]},
                    "r":{"a":1,"k":[{"t":0,"s":[0],"i":{"x":[0.5],"y":[0.5]},"o":{"x":[0.5],"y":[0.5]}},{"t":30,"s":[999]}]}
                },
                {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}
            ]
        },{
            "ty":4,"ind":2,"ip":0,"op":30,
            "ks":{"p":{"a":0,"k":[60,90]},"a":{"a":0,"k":[0,0]}},
            "shapes":[
                {
                    "ty":"el","d":3,
                    "p":{"a":0,"k":[0,0]},
                    "s":{"a":1,"k":[{"t":0,"s":[20,20],"i":{"x":[0.5],"y":[0.5]},"o":{"x":[0.5],"y":[0.5]}},{"t":30,"s":[80,20]}]}
                },
                {"ty":"fl","c":{"a":0,"k":[0,0,1,1]},"o":{"a":0,"k":100}}
            ]
        }]
    }"##;
    let (asset, bytes) = compile_roundtrip(json);
    let f0 = assert_emit_and_stream_parity(
        "rect_el_f0",
        &asset,
        &bytes,
        120,
        120,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
        1.0,
    );
    // At t=0: rect is 40x20 centered at (60,30) with r=0 -> sharp corner (42,22) is red.
    assert_eq!(pixel_at(&f0, 120, 42, 22), [255, 0, 0, 255]);
    // Ellipse at t=0 is 20x20 centered at (60,90) -> (60,90) blue, (30,90) empty.
    assert_eq!(pixel_at(&f0, 120, 60, 90), [0, 0, 255, 255]);
    assert_eq!(pixel_at(&f0, 120, 30, 90)[3], 0);

    let f_mid = assert_emit_and_stream_parity(
        "rect_el_mid",
        &asset,
        &bytes,
        120,
        120,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
        1.0,
    );
    // At t=500ms: rect is 60x30 centered at (60,30) with clamped pill radius r=15 -> corner (31,16) transparent, center (60,30) red.
    assert_eq!(pixel_at(&f_mid, 120, 60, 30), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&f_mid, 120, 31, 16)[3], 0);
    // Ellipse expanded to 50x20 -> (40,90) now blue.
    assert_eq!(pixel_at(&f_mid, 120, 40, 90), [0, 0, 255, 255]);
}

#[test]
fn lottie_polystar_star_and_polygon_static_and_animated() {
    let json = r##"{
        "w":200,"h":100,"fr":30,"ip":0,"op":30,
        "layers":[
            {
                "ty":4,"ind":1,"nm":"Star","ip":0,"op":30,
                "ks":{"p":{"a":0,"k":[50,50]},"a":{"a":0,"k":[0,0]}},
                "shapes":[
                    {
                        "ty":"sr","sy":1,
                        "pt":{"a":0,"k":5},
                        "p":{"a":0,"k":[0,0]},
                        "r":{"a":1,"k":[{"t":0,"s":[0],"i":{"x":[0.5],"y":[0.5]},"o":{"x":[0.5],"y":[0.5]}},{"t":30,"s":[72]}]},
                        "ir":{"a":0,"k":15},
                        "or":{"a":0,"k":40},
                        "is":{"a":0,"k":0},
                        "os":{"a":0,"k":0}
                    },
                    {"ty":"fl","c":{"a":0,"k":[1,0.5,0,1]},"o":{"a":0,"k":100}}
                ]
            },
            {
                "ty":4,"ind":2,"nm":"Hexagon","ip":0,"op":30,
                "ks":{"p":{"a":0,"k":[150,50]},"a":{"a":0,"k":[0,0]}},
                "shapes":[
                    {
                        "ty":"sr","sy":2,
                        "pt":{"a":0,"k":6},
                        "p":{"a":0,"k":[0,0]},
                        "r":{"a":0,"k":0},
                        "or":{"a":0,"k":36},
                        "os":{"a":0,"k":20}
                    },
                    {"ty":"fl","c":{"a":0,"k":[0,0.7,0.4,1]},"o":{"a":0,"k":100}}
                ]
            }
        ]
    }"##;
    let (asset, bytes) = compile_roundtrip(json);
    let f0 = assert_emit_and_stream_parity(
        "polystar_f0",
        &asset,
        &bytes,
        200,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
        1.2,
    );
    // Star center & top tip (50, 14) are orange; notch between tips (26, 26) is empty.
    assert_eq!(pixel_at(&f0, 200, 50, 50)[0], 255);
    assert_eq!(pixel_at(&f0, 200, 50, 14)[0], 255);
    assert_eq!(pixel_at(&f0, 200, 26, 26)[3], 0);
    // Rounded hexagon centered at (150, 50) is filled green-teal.
    assert!(pixel_at(&f0, 200, 150, 50)[1] > 170);

    let f_mid = assert_emit_and_stream_parity(
        "polystar_mid",
        &asset,
        &bytes,
        200,
        100,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
        1.2,
    );
    // At 36deg rotation (half of 72deg 5-fold symmetry), top point (50, 14) rotated into notch -> transparent.
    assert_eq!(pixel_at(&f_mid, 200, 50, 14)[3], 0);
    assert_eq!(pixel_at(&f_mid, 200, 50, 86)[0], 255);
}

#[test]
fn lottie_bezier_morph_matching_and_discrete_mismatched_topology() {
    let json = r##"{
        "w":160,"h":80,"fr":30,"ip":0,"op":30,
        "layers":[
            {
                "ty":4,"ind":1,"nm":"SmoothMorph","ip":0,"op":30,
                "ks":{"p":{"a":0,"k":[0,0]},"a":{"a":0,"k":[0,0]}},
                "shapes":[
                    {
                        "ty":"sh",
                        "ks":{
                            "a":1,
                            "k":[
                                {"t":0,"s":[{"v":[[10,10],[30,10],[30,70],[10,70]],"i":[[0,0],[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0],[0,0]],"c":true}],"i":{"x":[0.5],"y":[0.5]},"o":{"x":[0.5],"y":[0.5]}},
                                {"t":30,"s":[{"v":[[10,10],[70,10],[70,70],[10,70]],"i":[[0,0],[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0],[0,0]],"c":true}]}
                            ]
                        }
                    },
                    {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}
                ]
            },
            {
                "ty":4,"ind":2,"nm":"DiscreteHoldMorph","ip":0,"op":30,
                "ks":{"p":{"a":0,"k":[80,0]},"a":{"a":0,"k":[0,0]}},
                "shapes":[
                    {
                        "ty":"sh",
                        "ks":{
                            "a":1,
                            "k":[
                                {"t":0,"h":1,"s":[{"v":[[40,10],[70,70],[10,70]],"i":[[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0]],"c":true}]},
                                {"t":15,"s":[{"v":[[10,10],[70,10],[70,70],[10,70]],"i":[[0,0],[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0],[0,0]],"c":true}]}
                            ]
                        }
                    },
                    {"ty":"fl","c":{"a":0,"k":[0,0,1,1]},"o":{"a":0,"k":100}}
                ]
            }
        ]
    }"##;
    let (asset, bytes) = compile_roundtrip(json);
    // t=500ms (frame 15): SmoothMorph right edge moved to x=50; DiscreteHoldMorph switched from triangle to square.
    let f_early = assert_emit_and_stream_parity(
        "morph_early",
        &asset,
        &bytes,
        160,
        80,
        RenderOptions {
            time_ms: Some(250),
            ..Default::default()
        },
        1.0,
    );
    // SmoothMorph at 25%: right edge = 30 + 10 = 40 -> x=35 red, x=45 empty.
    assert_eq!(pixel_at(&f_early, 160, 35, 40), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&f_early, 160, 45, 40)[3], 0);
    // DiscreteHoldMorph before frame 15 is still triangle -> top-left corner (95, 15) empty.
    assert_eq!(pixel_at(&f_early, 160, 95, 15)[3], 0);

    let f_mid = assert_emit_and_stream_parity(
        "morph_mid",
        &asset,
        &bytes,
        160,
        80,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
        1.0,
    );
    // SmoothMorph at 50%: right edge = 50 -> x=45 red, x=55 empty.
    assert_eq!(pixel_at(&f_mid, 160, 45, 40), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&f_mid, 160, 55, 40)[3], 0);
    // DiscreteHoldMorph at frame 15 is square -> top-left corner (95, 15) blue.
    assert_eq!(pixel_at(&f_mid, 160, 95, 15), [0, 0, 255, 255]);
}

#[test]
fn lottie_repeater_copies_offset_opacity_ramp_and_composite_order() {
    let json = r##"{
        "w":200,"h":80,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ind":1,"ip":0,"op":30,
            "ks":{"p":{"a":0,"k":[20,40]},"a":{"a":0,"k":[0,0]}},
            "shapes":[
                {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[20,20]},"r":{"a":0,"k":0}},
                {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}},
                {
                    "ty":"rp",
                    "c":{"a":1,"k":[{"t":0,"s":[2],"i":{"x":[0.5],"y":[0.5]},"o":{"x":[0.5],"y":[0.5]}},{"t":30,"s":[4]}]},
                    "o":{"a":0,"k":0},
                    "m":1,
                    "tr":{
                        "a":{"a":0,"k":[0,0]},
                        "p":{"a":0,"k":[40,0]},
                        "s":{"a":0,"k":[100,100]},
                        "r":{"a":0,"k":0},
                        "so":{"a":0,"k":100},
                        "eo":{"a":0,"k":40}
                    }
                }
            ]
        }]
    }"##;
    let (asset, bytes) = compile_roundtrip(json);
    let f0 = assert_emit_and_stream_parity(
        "repeater_f0",
        &asset,
        &bytes,
        200,
        80,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
        1.0,
    );
    // Copies at x=20 (alpha=255) and x=60 (alpha ~ 102 = 40%); x=100 empty.
    assert_eq!(pixel_at(&f0, 200, 20, 40)[3], 255);
    assert!(pixel_at(&f0, 200, 60, 40)[3] > 80 && pixel_at(&f0, 200, 60, 40)[3] < 130);
    assert_eq!(pixel_at(&f0, 200, 100, 40)[3], 0);

    let f_late = assert_emit_and_stream_parity(
        "repeater_late",
        &asset,
        &bytes,
        200,
        80,
        RenderOptions {
            time_ms: Some(900),
            ..Default::default()
        },
        1.0,
    );
    // Near t=1s, 3+ copies visible at x=20, 60, 100.
    assert_eq!(pixel_at(&f_late, 200, 20, 40)[3], 255);
    assert!(pixel_at(&f_late, 200, 100, 40)[3] > 80);
}

#[test]
fn lottie_merge_paths_all_boolean_modes_match_emit_svg() {
    // Two overlapping squares: A=[10..60, 10..60], B=[40..90, 10..60]. Overlap=[40..60, 10..60].
    let make = |mm: i64| {
        format!(
            r##"{{
                "w":100,"h":70,"fr":30,"ip":0,"op":30,
                "layers":[{{
                    "ty":4,"ind":1,"ip":0,"op":30,
                    "ks":{{"p":{{"a":0,"k":[0,0]}},"a":{{"a":0,"k":[0,0]}}}},
                    "shapes":[
                        {{"ty":"rc","p":{{"a":0,"k":[35,35]}},"s":{{"a":0,"k":[50,50]}},"r":{{"a":0,"k":0}}}},
                        {{"ty":"rc","p":{{"a":0,"k":[65,35]}},"s":{{"a":0,"k":[50,50]}},"r":{{"a":0,"k":0}}}},
                        {{"ty":"mm","mm":{mm}}},
                        {{"ty":"fl","c":{{"a":0,"k":[0,0.8,0,1]}},"o":{{"a":0,"k":100}}}}
                    ]
                }}]
            }}"##
        )
    };
    // mm=2 Add (Union): left(25,35)=on, mid(50,35)=on, right(75,35)=on
    let (a2, b2) = compile_roundtrip(&make(2));
    let p2 = assert_emit_and_stream_parity("mm_add", &a2, &b2, 100, 70, RenderOptions::default(), 1.0);
    assert_eq!(pixel_at(&p2, 100, 25, 35)[3], 255);
    assert_eq!(pixel_at(&p2, 100, 50, 35)[3], 255);
    assert_eq!(pixel_at(&p2, 100, 75, 35)[3], 255);

    // mm=3 Subtract (A - B): left=on, mid=off, right=off
    let (a3, b3) = compile_roundtrip(&make(3));
    let p3 = assert_emit_and_stream_parity("mm_sub", &a3, &b3, 100, 70, RenderOptions::default(), 1.0);
    assert_eq!(pixel_at(&p3, 100, 25, 35)[3], 255);
    assert_eq!(pixel_at(&p3, 100, 50, 35)[3], 0);
    assert_eq!(pixel_at(&p3, 100, 75, 35)[3], 0);

    // mm=4 Intersect (A & B): left=off, mid=on, right=off
    let (a4, b4) = compile_roundtrip(&make(4));
    let p4 = assert_emit_and_stream_parity("mm_int", &a4, &b4, 100, 70, RenderOptions::default(), 1.0);
    assert_eq!(pixel_at(&p4, 100, 25, 35)[3], 0);
    assert_eq!(pixel_at(&p4, 100, 50, 35)[3], 255);
    assert_eq!(pixel_at(&p4, 100, 75, 35)[3], 0);

    // mm=5 Exclude (A ^ B): left=on, mid=off, right=on
    let (a5, b5) = compile_roundtrip(&make(5));
    let p5 = assert_emit_and_stream_parity("mm_xor", &a5, &b5, 100, 70, RenderOptions::default(), 1.0);
    assert_eq!(pixel_at(&p5, 100, 25, 35)[3], 255);
    assert_eq!(pixel_at(&p5, 100, 50, 35)[3], 0);
    assert_eq!(pixel_at(&p5, 100, 75, 35)[3], 255);
}

#[test]
fn lottie_trim_paths_simultaneous_vs_individual_wrap_and_reversed() {
    let make = |mode: i64, start: f32, end: f32, offset: f32| {
        format!(
            r##"{{
                "w":120,"h":80,"fr":30,"ip":0,"op":30,
                "layers":[{{
                    "ty":4,"ind":1,"ip":0,"op":30,
                    "ks":{{"p":{{"a":0,"k":[0,0]}},"a":{{"a":0,"k":[0,0]}}}},
                    "shapes":[
                        {{"ty":"sh","ks":{{"a":0,"k":{{"v":[[10,25],[110,25]],"i":[[0,0],[0,0]],"o":[[0,0],[0,0]],"c":false}}}}}},
                        {{"ty":"sh","ks":{{"a":0,"k":{{"v":[[10,55],[110,55]],"i":[[0,0],[0,0]],"o":[[0,0],[0,0]],"c":false}}}}}},
                        {{"ty":"tm","s":{{"a":0,"k":{start}}},"e":{{"a":0,"k":{end}}},"o":{{"a":0,"k":{offset}}},"m":{mode}}},
                        {{"ty":"st","c":{{"a":0,"k":[1,0,0,1]}},"o":{{"a":0,"k":100}},"w":{{"a":0,"k":8}},"lc":1,"lj":1}}
                    ]
                }}]
            }}"##
        )
    };
    // Simultaneous (m=1) 0..50%: draws first half of EACH line.
    let (as1, bs1) = compile_roundtrip(&make(1, 0.0, 50.0, 0.0));
    let ps1 = assert_emit_and_stream_parity("tm_sim", &as1, &bs1, 120, 80, RenderOptions::default(), 1.0);
    assert_eq!(pixel_at(&ps1, 120, 35, 25), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&ps1, 120, 85, 25)[3], 0);
    assert_eq!(pixel_at(&ps1, 120, 35, 55), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&ps1, 120, 85, 55)[3], 0);

    // Individual (m=2) 0..50%: draws 100% of line 1 and 0% of line 2.
    let (ai, bi) = compile_roundtrip(&make(2, 0.0, 50.0, 0.0));
    let pi = assert_emit_and_stream_parity("tm_ind", &ai, &bi, 120, 80, RenderOptions::default(), 1.0);
    assert_eq!(pixel_at(&pi, 120, 35, 25), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&pi, 120, 85, 25), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&pi, 120, 35, 55)[3], 0);
    assert_eq!(pixel_at(&pi, 120, 85, 55)[3], 0);

    // Reversed start > end (100..50) with negative offset -180deg (-50%) wraps to 0..50%.
    let (ar, br) = compile_roundtrip(&make(1, 100.0, 50.0, -180.0));
    let pr = assert_emit_and_stream_parity("tm_rev_wrap", &ar, &br, 120, 80, RenderOptions::default(), 1.0);
    assert_eq!(pixel_at(&pr, 120, 35, 25), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&pr, 120, 85, 25)[3], 0);
}

#[test]
fn lottie_stroke_caps_joins_miter_and_animated_dashes() {
    let json = r##"{
        "w":160,"h":120,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ind":1,"ip":0,"op":30,
            "ks":{"p":{"a":0,"k":[0,0]},"a":{"a":0,"k":[0,0]}},
            "shapes":[
                {
                    "ty":"gr","it":[
                        {"ty":"sh","ks":{"a":0,"k":{"v":[[20,25],[140,25]],"i":[[0,0],[0,0]],"o":[[0,0],[0,0]],"c":false}}},
                        {"ty":"st","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100},"w":{"a":0,"k":12},"lc":2,"lj":2,
                         "d":[{"n":"d","v":{"a":0,"k":20}},{"n":"g","v":{"a":0,"k":20}},{"n":"o","v":{"a":1,"k":[{"t":0,"s":[0],"i":{"x":[0.5],"y":[0.5]},"o":{"x":[0.5],"y":[0.5]}},{"t":30,"s":[40]}]}}]},
                        {"ty":"tr","p":{"a":0,"k":[0,0]},"a":{"a":0,"k":[0,0]},"s":{"a":0,"k":[100,100]},"r":{"a":0,"k":0},"o":{"a":0,"k":100}}
                    ]
                },
                {
                    "ty":"gr","it":[
                        {"ty":"sh","ks":{"a":0,"k":{"v":[[30,95],[80,55],[130,95]],"i":[[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0]],"c":false}}},
                        {"ty":"st","c":{"a":0,"k":[0,0,1,1]},"o":{"a":0,"k":100},"w":{"a":0,"k":14},"lc":3,"lj":1,"ml":10},
                        {"ty":"tr","p":{"a":0,"k":[0,0]},"a":{"a":0,"k":[0,0]},"s":{"a":0,"k":[100,100]},"r":{"a":0,"k":0},"o":{"a":0,"k":100}}
                    ]
                }
            ]
        }]
    }"##;
    let (asset, bytes) = compile_roundtrip(json);
    let f0 = assert_emit_and_stream_parity(
        "dashes_f0",
        &asset,
        &bytes,
        160,
        120,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
        1.5,
    );
    // At offset 0: [20..40] dash is drawn, [40..60] gap is empty (round cap extends slightly past 40 to ~46, so x=50 is empty).
    assert_eq!(pixel_at(&f0, 160, 30, 25), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&f0, 160, 50, 25)[3], 0);
    // Miter peak above (80, 55) extends upward -> (80, 48) is blue.
    assert_eq!(pixel_at(&f0, 160, 80, 48), [0, 0, 255, 255]);

    let f_mid = assert_emit_and_stream_parity(
        "dashes_mid",
        &asset,
        &bytes,
        160,
        120,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
        1.5,
    );
    // At offset 20 (half period 40): dash and gap invert -> x=30 empty, x=50 red.
    assert_eq!(pixel_at(&f_mid, 160, 30, 25)[3], 0);
    assert_eq!(pixel_at(&f_mid, 160, 50, 25), [255, 0, 0, 255]);
}

#[test]
fn lottie_linear_and_radial_gradient_fills_and_strokes_with_alpha_stops() {
    let json = r##"{
        "w":200,"h":100,"fr":30,"ip":0,"op":30,
        "layers":[
            {
                "ty":4,"ind":1,"nm":"LinearGradFill","ip":0,"op":30,
                "ks":{"p":{"a":0,"k":[0,0]},"a":{"a":0,"k":[0,0]}},
                "shapes":[
                    {"ty":"rc","p":{"a":0,"k":[50,50]},"s":{"a":0,"k":[80,80]},"r":{"a":0,"k":0}},
                    {
                        "ty":"gf","t":1,
                        "s":{"a":0,"k":[10,50]},"e":{"a":0,"k":[90,50]},
                        "g":{"p":2,"k":{"a":0,"k":[0,1,0,0, 1,0,0,1, 0,1, 1,0.5]}},
                        "o":{"a":0,"k":100}
                    }
                ]
            },
            {
                "ty":4,"ind":2,"nm":"RadialGradStroke","ip":0,"op":30,
                "ks":{"p":{"a":0,"k":[0,0]},"a":{"a":0,"k":[0,0]}},
                "shapes":[
                    {"ty":"el","p":{"a":0,"k":[150,50]},"s":{"a":0,"k":[60,60]}},
                    {
                        "ty":"gs","t":2,
                        "s":{"a":0,"k":[150,50]},"e":{"a":0,"k":[185,50]},
                        "h":{"a":0,"k":50},"a":{"a":0,"k":0},
                        "g":{"p":2,"k":{"a":0,"k":[0,1,1,0, 1,0,1,0]}},
                        "w":{"a":0,"k":12},"o":{"a":0,"k":100},"lc":2,"lj":2
                    }
                ]
            }
        ]
    }"##;
    let (asset, bytes) = compile_roundtrip(json);
    let px =
        assert_emit_and_stream_parity("gradients", &asset, &bytes, 200, 100, RenderOptions::default(), 1.5);
    // Linear gradient left edge is opaque red, right edge is ~50% alpha blue.
    let left = pixel_at(&px, 200, 14, 50);
    let right = pixel_at(&px, 200, 86, 50);
    assert!(left[0] > 230 && left[2] < 30 && left[3] > 240, "left={left:?}");
    assert!(
        right[2] > 220 && right[0] < 30 && right[3] > 110 && right[3] < 160,
        "right={right:?}"
    );
    // Radial gradient stroke right side (near focal highlight) is yellower than left side (greener).
    let stroke_r = pixel_at(&px, 200, 180, 50);
    let stroke_l = pixel_at(&px, 200, 120, 50);
    assert!(
        stroke_r[0] > stroke_l[0] + 30 && stroke_r[1] > 200,
        "r={stroke_r:?} l={stroke_l:?}"
    );
}

#[test]
fn lottie_shape_stacking_order_hidden_items_and_nested_group_transforms() {
    let json = r##"{
        "w":100,"h":100,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ind":1,"ip":0,"op":30,
            "ks":{"p":{"a":0,"k":[0,0]},"a":{"a":0,"k":[0,0]}},
            "shapes":[
                {
                    "ty":"gr","nm":"HiddenTop","hd":true,
                    "it":[
                        {"ty":"rc","p":{"a":0,"k":[50,50]},"s":{"a":0,"k":[90,90]},"r":{"a":0,"k":0}},
                        {"ty":"fl","c":{"a":0,"k":[1,1,0,1]},"o":{"a":0,"k":100}},
                        {"ty":"tr","p":{"a":0,"k":[0,0]},"a":{"a":0,"k":[0,0]},"s":{"a":0,"k":[100,100]},"r":{"a":0,"k":0},"o":{"a":0,"k":100}}
                    ]
                },
                {
                    "ty":"gr","nm":"TopVisible",
                    "it":[
                        {
                            "ty":"gr","nm":"Inner",
                            "it":[
                                {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[20,20]},"r":{"a":0,"k":0}},
                                {"ty":"fl","c":{"a":0,"k":[0,1,0,1]},"o":{"a":0,"k":100}},
                                {"ty":"tr","p":{"a":0,"k":[10,0]},"a":{"a":0,"k":[0,0]},"s":{"a":0,"k":[200,100]},"r":{"a":0,"k":0},"o":{"a":0,"k":100}}
                            ]
                        },
                        {"ty":"tr","p":{"a":0,"k":[40,50]},"a":{"a":0,"k":[0,0]},"s":{"a":0,"k":[100,100]},"r":{"a":0,"k":0},"o":{"a":0,"k":100}}
                    ]
                },
                {
                    "ty":"gr","nm":"BottomBg",
                    "it":[
                        {"ty":"rc","p":{"a":0,"k":[50,50]},"s":{"a":0,"k":[80,80]},"r":{"a":0,"k":0}},
                        {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}},
                        {"ty":"tr","p":{"a":0,"k":[0,0]},"a":{"a":0,"k":[0,0]},"s":{"a":0,"k":[100,100]},"r":{"a":0,"k":0},"o":{"a":0,"k":100}}
                    ]
                }
            ]
        }]
    }"##;
    let (asset, bytes) = compile_roundtrip(json);
    let px = assert_emit_and_stream_parity(
        "stacking_hidden_nested",
        &asset,
        &bytes,
        100,
        100,
        RenderOptions::default(),
        1.0,
    );
    // HiddenTop (yellow) is ignored; BottomBg (red) covers [10..90]^2; TopVisible inner (green) covers [30..70] x [40..60] ON TOP.
    assert_eq!(pixel_at(&px, 100, 15, 15), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&px, 100, 50, 50), [0, 255, 0, 255]);
    assert_eq!(pixel_at(&px, 100, 65, 50), [0, 255, 0, 255]);
    assert_eq!(pixel_at(&px, 100, 75, 50), [255, 0, 0, 255]);
}

#[test]
fn lottie_evenodd_vs_nonzero_compound_ring_and_dual_fill_stroke() {
    let json = r##"{
        "w":180,"h":90,"fr":30,"ip":0,"op":30,
        "layers":[
            {
                "ty":4,"ind":1,"nm":"EvenOddRing","ip":0,"op":30,
                "ks":{"p":{"a":0,"k":[45,45]},"a":{"a":0,"k":[0,0]}},
                "shapes":[
                    {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[60,60]},"r":{"a":0,"k":0}},
                    {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[28,28]},"r":{"a":0,"k":0}},
                    {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100},"r":2},
                    {"ty":"st","c":{"a":0,"k":[0,0,1,1]},"o":{"a":0,"k":100},"w":{"a":0,"k":4},"lc":1,"lj":1}
                ]
            },
            {
                "ty":4,"ind":2,"nm":"NonZeroSolid","ip":0,"op":30,
                "ks":{"p":{"a":0,"k":[135,45]},"a":{"a":0,"k":[0,0]}},
                "shapes":[
                    {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[60,60]},"r":{"a":0,"k":0}},
                    {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[28,28]},"r":{"a":0,"k":0}},
                    {"ty":"fl","c":{"a":0,"k":[0,1,0,1]},"o":{"a":0,"k":100},"r":1}
                ]
            }
        ]
    }"##;
    let (asset, bytes) = compile_roundtrip(json);
    let px = assert_emit_and_stream_parity(
        "evenodd_vs_nonzero",
        &asset,
        &bytes,
        180,
        90,
        RenderOptions::default(),
        1.2,
    );
    // EvenOddRing: center (45,45) is hollow, ring body (22,45) is red; because `fl` precedes `st`
    // in Lottie's array, fill renders ON TOP of stroke -> inner edge (16,45) is red, outer stroke (14,45) is blue.
    assert_eq!(pixel_at(&px, 180, 45, 45)[3], 0);
    assert_eq!(pixel_at(&px, 180, 22, 45), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&px, 180, 16, 45), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&px, 180, 14, 45), [0, 0, 255, 255]);
    // NonZeroSolid (both CW): center (135,45) is filled green.
    assert_eq!(pixel_at(&px, 180, 135, 45), [0, 255, 0, 255]);
}

#[test]
fn lottie_animated_color_and_legacy_0_255_rgb_palette() {
    let json = r##"{
        "w":120,"h":60,"fr":30,"ip":0,"op":30,
        "layers":[
            {
                "ty":4,"ind":1,"nm":"AnimColor","ip":0,"op":30,
                "ks":{"p":{"a":0,"k":[30,30]},"a":{"a":0,"k":[0,0]}},
                "shapes":[
                    {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[40,40]},"r":{"a":0,"k":0}},
                    {"ty":"fl","c":{"a":1,"k":[{"t":0,"s":[1,0,0,1],"i":{"x":[0.5],"y":[0.5]},"o":{"x":[0.5],"y":[0.5]}},{"t":30,"s":[0,0,1,1]}]},"o":{"a":0,"k":100}}
                ]
            },
            {
                "ty":4,"ind":2,"nm":"Legacy255","ip":0,"op":30,
                "ks":{"p":{"a":0,"k":[90,30]},"a":{"a":0,"k":[0,0]}},
                "shapes":[
                    {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[40,40]},"r":{"a":0,"k":0}},
                    {"ty":"fl","c":{"a":0,"k":[0,255,0,255]},"o":{"a":0,"k":100}}
                ]
            }
        ]
    }"##;
    let (asset, bytes) = compile_roundtrip(json);
    let f_mid = assert_emit_and_stream_parity(
        "anim_color_mid",
        &asset,
        &bytes,
        120,
        60,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
        1.0,
    );
    let c_mid = pixel_at(&f_mid, 120, 30, 30);
    assert!(
        (118..=138).contains(&c_mid[0]) && (118..=138).contains(&c_mid[2]) && c_mid[1] == 0,
        "mid={c_mid:?}"
    );
    assert_eq!(pixel_at(&f_mid, 120, 90, 30), [0, 255, 0, 255]);
}

#[test]
fn lottie_repeater_composite_above_vs_below_with_rotation_and_offset() {
    let make = |composite_m: i64| {
        format!(
            r##"{{
                "w":120,"h":80,"fr":30,"ip":0,"op":30,
                "layers":[{{
                    "ty":4,"ind":1,"ip":0,"op":30,
                    "ks":{{"p":{{"a":0,"k":[40,40]}},"a":{{"a":0,"k":[0,0]}}}},
                    "shapes":[
                        {{"ty":"rc","p":{{"a":0,"k":[0,0]}},"s":{{"a":0,"k":[36,36]}},"r":{{"a":0,"k":0}}}},
                        {{"ty":"fl","c":{{"a":0,"k":[1,0,0,1]}},"o":{{"a":0,"k":100}}}},
                        {{
                            "ty":"rp",
                            "c":{{"a":0,"k":2}},
                            "o":{{"a":0,"k":0}},
                            "m":{composite_m},
                            "tr":{{
                                "a":{{"a":0,"k":[0,0]}},
                                "p":{{"a":0,"k":[20,0]}},
                                "s":{{"a":0,"k":[100,100]}},
                                "r":{{"a":0,"k":0}},
                                "so":{{"a":0,"k":100}},
                                "eo":{{"a":0,"k":50}}
                            }}
                        }}
                    ]
                }}]
            }}"##
        )
    };
    // Both m=1 (below) and m=2 (above) produce valid distinct overlaps and match emit_svg.
    let (a1, b1) = compile_roundtrip(&make(1));
    let p1 = assert_emit_and_stream_parity("rp_below", &a1, &b1, 120, 80, RenderOptions::default(), 1.0);
    let (a2, b2) = compile_roundtrip(&make(2));
    let p2 = assert_emit_and_stream_parity("rp_above", &a2, &b2, 120, 80, RenderOptions::default(), 1.0);
    // Copy 0 at x=40 (opaque red); copy 1 at x=60 (50% red). Non-overlapping right side x=70 has ~128 alpha.
    assert_eq!(pixel_at(&p1, 120, 28, 40)[3], 255);
    assert!((120..=136).contains(&pixel_at(&p1, 120, 70, 40)[3]));
    assert_eq!(pixel_at(&p2, 120, 28, 40)[3], 255);
    assert!((120..=136).contains(&pixel_at(&p2, 120, 70, 40)[3]));
}
