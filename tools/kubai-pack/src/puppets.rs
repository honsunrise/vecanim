//! Generates two high-craft interactive 2D puppets compiled into standard `VA01` `.va`:
//! - **Route A (`puppet_vector.va`)**: Original anime character ("Sora") designed via Nano Banana
//!   concept art & artist-split Live2D layers, compiled into 17 semantic cel-shaded Bézier SVG
//!   layers + Rig JSON (`compile_vector_rig_to_bytes`, 0 bitmap textures), featuring 2.5D head
//!   yaw/pitch parallax, eye sclera/iris/lash separation, blink, mouth lip-sync, breathing,
//!   3x3 `WarpGrid` hair flex, and `SpringPendulum` hair & ahoge physics.
//! - **Route B (`puppet_mesh.va`)**: Real open-source **Inochi2D** model **Aka** (Design & Rigging
//!   by `seagetch`, licensed under **CC-BY 4.0**, from `Inochi2D/example-models`) compiled directly
//!   from `Aka.inx` via `compile_inochi2d_inp_to_bytes` with 76 RLE-TGA textured ArtMeshes,
//!   `Composite` eye (`ClipToLower`) & hair-shadow (`Multiply`) groups, clipping masks, and 19
//!   `SimplePhysics` chains.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use vecanim::{CompiledAsset, Rgba8888Surface, unpremultiply_rgba_slice};
use vecanim_compiler::{RigCompileOptions, compile_inochi2d_inp_to_bytes, encode_rgba_png};
use vecanim_ir::{IrPayload, IrTextureFormat};
use vecanim_mesh::{RigRenderOptions, RigRenderScratch, TextureFilter, render_rig_asset};
use vecanim_rig::RigRuntime;

pub struct GeneratedPuppets {
    pub vector_site_bytes: usize,
    pub mesh_site_bytes: usize,
    pub vector_tab5_bytes: usize,
    pub mesh_tab5_bytes: usize,
}

fn find_sora_layers_dir() -> Option<PathBuf> {
    if let Ok(p) = env::var("SORA_LAYERS_DIR") {
        let pb = PathBuf::from(p);
        if pb.join("concept.png").is_file() {
            return Some(pb);
        }
    }
    let candidates = [
        PathBuf::from("tools/kubai-pack/assets/sora_layers"),
        PathBuf::from("../../tools/kubai-pack/assets/sora_layers"),
        PathBuf::from(
            "/Users/honsunrise/.gemini/antigravity/brain/db893b45-624b-4f56-ab34-cdfbda23f409/scratch/sora_layers",
        ),
    ];
    candidates.into_iter().find(|p| p.join("concept.png").is_file())
}

fn find_aka_inx() -> Option<PathBuf> {
    if let Ok(p) = env::var("AKA_INX") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    let candidates = [
        PathBuf::from("tools/kubai-pack/assets/Aka.inx"),
        PathBuf::from("../../tools/kubai-pack/assets/Aka.inx"),
        PathBuf::from(
            "/Users/honsunrise/.gemini/antigravity/brain/db893b45-624b-4f56-ab34-cdfbda23f409/scratch/Aka.inx",
        ),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

pub fn generate_puppets(site_va_dir: &Path, tab5_va_dir: &Path) -> GeneratedPuppets {
    let preview_dir = env::var("PUPPET_PREVIEW_DIR").ok().map(PathBuf::from);
    if let Some(ref dir) = preview_dir {
        let _ = fs::create_dir_all(dir);
    }

    // Route A: Compile Nano Banana artist-split 19-layer cel-vector Sora when layer PNGs exist;
    // otherwise reuse existing compiled `puppet_vector.va` so offline builds still work.
    let (vec_site_bytes, vec_tab5_bytes) = if let Some(layers_dir) = find_sora_layers_dir() {
        let vec_site = crate::sora_builder::build_sora_from_layers(&layers_dir, preview_dir.as_deref());
        verify_rig_va("puppet_vector(Sora site)", &vec_site);
        let vec_tab5 = crate::sora_builder::build_sora_from_layers_ex(&layers_dir, None, true);
        verify_rig_va("puppet_vector(Sora Tab5 compact)", &vec_tab5);
        if let Some(ref dir) = preview_dir {
            render_preview_sheet(&vec_site, &dir.join("sora_vector_preview.png"), 384);
            render_preview_sheet(&vec_tab5, &dir.join("sora_vector_tab5_preview.png"), 448);
        }
        (vec_site, vec_tab5)
    } else {
        let existing_site = fs::read(site_va_dir.join("puppet_vector.va"))
            .expect("Set SORA_LAYERS_DIR=/path/to/sora_layers or keep precompiled puppet_vector.va");
        let existing_tab5 =
            fs::read(tab5_va_dir.join("puppet_vector.va")).unwrap_or_else(|_| existing_site.clone());
        verify_rig_va("puppet_vector(existing site)", &existing_site);
        verify_rig_va("puppet_vector(existing tab5)", &existing_tab5);
        (existing_site, existing_tab5)
    };

    // Route B: Compile real Inochi2D `Aka.inx` (CC-BY 4.0 by seagetch) if available;
    // otherwise reuse existing compiled `puppet_mesh.va` files so offline builds still work.
    let (mesh_site_bytes, mesh_tab5_bytes, inp_len) = if let Some(aka_path) = find_aka_inx() {
        let inp_bytes =
            fs::read(&aka_path).unwrap_or_else(|e| panic!("failed to read {}: {e}", aka_path.display()));

        let aka_vb = compute_aka_portrait_viewbox(&inp_bytes);

        let site_b = compile_inochi2d_inp_to_bytes(
            &inp_bytes,
            RigCompileOptions {
                max_texture_dim: Some(256),
                texture_format: IrTextureFormat::Rgb565A8,
                lz4_compress: true,
                view_box_override: Some(aka_vb),
                cull_outside_viewbox: true,
                ..Default::default()
            },
        )
        .expect("compile Route B site Aka puppet_mesh.va");
        verify_rig_va("puppet_mesh(site Aka)", &site_b);

        let tab5_b = compile_inochi2d_inp_to_bytes(
            &inp_bytes,
            RigCompileOptions {
                max_texture_dim: Some(96),
                texture_format: IrTextureFormat::Rgb565A8,
                lz4_compress: true,
                view_box_override: Some(aka_vb),
                cull_outside_viewbox: true,
                ..Default::default()
            },
        )
        .expect("compile Route B tab5 Aka puppet_mesh.va");
        verify_rig_va("puppet_mesh(tab5 Aka)", &tab5_b);

        if let Some(ref dir) = preview_dir {
            render_preview_sheet(&site_b, &dir.join("aka_mesh_site_preview.png"), 384);
            render_preview_sheet(&tab5_b, &dir.join("aka_mesh_tab5_preview.png"), 256);
        }

        (site_b, tab5_b, inp_bytes.len())
    } else {
        let existing_site = fs::read(site_va_dir.join("puppet_mesh.va"))
            .expect("Set AKA_INX=/path/to/Aka.inx or keep precompiled site puppet_mesh.va");
        let existing_tab5 = fs::read(tab5_va_dir.join("puppet_mesh.va"))
            .expect("Set AKA_INX=/path/to/Aka.inx or keep precompiled <=128px Tab5 puppet_mesh.va");
        verify_rig_va("puppet_mesh(existing site)", &existing_site);
        verify_rig_va("puppet_mesh(existing tab5)", &existing_tab5);
        if let Ok(tab5_asset) = CompiledAsset::decode(&existing_tab5)
            && let IrPayload::Rigged(ref rig) = tab5_asset.payload
        {
            assert!(
                rig.textures.iter().all(|t| t.width <= 128 && t.height <= 128),
                "Tab5 puppet_mesh.va textures must not exceed 128px"
            );
        }
        (existing_site, existing_tab5, 0)
    };

    fs::write(site_va_dir.join("puppet_vector.va"), &vec_site_bytes).expect("write site puppet_vector");
    fs::write(tab5_va_dir.join("puppet_vector.va"), &vec_tab5_bytes).expect("write tab5 puppet_vector");
    fs::write(site_va_dir.join("puppet_mesh.va"), &mesh_site_bytes).expect("write site puppet_mesh");
    fs::write(tab5_va_dir.join("puppet_mesh.va"), &mesh_tab5_bytes).expect("write tab5 puppet_mesh");

    println!(
        "{:<26} style=rig-vec  va={:>6} B (site) / {:>6} B (Tab5)  (pure vector, 17 SVG layers, 0 textures)",
        "puppet_vector",
        vec_site_bytes.len(),
        vec_tab5_bytes.len()
    );
    println!(
        "{:<26} style=rig-mesh va={:>6} B (site Rgb565A8+LZ4) / {:>6} B (Tab5 Rgb565A8+LZ4)  from Aka.inx={} B",
        "puppet_mesh",
        mesh_site_bytes.len(),
        mesh_tab5_bytes.len(),
        inp_len
    );

    GeneratedPuppets {
        vector_site_bytes: vec_site_bytes.len(),
        mesh_site_bytes: mesh_site_bytes.len(),
        vector_tab5_bytes: vec_tab5_bytes.len(),
        mesh_tab5_bytes: mesh_tab5_bytes.len(),
    }
}

fn compute_aka_portrait_viewbox(inp_bytes: &[u8]) -> [f32; 4] {
    let probe = vecanim_compiler::compile_inochi2d_inp(
        inp_bytes,
        RigCompileOptions {
            max_texture_dim: Some(32),
            texture_format: IrTextureFormat::Rgb565A8,
            lz4_compress: false,
            view_box_override: None,
            ..Default::default()
        },
    )
    .expect("probe Aka bounds");
    let [bx, by, bw, bh] = probe.view_box;
    let side = bh * 0.47;
    let cx = -185.0f32;
    let top = by + bh * 0.02;
    let vb = [cx - side * 0.5, top, side, side];
    println!(
        "Aka full bounds: [{bx:.1}, {by:.1}, {bw:.1}, {bh:.1}] -> portrait viewBox: [{:.1}, {:.1}, {:.1}, {:.1}]",
        vb[0], vb[1], vb[2], vb[3]
    );
    vb
}

fn render_preview_sheet(bytes: &[u8], out_png: &Path, tile: u32) {
    let asset = CompiledAsset::decode(bytes).expect("decode preview rig");
    let IrPayload::Rigged(ref rig) = asset.payload else {
        return;
    };
    let mut rt = RigRuntime::new(rig);
    let mut eval = vecanim_rig::EvaluatedRig::new();
    let mut scratch = RigRenderScratch::new();

    // Render 3 poses side-by-side: [0] Rest, [1] Look Right + Smile, [2] Look Left + Blink.
    let poses: [(f32, f32, f32, bool); 3] = [
        (0.0, 0.0, 0.0, false),
        (0.85, -0.35, 0.85, false),
        (-0.8, 0.25, 0.0, true),
    ];
    let out_w = tile * 3;
    let out_h = tile;
    let mut sheet = vec![0u8; (out_w * out_h * 4) as usize];

    for (col, &(gx, gy, mouth, force_blink)) in poses.iter().enumerate() {
        rt.reset(rig);
        rt.controllers.blink.enabled = false;
        rt.controllers.breath.enabled = false;
        rt.controllers.set_gaze(gx, gy);
        rt.controllers.set_mouth(mouth);
        for _ in 0..18 {
            rt.step_and_eval(rig, 1.0 / 60.0, &mut eval);
        }
        if force_blink {
            rt.controllers.blink_closed = 1.0;
            for (i, p) in rig.params.iter().enumerate() {
                let compact: String = p.name.chars().filter(|c| !c.is_whitespace()).collect();
                if compact.eq_ignore_ascii_case("Eye::Blink")
                    || compact.eq_ignore_ascii_case("Eye::Left::Blink")
                    || compact.eq_ignore_ascii_case("Eye::Right::Blink")
                {
                    rt.set_param(rig, i, p.max[0], p.default[1]);
                }
            }
            rt.eval_only(rig, &mut eval);
        }
        let mut rgba = vec![0u8; (tile * tile * 4) as usize];
        for px in rgba.as_chunks_mut::<4>().0 {
            *px = [24, 26, 32, 255];
        }
        {
            let mut surf = Rgba8888Surface::new(tile, tile, &mut rgba).unwrap();
            render_rig_asset(
                &asset,
                &eval,
                RigRenderOptions {
                    color: Some(vecanim::Rgb::new(0x38, 0xBD, 0xF8)),
                    filter: TextureFilter::Bilinear,
                },
                &mut surf,
                &mut scratch,
            );
        }
        unpremultiply_rgba_slice(&mut rgba);
        for y in 0..tile as usize {
            let src_row = &rgba[y * (tile as usize) * 4..(y + 1) * (tile as usize) * 4];
            let dst_off = (y * (out_w as usize) + col * (tile as usize)) * 4;
            sheet[dst_off..dst_off + (tile as usize) * 4].copy_from_slice(src_row);
        }
    }

    let png = encode_rgba_png(&sheet, out_w, out_h).expect("encode preview png");
    fs::write(out_png, png).expect("write preview png");
}

fn verify_rig_va(label: &str, bytes: &[u8]) {
    let asset = CompiledAsset::decode(bytes).expect("decode rig .va");
    assert!(asset.is_rigged(), "{label} must carry AssetFlags::RIGGED");
    let IrPayload::Rigged(ref rig) = asset.payload else {
        panic!("{label} must decode to IrPayload::Rigged");
    };
    let mut rt = RigRuntime::new(rig);
    rt.controllers.set_gaze(0.6, -0.3);
    rt.controllers.set_mouth(0.5);
    let mut scratch = RigRenderScratch::new();
    let mut eval = vecanim_rig::EvaluatedRig::new();
    rt.step_and_eval(rig, 1.0 / 60.0, &mut eval);

    let mut rgba = vec![0u8; 96 * 96 * 4];
    let mut surf = Rgba8888Surface::new(96, 96, &mut rgba).unwrap();
    let ok = render_rig_asset(
        &asset,
        &eval,
        RigRenderOptions {
            color: Some(vecanim::Rgb::new(0x38, 0xBD, 0xF8)),
            filter: TextureFilter::Bilinear,
        },
        &mut surf,
        &mut scratch,
    );
    assert!(ok, "{label} render_rig_asset failed");
    let lit = rgba.as_chunks::<4>().0.iter().filter(|p| p[3] > 20).count();
    assert!(lit > 400, "{label} rendered too few pixels ({lit})");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use vecanim::{PreparedVectorStrips, RenderOptions, RenderScratch, Rgb565Surface};
    use vecanim_ir::IrNode;
    use vecanim_mesh::{PreparedRigFrame, render_prepared_rig_tile};
    use vecanim_rig::{VectorSceneScratch, eval_vector_scene_with_bounds};

    #[test]
    fn diagnose_puppets_pipeline() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let vec_bytes = fs::read(repo.join("examples/assets/va/puppet_vector.va")).unwrap();
        let asset = CompiledAsset::decode(&vec_bytes).unwrap();
        let IrPayload::Rigged(ref rig) = asset.payload else {
            panic!()
        };
        let sc = rig.vector_scene.as_ref().unwrap();
        println!(
            "Sora nodes={}, clips={}, masks={}, grads={}",
            sc.nodes.len(),
            sc.clip_paths.len(),
            sc.masks.len(),
            sc.gradients.len()
        );
        for (i, n) in sc.nodes.iter().enumerate() {
            match n {
                IrNode::Group(g) => {
                    if g.clip_id.is_some() || g.mask_id.is_some() || g.opacity < 0.9999 {
                        println!(
                            "  Group[{i}] vis={} op={} clip={:?} mask={:?} children={:?}",
                            g.visible, g.opacity, g.clip_id, g.mask_id, g.children
                        );
                    }
                },
                IrNode::Shape(s) => {
                    let has_st = !matches!(s.stroke, vecanim_ir::IrPaint::None) && s.stroke_width > 0.0;
                    if s.clip_id.is_some()
                        || s.mask_id.is_some()
                        || has_st
                        || matches!(s.fill, vecanim_ir::IrPaint::Gradient(_))
                    {
                        println!(
                            "  Shape[{i}] fill={:?} stroke={:?} sw={} clip={:?} mask={:?}",
                            s.fill, s.stroke, s.stroke_width, s.clip_id, s.mask_id
                        );
                    }
                },
            }
        }
        let mut rt = RigRuntime::new(rig);
        let mut eval = vecanim_rig::EvaluatedRig::new();
        rt.eval_only(rig, &mut eval);
        let mut vscratch = VectorSceneScratch::new();
        let (ev_rest, _) =
            eval_vector_scene_with_bounds(rig, &eval, asset.view_box, true, &mut vscratch).unwrap();
        let mut strips = PreparedVectorStrips::new();
        println!(
            "PreparedVectorStrips::prepare(pure rest) = {} (num_strips={})",
            strips.prepare(&asset, &ev_rest, 384, 384, 32, RenderOptions::default()),
            strips.num_strips()
        );

        rt.controllers.set_mouth(0.5);
        rt.step_and_eval(rig, 0.016, &mut eval);
        let (ev_scene2, _) =
            eval_vector_scene_with_bounds(rig, &eval, asset.view_box, true, &mut vscratch).unwrap();
        let prep_ok2 = strips.prepare(&asset, &ev_scene2, 384, 384, 32, RenderOptions::default());
        println!("PreparedVectorStrips::prepare(mouth=0.5) = {prep_ok2}");

        let t0 = Instant::now();
        for _ in 0..100 {
            let _ = eval_vector_scene_with_bounds(rig, &eval, asset.view_box, true, &mut vscratch);
        }
        let eval_us = t0.elapsed().as_micros() / 100;
        rt.controllers.set_mouth(0.0);
        rt.snap_controllers_and_eval(rig, &mut eval);
        let (ev_scene3, _) =
            eval_vector_scene_with_bounds(rig, &eval, asset.view_box, true, &mut vscratch).unwrap();
        let t1 = Instant::now();
        for _ in 0..100 {
            let _ = strips.prepare(&asset, &ev_scene3, 384, 384, 32, RenderOptions::default());
        }
        let prep_us = t1.elapsed().as_micros() / 100;
        let mut tile = vec![0u16; 384 * 32];
        let mut rscratch = RenderScratch::with_capacity(3200, 0, 0);
        let t2 = Instant::now();
        for _ in 0..100 {
            for b in 0..12 {
                let mut surf = Rgb565Surface::new(384, 32, &mut tile).unwrap();
                strips.render_strip(b, &mut surf, rscratch.cells_mut());
            }
        }
        let rast_us = t2.elapsed().as_micros() / 100;
        println!("Host Sora 384x384: eval={eval_us} us | prep={prep_us} us | 12-strip-rast={rast_us} us");
        let IrPayload::Rigged(ref srig) = asset.payload else {
            panic!()
        };
        let ssc = srig.vector_scene.as_ref().unwrap();
        let mut path_shapes = 0usize;
        let mut total_cmds = 0usize;
        let mut cubics = 0usize;
        let mut lines = 0usize;
        for n in &ssc.nodes {
            if let IrNode::Shape(s) = n
                && let vecanim_ir::IrGeom::Path(ref cmds) = s.geom
            {
                path_shapes += 1;
                total_cmds += cmds.len();
                for c in cmds {
                    match c {
                        vecanim_ir::IrPathCmd::CubicTo(..) => cubics += 1,
                        vecanim_ir::IrPathCmd::LineTo(..) => lines += 1,
                        _ => {},
                    }
                }
            }
        }
        println!("Sora geom: path_shapes={path_shapes} cmds={total_cmds} cubics={cubics} lines={lines}");

        let mesh_bytes = fs::read(repo.join("examples/assets/va/puppet_mesh.va")).unwrap();
        let masset = CompiledAsset::decode(&mesh_bytes).unwrap();
        let IrPayload::Rigged(ref mrig) = masset.payload else {
            panic!()
        };
        for (i, n) in mrig.nodes.iter().enumerate() {
            if matches!(n.kind, vecanim_ir::IrRigNodeKind::Composite) {
                println!(
                    "  Aka Composite[{i}] '{}' blend={:?} op={} masks={}",
                    n.name,
                    n.blend_mode,
                    n.opacity,
                    n.masks.len()
                );
            }
        }
        let masked_meshes = mrig
            .nodes
            .iter()
            .filter(|n| matches!(n.kind, vecanim_ir::IrRigNodeKind::Mesh(_)) && !n.masks.is_empty())
            .count();
        let multi_masked = mrig
            .nodes
            .iter()
            .filter(|n| matches!(n.kind, vecanim_ir::IrRigNodeKind::Mesh(_)) && n.masks.len() > 1)
            .count();
        let comp_owned_masked = mrig
            .nodes
            .iter()
            .enumerate()
            .filter(|(i, n)| {
                matches!(n.kind, vecanim_ir::IrRigNodeKind::Mesh(_))
                    && !n.masks.is_empty()
                    && n.parent.is_some_and(|p| {
                        matches!(mrig.nodes[p as usize].kind, vecanim_ir::IrRigNodeKind::Composite)
                    })
                    && *i < mrig.nodes.len()
            })
            .count();
        println!(
            "Aka masks: masked_meshes={masked_meshes} multi_masked={multi_masked} inside_comp_masked={comp_owned_masked}"
        );
        let mesh_cnt = mrig
            .nodes
            .iter()
            .filter(|n| matches!(n.kind, vecanim_ir::IrRigNodeKind::Mesh(_)))
            .count();
        let comp_cnt = mrig
            .nodes
            .iter()
            .filter(|n| matches!(n.kind, vecanim_ir::IrRigNodeKind::Composite))
            .count();
        let tri_cnt: usize = mrig
            .nodes
            .iter()
            .map(|n| match &n.kind {
                vecanim_ir::IrRigNodeKind::Mesh(m) => m.indices.len() / 3,
                _ => 0,
            })
            .sum();
        println!(
            "Aka Tab5: bytes={} meshes={} composites={} tris={} textures={}",
            mesh_bytes.len(),
            mesh_cnt,
            comp_cnt,
            tri_cnt,
            mrig.textures.len()
        );
        let mut mrt = RigRuntime::new(mrig);
        let mut meval = vecanim_rig::EvaluatedRig::new();
        mrt.step_and_eval(mrig, 0.016, &mut meval);
        let mut mprep = PreparedRigFrame::new();
        mprep.prepare(&masset, &meval, 384, 384);
        let mut mscratch = RigRenderScratch::with_vector_scratch(RenderScratch::with_capacity(3200, 0, 0));
        let tm0 = Instant::now();
        for _ in 0..20 {
            for b in 0..12 {
                let mut surf = Rgb565Surface::new(384, 32, &mut tile).unwrap();
                render_prepared_rig_tile(
                    &masset,
                    &meval,
                    &mprep,
                    0,
                    b * 32,
                    RigRenderOptions {
                        color: None,
                        filter: TextureFilter::Nearest,
                    },
                    &mut surf,
                    &mut mscratch,
                );
            }
        }
        println!("Host Aka 384x384 12-strip-rast={} us", tm0.elapsed().as_micros() / 20);
    }
}
