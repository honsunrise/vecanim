//! End-to-end integration tests for unified `VA01` rigged 2D puppets (`IrPayload::Rigged`, tag 2):
//! - Route A: Layered SVG + Rig JSON -> `.va` -> WarpGrid + Physics + `vecanim` rendering
//! - Route B: Inochi2D `.inp` (PNG & TGA) -> `.va` -> ArtMesh + Masks + BlendModes + Physics

use serde_json::json;
use vecanim::{CompiledAsset, Rgb, Rgb565Surface, Rgba8888Surface, unpremultiply_rgba_slice};
use vecanim_compiler::{
    RigCompileOptions, compile_inochi2d_inp, compile_inochi2d_inp_to_bytes, compile_vector_rig,
    compile_vector_rig_to_bytes, encode_rgba_png, pack_inochi2d_inp,
};
use vecanim_ir::{IrPayload, IrTextureFormat, VA01_MAGIC, VA01_VERSION};
use vecanim_mesh::{RigRenderOptions, RigRenderScratch, TextureFilter, render_rig_asset};
use vecanim_rig::{EvaluatedRig, RigRuntime};

fn make_png_rgba(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
    let mut buf = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            buf.extend_from_slice(&f(x, y));
        }
    }
    encode_rgba_png(&buf, w, h).expect("make_png_rgba")
}

fn solid_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut buf = Vec::with_capacity((w * h * 4) as usize);
    for _ in 0..(w * h) {
        buf.extend_from_slice(&rgba);
    }
    encode_rgba_png(&buf, w, h).expect("solid png")
}

fn circle_png(size: u32, radius_frac: f32, rgba: [u8; 4]) -> Vec<u8> {
    let mut buf = vec![0u8; (size * size * 4) as usize];
    let half = size as f32 * 0.5;
    let r = half * radius_frac;
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 + 0.5 - half;
            let dy = y as f32 + 0.5 - half;
            if dx * dx + dy * dy <= r * r {
                let off = ((y * size + x) * 4) as usize;
                buf[off..off + 4].copy_from_slice(&rgba);
            }
        }
    }
    encode_rgba_png(&buf, size, size).expect("circle png")
}

fn make_uncompressed_tga_32(w: u16, h: u16, rgba: [u8; 4]) -> Vec<u8> {
    let mut tga = vec![0u8; 18 + (w as usize) * (h as usize) * 4];
    tga[2] = 2; // uncompressed true-color
    tga[12..14].copy_from_slice(&w.to_le_bytes());
    tga[14..16].copy_from_slice(&h.to_le_bytes());
    tga[16] = 32; // 32 bpp
    tga[17] = 0x28; // top-left origin + 8-bit alpha
    for px in tga[18..].as_chunks_mut::<4>().0 {
        px[0] = rgba[2]; // B
        px[1] = rgba[1]; // G
        px[2] = rgba[0]; // R
        px[3] = rgba[3]; // A
    }
    tga
}

#[test]
fn route_a_vector_rig_warp_grid_physics_and_surfaces_e2e() {
    let svg_body = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 120">
        <path d="M30 40 C30 20 90 20 90 40 L90 90 C90 100 30 100 30 90 Z" fill="currentColor"/>
    </svg>"##;
    let svg_ear = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 120">
        <path d="M52 10 L68 10 L60 40 Z" fill="#38BDF8"/>
    </svg>"##;

    let rig_json = json!({
        "name": "RouteA Test",
        "nodes": [
            { "name": "root", "translation": [0.0, 0.0] },
            { "name": "body", "parent": "root", "layer": "body", "z_sort": 10.0 },
            { "name": "ear", "parent": "body", "layer": "ear", "z_sort": 5.0 },
            {
                "name": "body_warp",
                "warp": { "cols": 2, "rows": 2, "bounds": [20.0, 20.0, 100.0, 100.0], "targets": ["body"] }
            }
        ],
        "params": [
            {
                "name": "Head::YawPitch",
                "is_2d": true,
                "min": [-1.0, -1.0],
                "max": [1.0, 1.0],
                "default": [0.0, 0.0],
                "axis_x": [0.0, 1.0],
                "axis_y": [0.0, 1.0],
                "bindings": [
                    { "node": "body", "target": "transform.t.x", "interpolate": "Cubic", "scalars": [-12.0, 12.0, -12.0, 12.0] },
                    {
                        "node": "body_warp",
                        "target": "deform",
                        "deform": [
                            [[-4.0, 0.0], [-4.0, 0.0], [0.0, 0.0], [0.0, 0.0]],
                            [[4.0, 0.0], [4.0, 0.0], [0.0, 0.0], [0.0, 0.0]],
                            [[-4.0, 2.0], [-4.0, 2.0], [0.0, 2.0], [0.0, 2.0]],
                            [[4.0, 2.0], [4.0, 2.0], [0.0, 2.0], [0.0, 2.0]]
                        ]
                    }
                ]
            },
            {
                "name": "Ear::Sway",
                "is_2d": false,
                "min": [-1.0, 0.0],
                "max": [1.0, 0.0],
                "default": [0.0, 0.0],
                "axis_x": [0.0, 1.0],
                "bindings": [
                    { "node": "ear", "target": "transform.t.x", "scalars": [-10.0, 10.0] }
                ]
            }
        ],
        "physics": [
            {
                "model": "SpringPendulum",
                "driver_node": "body",
                "output_param": "Ear::Sway",
                "output_axis": 0,
                "gravity": 9.8,
                "length": 24.0,
                "frequency": 2.5,
                "angle_damping": 0.4,
                "length_damping": 0.5,
                "output_scale": [2.0, 1.0]
            }
        ]
    });

    let va_bytes = compile_vector_rig_to_bytes(
        &[("body", svg_body), ("ear", svg_ear)],
        [0.0, 0.0, 120.0, 120.0],
        &rig_json.to_string(),
        RigCompileOptions::default(),
    )
    .expect("compile Route A .va");

    // Verify unified VA01 header (no separate magic).
    assert_eq!(&va_bytes[..4], &VA01_MAGIC);
    assert_eq!(va_bytes[4], VA01_VERSION);

    let asset = CompiledAsset::decode(&va_bytes).expect("decode Route A .va");
    assert!(asset.is_rigged());
    let IrPayload::Rigged(ref rig) = asset.payload else {
        panic!("expected Rigged payload");
    };

    let mut rt = RigRuntime::new(rig);
    let mut eval = EvaluatedRig::new();
    let mut scratch = RigRenderScratch::new();

    // Render rest pose.
    rt.step_and_eval(rig, 1.0 / 60.0, &mut eval);
    let mut px_rest = vec![0u8; 64 * 64 * 4];
    {
        let mut surf = Rgba8888Surface::new(64, 64, &mut px_rest).unwrap();
        assert!(render_rig_asset(
            &asset,
            &eval,
            RigRenderOptions {
                color: Some(Rgb::new(0xFF, 0x6B, 0x2B)),
                filter: TextureFilter::Bilinear,
            },
            &mut surf,
            &mut scratch,
        ));
    }

    // Drive gaze right -> head moves + physics lags + WarpGrid deforms cubic curves.
    rt.controllers.set_gaze(1.0, 0.5);
    let mut peak_sway = 0.0f32;
    for _ in 0..30 {
        rt.step_and_eval(rig, 1.0 / 60.0, &mut eval);
        let sway = rt.param_value(1).unwrap()[0].abs();
        peak_sway = peak_sway.max(sway);
    }
    assert!(
        peak_sway > 0.05,
        "SpringPendulum physics must respond to driver motion (peak={peak_sway})"
    );

    let mut px_moved = vec![0u8; 64 * 64 * 4];
    {
        let mut surf = Rgba8888Surface::new(64, 64, &mut px_moved).unwrap();
        assert!(render_rig_asset(
            &asset,
            &eval,
            RigRenderOptions {
                color: Some(Rgb::new(0xFF, 0x6B, 0x2B)),
                filter: TextureFilter::Bilinear,
            },
            &mut surf,
            &mut scratch,
        ));
    }
    assert_ne!(px_rest, px_moved, "parameter + warp + physics must visibly change frame");

    // Settle back to rest over 180 ticks -> physics must stay finite and damp smoothly.
    rt.controllers.set_gaze(0.0, 0.0);
    for _ in 0..180 {
        rt.step_and_eval(rig, 1.0 / 60.0, &mut eval);
    }
    let settled = rt.param_value(1).unwrap()[0];
    assert!(
        settled.is_finite() && settled.abs() < 0.05,
        "physics failed to settle: {settled}"
    );

    // Verify rendering directly onto embedded Rgb565Surface succeeds cleanly.
    let mut fb565 = vec![0u16; 64 * 64];
    let mut s565 = Rgb565Surface::new(64, 64, &mut fb565).unwrap();
    assert!(render_rig_asset(
        &asset,
        &eval,
        RigRenderOptions {
            color: Some(Rgb::new(0x38, 0xBD, 0xF8)),
            filter: TextureFilter::Nearest,
        },
        &mut s565,
        &mut scratch,
    ));
    assert!(fb565.iter().any(|&p| p != 0), "Rgb565Surface output must be non-empty");
}

#[test]
fn route_b_inochi2d_inp_masks_blend_modes_formats_and_tga_e2e() {
    // 0: white base quad, 1: half-red multiply layer, 2: blue additive glow, 3: small center circle mask, 4: bright green clipped layer
    let tex_base = solid_png(32, 32, [200, 200, 200, 255]);
    let tex_mult = solid_png(32, 32, [255, 128, 128, 255]);
    let tex_add = solid_png(32, 32, [0, 0, 50, 255]);
    let tex_mask = circle_png(64, 0.45, [255, 255, 255, 255]);
    let tex_clipped = solid_png(32, 32, [0, 255, 0, 255]);

    let quad_verts = [-50.0, -50.0, 50.0, -50.0, -50.0, 50.0, 50.0, 50.0];
    let quad_uvs = [0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0];
    let quad_idx = [0u16, 1, 2, 1, 3, 2];

    let inp_json = json!({
        "meta": { "name": "RouteB Test" },
        "nodes": {
            "uuid": 1, "name": "Root", "type": "Node", "enabled": true, "zsort": 0.0,
            "transform": { "trans": [0.0, 0.0, 0.0], "rot": [0.0, 0.0, 0.0], "scale": [1.0, 1.0] },
            "children": [
                {
                    "uuid": 2, "name": "Base", "type": "Part", "enabled": true, "zsort": 40.0,
                    "textures": [0],
                    "mesh": { "verts": quad_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                },
                {
                    "uuid": 3, "name": "MultLayer", "type": "Part", "enabled": true, "zsort": 30.0,
                    "blend_mode": "Multiply",
                    "textures": [1],
                    "mesh": { "verts": quad_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                },
                {
                    "uuid": 4, "name": "AddLayer", "type": "Part", "enabled": true, "zsort": 20.0,
                    "blend_mode": "Additive",
                    "textures": [2],
                    "mesh": { "verts": quad_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                },
                {
                    "uuid": 5, "name": "MaskCircle", "type": "Mask", "enabled": false, "zsort": 15.0,
                    "textures": [3],
                    "mesh": { "verts": quad_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                },
                {
                    "uuid": 6, "name": "ClippedGreen", "type": "Part", "enabled": true, "zsort": 10.0,
                    "textures": [4],
                    "masks": [{ "source": 5, "mode": "Mask" }],
                    "mesh": { "verts": quad_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                }
            ]
        },
        "param": []
    });

    let inp = pack_inochi2d_inp(
        &inp_json.to_string(),
        &[&tex_base, &tex_mult, &tex_add, &tex_mask, &tex_clipped],
    );

    // Compile and verify all 3 texture storage formats (`Rgba8888`, `Rgb565A8`, `Indexed8Rgba`).
    for fmt in [
        IrTextureFormat::Rgba8888,
        IrTextureFormat::Rgb565A8,
        IrTextureFormat::Indexed8Rgba,
    ] {
        let va_bytes = compile_inochi2d_inp_to_bytes(
            &inp,
            RigCompileOptions {
                max_texture_dim: Some(32),
                texture_format: fmt,
                lz4_compress: true,
                view_box_override: Some([-50.0, -50.0, 100.0, 100.0]),
                ..Default::default()
            },
        )
        .expect("compile INP");
        assert_eq!(&va_bytes[..4], &VA01_MAGIC);

        let asset = CompiledAsset::decode(&va_bytes).expect("decode INP .va");
        let IrPayload::Rigged(ref rig) = asset.payload else {
            panic!("expected Rigged payload");
        };
        assert_eq!(rig.textures[0].format, fmt);
        assert!(rig.textures[3].width <= 32, "max_texture_dim must downsample 64->32");

        let rt = RigRuntime::new(rig);
        let mut eval = EvaluatedRig::new();
        let mut scratch = RigRenderScratch::new();
        rt.eval_only(rig, &mut eval);

        let mut rgba = vec![0u8; 64 * 64 * 4];
        {
            let mut surf = Rgba8888Surface::new(64, 64, &mut rgba).unwrap();
            assert!(render_rig_asset(
                &asset,
                &eval,
                RigRenderOptions {
                    color: None,
                    filter: TextureFilter::Nearest,
                },
                &mut surf,
                &mut scratch,
            ));
        }
        unpremultiply_rgba_slice(&mut rgba);

        // Center pixel (32, 32) is inside MaskCircle -> covered by bright green ClippedGreen.
        let center = &rgba[(32 * 64 + 32) * 4..(32 * 64 + 32) * 4 + 4];
        assert!(
            center[1] >= 240 && center[0] <= 15 && center[3] == 255,
            "format {fmt:?}: center pixel inside mask must be green, got {center:?}"
        );

        // Corner pixel (4, 4) is outside MaskCircle -> shows Base(200,200,200) * Mult(255,128,128) + Add(0,0,50) ≈ (200, 100, 150).
        let corner = &rgba[(4 * 64 + 4) * 4..(4 * 64 + 4) * 4 + 4];
        assert!(
            corner[0] >= 184 && corner[1] <= 116 && corner[2] >= 134 && corner[3] == 255,
            "format {fmt:?}: corner pixel must show Multiply+Additive without green bleed, got {corner:?}"
        );

        // Diagonal pixel (10, 10) must be watertight (no crack along shared triangle edge).
        let diag = &rgba[(10 * 64 + 10) * 4..(10 * 64 + 10) * 4 + 4];
        assert_eq!(diag[3], 255, "format {fmt:?}: shared triangle diagonal must be watertight");
    }

    // Verify TGA texture support (`enc_type = 1`) and explicit rejection of BC7 (`enc_type = 2`).
    let tga_blob = make_uncompressed_tga_32(8, 8, [40, 120, 240, 255]);
    let minimal_json = json!({
        "meta": { "name": "TGA Test" },
        "nodes": {
            "uuid": 1, "name": "Quad", "type": "Part", "enabled": true, "zsort": 0.0,
            "textures": [0],
            "mesh": { "verts": quad_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
        },
        "param": []
    })
    .to_string();

    let mut tga_inp = Vec::new();
    tga_inp.extend_from_slice(b"TRNSRTS\0");
    tga_inp.extend_from_slice(&(minimal_json.len() as u32).to_be_bytes());
    tga_inp.extend_from_slice(minimal_json.as_bytes());
    tga_inp.extend_from_slice(b"TEX_SECT");
    tga_inp.extend_from_slice(&1u32.to_be_bytes());
    tga_inp.extend_from_slice(&(tga_blob.len() as u32).to_be_bytes());
    tga_inp.push(1); // TGA
    tga_inp.extend_from_slice(&tga_blob);

    let tga_asset = compile_inochi2d_inp(&tga_inp, RigCompileOptions::default()).expect("TGA INP");
    let IrPayload::Rigged(ref tga_rig) = tga_asset.payload else {
        panic!("expected Rigged");
    };
    assert_eq!(&tga_rig.textures[0].data[..4], &[40, 120, 240, 255]);

    // BC7 texture (`enc_type = 2`) must return a clear CompileError.
    let mut bc7_inp = Vec::new();
    bc7_inp.extend_from_slice(b"TRNSRTS\0");
    bc7_inp.extend_from_slice(&(minimal_json.len() as u32).to_be_bytes());
    bc7_inp.extend_from_slice(minimal_json.as_bytes());
    bc7_inp.extend_from_slice(b"TEX_SECT");
    bc7_inp.extend_from_slice(&1u32.to_be_bytes());
    bc7_inp.extend_from_slice(&16u32.to_be_bytes());
    bc7_inp.push(2); // BC7
    bc7_inp.extend_from_slice(&[0u8; 16]);
    assert!(compile_inochi2d_inp(&bc7_inp, RigCompileOptions::default()).is_err());
}

#[test]
fn rig_review_regressions_route_a_warp_zsort_and_emit_svg() {
    // 1. Route A wrapper Group must execute WarpGrid deformation and Deform bindings without
    // any transform binding active, AND honor dynamic z_sort swap, AND preserve rest pose in emit_svg.
    let red_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
        <path d="M 20 20 L 80 20 L 80 80 L 20 80 Z" fill="#FF0000"/>
    </svg>"##;
    let blue_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
        <path d="M 30 30 L 70 30 L 70 70 L 30 70 Z" fill="#0000FF"/>
    </svg>"##;

    let rig_json = json!({
        "name": "RouteA Regressions",
        "nodes": [
            { "name": "Red",  "layer": "red",  "z_sort": 0.0,  "translation": [5.0, 0.0] },
            { "name": "Blue", "layer": "blue", "z_sort": 10.0, "translation": [0.0, 0.0] },
            {
                "name": "RedWarp",
                "warp": { "cols": 2, "rows": 2, "bounds": [0.0, 0.0, 100.0, 100.0], "targets": ["Red"] }
            }
        ],
        "params": [
            {
                "name": "SwapZ",
                "is_2d": false,
                "min": [0.0, 0.0], "max": [1.0, 1.0], "default": [0.0, 0.0],
                "axis_x": [0.0, 1.0],
                "bindings": [
                    { "node": "Red", "target": "zSort", "additive": false, "scalars": [0.0, 20.0] }
                ]
            },
            {
                "name": "WarpOnly",
                "is_2d": false,
                "min": [0.0, 0.0], "max": [1.0, 1.0], "default": [0.0, 0.0],
                "axis_x": [0.0, 1.0],
                "bindings": [
                    {
                        "node": "RedWarp",
                        "target": "deform",
                        "deform": [
                            [[0.0, 0.0], [0.0, 0.0], [0.0, 0.0], [0.0, 0.0]],
                            [[0.0, 0.0], [15.0, 0.0], [0.0, 0.0], [15.0, 0.0]]
                        ]
                    }
                ]
            }
        ]
    })
    .to_string();

    let asset = compile_vector_rig(
        &[("red", red_svg), ("blue", blue_svg)],
        [0.0, 0.0, 100.0, 100.0],
        &rig_json,
        RigCompileOptions::default(),
    )
    .expect("compile_vector_rig");

    let IrPayload::Rigged(ref rig) = asset.payload else {
        panic!("expected Rigged");
    };
    let mut rt = RigRuntime::new(rig);
    let mut eval = EvaluatedRig::new();
    let mut scratch = RigRenderScratch::new();

    // At default (Red z=0 front, Blue z=10 back): center (50,50) must be RED, not blue!
    rt.eval_only(rig, &mut eval);
    let mut px_red_front = vec![0u8; 100 * 100 * 4];
    {
        let mut surf = Rgba8888Surface::new(100, 100, &mut px_red_front).unwrap();
        render_rig_asset(&asset, &eval, RigRenderOptions::default(), &mut surf, &mut scratch);
    }
    unpremultiply_rgba_slice(&mut px_red_front);
    let c0 = &px_red_front[(50 * 100 + 50) * 4..(50 * 100 + 50) * 4 + 4];
    assert!(
        c0[0] > 240 && c0[2] < 10,
        "Red (z=0) must draw in front of Blue (z=10), got {c0:?}"
    );

    // Swap Z (Red z=20 back, Blue z=10 front): center (50,50) must flip to BLUE!
    rt.set_param_by_name(rig, "SwapZ", 1.0, 0.0);
    rt.eval_only(rig, &mut eval);
    let mut px_blue_front = vec![0u8; 100 * 100 * 4];
    {
        let mut surf = Rgba8888Surface::new(100, 100, &mut px_blue_front).unwrap();
        render_rig_asset(&asset, &eval, RigRenderOptions::default(), &mut surf, &mut scratch);
    }
    unpremultiply_rgba_slice(&mut px_blue_front);
    let c1 = &px_blue_front[(50 * 100 + 50) * 4..(50 * 100 + 50) * 4 + 4];
    assert!(
        c1[2] > 240 && c1[0] < 10,
        "Blue (z=10) must draw in front of Red (z=20), got {c1:?}"
    );

    // WarpOnly = 1.0 (with zero transform changes): pixel (92, 50) was empty at rest (Red ends at x=85),
    // and must become RED after right-side warp stretches Red rightward!
    rt.set_param_by_name(rig, "SwapZ", 0.0, 0.0);
    let before_warp = &px_red_front[(50 * 100 + 92) * 4..(50 * 100 + 92) * 4 + 4];
    assert_eq!(before_warp[3], 0, "pixel (92,50) must be empty before warp");
    rt.set_param_by_name(rig, "WarpOnly", 1.0, 0.0);
    rt.eval_only(rig, &mut eval);
    let mut px_warped = vec![0u8; 100 * 100 * 4];
    {
        let mut surf = Rgba8888Surface::new(100, 100, &mut px_warped).unwrap();
        render_rig_asset(&asset, &eval, RigRenderOptions::default(), &mut surf, &mut scratch);
    }
    unpremultiply_rgba_slice(&mut px_warped);
    let after_warp = &px_warped[(50 * 100 + 92) * 4..(50 * 100 + 92) * 4 + 4];
    assert!(
        after_warp[0] > 240 && after_warp[3] == 255,
        "WarpGrid must deform wrapper Group's child path onto (92,50), got {after_warp:?}"
    );

    // emit_svg must preserve rest pose translation ([5, 0] on Red).
    let svg_out = vecanim::emit_svg(&asset, vecanim::RenderOptions::default());
    assert!(
        svg_out.contains("translate(5") || svg_out.contains("matrix(1 0 0 1 5 0)"),
        "emit_svg must preserve Rig rest pose transform, got: {svg_out}"
    );
}

#[test]
fn rig_review_regressions_shared_edge_mixed_masks_composite_and_compiler_guards() {
    let translucent_png = make_png_rgba(8, 8, |_, _| [255, 255, 255, 128]);
    let opaque_red_png = make_png_rgba(8, 8, |_, _| [255, 0, 0, 255]);
    let opaque_blue_png = make_png_rgba(8, 8, |_, _| [0, 0, 255, 255]);
    // Mask A: solid circle radius 28; Mask B: smaller circle radius 10 in center (hole).
    let mask_outer_png = make_png_rgba(64, 64, |x, y| {
        let dx = x as f32 - 31.5;
        let dy = y as f32 - 31.5;
        if dx * dx + dy * dy <= 28.0 * 28.0 {
            [255, 255, 255, 255]
        } else {
            [0, 0, 0, 0]
        }
    });
    let mask_hole_png = make_png_rgba(64, 64, |x, y| {
        let dx = x as f32 - 31.5;
        let dy = y as f32 - 31.5;
        if dx * dx + dy * dy <= 10.0 * 10.0 {
            [255, 255, 255, 255]
        } else {
            [0, 0, 0, 0]
        }
    });

    let quad_verts = json!([0.0, 0.0, 64.0, 0.0, 0.0, 64.0, 64.0, 64.0]);
    let quad_uvs = json!([0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0]);
    let quad_idx = json!([0, 1, 2, 1, 3, 2]);

    // 1. Translucent 64x64 mesh shared diagonal edge (x+y=63) must have alpha 128 (no double-shade to 192).
    let edge_json = json!({
        "meta": { "name": "SharedEdge" },
        "nodes": {
            "uuid": 1, "name": "Quad", "type": "Part", "enabled": true, "zsort": 0.0,
            "textures": [0],
            "mesh": { "verts": quad_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
        },
        "param": []
    })
    .to_string();
    let edge_inp = pack_inochi2d_inp(&edge_json, &[&translucent_png]);
    let edge_asset = compile_inochi2d_inp(
        &edge_inp,
        RigCompileOptions {
            view_box_override: Some([0.0, 0.0, 64.0, 64.0]),
            ..Default::default()
        },
    )
    .unwrap();
    let IrPayload::Rigged(ref erig) = edge_asset.payload else {
        panic!("expected Rigged");
    };
    let mut eeval = EvaluatedRig::new();
    RigRuntime::new(erig).eval_only(erig, &mut eeval);
    let mut epx = vec![0u8; 64 * 64 * 4];
    let mut scratch = RigRenderScratch::new();
    {
        let mut surf = Rgba8888Surface::new(64, 64, &mut epx).unwrap();
        render_rig_asset(&edge_asset, &eeval, RigRenderOptions::default(), &mut surf, &mut scratch);
    }
    for (x, y) in [(10, 53), (20, 43), (31, 32), (10, 10), (53, 53)] {
        let a = epx[(y * 64 + x) * 4 + 3];
        assert_eq!(a, 128, "pixel ({x},{y}) must have exact alpha 128 without double-shading");
    }

    // 2. Mixed Mask(A) + DodgeMask(B) in either order must punch out center hole B while keeping ring A-B.
    for masks_val in [
        json!([
            { "source": 10, "mode": "Mask" },
            { "source": 11, "mode": "DodgeMask" }
        ]),
        json!([
            { "source": 11, "mode": "DodgeMask" },
            { "source": 10, "mode": "Mask" }
        ]),
    ] {
        let mask_json = json!({
            "meta": { "name": "MixedMask" },
            "nodes": {
                "uuid": 1, "name": "Root", "type": "Node", "enabled": true,
                "children": [
                    {
                        "uuid": 10, "name": "Outer", "type": "Mask", "enabled": false, "zsort": 0.0,
                        "textures": [1],
                        "mesh": { "verts": quad_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                    },
                    {
                        "uuid": 11, "name": "Hole", "type": "Mask", "enabled": false, "zsort": 0.0,
                        "textures": [2],
                        "mesh": { "verts": quad_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                    },
                    {
                        "uuid": 12, "name": "Fill", "type": "Part", "enabled": true, "zsort": 0.0,
                        "textures": [0],
                        "masks": masks_val,
                        "mesh": { "verts": quad_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                    }
                ]
            },
            "param": []
        })
        .to_string();
        let minp = pack_inochi2d_inp(&mask_json, &[&opaque_red_png, &mask_outer_png, &mask_hole_png]);
        let masset = compile_inochi2d_inp(
            &minp,
            RigCompileOptions {
                view_box_override: Some([0.0, 0.0, 64.0, 64.0]),
                ..Default::default()
            },
        )
        .unwrap();
        let IrPayload::Rigged(ref mrig) = masset.payload else {
            panic!("expected Rigged");
        };
        let mut meval = EvaluatedRig::new();
        RigRuntime::new(mrig).eval_only(mrig, &mut meval);
        let mut mpx = vec![0u8; 64 * 64 * 4];
        {
            let mut surf = Rgba8888Surface::new(64, 64, &mut mpx).unwrap();
            render_rig_asset(&masset, &meval, RigRenderOptions::default(), &mut surf, &mut scratch);
        }
        // Center (32, 32) is inside Hole (DodgeMask) -> alpha must be 0.
        assert_eq!(mpx[(32 * 64 + 32) * 4 + 3], 0, "DodgeMask center hole must be empty");
        // Ring (32, 12) is inside Outer (radius 28) and outside Hole (radius 10) -> red opaque.
        assert_eq!(mpx[(12 * 64 + 32) * 4 + 3], 255, "Ring pixel must be opaque");
        // Outside (2, 2) -> alpha must be 0.
        assert_eq!(mpx[(2 * 64 + 2) * 4 + 3], 0, "Outside Outer mask must be empty");

        // Reusing the SAME scratch on a larger 128x128 surface must NOT leak old mask prefix.
        let mut big_px = vec![0u8; 128 * 128 * 4];
        {
            let mut surf = Rgba8888Surface::new(128, 128, &mut big_px).unwrap();
            render_rig_asset(&masset, &meval, RigRenderOptions::default(), &mut surf, &mut scratch);
        }
        assert_eq!(big_px[(4 * 128 + 4) * 4 + 3], 0, "resized scratch must clear old mask prefix");
    }

    // 3. Composite with opacity=0.5 containing two overlapping opaque parts must composite at alpha ~128 (NOT ~192).
    let comp_json = json!({
        "meta": { "name": "CompositeGroup" },
        "nodes": {
            "uuid": 1, "name": "Comp", "type": "Composite", "enabled": true, "opacity": 0.5, "zsort": 0.0,
            "children": [
                {
                    "uuid": 2, "name": "Red", "type": "Part", "enabled": true, "opacity": 1.0, "zsort": 1.0,
                    "textures": [0],
                    "mesh": { "verts": quad_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                },
                {
                    "uuid": 3, "name": "Blue", "type": "Part", "enabled": true, "opacity": 1.0, "zsort": 0.0,
                    "textures": [1],
                    "mesh": { "verts": quad_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                }
            ]
        },
        "param": []
    })
    .to_string();
    let cinp = pack_inochi2d_inp(&comp_json, &[&opaque_red_png, &opaque_blue_png]);
    let casset = compile_inochi2d_inp(
        &cinp,
        RigCompileOptions {
            view_box_override: Some([0.0, 0.0, 64.0, 64.0]),
            ..Default::default()
        },
    )
    .unwrap();
    let IrPayload::Rigged(ref crig) = casset.payload else {
        panic!("expected Rigged");
    };
    let mut ceval = EvaluatedRig::new();
    RigRuntime::new(crig).eval_only(crig, &mut ceval);
    let mut cpx = vec![0u8; 64 * 64 * 4];
    {
        let mut surf = Rgba8888Surface::new(64, 64, &mut cpx).unwrap();
        render_rig_asset(&casset, &ceval, RigRenderOptions::default(), &mut surf, &mut scratch);
    }
    let ca = cpx[(32 * 64 + 32) * 4 + 3];
    assert!(
        (126..=130).contains(&ca),
        "Composite opacity=0.5 overlapping opaque children must have alpha ~128, got {ca}"
    );

    // 4. Rotated 100x20 mesh auto viewBox must account for rotation (height >= 100).
    let rect_verts = json!([-50.0, -10.0, 50.0, -10.0, -50.0, 10.0, 50.0, 10.0]);
    let rot_json = json!({
        "meta": { "name": "RotatedAutoBounds" },
        "nodes": {
            "uuid": 1, "name": "Rot", "type": "Part", "enabled": true, "zsort": 0.0,
            "transform": { "trans": [0.0, 0.0, 0.0], "rot": [0.0, 0.0, std::f32::consts::FRAC_PI_2], "scale": [1.0, 1.0] },
            "textures": [0],
            "mesh": { "verts": rect_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
        },
        "param": []
    })
    .to_string();
    let rinp = pack_inochi2d_inp(&rot_json, &[&opaque_red_png]);
    let rasset = compile_inochi2d_inp(&rinp, RigCompileOptions::default()).unwrap();
    assert!(
        rasset.view_box[3] >= 100.0 && rasset.view_box[2] < 50.0,
        "90-deg rotated 100x20 mesh must have tall auto viewBox, got {:?}",
        rasset.view_box
    );

    // 5. Indexed8Rgba must keep transparent white [255,255,255,0] fully transparent (alpha == 0).
    let trans_white_png = make_png_rgba(8, 8, |x, _| {
        if x < 4 {
            [255, 255, 255, 0]
        } else {
            [255, 255, 255, 255]
        }
    });
    let i8_inp = pack_inochi2d_inp(&edge_json, &[&trans_white_png]);
    let i8_asset = compile_inochi2d_inp(
        &i8_inp,
        RigCompileOptions {
            texture_format: IrTextureFormat::Indexed8Rgba,
            ..Default::default()
        },
    )
    .unwrap();
    let IrPayload::Rigged(ref i8_rig) = i8_asset.payload else {
        panic!("expected Rigged");
    };
    let idx0 = i8_rig.textures[0].data[0] as usize;
    assert_eq!(
        i8_rig.textures[0].palette[idx0][3], 0,
        "transparent white must map to alpha=0 palette entry"
    );

    // 6. Compiler must reject malformed INP tex_count=u32::MAX without OOM, and reject invalid
    // Route A WarpGrid > 4096 points or scalar length mismatch at compile time.
    let mut huge_tex_inp = Vec::new();
    let dummy_json = r#"{"meta":{"name":"x"},"nodes":{"uuid":1,"name":"n","type":"Node"},"param":[]}"#;
    huge_tex_inp.extend_from_slice(b"TRNSRTS\0");
    huge_tex_inp.extend_from_slice(&(dummy_json.len() as u32).to_be_bytes());
    huge_tex_inp.extend_from_slice(dummy_json.as_bytes());
    huge_tex_inp.extend_from_slice(b"TEX_SECT");
    huge_tex_inp.extend_from_slice(&u32::MAX.to_be_bytes());
    assert!(compile_inochi2d_inp(&huge_tex_inp, RigCompileOptions::default()).is_err());

    let bad_warp_json = json!({
        "name": "BadWarp",
        "nodes": [
            { "name": "W", "warp": { "cols": 65, "rows": 65, "bounds": [0.0, 0.0, 100.0, 100.0], "targets": [] } }
        ]
    })
    .to_string();
    assert!(
        compile_vector_rig(&[], [0.0, 0.0, 100.0, 100.0], &bad_warp_json, RigCompileOptions::default())
            .is_err()
    );

    let bad_scalar_json = json!({
        "name": "BadScalar",
        "nodes": [{ "name": "N" }],
        "params": [{
            "name": "P", "is_2d": false, "axis_x": [0.0, 1.0],
            "bindings": [{ "node": "N", "target": "transform.t.x", "scalars": [0.0, 1.0, 2.0] }]
        }]
    })
    .to_string();
    assert!(
        compile_vector_rig(&[], [0.0, 0.0, 100.0, 100.0], &bad_scalar_json, RigCompileOptions::default())
            .is_err()
    );

    // 7. Translated WarpGrid operates in its own local space; SimplePhysics AngleLength drives both axes
    // and respects local offset under rotating parent.
    let phys_json = json!({
        "meta": { "name": "AngleLengthPhysics" },
        "nodes": {
            "uuid": 1, "name": "Head", "type": "Node", "enabled": true,
            "children": [
                {
                    "uuid": 2, "name": "HairPhys", "type": "SimplePhysics", "enabled": true,
                    "transform": { "trans": [50.0, 0.0, 0.0], "rot": [0.0, 0.0, 0.0], "scale": [1.0, 1.0] },
                    "param": 200, "model_type": "SpringPendulum", "map_mode": "AngleLength",
                    "gravity": 9.8, "length": 40.0, "frequency": 2.0,
                    "angle_damping": 0.3, "length_damping": 0.3, "output_scale": [2.0, 2.0]
                }
            ]
        },
        "param": [
            {
                "uuid": 100, "name": "HeadRot", "is_vec2": false,
                "min": [-1.0, 0.0], "max": [1.0, 0.0], "defaults": [0.0, 0.0],
                "axis_points": [[0.0, 1.0]],
                "bindings": [{ "node": 1, "param_name": "transform.r.z", "values": [[-1.0], [1.0]] }]
            },
            {
                "uuid": 200, "name": "HairOut", "is_vec2": true,
                "min": [-1.0, -1.0], "max": [1.0, 1.0], "defaults": [0.0, 0.0],
                "axis_points": [[0.0, 1.0], [0.0, 1.0]],
                "bindings": []
            }
        ]
    })
    .to_string();
    let pinp = pack_inochi2d_inp(&phys_json, &[]);
    let passet = compile_inochi2d_inp(&pinp, RigCompileOptions::default()).unwrap();
    let IrPayload::Rigged(ref prig) = passet.payload else {
        panic!("expected Rigged");
    };
    let mut prt = RigRuntime::new(prig);
    let mut peval = EvaluatedRig::new();
    prt.step_and_eval(prig, 0.016, &mut peval);
    // Rotate Head by +1 rad -> offset HairPhys at (50, 0) moves in BOTH X and Y!
    prt.set_param_by_name(prig, "HeadRot", 1.0, 0.0);
    prt.step_and_eval(prig, 0.016, &mut peval);
    let out = prt.param_value(1).unwrap();
    assert!(
        out[0].abs() > 1e-3 && out[1].abs() > 1e-3,
        "AngleLength SpringPendulum with offset under rotating parent must drive both angle and length, got {out:?}"
    );
}

#[test]
fn rig_joint_review_round2_regressions_alpha_composite_rgss_and_singular_warp() {
    let quad_verts = json!([0.0, 0.0, 64.0, 0.0, 0.0, 64.0, 64.0, 64.0]);
    let quad_uvs = json!([0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0]);
    let quad_idx = json!([0, 1, 2, 1, 3, 2]);
    let mut scratch = RigRenderScratch::new();

    // 1. Dark straight-alpha texture [64, 32, 16, 128] must NOT be falsely unpremultiplied in Auto mode.
    let dark_straight_png = solid_png(8, 8, [64, 32, 16, 128]);
    let dark_json = json!({
        "meta": { "name": "DarkStraight" },
        "nodes": {
            "uuid": 1, "name": "Quad", "type": "Part", "enabled": true, "zsort": 0.0,
            "textures": [0],
            "mesh": { "verts": quad_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
        },
        "param": []
    })
    .to_string();
    let dark_inp = pack_inochi2d_inp(&dark_json, &[&dark_straight_png]);
    let dark_asset = compile_inochi2d_inp(
        &dark_inp,
        RigCompileOptions {
            view_box_override: Some([0.0, 0.0, 64.0, 64.0]),
            ..Default::default()
        },
    )
    .unwrap();
    let IrPayload::Rigged(ref drig) = dark_asset.payload else {
        panic!("expected Rigged");
    };
    assert_eq!(
        &drig.textures[0].data[..4],
        &[64, 32, 16, 128],
        "Auto alpha mode must preserve dark straight-alpha texture without doubling brightness"
    );

    // 2. Composite as Mask source + Composite tint & screen_tint.
    let white_png = solid_png(8, 8, [255, 255, 255, 255]);
    let black_png = solid_png(8, 8, [0, 0, 0, 255]);
    let half_circle_png = circle_png(32, 0.5, [255, 255, 255, 255]);
    let comp_mask_json = json!({
        "meta": { "name": "CompMaskAndTint" },
        "nodes": {
            "uuid": 1, "name": "Root", "type": "Node", "enabled": true,
            "children": [
                {
                    "uuid": 10, "name": "MaskComp", "type": "Composite", "enabled": false, "zsort": 10.0,
                    "children": [
                        {
                            "uuid": 11, "name": "MaskMesh", "type": "Part", "enabled": true, "zsort": 0.0,
                            "textures": [2],
                            "mesh": { "verts": quad_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                        }
                    ]
                },
                {
                    "uuid": 20, "name": "TintedComp", "type": "Composite", "enabled": true, "zsort": 5.0,
                    "tint": [1.0, 0.0, 0.0],
                    "screenTint": [0.0, 0.5, 0.0],
                    "masks": [{ "source": 10, "mode": "Mask" }],
                    "children": [
                        {
                            "uuid": 21, "name": "WhiteFill", "type": "Part", "enabled": true, "zsort": 0.0,
                            "textures": [0],
                            "mesh": { "verts": quad_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                        }
                    ]
                },
                {
                    "uuid": 30, "name": "BlackCheck", "type": "Part", "enabled": false, "zsort": 0.0,
                    "textures": [1],
                    "mesh": { "verts": quad_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                }
            ]
        },
        "param": []
    })
    .to_string();
    let cminp = pack_inochi2d_inp(&comp_mask_json, &[&white_png, &black_png, &half_circle_png]);
    let cmasset = compile_inochi2d_inp(
        &cminp,
        RigCompileOptions {
            view_box_override: Some([0.0, 0.0, 64.0, 64.0]),
            ..Default::default()
        },
    )
    .unwrap();
    let IrPayload::Rigged(ref cmrig) = cmasset.payload else {
        panic!("expected Rigged");
    };
    let mut cmeval = EvaluatedRig::new();
    RigRuntime::new(cmrig).eval_only(cmrig, &mut cmeval);
    let mut cmpx = vec![0u8; 64 * 64 * 4];
    {
        let mut surf = Rgba8888Surface::new(64, 64, &mut cmpx).unwrap();
        render_rig_asset(&cmasset, &cmeval, RigRenderOptions::default(), &mut surf, &mut scratch);
    }
    unpremultiply_rgba_slice(&mut cmpx);
    let center = &cmpx[(32 * 64 + 32) * 4..(32 * 64 + 32) * 4 + 4];
    let corner = &cmpx[(2 * 64 + 2) * 4..(2 * 64 + 2) * 4 + 4];
    assert!(
        center[0] >= 250 && (120..=135).contains(&center[1]) && center[2] <= 5 && center[3] == 255,
        "Composite mask must preserve center and apply tint [1,0,0] + screenTint [0,0.5,0], got {center:?}"
    );
    assert_eq!(corner[3], 0, "Composite mask must clip corner outside circle");

    // 3. Singular (zero-scale) WarpGrid must be skipped instead of collapsing target vertices to X=0.
    let box_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
        <path d="M 30 30 L 70 30 L 70 70 L 30 70 Z" fill="#00FF00"/>
    </svg>"##;
    let singular_rig = json!({
        "name": "SingularWarp",
        "nodes": [
            { "name": "Box", "layer": "box", "z_sort": 0.0 },
            {
                "name": "ZeroWarp",
                "scale": [0.0, 1.0],
                "warp": { "cols": 2, "rows": 2, "bounds": [0.0, 0.0, 100.0, 100.0], "targets": ["Box"] }
            }
        ]
    })
    .to_string();
    let sw_asset = compile_vector_rig(
        &[("box", box_svg)],
        [0.0, 0.0, 100.0, 100.0],
        &singular_rig,
        RigCompileOptions::default(),
    )
    .unwrap();
    let IrPayload::Rigged(ref swrig) = sw_asset.payload else {
        panic!("expected Rigged");
    };
    let mut sweval = EvaluatedRig::new();
    RigRuntime::new(swrig).eval_only(swrig, &mut sweval);
    let mut swpx = vec![0u8; 100 * 100 * 4];
    {
        let mut surf = Rgba8888Surface::new(100, 100, &mut swpx).unwrap();
        render_rig_asset(&sw_asset, &sweval, RigRenderOptions::default(), &mut surf, &mut scratch);
    }
    let mid = &swpx[(50 * 100 + 50) * 4..(50 * 100 + 50) * 4 + 4];
    assert_eq!(
        mid[3], 255,
        "Zero-scale WarpGrid must not collapse unaffected target geometry, got {mid:?}"
    );
}

#[test]
fn rig_joint_review_round3_texture_mutation_wide_nearest_and_overflow_bounds() {
    use vecanim_mesh::{PreparedRigFrame, render_prepared_rig_tile};

    // 1. PreparedRigFrame must detect in-place `rig.textures[0].data` mutation and reject `full_width > i32::MAX`.
    let red_png = solid_png(8, 8, [255, 0, 0, 255]);
    let quad_verts = json!([0.0, 0.0, 64.0, 0.0, 0.0, 64.0, 64.0, 64.0]);
    let quad_uvs = json!([0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0]);
    let quad_idx = json!([0, 1, 2, 1, 3, 2]);
    let inp_json = json!({
        "meta": { "name": "MutTex" },
        "nodes": {
            "uuid": 1, "name": "Quad", "type": "Part", "enabled": true, "zsort": 0.0,
            "textures": [0],
            "mesh": { "verts": quad_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
        },
        "param": []
    })
    .to_string();
    let mut asset = compile_inochi2d_inp(
        &pack_inochi2d_inp(&inp_json, &[&red_png]),
        RigCompileOptions {
            lz4_compress: false,
            view_box_override: Some([0.0, 0.0, 64.0, 64.0]),
            ..Default::default()
        },
    )
    .unwrap();

    let mut eval = EvaluatedRig::new();
    {
        let IrPayload::Rigged(ref rig) = asset.payload else {
            panic!("expected Rigged");
        };
        RigRuntime::new(rig).eval_only(rig, &mut eval);
    }

    let mut prep = PreparedRigFrame::new();
    let mut scratch = RigRenderScratch::new();
    assert!(
        !prep.prepare(&asset, &eval, 0x8000_0000, 64),
        "PreparedRigFrame::prepare must reject full_width > i32::MAX"
    );

    assert!(prep.prepare(&asset, &eval, 32, 32));
    let mut px1 = vec![0u8; 32 * 32 * 4];
    {
        let mut surf = Rgba8888Surface::new(32, 32, &mut px1).unwrap();
        assert!(render_prepared_rig_tile(
            &asset,
            &eval,
            &prep,
            0,
            0,
            RigRenderOptions::default(),
            &mut surf,
            &mut scratch,
        ));
    }
    assert_eq!(&px1[(16 * 32 + 16) * 4..(16 * 32 + 16) * 4 + 4], &[255, 0, 0, 255]);

    // Mutate `rig.textures[0].data` in-place from red to blue WITHOUT reallocating the Vec!
    {
        let IrPayload::Rigged(ref mut rig) = asset.payload else {
            panic!("expected Rigged");
        };
        let old_ptr = rig.textures[0].data.as_ptr();
        for px in rig.textures[0].data.as_chunks_mut::<4>().0 {
            *px = [0, 0, 255, 255];
        }
        assert_eq!(rig.textures[0].data.as_ptr(), old_ptr);
    }
    assert!(prep.prepare(&asset, &eval, 32, 32));
    let mut px2 = vec![0u8; 32 * 32 * 4];
    {
        let mut surf = Rgba8888Surface::new(32, 32, &mut px2).unwrap();
        assert!(render_prepared_rig_tile(
            &asset,
            &eval,
            &prep,
            0,
            0,
            RigRenderOptions::default(),
            &mut surf,
            &mut scratch,
        ));
    }
    assert_eq!(
        &px2[(16 * 32 + 16) * 4..(16 * 32 + 16) * 4 + 4],
        &[0, 0, 255, 255],
        "PreparedRigFrame must refresh premultiplied texture cache on in-place texture mutation"
    );

    // 2. >32768-wide texture (`40_960 x 1`) with `TextureFilter::Nearest` must sample texels past
    //    column 32768 accurately in BOTH color mesh and alpha-mask fallback paths!
    let wide_verts = json!([0.0, 0.0, 64.0, 0.0, 0.0, 16.0, 64.0, 16.0]);
    let wide_uvs = json!([0.0, 0.5, 1.0, 0.5, 0.0, 0.5, 1.0, 0.5]);
    let wide_json = json!({
        "meta": { "name": "WideNearest" },
        "nodes": {
            "uuid": 1, "name": "Root", "type": "Node", "enabled": true,
            "children": [
                {
                    "uuid": 10, "name": "WideMask", "type": "Mask", "enabled": false, "zsort": 10.0,
                    "textures": [1],
                    "mesh": { "verts": wide_verts, "uvs": wide_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                },
                {
                    "uuid": 11, "name": "WideColor", "type": "Part", "enabled": true, "zsort": 0.0,
                    "textures": [0],
                    "masks": [{ "source": 10, "mode": "Mask" }],
                    "mesh": { "verts": wide_verts, "uvs": wide_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                }
            ]
        },
        "param": []
    })
    .to_string();
    let mut wide_asset = compile_inochi2d_inp(
        &pack_inochi2d_inp(&wide_json, &[&red_png, &red_png]),
        RigCompileOptions {
            lz4_compress: false,
            view_box_override: Some([0.0, 0.0, 64.0, 16.0]),
            ..Default::default()
        },
    )
    .unwrap();

    let wide_w = 40_960u16;
    let mut wide_color = vec![0u8; (wide_w as usize) * 4];
    let mut wide_mask = vec![0u8; (wide_w as usize) * 4];
    for x in 0..(wide_w as usize) {
        if x < 32_768 {
            wide_color[x * 4..x * 4 + 4].copy_from_slice(&[255, 0, 0, 255]);
            wide_mask[x * 4..x * 4 + 4].copy_from_slice(&[255, 255, 255, 0]);
        } else {
            wide_color[x * 4..x * 4 + 4].copy_from_slice(&[0, 255, 0, 255]);
            wide_mask[x * 4..x * 4 + 4].copy_from_slice(&[255, 255, 255, 255]);
        }
    }
    {
        let IrPayload::Rigged(ref mut wrig) = wide_asset.payload else {
            panic!("expected Rigged");
        };
        wrig.textures[0].width = wide_w;
        wrig.textures[0].height = 1;
        wrig.textures[0].data = wide_color;
        wrig.textures[1].width = wide_w;
        wrig.textures[1].height = 1;
        wrig.textures[1].data = wide_mask;
    }

    let IrPayload::Rigged(ref wrig) = wide_asset.payload else {
        unreachable!();
    };
    let mut weval = EvaluatedRig::new();
    RigRuntime::new(wrig).eval_only(wrig, &mut weval);
    let mut wpx = vec![0u8; 64 * 16 * 4];
    {
        let mut surf = Rgba8888Surface::new(64, 16, &mut wpx).unwrap();
        assert!(render_rig_asset(
            &wide_asset,
            &weval,
            RigRenderOptions {
                color: None,
                filter: TextureFilter::Nearest,
            },
            &mut surf,
            &mut scratch,
        ));
    }
    // Left pixel x=8 maps to texel ~5120 (< 32768 -> masked out, alpha=0).
    assert_eq!(wpx[(8 * 64 + 8) * 4 + 3], 0, "left half of >32768 Nearest mask must be clipped");
    // Right pixel x=60 maps to texel ~38400 (> 32768 -> mask alpha=255 AND color texel green!).
    assert_eq!(
        &wpx[(8 * 64 + 60) * 4..(8 * 64 + 60) * 4 + 4],
        &[0, 255, 0, 255],
        "right end of >32768 Nearest texture + Nearest mask must sample green instead of clamping at 32767"
    );
}

#[test]
fn rig_joint_review_round4_regressions() {
    use vecanim_ir::{
        CodecConfig, IDENTITY_TRANSFORM, IrBlendMode, IrGeom, IrNode, IrPaint, IrPathCmd, IrRigMaskMode,
        IrRigMaskRef, IrRigMesh, IrRigNode, IrRigNodeKind, IrRigParam, IrRigScene, IrRigTexture, IrScene,
        IrShape,
    };
    use vecanim_mesh::{
        PreparedRigFrame, TextureView, rasterize_mesh_alpha_mask, render_prepared_rig_tile,
        render_rig_asset_tile,
    };
    use vecanim_rig::{VectorSceneScratch, eval_vector_scene_with_bounds};

    let mut scratch = RigRenderScratch::new();

    // 1. Invalid IrRigParam bounds (`min > max` or `NaN`) must be rejected by `validate()` and
    //    `CompiledAsset::decode()`, AND even an unvalidated in-memory `IrRigScene` must never panic
    //    in `RigRuntime::set_param` or `step_and_eval`! Fixed params (`min == max`) must remain valid.
    let base_rig_scene = IrRigScene {
        name: "ParamBoundsTest".into(),
        vector_scene: None,
        textures: Vec::new(),
        nodes: vec![IrRigNode {
            id: 1,
            name: "Root".into(),
            parent: None,
            translation: [0.0, 0.0],
            rotation: 0.0,
            scale: [1.0, 1.0],
            z_sort: 0.0,
            opacity: 1.0,
            visible: true,
            blend_mode: IrBlendMode::Normal,
            tint: [1.0, 1.0, 1.0],
            screen_tint: [0.0, 0.0, 0.0],
            masks: Vec::new(),
            kind: IrRigNodeKind::Transform,
        }],
        params: vec![IrRigParam {
            id: 1,
            name: "FixedOk".into(),
            is_2d: false,
            min: [0.5, 0.0],
            max: [0.5, 0.0],
            default: [0.5, 0.0],
            axis_x: vec![0.0, 1.0],
            axis_y: vec![0.0],
            bindings: Vec::new(),
        }],
        physics: Vec::new(),
    };
    assert!(
        base_rig_scene.validate().is_ok(),
        "min == max fixed parameter must remain valid"
    );

    let mut inverted_rig = base_rig_scene.clone();
    inverted_rig.params[0].min = [1.0, 0.0];
    inverted_rig.params[0].max = [-1.0, 0.0];
    assert!(
        inverted_rig.validate().is_err(),
        "validate() must reject inverted min > max parameter bounds"
    );
    let mut bad_asset = CompiledAsset {
        flags: vecanim_ir::AssetFlags(vecanim_ir::AssetFlags::RIGGED),
        view_box: [0.0, 0.0, 64.0, 64.0],
        width: Some(64.0),
        height: Some(64.0),
        anim: None,
        payload: IrPayload::Rigged(Box::new(inverted_rig.clone())),
    };
    let bad_bytes = bad_asset.encode_with_codec(CodecConfig::RAW, 16);
    assert!(
        CompiledAsset::decode(&bad_bytes).is_err(),
        "CompiledAsset::decode must reject inverted min > max parameter bounds"
    );
    let mut rt_bad = RigRuntime::new(&inverted_rig);
    rt_bad.set_param(&inverted_rig, 0, 0.25, 0.0);
    let mut ev_bad = EvaluatedRig::new();
    rt_bad.step_and_eval(&inverted_rig, 1.0 / 60.0, &mut ev_bad);

    // 2. Composite mask source must NOT clobber outer Mesh's `scratch.screen_verts`!
    //    Use a 2x2 quadrant texture on OuterMesh ([0..64, 0..64]): top-left [0..32, 0..32] is RED,
    //    bottom-right [32..64, 32..64] is BLUE. SmallMaskPart occupies [8..24, 8..24] (16x16 inside
    //    OuterMesh's top-left RED quadrant!). If `screen_verts` were clobbered to [8..24, 8..24],
    //    pixel (20, 20) would sample OuterMesh's bottom-right BLUE quadrant instead of RED!
    let quad_color_png = make_png_rgba(16, 16, |x, y| {
        if x < 8 && y < 8 {
            [255, 0, 0, 255]
        } else {
            [0, 0, 255, 255]
        }
    });
    let red_png = solid_png(8, 8, [255, 0, 0, 255]);
    let white_png = solid_png(16, 16, [255, 255, 255, 255]);
    let mask_verts = json!([8.0, 8.0, 24.0, 8.0, 8.0, 24.0, 24.0, 24.0]);
    let outer_verts = json!([0.0, 0.0, 64.0, 0.0, 0.0, 64.0, 64.0, 64.0]);
    let quad_uvs = json!([0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0]);
    let quad_idx = json!([0, 1, 2, 1, 3, 2]);
    let comp_mask_mesh_json = json!({
        "meta": { "name": "CompMaskOuterMesh" },
        "nodes": {
            "uuid": 1, "name": "Root", "type": "Node", "enabled": true,
            "children": [
                {
                    "uuid": 10, "name": "SmallMaskComp", "type": "Composite", "enabled": false, "zsort": 10.0,
                    "children": [
                        {
                            "uuid": 11, "name": "SmallMaskPart", "type": "Part", "enabled": true, "zsort": 0.0,
                            "textures": [1],
                            "mesh": { "verts": mask_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                        }
                    ]
                },
                {
                    "uuid": 20, "name": "OuterMesh", "type": "Part", "enabled": true, "zsort": 0.0,
                    "textures": [0],
                    "masks": [{ "source": 10, "mode": "Mask" }],
                    "mesh": { "verts": outer_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                }
            ]
        },
        "param": []
    })
    .to_string();
    let cm_asset = compile_inochi2d_inp(
        &pack_inochi2d_inp(&comp_mask_mesh_json, &[&quad_color_png, &white_png]),
        RigCompileOptions {
            lz4_compress: false,
            view_box_override: Some([0.0, 0.0, 64.0, 64.0]),
            ..Default::default()
        },
    )
    .unwrap();
    let IrPayload::Rigged(ref cm_rig) = cm_asset.payload else {
        unreachable!();
    };
    let mut cm_eval = EvaluatedRig::new();
    RigRuntime::new(cm_rig).eval_only(cm_rig, &mut cm_eval);
    let mut cm_px = vec![0u8; 64 * 64 * 4];
    {
        let mut surf = Rgba8888Surface::new(64, 64, &mut cm_px).unwrap();
        assert!(render_rig_asset(
            &cm_asset,
            &cm_eval,
            RigRenderOptions {
                color: None,
                filter: TextureFilter::Nearest,
            },
            &mut surf,
            &mut scratch
        ));
    }
    let red_count = cm_px
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[0] == 255 && p[2] == 0 && p[3] == 255)
        .count();
    assert_eq!(
        red_count,
        16 * 16,
        "Outer Mesh masked by smaller Composite must preserve outer screen_verts & UVs across all 16x16 pixels"
    );

    // 3. Hybrid Rig (`Mesh` + `VectorRef` with opacity) tiled rendering must match full-frame render!
    let vec_shape = IrNode::Shape(IrShape {
        geom: IrGeom::Path(vec![
            IrPathCmd::MoveTo(12.0, 12.0),
            IrPathCmd::LineTo(52.0, 12.0),
            IrPathCmd::LineTo(52.0, 52.0),
            IrPathCmd::LineTo(12.0, 52.0),
            IrPathCmd::Close,
        ]),
        fill: IrPaint::Solid(vecanim_ir::IrColor::Rgba(0x00FF_00FF)),
        fill_opacity: 1.0,
        fill_rule_evenodd: false,
        stroke: IrPaint::None,
        stroke_opacity: 1.0,
        stroke_width: 0.0,
        stroke_linecap: vecanim_ir::IrLineCap::Butt,
        stroke_linejoin: vecanim_ir::IrLineJoin::Miter,
        stroke_miterlimit: 4.0,
        stroke_dasharray: Vec::new(),
        stroke_dashoffset: 0.0,
        paint_order_stroke_first: false,
        transform: IDENTITY_TRANSFORM,
        opacity: 1.0,
        visible: true,
        clip_id: None,
        mask_id: None,
    });
    let hybrid_rig = IrRigScene {
        name: "HybridRig".into(),
        vector_scene: Some(IrScene {
            gradients: Vec::new(),
            clip_paths: Vec::new(),
            nodes: vec![vec_shape],
            masks: Vec::new(),
            root_children: 0..1,
            static_pose_time_ms: None,
            static_overrides: Vec::new(),
            tracks: Vec::new(),
        }),
        textures: vec![IrRigTexture {
            width: 2,
            height: 2,
            format: IrTextureFormat::Rgba8888,
            data: vec![255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255],
            palette: Vec::new(),
        }],
        nodes: vec![
            IrRigNode {
                id: 1,
                name: "BgMesh".into(),
                parent: None,
                translation: [0.0, 0.0],
                rotation: 0.0,
                scale: [1.0, 1.0],
                z_sort: 10.0,
                opacity: 1.0,
                visible: true,
                blend_mode: IrBlendMode::Normal,
                tint: [1.0, 1.0, 1.0],
                screen_tint: [0.0, 0.0, 0.0],
                masks: Vec::new(),
                kind: IrRigNodeKind::Mesh(IrRigMesh {
                    texture_id: 0,
                    origin: [0.0, 0.0],
                    verts: vec![
                        [0.0, 0.0],
                        [64.0, 0.0],
                        [0.0, 64.0],
                        [64.0, 64.0],
                        // Include an unreferenced extreme finite coordinate to test `floor_i32`/`ceil_i32` overflow guard!
                        [3.0e9, -3.0e9],
                    ],
                    uvs: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0], [0.0, 0.0]],
                    indices: vec![0, 1, 2, 1, 3, 2],
                }),
            },
            IrRigNode {
                id: 2,
                name: "FgVec".into(),
                parent: None,
                translation: [0.0, 0.0],
                rotation: 0.0,
                scale: [1.0, 1.0],
                z_sort: 0.0,
                opacity: 0.5,
                visible: true,
                blend_mode: IrBlendMode::Normal,
                tint: [1.0, 1.0, 1.0],
                screen_tint: [0.0, 0.0, 0.0],
                masks: vec![IrRigMaskRef {
                    source_node: 0,
                    mode: IrRigMaskMode::Mask,
                }],
                kind: IrRigNodeKind::VectorRef { scene_node: 0 },
            },
        ],
        params: Vec::new(),
        physics: Vec::new(),
    };
    bad_asset.payload = IrPayload::Rigged(Box::new(hybrid_rig));
    let hybrid_asset = bad_asset;
    let IrPayload::Rigged(ref hrig) = hybrid_asset.payload else {
        unreachable!();
    };
    let mut heval = EvaluatedRig::new();
    RigRuntime::new(hrig).eval_only(hrig, &mut heval);

    let mut full_hyb = vec![0u8; 64 * 64 * 4];
    {
        let mut s = Rgba8888Surface::new(64, 64, &mut full_hyb).unwrap();
        assert!(render_rig_asset(
            &hybrid_asset,
            &heval,
            RigRenderOptions::default(),
            &mut s,
            &mut scratch
        ));
    }
    // Center (32, 32) has 50% green over opaque red -> G around 128, R around 127!
    let hc = &full_hyb[(32 * 64 + 32) * 4..(32 * 64 + 32) * 4 + 4];
    assert!(
        (120..=135).contains(&hc[0]) && (120..=135).contains(&hc[1]) && hc[3] == 255,
        "Hybrid VectorRef opacity=0.5 over red mesh failed: {hc:?}"
    );

    let mut tiled_hyb = vec![0u8; 64 * 64 * 4];
    let mut hprep = PreparedRigFrame::new();
    assert!(hprep.prepare(&hybrid_asset, &heval, 64, 64));
    for bi in 0..4 {
        let band = &mut tiled_hyb[bi * 64 * 16 * 4..(bi + 1) * 64 * 16 * 4];
        let mut s = Rgba8888Surface::new(64, 16, band).unwrap();
        assert!(render_prepared_rig_tile(
            &hybrid_asset,
            &heval,
            &hprep,
            0,
            (bi * 16) as i32,
            RigRenderOptions::default(),
            &mut s,
            &mut scratch,
        ));
    }
    assert_eq!(
        tiled_hyb, full_hyb,
        "Hybrid VectorRef + extreme-coord Mesh 4-strip prepared render must match full frame"
    );

    // 4. `VectorSceneScratch` ABA protection when two same-length vector scenes share the exact same heap pointer!
    let mut vec_sc = VectorSceneScratch::new();
    let mut aba_rig = hrig.clone();
    aba_rig.nodes.remove(0); // pure vector rig (only FgVec)
    aba_rig.nodes[0].masks.clear();
    let mut aba_eval = EvaluatedRig::new();
    RigRuntime::new(&aba_rig).eval_only(&aba_rig, &mut aba_eval);
    let ptr_before = aba_rig.vector_scene.as_ref().unwrap().nodes.as_ptr();
    {
        let (ev1, _) =
            eval_vector_scene_with_bounds(&aba_rig, &aba_eval, [0.0, 0.0, 64.0, 64.0], true, &mut vec_sc)
                .unwrap();
        let IrNode::Shape(ref s1) = ev1.nodes[0] else {
            panic!("expected shape");
        };
        assert_eq!(s1.fill, IrPaint::Solid(vecanim_ir::IrColor::Rgba(0x00FF_00FF)));
    }
    // Mutate the shape's fill and geometry IN PLACE so `nodes.as_ptr()` and `nodes.len()` are identical!
    if let Some(IrNode::Shape(s)) = aba_rig.vector_scene.as_mut().and_then(|sc| sc.nodes.get_mut(0)) {
        s.fill = IrPaint::Solid(vecanim_ir::IrColor::Rgba(0x0000_FFFF));
        s.geom = IrGeom::Circle {
            cx: 32.0,
            cy: 32.0,
            r: 10.0,
        };
    }
    assert_eq!(aba_rig.vector_scene.as_ref().unwrap().nodes.as_ptr(), ptr_before);
    {
        let (ev2, _) =
            eval_vector_scene_with_bounds(&aba_rig, &aba_eval, [0.0, 0.0, 64.0, 64.0], true, &mut vec_sc)
                .unwrap();
        let IrNode::Shape(ref s2) = ev2.nodes[0] else {
            panic!("expected shape");
        };
        assert_eq!(
            s2.fill,
            IrPaint::Solid(vecanim_ir::IrColor::Rgba(0x0000_FFFF)),
            "VectorSceneScratch must detect same-pointer ABA geometry/paint change"
        );
        assert!(matches!(s2.geom, IrGeom::Circle { .. }));
    }

    // 5. `PreparedRigFrame::prepare` must reject malformed texture dimensions whose `data` is empty,
    //    and `rasterize_mesh_alpha_mask` must handle `width > i32::MAX` safely without panic.
    let mut bad_tex_asset = hybrid_asset.clone();
    if let IrPayload::Rigged(ref mut r) = bad_tex_asset.payload {
        r.textures[0].width = 16384;
        r.textures[0].height = 16384;
        r.textures[0].data.clear();
    }
    assert!(
        !hprep.prepare(&bad_tex_asset, &heval, 64, 64),
        "PreparedRigFrame::prepare must reject declared texture dimensions exceeding actual data bytes"
    );
    let mut tiny_mask = [0u8; 16];
    let dummy_tex = TextureView {
        width: 2,
        height: 2,
        format: IrTextureFormat::Rgba8888,
        data: &[255; 16],
        palette: &[],
    };
    rasterize_mesh_alpha_mask(
        &[[0.0, 0.0], [4.0, 0.0], [0.0, 4.0]],
        &[[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
        &[0, 1, 2],
        dummy_tex,
        1.0,
        u32::MAX,
        64,
        &mut tiny_mask,
    );

    // 6. `Nearest` Q16 tiled seam parity across 8 horizontal 128x16 strips on a sheared checkerboard mesh.
    let checker_png = make_png_rgba(32, 32, |x, y| {
        if ((x + y) & 1) == 0 {
            [255, 40, 40, 255]
        } else {
            [40, 220, 255, 255]
        }
    });
    let sheared_verts = json!([3.2, 1.7, 124.6, 5.3, 1.4, 122.9, 126.1, 126.4]);
    let checker_json = json!({
        "meta": { "name": "NearestTileParity" },
        "nodes": {
            "uuid": 1, "name": "Checker", "type": "Part", "enabled": true, "zsort": 0.0,
            "textures": [0],
            "mesh": { "verts": sheared_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
        },
        "param": []
    })
    .to_string();
    let ck_asset = compile_inochi2d_inp(
        &pack_inochi2d_inp(&checker_json, &[&checker_png]),
        RigCompileOptions {
            lz4_compress: false,
            view_box_override: Some([0.0, 0.0, 128.0, 128.0]),
            ..Default::default()
        },
    )
    .unwrap();
    let IrPayload::Rigged(ref ck_rig) = ck_asset.payload else {
        unreachable!();
    };
    let mut ck_eval = EvaluatedRig::new();
    RigRuntime::new(ck_rig).eval_only(ck_rig, &mut ck_eval);
    let near_opts = RigRenderOptions {
        color: None,
        filter: TextureFilter::Nearest,
    };
    let mut ck_full = vec![0u8; 128 * 128 * 4];
    {
        let mut s = Rgba8888Surface::new(128, 128, &mut ck_full).unwrap();
        assert!(render_rig_asset(&ck_asset, &ck_eval, near_opts, &mut s, &mut scratch));
    }
    let mut ck_tiled = vec![0u8; 128 * 128 * 4];
    for bi in 0..8 {
        let band = &mut ck_tiled[bi * 128 * 16 * 4..(bi + 1) * 128 * 16 * 4];
        let mut s = Rgba8888Surface::new(128, 16, band).unwrap();
        assert!(render_rig_asset_tile(
            &ck_asset,
            &ck_eval,
            128,
            128,
            0,
            (bi * 16) as i32,
            near_opts,
            &mut s,
            &mut scratch,
        ));
    }
    // Verify at most negligible boundary ties (0 mismatched pixels across the sheared Q16 scanlines).
    let seam_mismatches = ck_full
        .as_chunks::<4>()
        .0
        .iter()
        .zip(ck_tiled.as_chunks::<4>().0.iter())
        .filter(|(a, b)| a != b)
        .count();
    assert_eq!(
        seam_mismatches, 0,
        "Nearest Q16 tiled rendering must match full-frame rendering with zero scanline drift seams"
    );

    // 7. `cull_outside_viewbox` must preserve a mesh that enters the viewBox ONLY at an interior
    //    breakpoint (`axis_x = 0.5`) of a custom non-controller parameter while still culling
    //    truly unreachable off-screen meshes & their unused textures.
    let prop_verts = json!([16.0, 200.0, 48.0, 200.0, 16.0, 232.0, 48.0, 232.0]);
    let shoe_verts = json!([16.0, 500.0, 48.0, 500.0, 16.0, 532.0, 48.0, 532.0]);
    let green_png = solid_png(8, 8, [0, 255, 0, 255]);
    let cull_json = json!({
        "meta": { "name": "InteriorPoseCull" },
        "nodes": {
            "uuid": 1, "name": "Root", "type": "Node", "enabled": true,
            "children": [
                {
                    "uuid": 2, "name": "MidPoseProp", "type": "Part", "enabled": true, "zsort": 0.0,
                    "textures": [0],
                    "mesh": { "verts": prop_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                },
                {
                    "uuid": 3, "name": "UnreachableShoe", "type": "Part", "enabled": true, "zsort": 5.0,
                    "textures": [1],
                    "mesh": { "verts": shoe_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                }
            ]
        },
        "param": [
            {
                "uuid": 100, "name": "Prop::PopUp", "is_vec2": false,
                "min": [0.0, 0.0], "max": [1.0, 0.0], "defaults": [0.0, 0.0],
                "axis_points": [[0.0, 0.5, 1.0]],
                "bindings": [
                    {
                        "node": 2,
                        "param_name": "transform.t.y",
                        "values": [[0.0], [-184.0], [0.0]]
                    }
                ]
            }
        ]
    })
    .to_string();
    let culled_asset = compile_inochi2d_inp(
        &pack_inochi2d_inp(&cull_json, &[&green_png, &red_png]),
        RigCompileOptions {
            lz4_compress: false,
            view_box_override: Some([0.0, 0.0, 64.0, 64.0]),
            cull_outside_viewbox: true,
            ..Default::default()
        },
    )
    .unwrap();
    let IrPayload::Rigged(ref crig2) = culled_asset.payload else {
        unreachable!();
    };
    assert_eq!(
        crig2.textures.len(),
        1,
        "UnreachableShoe texture must be culled while MidPoseProp texture is retained"
    );
    let mut crt2 = RigRuntime::new(crig2);
    let mut cev2 = EvaluatedRig::new();
    assert!(crt2.set_param_by_name(crig2, "Prop::PopUp", 0.5, 0.0));
    crt2.eval_only(crig2, &mut cev2);
    let mut cpx2 = vec![0u8; 64 * 64 * 4];
    {
        let mut s = Rgba8888Surface::new(64, 64, &mut cpx2).unwrap();
        assert!(render_rig_asset(
            &culled_asset,
            &cev2,
            RigRenderOptions::default(),
            &mut s,
            &mut scratch
        ));
    }
    assert_eq!(
        &cpx2[(32 * 64 + 32) * 4..(32 * 64 + 32) * 4 + 4],
        &[0, 255, 0, 255],
        "MidPoseProp entering viewBox at interior breakpoint 0.5 must render visibly"
    );
}

#[test]
fn rig_joint_review_round3_rot_cull_composite_mask_cache_digest_tint_instancing_q16_seams_and_i32_min() {
    use vecanim_ir::{
        AssetFlags, IDENTITY_TRANSFORM, IrBlendMode, IrColor, IrGeom, IrGroup, IrLineCap, IrLineJoin, IrNode,
        IrPaint, IrRigNode, IrRigNodeKind, IrRigScene, IrScene, IrShape,
    };
    use vecanim_mesh::{PreparedRigFrame, render_prepared_rig_tile, render_rig_asset_tile};
    use vecanim_rig::{VectorSceneScratch, eval_vector_scene_with_bounds};

    let mut scratch = RigRenderScratch::new();
    let quad_uvs = json!([0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0]);
    let quad_idx = json!([0, 1, 2, 1, 3, 2]);

    // 1. [High 4] Linear `TransformRotZ` sweeping from `-pi/2` (above viewBox) through `0`
    //    (center of viewBox) to `+pi/2` (below viewBox) with `cull_outside_viewbox: true`
    //    must retain the rotating mesh, AND multi-parameter rotation + translation coupling must
    //    also be retained while unreachable off-screen parts still cull.
    let green_png = solid_png(8, 8, [0, 255, 0, 255]);
    let blue_png = solid_png(8, 8, [0, 128, 255, 255]);
    let red_png = solid_png(8, 8, [255, 0, 0, 255]);
    let arm_verts = json!([60.0, -6.0, 80.0, -6.0, 60.0, 6.0, 80.0, 6.0]);
    let ext_verts = json!([4.0, -6.0, 16.0, -6.0, 4.0, 6.0, 16.0, 6.0]);
    let far_verts = json!([0.0, 400.0, 16.0, 400.0, 0.0, 416.0, 16.0, 416.0]);
    let half_pi = core::f32::consts::FRAC_PI_2;
    let rot_cull_json = json!({
        "meta": { "name": "RotationalCull" },
        "nodes": {
            "uuid": 1, "name": "Root", "type": "Node", "enabled": true,
            "children": [
                {
                    "uuid": 10, "name": "Shoulder", "type": "Node", "enabled": true,
                    "transform": { "trans": [-10.0, 50.0, 0.0], "rot": [0.0, 0.0, 0.0], "scale": [1.0, 1.0] },
                    "children": [
                        {
                            "uuid": 11, "name": "SwingArm", "type": "Part", "enabled": true, "zsort": 0.0,
                            "textures": [0],
                            "mesh": { "verts": arm_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                        }
                    ]
                },
                {
                    "uuid": 20, "name": "CoupledPivot", "type": "Node", "enabled": true,
                    "transform": { "trans": [-20.0, 50.0, 0.0], "rot": [0.0, 0.0, -half_pi], "scale": [1.0, 1.0] },
                    "children": [
                        {
                            "uuid": 21, "name": "ExtendPart", "type": "Part", "enabled": true, "zsort": 1.0,
                            "textures": [1],
                            "mesh": { "verts": ext_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                        }
                    ]
                },
                {
                    "uuid": 30, "name": "FarShoe", "type": "Part", "enabled": true, "zsort": 2.0,
                    "textures": [2],
                    "mesh": { "verts": far_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                }
            ]
        },
        "param": [
            {
                "uuid": 100, "name": "Arm::Swing", "is_vec2": false,
                "min": [0.0, 0.0], "max": [1.0, 0.0], "defaults": [0.0, 0.0],
                "axis_points": [[0.0, 1.0]],
                "bindings": [
                    { "node": 10, "param_name": "transform.r.z", "values": [[-half_pi], [half_pi]] }
                ]
            },
            {
                "uuid": 101, "name": "Coupled::Rot", "is_vec2": false,
                "min": [0.0, 0.0], "max": [1.0, 0.0], "defaults": [0.0, 0.0],
                "axis_points": [[0.0, 1.0]],
                "bindings": [
                    { "node": 20, "param_name": "transform.r.z", "values": [[0.0], [half_pi]] }
                ]
            },
            {
                "uuid": 102, "name": "Coupled::Extend", "is_vec2": false,
                "min": [0.0, 0.0], "max": [1.0, 0.0], "defaults": [0.0, 0.0],
                "axis_points": [[0.0, 1.0]],
                "bindings": [
                    { "node": 21, "param_name": "transform.t.x", "values": [[0.0], [60.0]] }
                ]
            }
        ]
    })
    .to_string();
    let rot_asset = compile_inochi2d_inp(
        &pack_inochi2d_inp(&rot_cull_json, &[&green_png, &blue_png, &red_png]),
        RigCompileOptions {
            lz4_compress: false,
            view_box_override: Some([0.0, 0.0, 100.0, 100.0]),
            cull_outside_viewbox: true,
            ..Default::default()
        },
    )
    .unwrap();
    let IrPayload::Rigged(ref rrig) = rot_asset.payload else {
        unreachable!();
    };
    assert_eq!(
        rrig.textures.len(),
        2,
        "SwingArm and ExtendPart textures must be preserved while FarShoe is culled"
    );
    let mut rrt = RigRuntime::new(rrig);
    let mut rev = EvaluatedRig::new();
    assert!(rrt.set_param_by_name(rrig, "Arm::Swing", 0.5, 0.0));
    assert!(rrt.set_param_by_name(rrig, "Coupled::Rot", 1.0, 0.0));
    assert!(rrt.set_param_by_name(rrig, "Coupled::Extend", 1.0, 0.0));
    rrt.eval_only(rrig, &mut rev);
    let mut rpx = vec![0u8; 100 * 100 * 4];
    {
        let mut s = Rgba8888Surface::new(100, 100, &mut rpx).unwrap();
        assert!(render_rig_asset(
            &rot_asset,
            &rev,
            RigRenderOptions::default(),
            &mut s,
            &mut scratch
        ));
    }
    assert_eq!(
        &rpx[(50 * 100 + 60) * 4..(50 * 100 + 60) * 4 + 4],
        &[0, 255, 0, 255],
        "SwingArm at u=0.5 (rot=0) must render green at (60, 50)"
    );
    assert_eq!(
        &rpx[(50 * 100 + 48) * 4..(50 * 100 + 48) * 4 + 4],
        &[0, 128, 255, 255],
        "Coupled rotating+extending part must render blue at (48, 50)"
    );

    // 2. [High 5] Single-mesh strip-mask cache must not serve overwritten inner mask buffer after
    //    evaluating a `Composite` mask whose child uses a different single-mesh mask.
    let left_mask_png = make_png_rgba(64, 64, |x, _| {
        if x < 24 {
            [255, 255, 255, 255]
        } else {
            [0, 0, 0, 0]
        }
    });
    let right_mask_png = make_png_rgba(64, 64, |x, _| {
        if x >= 40 {
            [255, 255, 255, 255]
        } else {
            [0, 0, 0, 0]
        }
    });
    let full_quad = json!([0.0, 0.0, 64.0, 0.0, 0.0, 64.0, 64.0, 64.0]);
    let top_quad = json!([0.0, 0.0, 64.0, 0.0, 0.0, 32.0, 64.0, 32.0]);
    let bot_quad = json!([0.0, 32.0, 64.0, 32.0, 0.0, 64.0, 64.0, 64.0]);
    let cache_json = json!({
        "meta": { "name": "NestedCompositeMaskCache" },
        "nodes": {
            "uuid": 1, "name": "Root", "type": "Node", "enabled": true,
            "children": [
                {
                    "uuid": 10, "name": "MaskLeft", "type": "Part", "enabled": false, "zsort": 100.0,
                    "textures": [0],
                    "mesh": { "verts": full_quad, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                },
                {
                    "uuid": 11, "name": "MaskRight", "type": "Part", "enabled": false, "zsort": 99.0,
                    "textures": [1],
                    "mesh": { "verts": full_quad, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                },
                {
                    "uuid": 12, "name": "CompMask", "type": "Composite", "enabled": false, "zsort": 98.0,
                    "children": [
                        {
                            "uuid": 13, "name": "CompChild", "type": "Part", "enabled": true, "zsort": 0.0,
                            "textures": [2],
                            "masks": [{ "source": 11, "mode": "Mask" }],
                            "mesh": { "verts": full_quad, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                        }
                    ]
                },
                {
                    "uuid": 20, "name": "FirstTopLeft", "type": "Part", "enabled": true, "zsort": 30.0,
                    "textures": [2],
                    "masks": [{ "source": 10, "mode": "Mask" }],
                    "mesh": { "verts": top_quad, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                },
                {
                    "uuid": 21, "name": "MidViaCompMask", "type": "Part", "enabled": true, "zsort": 20.0,
                    "textures": [3],
                    "masks": [{ "source": 12, "mode": "Mask" }],
                    "mesh": { "verts": full_quad, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                },
                {
                    "uuid": 22, "name": "SecondBotLeft", "type": "Part", "enabled": true, "zsort": 10.0,
                    "textures": [4],
                    "masks": [{ "source": 10, "mode": "Mask" }],
                    "mesh": { "verts": bot_quad, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                }
            ]
        },
        "param": []
    })
    .to_string();
    let cache_asset = compile_inochi2d_inp(
        &pack_inochi2d_inp(&cache_json, &[&left_mask_png, &right_mask_png, &green_png, &blue_png, &red_png]),
        RigCompileOptions {
            lz4_compress: false,
            view_box_override: Some([0.0, 0.0, 64.0, 64.0]),
            ..Default::default()
        },
    )
    .unwrap();
    let IrPayload::Rigged(ref cache_rig) = cache_asset.payload else {
        unreachable!();
    };
    let mut cache_ev = EvaluatedRig::new();
    RigRuntime::new(cache_rig).eval_only(cache_rig, &mut cache_ev);
    let mut ref_px = vec![0u8; 64 * 64 * 4];
    {
        let mut s = Rgba8888Surface::new(64, 64, &mut ref_px).unwrap();
        assert!(render_rig_asset(
            &cache_asset,
            &cache_ev,
            RigRenderOptions::default(),
            &mut s,
            &mut scratch
        ));
    }
    let mut prep_frame = PreparedRigFrame::new();
    assert!(prep_frame.prepare(&cache_asset, &cache_ev, 64, 64));
    let mut prep_px = vec![0u8; 64 * 64 * 4];
    {
        let mut s = Rgba8888Surface::new(64, 64, &mut prep_px).unwrap();
        assert!(render_prepared_rig_tile(
            &cache_asset,
            &cache_ev,
            &prep_frame,
            0,
            0,
            RigRenderOptions::default(),
            &mut s,
            &mut scratch,
        ));
    }
    assert_eq!(
        prep_px, ref_px,
        "PreparedRigFrame after nested Composite mask must match non-prepared render bit-for-bit"
    );
    assert_eq!(
        &prep_px[(48 * 64 + 12) * 4..(48 * 64 + 12) * 4 + 4],
        &[255, 0, 0, 255],
        "SecondBotLeft must be masked by MaskLeft (x<24), not corrupted by MaskRight"
    );

    // 3. [High 1] Extreme `i32::MIN` and `i32::MAX` tile offsets must never overflow or panic.
    let mut guard_tile = vec![0xAAu8; 16 * 16 * 4];
    for &(tx, ty) in &[
        (i32::MIN, 0),
        (0, i32::MIN),
        (i32::MIN, i32::MIN),
        (i32::MAX - 8, i32::MAX - 8),
    ] {
        let mut s = Rgba8888Surface::new(16, 16, &mut guard_tile).unwrap();
        assert!(render_prepared_rig_tile(
            &cache_asset,
            &cache_ev,
            &prep_frame,
            tx,
            ty,
            RigRenderOptions::default(),
            &mut s,
            &mut scratch,
        ));
        assert!(render_rig_asset_tile(
            &cache_asset,
            &cache_ev,
            64,
            64,
            tx,
            ty,
            RigRenderOptions::default(),
            &mut s,
            &mut scratch,
        ));
    }
    assert!(
        guard_tile.iter().all(|&b| b == 0xAA),
        "out-of-bounds i32::MIN/MAX tiles must leave destination buffer untouched"
    );

    // 4. [High 7] `VectorSceneScratch` reuse must detect mutations to `stroke_dasharray`,
    //    `stroke_linecap`, and `IrShape.opacity` at the same `Vec<IrNode>` heap address.
    let stroke_vb = [0.0, 0.0, 64.0, 64.0];
    let mut stroke_rig = IrRigScene {
        name: "stroke_digest".into(),
        nodes: vec![IrRigNode {
            id: 1,
            name: "line".into(),
            parent: None,
            translation: [0.0, 0.0],
            rotation: 0.0,
            scale: [1.0, 1.0],
            z_sort: 0.0,
            opacity: 1.0,
            visible: true,
            blend_mode: IrBlendMode::Normal,
            tint: [1.0, 1.0, 1.0],
            screen_tint: [0.0, 0.0, 0.0],
            masks: Vec::new(),
            kind: IrRigNodeKind::VectorRef { scene_node: 0 },
        }],
        params: Vec::new(),
        physics: Vec::new(),
        textures: Vec::new(),
        vector_scene: Some(IrScene {
            gradients: Vec::new(),
            clip_paths: Vec::new(),
            masks: Vec::new(),
            nodes: vec![IrNode::Shape(IrShape {
                geom: IrGeom::Line {
                    x1: 8.0,
                    y1: 32.0,
                    x2: 56.0,
                    y2: 32.0,
                },
                fill: IrPaint::None,
                fill_opacity: 1.0,
                fill_rule_evenodd: false,
                stroke: IrPaint::Solid(IrColor::Rgba(0xFF00_00FF)),
                stroke_opacity: 1.0,
                stroke_width: 8.0,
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
            })],
            root_children: 0..1,
            static_pose_time_ms: None,
            static_overrides: Vec::new(),
            tracks: Vec::new(),
        }),
    };
    let mut s_eval = EvaluatedRig::new();
    RigRuntime::new(&stroke_rig).eval_only(&stroke_rig, &mut s_eval);
    let mut vsc = VectorSceneScratch::new();
    {
        let (ev1, _) =
            eval_vector_scene_with_bounds(&stroke_rig, &s_eval, stroke_vb, true, &mut vsc).unwrap();
        let IrNode::Shape(ref sh1) = ev1.nodes[0] else {
            unreachable!();
        };
        assert!(sh1.stroke_dasharray.is_empty());
        assert_eq!(sh1.stroke_linecap, IrLineCap::Butt);
    }
    if let Some(ref mut vs) = stroke_rig.vector_scene
        && let IrNode::Shape(ref mut sh) = vs.nodes[0]
    {
        sh.stroke_dasharray = vec![4.0, 12.0];
        sh.stroke_linecap = IrLineCap::Round;
    }
    {
        let (ev2, _) =
            eval_vector_scene_with_bounds(&stroke_rig, &s_eval, stroke_vb, true, &mut vsc).unwrap();
        let IrNode::Shape(ref sh2) = ev2.nodes[0] else {
            unreachable!();
        };
        assert_eq!(sh2.stroke_dasharray, vec![4.0, 12.0]);
        assert_eq!(sh2.stroke_linecap, IrLineCap::Round);
    }

    // 5. [High 8] Pure-vector rig with per-node `tint` AND an unbound `root_children` entry must
    //    apply `tint` and skip the unbound root child in both `render_rig_asset` and `PreparedRigFrame`.
    let tinted_vec_rig = IrRigScene {
        name: "tinted_vec".into(),
        nodes: vec![IrRigNode {
            id: 1,
            name: "tinted_box".into(),
            parent: None,
            translation: [0.0, 0.0],
            rotation: 0.0,
            scale: [1.0, 1.0],
            z_sort: 0.0,
            opacity: 1.0,
            visible: true,
            blend_mode: IrBlendMode::Normal,
            tint: [1.0, 0.0, 0.0],
            screen_tint: [0.0, 0.0, 0.0],
            masks: Vec::new(),
            kind: IrRigNodeKind::VectorRef { scene_node: 0 },
        }],
        params: Vec::new(),
        physics: Vec::new(),
        textures: Vec::new(),
        vector_scene: Some(IrScene {
            gradients: Vec::new(),
            clip_paths: Vec::new(),
            masks: Vec::new(),
            nodes: vec![
                IrNode::Shape(IrShape {
                    geom: IrGeom::Rect {
                        x: 4.0,
                        y: 4.0,
                        w: 24.0,
                        h: 24.0,
                        rx: 0.0,
                        ry: 0.0,
                    },
                    fill: IrPaint::Solid(IrColor::Rgba(0xFFFF_FFFF)),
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
                IrNode::Shape(IrShape {
                    geom: IrGeom::Rect {
                        x: 36.0,
                        y: 36.0,
                        w: 24.0,
                        h: 24.0,
                        rx: 0.0,
                        ry: 0.0,
                    },
                    fill: IrPaint::Solid(IrColor::Rgba(0x00FF_00FF)),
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
            ],
            root_children: 0..2,
            static_pose_time_ms: None,
            static_overrides: Vec::new(),
            tracks: Vec::new(),
        }),
    };
    let tinted_asset = CompiledAsset {
        flags: AssetFlags(AssetFlags::RIGGED),
        view_box: [0.0, 0.0, 64.0, 64.0],
        width: Some(64.0),
        height: Some(64.0),
        anim: None,
        payload: IrPayload::Rigged(Box::new(tinted_vec_rig)),
    };
    let IrPayload::Rigged(ref tv_rig) = tinted_asset.payload else {
        unreachable!();
    };
    let mut tv_eval = EvaluatedRig::new();
    RigRuntime::new(tv_rig).eval_only(tv_rig, &mut tv_eval);
    let mut tv_px = vec![0u8; 64 * 64 * 4];
    {
        let mut s = Rgba8888Surface::new(64, 64, &mut tv_px).unwrap();
        assert!(render_rig_asset(
            &tinted_asset,
            &tv_eval,
            RigRenderOptions::default(),
            &mut s,
            &mut scratch
        ));
    }
    assert_eq!(
        &tv_px[(16 * 64 + 16) * 4..(16 * 64 + 16) * 4 + 4],
        &[255, 0, 0, 255],
        "pure-vector VectorRef tint [1,0,0] must tint white rect to red"
    );
    assert_eq!(tv_px[(48 * 64 + 48) * 4 + 3], 0, "unbound root_children[1] must NOT be drawn");

    // 6. [High 9] Two `VectorRef` rig nodes referencing the same SVG layer name in `compile_vector_rig`
    //    AND two `VectorRef`s sharing `scene_node: 0` in a hand-built `IrRigScene` must render both
    //    instances independently without compounding transforms.
    let star_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
        <rect x="0" y="24" width="16" height="16" fill="#00ff80"/>
    </svg>"##;
    let unused_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
        <rect x="0" y="0" width="64" height="64" fill="#ff00ff"/>
    </svg>"##;
    let shared_layer_json = json!({
        "name": "SharedLayerInstances",
        "nodes": [
            { "name": "StarLeft", "layer": "star", "translation": [8.0, 0.0], "z_sort": 1.0 },
            { "name": "StarRight", "layer": "star", "translation": [40.0, 0.0], "z_sort": 0.0 }
        ],
        "params": []
    })
    .to_string();
    let shared_asset = compile_vector_rig(
        &[("star", star_svg), ("unused_bg", unused_svg)],
        [0.0, 0.0, 64.0, 64.0],
        &shared_layer_json,
        RigCompileOptions::default(),
    )
    .unwrap();
    let IrPayload::Rigged(ref sh_rig) = shared_asset.payload else {
        unreachable!();
    };
    let mut sh_ev = EvaluatedRig::new();
    RigRuntime::new(sh_rig).eval_only(sh_rig, &mut sh_ev);
    let mut sh_px = vec![0u8; 64 * 64 * 4];
    {
        let mut s = Rgba8888Surface::new(64, 64, &mut sh_px).unwrap();
        assert!(render_rig_asset(
            &shared_asset,
            &sh_ev,
            RigRenderOptions::default(),
            &mut s,
            &mut scratch
        ));
    }
    assert_eq!(&sh_px[(32 * 64 + 16) * 4..(32 * 64 + 16) * 4 + 4], &[0, 255, 128, 255]);
    assert_eq!(&sh_px[(32 * 64 + 48) * 4..(32 * 64 + 48) * 4 + 4], &[0, 255, 128, 255]);
    assert_eq!(sh_px[(8 * 64 + 32) * 4 + 3], 0, "unused_bg layer must not render");

    // Also verify hand-built `IrRigScene` where two `VectorRef`s share `scene_node: 0`.
    let raw_shared_rig = IrRigScene {
        name: "raw_shared".into(),
        nodes: vec![
            IrRigNode {
                id: 1,
                name: "left".into(),
                parent: None,
                translation: [8.0, 0.0],
                rotation: 0.0,
                scale: [1.0, 1.0],
                z_sort: 1.0,
                opacity: 1.0,
                visible: true,
                blend_mode: IrBlendMode::Normal,
                tint: [1.0, 1.0, 1.0],
                screen_tint: [0.0, 0.0, 0.0],
                masks: Vec::new(),
                kind: IrRigNodeKind::VectorRef { scene_node: 0 },
            },
            IrRigNode {
                id: 2,
                name: "right".into(),
                parent: None,
                translation: [40.0, 0.0],
                rotation: 0.0,
                scale: [1.0, 1.0],
                z_sort: 0.0,
                opacity: 1.0,
                visible: true,
                blend_mode: IrBlendMode::Normal,
                tint: [1.0, 1.0, 1.0],
                screen_tint: [0.0, 0.0, 0.0],
                masks: Vec::new(),
                kind: IrRigNodeKind::VectorRef { scene_node: 0 },
            },
        ],
        params: Vec::new(),
        physics: Vec::new(),
        textures: Vec::new(),
        vector_scene: Some(IrScene {
            gradients: Vec::new(),
            clip_paths: Vec::new(),
            masks: Vec::new(),
            nodes: vec![
                IrNode::Group(IrGroup {
                    transform: IDENTITY_TRANSFORM,
                    opacity: 1.0,
                    visible: true,
                    clip_id: None,
                    mask_id: None,
                    children: 1..2,
                }),
                IrNode::Shape(IrShape {
                    geom: IrGeom::Rect {
                        x: 0.0,
                        y: 24.0,
                        w: 16.0,
                        h: 16.0,
                        rx: 0.0,
                        ry: 0.0,
                    },
                    fill: IrPaint::Solid(IrColor::Rgba(0x00FF_80FF)),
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
            ],
            root_children: 0..1,
            static_pose_time_ms: None,
            static_overrides: Vec::new(),
            tracks: Vec::new(),
        }),
    };
    let raw_shared_asset = CompiledAsset {
        flags: AssetFlags(AssetFlags::RIGGED),
        view_box: [0.0, 0.0, 64.0, 64.0],
        width: Some(64.0),
        height: Some(64.0),
        anim: None,
        payload: IrPayload::Rigged(Box::new(raw_shared_rig)),
    };
    let IrPayload::Rigged(ref rsh_rig) = raw_shared_asset.payload else {
        unreachable!();
    };
    let mut rsh_ev = EvaluatedRig::new();
    RigRuntime::new(rsh_rig).eval_only(rsh_rig, &mut rsh_ev);
    let mut rsh_px = vec![0u8; 64 * 64 * 4];
    {
        let mut s = Rgba8888Surface::new(64, 64, &mut rsh_px).unwrap();
        assert!(render_rig_asset(
            &raw_shared_asset,
            &rsh_ev,
            RigRenderOptions::default(),
            &mut s,
            &mut scratch
        ));
    }
    assert_eq!(
        rsh_px, sh_px,
        "hand-built shared scene_node VectorRefs must match independent instances"
    );

    // 7. [High 10] 2D horizontal + vertical tiling (`tile_x > 0`, `tile_y > 0`) under
    //    `TextureFilter::Nearest` (Q16 fixed-point sampling) must match full-frame rendering
    //    bit-for-bit across odd/non-power-of-two tile boundaries (`19x17`, `23x29`, `31x31`).
    let checker_png = make_png_rgba(64, 64, |x, y| {
        [
            ((x.wrapping_mul(73) ^ y.wrapping_mul(31)) & 0xFF) as u8,
            ((x.wrapping_mul(19) + y.wrapping_mul(97)) & 0xFF) as u8,
            (((x ^ y).wrapping_mul(151)) & 0xFF) as u8,
            255,
        ]
    });
    let mask_circle_png = circle_png(64, 0.92, [255, 255, 255, 255]);
    let skewed_verts = json!([2.35, 3.15, 95.8, 7.6, 5.4, 91.25, 96.7, 95.9]);
    let seam_json = json!({
        "meta": { "name": "NearestQ16TileSeams" },
        "nodes": {
            "uuid": 1, "name": "Root", "type": "Node", "enabled": true,
            "children": [
                {
                    "uuid": 10, "name": "MaskDisc", "type": "Part", "enabled": false, "zsort": 10.0,
                    "textures": [1],
                    "mesh": { "verts": skewed_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                },
                {
                    "uuid": 11, "name": "BgMesh", "type": "Part", "enabled": true, "zsort": 5.0,
                    "textures": [0],
                    "mesh": { "verts": skewed_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                },
                {
                    "uuid": 12, "name": "MaskedMesh", "type": "Part", "enabled": true, "zsort": 1.0,
                    "textures": [0],
                    "masks": [{ "source": 10, "mode": "Mask" }],
                    "transform": { "trans": [1.3, -0.7, 0.0], "rot": [0.0, 0.0, 0.08], "scale": [0.95, 0.95] },
                    "mesh": { "verts": skewed_verts, "uvs": quad_uvs, "indices": quad_idx, "origin": [0.0, 0.0] }
                }
            ]
        },
        "param": []
    })
    .to_string();
    let seam_asset = compile_inochi2d_inp(
        &pack_inochi2d_inp(&seam_json, &[&checker_png, &mask_circle_png]),
        RigCompileOptions {
            lz4_compress: false,
            view_box_override: Some([0.0, 0.0, 99.0, 99.0]),
            ..Default::default()
        },
    )
    .unwrap();
    let IrPayload::Rigged(ref seam_rig) = seam_asset.payload else {
        unreachable!();
    };
    let mut seam_ev = EvaluatedRig::new();
    RigRuntime::new(seam_rig).eval_only(seam_rig, &mut seam_ev);
    let nearest_opts = RigRenderOptions {
        color: None,
        filter: TextureFilter::Nearest,
    };
    for (fw, fh, tw, th) in [(99u32, 99u32, 19u32, 17u32), (65, 65, 23, 29), (63, 63, 31, 31)] {
        let mut full_px = vec![0u8; (fw * fh * 4) as usize];
        {
            let mut s = Rgba8888Surface::new(fw, fh, &mut full_px).unwrap();
            assert!(render_rig_asset(&seam_asset, &seam_ev, nearest_opts, &mut s, &mut scratch));
        }
        let mut prep_seam = PreparedRigFrame::new();
        assert!(prep_seam.prepare(&seam_asset, &seam_ev, fw, fh));

        let mut tiled_prep_px = vec![0u8; (fw * fh * 4) as usize];
        let mut tiled_direct_px = vec![0u8; (fw * fh * 4) as usize];
        let mut ty = 0u32;
        while ty < fh {
            let cur_h = th.min(fh - ty);
            let mut tx = 0u32;
            while tx < fw {
                let cur_w = tw.min(fw - tx);
                let mut tbuf_p = vec![0u8; (cur_w * cur_h * 4) as usize];
                let mut tbuf_d = vec![0u8; (cur_w * cur_h * 4) as usize];
                {
                    let mut sp = Rgba8888Surface::new(cur_w, cur_h, &mut tbuf_p).unwrap();
                    assert!(render_prepared_rig_tile(
                        &seam_asset,
                        &seam_ev,
                        &prep_seam,
                        tx as i32,
                        ty as i32,
                        nearest_opts,
                        &mut sp,
                        &mut scratch,
                    ));
                    let mut sd = Rgba8888Surface::new(cur_w, cur_h, &mut tbuf_d).unwrap();
                    assert!(render_rig_asset_tile(
                        &seam_asset,
                        &seam_ev,
                        fw,
                        fh,
                        tx as i32,
                        ty as i32,
                        nearest_opts,
                        &mut sd,
                        &mut scratch,
                    ));
                }
                for ly in 0..cur_h {
                    let dst_off = (((ty + ly) * fw + tx) * 4) as usize;
                    let src_off = ((ly * cur_w) * 4) as usize;
                    let row_bytes = (cur_w * 4) as usize;
                    tiled_prep_px[dst_off..dst_off + row_bytes]
                        .copy_from_slice(&tbuf_p[src_off..src_off + row_bytes]);
                    tiled_direct_px[dst_off..dst_off + row_bytes]
                        .copy_from_slice(&tbuf_d[src_off..src_off + row_bytes]);
                }
                tx += cur_w;
            }
            ty += cur_h;
        }
        assert_eq!(
            tiled_prep_px, full_px,
            "PreparedRigFrame Nearest Q16 2D tiling ({fw}x{fh} in {tw}x{th} tiles) must have 0 seam diffs"
        );
        assert_eq!(
            tiled_direct_px, full_px,
            "render_rig_asset_tile Nearest Q16 2D tiling ({fw}x{fh} in {tw}x{th} tiles) must have 0 seam diffs"
        );
    }
}
