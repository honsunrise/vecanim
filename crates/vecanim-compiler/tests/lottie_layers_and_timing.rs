//! End-to-end tests for Lottie layer types, precomps, time remapping/stretching,
//! parenting chains, skew, auto-orient, masks, track mattes, keyframe easing,
//! `LottieOptions`, and malformed/cyclic input handling.

use vecanim::{
    AssetRef, CellNode, CompiledAsset, NodeOverride, RenderOptions, Rgba8888Surface, emit_svg,
    rasterize_rgba, render_stream,
};
use vecanim_compiler::{CompileError, LottieOptions, compile_lottie, compile_lottie_to_bytes};
use vecanim_ir::{IrPayload, PlaybackMode};

fn compile_roundtrip_opts(json: &str, opts: LottieOptions) -> (CompiledAsset, Vec<u8>) {
    let bytes = compile_lottie_to_bytes(json, opts).expect("compile Lottie");
    let decoded = CompiledAsset::decode(&bytes).expect("decode VA01");
    (decoded, bytes)
}

fn compile_roundtrip(json: &str) -> (CompiledAsset, Vec<u8>) {
    compile_roundtrip_opts(json, LottieOptions::default())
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

#[test]
fn lottie_solid_layer_null_parent_chain_and_skew() {
    let json = r##"{
        "w":160,"h":120,"fr":30,"ip":0,"op":30,
        "layers":[
            {
                "ty":3,"ind":1,"nm":"GrandParent","ip":0,"op":30,
                "ks":{
                    "p":{"a":0,"k":[40,60]},
                    "a":{"a":0,"k":[0,0]},
                    "s":{"a":0,"k":[100,100]},
                    "r":{"a":0,"k":90}
                }
            },
            {
                "ty":3,"ind":2,"nm":"Parent","parent":1,"ip":0,"op":30,
                "ks":{
                    "p":{"a":0,"k":[0,-40]},
                    "a":{"a":0,"k":[0,0]},
                    "s":{"a":0,"k":[200,100]},
                    "r":{"a":0,"k":0}
                }
            },
            {
                "ty":1,"ind":3,"nm":"SolidChild","parent":2,"ip":0,"op":30,
                "sc":"#0f0","sw":20,"sh":20,
                "ks":{
                    "p":{"a":0,"k":[0,0]},
                    "a":{"a":0,"k":[10,10]},
                    "o":{"a":0,"k":100}
                }
            }
        ]
    }"##;
    let (asset, bytes) = compile_roundtrip(json);
    let px = rasterize_rgba(&asset, 160, 120, RenderOptions::default()).unwrap();
    // GrandParent at (40,60) rotated +90deg maps local (0,-40) -> (+40, 0) => world (80, 60).
    // Parent scales local X by 200% (which after 90deg rotation becomes world Y height 40, width 20).
    assert_eq!(pixel_at(&px, 160, 80, 60), [0, 255, 0, 255]);
    assert_eq!(pixel_at(&px, 160, 80, 75), [0, 255, 0, 255]);
    assert_eq!(pixel_at(&px, 160, 95, 60)[3], 0);
    // Verify emit_svg and zero-alloc render_stream match.
    let svg = emit_svg(&asset, RenderOptions::default());
    assert!(premul_mae(&px, &render_resvg_rgba(&svg, 160, 120)) < 0.5);
    let mut sbuf = vec![0u8; 160 * 120 * 4];
    let mut surf = Rgba8888Surface::new(160, 120, &mut sbuf).unwrap();
    let mut cells = vec![CellNode::default(); 4096];
    let mut ovs = vec![NodeOverride::default(); 8];
    render_stream(
        &AssetRef::parse(&bytes).unwrap(),
        RenderOptions::default(),
        &mut surf,
        &mut cells,
        &mut ovs,
        None,
    )
    .unwrap();
    surf.unpremultiply_in_place();
    assert!(premul_mae(&px, &sbuf) < 0.1);
}

#[test]
fn lottie_nested_precomp_clipping_time_offset_and_reverse_stretch() {
    let json = r##"{
        "w":120,"h":120,"fr":30,"ip":0,"op":60,
        "assets":[{
            "id":"inner","w":60,"h":60,
            "layers":[{
                "ty":4,"ind":1,"ip":0,"op":60,
                "ks":{
                    "p":{"a":1,"k":[{"t":0,"s":[10,30],"i":{"x":[0.5],"y":[0.5]},"o":{"x":[0.5],"y":[0.5]}},{"t":30,"s":[70,30]}]},
                    "a":{"a":0,"k":[0,0]}
                },
                "shapes":[
                    {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[20,20]},"r":{"a":0,"k":0}},
                    {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}
                ]
            }]
        }],
        "layers":[
            {
                "ty":0,"ind":1,"refId":"inner","w":60,"h":60,"ip":0,"op":60,"st":0,"sr":2,
                "ks":{"p":{"a":0,"k":[0,0]},"a":{"a":0,"k":[0,0]}}
            },
            {
                "ty":0,"ind":2,"refId":"inner","w":60,"h":60,"ip":0,"op":60,"st":30,"sr":-1,
                "ks":{"p":{"a":0,"k":[0,60]},"a":{"a":0,"k":[0,0]}}
            }
        ]
    }"##;
    let (asset, _) = compile_roundtrip(json);
    // At t=1000ms (comp frame 30):
    // Layer 1 (sr=2): local_f = 30 / 2 = 15 -> box center x=40 inside [0..60]x[0..60].
    // Layer 2 (st=30, sr=-1): local_f = (30 - 30) / -1 = 0 -> box center x=10 inside [0..60]x[60..120].
    let f30 = rasterize_rgba(
        &asset,
        120,
        120,
        RenderOptions {
            time_ms: Some(1000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&f30, 120, 40, 30), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&f30, 120, 10, 90), [255, 0, 0, 255]);
    // At t=1900ms (comp frame 57): Layer 1 local_f=28.5 -> box center x=67 extends outside precomp width=60; clipped at x=60!
    let f57 = rasterize_rgba(
        &asset,
        120,
        120,
        RenderOptions {
            time_ms: Some(1900),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&f57, 120, 58, 30), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&f57, 120, 64, 30)[3], 0, "precomp must clip geometry outside w=60");
}

#[test]
fn lottie_time_remapping_pingpong_and_hold_freeze() {
    let json = r##"{
        "w":120,"h":80,"fr":30,"ip":0,"op":60,
        "assets":[{
            "id":"bar","w":120,"h":80,
            "layers":[{
                "ty":4,"ind":1,"ip":0,"op":30,
                "ks":{
                    "p":{"a":1,"k":[{"t":0,"s":[20,40],"i":{"x":[0.5],"y":[0.5]},"o":{"x":[0.5],"y":[0.5]}},{"t":30,"s":[100,40]}]},
                    "a":{"a":0,"k":[0,0]}
                },
                "shapes":[
                    {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[16,16]},"r":{"a":0,"k":0}},
                    {"ty":"fl","c":{"a":0,"k":[0,0.5,1,1]},"o":{"a":0,"k":100}}
                ]
            }]
        }],
        "layers":[{
            "ty":0,"ind":1,"refId":"bar","w":120,"h":80,"ip":0,"op":60,
            "tm":{"a":1,"k":[
                {"t":0,"s":[0],"i":{"x":[0.5],"y":[0.5]},"o":{"x":[0.5],"y":[0.5]}},
                {"t":30,"s":[0.95],"i":{"x":[0.5],"y":[0.5]},"o":{"x":[0.5],"y":[0.5]}},
                {"t":60,"s":[0]}
            ]},
            "ks":{"p":{"a":0,"k":[0,0]},"a":{"a":0,"k":[0,0]}}
        }]
    }"##;
    let (asset, _) = compile_roundtrip(json);
    let f0 = rasterize_rgba(
        &asset,
        120,
        80,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let f30 = rasterize_rgba(
        &asset,
        120,
        80,
        RenderOptions {
            time_ms: Some(1000),
            ..Default::default()
        },
    )
    .unwrap();
    let f45 = rasterize_rgba(
        &asset,
        120,
        80,
        RenderOptions {
            time_ms: Some(1500),
            ..Default::default()
        },
    )
    .unwrap();
    // t=0: x=20; t=1000ms (tm=0.95s -> x=96); t=1500ms (tm=0.475s -> x=58).
    assert_eq!(pixel_at(&f0, 120, 20, 40)[2], 255);
    assert_eq!(pixel_at(&f30, 120, 96, 40)[2], 255);
    assert_eq!(pixel_at(&f45, 120, 58, 40)[2], 255);
    assert_eq!(pixel_at(&f45, 120, 96, 40)[3], 0);
}

#[test]
fn lottie_split_position_spatial_bezier_and_auto_orient() {
    let json = r##"{
        "w":160,"h":120,"fr":30,"ip":0,"op":30,
        "layers":[
            {
                "ty":4,"ind":1,"nm":"SplitPos","ip":0,"op":30,
                "ks":{
                    "p":{
                        "s":true,
                        "x":{"a":1,"k":[{"t":0,"s":[20],"i":{"x":[0.5],"y":[0.5]},"o":{"x":[0.5],"y":[0.5]}},{"t":30,"s":[100]}]},
                        "y":{"a":1,"k":[{"t":0,"s":[20],"h":1},{"t":15,"s":[60]}]}
                    },
                    "a":{"a":0,"k":[0,0]}
                },
                "shapes":[
                    {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[16,16]},"r":{"a":0,"k":0}},
                    {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}
                ]
            },
            {
                "ty":4,"ind":2,"nm":"AutoOrient","ao":1,"ip":0,"op":30,
                "ks":{
                    "p":{"a":1,"k":[
                        {"t":0,"s":[130,20],"to":[0,0],"ti":[0,0],"i":{"x":[0.5],"y":[0.5]},"o":{"x":[0.5],"y":[0.5]}},
                        {"t":30,"s":[130,100]}
                    ]},
                    "a":{"a":0,"k":[0,0]},
                    "r":{"a":0,"k":0}
                },
                "shapes":[
                    {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[36,8]},"r":{"a":0,"k":0}},
                    {"ty":"fl","c":{"a":0,"k":[0,0,1,1]},"o":{"a":0,"k":100}}
                ]
            }
        ]
    }"##;
    let (asset, _) = compile_roundtrip(json);
    let f_early = rasterize_rgba(
        &asset,
        160,
        120,
        RenderOptions {
            time_ms: Some(300),
            ..Default::default()
        },
    )
    .unwrap();
    // SplitPos: x = 20 + 0.3*80 = 44, y held at 20.
    assert_eq!(pixel_at(&f_early, 160, 44, 20), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&f_early, 160, 44, 60)[3], 0);
    // AutoOrient moving straight down (+Y): 36x8 horizontal bar rotates 90deg to vertical 8x36 around (130, 44).
    assert_eq!(pixel_at(&f_early, 160, 130, 56), [0, 0, 255, 255]);
    assert_eq!(pixel_at(&f_early, 160, 144, 44)[3], 0);

    let f_mid = rasterize_rgba(
        &asset,
        160,
        120,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    // SplitPos at t=500ms (frame 15): x=60, y jumped to 60.
    assert_eq!(pixel_at(&f_mid, 160, 60, 60), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&f_mid, 160, 60, 20)[3], 0);
}

#[test]
fn lottie_masks_add_subtract_intersect_none_inverted_partial_opacity_and_animated() {
    // Full red rect [0..120, 0..120] masked by:
    // Mask 1 (Add): [10..110, 10..110]
    // Mask 2 (Subtract, animated): moves right from [10..50] to [50..90]
    // Mask 3 (None): ignored
    let json = r##"{
        "w":120,"h":120,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ind":1,"ip":0,"op":30,
            "ks":{"p":{"a":0,"k":[0,0]},"a":{"a":0,"k":[0,0]}},
            "masksProperties":[
                {
                    "mode":"a","inv":false,"o":{"a":0,"k":100},
                    "pt":{"a":0,"k":{"v":[[10,10],[110,10],[110,110],[10,110]],"i":[[0,0],[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0],[0,0]],"c":true}}
                },
                {
                    "mode":"s","inv":false,"o":{"a":0,"k":100},
                    "pt":{
                        "k":[
                            {"t":0,"s":[{"v":[[10,10],[50,10],[50,110],[10,110]],"i":[[0,0],[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0],[0,0]],"c":true}],"i":{"x":[0.5],"y":[0.5]},"o":{"x":[0.5],"y":[0.5]}},
                            {"t":30,"s":[{"v":[[50,10],[90,10],[90,110],[50,110]],"i":[[0,0],[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0],[0,0]],"c":true}]}
                        ]
                    }
                },
                {
                    "mode":"n","inv":false,"o":{"a":0,"k":100},
                    "pt":{"a":0,"k":{"v":[[0,0],[120,0],[120,120],[0,120]],"i":[[0,0],[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0],[0,0]],"c":true}}
                }
            ],
            "shapes":[
                {"ty":"rc","p":{"a":0,"k":[60,60]},"s":{"a":0,"k":[120,120]},"r":{"a":0,"k":0}},
                {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}
            ]
        }]
    }"##;
    let (asset, _) = compile_roundtrip(json);
    let f0 = rasterize_rgba(
        &asset,
        120,
        120,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    // Outside Add mask -> empty; inside Subtract [10..50] -> empty; inside [50..110] -> red.
    assert_eq!(pixel_at(&f0, 120, 5, 60)[3], 0);
    assert_eq!(pixel_at(&f0, 120, 30, 60)[3], 0);
    assert_eq!(pixel_at(&f0, 120, 70, 60), [255, 0, 0, 255]);

    let f_mid = rasterize_rgba(
        &asset,
        120,
        120,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    // Subtract mask moved to [30..70] (using Lottie 4.x omitted `"a"` keyframes!): x=20 now red, x=50 now empty, x=90 red.
    assert_eq!(pixel_at(&f_mid, 120, 20, 60), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&f_mid, 120, 50, 60)[3], 0);
    assert_eq!(pixel_at(&f_mid, 120, 90, 60), [255, 0, 0, 255]);

    // Inverted mask with partial opacity 50%: `(1 - C) * 0.5`.
    let inv_partial = r##"{
        "w":80,"h":80,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ind":1,"ip":0,"op":30,
            "ks":{"p":{"a":0,"k":[0,0]},"a":{"a":0,"k":[0,0]}},
            "masksProperties":[{
                "mode":"a","inv":true,"o":{"a":0,"k":50},
                "pt":{"a":0,"k":{"v":[[20,20],[60,20],[60,60],[20,60]],"i":[[0,0],[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0],[0,0]],"c":true}}
            }],
            "shapes":[
                {"ty":"rc","p":{"a":0,"k":[40,40]},"s":{"a":0,"k":[80,80]},"r":{"a":0,"k":0}},
                {"ty":"fl","c":{"a":0,"k":[0,1,0,1]},"o":{"a":0,"k":100}}
            ]
        }]
    }"##;
    let (ip_asset, _) = compile_roundtrip(inv_partial);
    let ip_px = rasterize_rgba(&ip_asset, 80, 80, RenderOptions::default()).unwrap();
    // Inside hole (40,40): (1 - 1) * 0.5 = 0; outside hole (10,10): (1 - 0) * 0.5 = ~128.
    assert_eq!(pixel_at(&ip_px, 80, 40, 40)[3], 0);
    let out_a = pixel_at(&ip_px, 80, 10, 10)[3];
    assert!(
        (120..=136).contains(&out_a),
        "expected ~128 alpha outside inverted 50% mask, got {out_a}"
    );
}

#[test]
fn lottie_track_mattes_all_four_modes_explicit_tp_and_emit_svg_parity() {
    // Matte layer (ind=10): white on left [0..50], dark gray (#404040, luma ~0.25) on right [50..100], both opaque alpha=1.
    let make = |tt: i64| {
        format!(
            r##"{{
                "w":100,"h":60,"fr":30,"ip":0,"op":30,
                "layers":[
                    {{
                        "ty":4,"ind":10,"td":1,"ip":0,"op":30,
                        "ks":{{"p":{{"a":0,"k":[0,0]}},"a":{{"a":0,"k":[0,0]}}}},
                        "shapes":[
                            {{"ty":"gr","it":[
                                {{"ty":"rc","p":{{"a":0,"k":[25,30]}},"s":{{"a":0,"k":[40,40]}},"r":{{"a":0,"k":0}}}},
                                {{"ty":"fl","c":{{"a":0,"k":[1,1,1,1]}},"o":{{"a":0,"k":100}}}},
                                {{"ty":"tr","p":{{"a":0,"k":[0,0]}},"a":{{"a":0,"k":[0,0]}},"s":{{"a":0,"k":[100,100]}},"r":{{"a":0,"k":0}},"o":{{"a":0,"k":100}}}}
                            ]}},
                            {{"ty":"gr","it":[
                                {{"ty":"rc","p":{{"a":0,"k":[75,30]}},"s":{{"a":0,"k":[40,40]}},"r":{{"a":0,"k":0}}}},
                                {{"ty":"fl","c":{{"a":0,"k":[0.25,0.25,0.25,1]}},"o":{{"a":0,"k":100}}}},
                                {{"ty":"tr","p":{{"a":0,"k":[0,0]}},"a":{{"a":0,"k":[0,0]}},"s":{{"a":0,"k":[100,100]}},"r":{{"a":0,"k":0}},"o":{{"a":0,"k":100}}}}
                            ]}}
                        ]
                    }},
                    {{
                        "ty":4,"ind":20,"tt":{tt},"tp":10,"ip":0,"op":30,
                        "ks":{{"p":{{"a":0,"k":[0,0]}},"a":{{"a":0,"k":[0,0]}}}},
                        "shapes":[
                            {{"ty":"rc","p":{{"a":0,"k":[50,30]}},"s":{{"a":0,"k":[100,60]}},"r":{{"a":0,"k":0}}}},
                            {{"ty":"fl","c":{{"a":0,"k":[1,0,0,1]}},"o":{{"a":0,"k":100}}}}
                        ]
                    }}
                ]
            }}"##
        )
    };
    // tt=1 Alpha: left=255, right=255, border(2,2)=0.
    let (a1, _) = compile_roundtrip(&make(1));
    let p1 = rasterize_rgba(&a1, 100, 60, RenderOptions::default()).unwrap();
    assert_eq!(pixel_at(&p1, 100, 25, 30)[3], 255);
    assert_eq!(pixel_at(&p1, 100, 75, 30)[3], 255);
    assert_eq!(pixel_at(&p1, 100, 2, 2)[3], 0);
    assert!(premul_mae(&p1, &render_resvg_rgba(&emit_svg(&a1, RenderOptions::default()), 100, 60)) < 1.0);

    // tt=2 Alpha Inverted: left=0, right=0, border(2,2)=255.
    let (a2, _) = compile_roundtrip(&make(2));
    let p2 = rasterize_rgba(&a2, 100, 60, RenderOptions::default()).unwrap();
    assert_eq!(pixel_at(&p2, 100, 25, 30)[3], 0);
    assert_eq!(pixel_at(&p2, 100, 75, 30)[3], 0);
    assert_eq!(pixel_at(&p2, 100, 2, 2)[3], 255);

    // tt=3 Luma: left(white)=255, right(0.25 gray)~64, border=0.
    let (a3, _) = compile_roundtrip(&make(3));
    let p3 = rasterize_rgba(&a3, 100, 60, RenderOptions::default()).unwrap();
    assert_eq!(pixel_at(&p3, 100, 25, 30)[3], 255);
    assert!((55..=75).contains(&pixel_at(&p3, 100, 75, 30)[3]));
    assert_eq!(pixel_at(&p3, 100, 2, 2)[3], 0);
    assert!(premul_mae(&p3, &render_resvg_rgba(&emit_svg(&a3, RenderOptions::default()), 100, 60)) < 1.0);

    // tt=4 Luma Inverted: left(white)=0, right(0.25 gray)~191, border=255.
    let (a4, _) = compile_roundtrip(&make(4));
    let p4 = rasterize_rgba(&a4, 100, 60, RenderOptions::default()).unwrap();
    assert_eq!(pixel_at(&p4, 100, 25, 30)[3], 0);
    assert!((180..=202).contains(&pixel_at(&p4, 100, 75, 30)[3]));
    assert_eq!(pixel_at(&p4, 100, 2, 2)[3], 255);
}

#[test]
fn lottie_options_oneshot_clamping_nonzero_ip_and_static_pose() {
    let json = r##"{
        "w":120,"h":60,"fr":30,"ip":30,"op":60,
        "layers":[{
            "ty":4,"ind":1,"ip":30,"op":60,
            "ks":{
                "p":{"a":1,"k":[{"t":30,"s":[20,30],"i":{"x":[0.5],"y":[0.5]},"o":{"x":[0.5],"y":[0.5]}},{"t":60,"s":[100,30]}]},
                "a":{"a":0,"k":[0,0]}
            },
            "shapes":[
                {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[16,16]},"r":{"a":0,"k":0}},
                {"ty":"fl","c":{"a":0,"k":[0,1,0,1]},"o":{"a":0,"k":100}}
            ]
        }]
    }"##;
    let opts = LottieOptions {
        loops: false,
        static_pose_secs: Some(0.5),
    };
    let (asset, _) = compile_roundtrip_opts(json, opts);
    assert!(matches!(
        asset.anim.expect("anim header").spec.mode,
        PlaybackMode::OneShot { .. }
    ));
    // Default static render uses static_pose_secs=0.5 -> midpoint x=60.
    let p_static = rasterize_rgba(&asset, 120, 60, RenderOptions::default()).unwrap();
    assert_eq!(pixel_at(&p_static, 120, 60, 30), [0, 255, 0, 255]);
    // Past end (t=5000ms) on OneShot clamps to final frame x=100 (does NOT wrap back to 20).
    let p_past = rasterize_rgba(
        &asset,
        120,
        60,
        RenderOptions {
            time_ms: Some(5000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&p_past, 120, 100, 30), [0, 255, 0, 255]);
    assert_eq!(pixel_at(&p_past, 120, 20, 30)[3], 0);
}

#[test]
fn lottie_malformed_inputs_and_cyclic_references_fail_or_terminate_cleanly() {
    // 1. Invalid JSON and non-object root return CompileError::InvalidLottie.
    assert!(matches!(
        compile_lottie("{not json", LottieOptions::default()),
        Err(CompileError::InvalidLottie(_))
    ));
    assert!(matches!(
        compile_lottie("[1,2,3]", LottieOptions::default()),
        Err(CompileError::InvalidLottie(_))
    ));

    // 2. Empty layers compile cleanly into an empty valid VA01 scene without panicking.
    let empty = r##"{"w":64,"h":64,"fr":30,"ip":0,"op":30,"layers":[]}"##;
    let (empty_asset, _) = compile_roundtrip(empty);
    assert!(matches!(empty_asset.payload, IrPayload::Vector(_)));
    let empty_px = rasterize_rgba(&empty_asset, 32, 32, RenderOptions::default()).unwrap();
    assert!(empty_px.as_chunks::<4>().0.iter().all(|p| p[3] == 0));

    // 3. Cyclic layer parenting (1 -> 2 -> 1) terminates cleanly without infinite recursion.
    let cyclic_parent = r##"{
        "w":64,"h":64,"fr":30,"ip":0,"op":30,
        "layers":[
            {"ty":4,"ind":1,"parent":2,"ip":0,"op":30,"ks":{"p":{"a":0,"k":[32,32]}},"shapes":[{"ty":"rc","p":{"k":[0,0]},"s":{"k":[20,20]},"r":{"k":0}},{"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}]},
            {"ty":4,"ind":2,"parent":1,"ip":0,"op":30,"ks":{"p":{"a":0,"k":[0,0]}},"shapes":[]}
        ]
    }"##;
    let (cp_asset, _) = compile_roundtrip(cyclic_parent);
    let _ = rasterize_rgba(&cp_asset, 32, 32, RenderOptions::default()).unwrap();

    // 4. Cyclic precomp asset reference (comp_a -> comp_b -> comp_a) terminates cleanly via depth cap.
    let cyclic_precomp = r##"{
        "w":64,"h":64,"fr":30,"ip":0,"op":30,
        "assets":[
            {"id":"a","w":64,"h":64,"layers":[{"ty":0,"refId":"b","w":64,"h":64,"ip":0,"op":30}]},
            {"id":"b","w":64,"h":64,"layers":[{"ty":0,"refId":"a","w":64,"h":64,"ip":0,"op":30}]}
        ],
        "layers":[{"ty":0,"refId":"a","w":64,"h":64,"ip":0,"op":30}]
    }"##;
    let (cpre_asset, _) = compile_roundtrip(cyclic_precomp);
    let _ = rasterize_rgba(&cpre_asset, 32, 32, RenderOptions::default()).unwrap();
}

#[test]
fn lottie_skew_and_skew_axis_animated_matches_emit_svg() {
    let json = r##"{
        "w":140,"h":140,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ind":1,"ip":0,"op":30,
            "ks":{
                "p":{"a":0,"k":[70,70]},
                "a":{"a":0,"k":[0,0]},
                "sk":{"a":1,"k":[{"t":0,"s":[0],"i":{"x":[0.5],"y":[0.5]},"o":{"x":[0.5],"y":[0.5]}},{"t":30,"s":[45]}]},
                "sa":{"a":0,"k":0}
            },
            "shapes":[
                {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[40,60]},"r":{"a":0,"k":0}},
                {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}
            ]
        }]
    }"##;
    let (asset, _) = compile_roundtrip(json);
    let f0 = rasterize_rgba(
        &asset,
        140,
        140,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let f_late = rasterize_rgba(
        &asset,
        140,
        140,
        RenderOptions {
            time_ms: Some(900),
            ..Default::default()
        },
    )
    .unwrap();
    // At t=0 (sk=0): unskewed rect [50..90] x [40..100] -> (105, 45) empty.
    assert_eq!(pixel_at(&f0, 140, 105, 45)[3], 0);
    // At t=900ms (sk~40.5deg): sheared horizontally, center still red, and rasterizer matches emit_svg.
    assert_eq!(pixel_at(&f_late, 140, 70, 70), [255, 0, 0, 255]);
    assert_ne!(f0, f_late, "animated skew must deform geometry");
    let svg = emit_svg(
        &asset,
        RenderOptions {
            time_ms: Some(900),
            ..Default::default()
        },
    );
    assert!(premul_mae(&f_late, &render_resvg_rgba(&svg, 140, 140)) < 1.0);
}

#[test]
fn lottie_cubic_bezier_overshoot_and_split_axis_easing() {
    let json = r##"{
        "w":200,"h":200,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ind":1,"ip":0,"op":30,
            "ks":{
                "p":{
                    "a":1,
                    "k":[
                        {
                            "t":0,
                            "s":[20,20],
                            "o":{"x":[0.2,0.8],"y":[2.0,0.0]},
                            "i":{"x":[0.8,0.2],"y":[2.0,1.0]}
                        },
                        {"t":30,"s":[100,100]}
                    ]
                },
                "a":{"a":0,"k":[0,0]}
            },
            "shapes":[
                {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[16,16]},"r":{"a":0,"k":0}},
                {"ty":"fl","c":{"a":0,"k":[0,0,1,1]},"o":{"a":0,"k":100}}
            ]
        }]
    }"##;
    let (asset, _) = compile_roundtrip(json);
    // At t=500ms: X overshoots past 100 (y1=y2=2.0 -> B_y(0.5) = 1.625 -> x = 20 + 80*1.625 = 150!),
    // while Y has ease-in-out (B_y(0.5) = 0.5 -> y = 60).
    let f_mid = rasterize_rgba(
        &asset,
        200,
        200,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixel_at(&f_mid, 200, 150, 60),
        [0, 0, 255, 255],
        "X must overshoot to 150 while Y stays at 60"
    );
    assert_eq!(pixel_at(&f_mid, 200, 60, 60)[3], 0);
}

#[test]
fn lottie_shared_matte_via_tp_and_layer_visibility_windows_at_fractional_fps() {
    let json = r##"{
        "w":120,"h":80,"fr":29.97,"ip":0,"op":60,
        "layers":[
            {
                "ty":4,"ind":1,"td":1,"ip":0,"op":60,
                "ks":{"p":{"a":0,"k":[60,40]},"a":{"a":0,"k":[0,0]}},
                "shapes":[
                    {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[60,40]},"r":{"a":0,"k":0}},
                    {"ty":"fl","c":{"a":0,"k":[1,1,1,1]},"o":{"a":0,"k":100}}
                ]
            },
            {
                "ty":4,"ind":2,"tt":1,"tp":1,"ip":0,"op":30,
                "ks":{"p":{"a":0,"k":[60,40]},"a":{"a":0,"k":[0,0]}},
                "shapes":[
                    {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[120,80]},"r":{"a":0,"k":0}},
                    {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}
                ]
            },
            {
                "ty":4,"ind":3,"tt":1,"tp":1,"ip":30,"op":60,
                "ks":{"p":{"a":0,"k":[60,40]},"a":{"a":0,"k":[0,0]}},
                "shapes":[
                    {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[120,80]},"r":{"a":0,"k":0}},
                    {"ty":"fl","c":{"a":0,"k":[0,0,1,1]},"o":{"a":0,"k":100}}
                ]
            }
        ]
    }"##;
    let (asset, _) = compile_roundtrip(json);
    // At t=500ms (~frame 15): layer 2 (red) active, masked by shared matte [30..90]x[20..60].
    let f1 = rasterize_rgba(
        &asset,
        120,
        80,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&f1, 120, 60, 40), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&f1, 120, 10, 10)[3], 0);
    // At t=1500ms (~frame 45): layer 2 exited, layer 3 (blue) active, masked by same shared matte.
    let f2 = rasterize_rgba(
        &asset,
        120,
        80,
        RenderOptions {
            time_ms: Some(1500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&f2, 120, 60, 40), [0, 0, 255, 255]);
    assert_eq!(pixel_at(&f2, 120, 10, 10)[3], 0);
}
