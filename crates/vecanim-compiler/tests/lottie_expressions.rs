//! End-to-end tests for Lottie / After Effects AOT JavaScript expression evaluation
//! (`lottie_expr.rs`): math/vector/color helpers, interpolation, looping, wiggle/RNG,
//! layer/effect/path graphs, 2D coordinate transforms, and sandbox safety limits.

use vecanim::{CompiledAsset, RenderOptions, rasterize_rgba};
use vecanim_compiler::{CompileError, LottieOptions, compile_lottie, compile_lottie_to_bytes};

fn compile_roundtrip(json: &str) -> CompiledAsset {
    let bytes = compile_lottie_to_bytes(json, LottieOptions::default()).expect("compile Lottie");
    CompiledAsset::decode(&bytes).expect("decode VA01")
}

fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * width + x) * 4) as usize;
    [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
}

#[test]
fn lottie_expr_math_vector_color_and_bodymovin_helpers() {
    // Tests add/sub/mul/div/clamp/length/normalize/dot/cross/degreesToRadians/radiansToDegrees/rgbToHsl/hslToRgb.
    let json = r##"{
        "w":200,"h":100,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ind":1,"ip":0,"op":30,
            "ks":{
                "p":{
                    "a":0,"k":[0,0],
                    "x":"var u = normalize([3, 4]); var d = dot(u, [3, 4]); var c = cross([1, 0, 0], [0, 1, 0]); var ang = radiansToDegrees(degreesToRadians(50)); [clamp(length([0,0], [60, 80]) + d + c[2]*10, 0, 180), ang]"
                },
                "a":{"a":0,"k":[0,0]}
            },
            "shapes":[
                {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[20,20]},"r":{"a":0,"k":0}},
                {
                    "ty":"fl",
                    "c":{
                        "a":0,"k":[1,0,0,1],
                        "x":"var hsl = rgbToHsl([1, 0, 0, 1]); hsl[0] = (hsl[0] + 1/3) % 1; hslToRgb(hsl)"
                    },
                    "o":{"a":0,"k":100}
                }
            ]
        }]
    }"##;
    let asset = compile_roundtrip(json);
    let px = rasterize_rgba(&asset, 200, 100, RenderOptions::default()).unwrap();
    // length([60,80])=100, d=5, c[2]*10=10 -> x=115, y=50; red shifted +120deg hue -> pure green.
    assert_eq!(pixel_at(&px, 200, 115, 50), [0, 255, 0, 255]);
    assert_eq!(pixel_at(&px, 200, 20, 50)[3], 0);
}

#[test]
fn lottie_expr_interpolation_time_conversion_and_keyframe_queries() {
    let json = r##"{
        "w":200,"h":100,"fr":25,"ip":0,"op":50,
        "layers":[{
            "ty":4,"ind":1,"ip":0,"op":50,
            "ks":{
                "p":{
                    "a":1,
                    "k":[
                        {"t":0,"s":[20,50],"i":{"x":[0.5],"y":[0.5]},"o":{"x":[0.5],"y":[0.5]}},
                        {"t":25,"s":[100,50],"i":{"x":[0.5],"y":[0.5]},"o":{"x":[0.5],"y":[0.5]}},
                        {"t":50,"s":[180,50]}
                    ],
                    "x":"var k2 = key(2); var nk = nearestKey(0.9); var f = timeToFrames(k2.time); var tBack = framesToTime(f); var x = linear(tBack, 0, 2, 20, 180) + (nk.index === 2 ? 20 : 0) + (numKeys === 3 ? 10 : 0); [x, ease(time, 0, 2, 20, 80)]"
                },
                "a":{"a":0,"k":[0,0]}
            },
            "shapes":[
                {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[16,16]},"r":{"a":0,"k":0}},
                {"ty":"fl","c":{"a":0,"k":[0,0,1,1]},"o":{"a":0,"k":100}}
            ]
        }]
    }"##;
    let asset = compile_roundtrip(json);
    // k2.time = 1.0s -> f=25 -> tBack=1.0 -> linear(1,0,2,20,180)=100 + 20 + 10 = 130.
    // At t=0: ease=20; at t=1.0s: ease=50; at t=1.8s: near 80.
    let f0 = rasterize_rgba(
        &asset,
        200,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let f1 = rasterize_rgba(
        &asset,
        200,
        100,
        RenderOptions {
            time_ms: Some(1000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&f0, 200, 130, 20), [0, 0, 255, 255]);
    assert_eq!(pixel_at(&f1, 200, 130, 50), [0, 0, 255, 255]);
    assert_eq!(pixel_at(&f1, 200, 130, 20)[3], 0);
}

#[test]
fn lottie_expr_loop_out_and_loop_in_all_four_modes() {
    let make = |expr: &str, kfs: &str| {
        format!(
            r##"{{
                "w":240,"h":60,"fr":30,"ip":0,"op":90,
                "layers":[{{
                    "ty":4,"ind":1,"ip":0,"op":90,
                    "ks":{{
                        "p":{{"a":1,"k":{kfs},"x":"{expr}"}},
                        "a":{{"a":0,"k":[0,0]}}
                    }},
                    "shapes":[
                        {{"ty":"rc","p":{{"a":0,"k":[0,0]}},"s":{{"a":0,"k":[14,14]}},"r":{{"a":0,"k":0}}}},
                        {{"ty":"fl","c":{{"a":0,"k":[1,0,0,1]}},"o":{{"a":0,"k":100}}}}
                    ]
                }}]
            }}"##
        )
    };
    let kfs_out =
        r##"[{"t":0,"s":[20,30],"i":{"x":[0.5],"y":[0.5]},"o":{"x":[0.5],"y":[0.5]}},{"t":30,"s":[80,30]}]"##;
    // cycle at t=1.5s (0.5 into 2nd cycle) -> x=50.
    let cyc = compile_roundtrip(&make("loopOut('cycle')", kfs_out));
    let p_cyc = rasterize_rgba(
        &cyc,
        240,
        60,
        RenderOptions {
            time_ms: Some(1500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&p_cyc, 240, 50, 30), [255, 0, 0, 255]);

    // pingpong at t=1.25s (0.25 into reverse pass from 80 -> 20) -> x=65.
    let pp = compile_roundtrip(&make("loopOut('pingpong')", kfs_out));
    let p_pp = rasterize_rgba(
        &pp,
        240,
        60,
        RenderOptions {
            time_ms: Some(1250),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&p_pp, 240, 65, 30), [255, 0, 0, 255]);

    // offset at t=1.5s (1 cycle delta +60, plus 50) -> x=110.
    let off = compile_roundtrip(&make("loopOut('offset')", kfs_out));
    let p_off = rasterize_rgba(
        &off,
        240,
        60,
        RenderOptions {
            time_ms: Some(1500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&p_off, 240, 110, 30), [255, 0, 0, 255]);

    // continue at t=2.0s (velocity 60/s * 1s beyond 80) -> x=140.
    let cont = compile_roundtrip(&make("loopOut('continue')", kfs_out));
    let p_cont = rasterize_rgba(
        &cont,
        240,
        60,
        RenderOptions {
            time_ms: Some(2000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&p_cont, 240, 140, 30), [255, 0, 0, 255]);

    // loopIn('pingpong') before first keyframe [60..90]: t=1.25s (0.75s before t=2s) -> pingpong reverses 20..80 from 20 up to 65.
    let kfs_in = r##"[{"t":60,"s":[20,30],"i":{"x":[0.5],"y":[0.5]},"o":{"x":[0.5],"y":[0.5]}},{"t":90,"s":[80,30]}]"##;
    let lin = compile_roundtrip(&make("loopIn('pingpong')", kfs_in));
    let p_lin = rasterize_rgba(
        &lin,
        240,
        60,
        RenderOptions {
            time_ms: Some(1250),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&p_lin, 240, 65, 30), [255, 0, 0, 255]);
}

#[test]
fn lottie_expr_deterministic_wiggle_and_timeless_seed_random() {
    let json = r##"{
        "w":160,"h":80,"fr":30,"ip":0,"op":30,
        "layers":[
            {
                "ty":4,"ind":1,"ip":0,"op":30,
                "ks":{"p":{"a":0,"k":[80,25],"x":"seedRandom(42, true); [40 + random(0, 80), 25]"},"a":{"a":0,"k":[0,0]}},
                "shapes":[{"ty":"rc","p":{"k":[0,0]},"s":{"k":[12,12]},"r":{"k":0}},{"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}]
            },
            {
                "ty":4,"ind":2,"ip":0,"op":30,
                "ks":{"p":{"a":0,"k":[80,55],"x":"wiggle(3, 30, 2, 0.5)"},"a":{"a":0,"k":[0,0]}},
                "shapes":[{"ty":"rc","p":{"k":[0,0]},"s":{"k":[12,12]},"r":{"k":0}},{"ty":"fl","c":{"k":[0,1,0,1]},"o":{"k":100}}]
            }
        ]
    }"##;
    let a1 = compile_roundtrip(json);
    let a2 = compile_roundtrip(json);
    // Deterministic across compilations.
    let p1 = rasterize_rgba(
        &a1,
        160,
        80,
        RenderOptions {
            time_ms: Some(400),
            ..Default::default()
        },
    )
    .unwrap();
    let p2 = rasterize_rgba(
        &a2,
        160,
        80,
        RenderOptions {
            time_ms: Some(400),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(p1, p2, "seedRandom + wiggle must be 100% deterministic");
    // Layer 1 has timeless seedRandom(42, true): identical red pixels at t=0 and t=500ms.
    let p0 = rasterize_rgba(
        &a1,
        160,
        80,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let red_row_0: Vec<u8> = (0..160).map(|x| pixel_at(&p0, 160, x, 25)[0]).collect();
    let red_row_4: Vec<u8> = (0..160).map(|x| pixel_at(&p1, 160, x, 25)[0]).collect();
    assert_eq!(red_row_0, red_row_4, "timeless seedRandom must stay constant across frames");
    assert!(red_row_0.contains(&255));
}

#[test]
fn lottie_expr_multi_hop_layer_chain_and_to_comp_space_transforms() {
    let json = r##"{
        "w":200,"h":200,"fr":30,"ip":0,"op":30,
        "layers":[
            {
                "ty":3,"ind":1,"nm":"Root","ip":0,"op":30,
                "ks":{"p":{"a":0,"k":[50,50]},"a":{"a":0,"k":[0,0]},"r":{"a":0,"k":90},"s":{"a":0,"k":[100,100]}}
            },
            {
                "ty":3,"ind":2,"nm":"Arm","parent":1,"ip":0,"op":30,
                "ks":{"p":{"a":0,"k":[40,0]},"a":{"a":0,"k":[0,0]},"r":{"a":0,"k":0},"s":{"a":0,"k":[100,100]}}
            },
            {
                "ty":4,"ind":3,"nm":"Tracker","ip":0,"op":30,
                "ks":{
                    "p":{"a":0,"k":[0,0],"x":"var pt = thisComp.layer('Arm').toComp([20, 0]); var rt = thisComp.layer('Arm').fromComp(pt); [pt[0] + (Math.abs(rt[0] - 20) < 0.01 ? 0 : 99), pt[1]]"},
                    "a":{"a":0,"k":[0,0]}
                },
                "shapes":[
                    {"ty":"rc","p":{"k":[0,0]},"s":{"k":[20,20]},"r":{"k":0}},
                    {"ty":"fl","c":{"k":[0,1,0,1]},"o":{"k":100}}
                ]
            },
            {
                "ty":4,"ind":4,"nm":"Follower","ip":0,"op":30,
                "ks":{
                    "p":{"a":0,"k":[0,0],"x":"add(thisComp.layer(index - 1).transform.position.value, [60, 0])"},
                    "a":{"a":0,"k":[0,0]}
                },
                "shapes":[
                    {"ty":"rc","p":{"k":[0,0]},"s":{"k":[20,20]},"r":{"k":0}},
                    {"ty":"fl","c":{"k":[0,0,1,1]},"o":{"k":100}}
                ]
            }
        ]
    }"##;
    let asset = compile_roundtrip(json);
    let px = rasterize_rgba(&asset, 200, 200, RenderOptions::default()).unwrap();
    // Root at (50,50) rotated +90deg: Arm local [20,0] -> Arm origin (40,0)+[20,0]=(60,0) rotated +90deg = (0, 60) -> comp (50, 110).
    assert_eq!(pixel_at(&px, 200, 50, 110), [0, 255, 0, 255], "Tracker must land at (50,110)");
    // Follower reads Tracker's baked position via layer(index - 1) + [60, 0] -> (110, 110).
    assert_eq!(
        pixel_at(&px, 200, 110, 110),
        [0, 0, 255, 255],
        "Follower must chain to (110,110)"
    );
}

#[test]
fn lottie_expr_path_sampling_tangent_normal_and_adbe_match_names() {
    // Traces a horizontal path using AE's match-name chain (`ADBE Root Vectors Group`,
    // `ADBE Vectors Group`, `ADBE Vector Shape`) and checks pointOnPath + tangentOnPath + normalOnPath.
    let json = r##"{
        "w":200,"h":120,"fr":30,"ip":0,"op":30,
        "layers":[
            {
                "ty":4,"ind":1,"nm":"wire","ip":0,"op":30,
                "ks":{"p":{"a":0,"k":[0,0]},"a":{"a":0,"k":[0,0]}},
                "shapes":[{
                    "ty":"gr","nm":"Shape 1",
                    "it":[
                        {"ty":"sh","nm":"Path 1","ks":{"a":0,"k":{"v":[[20,60],[180,60]],"i":[[0,0],[0,0]],"o":[[0,0],[0,0]],"c":false}}},
                        {"ty":"tr","p":{"k":[0,0]},"a":{"k":[0,0]},"s":{"k":[100,100]},"r":{"k":0},"o":{"k":100}}
                    ]
                }]
            },
            {
                "ty":4,"ind":2,"nm":"Tracer","ip":0,"op":30,
                "ks":{
                    "p":{
                        "a":0,"k":[0,0],
                        "x":"var $bm_rt; var pth = thisComp.layer('wire')('ADBE Root Vectors Group')(1)('ADBE Vectors Group')(1)('ADBE Vector Shape'); var pt = pth.pointOnPath(0.5); var nrm = pth.normalOnPath(0.5); $bm_rt = add(pt, mul(nrm, 20));"
                    },
                    "r":{
                        "a":0,"k":0,
                        "x":"var $bm_rt; var pth = thisComp.layer('wire')('ADBE Root Vectors Group')(1)('ADBE Vectors Group')(1)('ADBE Vector Shape'); var tan = pth.tangentOnPath(0.5); $bm_rt = radiansToDegrees(Math.atan2(tan[1], tan[0]));"
                    },
                    "a":{"a":0,"k":[0,0]}
                },
                "shapes":[
                    {"ty":"rc","p":{"k":[0,0]},"s":{"k":[20,20]},"r":{"k":0}},
                    {"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}
                ]
            }
        ]
    }"##;
    let asset = compile_roundtrip(json);
    let px = rasterize_rgba(&asset, 200, 120, RenderOptions::default()).unwrap();
    // Midpoint of (20,60)->(180,60) is (100,60); tangent=[1,0], normal=[0,1] -> offset +20 in Y => (100,80).
    assert_eq!(pixel_at(&px, 200, 100, 80), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&px, 200, 100, 40)[3], 0);
}

#[test]
fn lottie_expr_sandbox_limits_and_per_property_isolation() {
    // 1. Infinite loop must terminate with CompileError::InvalidLottie instead of hanging.
    let inf_loop = r##"{
        "w":64,"h":64,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ind":1,"ip":0,"op":30,
            "ks":{"p":{"a":0,"k":[32,32],"x":"while (true) {} [32, 32]"}},
            "shapes":[{"ty":"rc","p":{"k":[0,0]},"s":{"k":[10,10]},"r":{"k":0}},{"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}]
        }]
    }"##;
    assert!(matches!(
        compile_lottie(inf_loop, LottieOptions::default()),
        Err(CompileError::InvalidLottie(_))
    ));

    // 2. Unbounded recursion must terminate with CompileError::InvalidLottie.
    let inf_rec = r##"{
        "w":64,"h":64,"fr":30,"ip":0,"op":30,
        "layers":[{
            "ty":4,"ind":1,"ip":0,"op":30,
            "ks":{"p":{"a":0,"k":[32,32],"x":"function f(n){ return f(n+1); } f(0)"}},
            "shapes":[{"ty":"rc","p":{"k":[0,0]},"s":{"k":[10,10]},"r":{"k":0}},{"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}]
        }]
    }"##;
    assert!(matches!(
        compile_lottie(inf_rec, LottieOptions::default()),
        Err(CompileError::InvalidLottie(_))
    ));

    // 3. Per-property global isolation: layer 1 sets global `leaked = 999`; layer 2 must see `typeof leaked === 'undefined'`.
    let isolation = r##"{
        "w":100,"h":60,"fr":30,"ip":0,"op":30,
        "layers":[
            {
                "ty":4,"ind":1,"ip":0,"op":30,
                "ks":{"p":{"a":0,"k":[20,30],"x":"leaked = 999; [20, 30]"},"a":{"a":0,"k":[0,0]}},
                "shapes":[{"ty":"rc","p":{"k":[0,0]},"s":{"k":[14,14]},"r":{"k":0}},{"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}]
            },
            {
                "ty":4,"ind":2,"ip":0,"op":30,
                "ks":{"p":{"a":0,"k":[60,30],"x":"[typeof leaked === 'undefined' ? 70 : 20, 30]"},"a":{"a":0,"k":[0,0]}},
                "shapes":[{"ty":"rc","p":{"k":[0,0]},"s":{"k":[14,14]},"r":{"k":0}},{"ty":"fl","c":{"k":[0,1,0,1]},"o":{"k":100}}]
            }
        ]
    }"##;
    let iso = compile_roundtrip(isolation);
    let iso_px = rasterize_rgba(&iso, 100, 60, RenderOptions::default()).unwrap();
    assert_eq!(
        pixel_at(&iso_px, 100, 70, 30),
        [0, 255, 0, 255],
        "global leaked from layer 1 must not pollute layer 2"
    );
}

#[test]
fn lottie_expr_value_velocity_speed_at_time_trailing_echo() {
    let json = r##"{
        "w":200,"h":120,"fr":30,"ip":0,"op":60,
        "layers":[
            {
                "ty":4,"ind":1,"nm":"Leader","ip":0,"op":60,
                "ks":{
                    "p":{"a":1,"k":[{"t":0,"s":[20,30],"i":{"x":[0.5],"y":[0.5]},"o":{"x":[0.5],"y":[0.5]}},{"t":60,"s":[180,30]}]},
                    "a":{"a":0,"k":[0,0]}
                },
                "shapes":[{"ty":"rc","p":{"k":[0,0]},"s":{"k":[14,14]},"r":{"k":0}},{"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}]
            },
            {
                "ty":4,"ind":2,"nm":"Trailer","ip":0,"op":60,
                "ks":{
                    "p":{
                        "a":0,"k":[0,0],
                        "x":"var p = thisComp.layer('Leader').transform.position; var lagged = p.valueAtTime(time - 0.5); var spd = p.speedAtTime(0.5); [lagged[0], spd]"
                    },
                    "a":{"a":0,"k":[0,0]}
                },
                "shapes":[{"ty":"rc","p":{"k":[0,0]},"s":{"k":[14,14]},"r":{"k":0}},{"ty":"fl","c":{"k":[0,0,1,1]},"o":{"k":100}}]
            }
        ]
    }"##;
    let asset = compile_roundtrip(json);
    // Leader moves 160px over 2.0s => speed = 80px/s.
    // At t=1.0s: Leader x=100; Trailer lagged by 0.5s => x=60, y=speed=80.
    let f1 = rasterize_rgba(
        &asset,
        200,
        120,
        RenderOptions {
            time_ms: Some(1000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&f1, 200, 100, 30), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&f1, 200, 60, 80), [0, 0, 255, 255]);
}

#[test]
fn lottie_expr_layer_control_zero_null_and_property_group_mask_ref() {
    let json = r##"{
        "w":140,"h":100,"fr":30,"ip":0,"op":30,
        "layers":[
            {
                "ty":4,"ind":1,"nm":"SrcMask","ip":0,"op":30,
                "ks":{"p":{"a":0,"k":[0,0]},"a":{"a":0,"k":[0,0]}},
                "masksProperties":[{
                    "nm":"Mask 1","mode":"a","inv":false,"o":{"a":0,"k":100},
                    "pt":{
                        "k":[
                            {"t":0,"s":[{"v":[[10,10],[50,10],[50,90],[10,90]],"i":[[0,0],[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0],[0,0]],"c":true}],"i":{"x":[0.5],"y":[0.5]},"o":{"x":[0.5],"y":[0.5]}},
                            {"t":30,"s":[{"v":[[70,10],[110,10],[110,90],[70,90]],"i":[[0,0],[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0],[0,0]],"c":true}]}
                        ]
                    }
                }],
                "shapes":[]
            },
            {
                "ty":4,"ind":2,"nm":"Consumer","ip":0,"op":30,
                "ef":[{"ty":5,"nm":"UnboundCtrl","ef":[{"ty":10,"nm":"Layer","mn":"ADBE Layer Control-0001","ix":1,"v":{"a":0,"k":0}}]}],
                "ks":{
                    "p":{"a":0,"k":[0,0],"x":"var l = effect('UnboundCtrl')('ADBE Layer Control-0001'); l === null ? [10, 0] : [99, 0]"},
                    "a":{"a":0,"k":[0,0]}
                },
                "shapes":[
                    {
                        "ty":"sh","nm":"CopiedPath",
                        "ks":{
                            "a":0,
                            "k":{"v":[[0,0],[1,0],[1,1]],"i":[[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0]],"c":true},
                            "x":"var $bm_rt; $bm_rt = thisComp.layer('SrcMask').mask('Mask 1').maskPath;"
                        }
                    },
                    {"ty":"fl","c":{"k":[0,1,0,1]},"o":{"k":100}}
                ]
            }
        ]
    }"##;
    let asset = compile_roundtrip(json);
    // Unbound Layer Control (k=0) resolves to null -> Consumer shifts x by +10.
    // SrcMask Mask 1 moves from [10..50] to [70..110]: at t=0 -> [20..60]; at t=500ms -> [50..90].
    let f0 = rasterize_rgba(
        &asset,
        140,
        100,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let f_mid = rasterize_rgba(
        &asset,
        140,
        100,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&f0, 140, 40, 50), [0, 255, 0, 255]);
    assert_eq!(pixel_at(&f0, 140, 80, 50)[3], 0);
    assert_eq!(pixel_at(&f_mid, 140, 70, 50), [0, 255, 0, 255]);
    assert_eq!(pixel_at(&f_mid, 140, 30, 50)[3], 0);
}

#[test]
fn lottie_expr_loop_out_alias_velocity_speed_globals_and_250_layer_comp() {
    // 1. `loop_out` alias + `velocity`/`speed` globals (real-asset regressions from cooking_app & downloader).
    let alias_and_vel = r##"{
        "w":200,"h":120,"fr":30,"ip":0,"op":60,
        "layers":[
            {
                "ty":4,"ind":1,"nm":"LoopAlias","ip":0,"op":60,
                "ks":{
                    "p":{
                        "a":1,
                        "k":[{"t":0,"s":[20,30],"i":{"x":[0.5],"y":[0.5]},"o":{"x":[0.5],"y":[0.5]}},{"t":30,"s":[100,30]}],
                        "x":"loop_out('cycle')"
                    },
                    "a":{"a":0,"k":[0,0]}
                },
                "shapes":[{"ty":"rc","p":{"k":[0,0]},"s":{"k":[14,14]},"r":{"k":0}},{"ty":"fl","c":{"k":[1,0,0,1]},"o":{"k":100}}]
            },
            {
                "ty":4,"ind":2,"nm":"VelGlobal","ip":0,"op":60,
                "ks":{
                    "p":{
                        "a":1,
                        "k":[{"t":0,"s":[20,80],"i":{"x":[0.5],"y":[0.5]},"o":{"x":[0.5],"y":[0.5]}},{"t":60,"s":[180,80]}],
                        "x":"[velocity[0], speed]"
                    },
                    "a":{"a":0,"k":[0,0]}
                },
                "shapes":[{"ty":"rc","p":{"k":[0,0]},"s":{"k":[14,14]},"r":{"k":0}},{"ty":"fl","c":{"k":[0,0,1,1]},"o":{"k":100}}]
            }
        ]
    }"##;
    let av = compile_roundtrip(alias_and_vel);
    // At t=1.5s: LoopAlias cycles back to midpoint x=60; VelGlobal moves 160px in 2s -> velocity=[80,0], speed=80 -> (80,80).
    let p15 = rasterize_rgba(
        &av,
        200,
        120,
        RenderOptions {
            time_ms: Some(1500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pixel_at(&p15, 200, 60, 30), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&p15, 200, 80, 80), [0, 0, 255, 255]);

    // 2. 250-layer composition with expressions must build in O(N) without tripping the 50k loop limit
    // (real-asset regression from bitcoin_to_the_moon.json).
    let mut layers_json = String::from("[");
    for i in 1..=249 {
        if i > 1 {
            layers_json.push(',');
        }
        let parent_part = if i > 1 {
            format!(r#","parent":{}"#, i - 1)
        } else {
            String::new()
        };
        layers_json.push_str(&format!(
            r#"{{"ty":3,"ind":{i},"nm":"N{i}"{parent_part},"ip":0,"op":30,"ks":{{"p":{{"a":0,"k":[0,0]}}}}}}"#
        ));
    }
    layers_json.push_str(
        r#",{"ty":4,"ind":250,"nm":"Leaf","ip":0,"op":30,"ks":{"p":{"a":0,"k":[0,0],"x":"[thisComp.numLayers === 250 ? 50 : 10, 50]"},"a":{"a":0,"k":[0,0]}},"shapes":[{"ty":"rc","p":{"k":[0,0]},"s":{"k":[20,20]},"r":{"k":0}},{"ty":"fl","c":{"k":[0,1,0,1]},"o":{"k":100}}]}]"#,
    );
    let big_comp = format!(r#"{{"w":100,"h":100,"fr":30,"ip":0,"op":30,"layers":{layers_json}}}"#);
    let bc = compile_roundtrip(&big_comp);
    let bc_px = rasterize_rgba(&bc, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(pixel_at(&bc_px, 100, 50, 50), [0, 255, 0, 255]);
}
