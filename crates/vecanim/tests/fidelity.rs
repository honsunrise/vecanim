//! Real pixel-by-pixel fidelity integration tests comparing `vecanim`'s pure-Rust `#![no_std]`
//! analytical scanline rasterizer against `resvg`, plus zero-alloc Flash streaming parity
//! and `Rgb565`/`Alpha8`/`SpanCallback` surface verification.

use std::borrow::Cow;

use vecanim::{
    Alpha8Surface, AssetRef, CellNode, CompiledAsset, NodeOverride, Pixmap, RenderOptions, RenderScratch,
    Rgb, Rgb565ByteOrder, Rgb565BytesSurface, Rgb565Surface, Rgba8888Surface, SpanCallbackSurface, emit_svg,
    rasterize_rgba, render_asset_with_scratch, render_stream, rgb888_to_rgb565,
};
use vecanim_compiler::{CompileOptions, compile_svg, compile_svg_to_bytes};
use vecanim_ir::{
    AssetFlags, IDENTITY_TRANSFORM, IrColor, IrDirection, IrGeom, IrGroup, IrMask, IrNode, IrPaint,
    IrPayload, IrScene, IrShape, IrTrackTiming, eval_track_time,
};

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
    // Unpremultiply to straight RGBA8.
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

/// Computes premultiplied mean absolute error across all RGBA channels (0..255 scale).
fn premul_mae(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    let mut sum = 0u64;
    for (pa, pb) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0.iter()) {
        let pm = |p: &[u8]| -> [u8; 4] {
            let af = p[3] as u32;
            [
                ((p[0] as u32 * af + 127) / 255) as u8,
                ((p[1] as u32 * af + 127) / 255) as u8,
                ((p[2] as u32 * af + 127) / 255) as u8,
                p[3],
            ]
        };
        let ca = pm(pa);
        let cb = pm(pb);
        for i in 0..4 {
            sum += ca[i].abs_diff(cb[i]) as u64;
        }
    }
    sum as f64 / a.len() as f64
}

fn assert_matches_resvg(name: &str, svg: &str, size: u32, opts: RenderOptions, max_mae: f64) {
    let asset = compile_svg(svg, CompileOptions::default()).expect(name);
    let encoded = asset.encode();
    let decoded = CompiledAsset::decode(&encoded).expect("decode VA01");
    let got = rasterize_rgba(&decoded, size, size, opts).expect("vecanim rasterize");
    let canonical_svg = emit_svg(&decoded, opts);
    let expected = render_resvg_rgba(&canonical_svg, size, size);
    let mae = premul_mae(&got, &expected);
    assert!(
        mae <= max_mae,
        "{name}: MAE vs emit_svg {mae:.3} exceeded limit {max_mae:.3} (size={size})"
    );
    // For static SVGs (no time_secs), also compare directly against resvg on the ORIGINAL SVG
    // so compiler lowering bugs cannot hide behind matching `emit_svg` output.
    if opts.time_secs.is_none() {
        let orig_svg = match opts.color {
            Some(rgb) => vecanim::replace_current_color_fast(svg, rgb),
            None => svg.to_owned(),
        };
        let orig_expected = render_resvg_rgba(&orig_svg, size, size);
        let orig_mae = premul_mae(&got, &orig_expected);
        assert!(
            orig_mae <= max_mae,
            "{name}: MAE vs original SVG {orig_mae:.3} exceeded limit {max_mae:.3} (size={size})"
        );
    }
}

#[test]
fn static_shapes_strokes_dashes_caps_joins_match_resvg() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24">
        <rect x="2" y="2" width="20" height="20" rx="4" fill="#1e293b" stroke="#38bdf8" stroke-width="1.5"/>
        <path d="M5 17 L9 7 L14 15 L19 6" fill="none" stroke="#f97316" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>
        <circle cx="12" cy="12" r="2.5" fill="currentColor"/>
        <path d="M4 20 H20" fill="none" stroke="#22c55e" stroke-width="1.5" stroke-dasharray="3 2" stroke-dashoffset="1" stroke-linecap="square"/>
        <path d="M6 6 h0.01" fill="none" stroke="#ffffff" stroke-width="2" stroke-linecap="round"/>
    </svg>"##;

    assert_matches_resvg(
        "static_shapes_strokes",
        svg,
        96,
        RenderOptions {
            color: Some(Rgb::new(0xec, 0x48, 0x99)),
            ..Default::default()
        },
        1.5,
    );
}

#[test]
fn even_odd_winding_and_paint_order_match_resvg() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24">
        <path fill-rule="evenodd" fill="#6366f1" stroke="#facc15" stroke-width="2" paint-order="stroke fill"
              d="M12 2 A10 10 0 1 0 12 22 A10 10 0 1 0 12 2 Z M12 7 A5 5 0 1 0 12 17 A5 5 0 1 0 12 7 Z"/>
    </svg>"##;

    assert_matches_resvg("even_odd_paint_order", svg, 96, RenderOptions::default(), 1.5);
}

#[test]
fn linear_and_radial_gradients_with_tight_bezier_obb_match_resvg() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32" width="32" height="32">
        <defs>
            <linearGradient id="lg" x1="0" y1="0" x2="1" y2="1" spreadMethod="pad">
                <stop offset="0" stop-color="#ef4444"/>
                <stop offset="0.5" stop-color="#eab308"/>
                <stop offset="1" stop-color="#3b82f6"/>
            </linearGradient>
            <radialGradient id="rg" cx="0.35" cy="0.35" r="0.65">
                <stop offset="0" stop-color="#ffffff" stop-opacity="0.9"/>
                <stop offset="1" stop-color="#0ea5e9" stop-opacity="1"/>
            </radialGradient>
        </defs>
        <path d="M4 26 C4 2 28 2 28 26 Z" fill="url(#lg)"/>
        <circle cx="20" cy="20" r="8" fill="url(#rg)"/>
    </svg>"##;

    assert_matches_resvg("gradients_obb", svg, 96, RenderOptions::default(), 1.5);
}

#[test]
fn clip_paths_group_opacity_and_luminance_alpha_masks_match_resvg() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32" width="32" height="32">
        <defs>
            <clipPath id="cp">
                <circle cx="16" cy="16" r="12"/>
            </clipPath>
            <mask id="lm">
                <rect x="0" y="0" width="32" height="32" fill="#ffffff"/>
                <circle cx="16" cy="16" r="5" fill="#000000"/>
            </mask>
        </defs>
        <g clip-path="url(#cp)" mask="url(#lm)" opacity="0.75">
            <rect x="0" y="0" width="20" height="32" fill="#10b981"/>
            <rect x="12" y="0" width="20" height="32" fill="#f43f5e"/>
        </g>
    </svg>"##;

    assert_matches_resvg("clip_mask_opacity", svg, 96, RenderOptions::default(), 1.5);
}

#[test]
fn smil_and_css_animated_midframes_match_resvg() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24">
        <style>
            @keyframes spin { from { transform: rotate(0deg); } to { transform: rotate(90deg); } }
            .arm { transform-origin: 12px 12px; animation: spin 1s linear infinite; }
        </style>
        <g class="arm">
            <path d="M12 4 L12 20" stroke="#0f172a" stroke-width="2.5" stroke-linecap="round"/>
        </g>
        <circle cx="12" cy="12" r="3" fill="#3b82f6">
            <animate attributeName="r" values="3;6;3" dur="1s" repeatCount="indefinite"/>
        </circle>
    </svg>"##;

    for &t in &[0.0_f32, 0.25, 0.5, 0.75] {
        assert_matches_resvg(
            "smil_css_midframe",
            svg,
            96,
            RenderOptions {
                time_secs: Some(t),
                ..Default::default()
            },
            1.5,
        );
    }
}

#[test]
fn zero_alloc_stream_matches_alloc_even_with_tiny_cell_buffer_bisection() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24">
        <defs>
            <linearGradient id="g" x1="0" y1="0" x2="24" y2="24" gradientUnits="userSpaceOnUse">
                <stop offset="0" stop-color="#6366f1"/>
                <stop offset="1" stop-color="#ec4899"/>
            </linearGradient>
        </defs>
        <circle cx="12" cy="12" r="9" fill="url(#g)">
            <animateTransform attributeName="transform" type="scale" values="1;0.75;1" dur="1s" repeatCount="indefinite"/>
        </circle>
        <path d="M7 12 L10.5 15.5 L17 8.5" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>
    </svg>"##;

    let bytes = compile_svg_to_bytes(svg, CompileOptions::default()).expect("compile");
    let decoded = CompiledAsset::decode(&bytes).expect("decode");
    let stream_ref = AssetRef::parse(&bytes).expect("parse zero-alloc");

    let opts = RenderOptions {
        time_secs: Some(0.5),
        color: Some(Rgb::new(0xff, 0xff, 0xff)),
        ..Default::default()
    };

    let alloc_rgba = rasterize_rgba(&decoded, 64, 64, opts).expect("alloc raster");

    // Deliberately use a tiny 96-cell stack buffer (1.1 KB) to exercise band bisection!
    let mut stack_fb = [0u8; 64 * 64 * 4];
    let mut cells = [CellNode::default(); 96];
    let mut overrides = [NodeOverride::default(); 16];
    {
        let mut surf = Rgba8888Surface::new(64, 64, &mut stack_fb).expect("surf");
        render_stream(&stream_ref, opts, &mut surf, &mut cells, &mut overrides, None).expect("render_stream");
        surf.unpremultiply_in_place();
    }

    let mae = premul_mae(&alloc_rgba, &stack_fb);
    assert!(mae < 0.01, "zero-alloc stream vs alloc parity mismatch: MAE={mae:.4}");
}

#[test]
fn embedded_surfaces_rgb565_alpha8_and_span_callback_render_accurately() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
        <circle cx="12" cy="12" r="10" fill="#ff0000"/>
    </svg>"##;
    let bytes = compile_svg_to_bytes(svg, CompileOptions::default()).expect("compile");
    let asset = AssetRef::parse(&bytes).expect("parse");
    let mut cells = [CellNode::default(); 256];
    let mut overrides = [NodeOverride::default(); 4];

    // 1. Native u16 Rgb565Surface
    let mut fb565 = [0u16; 32 * 32];
    {
        let mut s = Rgb565Surface::new(32, 32, &mut fb565).unwrap();
        s.clear(rgb888_to_rgb565(0, 0, 255));
        render_stream(&asset, RenderOptions::default(), &mut s, &mut cells, &mut overrides, None).unwrap();
    }
    // Centre pixel should be pure red (0xF800), corner pixel pure blue (0x001F).
    assert_eq!(fb565[16 * 32 + 16], rgb888_to_rgb565(255, 0, 0));
    assert_eq!(fb565[0], rgb888_to_rgb565(0, 0, 255));

    // 2. Big-endian SPI LCD Rgb565BytesSurface
    let mut fb_be = [0u8; 32 * 32 * 2];
    {
        let mut s = Rgb565BytesSurface::new(32, 32, Rgb565ByteOrder::BigEndian, &mut fb_be).unwrap();
        s.clear(0);
        render_stream(&asset, RenderOptions::default(), &mut s, &mut cells, &mut overrides, None).unwrap();
    }
    let center_idx = (16 * 32 + 16) * 2;
    assert_eq!(
        [fb_be[center_idx], fb_be[center_idx + 1]],
        rgb888_to_rgb565(255, 0, 0).to_be_bytes()
    );

    // 3. Alpha8Surface
    let mut fb_a8 = [0u8; 32 * 32];
    {
        let mut s = Alpha8Surface::new(32, 32, &mut fb_a8).unwrap();
        render_stream(&asset, RenderOptions::default(), &mut s, &mut cells, &mut overrides, None).unwrap();
    }
    assert_eq!(fb_a8[16 * 32 + 16], 255);
    assert_eq!(fb_a8[0], 0);

    // 4. SpanCallbackSurface (zero framebuffer RAM!)
    let mut total_covered_pixels = 0u64;
    {
        let mut s = SpanCallbackSurface::new(32, 32, |_y, _x, len, _rgba, cov| {
            if cov >= 128 {
                total_covered_pixels += len as u64;
            }
        });
        render_stream(&asset, RenderOptions::default(), &mut s, &mut cells, &mut overrides, None).unwrap();
    }
    // Area of r = 10*(32/24) = 13.333 px circle is pi * 13.33^2 ≈ 558 pixels.
    assert!(
        (520..=590).contains(&total_covered_pixels),
        "expected ~558 covered pixels, got {total_covered_pixels}"
    );
}

#[test]
fn single_cell_horizontal_bisection_and_round_reversal_join_match_resvg() {
    // 1. P1-1: Even a 1-cell (12-byte!) buffer must rasterize a full rectangle via horizontal bisection.
    let rect_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 8">
        <rect x="2" y="2" width="4" height="4" fill="#ff0000"/>
    </svg>"##;
    let bytes = compile_svg_to_bytes(rect_svg, CompileOptions::default()).unwrap();
    let stream_ref = AssetRef::parse(&bytes).unwrap();
    let mut fb = [0u8; 8 * 8 * 4];
    let mut one_cell = [CellNode::default(); 1];
    {
        let mut s = Rgba8888Surface::new(8, 8, &mut fb).unwrap();
        render_stream(&stream_ref, RenderOptions::default(), &mut s, &mut one_cell, &mut [], None).unwrap();
        s.unpremultiply_in_place();
    }
    // Inside (4, 4) must be opaque red; outside (7, 4) must be transparent.
    let inside = &fb[(4 * 8 + 4) * 4..(4 * 8 + 4) * 4 + 4];
    let outside = &fb[(4 * 8 + 7) * 4..(4 * 8 + 7) * 4 + 4];
    assert_eq!(inside, &[255, 0, 0, 255]);
    assert_eq!(outside, &[0, 0, 0, 0]);

    // 2. P2-7 & P2-8: 180-degree reversal with round join + butt cap, and unbroken closed dashed rect.
    let join_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64" width="64" height="64">
        <path d="M12 20 L48 20 L12 20" fill="none" stroke="#111111" stroke-width="8" stroke-linecap="butt" stroke-linejoin="round"/>
        <rect x="12" y="34" width="40" height="20" fill="none" stroke="#2563eb" stroke-width="4" stroke-dasharray="200 10" stroke-linejoin="miter"/>
    </svg>"##;
    assert_matches_resvg("round_reversal_and_closed_dash", join_svg, 64, RenderOptions::default(), 1.5);
}

#[test]
fn tiny_dasharray_on_long_segment_terminates_and_renders() {
    // Regression A1: tiny dasharray on a long segment previously stalled in f32 when
    // `dist + step == dist` around dist >= 2048.
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64" width="64" height="64">
        <path d="M0 16 L4096 16" fill="none" stroke="#ff0000" stroke-width="6" stroke-dasharray="0.0001 0.0001"/>
        <path d="M0 44 L8192 44" fill="none" stroke="#0000ff" stroke-width="6" stroke-dasharray="0.06 0.06"/>
    </svg>"##;
    let bytes = compile_svg_to_bytes(svg, CompileOptions::default()).unwrap();
    let decoded = CompiledAsset::decode(&bytes).unwrap();
    let rgba = rasterize_rgba(&decoded, 64, 64, RenderOptions::default()).unwrap();
    let red_px = &rgba[(16 * 64 + 32) * 4..(16 * 64 + 32) * 4 + 4];
    assert!(
        red_px[0] > 200 && red_px[3] > 200,
        "sub-pixel dash should collapse to solid red: {red_px:?}"
    );

    // Also verify zero-alloc streaming terminates and renders identically.
    let stream_ref = AssetRef::parse(&bytes).unwrap();
    let mut fb = [0u8; 64 * 64 * 4];
    let mut cells = [CellNode::default(); 256];
    {
        let mut surf = Rgba8888Surface::new(64, 64, &mut fb).unwrap();
        render_stream(&stream_ref, RenderOptions::default(), &mut surf, &mut cells, &mut [], None).unwrap();
        surf.unpremultiply_in_place();
    }
    assert_eq!(rgba, fb);
}

#[test]
fn deep_evenodd_overlap_and_large_coordinate_slope_accuracy() {
    // Regression A6: 129 overlapping even-odd subpaths exceed i16::MAX (128 * 256 = 32768).
    let mut d129 = String::new();
    for _ in 0..129 {
        d129.push_str("M4 4 H28 V28 H4 Z ");
    }
    let svg129 = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32" width="32" height="32">
            <path d="{d129}" fill="#10b981" fill-rule="evenodd"/>
        </svg>"##
    );
    let asset129 = compile_svg(&svg129, CompileOptions::default()).unwrap();
    let img129 = rasterize_rgba(&asset129, 32, 32, RenderOptions::default()).unwrap();
    assert_eq!(&img129[(16 * 32 + 16) * 4..(16 * 32 + 16) * 4 + 4], &[0x10, 0xb9, 0x81, 255]);

    // 130 overlapping even-odd subpaths (even parity -> must cancel to transparent).
    let mut d130 = d129;
    d130.push_str("M4 4 H28 V28 H4 Z ");
    let svg130 = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32" width="32" height="32">
            <path d="{d130}" fill="#10b981" fill-rule="evenodd"/>
        </svg>"##
    );
    let asset130 = compile_svg(&svg130, CompileOptions::default()).unwrap();
    let img130 = rasterize_rgba(&asset130, 32, 32, RenderOptions::default()).unwrap();
    assert_eq!(img130[(16 * 32 + 16) * 4 + 3], 0);

    // Regression Self-4: far off-screen diagonal preserves exact 45-degree slope in f64.
    let big_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64" width="64" height="64">
        <path d="M-10000000 -10000000 L10000000 10000000 L-10000000 10000000 Z" fill="#2563eb"/>
    </svg>"##;
    assert_matches_resvg("large_coord_diagonal", big_svg, 64, RenderOptions::default(), 1.5);
}

#[test]
fn inverted_alpha_and_luminance_mask_svg_export_matches_resvg() {
    // Regression A5: emit_svg inverted alpha and luminance masks must match rasterize_rgba via resvg.
    for alpha_mask in [true, false] {
        let mask_child = IrShape {
            geom: IrGeom::Circle {
                cx: 32.0,
                cy: 32.0,
                r: 14.0,
            },
            fill: IrPaint::Solid(if alpha_mask {
                IrColor::rgba(255, 255, 255, 255)
            } else {
                // Red circle: luminance = 0.2126 -> inverted mask keeps ~78.7% inside circle, 100% outside.
                IrColor::rgba(255, 0, 0, 255)
            }),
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
        };
        let masked_rect = IrShape {
            geom: IrGeom::Rect {
                x: 4.0,
                y: 4.0,
                w: 56.0,
                h: 56.0,
                rx: 0.0,
                ry: 0.0,
            },
            fill: IrPaint::Solid(IrColor::rgba(0x10, 0xb9, 0x81, 255)),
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
        };
        let scene = IrScene {
            gradients: Vec::new(),
            clip_paths: Vec::new(),
            masks: vec![IrMask {
                alpha_mask,
                inverted: true,
                mask_units_user_space: true,
                content_units_user_space: true,
                bounds: None,
                children: 2..3,
            }],
            nodes: vec![
                IrNode::Group(IrGroup {
                    transform: IDENTITY_TRANSFORM,
                    opacity: 1.0,
                    visible: true,
                    clip_id: None,
                    mask_id: Some(0),
                    children: 1..2,
                }),
                IrNode::Shape(masked_rect),
                IrNode::Shape(mask_child),
            ],
            root_children: 0..1,
            static_pose_time_ms: None,
            static_overrides: Vec::new(),
            tracks: Vec::new(),
        };
        let asset = CompiledAsset {
            flags: AssetFlags(AssetFlags::NEEDS_RASTER),
            view_box: [0.0, 0.0, 64.0, 64.0],
            width: Some(64.0),
            height: Some(64.0),
            anim: None,
            payload: IrPayload::Vector(scene),
        };
        let got = rasterize_rgba(&asset, 64, 64, RenderOptions::default()).unwrap();
        let exported = emit_svg(&asset, RenderOptions::default());
        let expected = render_resvg_rgba(&exported, 64, 64);
        let mae = premul_mae(&got, &expected);
        assert!(
            mae <= 1.5,
            "inverted mask (alpha_mask={alpha_mask}) SVG export MAE={mae:.3} exceeded 1.5\nsvg={exported}"
        );
        // Outside circle (10, 10) must be fully opaque green in both modes!
        assert_eq!(&got[(10 * 64 + 10) * 4..(10 * 64 + 10) * 4 + 4], &[0x10, 0xb9, 0x81, 255]);
        // Inside circle (32, 32): alpha_mask => transparent (0); luminance red => ~201 alpha.
        let center_a = got[(32 * 64 + 32) * 4 + 3];
        if alpha_mask {
            assert_eq!(center_a, 0);
        } else {
            assert!((195..=207).contains(&center_a), "expected ~201 alpha, got {center_a}");
        }
    }
}

#[test]
fn userspace_radial_gradient_default_radius_matches_resvg() {
    // Regression A11: omitted `r` on non-square userSpaceOnUse radialGradient defaults to 50% of normalized diagonal.
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100" width="200" height="100">
        <defs>
            <radialGradient id="rg" gradientUnits="userSpaceOnUse">
                <stop offset="0" stop-color="#ffffff"/>
                <stop offset="1" stop-color="#0f172a"/>
            </radialGradient>
        </defs>
        <rect x="0" y="0" width="200" height="100" fill="url(#rg)"/>
    </svg>"##;
    assert_matches_resvg("userspace_radial_default_r", svg, 120, RenderOptions::default(), 1.5);
}

#[test]
fn delayed_cycle_period_static_cow_borrow_and_many_stops_dashes_work() {
    // Regression Self-1: cycle_period with positive begin must not wrap into cycle k = -1 before begin.
    let timing_no_back = IrTrackTiming {
        begin_ms: 1000,
        dur_ms: 500,
        cycle_period_ms: Some(2000),
        active_dur_ms: Some(500),
        fill_forwards: true,
        fill_backwards: false,
        open_start_closed_end: false,
        direction: IrDirection::Normal,
    };
    assert_eq!(eval_track_time(timing_no_back, 250), None);
    assert_eq!(eval_track_time(timing_no_back, 1250), Some(250));
    assert_eq!(eval_track_time(timing_no_back, 3250), Some(250));

    let mut timing_back = timing_no_back;
    timing_back.fill_backwards = true;
    assert_eq!(eval_track_time(timing_back, 250), Some(0));

    // Verify Opt #5: static scene eval borrows nodes without cloning.
    let mut stops_xml = String::new();
    for i in 0..40 {
        let off = i as f32 / 39.0;
        let g = (i * 6).min(255);
        stops_xml.push_str(&format!(r##"<stop offset="{off:.4}" stop-color="rgb({g}, 128, 255)"/>"##));
    }
    let dashes = (0..40)
        .map(|i| if i % 2 == 0 { "2" } else { "1" })
        .collect::<Vec<_>>()
        .join(" ");
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64" width="64" height="64">
            <defs>
                <linearGradient id="many" x1="0" y1="0" x2="1" y2="0">{stops_xml}</linearGradient>
            </defs>
            <rect x="4" y="4" width="56" height="32" fill="url(#many)"/>
            <path d="M4 50 H60" fill="none" stroke="#111111" stroke-width="4" stroke-dasharray="{dashes}"/>
        </svg>"##
    );
    let bytes = compile_svg_to_bytes(&svg, CompileOptions::default()).unwrap();
    let decoded = CompiledAsset::decode(&bytes).unwrap();
    if let IrPayload::Vector(scene) = &decoded.payload {
        let eval = scene.eval_static(decoded.view_box);
        assert!(
            matches!(eval.nodes, Cow::Borrowed(_)),
            "static eval must borrow without cloning"
        );
    }

    // Verify >32 stops and >32 dashes render identically across alloc and zero-alloc streaming.
    let alloc_rgba = rasterize_rgba(&decoded, 64, 64, RenderOptions::default()).unwrap();
    let stream_ref = AssetRef::parse(&bytes).unwrap();
    let mut fb = [0u8; 64 * 64 * 4];
    let mut cells = [CellNode::default(); 256];
    {
        let mut surf = Rgba8888Surface::new(64, 64, &mut fb).unwrap();
        render_stream(&stream_ref, RenderOptions::default(), &mut surf, &mut cells, &mut [], None).unwrap();
        surf.unpremultiply_in_place();
    }
    assert_eq!(alloc_rgba, fb, ">32 stops & dashes stream must match alloc identically");
}

#[test]
fn round3_cubic_extrema_offscreen_dash_sheared_miter_and_svg_regressions() {
    // Regression P1 #1: cubic Bezier with |a| << |b| must not suffer catastrophic cancellation in extrema.
    let cubic_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" width="100" height="100">
        <path d="M0 0 C0 100 100 100 100 0.000001 Z" fill="#ff0000"/>
    </svg>"##;
    assert_matches_resvg("cubic_near_zero_a", cubic_svg, 100, RenderOptions::default(), 1.5);
    let cubic_bytes = compile_svg_to_bytes(cubic_svg, CompileOptions::default()).unwrap();
    let cubic_ref = AssetRef::parse(&cubic_bytes).unwrap();
    let mut fb100 = vec![0u8; 100 * 100 * 4];
    let mut cells = [CellNode::default(); 512];
    {
        let mut s = Rgba8888Surface::new(100, 100, &mut fb100).unwrap();
        render_stream(&cubic_ref, RenderOptions::default(), &mut s, &mut cells, &mut [], None).unwrap();
        s.unpremultiply_in_place();
    }
    assert_eq!(&fb100[(50 * 100 + 50) * 4..(50 * 100 + 50) * 4 + 4], &[255, 0, 0, 255]);

    // Regression P1 #2: long dashed segment starting far outside viewport must render dashes inside [0..64].
    let long_dash_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64" width="64" height="64">
        <path d="M-140000 32 H64" fill="none" stroke="#ff0000" stroke-width="4" stroke-dasharray="1 1"/>
    </svg>"##;
    assert_matches_resvg("long_offscreen_dash", long_dash_svg, 64, RenderOptions::default(), 1.5);
    let dash_asset = compile_svg(long_dash_svg, CompileOptions::default()).unwrap();
    let dash_rgba = rasterize_rgba(&dash_asset, 64, 64, RenderOptions::default()).unwrap();
    let visible_red = (0..64)
        .filter(|&x| dash_rgba[(32 * 64 + x) * 4 + 3] > 128 && dash_rgba[(32 * 64 + x) * 4] > 200)
        .count();
    assert!(
        (24..=40).contains(&visible_red),
        "expected ~32 dashed red pixels across row 32, got {visible_red}"
    );

    // Regression P1 #3: sheared miter join (both direct and inside offscreen opacity group) must not clip tip at Y=80.
    let shear_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" width="100" height="100">
        <g opacity="0.85">
            <path d="M-20 0 H0 V-20" transform="matrix(0.25 1 -0.25 1 50 40)"
                  fill="none" stroke="#ff0000" stroke-width="40"
                  stroke-linejoin="miter" stroke-miterlimit="1.5"/>
        </g>
    </svg>"##;
    assert_matches_resvg("sheared_miter_offscreen", shear_svg, 100, RenderOptions::default(), 1.5);
    let shear_asset = compile_svg(shear_svg, CompileOptions::default()).unwrap();
    let shear_rgba = rasterize_rgba(&shear_asset, 100, 100, RenderOptions::default()).unwrap();
    assert!(
        shear_rgba[(76 * 100 + 50) * 4 + 3] > 150,
        "miter tip at Y=76 must not be clipped"
    );
    assert!(
        shear_rgba[(78 * 100 + 50) * 4 + 3] > 20,
        "miter tip at Y=78 must remain visible"
    );

    // Regression P2 #8 + Opt #2: >16-stop linear gradient with duplicate offset=1.0 endpoints
    // must match across alloc, zero-alloc stream cursor, and resvg (blue past x2).
    let mut stops = String::new();
    for i in 0..16 {
        let off = i as f32 / 20.0;
        stops.push_str(&format!(r##"<stop offset="{off:.4}" stop-color="#22c55e"/>"##));
    }
    stops.push_str(r##"<stop offset="1" stop-color="#ff0000"/><stop offset="1" stop-color="#0000ff"/>"##);
    let dup_end_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64" width="64" height="64">
            <defs>
                <linearGradient id="g" x1="0" y1="0" x2="32" y2="0" gradientUnits="userSpaceOnUse">{stops}</linearGradient>
            </defs>
            <rect x="0" y="0" width="64" height="64" fill="url(#g)"/>
        </svg>"##
    );
    assert_matches_resvg("dup_terminal_18_stops", &dup_end_svg, 64, RenderOptions::default(), 1.5);
    let dup_bytes = compile_svg_to_bytes(&dup_end_svg, CompileOptions::default()).unwrap();
    let dup_alloc =
        rasterize_rgba(&CompiledAsset::decode(&dup_bytes).unwrap(), 64, 64, RenderOptions::default())
            .unwrap();
    let mut dup_stream = [0u8; 64 * 64 * 4];
    {
        let mut s = Rgba8888Surface::new(64, 64, &mut dup_stream).unwrap();
        render_stream(
            &AssetRef::parse(&dup_bytes).unwrap(),
            RenderOptions::default(),
            &mut s,
            &mut cells,
            &mut [],
            None,
        )
        .unwrap();
        s.unpremultiply_in_place();
    }
    assert_eq!(
        dup_alloc, dup_stream,
        "stream monotonic cursor must match alloc on duplicate terminal stops"
    );
    assert_eq!(&dup_stream[(32 * 64 + 50) * 4..(32 * 64 + 50) * 4 + 4], &[0, 0, 255, 255]);

    // Regression P2 #12: paint-order="normal" resets inherited paint-order="stroke fill".
    let po_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 40" width="40" height="40">
        <g paint-order="stroke fill">
            <rect x="8" y="8" width="24" height="24" fill="#ff0000" stroke="#0000ff" stroke-width="10" paint-order="normal"/>
        </g>
    </svg>"##;
    assert_matches_resvg("paint_order_normal_override", po_svg, 40, RenderOptions::default(), 1.5);

    // Regression P2 #13: root preserveAspectRatio="none" falls back cleanly to BakedFrames.
    let par_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" width="200" height="100" preserveAspectRatio="none">
        <rect width="100" height="100" fill="#ff0000"/>
    </svg>"##;
    let par_asset = compile_svg(par_svg, CompileOptions::default()).unwrap();
    assert!(matches!(par_asset.payload, IrPayload::BakedFrames { .. }));
    assert!(emit_svg(&par_asset, RenderOptions::default()).contains(r#"preserveAspectRatio="none""#));

    // Exact integer-millisecond timing preserves SMIL/CSS repeat boundaries without float drift.
    let rep_timing = IrTrackTiming {
        begin_ms: 0,
        dur_ms: 300,
        cycle_period_ms: None,
        active_dur_ms: None,
        fill_forwards: false,
        fill_backwards: false,
        open_start_closed_end: false,
        direction: IrDirection::Normal,
    };
    assert_eq!(eval_track_time(rep_timing, 900), Some(0));
    assert_eq!(eval_track_time(rep_timing, 899), Some(299));
    let smil_finite_03 = IrTrackTiming {
        active_dur_ms: Some(900),
        ..rep_timing
    };
    assert_eq!(eval_track_time(smil_finite_03, 900), None);
    assert_eq!(eval_track_time(smil_finite_03, 899), Some(299));
    let unit_timing = IrTrackTiming {
        dur_ms: 1000,
        ..rep_timing
    };
    assert_eq!(eval_track_time(unit_timing, 999), Some(999));
    assert_eq!(eval_track_time(unit_timing, 1999), Some(999));
    assert_eq!(eval_track_time(unit_timing, 2000), Some(0));
    let shifted_timing = IrTrackTiming {
        begin_ms: 200,
        dur_ms: 500,
        ..rep_timing
    };
    assert_eq!(eval_track_time(shifted_timing, 700), Some(0));
    assert_eq!(eval_track_time(shifted_timing, 699), Some(499));
    let finite_freeze = IrTrackTiming {
        begin_ms: 0,
        dur_ms: 100,
        cycle_period_ms: None,
        active_dur_ms: Some(100_000),
        fill_forwards: true,
        fill_backwards: false,
        open_start_closed_end: false,
        direction: IrDirection::Normal,
    };
    assert_eq!(eval_track_time(finite_freeze, 100_000), Some(100));
    assert_eq!(eval_track_time(finite_freeze, 99_999), Some(99));
    let finite_remove = IrTrackTiming {
        fill_forwards: false,
        ..finite_freeze
    };
    assert_eq!(eval_track_time(finite_remove, 100_000), None);
    assert_eq!(eval_track_time(finite_remove, 99_999), Some(99));

    // Opt #1 (F32Iter::nth) & Opt #3 (RenderScratch reuse):
    let mut raw_f32s = Vec::new();
    for i in 0..48u32 {
        raw_f32s.extend_from_slice(&(i as f32 * 1.5).to_le_bytes());
    }
    let iter = vecanim_ir::F32Iter::single(48, &raw_f32s);
    for idx in [0usize, 1, 17, 32, 47] {
        let mut a = iter;
        assert_eq!(a.nth(idx), Some(idx as f32 * 1.5));
    }
    let mut b = iter;
    assert_eq!(b.nth(48), None);

    let anim_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24">
        <circle cx="12" cy="12" r="4" fill="#3b82f6">
            <animate attributeName="r" values="4;8;4" dur="1s" repeatCount="indefinite"/>
        </circle>
    </svg>"##;
    let anim_asset = compile_svg(anim_svg, CompileOptions::default()).unwrap();
    let mut scratch = RenderScratch::default();
    for &t in &[None, Some(0.0_f32), Some(0.25), Some(0.5)] {
        let opts = RenderOptions {
            time_secs: t,
            ..Default::default()
        };
        let expected = rasterize_rgba(&anim_asset, 32, 32, opts).unwrap();
        let mut pm = Pixmap::new(32, 32).unwrap();
        assert!(render_asset_with_scratch(&anim_asset, opts, &mut pm, &mut scratch));
        assert_eq!(pm.into_straight_rgba(), expected);
    }
}

#[test]
fn round4_closed_dash_anisotropic_stops_and_svg_regressions() {
    // Regression P1 #1: closed dashed rect spanning multiple 32px bands preserves its top-left miter join.
    let closed_dash_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" width="100" height="100">
        <rect x="10" y="10" width="80" height="80" fill="none" stroke="#ff0000" stroke-width="8" stroke-dasharray="400 10" stroke-linejoin="miter"/>
    </svg>"##;
    assert_matches_resvg("closed_dash_miter_banded", closed_dash_svg, 100, RenderOptions::default(), 1.5);
    let cd_bytes = compile_svg_to_bytes(closed_dash_svg, CompileOptions::default()).unwrap();
    let cd_asset = CompiledAsset::decode(&cd_bytes).unwrap();
    let cd_rgba = rasterize_rgba(&cd_asset, 100, 100, RenderOptions::default()).unwrap();
    assert!(
        cd_rgba[(7 * 100 + 7) * 4 + 3] > 200,
        "top-left miter corner (7,7) must be covered"
    );
    // Also verify zero-alloc stream with tiny cell buffer (forces extra band bisection).
    let cd_ref = AssetRef::parse(&cd_bytes).unwrap();
    let mut stream_buf = vec![0u8; 100 * 100 * 4];
    let mut surf = Rgba8888Surface::new(100, 100, &mut stream_buf).unwrap();
    let mut small_cells = [CellNode::default(); 64];
    render_stream(&cd_ref, RenderOptions::default(), &mut surf, &mut small_cells, &mut [], None).unwrap();
    surf.unpremultiply_in_place();
    assert_eq!(stream_buf, cd_rgba);

    // Regression P1 #2: anisotropic scale collapsing user-space dashes to sub-pixel period must not hang.
    let aniso_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 40" width="100" height="40">
        <path d="M0 20 H1000000000" transform="scale(0.00000005 1)" fill="none" stroke="#ff0000" stroke-width="4" stroke-dasharray="1 1"/>
    </svg>"##;
    let aniso_asset = compile_svg(aniso_svg, CompileOptions::default()).unwrap();
    let aniso_rgba = rasterize_rgba(&aniso_asset, 100, 40, RenderOptions::default()).unwrap();
    assert_eq!(&aniso_rgba[(20 * 100 + 25) * 4..(20 * 100 + 25) * 4 + 4], &[255, 0, 0, 255]);

    // Regression P2 #9: >16 coincident stops all at offset=0 must agree between alloc and stream paths.
    let mut zero_stops = String::from(r##"<stop offset="0" stop-color="#ff0000"/>"##);
    for _ in 1..16 {
        zero_stops.push_str(r##"<stop offset="0" stop-color="#00ff00"/>"##);
    }
    zero_stops.push_str(r##"<stop offset="0" stop-color="#0000ff"/>"##);
    let coinc_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 32" width="64" height="32">
            <defs><linearGradient id="z" gradientUnits="userSpaceOnUse" x1="20" y1="0" x2="40" y2="0">{zero_stops}</linearGradient></defs>
            <rect x="0" y="0" width="64" height="32" fill="url(#z)"/>
        </svg>"##
    );
    let coinc_bytes = compile_svg_to_bytes(&coinc_svg, CompileOptions::default()).unwrap();
    let coinc_asset = CompiledAsset::decode(&coinc_bytes).unwrap();
    let coinc_alloc = rasterize_rgba(&coinc_asset, 64, 32, RenderOptions::default()).unwrap();
    let coinc_ref = AssetRef::parse(&coinc_bytes).unwrap();
    let mut coinc_stream = vec![0u8; 64 * 32 * 4];
    let mut coinc_surf = Rgba8888Surface::new(64, 32, &mut coinc_stream).unwrap();
    let mut cells = [CellNode::default(); 512];
    render_stream(&coinc_ref, RenderOptions::default(), &mut coinc_surf, &mut cells, &mut [], None).unwrap();
    coinc_surf.unpremultiply_in_place();
    assert_eq!(
        coinc_stream, coinc_alloc,
        "stream and alloc must match for 17 coincident stops at offset=0"
    );
    assert_eq!(&coinc_alloc[(16 * 64 + 5) * 4..(16 * 64 + 5) * 4 + 4], &[255, 0, 0, 255]);
    assert_eq!(&coinc_alloc[(16 * 64 + 50) * 4..(16 * 64 + 50) * 4 + 4], &[0, 0, 255, 255]);

    // Regression P2 #11: gradient stop `currentColor` inherits from `<linearGradient>`'s DOM ancestors.
    let grad_cc_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24">
        <defs>
            <linearGradient id="g" color="#ff0000">
                <stop offset="0" stop-color="currentColor"/>
                <stop offset="1" stop-color="currentColor"/>
            </linearGradient>
        </defs>
        <rect width="24" height="24" fill="url(#g)"/>
    </svg>"##;
    let grad_cc_asset = compile_svg(grad_cc_svg, CompileOptions::default()).unwrap();
    assert!(matches!(grad_cc_asset.payload, IrPayload::Vector(_)));
    assert_matches_resvg("grad_stop_inherited_color", grad_cc_svg, 24, RenderOptions::default(), 1.5);

    // Regression P2 #12: animated geometry length with `pathLength` falls back to BakedFrames.
    let pl_anim_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 20" width="200" height="20">
        <line x1="0" y1="10" x2="100" y2="10" stroke="#ff0000" stroke-width="4" pathLength="1" stroke-dasharray=".5 .5">
            <animate attributeName="x2" values="100;200" dur="1s" fill="freeze"/>
        </line>
    </svg>"##;
    let pl_anim_asset = compile_svg(pl_anim_svg, CompileOptions::default()).unwrap();
    assert!(matches!(pl_anim_asset.payload, IrPayload::BakedFrames { .. }));

    // Regression P2 #13: nested `<svg width="20" height="20">` falls back to BakedFrames so viewport clip & % hold.
    let nested_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" width="100" height="100">
        <svg x="10" y="10" width="20" height="20" overflow="hidden">
            <rect width="100%" height="100%" fill="#ff0000"/>
        </svg>
    </svg>"##;
    let nested_asset = compile_svg(nested_svg, CompileOptions::default()).unwrap();
    assert!(matches!(nested_asset.payload, IrPayload::BakedFrames { .. }));

    // Regression P2 #14: looping BakedFrames wraps query time modulo loop duration.
    let loop_baked_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24" preserveAspectRatio="none">
        <rect width="24" height="24" fill="#ff0000">
            <animate attributeName="opacity" values="0;1" dur="1s" repeatCount="indefinite"/>
        </rect>
    </svg>"##;
    let loop_baked_asset = compile_svg(loop_baked_svg, CompileOptions::default()).unwrap();
    assert!(matches!(loop_baked_asset.payload, IrPayload::BakedFrames { .. }));
    let f_025 = emit_svg(
        &loop_baked_asset,
        RenderOptions {
            time_secs: Some(0.25),
            ..Default::default()
        },
    );
    let f_125 = emit_svg(
        &loop_baked_asset,
        RenderOptions {
            time_secs: Some(1.25),
            ..Default::default()
        },
    );
    assert_eq!(f_125, f_025, "looping BakedFrames at t=1.25s must match t=0.25s");

    // Regression P2 #15: animating `display="inline"` on a `visibility="hidden"` shape falls back cleanly.
    let vis_disp_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" width="20" height="20">
        <rect width="20" height="20" fill="#ff0000" visibility="hidden">
            <set attributeName="display" to="inline" dur="1s"/>
        </rect>
    </svg>"##;
    let vis_disp_asset = compile_svg(vis_disp_svg, CompileOptions::default()).unwrap();
    assert!(matches!(vis_disp_asset.payload, IrPayload::BakedFrames { .. }));
}

#[test]
fn round5_smil_decimal_end_introloop_gradient_parity_overflow_and_viewbox_pct_regressions() {
    // Regression R5 #1: SMIL `dur="0.3s" repeatCount="3" fill="remove"` ends cleanly at `t = 0.9_f32`.
    let smil_03_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" width="20" height="20">
        <rect width="20" height="20" fill="#ff0000" opacity="1">
            <animate attributeName="opacity" values="1;0" dur="0.3s" repeatCount="3" fill="remove"/>
        </rect>
    </svg>"##;
    let smil_03_asset = compile_svg(smil_03_svg, CompileOptions::default()).unwrap();
    assert!(matches!(smil_03_asset.payload, IrPayload::Vector(_)));
    let px_09 = rasterize_rgba(
        &smil_03_asset,
        20,
        20,
        RenderOptions {
            time_secs: Some(0.9_f32),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        &px_09[(10 * 20 + 10) * 4..(10 * 20 + 10) * 4 + 4],
        &[255, 0, 0, 255],
        "at t=0.9s fill=remove must restore opacity=1"
    );

    // Regression R5 #2: delayed IntroLoop BakedFrames (`loop_steady_offset > intro_secs`) round-trips exact timestamps.
    let intro_loop_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" width="20" height="20" preserveAspectRatio="none">
        <rect width="20" height="20" fill="#ff0000">
            <animate attributeName="x" values="0;10" dur="1s" fill="freeze"/>
            <animate attributeName="opacity" values="0;1" begin="1.5s" dur="1s" repeatCount="indefinite"/>
        </rect>
    </svg>"##;
    let il_asset = compile_svg(intro_loop_svg, CompileOptions::default()).unwrap();
    assert!(matches!(il_asset.payload, IrPayload::BakedFrames { .. }));
    let il_15 = emit_svg(
        &il_asset,
        RenderOptions {
            time_secs: Some(1.5),
            ..Default::default()
        },
    );
    let il_20 = emit_svg(
        &il_asset,
        RenderOptions {
            time_secs: Some(2.0),
            ..Default::default()
        },
    );
    let il_25 = emit_svg(
        &il_asset,
        RenderOptions {
            time_secs: Some(2.5),
            ..Default::default()
        },
    );
    assert_eq!(il_25, il_15, "IntroLoop at t=2.5s must wrap back to steady-loop start t=1.5s");
    assert_ne!(il_20, il_15, "IntroLoop at t=1.5s must not select the midpoint frame t=2.0s");

    // Regression R5 #4: 19x16 linear gradient with 17 coincident stops at offset=0.5 matches bit-for-bit between alloc and stream.
    let mut mid_stops = String::from(r##"<stop offset="0.5" stop-color="#ff0000"/>"##);
    for _ in 1..16 {
        mid_stops.push_str(r##"<stop offset="0.5" stop-color="#00ff00"/>"##);
    }
    mid_stops.push_str(r##"<stop offset="0.5" stop-color="#0000ff"/>"##);
    let mid_grad_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 19 16" width="19" height="16">
            <defs><linearGradient id="m">{mid_stops}</linearGradient></defs>
            <rect x="0" y="0" width="19" height="16" fill="url(#m)"/>
        </svg>"##
    );
    let mid_bytes = compile_svg_to_bytes(&mid_grad_svg, CompileOptions::default()).unwrap();
    let mid_asset = CompiledAsset::decode(&mid_bytes).unwrap();
    let mid_alloc = rasterize_rgba(&mid_asset, 19, 16, RenderOptions::default()).unwrap();
    let mid_ref = AssetRef::parse(&mid_bytes).unwrap();
    let mut mid_stream = vec![0u8; 19 * 16 * 4];
    let mut mid_surf = Rgba8888Surface::new(19, 16, &mut mid_stream).unwrap();
    let mut cells = [CellNode::default(); 512];
    render_stream(&mid_ref, RenderOptions::default(), &mut mid_surf, &mut cells, &mut [], None).unwrap();
    mid_surf.unpremultiply_in_place();
    assert_eq!(
        mid_stream, mid_alloc,
        "stream and alloc must match on column x=9 for 17 stops at offset=0.5"
    );

    // Regression R5 #7: nested `<svg x="10" y="10" overflow="visible">` presentation attr lowers to Vector.
    let nested_vis_attr = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" width="100" height="100">
        <svg x="10" y="10" overflow="visible">
            <rect width="20" height="20" fill="#ff0000"/>
        </svg>
    </svg>"##;
    let nv_asset = compile_svg(nested_vis_attr, CompileOptions::default()).unwrap();
    assert!(
        matches!(nv_asset.payload, IrPayload::Vector(_)),
        "nested <svg overflow=\"visible\"> without explicit width/height must lower to Vector"
    );
    assert_matches_resvg(
        "nested_svg_overflow_visible_attr",
        nested_vis_attr,
        100,
        RenderOptions::default(),
        1.5,
    );

    // Regression R5 #8: animated root `viewBox` with percentage descendant geometry falls back to BakedFrames,
    // while absolute-coordinate geometry continues lowering to Vector.
    let vb_pct_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">
        <animate attributeName="viewBox" values="0 0 100 100;0 0 200 200" dur="1s" fill="freeze"/>
        <rect width="100%" height="100%" fill="#ff0000"/>
    </svg>"##;
    let vb_pct_asset = compile_svg(vb_pct_svg, CompileOptions::default()).unwrap();
    assert!(matches!(vb_pct_asset.payload, IrPayload::BakedFrames { .. }));
    let vb_abs_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">
        <animate attributeName="viewBox" values="0 0 100 100;0 0 200 200" dur="1s" fill="freeze"/>
        <rect width="50" height="50" fill="#ff0000"/>
    </svg>"##;
    let vb_abs_asset = compile_svg(vb_abs_svg, CompileOptions::default()).unwrap();
    assert!(matches!(vb_abs_asset.payload, IrPayload::Vector(_)));
}

#[test]
fn round6_va01_version_nested_css_viewbox_pct_repeat_gradient_and_paced_smil_regressions() {
    // Regression R6 #1: VA01 v1 binary payload is explicitly rejected with UnsupportedVersion(1).
    let sample_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" fill="#ff0000"/></svg>"##;
    let mut v1_bytes = compile_svg_to_bytes(sample_svg, CompileOptions::default()).unwrap();
    assert_eq!(v1_bytes[4], vecanim_ir::VA01_VERSION);
    v1_bytes[4] = 1;
    assert_eq!(
        CompiledAsset::decode(&v1_bytes).unwrap_err(),
        vecanim_ir::IrError::UnsupportedVersion(1)
    );
    assert_eq!(
        AssetRef::parse(&v1_bytes).unwrap_err(),
        vecanim_ir::IrError::UnsupportedVersion(1)
    );

    // Regression R6 #3: nested `<svg style="width:20px;height:20px" overflow="visible">` falls back to BakedFrames.
    let nested_css_size = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" width="100" height="100">
        <svg x="10" y="10" style="width:20px;height:20px" overflow="visible">
            <rect width="100%" height="100%" fill="#ff0000"/>
        </svg>
    </svg>"##;
    let ncs_asset = compile_svg(nested_css_size, CompileOptions::default()).unwrap();
    assert!(matches!(ncs_asset.payload, IrPayload::BakedFrames { .. }));

    // Regression R6 #4: root `<svg stroke-width="10%">` with animated `viewBox` falls back to BakedFrames.
    let root_sw_pct = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100" stroke="#ff0000" stroke-width="10%">
        <animate attributeName="viewBox" values="0 0 100 100;0 0 200 200" dur="1s" fill="freeze"/>
        <line x1="10" y1="50" x2="90" y2="50"/>
    </svg>"##;
    let rsw_asset = compile_svg(root_sw_pct, CompileOptions::default()).unwrap();
    assert!(matches!(rsw_asset.payload, IrPayload::BakedFrames { .. }));

    // Regression R6 #5: `userSpaceOnUse` gradient with omitted `x2` (defaults to 100%) + animated `viewBox` falls back to BakedFrames.
    let grad_default_pct = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">
        <animate attributeName="viewBox" values="0 0 100 100;0 0 200 200" dur="1s" fill="freeze"/>
        <defs><linearGradient id="g" gradientUnits="userSpaceOnUse" x1="0"><stop offset="0" stop-color="#ff0000"/><stop offset="1" stop-color="#0000ff"/></linearGradient></defs>
        <rect x="0" y="0" width="50" height="50" fill="url(#g)"/>
    </svg>"##;
    let gdp_asset = compile_svg(grad_default_pct, CompileOptions::default()).unwrap();
    assert!(matches!(gdp_asset.payload, IrPayload::BakedFrames { .. }));

    // Regression R6 #6: unused `<defs>` element containing `%` length does NOT force animated `viewBox` fallback.
    let unused_defs_pct = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">
        <animate attributeName="viewBox" values="0 0 100 100;0 0 200 200" dur="1s" fill="freeze"/>
        <defs><rect id="unused" width="100%" height="100%" fill="#00ff00"/></defs>
        <rect x="0" y="0" width="50" height="50" fill="#ff0000"/>
    </svg>"##;
    let udp_asset = compile_svg(unused_defs_pct, CompileOptions::default()).unwrap();
    assert!(
        matches!(udp_asset.payload, IrPayload::Vector(_)),
        "unused <defs> % must not block Vector lowering"
    );

    // Regression R6 #11: fractional `repeatCount="1.0000005"` with `fill="freeze"` freezes near 0.0, NOT 1.0.
    let frac_rep_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" width="20" height="20">
        <rect width="20" height="20" fill="#ff0000">
            <animate attributeName="opacity" values="0;1" dur="1s" repeatCount="1.0000005" fill="freeze"/>
        </rect>
    </svg>"##;
    let fr_asset = compile_svg(frac_rep_svg, CompileOptions::default()).unwrap();
    assert!(matches!(fr_asset.payload, IrPayload::Vector(_)));
    let fr_end = rasterize_rgba(
        &fr_asset,
        20,
        20,
        RenderOptions {
            time_secs: Some(2.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        fr_end[(10 * 20 + 10) * 4 + 3] <= 2,
        "repeatCount=1.0000005 freeze must stay near opacity 0, not snap to 1"
    );

    // Regression R6 #12: coincident gradient stops at offset=0.5 match resvg at exact x=9 (`t=0.5`) across alloc and stream.
    let mut mid_stops = String::from(r##"<stop offset="0.5" stop-color="#ff0000"/>"##);
    for _ in 1..16 {
        mid_stops.push_str(r##"<stop offset="0.5" stop-color="#00ff00"/>"##);
    }
    mid_stops.push_str(r##"<stop offset="0.5" stop-color="#0000ff"/>"##);
    let mid_grad_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 19 16" width="19" height="16">
            <defs><linearGradient id="m">{mid_stops}</linearGradient></defs>
            <rect x="0" y="0" width="19" height="16" fill="url(#m)"/>
        </svg>"##
    );
    let mid_bytes = compile_svg_to_bytes(&mid_grad_svg, CompileOptions::default()).unwrap();
    let mid_asset = CompiledAsset::decode(&mid_bytes).unwrap();
    let mid_alloc = rasterize_rgba(&mid_asset, 19, 16, RenderOptions::default()).unwrap();
    let mid_ref = AssetRef::parse(&mid_bytes).unwrap();
    let mut mid_stream = vec![0u8; 19 * 16 * 4];
    let mut mid_surf = Rgba8888Surface::new(19, 16, &mut mid_stream).unwrap();
    let mut cells = [CellNode::default(); 512];
    render_stream(&mid_ref, RenderOptions::default(), &mut mid_surf, &mut cells, &mut [], None).unwrap();
    mid_surf.unpremultiply_in_place();
    assert_eq!(mid_stream, mid_alloc);
    let resvg_mid = render_resvg_rgba(&mid_grad_svg, 19, 16);
    assert_eq!(
        &mid_alloc[(8 * 19 + 9) * 4..(8 * 19 + 9) * 4 + 4],
        &resvg_mid[(8 * 19 + 9) * 4..(8 * 19 + 9) * 4 + 4],
        "exact t=0.5 column on coincident stops must match resvg"
    );

    // Regression R6 #13: SMIL `calcMode="paced"` distributes segment timing by value distance (`0;10;100` -> x=50 at t=0.5s).
    let paced_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 20" width="120" height="20">
        <rect x="0" y="0" width="20" height="20" fill="#ff0000">
            <animate attributeName="x" values="0;10;100" calcMode="paced" dur="1s" fill="freeze"/>
        </rect>
    </svg>"##;
    let paced_asset = compile_svg(paced_svg, CompileOptions::default()).unwrap();
    assert!(matches!(paced_asset.payload, IrPayload::Vector(_)));
    let paced_mid = rasterize_rgba(
        &paced_asset,
        120,
        20,
        RenderOptions {
            time_secs: Some(0.5),
            ..Default::default()
        },
    )
    .unwrap();
    // Paced x at t=0.5s is 50 (covers [50..70]), NOT linear 10 (which would cover [10..30]).
    assert_eq!(
        &paced_mid[(10 * 120 + 60) * 4..(10 * 120 + 60) * 4 + 4],
        &[255, 0, 0, 255],
        "paced rect must be at x=50..70 at t=0.5s"
    );
    assert_eq!(
        paced_mid[(10 * 120 + 20) * 4 + 3],
        0,
        "paced rect must NOT linger at linear x=10..30 at t=0.5s"
    );
}

#[test]
fn round7_paced_rotate_exact_repeat_count_and_clippath_origin_regressions() {
    // Regression R7 #1: SMIL `calcMode="paced"` on `rotate` measures angle delta only (ignoring cx, cy).
    let paced_rot_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100" width="200" height="100">
        <circle cx="120" cy="50" r="8" fill="#ff0000">
            <animateTransform attributeName="transform" type="rotate" calcMode="paced" dur="1s"
                values="0 0 50;90 120 50;180 120 50" fill="freeze"/>
        </circle>
    </svg>"##;
    let pr_asset = compile_svg(paced_rot_svg, CompileOptions::default()).unwrap();
    assert!(matches!(pr_asset.payload, IrPayload::Vector(_)));
    let pr_mid = rasterize_rgba(
        &pr_asset,
        200,
        100,
        RenderOptions {
            time_secs: Some(0.5),
            ..Default::default()
        },
    )
    .unwrap();
    // At t=0.5s, angle=90 deg around (120, 50) keeps circle centered at (120, 50).
    assert_eq!(
        &pr_mid[(50 * 200 + 120) * 4..(50 * 200 + 120) * 4 + 4],
        &[255, 0, 0, 255],
        "paced rotate at t=0.5s must keep circle centered at (120, 50)"
    );

    // Regression R7 #5: integer SMIL `repeatCount="9999"` with `dur="60ms"` freezes at opacity=1, not 0.
    let rep9999_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" width="20" height="20">
        <rect width="20" height="20" fill="#ff0000">
            <animate attributeName="opacity" values="0;1" dur="60ms" repeatCount="9999" fill="freeze"/>
        </rect>
    </svg>"##;
    let rep_asset = compile_svg(rep9999_svg, CompileOptions::default()).unwrap();
    assert!(matches!(rep_asset.payload, IrPayload::Vector(_)));
    let rep_end = rasterize_rgba(
        &rep_asset,
        20,
        20,
        RenderOptions {
            time_secs: Some(600.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        &rep_end[(10 * 20 + 10) * 4..(10 * 20 + 10) * 4 + 4],
        &[255, 0, 0, 255],
        "exact integer repeatCount=9999 must freeze at opacity=1"
    );

    // Regression R7 #6: animated `viewBox` with `<clipPath transform-origin="50% 50%">` or `center`
    // falls back to BakedFrames so viewBox-relative clipPath origin updates dynamically.
    let clip_origin_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">
        <animate attributeName="viewBox" values="0 0 100 100;0 0 200 200" dur="1s" fill="freeze"/>
        <defs>
            <clipPath id="c" clipPathUnits="userSpaceOnUse" transform="scale(0.5)" transform-origin="50% 50%">
                <rect width="40" height="40"/>
            </clipPath>
        </defs>
        <rect width="200" height="200" fill="#ff0000" clip-path="url(#c)"/>
    </svg>"##;
    let co_asset = compile_svg(clip_origin_svg, CompileOptions::default()).unwrap();
    assert!(matches!(co_asset.payload, IrPayload::BakedFrames { .. }));

    let keyword_origin_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">
        <animate attributeName="viewBox" values="0 0 100 100;0 0 200 200" dur="1s" fill="freeze"/>
        <rect width="40" height="40" fill="#ff0000" transform="scale(0.5)" transform-origin="center"/>
    </svg>"##;
    let ko_asset = compile_svg(keyword_origin_svg, CompileOptions::default()).unwrap();
    assert!(matches!(ko_asset.payload, IrPayload::BakedFrames { .. }));

    // Regression R8 #4: `transform-box: initial` resolves to `view-box`, so animated `viewBox`
    // with `transform-origin: 50% 50%` must fall back to BakedFrames.
    let initial_tbox_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">
        <style>@keyframes spin { from { transform: rotate(0deg); } to { transform: rotate(360deg); } }</style>
        <animate attributeName="viewBox" values="0 0 100 100;0 0 300 300" dur="1s" fill="freeze"/>
        <rect x="10" y="10" width="20" height="20" fill="#ff0000"
            style="transform-box:initial;transform-origin:50% 50%;animation:spin 1s linear forwards"/>
    </svg>"##;
    let itb_asset = compile_svg(initial_tbox_svg, CompileOptions::default()).unwrap();
    assert!(matches!(itb_asset.payload, IrPayload::BakedFrames { .. }));

    // Regression R13 #4: CSS `animation-direction: reverse` visibility track at exact keyframe
    // boundary (`dur=1.25s`, `20%` hidden, `t=1.0` -> `1 - 0.8 = 0.2`) must hide in both alloc and stream.
    let rev_css_vis_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20">
        <style>
            @keyframes blink {
                0% { visibility: visible; }
                20% { visibility: hidden; }
                100% { visibility: hidden; }
            }
            rect { animation: blink 1.25s linear reverse forwards; }
        </style>
        <rect width="20" height="20" fill="#ff0000"/>
    </svg>"##;
    let rcv_bytes = compile_svg_to_bytes(rev_css_vis_svg, CompileOptions::default()).unwrap();
    let rcv_asset = CompiledAsset::decode(&rcv_bytes).unwrap();
    assert!(matches!(rcv_asset.payload, IrPayload::Vector(_)));
    let rcv_10 = rasterize_rgba(
        &rcv_asset,
        20,
        20,
        RenderOptions {
            time_secs: Some(1.0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        rcv_10[(10 * 20 + 10) * 4 + 3],
        0,
        "CSS reverse visibility at t=1.0 (p=0.2) must be hidden"
    );
    let mut rcv_stream = [0u8; 20 * 20 * 4];
    let mut rcv_cells = [CellNode::default(); 256];
    let mut rcv_ov = [NodeOverride::default(); 8];
    {
        let mut s = Rgba8888Surface::new(20, 20, &mut rcv_stream).unwrap();
        render_stream(
            &AssetRef::parse(&rcv_bytes).unwrap(),
            RenderOptions {
                time_secs: Some(1.0),
                ..Default::default()
            },
            &mut s,
            &mut rcv_cells,
            &mut rcv_ov,
            None,
        )
        .unwrap();
        s.unpremultiply_in_place();
    }
    assert_eq!(rcv_10, rcv_stream, "CSS reverse visibility stream must match alloc");
}

#[test]
fn round14_va01_v3_open_start_repeats_and_micro_gradient_precision_regressions() {
    // VA01 v2/v3 blobs are explicitly rejected now that schema requires >= v4 (integer-ms timebase).
    let tiny_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="#ff0000"/></svg>"##;
    let mut old_bytes = compile_svg_to_bytes(tiny_svg, CompileOptions::default()).unwrap();
    assert_eq!(old_bytes[4], vecanim_ir::VA01_VERSION);
    for old_ver in [2u8, 3u8] {
        old_bytes[4] = old_ver;
        assert_eq!(
            CompiledAsset::decode(&old_bytes).unwrap_err(),
            vecanim_ir::IrError::UnsupportedVersion(old_ver)
        );
        assert_eq!(
            AssetRef::parse(&old_bytes).unwrap_err(),
            vecanim_ir::IrError::UnsupportedVersion(old_ver)
        );
    }

    // Regression R14 #4: `open_start_closed_end` honors multiple repeats, indefinite, and `Alternate`.
    let rep2 = IrTrackTiming {
        begin_ms: 0,
        dur_ms: 1000,
        cycle_period_ms: None,
        active_dur_ms: Some(2000),
        fill_forwards: false,
        fill_backwards: false,
        open_start_closed_end: true,
        direction: IrDirection::Normal,
    };
    assert_eq!(eval_track_time(rep2, 0), None);
    assert_eq!(eval_track_time(rep2, 500), Some(500));
    assert_eq!(eval_track_time(rep2, 1000), Some(1000));
    assert_eq!(eval_track_time(rep2, 1500), Some(500));
    assert_eq!(eval_track_time(rep2, 2000), Some(1000));
    assert_eq!(eval_track_time(rep2, 2100), None);

    let rep2_alt = IrTrackTiming {
        direction: IrDirection::Alternate,
        ..rep2
    };
    assert_eq!(eval_track_time(rep2_alt, 250), Some(250));
    assert_eq!(eval_track_time(rep2_alt, 1250), Some(750));
    assert_eq!(eval_track_time(rep2_alt, 2000), Some(0));

    let rep_inf = IrTrackTiming {
        active_dur_ms: None,
        ..rep2
    };
    assert_eq!(eval_track_time(rep_inf, 3500), Some(500));
    assert_eq!(eval_track_time(rep_inf, 4000), Some(1000));

    // Regression R14 #8: non-zero linear gradient (`x1=0.5, x2=0.500001`, `len_sq ~ 1e-12`) must
    // pad red on the left and blue on the right instead of collapsing to solid blue (note: `resvg`'s
    // `tiny-skia` backend has a coarse `1/4096` degenerate cutoff, so assert exact SVG spec pixels,
    // `emit_svg` precision, and alloc/stream parity directly).
    let micro_axis_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10" width="10" height="10">
        <defs>
            <linearGradient id="g" x1="0.5" x2="0.500001">
                <stop offset="0" stop-color="red"/>
                <stop offset="1" stop-color="blue"/>
            </linearGradient>
        </defs>
        <rect width="10" height="10" fill="url(#g)"/>
    </svg>"##;
    let ma_bytes = compile_svg_to_bytes(micro_axis_svg, CompileOptions::default()).unwrap();
    let ma_asset = CompiledAsset::decode(&ma_bytes).unwrap();
    let ma_svg = emit_svg(&ma_asset, RenderOptions::default());
    assert!(
        ma_svg.contains(r#"x1="0.5""#) && ma_svg.contains(r#"x2="0.500001""#),
        "emit_svg must preserve micro gradient endpoints: {ma_svg}"
    );
    let ma_rgba = rasterize_rgba(&ma_asset, 10, 10, RenderOptions::default()).unwrap();
    assert_eq!(&ma_rgba[(5 * 10 + 2) * 4..(5 * 10 + 2) * 4 + 4], &[255, 0, 0, 255]);
    assert_eq!(&ma_rgba[(5 * 10 + 7) * 4..(5 * 10 + 7) * 4 + 4], &[0, 0, 255, 255]);
    let mut ma_stream = [0u8; 10 * 10 * 4];
    let mut ma_cells = [CellNode::default(); 256];
    {
        let mut s = Rgba8888Surface::new(10, 10, &mut ma_stream).unwrap();
        render_stream(
            &AssetRef::parse(&ma_bytes).unwrap(),
            RenderOptions::default(),
            &mut s,
            &mut ma_cells,
            &mut [],
            None,
        )
        .unwrap();
        s.unpremultiply_in_place();
    }
    assert_eq!(ma_rgba, ma_stream, "micro gradient axis stream must match alloc");

    // Regression R14 #9: tiny stop span (`2^-20 < 1e-6`) over a long gradient axis (`2^24`) must
    // smoothly interpolate across the 16px canvas instead of snapping to solid blue.
    let micro_span_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16">
        <defs>
            <linearGradient id="g" gradientUnits="userSpaceOnUse" x1="0" x2="16777216">
                <stop offset="0" stop-color="red"/>
                <stop offset="0.00000095367431640625" stop-color="blue"/>
            </linearGradient>
        </defs>
        <rect width="16" height="16" fill="url(#g)"/>
    </svg>"##;
    assert_matches_resvg("micro_stop_span_long_axis", micro_span_svg, 16, RenderOptions::default(), 1.5);
    let ms_bytes = compile_svg_to_bytes(micro_span_svg, CompileOptions::default()).unwrap();
    let ms_alloc =
        rasterize_rgba(&CompiledAsset::decode(&ms_bytes).unwrap(), 16, 16, RenderOptions::default()).unwrap();
    assert!(
        ms_alloc[(8 * 16) * 4] > 235 && ms_alloc[(8 * 16) * 4 + 2] < 20,
        "x=0 must be near red, got {:?}",
        &ms_alloc[(8 * 16) * 4..(8 * 16) * 4 + 4]
    );
    let mut ms_stream = [0u8; 16 * 16 * 4];
    let mut cells = [CellNode::default(); 256];
    {
        let mut s = Rgba8888Surface::new(16, 16, &mut ms_stream).unwrap();
        render_stream(
            &AssetRef::parse(&ms_bytes).unwrap(),
            RenderOptions::default(),
            &mut s,
            &mut cells,
            &mut [],
            None,
        )
        .unwrap();
        s.unpremultiply_in_place();
    }
    assert_eq!(ms_alloc, ms_stream, "micro stop span stream must match alloc");
}

#[test]
fn round15_open_cycle_period_f64_linear_grad_and_emit_svg_small_rect_regressions() {
    // Regression R15 #1: open-start cyclic track with positive `begin < cycle_period` must not
    // prematurely jump to cycle k=1 across the period origin.
    let shifted_open = IrTrackTiming {
        begin_ms: 750,
        dur_ms: 250,
        cycle_period_ms: Some(1000),
        active_dur_ms: Some(500),
        fill_forwards: false,
        fill_backwards: false,
        open_start_closed_end: true,
        direction: IrDirection::Normal,
    };
    assert_eq!(eval_track_time(shifted_open, 1125), Some(125));

    // Regression R15 #2: back-to-back open-start cycles `(1000, 2000]`, `(2000, 3000]` must keep
    // `t=2000` at the closed end of cycle 0 (`Some(1000)`), not drop it at cycle 1's open start.
    let back_to_back = IrTrackTiming {
        begin_ms: 1000,
        dur_ms: 1000,
        cycle_period_ms: Some(1000),
        active_dur_ms: Some(1000),
        fill_forwards: false,
        fill_backwards: false,
        open_start_closed_end: true,
        direction: IrDirection::Normal,
    };
    assert_eq!(eval_track_time(back_to_back, 2000), Some(1000));

    // Regression R15 #10: micro stop span at non-zero offset `0.5..0.5+2^-24` over a 2^28 axis
    // must keep f64 projection & stop lerp precision in both alloc and streaming.
    let offset_micro_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16">
        <defs>
            <linearGradient id="g" gradientUnits="userSpaceOnUse" x1="-134217728" x2="134217728">
                <stop offset="0.5" stop-color="red"/>
                <stop offset="0.500000059604644775390625" stop-color="blue"/>
            </linearGradient>
        </defs>
        <rect width="16" height="16" fill="url(#g)"/>
    </svg>"##;
    let om_bytes = compile_svg_to_bytes(offset_micro_svg, CompileOptions::default()).unwrap();
    let om_alloc =
        rasterize_rgba(&CompiledAsset::decode(&om_bytes).unwrap(), 16, 16, RenderOptions::default()).unwrap();
    assert_eq!(&om_alloc[(8 * 16 + 7) * 4..(8 * 16 + 7) * 4 + 4], &[135, 0, 120, 255]);
    assert_eq!(&om_alloc[(8 * 16 + 8) * 4..(8 * 16 + 8) * 4 + 4], &[120, 0, 135, 255]);
    let mut om_stream = [0u8; 16 * 16 * 4];
    let mut cells = [CellNode::default(); 256];
    {
        let mut s = Rgba8888Surface::new(16, 16, &mut om_stream).unwrap();
        render_stream(
            &AssetRef::parse(&om_bytes).unwrap(),
            RenderOptions::default(),
            &mut s,
            &mut cells,
            &mut [],
            None,
        )
        .unwrap();
        s.unpremultiply_in_place();
    }
    assert_eq!(om_alloc, om_stream);

    // Regression R15 #11: `emit_svg` must not drop tiny non-zero rect coordinates (`x=5e-7`) under large scale.
    let tiny_rect_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 30 20" width="30" height="20">
        <rect x="0.0000005" width="0.000001" height="0.000001" transform="scale(20000000)" fill="#ff0000"/>
    </svg>"##;
    let tr_asset = compile_svg(tiny_rect_svg, CompileOptions::default()).unwrap();
    let tr_emitted = emit_svg(&tr_asset, RenderOptions::default());
    assert!(
        tr_emitted.contains(r#"x="0.0000005""#),
        "emit_svg dropped tiny non-zero x: {tr_emitted}"
    );
    assert_matches_resvg("tiny_scaled_rect_x", tiny_rect_svg, 30, RenderOptions::default(), 1.5);

    // Regression R16 #6: exact f64 linear gradient projection `num / len_sq` on `x1=0, x2=65` at
    // `x=32.5` must hit exact `0.5` and select the second coincident stop (blue), not red.
    let grad65_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 65 10" width="65" height="10">
        <defs>
            <linearGradient id="g" gradientUnits="userSpaceOnUse" x1="0" x2="65">
                <stop offset="0.5" stop-color="red"/>
                <stop offset="0.5" stop-color="blue"/>
            </linearGradient>
        </defs>
        <rect width="65" height="10" fill="url(#g)"/>
    </svg>"##;
    let g65_asset = compile_svg(grad65_svg, CompileOptions::default()).unwrap();
    let g65_rgba = rasterize_rgba(&g65_asset, 65, 10, RenderOptions::default()).unwrap();
    assert_eq!(
        &g65_rgba[(5 * 65 + 32) * 4..(5 * 65 + 32) * 4 + 4],
        &[0, 0, 255, 255],
        "exact midpoint t=0.5 on 65px gradient must select second stop (blue)"
    );

    // Regression R16 #7: `emit_svg` must keep `stroke-miterlimit="4.00008"` instead of dropping it as 4.0.
    let miter_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 80" width="120" height="80">
        <path d="M10 20 L80 20 L10 58.7294" fill="none" stroke="red" stroke-width="10" stroke-linejoin="miter" stroke-miterlimit="4.00008"/>
    </svg>"##;
    let m_asset = compile_svg(miter_svg, CompileOptions::default()).unwrap();
    let m_emitted = emit_svg(&m_asset, RenderOptions::default());
    assert!(
        m_emitted.contains(r#"stroke-miterlimit="4.00008""#),
        "emit_svg dropped critical miterlimit: {m_emitted}"
    );

    // Regression R17 #5: default `objectBoundingBox` linear gradient on `width=25` must hit exact
    // `t=0.5` at pixel `(12, 4)` (`x=12.5`) via f64 adjugate projection and pick blue, not red.
    let obb25_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="25" height="8" viewBox="0 0 25 8">
        <defs>
            <linearGradient id="g">
                <stop offset="0.5" stop-color="red"/>
                <stop offset="0.5" stop-color="blue"/>
            </linearGradient>
        </defs>
        <rect width="25" height="8" fill="url(#g)"/>
    </svg>"##;
    let obb25_asset = compile_svg(obb25_svg, CompileOptions::default()).unwrap();
    let obb25_rgba = rasterize_rgba(&obb25_asset, 25, 8, RenderOptions::default()).unwrap();
    assert_eq!(
        &obb25_rgba[(4 * 25 + 12) * 4..(4 * 25 + 12) * 4 + 4],
        &[0, 0, 255, 255],
        "exact midpoint t=0.5 on width=25 OBB gradient must select blue"
    );
}

#[test]
fn round18_scaled_radial_64_zero_dash_and_text_current_color_regressions() {
    // 1. Regression R18 #6: non-concentric radial gradient with small `r=0.0001` and large
    // `gradientTransform="scale(100000)"` must be scale-invariant and match `r=10, fx=5`.
    let scaled_radial_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20">
        <defs>
            <radialGradient id="g" gradientUnits="userSpaceOnUse"
                cx="0" cy="0" r="0.0001" fx="0.00005" fy="0"
                gradientTransform="scale(100000)">
                <stop offset="0.5" stop-color="red"/>
                <stop offset="0.5" stop-color="blue"/>
            </radialGradient>
        </defs>
        <rect width="20" height="20" fill="url(#g)"/>
    </svg>"##;
    let direct_radial_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20">
        <defs>
            <radialGradient id="g" gradientUnits="userSpaceOnUse"
                cx="0" cy="0" r="10" fx="5" fy="0">
                <stop offset="0.5" stop-color="red"/>
                <stop offset="0.5" stop-color="blue"/>
            </radialGradient>
        </defs>
        <rect width="20" height="20" fill="url(#g)"/>
    </svg>"##;
    let sr_asset = compile_svg(scaled_radial_svg, CompileOptions::default()).unwrap();
    let dr_asset = compile_svg(direct_radial_svg, CompileOptions::default()).unwrap();
    let sr_rgba = rasterize_rgba(&sr_asset, 20, 20, RenderOptions::default()).unwrap();
    let dr_rgba = rasterize_rgba(&dr_asset, 20, 20, RenderOptions::default()).unwrap();
    assert_eq!(
        &sr_rgba[(9) * 4..(9) * 4 + 4],
        &[0, 0, 255, 255],
        "scaled non-concentric radial gradient at (9,0) must be blue"
    );
    assert_eq!(
        sr_rgba, dr_rgba,
        "scaled radial gradient must match geometrically identical unscaled radial gradient"
    );
    let sr_bytes = sr_asset.encode();
    let mut sr_stream = vec![0u8; 20 * 20 * 4];
    let mut sr_cells = vec![CellNode::default(); 2048];
    let mut sr_ov = vec![NodeOverride::default(); 32];
    {
        let mut s = Rgba8888Surface::new(20, 20, &mut sr_stream).unwrap();
        render_stream(
            &AssetRef::parse(&sr_bytes).unwrap(),
            RenderOptions::default(),
            &mut s,
            &mut sr_cells,
            &mut sr_ov,
            None,
        )
        .unwrap();
        s.unpremultiply_in_place();
    }
    assert_eq!(sr_rgba, sr_stream, "scaled radial gradient stream must match alloc");

    // 2. Regression R18 #7: 64 consecutive zero-length dashes followed by `10 10` must still draw.
    let zeros = vec!["0"; 64].join(" ");
    let dash64_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="44" height="20" viewBox="0 0 44 20">
            <path d="M2 10 H42" fill="none" stroke="black" stroke-width="4" stroke-linecap="butt" stroke-dasharray="{zeros} 10 10"/>
        </svg>"##
    );
    let d64_asset = compile_svg(&dash64_svg, CompileOptions::default()).unwrap();
    let d64_rgba = rasterize_rgba(&d64_asset, 44, 20, RenderOptions::default()).unwrap();
    assert_eq!(
        &d64_rgba[(10 * 44 + 5) * 4..(10 * 44 + 5) * 4 + 4],
        &[0, 0, 0, 255],
        "64 leading zero dashes followed by 10 10 must still stroke (5,10)"
    );
    assert_eq!(
        &d64_rgba[(10 * 44 + 17) * 4..(10 * 44 + 17) * 4 + 4],
        &[0, 0, 0, 0],
        "gap at (17,10) must stay transparent"
    );
    assert_eq!(
        &d64_rgba[(10 * 44 + 27) * 4..(10 * 44 + 27) * 4 + 4],
        &[0, 0, 0, 255],
        "second dash at (27,10) must be black"
    );

    // 3. Compiler-generated BakedFrames recolor slots (`\x01`) handle both selector-conflict
    // (`[fill="currentColor"]` -> root `color="#ff0000"`) and direct-rewrite SVGs cleanly without
    // corrupting `<text>` content, non-color attributes, `url(#currentColor)`, or CSS selectors.
    let conflict_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="40" viewBox="0 0 200 40">
        <style>.a[fill="currentColor"] { animation-name: currentColor; stroke: currentColor; }</style>
        <text x="0" y="30" id="currentColor" fill="currentColor" stroke="url(#currentColor)">currentColor</text>
    </svg>"##;
    let baked_conflict = compile_svg(
        conflict_svg,
        CompileOptions {
            prefer_vector: false,
            no_derivatives: false,
        },
    )
    .unwrap();
    let emitted_conflict = emit_svg(
        &baked_conflict,
        RenderOptions {
            color: Some(Rgb::new(255, 0, 0)),
            ..Default::default()
        },
    );
    assert!(
        emitted_conflict.contains(r##"color="#ff0000""##),
        "selector-conflict SVG must inject root color attr: {emitted_conflict}"
    );
    assert!(
        emitted_conflict.contains(r#"fill="currentColor""#),
        "fill attribute must remain currentColor so [fill=\"currentColor\"] still matches: {emitted_conflict}"
    );
    assert!(
        emitted_conflict.contains(">currentColor</text>"),
        "visible text node must not be modified: {emitted_conflict}"
    );
    assert!(
        emitted_conflict.contains(r#"id="currentColor""#),
        "non-color id attribute must not be modified: {emitted_conflict}"
    );
    assert!(
        emitted_conflict.contains(r#"stroke="url(#currentColor)""#),
        "url(#currentColor) paint server reference must not be modified: {emitted_conflict}"
    );
    assert!(
        emitted_conflict.contains(r#"[fill="currentColor"]"#),
        "CSS attribute selector must not be modified: {emitted_conflict}"
    );
    assert!(
        emitted_conflict.contains("animation-name: currentColor"),
        "non-color CSS property must not be modified: {emitted_conflict}"
    );

    let direct_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="40" viewBox="0 0 200 40">
        <style>.a { animation-name: currentColor; stroke: currentColor; }</style>
        <text x="0" y="30" id="currentColor" fill="currentColor" stroke="url(#currentColor)">currentColor</text>
    </svg>"##;
    let baked_direct = compile_svg(
        direct_svg,
        CompileOptions {
            prefer_vector: false,
            no_derivatives: false,
        },
    )
    .unwrap();
    let emitted_direct = emit_svg(
        &baked_direct,
        RenderOptions {
            color: Some(Rgb::new(255, 0, 0)),
            ..Default::default()
        },
    );
    assert!(
        emitted_direct.contains(r##"fill="#ff0000""##),
        "fill attribute should be replaced: {emitted_direct}"
    );
    assert!(
        emitted_direct.contains(">currentColor</text>"),
        "visible text node must not be modified: {emitted_direct}"
    );
    assert!(
        emitted_direct.contains(r#"id="currentColor""#),
        "non-color id attribute must not be modified: {emitted_direct}"
    );
    assert!(
        emitted_direct.contains(r#"stroke="url(#currentColor)""#),
        "url(#currentColor) paint server reference must not be modified: {emitted_direct}"
    );
    assert!(
        emitted_direct.contains("animation-name: currentColor"),
        "non-color CSS property must not be modified: {emitted_direct}"
    );
    assert!(
        emitted_direct.contains("stroke: #ff0000"),
        "CSS declaration value should be replaced: {emitted_direct}"
    );

    // 4. Regression R19: tiny valid radial gradient `r=1e-13` must fall back to final stop (blue)
    // rather than being dropped as singular when `m_unit` determinant underflows `1e-24`.
    let tiny_r_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8" viewBox="0 0 8 8">
        <defs>
            <radialGradient id="g" gradientUnits="userSpaceOnUse" cx="0" cy="0" r="0.0000000000001">
                <stop offset="0" stop-color="red"/>
                <stop offset="1" stop-color="blue"/>
            </radialGradient>
        </defs>
        <rect width="8" height="8" fill="url(#g)"/>
    </svg>"##;
    let tr_asset = compile_svg(tiny_r_svg, CompileOptions::default()).unwrap();
    let tr_rgba = rasterize_rgba(&tr_asset, 8, 8, RenderOptions::default()).unwrap();
    assert_eq!(
        &tr_rgba[(4 * 8 + 4) * 4..(4 * 8 + 4) * 4 + 4],
        &[0, 0, 255, 255],
        "tiny r=1e-13 radial gradient must render final stop (blue)"
    );

    // 5. Exact integer-ms `Steps(22, JumpEnd)` at `13/22` (`260/440`) and `15/22` (`300/440`, where
    // naive f64 `(300.0 / 440.0) * 22.0 = 14.999999999999998`), plus exact endpoint `lerp_f32`
    // parity for `Steps(1, JumpStart)` with large initial value `33554432`.
    use vecanim_ir::{
        IrChannel, IrDirection, IrKeyframe, IrPayload, IrSegEasing, IrStepPos, IrTrack, IrTrackTiming,
        IrTrackValue,
    };
    let mut step_asset = compile_svg(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4" viewBox="0 0 4 4"><rect width="1" height="4" fill="black"/></svg>"##,
        CompileOptions::default(),
    )
    .unwrap();
    let timing = IrTrackTiming {
        begin_ms: 0,
        dur_ms: 1000,
        cycle_period_ms: None,
        active_dur_ms: Some(1000),
        fill_forwards: true,
        fill_backwards: false,
        open_start_closed_end: false,
        direction: IrDirection::Normal,
    };
    if let IrPayload::Vector(ref mut scene) = step_asset.payload {
        scene.tracks.push(IrTrack {
            target_node: 0,
            channel: IrChannel::Opacity,
            timing,
            keyframes: vec![
                IrKeyframe {
                    time_ms: 0,
                    value: IrTrackValue::Scalar(0.0),
                    easing: IrSegEasing::Steps(22, IrStepPos::JumpEnd),
                },
                IrKeyframe {
                    time_ms: 440,
                    value: IrTrackValue::Scalar(1.0),
                    easing: IrSegEasing::Linear,
                },
                IrKeyframe {
                    time_ms: 1000,
                    value: IrTrackValue::Scalar(1.0),
                    easing: IrSegEasing::Linear,
                },
            ],
        });
        scene.tracks.push(IrTrack {
            target_node: 0,
            channel: IrChannel::RectX,
            timing,
            keyframes: vec![
                IrKeyframe {
                    time_ms: 0,
                    value: IrTrackValue::Scalar(33_554_432.0),
                    easing: IrSegEasing::Steps(1, IrStepPos::JumpStart),
                },
                IrKeyframe {
                    time_ms: 1000,
                    value: IrTrackValue::Scalar(1.0),
                    easing: IrSegEasing::Linear,
                },
            ],
        });
    }
    let step_bytes = step_asset.encode();
    let step_alloc = rasterize_rgba(
        &step_asset,
        4,
        4,
        RenderOptions {
            time_ms: Some(260),
            ..Default::default()
        },
    )
    .unwrap();
    let mut step_stream = vec![0u8; 4 * 4 * 4];
    let mut step_cells = vec![CellNode::default(); 256];
    let mut step_ov = vec![NodeOverride::default(); 8];
    {
        let mut s = Rgba8888Surface::new(4, 4, &mut step_stream).unwrap();
        render_stream(
            &AssetRef::parse(&step_bytes).unwrap(),
            RenderOptions {
                time_ms: Some(260),
                ..Default::default()
            },
            &mut s,
            &mut step_cells,
            &mut step_ov,
            None,
        )
        .unwrap();
        s.unpremultiply_in_place();
    }
    assert_eq!(
        step_alloc[(2 * 4 + 1) * 4 + 3],
        151,
        "Steps(22, JumpEnd) at exact 13/22 (260/440ms) must yield alpha 151 at x=1"
    );
    assert_eq!(
        step_alloc[(2 * 4) * 4 + 3],
        0,
        "RectX exact endpoint 1.0 must leave x=0 transparent"
    );
    assert_eq!(step_alloc, step_stream, "Steps exact endpoint stream must match alloc");

    let step15_alloc = rasterize_rgba(
        &step_asset,
        4,
        4,
        RenderOptions {
            time_ms: Some(300),
            ..Default::default()
        },
    )
    .unwrap();
    let mut step15_stream = vec![0u8; 4 * 4 * 4];
    {
        let mut s = Rgba8888Surface::new(4, 4, &mut step15_stream).unwrap();
        render_stream(
            &AssetRef::parse(&step_bytes).unwrap(),
            RenderOptions {
                time_ms: Some(300),
                ..Default::default()
            },
            &mut s,
            &mut step_cells,
            &mut step_ov,
            None,
        )
        .unwrap();
        s.unpremultiply_in_place();
    }
    assert_eq!(
        step15_alloc[(2 * 4 + 1) * 4 + 3],
        174,
        "Steps(22, JumpEnd) at exact 15/22 (300/440ms) must yield alpha 174"
    );
    assert_eq!(step15_alloc, step15_stream, "Steps 15/22 stream must match alloc");

    // Regression R20: huge `r=8e13` paired with tiny `scale(1e-13)` has `det(m_unit) == 64` and
    // must render visible radial gradient instead of being rejected by a pre-normalization `det(m)` check.
    let huge_r_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16">
        <defs>
            <radialGradient id="g" gradientUnits="userSpaceOnUse" cx="0" cy="0" r="80000000000000" gradientTransform="scale(0.0000000000001)">
                <stop offset="0" stop-color="red"/>
                <stop offset="1" stop-color="blue"/>
            </radialGradient>
        </defs>
        <rect width="16" height="16" fill="url(#g)"/>
    </svg>"##;
    let hr_asset = compile_svg(huge_r_svg, CompileOptions::default()).unwrap();
    let hr_rgba = rasterize_rgba(&hr_asset, 16, 16, RenderOptions::default()).unwrap();
    assert_eq!(hr_rgba[3], 255, "huge-r with tiny-scale radial gradient must render opaque");
    assert!(hr_rgba[0] > 200, "center pixel near (0,0) must be near red");
    assert_eq!(
        &hr_rgba[(12 * 16 + 12) * 4..(12 * 16 + 12) * 4 + 4],
        &[0, 0, 255, 255],
        "outer pixel past r=8 must be blue"
    );

    // Regression R21: exact singular radial gradient transform `matrix(1 1 53 53 0 0)` on OBB
    // rect (12.3 x 15) must remain rejected (`det(m) == 0.0`) rather than leaking through `m_unit`.
    let sing_r_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16">
        <defs>
            <radialGradient id="g" r="0.1" gradientTransform="matrix(1 1 53 53 0 0)">
                <stop offset="0" stop-color="red"/>
                <stop offset="1" stop-color="blue"/>
            </radialGradient>
        </defs>
        <rect width="12.3" height="15" fill="url(#g)"/>
    </svg>"##;
    let sr_sing = compile_svg(sing_r_svg, CompileOptions::default()).unwrap();
    let sr_sing_rgba = rasterize_rgba(&sr_sing, 16, 16, RenderOptions::default()).unwrap();
    assert_eq!(
        sr_sing_rgba[(5 * 16 + 5) * 4 + 3],
        0,
        "singular radial gradient matrix must stay transparent"
    );
}

#[test]
fn va01_v4_integer_ms_compiler_dash_folding_and_baked_color_slots() {
    // 1. Pillar 1 (VA01 v4 integer-ms timebase): Alternate / AlternateReverse / Reverse and
    // fractional active_dur_ms evaluate purely in integer u64 milliseconds with zero drift.
    let alt_rev = IrTrackTiming {
        begin_ms: 100,
        dur_ms: 400,
        cycle_period_ms: None,
        active_dur_ms: Some(1000), // 2.5 cycles: [100..500), [500..900), [900..1100)
        fill_forwards: true,
        fill_backwards: true,
        open_start_closed_end: false,
        direction: IrDirection::AlternateReverse,
    };
    assert_eq!(eval_track_time(alt_rev, 0), Some(400));
    assert_eq!(eval_track_time(alt_rev, 100), Some(400));
    assert_eq!(eval_track_time(alt_rev, 200), Some(300));
    assert_eq!(eval_track_time(alt_rev, 500), Some(0));
    assert_eq!(eval_track_time(alt_rev, 600), Some(100));
    assert_eq!(eval_track_time(alt_rev, 900), Some(400));
    assert_eq!(eval_track_time(alt_rev, 1099), Some(201));
    assert_eq!(eval_track_time(alt_rev, 1100), Some(200));
    assert_eq!(eval_track_time(alt_rev, 5000), Some(200));

    // 2. Pillar 2 (Compiler-side dasharray zero-segment folding):
    // 2a. 1022 leading zero dashes + `1 1` on a 2052px butt-capped stroke collapses to `[1.0, 1.0]`
    // at compile time and paints cleanly past x=2048 in both alloc and zero-alloc streaming.
    let zeros_1022 = vec!["0"; 1022].join(" ");
    let butt_dash_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="2052" height="4" viewBox="0 0 2052 4">
            <path d="M0 2 H2052" fill="none" stroke="#ff0000" stroke-width="2" stroke-linecap="butt" stroke-dasharray="{zeros_1022} 1 1"/>
        </svg>"##
    );
    let butt_bytes = compile_svg_to_bytes(&butt_dash_svg, CompileOptions::default()).unwrap();
    let butt_asset = CompiledAsset::decode(&butt_bytes).unwrap();
    let IrPayload::Vector(ref butt_scene) = butt_asset.payload else {
        panic!("expected Vector payload");
    };
    let IrNode::Shape(ref butt_shape) = butt_scene.nodes[0] else {
        panic!("expected shape");
    };
    assert_eq!(butt_shape.stroke_dasharray, vec![1.0, 1.0]);
    let butt_rgba = rasterize_rgba(&butt_asset, 2052, 4, RenderOptions::default()).unwrap();
    assert_eq!(&butt_rgba[(2 * 2052 + 2048) * 4..(2 * 2052 + 2048) * 4 + 4], &[255, 0, 0, 255]);
    assert_eq!(butt_rgba[(2 * 2052 + 2049) * 4 + 3], 0);
    assert_eq!(&butt_rgba[(2 * 2052 + 2050) * 4..(2 * 2052 + 2050) * 4 + 4], &[255, 0, 0, 255]);

    // 2b. With `stroke-linecap="round"`, folding preserves a single `[0.0, 0.0]` pair so zero-length
    // round dot caps at offset 0 are retained without repeating 511 redundant copies.
    let round_dash_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="12" viewBox="0 0 32 12">
            <path d="M4 6 H28" fill="none" stroke="#ff0000" stroke-width="4" stroke-linecap="round" stroke-dasharray="{zeros_1022} 4 8"/>
        </svg>"##
    );
    let round_asset = compile_svg(&round_dash_svg, CompileOptions::default()).unwrap();
    let IrPayload::Vector(ref round_scene) = round_asset.payload else {
        panic!("expected Vector payload");
    };
    let IrNode::Shape(ref round_shape) = round_scene.nodes[0] else {
        panic!("expected shape");
    };
    assert_eq!(round_shape.stroke_dasharray, vec![0.0, 0.0, 4.0, 8.0]);

    // 2c. Leading `[0, 5, 10, 5]` preserves its leading gap phase (first 5px gap, then 10px dash).
    let gap_phase_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="8" viewBox="0 0 24 8">
        <path d="M0 4 H24" fill="none" stroke="#ff0000" stroke-width="4" stroke-linecap="butt" stroke-dasharray="0 5 10 5"/>
    </svg>"##;
    let gp_asset = compile_svg(gap_phase_svg, CompileOptions::default()).unwrap();
    let gp_rgba = rasterize_rgba(&gp_asset, 24, 8, RenderOptions::default()).unwrap();
    assert_eq!(gp_rgba[(4 * 24 + 2) * 4 + 3], 0, "leading 5px gap must stay transparent");
    assert_eq!(
        &gp_rgba[(4 * 24 + 10) * 4..(4 * 24 + 10) * 4 + 4],
        &[255, 0, 0, 255],
        "dash at x=5..15 must be red"
    );

    // 3. Pillar 3 (Compiler-generated BakedFrames `\x01` recolor slots):
    // 3a. XML character entities (`&#67;` and `&#32;`) resolve into baked color slots at compile time.
    let entity_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20">
        <rect x="0" y="0" width="10" height="20" fill="current&#67;olor"/>
        <rect x="10" y="0" width="10" height="20" style="fill:&#32;currentColor"/>
    </svg>"##;
    let ent_baked = compile_svg(
        entity_svg,
        CompileOptions {
            prefer_vector: false,
            no_derivatives: false,
        },
    )
    .unwrap();
    let IrPayload::BakedFrames { ref static_svg, .. } = ent_baked.payload else {
        panic!("expected BakedFrames");
    };
    assert!(static_svg.contains(vecanim_ir::BAKED_COLOR_SLOT));
    let ent_red = emit_svg(
        &ent_baked,
        RenderOptions {
            color: Some(Rgb::new(255, 0, 0)),
            ..Default::default()
        },
    );
    let ent_px = render_resvg_rgba(&ent_red, 20, 20);
    assert_eq!(&ent_px[(10 * 20 + 5) * 4..(10 * 20 + 5) * 4 + 4], &[255, 0, 0, 255]);
    assert_eq!(&ent_px[(10 * 20 + 15) * 4..(10 * 20 + 15) * 4 + 4], &[255, 0, 0, 255]);

    // 3b. CSS selector `[fill="currentColor"]` remains intact so the rect stays transparent while
    // the visible circle recolors to red (and defaults to black when `color: None`).
    let sel_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20">
        <style>rect[fill="currentColor"] { opacity: 0; }</style>
        <rect x="0" y="0" width="10" height="20" fill="currentColor"/>
        <circle cx="15" cy="10" r="4" fill="currentColor"/>
    </svg>"##;
    let sel_baked = compile_svg(
        sel_svg,
        CompileOptions {
            prefer_vector: false,
            no_derivatives: false,
        },
    )
    .unwrap();
    let sel_red = emit_svg(
        &sel_baked,
        RenderOptions {
            color: Some(Rgb::new(255, 0, 0)),
            ..Default::default()
        },
    );
    let sel_red_px = render_resvg_rgba(&sel_red, 20, 20);
    assert_eq!(sel_red_px[(10 * 20 + 5) * 4 + 3], 0, "rect[fill=currentColor] must stay hidden");
    assert_eq!(
        &sel_red_px[(10 * 20 + 15) * 4..(10 * 20 + 15) * 4 + 4],
        &[255, 0, 0, 255],
        "circle must inherit #ff0000"
    );

    let sel_def = emit_svg(&sel_baked, RenderOptions::default());
    let sel_def_px = render_resvg_rgba(&sel_def, 20, 20);
    assert_eq!(
        sel_def_px[(10 * 20 + 5) * 4 + 3],
        0,
        "rect[fill=currentColor] must stay hidden for default color"
    );
    assert_eq!(
        &sel_def_px[(10 * 20 + 15) * 4..(10 * 20 + 15) * 4 + 4],
        &[0, 0, 0, 255],
        "circle must render black for default color"
    );

    // 4. Cross-review regression fixes on VA01 v4:
    // 4a. `CurrentColorStrategy::Blocked` BakedFrames must NOT fall back to `replace_current_color_fast`.
    let blocked_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20" viewBox="0 0 40 20" color="#000">
        <style>rect[fill="currentColor"] { opacity: 0; }</style>
        <rect width="10" height="20" fill="currentColor"/>
        <text x="12" y="15">currentColor</text>
    </svg>"##;
    let blocked_baked = compile_svg(
        blocked_svg,
        CompileOptions {
            prefer_vector: false,
            no_derivatives: false,
        },
    )
    .unwrap();
    let blocked_emitted = emit_svg(
        &blocked_baked,
        RenderOptions {
            color: Some(Rgb::new(255, 0, 0)),
            ..Default::default()
        },
    );
    assert!(
        blocked_emitted.contains(">currentColor</text>"),
        "Blocked BakedFrames must not corrupt text: {blocked_emitted}"
    );
    assert!(
        blocked_emitted.contains(r#"rect[fill="currentColor"]"#),
        "Blocked BakedFrames must not corrupt selector: {blocked_emitted}"
    );
    assert!(
        blocked_emitted.contains(r#"fill="currentColor""#),
        "Blocked BakedFrames must preserve fill attr: {blocked_emitted}"
    );

    // 4b. Negative CSS `animation-delay` and SMIL `begin` round-trip via signed `i32` zigzag varint.
    let neg_css_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20">
        <style>
            @keyframes fade { from { opacity: 0; } to { opacity: 1; } }
            rect { animation: fade 2s linear -1s forwards; }
        </style>
        <rect width="20" height="20" fill="#ff0000"/>
    </svg>"##;
    let neg_css_bytes = compile_svg_to_bytes(neg_css_svg, CompileOptions::default()).unwrap();
    let neg_css_asset = CompiledAsset::decode(&neg_css_bytes).unwrap();
    assert!(matches!(neg_css_asset.payload, IrPayload::Vector(_)));
    let neg_t0 = rasterize_rgba(
        &neg_css_asset,
        20,
        20,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let neg_t1000 = rasterize_rgba(
        &neg_css_asset,
        20,
        20,
        RenderOptions {
            time_ms: Some(1000),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        (125..=130).contains(&neg_t0[(10 * 20 + 10) * 4 + 3]),
        "delay=-1s on 2s dur must be ~0.5 opacity at t=0ms, got {}",
        neg_t0[(10 * 20 + 10) * 4 + 3]
    );
    assert_eq!(
        neg_t1000[(10 * 20 + 10) * 4 + 3],
        255,
        "delay=-1s on 2s dur must freeze at 1.0 by t=1000ms"
    );
    let mut neg_stream = [0u8; 20 * 20 * 4];
    let mut neg_cells = [CellNode::default(); 256];
    let mut neg_ov = [NodeOverride::default(); 8];
    {
        let mut s = Rgba8888Surface::new(20, 20, &mut neg_stream).unwrap();
        render_stream(
            &AssetRef::parse(&neg_css_bytes).unwrap(),
            RenderOptions {
                time_ms: Some(0),
                ..Default::default()
            },
            &mut s,
            &mut neg_cells,
            &mut neg_ov,
            None,
        )
        .unwrap();
        s.unpremultiply_in_place();
    }
    assert_eq!(neg_t0, neg_stream, "negative begin_ms stream must match alloc");

    let neg_smil_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="10" viewBox="0 0 100 10">
        <rect x="0" y="0" width="10" height="10" fill="#ff0000">
            <animate attributeName="x" from="0" to="90" begin="-0.5s" dur="1s" fill="freeze"/>
        </rect>
    </svg>"##;
    let neg_smil_asset = compile_svg(neg_smil_svg, CompileOptions::default()).unwrap();
    let ns_t0 = rasterize_rgba(
        &neg_smil_asset,
        100,
        10,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        &ns_t0[(5 * 100 + 50) * 4..(5 * 100 + 50) * 4 + 4],
        &[255, 0, 0, 255],
        "SMIL begin=-0.5s must place rect at x=45..55 at t=0ms"
    );

    // 4c. Non-integer-ms `dur="100.4ms"` with finite integer `repeatCount="100"` & `"2"` freezes at end (x=90).
    for rep in ["2", "100"] {
        let rep_svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="10" viewBox="0 0 100 10">
                <rect x="0" y="0" width="10" height="10" fill="#ff0000">
                    <animate attributeName="x" from="0" to="90" dur="100.4ms" repeatCount="{rep}" fill="freeze"/>
                </rect>
            </svg>"##
        );
        let rep_asset = compile_svg(&rep_svg, CompileOptions::default()).unwrap();
        let rep_end = rasterize_rgba(
            &rep_asset,
            100,
            10,
            RenderOptions {
                time_ms: Some(20_000),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            &rep_end[(5 * 100 + 95) * 4..(5 * 100 + 95) * 4 + 4],
            &[255, 0, 0, 255],
            "SMIL 100.4ms * {rep} must freeze at x=90"
        );
    }
    let css_rep_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="10" viewBox="0 0 100 10">
        <style>@keyframes mv { from { transform: translateX(0px); } to { transform: translateX(90px); } } rect { animation: mv 100.4ms linear 100 forwards; }</style>
        <rect x="0" y="0" width="10" height="10" fill="#ff0000"/>
    </svg>"##;
    let css_rep_asset = compile_svg(css_rep_svg, CompileOptions::default()).unwrap();
    let css_rep_end = rasterize_rgba(
        &css_rep_asset,
        100,
        10,
        RenderOptions {
            time_ms: Some(20_000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        &css_rep_end[(5 * 100 + 95) * 4..(5 * 100 + 95) * 4 + 4],
        &[255, 0, 0, 255],
        "CSS 100.4ms * 100 must freeze at x=90"
    );

    // 4d. SMIL discrete `keyTimes="0;0.6"` on `dur="1s"` flips at exact `600ms`, not `601ms`.
    let smil_disc_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="10" viewBox="0 0 100 10">
        <rect x="0" y="0" width="10" height="10" fill="#ff0000">
            <animate attributeName="x" values="0;90" keyTimes="0;0.6" calcMode="discrete" dur="1s" fill="freeze"/>
        </rect>
    </svg>"##;
    let sd_asset = compile_svg(smil_disc_svg, CompileOptions::default()).unwrap();
    let sd_599 = rasterize_rgba(
        &sd_asset,
        100,
        10,
        RenderOptions {
            time_ms: Some(599),
            ..Default::default()
        },
    )
    .unwrap();
    let sd_600 = rasterize_rgba(
        &sd_asset,
        100,
        10,
        RenderOptions {
            time_ms: Some(600),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        &sd_599[(5 * 100 + 5) * 4..(5 * 100 + 5) * 4 + 4],
        &[255, 0, 0, 255],
        "599ms must stay at x=0"
    );
    assert_eq!(
        &sd_600[(5 * 100 + 95) * 4..(5 * 100 + 95) * 4 + 4],
        &[255, 0, 0, 255],
        "600ms must jump to x=90"
    );

    // 4e. Micro-viewBox positive dasharray entries (`< 1e-6`) must not be deleted by `canonicalize_dash_array`.
    let micro_dash_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 0.00001 0.000001" width="100" height="10">
        <path d="M0 0.0000005 H0.00001" fill="none" stroke="black" stroke-width="0.0000004" stroke-linecap="butt" stroke-dasharray="0.0000008 0.0000008 0.000002 0.000002"/>
    </svg>"##;
    let md_asset = compile_svg(micro_dash_svg, CompileOptions::default()).unwrap();
    let IrPayload::Vector(ref md_scene) = md_asset.payload else {
        panic!("expected Vector");
    };
    let IrNode::Shape(ref md_shape) = md_scene.nodes[0] else {
        panic!("expected shape");
    };
    assert_eq!(md_shape.stroke_dasharray.len(), 4, "positive sub-1e-6 dashes must be preserved");

    // 4f. Public `IrSegEasing::Steps(n, JumpEnd).evaluate_ms(span, span)` returns `1.0`.
    use vecanim_ir::{IrSegEasing, IrStepPos};
    assert_eq!(IrSegEasing::Steps(4, IrStepPos::JumpEnd).evaluate_ms(0, 1000), 0.0);
    assert_eq!(IrSegEasing::Steps(4, IrStepPos::JumpEnd).evaluate_ms(999, 1000), 0.75);
    assert_eq!(IrSegEasing::Steps(4, IrStepPos::JumpEnd).evaluate_ms(1000, 1000), 1.0);
    assert_eq!(IrSegEasing::Steps(1, IrStepPos::JumpEnd).evaluate_ms(999, 1000), 0.0);
    assert_eq!(IrSegEasing::Steps(1, IrStepPos::JumpEnd).evaluate_ms(1000, 1000), 1.0);
    assert_eq!(IrSegEasing::Steps(4, IrStepPos::JumpEnd).evaluate(1.0), 1.0);
}

#[test]
fn round19_ir_stream_raster_stroke_mask_and_svg_compiler_regressions() {
    use vecanim::{AssetRef, CellNode, NodeOverride, Rgba8888Surface, Surface, render_stream};
    use vecanim_ir::{
        AnimationSpec, AssetFlags, CompiledAsset, IrAnimHeader, IrChannel, IrColor, IrDirection, IrGeom,
        IrKeyframe, IrLineCap, IrLineJoin, IrMask, IrNode, IrPaint, IrPathCmd, IrPayload, IrScene,
        IrSegEasing, IrShape, IrStepPos, IrTrack, IrTrackTiming, IrTrackValue, IrTransformOp, PlaybackMode,
        PlaybackOptions, RestAnchor, clip_playback_spec, solve_cubic_bezier,
    };

    // 1. Stream vs alloc parity at t == 1.0 (Steps(1, JumpStart)) for mismatched Transform,
    // StrokeDasharray, and PathMorph variants.
    let mismatch_scene = IrScene {
        nodes: vec![IrNode::Shape(IrShape {
            geom: IrGeom::Path(vec![IrPathCmd::MoveTo(2.0, 2.0), IrPathCmd::LineTo(14.0, 2.0)]),
            fill: IrPaint::None,
            fill_opacity: 1.0,
            fill_rule_evenodd: false,
            stroke: IrPaint::Solid(IrColor::rgba(255, 0, 0, 255)),
            stroke_opacity: 1.0,
            stroke_width: 4.0,
            stroke_linecap: IrLineCap::Butt,
            stroke_linejoin: IrLineJoin::Miter,
            stroke_miterlimit: 4.0,
            stroke_dasharray: vec![2.0, 2.0],
            stroke_dashoffset: 0.0,
            paint_order_stroke_first: false,
            transform: IDENTITY_TRANSFORM,
            opacity: 1.0,
            visible: true,
            clip_id: None,
            mask_id: None,
        })],
        root_children: 0..1,
        gradients: Vec::new(),
        clip_paths: Vec::new(),
        masks: Vec::new(),
        static_overrides: Vec::new(),
        static_pose_time_ms: None,
        tracks: vec![
            IrTrack {
                target_node: 0,
                channel: IrChannel::Transform {
                    op: IrTransformOp::Rotate,
                    origin: [0.0, 0.0],
                    additive: false,
                },
                timing: IrTrackTiming {
                    begin_ms: 0,
                    dur_ms: 1000,
                    cycle_period_ms: None,
                    active_dur_ms: Some(1000),
                    fill_forwards: true,
                    fill_backwards: true,
                    open_start_closed_end: false,
                    direction: IrDirection::Normal,
                },
                keyframes: vec![
                    IrKeyframe {
                        time_ms: 0,
                        value: IrTrackValue::Scalar(0.0),
                        easing: IrSegEasing::Steps(1, IrStepPos::JumpStart),
                    },
                    IrKeyframe {
                        time_ms: 1000,
                        value: IrTrackValue::Vec3([90.0, 16.0, 16.0]),
                        easing: IrSegEasing::Linear,
                    },
                ],
            },
            IrTrack {
                target_node: 0,
                channel: IrChannel::StrokeDasharray,
                timing: IrTrackTiming {
                    begin_ms: 0,
                    dur_ms: 1000,
                    cycle_period_ms: None,
                    active_dur_ms: Some(1000),
                    fill_forwards: true,
                    fill_backwards: true,
                    open_start_closed_end: false,
                    direction: IrDirection::Normal,
                },
                keyframes: vec![
                    IrKeyframe {
                        time_ms: 0,
                        value: IrTrackValue::FloatList(vec![2.0, 2.0]),
                        easing: IrSegEasing::Steps(1, IrStepPos::JumpStart),
                    },
                    IrKeyframe {
                        time_ms: 1000,
                        value: IrTrackValue::FloatList(vec![20.0, 1.0, 20.0, 1.0]),
                        easing: IrSegEasing::Linear,
                    },
                ],
            },
            IrTrack {
                target_node: 0,
                channel: IrChannel::PathMorph,
                timing: IrTrackTiming {
                    begin_ms: 0,
                    dur_ms: 1000,
                    cycle_period_ms: None,
                    active_dur_ms: Some(1000),
                    fill_forwards: true,
                    fill_backwards: true,
                    open_start_closed_end: false,
                    direction: IrDirection::Normal,
                },
                keyframes: vec![
                    IrKeyframe {
                        time_ms: 0,
                        value: IrTrackValue::PathCmds(vec![
                            IrPathCmd::MoveTo(2.0, 2.0),
                            IrPathCmd::LineTo(14.0, 2.0),
                        ]),
                        easing: IrSegEasing::Steps(1, IrStepPos::JumpStart),
                    },
                    IrKeyframe {
                        time_ms: 1000,
                        value: IrTrackValue::PathCmds(vec![
                            IrPathCmd::MoveTo(4.0, 16.0),
                            IrPathCmd::LineTo(28.0, 16.0),
                            IrPathCmd::LineTo(28.0, 28.0),
                        ]),
                        easing: IrSegEasing::Linear,
                    },
                ],
            },
        ],
    };
    let mm_asset = CompiledAsset {
        flags: AssetFlags(AssetFlags::ANIMATED),
        view_box: [0.0, 0.0, 32.0, 32.0],
        width: Some(32.0),
        height: Some(32.0),
        anim: Some(IrAnimHeader {
            spec: AnimationSpec::new(
                PlaybackMode::OneShot {
                    duration_ms: 1000.0,
                    reset_on_end: true,
                },
                10,
            ),
            rest_anchor: RestAnchor::Start,
            loop_steady_offset_ms: 0,
            bleed_fraction: 0.0,
        }),
        payload: IrPayload::Vector(mismatch_scene),
    };
    let mm_bytes = mm_asset.encode();
    let opts_mid = RenderOptions {
        time_ms: Some(500),
        ..Default::default()
    };
    let mm_alloc = rasterize_rgba(&mm_asset, 32, 32, opts_mid).unwrap();
    let mut mm_stream = vec![0u8; 32 * 32 * 4];
    let mut cells = vec![CellNode::default(); 2048];
    let mm_ref = AssetRef::parse(&mm_bytes).unwrap();
    let mut mm_overrides = [NodeOverride::default(); 1];
    let mut surf = Rgba8888Surface::new(32, 32, &mut mm_stream).unwrap();
    render_stream(&mm_ref, opts_mid, &mut surf, &mut cells, &mut mm_overrides, None).unwrap();
    surf.unpremultiply_in_place();
    assert_eq!(
        mm_alloc, mm_stream,
        "stream must match alloc at t == 1.0 on mismatched variants"
    );

    // 2. clip_playback_spec preserves reset_on_end: true on full-range OneShot.
    let one_shot = AnimationSpec::new(
        PlaybackMode::OneShot {
            duration_ms: 460.0,
            reset_on_end: true,
        },
        61,
    );
    let (clipped, loops) = clip_playback_spec(one_shot, PlaybackOptions::default());
    assert!(!loops);
    assert!(matches!(
        clipped.mode,
        PlaybackMode::OneShot {
            reset_on_end: true,
            ..
        }
    ));

    // 3. IrAnimHeader::sample_time_ms_for_frame maps PlaybackMode::Phased across forward + reverse.
    let phased_hdr = IrAnimHeader {
        spec: AnimationSpec::new(
            PlaybackMode::Phased {
                forward_ms: 460.0,
                reverse_ms: 460.0,
                forward_count: 61,
            },
            92,
        ),
        rest_anchor: RestAnchor::Start,
        loop_steady_offset_ms: 0,
        bleed_fraction: 0.0,
    };
    assert_eq!(phased_hdr.sample_time_ms_for_frame(0, 92), 0);
    assert_eq!(phased_hdr.sample_time_ms_for_frame(60, 92), 460);
    assert_eq!(phased_hdr.sample_time_ms_for_frame(91, 92), 920);

    // 4. solve_cubic_bezier accuracy near flat inflection point (1, 0, 0, 1).
    let y_flat = solve_cubic_bezier(0.5000005, 1.0, 0.0, 0.0, 1.0);
    assert!(
        (y_flat - 0.509).abs() < 0.002,
        "flat inflection bezier must converge accurately, got {y_flat}"
    );

    // 5. Inverted mask with explicit bounds keeps pixels outside bounds clipped to 0.
    for alpha_mask in [true, false] {
        let mask_scene = IrScene {
            nodes: vec![
                IrNode::Shape(IrShape {
                    geom: IrGeom::Rect {
                        x: 12.0,
                        y: 12.0,
                        w: 8.0,
                        h: 8.0,
                        rx: 0.0,
                        ry: 0.0,
                    },
                    fill: IrPaint::Solid(IrColor::rgba(255, 255, 255, 255)),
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
                        x: 0.0,
                        y: 0.0,
                        w: 32.0,
                        h: 32.0,
                        rx: 0.0,
                        ry: 0.0,
                    },
                    fill: IrPaint::Solid(IrColor::rgba(0, 200, 0, 255)),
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
                    mask_id: Some(0),
                }),
            ],
            root_children: 1..2,
            gradients: Vec::new(),
            clip_paths: Vec::new(),
            masks: vec![IrMask {
                alpha_mask,
                inverted: true,
                mask_units_user_space: true,
                content_units_user_space: true,
                bounds: Some([8.0, 8.0, 16.0, 16.0]),
                children: 0..1,
            }],
            static_overrides: Vec::new(),
            static_pose_time_ms: None,
            tracks: Vec::new(),
        };
        let mask_asset = CompiledAsset {
            flags: AssetFlags::default(),
            view_box: [0.0, 0.0, 32.0, 32.0],
            width: Some(32.0),
            height: Some(32.0),
            anim: None,
            payload: IrPayload::Vector(mask_scene),
        };
        let px = rasterize_rgba(&mask_asset, 32, 32, RenderOptions::default()).unwrap();
        assert_eq!(px[(2 * 32 + 2) * 4 + 3], 0, "outside inverted mask bounds must stay clipped");
        assert_eq!(px[(10 * 32 + 10) * 4 + 3], 255, "inside bounds outside white hole must pass");
        assert_eq!(px[(16 * 32 + 16) * 4 + 3], 0, "inside white hole must be inverted to 0");
    }

    // 6. Default Surface::blend_rgba_span / blend_premul_span do not wrap/panic at x = u32::MAX.
    struct CountSurface(Vec<u32>);
    impl Surface for CountSurface {
        fn width(&self) -> u32 {
            16
        }
        fn height(&self) -> u32 {
            16
        }
        fn blend_solid_span(&mut self, _y: u32, x: u32, _len: u32, _rgba: [u8; 4], _cov: u8) {
            self.0.push(x);
        }
    }
    let mut cs = CountSurface(Vec::new());
    cs.blend_rgba_span(0, u32::MAX, &[[255, 0, 0, 255], [0, 255, 0, 255]], 255);
    assert_eq!(cs.0, vec![u32::MAX], "blend_rgba_span must stop on u32::MAX overflow");
    cs.0.clear();
    let premul_chunk = [[255u8, 0, 0, 255]; 70];
    cs.blend_premul_span(0, u32::MAX - 2, &premul_chunk);
    assert_eq!(cs.0, vec![u32::MAX - 2, u32::MAX - 1, u32::MAX]);

    // 7. `Close` followed directly by `LineTo` (fill + stroke) matches resvg.
    let close_then_line_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32" viewBox="0 0 32 32">
        <path d="M10 10 L20 10 L20 20 Z L10 30 L0 20 Z" fill="#ff0000" stroke="#0000ff" stroke-width="2"/>
    </svg>"##;
    assert_matches_resvg("close_then_line", close_then_line_svg, 32, RenderOptions::default(), 0.5);

    // 8. Closed dashed subpath seam joins when start and end are both inside an "on" dash.
    let closed_dash_seam_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
        <path d="M20 20 H45 V45 H20 Z" fill="none" stroke="#000000" stroke-width="10" stroke-linecap="butt" stroke-linejoin="miter" stroke-miterlimit="4" stroke-dasharray="30 10"/>
    </svg>"##;
    assert_matches_resvg("closed_dash_seam", closed_dash_seam_svg, 64, RenderOptions::default(), 0.5);
    let cds_asset = compile_svg(closed_dash_seam_svg, CompileOptions::default()).unwrap();
    let cds_px = rasterize_rgba(&cds_asset, 64, 64, RenderOptions::default()).unwrap();
    assert_eq!(
        cds_px[(17 * 64 + 17) * 4 + 3],
        255,
        "closed dashed seam outer miter (17, 17) must be filled"
    );

    // 9. Winding symmetry: CW vs CCW fractional rect yields identical coverage.
    let cw_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4" viewBox="0 0 4 4">
        <path d="M0 0 H0.5 V0.50390625 H0 Z" fill="#000000"/>
    </svg>"##;
    let ccw_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4" viewBox="0 0 4 4">
        <path d="M0 0 V0.50390625 H0.5 V0 Z" fill="#000000"/>
    </svg>"##;
    let cw_px = rasterize_rgba(
        &compile_svg(cw_svg, CompileOptions::default()).unwrap(),
        4,
        4,
        RenderOptions::default(),
    )
    .unwrap();
    let ccw_px = rasterize_rgba(
        &compile_svg(ccw_svg, CompileOptions::default()).unwrap(),
        4,
        4,
        RenderOptions::default(),
    )
    .unwrap();
    assert_eq!(cw_px, ccw_px, "CW and CCW winding coverage must be identical");

    // 10. Large-radius round dot cap matches resvg within sub-pixel tolerance.
    let big_dot_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="420" height="420" viewBox="0 0 420 420">
        <path d="M210 210 L210 210" fill="none" stroke="#000000" stroke-width="400" stroke-linecap="round"/>
    </svg>"##;
    assert_matches_resvg("big_dot_cap", big_dot_svg, 420, RenderOptions::default(), 0.5);

    // 11. NoDerivatives preserves leading/trailing whitespace verbatim.
    let verbatim_svg = "\n  <svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\"><rect width=\"10\" height=\"10\"/></svg>  \n";
    let nd_asset = compile_svg(
        verbatim_svg,
        CompileOptions {
            no_derivatives: true,
            ..Default::default()
        },
    )
    .unwrap();
    let IrPayload::BakedFrames { static_svg, .. } = nd_asset.payload else {
        panic!("no_derivatives must produce BakedFrames");
    };
    assert_eq!(static_svg, verbatim_svg, "no_derivatives must preserve exact bytes");

    // 12. fill="url(#p) green" with <pattern id="p"> falls back to BakedFrames.
    let pat_fallback_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
        <defs><pattern id="p" width="4" height="4" patternUnits="userSpaceOnUse"><rect width="2" height="2" fill="red"/></pattern></defs>
        <rect width="24" height="24" fill="url(#p) green"/>
    </svg>"##;
    let pat_asset = compile_svg(pat_fallback_svg, CompileOptions::default()).unwrap();
    assert!(matches!(pat_asset.payload, IrPayload::BakedFrames { .. }));

    // 13. <clipPath> child with nested clip-path falls back to BakedFrames.
    let nested_cp_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
        <defs>
            <clipPath id="inner"><rect x="0" y="0" width="12" height="12"/></clipPath>
            <clipPath id="outer"><rect x="0" y="0" width="24" height="24" clip-path="url(#inner)"/></clipPath>
        </defs>
        <rect width="24" height="24" fill="#ff0000" clip-path="url(#outer)"/>
    </svg>"##;
    let ncp_asset = compile_svg(nested_cp_svg, CompileOptions::default()).unwrap();
    assert!(matches!(ncp_asset.payload, IrPayload::BakedFrames { .. }));

    // 14. <mask maskUnits="userSpaceOnUse" width="50%"> default bounds + ancestor style inheritance.
    let mask_inherit_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
        <defs fill="#ffffff">
            <mask id="m" maskUnits="userSpaceOnUse" width="50%">
                <rect x="-10" y="-10" width="80" height="80"/>
            </mask>
        </defs>
        <rect x="0" y="0" width="64" height="64" fill="#ff0000" mask="url(#m)"/>
    </svg>"##;
    let mi_asset = compile_svg(mask_inherit_svg, CompileOptions::default()).unwrap();
    assert!(matches!(mi_asset.payload, IrPayload::Vector(_)));
    assert_matches_resvg("mask_inherit", mask_inherit_svg, 64, RenderOptions::default(), 0.5);

    // 15. Static CSS geometric properties (rect x/width + path d) lower accurately and match resvg.
    let css_geom_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
        <rect style="x: 30px; y: 10px; width: 20px; height: 20px;" fill="#ff0000"/>
        <path style="d: path('M 8 36 H 28 V 56 H 8 Z');" fill="#0000ff"/>
    </svg>"##;
    let cg_asset = compile_svg(css_geom_svg, CompileOptions::default()).unwrap();
    assert!(matches!(cg_asset.payload, IrPayload::Vector(_)));
    let cg_px = rasterize_rgba(&cg_asset, 64, 64, RenderOptions::default()).unwrap();
    assert_eq!(&cg_px[(20 * 64 + 40) * 4..(20 * 64 + 40) * 4 + 4], &[255, 0, 0, 255]);
    assert_eq!(&cg_px[(46 * 64 + 18) * 4..(46 * 64 + 18) * 4 + 4], &[0, 0, 255, 255]);

    // 16. transform-origin: top right uses (width, 0), not (0, height).
    let origin_tr_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
        <rect x="44" y="0" width="20" height="10" fill="#ff0000" style="transform-origin: top right; transform: scale(0.5);"/>
    </svg>"##;
    let otr_asset = compile_svg(origin_tr_svg, CompileOptions::default()).unwrap();
    assert!(matches!(otr_asset.payload, IrPayload::Vector(_)));
    let otr_px = rasterize_rgba(&otr_asset, 64, 64, RenderOptions::default()).unwrap();
    assert_eq!(&otr_px[(2 * 64 + 59) * 4..(2 * 64 + 59) * 4 + 4], &[255, 0, 0, 255]);
    assert_eq!(otr_px[(34 * 64 + 27) * 4 + 3], 0);

    // 17. Butt `stroke-dasharray="20 0 20 10"` breaks the miter join at corner (25, 25).
    let zero_gap_corner_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40" viewBox="0 0 40 40">
        <path d="M5 25 H25 V5" fill="none" stroke="#000000" stroke-width="10" stroke-linecap="butt" stroke-linejoin="miter" stroke-dasharray="20 0 20 10"/>
    </svg>"##;
    assert_matches_resvg("zero_gap_corner", zero_gap_corner_svg, 40, RenderOptions::default(), 0.5);
    let zgc_asset = compile_svg(zero_gap_corner_svg, CompileOptions::default()).unwrap();
    let zgc_px = rasterize_rgba(&zgc_asset, 40, 40, RenderOptions::default()).unwrap();
    assert_eq!(zgc_px[(28 * 40 + 28) * 4 + 3], 0, "zero gap at corner must break miter join");

    // 18. CSS @keyframes with all `transform: none` overrides non-identity base transform.
    let css_all_none_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="20" viewBox="0 0 60 20">
        <style>@keyframes reset { from { transform: none; } to { transform: none; } } rect { animation: reset 1s linear forwards; }</style>
        <rect x="0" y="0" width="10" height="20" transform="translate(40 0)" fill="#ff0000"/>
    </svg>"##;
    let can_asset = compile_svg(css_all_none_svg, CompileOptions::default()).unwrap();
    let can_px = rasterize_rgba(
        &can_asset,
        60,
        20,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(&can_px[(10 * 60 + 5) * 4..(10 * 60 + 5) * 4 + 4], &[255, 0, 0, 255]);
    assert_eq!(can_px[(10 * 60 + 45) * 4 + 3], 0);

    // 19. Parent fill-box CSS transform + child CSS geometry animation falls back to BakedFrames.
    let parent_fillbox_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="60" viewBox="0 0 60 60">
        <style>
            @keyframes spin { from { transform: rotate(0deg); } to { transform: rotate(90deg); } }
            @keyframes grow { from { width: 10px; } to { width: 40px; } }
            g { transform-box: fill-box; transform-origin: center; animation: spin 1s linear forwards; }
            rect { animation: grow 1s linear forwards; }
        </style>
        <g><rect x="10" y="10" width="10" height="10" fill="#ff0000"/></g>
    </svg>"##;
    let pfb_asset = compile_svg(parent_fillbox_svg, CompileOptions::default()).unwrap();
    assert!(
        matches!(pfb_asset.payload, IrPayload::BakedFrames { .. }),
        "parent fill-box transform with child CSS geom animation must fall back to BakedFrames"
    );

    // 20. Non-ASCII invalid CSS `d` value does not panic on UTF-8 slice boundary.
    let non_ascii_css_d_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20">
        <path d="M0 0L10 10" style="d:路径数据"/>
    </svg>"##;
    let nad_asset = compile_svg(non_ascii_css_d_svg, CompileOptions::default()).unwrap();
    assert!(matches!(nad_asset.payload, IrPayload::BakedFrames { .. }));
}

#[test]
fn round20_full_codebase_review_regressions() {
    use vecanim::Pixmap;
    use vecanim_compiler::svg::{analyze_svg_capabilities, normalize_monochrome};
    use vecanim_compiler::svg_anim::sample_svg_at;

    // 1. Pixmap::new returns None instead of panicking when byte length > isize::MAX.
    assert!(Pixmap::new(u32::MAX, u32::MAX).is_none());

    // 2a. Clipped group with overlapping semi-transparent children applies clip AA once (matches resvg).
    let clip_group_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" viewBox="0 0 48 48">
        <defs><clipPath id="c"><circle cx="24" cy="24" r="16"/></clipPath></defs>
        <g clip-path="url(#c)">
            <rect x="0" y="0" width="48" height="48" fill="#ff0000"/>
            <rect x="0" y="0" width="48" height="48" fill="#00ff00" fill-opacity="0.5"/>
        </g>
    </svg>"##;
    assert_matches_resvg("clipped_group_aa", clip_group_svg, 48, RenderOptions::default(), 0.4);

    // 2b. Clipped shape with both fill and stroke applies clip AA once (matches resvg).
    let clip_fill_stroke_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" viewBox="0 0 48 48">
        <defs><clipPath id="c2"><circle cx="24" cy="24" r="14"/></clipPath></defs>
        <rect x="8" y="8" width="32" height="32" fill="#0000ff" stroke="#ff0000" stroke-width="6" clip-path="url(#c2)"/>
    </svg>"##;
    assert_matches_resvg(
        "clipped_fill_stroke_aa",
        clip_fill_stroke_svg,
        48,
        RenderOptions::default(),
        0.5,
    );

    // 3. MoveTo-only subpath emits no stray round dot; open dashed subpath emits final endpoint dot.
    let moveto_only_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="16" viewBox="0 0 32 16">
        <path d="M5 8 M15 8 L25 8" fill="none" stroke="#ff0000" stroke-width="4" stroke-linecap="round"/>
    </svg>"##;
    let mto_asset = compile_svg(moveto_only_svg, CompileOptions::default()).unwrap();
    let mto_px = rasterize_rgba(&mto_asset, 32, 16, RenderOptions::default()).unwrap();
    assert_eq!(mto_px[(8 * 32 + 5) * 4 + 3], 0, "MoveTo-only subpath must not emit round dot");
    assert_eq!(&mto_px[(8 * 32 + 20) * 4..(8 * 32 + 20) * 4 + 4], &[255, 0, 0, 255]);
    assert_matches_resvg("moveto_only_round_cap", moveto_only_svg, 32, RenderOptions::default(), 0.4);

    let open_end_dot_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="16" viewBox="0 0 32 16">
        <path d="M5 8 H25" fill="none" stroke="#ff0000" stroke-width="4" stroke-linecap="round" stroke-dasharray="0 10"/>
    </svg>"##;
    let oed_asset = compile_svg(open_end_dot_svg, CompileOptions::default()).unwrap();
    let oed_px = rasterize_rgba(&oed_asset, 32, 16, RenderOptions::default()).unwrap();
    for x in [5usize, 15] {
        assert_eq!(
            &oed_px[(8 * 32 + x) * 4..(8 * 32 + x) * 4 + 4],
            &[255, 0, 0, 255],
            "expected dot at x={x}"
        );
    }
    assert_eq!(
        oed_px[(8 * 32 + 25) * 4 + 3],
        0,
        "dash strictly at path length matches Skia/resvg"
    );
    assert_matches_resvg("open_dashed_end_dot", open_end_dot_svg, 32, RenderOptions::default(), 0.4);

    // 4. @supports, @layer, and marker-end fall back cleanly to BakedFrames.
    for fallback_svg in [
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@supports (fill: red) { rect { fill: #00ff00; } }</style><rect width="24" height="24" fill="#ff0000"/></svg>"##,
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@layer base { rect { fill: #00ff00; } }</style><rect width="24" height="24" fill="#ff0000"/></svg>"##,
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><marker id="m" markerWidth="6" markerHeight="6" refX="3" refY="3"><circle cx="3" cy="3" r="2" fill="#ff0000"/></marker></defs><path d="M4 12 H20" stroke="#000" stroke-width="2" marker-end="url(#m)"/></svg>"##,
    ] {
        let a = compile_svg(fallback_svg, CompileOptions::default()).unwrap();
        assert!(
            matches!(a.payload, IrPayload::BakedFrames { .. }),
            "expected BakedFrames fallback for: {fallback_svg}"
        );
    }

    // 5. <use x="50%" y="25%"> percentage offset lowers accurately.
    let use_pct_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40" viewBox="0 0 40 40">
        <defs><rect id="b" width="10" height="10" fill="#ff0000"/></defs>
        <use href="#b" x="50%" y="25%"/>
    </svg>"##;
    assert_matches_resvg("use_percent_xy", use_pct_svg, 40, RenderOptions::default(), 0.2);

    // 6. Root <svg display="none"> hides all children.
    let root_hidden_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" display="none">
        <rect width="24" height="24" fill="#ff0000"/>
    </svg>"##;
    let rh_asset = compile_svg(root_hidden_svg, CompileOptions::default()).unwrap();
    let rh_px = rasterize_rgba(&rh_asset, 24, 24, RenderOptions::default()).unwrap();
    assert!(rh_px.iter().all(|&b| b == 0), "root display=none must render empty");

    // 7. CSS var() fallback respects defined custom properties and does not corrupt selectors.
    let var_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20">
        <style>:root { --defined: blue; } rect[data-x="var(--undef, red)"] { fill: var(--defined, green); stroke: var(--undef, yellow); }</style>
        <rect width="20" height="20" data-x="var(--undef, red)" fill="var(--undef, #123456)"/>
    </svg>"##;
    let var_baked = compile_svg(
        var_svg,
        CompileOptions {
            prefer_vector: false,
            no_derivatives: false,
        },
    )
    .unwrap();
    let var_resolved = emit_svg(&var_baked, RenderOptions::default());
    assert!(
        var_resolved.contains("var(--defined, green)"),
        "defined var must stay intact: {var_resolved}"
    );
    assert!(
        var_resolved.contains("stroke: yellow"),
        "undefined var in decl must expand: {var_resolved}"
    );
    assert!(
        var_resolved.contains(r#"rect[data-x="var(--undef, red)"]"#),
        "selector must not be rewritten: {var_resolved}"
    );
    assert!(
        var_resolved.contains(r#"data-x="var(--undef, red)""#),
        "selector-referenced attr must stay intact: {var_resolved}"
    );
    assert!(
        var_resolved.contains(r##"fill="#123456""##),
        "unreferenced attr var must expand: {var_resolved}"
    );

    // 8. <style> containing fake XML tag with currentColor does not panic/corrupt recoloring.
    let style_tag_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20">
        <style><![CDATA[.a { content: "<rect fill='currentColor'/>"; fill: currentColor; }]]></style>
        <rect class="a" width="20" height="20"/>
    </svg>"##;
    let st_baked = compile_svg(
        style_tag_svg,
        CompileOptions {
            prefer_vector: false,
            no_derivatives: false,
        },
    )
    .unwrap();
    let st_emitted = emit_svg(
        &st_baked,
        RenderOptions {
            color: Some(Rgb::new(0, 255, 0)),
            ..Default::default()
        },
    );
    assert!(st_emitted.contains("#00ff00"));

    // 9. Namespaced <s:text> detected; CDATA <text> ignored; XML char-ref hex normalized.
    let ns_text = r##"<s:svg xmlns:s="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><s:text x="2" y="12">Hi</s:text></s:svg>"##;
    assert!(analyze_svg_capabilities(ns_text).has_text);
    let cdata_text = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><style><![CDATA[/* <text> */ rect { fill: #000; }]]></style><rect width="10" height="10"/></svg>"##;
    assert!(!analyze_svg_capabilities(cdata_text).has_text);
    let entity_hex = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect width="20" height="20" fill="&#35;000"/></svg>"##;
    let norm = normalize_monochrome(entity_hex).expect("char-ref #000 must normalize");
    assert!(
        norm.contains(r#"fill="currentColor""#),
        "char-ref #000 must normalize to currentColor: {norm}"
    );

    // 10. Cyclic SMIL begin="2s;a.end" stays inactive before t=2s.
    let cyclic_smil = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 10">
        <rect x="0" width="10" height="10" fill="#ff0000">
            <animate id="a" attributeName="x" from="50" to="90" begin="2s;a.end" dur="1s"/>
        </rect>
    </svg>"##;
    let cyc_t1 = sample_svg_at(cyclic_smil, 1.0, None);
    assert!(
        cyc_t1.contains(r#"x="0""#),
        "cyclic SMIL must not activate before first begin=2s: {cyc_t1}"
    );
    let cyc_t25 = sample_svg_at(cyclic_smil, 2.5, None);
    assert!(
        cyc_t25.contains(r#"x="70""#),
        "cyclic SMIL must be at x=70 at t=2.5s: {cyc_t25}"
    );

    // 11. Whitespace text node between <tspan> elements is preserved.
    let tspan_ws = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 20">
        <text x="0" y="14"><tspan>A</tspan> <tspan>B</tspan><animate attributeName="opacity" values="0;1" dur="1s"/></text>
    </svg>"##;
    let tspan_mid = sample_svg_at(tspan_ws, 0.5, None);
    assert!(
        tspan_mid.contains("</tspan> <tspan>"),
        "space between tspans must be preserved: {tspan_mid}"
    );

    // 12. Non-transform SMIL additive="sum" adds to base value.
    let add_smil = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 10">
        <rect x="10" width="10" height="10" fill="#ff0000">
            <animate attributeName="x" from="0" to="20" dur="1s" additive="sum" fill="freeze"/>
        </rect>
    </svg>"##;
    let add_mid = sample_svg_at(add_smil, 0.5, None);
    assert!(
        add_mid.contains(r#"x="20""#),
        "additive=sum on x=10 + 10 must yield x=20: {add_mid}"
    );
    let add_asset = compile_svg(add_smil, CompileOptions::default()).unwrap();
    let add_svg_mid = emit_svg(
        &add_asset,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    );
    let add_px = render_resvg_rgba(&add_svg_mid, 100, 10);
    assert_eq!(&add_px[(5 * 100 + 25) * 4..(5 * 100 + 25) * 4 + 4], &[255, 0, 0, 255]);
    assert_eq!(add_px[(5 * 100 + 15) * 4 + 3], 0);

    // 13. Long-duration SMIL discrete animation does not jump 5ms early.
    let long_disc = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 10">
        <rect x="0" width="10" height="10">
            <animate attributeName="x" values="0;50" calcMode="discrete" dur="10000s"/>
        </rect>
    </svg>"##;
    let ld_before = sample_svg_at(long_disc, 4999.996, None);
    assert!(
        ld_before.contains(r#"x="0""#),
        "long discrete SMIL must not jump 4ms early: {ld_before}"
    );

    // 14. CSS @keyframes ignores out-of-range percentage stops.
    let oor_kf = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 10">
        <style>
            @keyframes k { -10% { x: 80; } 0% { x: 10; } 100% { x: 20; } 150% { x: 90; } }
            rect { animation: k 1s linear forwards; }
        </style>
        <rect x="0" width="10" height="10"/>
    </svg>"##;
    let oor_end = sample_svg_at(oor_kf, 1.0, None);
    assert!(oor_end.contains(r#"x="20""#), "150% keyframe must be ignored: {oor_end}");

    // 15. CSS animation-play-state: paused freezes at t=0 (honoring negative delay).
    let paused_css = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 10">
        <style>
            @keyframes slide { from { x: 0; } to { x: 100; } }
            rect { animation: slide 2s linear -1s paused; }
        </style>
        <rect x="0" width="10" height="10" fill="#ff0000"/>
    </svg>"##;
    let p_t0 = sample_svg_at(paused_css, 0.0, None);
    let p_t1 = sample_svg_at(paused_css, 1.0, None);
    assert!(
        p_t0.contains(r#"x="50""#) && p_t1.contains(r#"x="50""#),
        "paused anim must stay at x=50: t0={p_t0} t1={p_t1}"
    );

    // 16. CSS animation-duration with invalid list item rejects whole declaration.
    let invalid_dur = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 10">
        <style>
            @keyframes a { from { x: 0; } to { x: 100; } }
            rect { animation-name: a; animation-duration: 2s; animation-duration: bogus, 1s; animation-timing-function: linear; }
        </style>
        <rect x="0" width="10" height="10"/>
    </svg>"##;
    let idur_t1 = sample_svg_at(invalid_dur, 1.0, None);
    assert!(
        idur_t1.contains(r#"x="50""#),
        "invalid animation-duration list must be rejected cleanly: {idur_t1}"
    );

    // 17. CSS scale(200%), translateX(1in), transform-origin: 1in 0, and transform-box: border-box.
    let units_css = r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="40" viewBox="0 0 200 40">
        <style>
            @keyframes move { from { transform: translateX(0px) scale(100%); } to { transform: translateX(1in) scale(200%); } }
            rect { transform-origin: 0 0; animation: move 1s linear forwards; }
        </style>
        <rect x="0" y="0" width="10" height="10" fill="#ff0000"/>
    </svg>"##;
    let u_asset = compile_svg(units_css, CompileOptions::default()).unwrap();
    let u_px = rasterize_rgba(
        &u_asset,
        200,
        40,
        RenderOptions {
            time_ms: Some(1000),
            ..Default::default()
        },
    )
    .unwrap();
    // translateX(1in = 96px) + scale(200% = 2.0) => x in [96, 116], y in [0, 20]
    assert_eq!(&u_px[(10 * 200 + 110) * 4..(10 * 200 + 110) * 4 + 4], &[255, 0, 0, 255]);
    assert_eq!(u_px[(10 * 200 + 10) * 4 + 3], 0);

    // 18. Path tokenizer separates `M1e1.5` into `10.0` and `0.5` without failing.
    let exp_dot_path = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 20">
        <path d="M1e1.5L20 10" fill="none" stroke="#ff0000" stroke-width="2">
            <animate attributeName="d" values="M1e1.5L20 10;M2e1.5L30 10" dur="1s" fill="freeze"/>
        </path>
    </svg>"##;
    let edp_mid = sample_svg_at(exp_dot_path, 0.5, None);
    assert!(
        edp_mid.contains("M15 0.5 L25 10"),
        "M1e1.5 must tokenize as 10 and 0.5: {edp_mid}"
    );

    // 19. Cross-CDATA CSS var() inside `<style>` retains declaration state; SMIL additive % + px resolves against viewBox.
    let cdata_var_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20">
        <style>rect { fill: <![CDATA[var(--ink, #ff0000)]]>; }</style>
        <rect width="20" height="20"/>
    </svg>"##;
    let cv_asset = compile_svg(cdata_var_svg, CompileOptions::default()).unwrap();
    let cv_px = rasterize_rgba(&cv_asset, 20, 20, RenderOptions::default()).unwrap();
    assert_eq!(&cv_px[(10 * 20 + 10) * 4..(10 * 20 + 10) * 4 + 4], &[255, 0, 0, 255]);

    let add_pct_smil = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 20">
        <rect x="50%" width="10" height="10" fill="#ff0000">
            <animate attributeName="x" from="0" to="10" dur="1s" additive="sum" fill="freeze"/>
        </rect>
    </svg>"##;
    let ap_end = sample_svg_at(add_pct_smil, 1.0, None);
    assert!(
        ap_end.contains(r#"x="110""#),
        "50% of 200 + 10 must yield x=110 (not 60%): {ap_end}"
    );
}

#[test]
fn round21_unified_model_calc_and_ir_parity_regressions() {
    use vecanim_compiler::svg_anim::sample_svg_at;
    use vecanim_ir::{
        AnimationSpec, IrChannel, IrKeyframe, IrPathCmd, IrSegEasing, IrTrack, IrTrackValue, PlaybackMode,
    };

    // 1. Non-inverted mask with half-pixel region edge must NOT double-apply region AA.
    let mask_aa_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20">
        <defs>
            <mask id="m" maskUnits="userSpaceOnUse" x="4.5" y="0" width="11" height="20">
                <rect x="0" y="0" width="20" height="20" fill="#ffffff"/>
            </mask>
        </defs>
        <rect x="0" y="0" width="20" height="20" fill="#ff0000" mask="url(#m)"/>
    </svg>"##;
    let mask_asset = compile_svg(mask_aa_svg, CompileOptions::default()).unwrap();
    let mask_va = rasterize_rgba(&mask_asset, 20, 20, RenderOptions::default()).unwrap();
    let mask_ref = render_resvg_rgba(mask_aa_svg, 20, 20);
    let edge_va = mask_va[(10 * 20 + 4) * 4 + 3];
    let edge_ref = mask_ref[(10 * 20 + 4) * 4 + 3];
    assert!(
        edge_va.abs_diff(edge_ref) <= 8,
        "half-pixel non-inverted mask boundary must match resvg (~128, not ~64): va={edge_va}, ref={edge_ref}"
    );

    // 2. SpanCallbackSurface with width > i32::MAX must not panic in `clamped_dirty_rect`.
    let iso_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="512" height="8" viewBox="0 0 512 8">
        <g opacity="0.5"><rect width="512" height="8" fill="#ff0000"/></g>
    </svg>"##;
    let iso_asset = compile_svg(iso_svg, CompileOptions::default()).unwrap();
    let mut painted_spans = 0usize;
    let mut wide_surface = SpanCallbackSurface::new(u32::MAX, 8, |_y, _x, _len, _rgba, _cov| {
        painted_spans += 1;
    });
    let mut scratch = RenderScratch::default();
    assert!(
        render_asset_with_scratch(&iso_asset, RenderOptions::default(), &mut wide_surface, &mut scratch),
        "isolated group on u32::MAX-wide surface must render cleanly without panicking in clamped_dirty_rect"
    );
    assert!(painted_spans > 0, "isolated group on u32::MAX-wide surface must paint spans");

    // 3. `emit_svg` honors `white_tint_mask: true` identically to rasterizer.
    let mask_tint_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16">
        <rect width="16" height="16" fill="currentColor"/>
    </svg>"##;
    let mt_baked = compile_svg(
        mask_tint_svg,
        CompileOptions {
            prefer_vector: false,
            no_derivatives: false,
        },
    )
    .unwrap();
    let mt_out = emit_svg(
        &mt_baked,
        RenderOptions {
            color: Some(Rgb::new(255, 0, 0)),
            white_tint_mask: true,
            ..Default::default()
        },
    );
    let mt_px = render_resvg_rgba(&mt_out, 16, 16);
    assert_eq!(
        &mt_px[(8 * 16 + 8) * 4..(8 * 16 + 8) * 4 + 4],
        &[255, 255, 255, 255],
        "emit_svg with white_tint_mask must emit white (#ffffff)"
    );

    // 4. `sample_time_ms_for_frame` with large frame counts must not overflow.
    let anim_header = vecanim_ir::IrAnimHeader {
        spec: AnimationSpec::new(PlaybackMode::Loop { duration_ms: 1000.0 }, 1usize << 62),
        loop_steady_offset_ms: 0,
        rest_anchor: vecanim_ir::RestAnchor::Start,
        bleed_fraction: 0.0,
    };
    assert_eq!(anim_header.sample_time_ms_for_frame(0, 1usize << 62), 0);
    assert_eq!(anim_header.sample_time_ms_for_frame(1usize << 61, 1usize << 62), 500);

    // 5. Malformed VA01 stream parity: mismatched geom channel, PathMorph tags, and invalid gradient tag.
    let mut cells = vec![CellNode::default(); 256];
    let mut ov = vec![NodeOverride::default(); 8];
    let timing = IrTrackTiming {
        begin_ms: 0,
        dur_ms: 1000,
        cycle_period_ms: None,
        active_dur_ms: Some(1000),
        fill_forwards: true,
        fill_backwards: false,
        open_start_closed_end: false,
        direction: IrDirection::Normal,
    };
    let mut bad_geom_asset = compile_svg(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><rect x="2" y="2" width="12" height="12" fill="#ff0000"/></svg>"##,
        CompileOptions::default(),
    )
    .unwrap();
    if let IrPayload::Vector(ref mut scene) = bad_geom_asset.payload {
        scene.tracks.push(IrTrack {
            target_node: 0,
            channel: IrChannel::CircleR,
            timing,
            keyframes: vec![
                IrKeyframe {
                    time_ms: 0,
                    value: IrTrackValue::Scalar(1.0),
                    easing: IrSegEasing::Linear,
                },
                IrKeyframe {
                    time_ms: 1000,
                    value: IrTrackValue::Scalar(8.0),
                    easing: IrSegEasing::Linear,
                },
            ],
        });
    }
    let bad_geom_bytes = bad_geom_asset.encode();
    let owned_px = rasterize_rgba(
        &bad_geom_asset,
        16,
        16,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    let mut stream_px = vec![0u8; 16 * 16 * 4];
    {
        let mut s = Rgba8888Surface::new(16, 16, &mut stream_px).unwrap();
        render_stream(
            &AssetRef::parse(&bad_geom_bytes).unwrap(),
            RenderOptions {
                time_ms: Some(500),
                ..Default::default()
            },
            &mut s,
            &mut cells,
            &mut ov,
            None,
        )
        .unwrap();
        s.unpremultiply_in_place();
    }
    assert_eq!(
        owned_px, stream_px,
        "mismatched CircleR channel on Rect must match owned and stream"
    );

    // 5b. PathMorph mismatched command tags fall back to keyframe A in both owned and stream.
    let mut morph_asset = compile_svg(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><path d="M2 2 L14 2 L14 14 Z" fill="#00ff00"/></svg>"##,
        CompileOptions::default(),
    )
    .unwrap();
    if let IrPayload::Vector(ref mut scene) = morph_asset.payload {
        scene.tracks.push(IrTrack {
            target_node: 0,
            channel: IrChannel::PathMorph,
            timing,
            keyframes: vec![
                IrKeyframe {
                    time_ms: 0,
                    value: IrTrackValue::PathCmds(vec![
                        IrPathCmd::MoveTo(2.0, 2.0),
                        IrPathCmd::LineTo(14.0, 2.0),
                        IrPathCmd::LineTo(14.0, 14.0),
                        IrPathCmd::Close,
                    ]),
                    easing: IrSegEasing::Linear,
                },
                IrKeyframe {
                    time_ms: 1000,
                    value: IrTrackValue::PathCmds(vec![
                        IrPathCmd::MoveTo(2.0, 2.0),
                        IrPathCmd::QuadTo(8.0, 8.0, 14.0, 2.0),
                        IrPathCmd::LineTo(14.0, 14.0),
                        IrPathCmd::Close,
                    ]),
                    easing: IrSegEasing::Linear,
                },
            ],
        });
    }
    let morph_bytes = morph_asset.encode();
    let morph_owned = rasterize_rgba(
        &morph_asset,
        16,
        16,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    let mut morph_stream = vec![0u8; 16 * 16 * 4];
    {
        let mut s = Rgba8888Surface::new(16, 16, &mut morph_stream).unwrap();
        render_stream(
            &AssetRef::parse(&morph_bytes).unwrap(),
            RenderOptions {
                time_ms: Some(500),
                ..Default::default()
            },
            &mut s,
            &mut cells,
            &mut ov,
            None,
        )
        .unwrap();
        s.unpremultiply_in_place();
    }
    assert_eq!(
        morph_owned, morph_stream,
        "mismatched PathMorph tags must fall back identically in owned and stream"
    );

    // 5c. Invalid gradient color tag (2) rejected by both CompiledAsset::decode and streaming gradient/render.
    let grad_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16">
        <defs><linearGradient id="g"><stop offset="0" stop-color="#ff0000"/><stop offset="1" stop-color="#0000ff"/></linearGradient></defs>
        <rect width="16" height="16" fill="url(#g)"/>
    </svg>"##;
    let mut grad_bytes = compile_svg_to_bytes(grad_svg, CompileOptions::default()).unwrap();
    let pos = grad_bytes
        .windows(5)
        .position(|w| w == [1, 0xff, 0x00, 0x00, 0xff])
        .expect("stop RGBA sequence must exist");
    grad_bytes[pos] = 2;
    assert!(CompiledAsset::decode(&grad_bytes).is_err());
    let stream_grad_res = AssetRef::parse(&grad_bytes).and_then(|a| {
        let mut buf = vec![0u8; 16 * 16 * 4];
        let mut s = Rgba8888Surface::new(16, 16, &mut buf).unwrap();
        render_stream(&a, RenderOptions::default(), &mut s, &mut cells, &mut ov, None)
    });
    assert!(
        stream_grad_res.is_err(),
        "streaming render must reject invalid gradient stop color tag"
    );

    // 6. CSS `calc()` AOT on SVG geometry and CSS transform.
    let calc_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="40" viewBox="0 0 100 40">
        <style>
            @keyframes slide {
                from { transform: translate(calc(10px + 5px), 0px); }
                to { transform: translate(calc(1in - 46px), 0px); }
            }
            rect { animation: slide 1s linear forwards; }
        </style>
        <rect x="calc(20% - 10px)" y="10" width="calc(10px * 2)" height="20" fill="#ff0000"/>
    </svg>"##;
    let calc_asset = compile_svg(calc_svg, CompileOptions::default()).unwrap();
    let calc_t0 = rasterize_rgba(
        &calc_asset,
        100,
        40,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(&calc_t0[(20 * 100 + 35) * 4..(20 * 100 + 35) * 4 + 4], &[255, 0, 0, 255]);
    assert_eq!(calc_t0[(20 * 100 + 15) * 4 + 3], 0);
    let calc_t1 = rasterize_rgba(
        &calc_asset,
        100,
        40,
        RenderOptions {
            time_ms: Some(1000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(&calc_t1[(20 * 100 + 70) * 4..(20 * 100 + 70) * 4 + 4], &[255, 0, 0, 255]);
    assert_eq!(calc_t1[(20 * 100 + 35) * 4 + 3], 0);

    // 7. Deferred `currentColor` inheritance re-binds when descendant overrides `color`.
    let deferred_cc_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20">
        <g color="#ff0000" fill="currentColor">
            <rect width="20" height="20" color="#0000ff"/>
        </g>
    </svg>"##;
    let dcc_asset = compile_svg(deferred_cc_svg, CompileOptions::default()).unwrap();
    let dcc_px = rasterize_rgba(&dcc_asset, 20, 20, RenderOptions::default()).unwrap();
    assert_eq!(&dcc_px[(10 * 20 + 10) * 4..(10 * 20 + 10) * 4 + 4], &[0, 0, 255, 255]);

    // 8. Inherited `clip-rule="evenodd"`, nested `<svg>` CSS x/y, `<style media="not all">`,
    // invalid selector list, and invalid CSS declaration value.
    let css_rules_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20" viewBox="0 0 40 20">
        <defs clip-rule="evenodd">
            <clipPath id="cp">
                <path d="M0 0 H20 V20 H0 Z M5 5 H15 V15 H5 Z"/>
            </clipPath>
        </defs>
        <style media="not all">rect { fill: #00ff00; }</style>
        <style>
            rect, :invalid-pseudo { fill: #00ff00; }
            #a { fill: #ff0000; opacity: 1; opacity: invalid; }
            #nested { x: 20px; y: 0px; }
        </style>
        <rect id="a" width="20" height="20" clip-path="url(#cp)"/>
        <svg id="nested" overflow="visible">
            <rect width="20" height="20" fill="#0000ff"/>
        </svg>
    </svg>"##;
    let cr_asset = compile_svg(css_rules_svg, CompileOptions::default()).unwrap();
    let cr_px = rasterize_rgba(&cr_asset, 40, 20, RenderOptions::default()).unwrap();
    assert_eq!(
        &cr_px[(2 * 40 + 2) * 4..(2 * 40 + 2) * 4 + 4],
        &[255, 0, 0, 255],
        "outer clip ring must be red"
    );
    assert_eq!(
        cr_px[(10 * 40 + 10) * 4 + 3],
        0,
        "inherited clip-rule=evenodd must carve inner hole"
    );
    assert_eq!(
        &cr_px[(10 * 40 + 30) * 4..(10 * 40 + 30) * 4 + 4],
        &[0, 0, 255, 255],
        "nested svg CSS x:20px must shift blue rect right"
    );

    // 9. `var( --ink, red)` whitespace/comments, non-SVG namespace `currentColor`, internal DTD `[fill^="#"]`,
    // and mixed-case `24Px`.
    let var_ws_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24Px" height="24pX" viewBox="0 0 24 24">
        <metadata><m:item xmlns:m="urn:example" fill="currentColor"/></metadata>
        <rect x="0" y="0" width="12" height="24" style="fill: var( --ink, #ff0000)"/>
        <rect x="12" y="0" width="12" height="24" style="fill: var(--ink/**/, #00ff00)"/>
    </svg>"##;
    let vws_asset = compile_svg(var_ws_svg, CompileOptions::default()).unwrap();
    assert!(
        !vws_asset.flags.contains(AssetFlags::PURE_CURRENT_COLOR),
        "non-SVG namespace metadata must not set PURE_CURRENT_COLOR"
    );
    let vws_baked = compile_svg(
        var_ws_svg,
        CompileOptions {
            prefer_vector: false,
            no_derivatives: false,
        },
    )
    .unwrap();
    let IrPayload::BakedFrames { ref static_svg, .. } = vws_baked.payload else {
        panic!("expected BakedFrames");
    };
    assert!(
        !static_svg.contains(vecanim_ir::BAKED_COLOR_SLOT),
        "non-SVG namespace metadata fill='currentColor' must not be rewritten into a color slot"
    );
    let vws_px = rasterize_rgba(&vws_asset, 24, 24, RenderOptions::default()).unwrap();
    assert_eq!(&vws_px[(12 * 24 + 6) * 4..(12 * 24 + 6) * 4 + 4], &[255, 0, 0, 255]);
    assert_eq!(&vws_px[(12 * 24 + 18) * 4..(12 * 24 + 18) * 4 + 4], &[0, 255, 0, 255]);

    let dtd_svg = r##"<!DOCTYPE svg [<!ENTITY dummy "1">]>
    <svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20">
        <style>rect[fill^="#"] { opacity: 0; }</style>
        <rect width="20" height="20" fill="currentColor"/>
    </svg>"##;
    let dtd_baked = compile_svg(
        dtd_svg,
        CompileOptions {
            prefer_vector: false,
            no_derivatives: false,
        },
    )
    .unwrap();
    let dtd_red = emit_svg(
        &dtd_baked,
        RenderOptions {
            color: Some(Rgb::new(255, 0, 0)),
            ..Default::default()
        },
    );
    let dtd_px = render_resvg_rgba(&dtd_red, 20, 20);
    assert_eq!(
        &dtd_px[(10 * 20 + 10) * 4..(10 * 20 + 10) * 4 + 4],
        &[255, 0, 0, 255],
        "DTD SVG with [fill^='#'] must inherit color rather than rewriting fill to #ff0000"
    );

    // 10. SMIL 3.0: `by`-only, `from`+`by`, `to`-only sandwich stacking, frozen priority, `animateMotion rotate="auto"`,
    // short loop duration (100ms), and `<style media="print">` preserved.
    let smil_by_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 20">
        <rect id="r1" x="10" width="10" height="10" fill="#ff0000">
            <animate attributeName="x" by="20" dur="1s" fill="freeze"/>
        </rect>
        <rect id="r2" x="0" y="10" width="10" height="10" fill="#00ff00">
            <animate attributeName="x" from="10" by="20" dur="1s" fill="freeze"/>
        </rect>
    </svg>"##;
    let by_end = sample_svg_at(smil_by_svg, 1.0, None);
    assert!(by_end.contains(r#"id="r1" x="30""#), "by=20 on x=10 must end at 30: {by_end}");
    assert!(by_end.contains(r#"id="r2" x="30""#), "from=10 by=20 must end at 30: {by_end}");

    let smil_sandwich_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 20">
        <rect x="0" width="10" height="10" fill="#ff0000">
            <animate attributeName="x" from="0" to="100" begin="0s" dur="4s"/>
            <animate attributeName="x" from="50" to="50" begin="1s" dur="1s" fill="freeze"/>
        </rect>
    </svg>"##;
    let sw_t3 = sample_svg_at(smil_sandwich_svg, 3.0, None);
    assert!(
        sw_t3.contains(r#"x="50""#),
        "later-started frozen SMIL track must beat earlier active track at t=3s: {sw_t3}"
    );

    let smil_to_stack_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 20">
        <rect x="0" width="10" height="10" fill="#ff0000">
            <animateTransform attributeName="transform" type="translate" from="40 0" to="40 0" begin="0s" dur="2s"/>
            <animateTransform attributeName="transform" type="translate" to="80 0" begin="0s" dur="2s"/>
        </rect>
    </svg>"##;
    let ts_t1 = sample_svg_at(smil_to_stack_svg, 1.0, None);
    assert!(
        ts_t1.contains("translate(60 0)"),
        "to-only transform must interpolate from lower track 40 -> 80 (mid=60): {ts_t1}"
    );

    let motion_rot_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
        <rect width="10" height="4" fill="#ff0000">
            <animateMotion path="M10 10 L10 90" dur="1s" rotate="auto" fill="freeze"/>
        </rect>
    </svg>"##;
    let mr_mid = sample_svg_at(motion_rot_svg, 0.5, None);
    assert!(
        mr_mid.contains("rotate(90)"),
        "animateMotion downward path with rotate=auto must include rotate(90): {mr_mid}"
    );

    let short_loop_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20">
        <rect width="10" height="10" fill="#ff0000">
            <animate attributeName="x" values="0;10" dur="0.1s" repeatCount="indefinite"/>
        </rect>
    </svg>"##;
    let sl_asset = compile_svg(short_loop_svg, CompileOptions::default()).unwrap();
    assert_eq!(
        sl_asset.anim.unwrap().spec.duration_ms().round() as u32,
        100,
        "0.1s loop must preserve 100ms period without clamping to 250ms"
    );

    let print_style_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20">
        <style media="print">rect { fill: #00ff00; }</style>
        <rect width="10" height="10" fill="#ff0000">
            <animate attributeName="x" from="0" to="10" dur="1s" fill="freeze"/>
        </rect>
    </svg>"##;
    let ps_mid = sample_svg_at(print_style_svg, 0.5, None);
    assert!(
        ps_mid.contains(r#"media="print""#),
        "sampled SVG must preserve <style media='print'>: {ps_mid}"
    );

    // 11. CSS animations: empty `@keyframes` override, negative duration rejection, `animation: 2s ease linear`,
    // all-`none` transform override, and arc flag interpolation.
    let css_edge_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="40" viewBox="0 0 100 40">
        <style>
            @keyframes fade { from { opacity: 0; } to { opacity: 0; } }
            @keyframes fade {}
            @keyframes linear { from { x: 0; } to { x: 80; } }
            @keyframes neg { from { x: 0; } to { x: 50; } }
            #r1 { animation: fade 1s linear forwards; }
            #r2 { animation: 2s ease linear forwards; }
            #r3 { animation: neg -1s linear forwards; }
        </style>
        <rect id="r1" x="0" y="0" width="10" height="10" fill="#ff0000"/>
        <rect id="r2" x="0" y="10" width="10" height="10" fill="#00ff00"/>
        <rect id="r3" x="0" y="20" width="10" height="10" fill="#0000ff"/>
    </svg>"##;
    let ce_mid = sample_svg_at(css_edge_svg, 1.0, None);
    assert!(
        !ce_mid.contains(r##"opacity="0""##),
        "empty @keyframes fade must override prior fade: {ce_mid}"
    );
    assert!(
        !ce_mid.contains(r#"id="r2" x="0""#),
        "animation: 2s ease linear must bind 'linear' as animation-name: {ce_mid}"
    );
    assert!(
        ce_mid.contains(r#"id="r3" x="0""#),
        "negative duration animation must be rejected: {ce_mid}"
    );

    let all_none_tf_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="20" viewBox="0 0 60 20">
        <style>
            @keyframes move { from { transform: translateX(40px); } to { transform: translateX(40px); } }
            @keyframes reset { from { transform: none; } to { transform: none; } }
            rect { animation: move 1s linear forwards, reset 1s linear forwards; }
        </style>
        <rect x="0" y="0" width="10" height="10" fill="#ff0000"/>
    </svg>"##;
    let ant_asset = compile_svg(all_none_tf_svg, CompileOptions::default()).unwrap();
    let ant_px = rasterize_rgba(
        &ant_asset,
        60,
        20,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        &ant_px[(5 * 60 + 5) * 4..(5 * 60 + 5) * 4 + 4],
        &[255, 0, 0, 255],
        "later all-none transform must override earlier move"
    );
    assert_eq!(ant_px[(5 * 60 + 45) * 4 + 3], 0);

    let arc_flag_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 40">
        <path d="M10 20 A10 10 0 0 0 30 20" fill="none" stroke="#ff0000" stroke-width="2">
            <animate attributeName="d" values="M10 20 A10 10 0 0 0 30 20;M10 20 A10 10 0 1 1 30 20" dur="1s" fill="freeze"/>
        </path>
    </svg>"##;
    let af_t00 = sample_svg_at(arc_flag_svg, 0.0, None);
    let af_t25 = sample_svg_at(arc_flag_svg, 0.25, None);
    let af_t75 = sample_svg_at(arc_flag_svg, 0.75, None);
    assert!(af_t00.contains("A10 10 0 0 0 30 20"), "arc flags start at 0 0 at t=0: {af_t00}");
    assert!(
        af_t25.contains("A10 10 0 1 1 30 20"),
        "SVG 2 arc flag interpolation treats any non-zero value as 1: {af_t25}"
    );
    assert!(
        af_t75.contains("A10 10 0 1 1 30 20"),
        "arc flags remain 1 1 at t=0.75: {af_t75}"
    );

    // 12. Post-fix review regressions:
    // 12a. Non-ASCII length & SVG dimension values never panic on UTF-8 boundaries.
    let non_ascii_len_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="10中" height="20" viewBox="0 0 20 20">
        <rect width="1234中" height="10" fill="#ff0000"/>
    </svg>"##;
    let _ = compile_svg(non_ascii_len_svg, CompileOptions::default()).unwrap();

    // 12b. CSS `calc()` rejects dimensionally invalid expressions (`2px * 3px`, `2px + 3`).
    let bad_calc_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20">
        <rect width="calc(2px * 3px)" height="10" fill="#ff0000"/>
        <rect y="10" width="calc(2px + 3)" height="10" fill="#00ff00"/>
    </svg>"##;
    let bad_calc_asset = compile_svg(bad_calc_svg, CompileOptions::default()).unwrap();
    let bad_calc_px = rasterize_rgba(&bad_calc_asset, 20, 20, RenderOptions::default()).unwrap();
    assert!(
        bad_calc_px.iter().all(|&b| b == 0),
        "dimensionally invalid calc(2px * 3px) and calc(2px + 3) must be rejected (width=0, transparent)"
    );

    // 12c. SMIL `to`-only transform stacked over additive transform interpolates from underlying additive value.
    let add_to_tf_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 20">
        <rect width="10" height="10" fill="#ff0000">
            <animateTransform attributeName="transform" type="translate" from="0" to="20" dur="2s" additive="sum"/>
            <animateTransform attributeName="transform" type="translate" to="30" begin="1s" dur="1s"/>
        </rect>
    </svg>"##;
    let att_mid = sample_svg_at(add_to_tf_svg, 1.5, None);
    assert!(
        att_mid.contains("translate(22.5)"),
        "to-only transform over additive 15 -> 30 at 0.5 must yield 22.5: {att_mid}"
    );

    // 12d. VA01 stream parity when RectX=10 is followed by mismatched CircleCx=30 on the same Rect.
    let mut mixed_ch_asset = compile_svg(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="16" viewBox="0 0 32 16"><rect x="0" y="0" width="8" height="16" fill="#ff0000"/></svg>"##,
        CompileOptions::default(),
    )
    .unwrap();
    if let IrPayload::Vector(ref mut scene) = mixed_ch_asset.payload {
        scene.tracks.push(IrTrack {
            target_node: 0,
            channel: IrChannel::RectX,
            timing,
            keyframes: vec![
                IrKeyframe {
                    time_ms: 0,
                    value: IrTrackValue::Scalar(10.0),
                    easing: IrSegEasing::Linear,
                },
                IrKeyframe {
                    time_ms: 1000,
                    value: IrTrackValue::Scalar(10.0),
                    easing: IrSegEasing::Linear,
                },
            ],
        });
        scene.tracks.push(IrTrack {
            target_node: 0,
            channel: IrChannel::CircleCx,
            timing,
            keyframes: vec![
                IrKeyframe {
                    time_ms: 0,
                    value: IrTrackValue::Scalar(24.0),
                    easing: IrSegEasing::Linear,
                },
                IrKeyframe {
                    time_ms: 1000,
                    value: IrTrackValue::Scalar(24.0),
                    easing: IrSegEasing::Linear,
                },
            ],
        });
    }
    let mixed_bytes = mixed_ch_asset.encode();
    let mixed_owned = rasterize_rgba(
        &mixed_ch_asset,
        32,
        16,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    let mut mixed_stream = vec![0u8; 32 * 16 * 4];
    {
        let mut s = Rgba8888Surface::new(32, 16, &mut mixed_stream).unwrap();
        render_stream(
            &AssetRef::parse(&mixed_bytes).unwrap(),
            RenderOptions {
                time_ms: Some(500),
                ..Default::default()
            },
            &mut s,
            &mut cells,
            &mut ov,
            None,
        )
        .unwrap();
        s.unpremultiply_in_place();
    }
    assert_eq!(
        mixed_owned, mixed_stream,
        "mismatched CircleCx must not clobber valid RectX in stream eval"
    );
    assert_eq!(&mixed_stream[(8 * 32 + 14) * 4..(8 * 32 + 14) * 4 + 4], &[255, 0, 0, 255]);
}

#[test]
fn round22_full_review_p1_p2_regressions() {
    use vecanim_compiler::svg::{analyze_svg_capabilities, normalize_monochrome};
    use vecanim_compiler::svg_anim::{inspect_svg_animation, sample_svg_at, sample_svg_frames_with_bleed};
    use vecanim_ir::{IrChannel, IrKeyframe, IrSegEasing, IrStepPos, IrTrack, IrTrackValue};

    // 1. Rotated circle inside <g clip-path="url(#obb)"> uses exact SVG 2 transformed circle bounds [10, 10, 90, 90],
    // not the sqrt(2)-inflated rotated AABB (which usvg approximates by transforming the local AABB).
    let rot_obb_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">
        <defs>
            <clipPath id="obb" clipPathUnits="objectBoundingBox">
                <rect x="0.25" y="0.25" width="0.5" height="0.5"/>
            </clipPath>
        </defs>
        <g clip-path="url(#obb)">
            <circle cx="50" cy="50" r="40" transform="rotate(45 50 50)" fill="#ff0000"/>
        </g>
    </svg>"##;
    let ro_asset = compile_svg(rot_obb_svg, CompileOptions::default()).unwrap();
    let ro_px = rasterize_rgba(&ro_asset, 100, 100, RenderOptions::default()).unwrap();
    // Exact circle bbox is [10, 10, 90, 90] (size 80), so 0.25..0.75 clips to [30, 70].
    // Pixel (25, 50) and (29, 50) lie outside [30, 70], while (31, 50) and (69, 50) lie inside.
    assert_eq!(
        ro_px[(50 * 100 + 25) * 4 + 3],
        0,
        "rotated circle OBB must not inflate clip region"
    );
    assert_eq!(ro_px[(50 * 100 + 29) * 4 + 3], 0, "pixel x=29 lies outside exact [30, 70] clip");
    assert_eq!(&ro_px[(50 * 100 + 31) * 4..(50 * 100 + 31) * 4 + 4], &[255, 0, 0, 255]);
    assert_eq!(&ro_px[(50 * 100 + 69) * 4..(50 * 100 + 69) * 4 + 4], &[255, 0, 0, 255]);
    assert_eq!(ro_px[(50 * 100 + 71) * 4 + 3], 0, "pixel x=71 lies outside exact [30, 70] clip");
    // Also verify zero-alloc stream matches owned rendering on rotated OBB clip.
    let ro_bytes = ro_asset.encode();
    let mut ro_stream = vec![0u8; 100 * 100 * 4];
    let mut ro_cells = vec![CellNode::default(); 2048];
    let mut ro_ov = vec![NodeOverride::default(); 16];
    let mut ro_clip = vec![0u8; 100 * 100];
    {
        let mut s = Rgba8888Surface::new(100, 100, &mut ro_stream).unwrap();
        render_stream(
            &AssetRef::parse(&ro_bytes).unwrap(),
            RenderOptions::default(),
            &mut s,
            &mut ro_cells,
            &mut ro_ov,
            Some(&mut ro_clip),
        )
        .unwrap();
        s.unpremultiply_in_place();
    }
    assert_eq!(ro_px, ro_stream, "rotated OBB circle stream must match owned render");

    // 2. Closed perimeter-40 square with stroke-dasharray="40 10" preserves closed miter join at origin.
    let exact_dash_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40" viewBox="0 0 40 40">
        <path d="M15 15 H25 V25 H15 Z" fill="none" stroke="#000000" stroke-width="6" stroke-linejoin="miter" stroke-dasharray="40 10"/>
    </svg>"##;
    let ed_asset = compile_svg(exact_dash_svg, CompileOptions::default()).unwrap();
    let ed_px = rasterize_rgba(&ed_asset, 40, 40, RenderOptions::default()).unwrap();
    // Outer miter corner near (13, 13) must be filled by the closed join.
    assert_eq!(
        ed_px[(13 * 40 + 13) * 4 + 3],
        255,
        "closed dash ending at perimeter 40 must preserve miter join"
    );

    // 3. Tiny user-space viewBox (5e-7) linear gradient and stroke scaled up to 64x64 render accurately.
    let micro_vb_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 0.0000005 0.0000005">
        <defs>
            <linearGradient id="mg" x1="0" y1="0" x2="1" y2="0">
                <stop offset="0" stop-color="#ff0000"/>
                <stop offset="1" stop-color="#0000ff"/>
            </linearGradient>
        </defs>
        <rect x="0" y="0" width="0.0000005" height="0.0000005" fill="url(#mg)"/>
        <path d="M0.0000001 0.00000025 H0.0000004" fill="none" stroke="#00ff00" stroke-width="0.0000001"/>
    </svg>"##;
    let mv_asset = compile_svg(micro_vb_svg, CompileOptions::default()).unwrap();
    let mv_px = rasterize_rgba(&mv_asset, 64, 64, RenderOptions::default()).unwrap();
    assert!(
        mv_px[(4 * 64 + 4) * 4] > 200 && mv_px[(4 * 64 + 4) * 4 + 2] < 60,
        "left side of micro-viewBox gradient must be red"
    );
    assert!(
        mv_px[(4 * 64 + 60) * 4 + 2] > 200 && mv_px[(4 * 64 + 60) * 4] < 60,
        "right side of micro-viewBox gradient must be blue"
    );
    assert_eq!(
        &mv_px[(32 * 64 + 32) * 4..(32 * 64 + 32) * 4 + 4],
        &[0, 255, 0, 255],
        "micro user-space stroke must render visibly"
    );

    // 4. Baked-frame `replace_current_color_fast` preserves id="currentColor" while recoloring fill="currentColor".
    let id_cc_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32" viewBox="0 0 32 32">
        <defs>
            <filter id="noop"><feOffset dx="0" dy="0"/></filter>
            <linearGradient id="currentColor" x1="0" y1="0" x2="1" y2="0">
                <stop offset="0" stop-color="#ff0000"/>
                <stop offset="1" stop-color="#ff0000"/>
            </linearGradient>
        </defs>
        <rect x="0" y="0" width="16" height="32" fill="url(#currentColor)" filter="url(#noop)"/>
        <rect x="16" y="0" width="16" height="32" fill="currentColor"/>
    </svg>"##;
    let id_cc_asset = compile_svg(id_cc_svg, CompileOptions::default()).unwrap();
    assert!(matches!(id_cc_asset.payload, IrPayload::BakedFrames { .. }));
    let id_cc_out = emit_svg(
        &id_cc_asset,
        RenderOptions {
            color: Some(Rgb::new(0, 255, 0)),
            ..Default::default()
        },
    );
    assert!(
        id_cc_out.contains("id=\"currentColor\""),
        "id=\"currentColor\" must not be rewritten: {id_cc_out}"
    );
    assert!(
        id_cc_out.contains("fill=\"#00ff00\""),
        "fill=\"currentColor\" must be rewritten: {id_cc_out}"
    );

    // 5. `fill_backwards` + `Steps(4, JumpStart)` during pre-start delay holds initial keyframe (0.0, not 0.25) in owned and stream eval.
    let mut step_asset = compile_svg(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="16" viewBox="0 0 32 16"><rect x="0" y="0" width="8" height="16" fill="#ff0000"/></svg>"##,
        CompileOptions::default(),
    )
    .unwrap();
    if let IrPayload::Vector(ref mut scene) = step_asset.payload {
        scene.tracks.push(IrTrack {
            target_node: 0,
            channel: IrChannel::RectX,
            timing: IrTrackTiming {
                begin_ms: 500,
                dur_ms: 1000,
                cycle_period_ms: None,
                active_dur_ms: Some(1000),
                fill_forwards: true,
                fill_backwards: true,
                open_start_closed_end: false,
                direction: IrDirection::Normal,
            },
            keyframes: vec![
                IrKeyframe {
                    time_ms: 0,
                    value: IrTrackValue::Scalar(0.0),
                    easing: IrSegEasing::Steps(4, IrStepPos::JumpStart),
                },
                IrKeyframe {
                    time_ms: 1000,
                    value: IrTrackValue::Scalar(24.0),
                    easing: IrSegEasing::Linear,
                },
            ],
        });
    }
    let step_bytes = step_asset.encode();
    let step_owned = rasterize_rgba(
        &step_asset,
        32,
        16,
        RenderOptions {
            time_ms: Some(100),
            ..Default::default()
        },
    )
    .unwrap();
    let mut step_stream = vec![0u8; 32 * 16 * 4];
    let mut cells = vec![CellNode::default(); 512];
    let mut ov = vec![NodeOverride::default(); 16];
    {
        let mut s = Rgba8888Surface::new(32, 16, &mut step_stream).unwrap();
        render_stream(
            &AssetRef::parse(&step_bytes).unwrap(),
            RenderOptions {
                time_ms: Some(100),
                ..Default::default()
            },
            &mut s,
            &mut cells,
            &mut ov,
            None,
        )
        .unwrap();
        s.unpremultiply_in_place();
    }
    assert_eq!(
        step_owned, step_stream,
        "fill_backwards JumpStart parity between owned and stream"
    );
    // During pre-start delay (t=100ms < 500ms), RectX holds 0.0 -> pixel (2, 8) is red, (10, 8) is transparent (if JumpStart jumped to 6.0, (10, 8) would be red).
    assert_eq!(&step_owned[(8 * 32 + 2) * 4..(8 * 32 + 2) * 4 + 4], &[255, 0, 0, 255]);
    assert_eq!(
        step_owned[(8 * 32 + 10) * 4 + 3],
        0,
        "JumpStart must not advance during fill_backwards pre-start delay"
    );

    // 6. CSS calc tiny divisor & invalid `@keyframes fade extra {}`.
    let calc_tiny_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20" viewBox="0 0 40 20">
        <style>@keyframes fade extra { from { opacity: 0; } to { opacity: 1; } } rect { animation: fade 1s linear forwards; }</style>
        <rect x="0" y="0" width="calc(1e-13px / 1e-13 * 20)" height="20" fill="#ff0000"/>
    </svg>"##;
    assert!(
        inspect_svg_animation(calc_tiny_svg).is_none(),
        "@keyframes with trailing token must be rejected"
    );
    let ct_asset = compile_svg(calc_tiny_svg, CompileOptions::default()).unwrap();
    let ct_px = rasterize_rgba(&ct_asset, 40, 20, RenderOptions::default()).unwrap();
    assert_eq!(
        &ct_px[(10 * 40 + 10) * 4..(10 * 40 + 10) * 4 + 4],
        &[255, 0, 0, 255],
        "calc(1e-13px / 1e-13 * 20) must evaluate to 20px"
    );

    // 7. Deep unary minus calc does not stack overflow; CSS selector string & XML entity inline style monochrome rewrite.
    let deep_minus = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><path d="M2 12 H22" stroke="#000" stroke-width="calc({} 2px)"/></svg>"##,
        "- ".repeat(2000)
    );
    let _ = compile_svg(&deep_minus, CompileOptions::default());

    let sel_str_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24">
        <style>[data-x="a;fill:#000;"] { fill: #000; }</style>
        <rect data-x="a;fill:#000;" x="0" y="0" width="12" height="24"/>
        <rect x="12" y="0" width="12" height="24" style="fill:&#35;000"/>
    </svg>"##;
    let norm_sel = normalize_monochrome(sel_str_svg).expect("monochrome svg");
    assert!(
        norm_sel.contains(r#"[data-x="a;fill:#000;"]"#),
        "CSS attribute selector string must not be rewritten: {norm_sel}"
    );
    assert!(
        norm_sel.contains("style=\"fill:currentColor\""),
        "XML-entity inline style must be normalized: {norm_sel}"
    );

    // 8. PI containing `>`, non-SVG <m:image/> / <m:item>, var(--&#105;nk), var(--w, 5)px, fill:unset, stop-color=" currentColor ".
    let pi_and_ns_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:m="https://example.com/meta" width="24" height="24" viewBox="0 0 24 24">
        <?meta a > <path fill="currentColor"/> ?>
        <metadata><m:image/><m:item fill="var(--ink, red)"/></metadata>
        <rect x="0" y="0" width="24" height="24" fill="#ff0000"/>
    </svg>"##;
    let caps = analyze_svg_capabilities(pi_and_ns_svg);
    assert!(!caps.has_embedded_image, "non-SVG <m:image/> must not set has_embedded_image");
    let pi_asset = compile_svg(pi_and_ns_svg, CompileOptions::default()).unwrap();
    assert!(
        !pi_asset.flags.contains(AssetFlags::SUPPORTS_COLOR),
        "currentColor inside XML PI must not set SUPPORTS_COLOR"
    );

    let ns_var_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:m="https://example.com/meta" viewBox="0 0 24 24">
        <metadata><m:item fill="var(--ink, red)"/></metadata>
        <rect x="0" y="0" width="24" height="24" fill="currentColor"/>
    </svg>"##;
    let resolved_ns = normalize_monochrome(ns_var_svg).expect("currentColor svg");
    assert!(
        resolved_ns.contains(r#"<m:item fill="var(--ink, red)"/>"#),
        "non-SVG element var() must remain untouched: {resolved_ns}"
    );

    let var_ent_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" style="--ink:currentColor" viewBox="0 0 24 24">
        <rect x="0" y="0" width="var(--w, 5)px" height="24" fill="var(--&#105;nk, #ff0000)"/>
    </svg>"##;
    let resolved_ve = normalize_monochrome(var_ent_svg).expect("currentColor svg");
    assert!(
        resolved_ve.contains("var(--&#105;nk, #ff0000)"),
        "entity-encoded defined var must not be replaced by fallback: {resolved_ve}"
    );
    assert!(
        resolved_ve.contains("5/**/px"),
        "adjacent token boundary after var fallback must not merge into 5px: {resolved_ve}"
    );

    let unset_and_stop_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32" viewBox="0 0 32 32">
        <defs>
            <linearGradient id="gws" x1="0" y1="0" x2="1" y2="0">
                <stop offset="0" stop-color=" currentColor "/>
                <stop offset="1" stop-color=" currentColor "/>
            </linearGradient>
        </defs>
        <g fill="currentColor"><rect x="0" y="0" width="16" height="32" style="fill:unset"/></g>
        <rect x="16" y="0" width="16" height="32" fill="url(#gws)"/>
    </svg>"##;
    let us_asset = compile_svg(unset_and_stop_svg, CompileOptions::default()).unwrap();
    assert!(us_asset.flags.contains(AssetFlags::SUPPORTS_COLOR));
    let us_px = rasterize_rgba(
        &us_asset,
        32,
        32,
        RenderOptions {
            color: Some(Rgb::new(0, 128, 255)),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        &us_px[(16 * 32 + 8) * 4..(16 * 32 + 8) * 4 + 4],
        &[0, 128, 255, 255],
        "fill:unset must inherit currentColor"
    );
    assert_eq!(
        &us_px[(16 * 32 + 24) * 4..(16 * 32 + 24) * 4 + 4],
        &[0, 128, 255, 255],
        "stop-color with spaces must resolve currentColor"
    );

    // 9. Root marker fallback, clipPath visibility inheritance, opacity:inherit, invalid display, >16-deep gradient href chain.
    let root_marker_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32" viewBox="0 0 32 32" marker-end="url(#arr)">
        <defs><marker id="arr" markerWidth="6" markerHeight="6" refX="3" refY="3"><circle cx="3" cy="3" r="3" fill="#ff0000"/></marker></defs>
        <path d="M4 16 H24" stroke="#000" stroke-width="2"/>
    </svg>"##;
    let rm_asset = compile_svg(root_marker_svg, CompileOptions::default()).unwrap();
    assert!(
        matches!(rm_asset.payload, IrPayload::BakedFrames { .. }),
        "root <svg marker-end> must fall back to BakedFrames"
    );

    let hidden_clip_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32" viewBox="0 0 32 32">
        <defs><clipPath id="hc" visibility="hidden"><rect x="0" y="0" width="32" height="32"/></clipPath></defs>
        <rect x="0" y="0" width="32" height="32" fill="#ff0000" clip-path="url(#hc)"/>
    </svg>"##;
    let hc_asset = compile_svg(hidden_clip_svg, CompileOptions::default()).unwrap();
    let hc_px = rasterize_rgba(&hc_asset, 32, 32, RenderOptions::default()).unwrap();
    assert_eq!(
        hc_px[(16 * 32 + 16) * 4 + 3],
        0,
        "clipPath visibility=hidden must hide child clip shapes"
    );

    let op_inh_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24">
        <g opacity="0.5"><rect x="0" y="0" width="24" height="24" fill="#ff0000" style="opacity:inherit"/></g>
    </svg>"##;
    let oi_asset = compile_svg(op_inh_svg, CompileOptions::default()).unwrap();
    let oi_px = rasterize_rgba(&oi_asset, 24, 24, RenderOptions::default()).unwrap();
    assert!(
        (oi_px[(12 * 24 + 12) * 4 + 3] as i32 - 64).abs() <= 2,
        "opacity:inherit inside 0.5 group must yield ~0.25 alpha (64), got {}",
        oi_px[(12 * 24 + 12) * 4 + 3]
    );

    let bogus_disp_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24">
        <rect x="0" y="0" width="24" height="24" fill="#ff0000" style="display:none;display:bogus"/>
    </svg>"##;
    let bd_asset = compile_svg(bogus_disp_svg, CompileOptions::default()).unwrap();
    let bd_px = rasterize_rgba(&bd_asset, 24, 24, RenderOptions::default()).unwrap();
    assert_eq!(
        bd_px[(12 * 24 + 12) * 4 + 3],
        0,
        "invalid display:bogus must not override display:none"
    );

    let mut deep_grad = String::from(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><defs>"##,
    );
    deep_grad.push_str(r##"<linearGradient id="g0"><stop offset="0" stop-color="#ff0000"/><stop offset="1" stop-color="#0000ff"/></linearGradient>"##);
    for i in 1..=20 {
        deep_grad.push_str(&format!(r##"<linearGradient id="g{i}" href="#g{}"/>"##, i - 1));
    }
    deep_grad.push_str(r##"</defs><rect x="0" y="0" width="24" height="24" fill="url(#g20)"/></svg>"##);
    let dg_asset = compile_svg(&deep_grad, CompileOptions::default()).unwrap();
    assert!(
        matches!(dg_asset.payload, IrPayload::BakedFrames { .. }),
        ">16-deep gradient href chain must fall back cleanly"
    );

    // 10. CSS animation shorthand validation, omitted fill-box origin, calc() transform-origin.
    let bad_shorthand_3time = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
        <style>@keyframes f { from { opacity: 0; } to { opacity: 1; } } rect { animation: f 1s 2s 3s linear; }</style>
        <rect width="10" height="10"/>
    </svg>"##;
    assert!(
        inspect_svg_animation(bad_shorthand_3time).is_none(),
        "3 time tokens in animation shorthand must be rejected"
    );
    let bad_shorthand_2iter = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
        <style>@keyframes f { from { opacity: 0; } to { opacity: 1; } } rect { animation: f 1s linear 2 3; }</style>
        <rect width="10" height="10"/>
    </svg>"##;
    assert!(
        inspect_svg_animation(bad_shorthand_2iter).is_none(),
        "duplicate iteration count in animation shorthand must be rejected"
    );

    let fillbox_omit_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="60" viewBox="0 0 60 60">
        <style>@keyframes s { from { transform: scale(0.5); } to { transform: scale(0.5); } } rect { transform-box: fill-box; animation: s 1s linear forwards; }</style>
        <rect x="20" y="20" width="20" height="20" fill="#ff0000"/>
    </svg>"##;
    let fbo_asset = compile_svg(fillbox_omit_svg, CompileOptions::default()).unwrap();
    let fbo_px = rasterize_rgba(
        &fbo_asset,
        60,
        60,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    // Omitted transform-origin with fill-box defaults to 0 0 of reference box -> (20, 20), so scaled rect is [20, 30] x [20, 30].
    assert_eq!(&fbo_px[(25 * 60 + 25) * 4..(25 * 60 + 25) * 4 + 4], &[255, 0, 0, 255]);
    assert_eq!(
        fbo_px[(35 * 60 + 35) * 4 + 3],
        0,
        "omitted fill-box origin must anchor at (20, 20), not (0, 0) or center"
    );

    let calc_orig_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="60" viewBox="0 0 60 60">
        <style>@keyframes r { from { transform: rotate(180deg); } to { transform: rotate(180deg); } } rect { transform-origin: calc(10px + 20px) 30px; animation: r 1s linear forwards; }</style>
        <rect x="30" y="25" width="10" height="10" fill="#ff0000"/>
    </svg>"##;
    let co_asset = compile_svg(calc_orig_svg, CompileOptions::default()).unwrap();
    let co_px = rasterize_rgba(
        &co_asset,
        60,
        60,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    // Rotated 180deg around (30, 30) moves [30..40, 25..35] to [20..30, 25..35].
    assert_eq!(
        &co_px[(30 * 60 + 25) * 4..(30 * 60 + 25) * 4 + 4],
        &[255, 0, 0, 255],
        "calc(10px + 20px) transform-origin must parse as 30px"
    );

    // 11. SMIL discrete display, parent fill-box w/ child transform, from+by %, to-only rotate, cyclic begin order, multi-seed cycle, restart=whenNotActive, invalid repeatDur, 50ms cycle, mixed-case Px bleed.
    let disp_smil_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24">
        <rect x="0" y="0" width="24" height="24" fill="#ff0000">
            <animate attributeName="display" values="none;inline" dur="2s" fill="freeze"/>
        </rect>
    </svg>"##;
    let ds_asset = compile_svg(disp_smil_svg, CompileOptions::default()).unwrap();
    let ds_500 = rasterize_rgba(
        &ds_asset,
        24,
        24,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    let ds_1200 = rasterize_rgba(
        &ds_asset,
        24,
        24,
        RenderOptions {
            time_ms: Some(1200),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        ds_500[(12 * 24 + 12) * 4 + 3],
        0,
        "discrete display none;inline must be hidden at 0.5s"
    );
    assert_eq!(
        &ds_1200[(12 * 24 + 12) * 4..(12 * 24 + 12) * 4 + 4],
        &[255, 0, 0, 255],
        "discrete display none;inline must flip to inline at 1.0s"
    );

    let parent_child_tf_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="60" viewBox="0 0 60 60">
        <style>
            @keyframes grot { from { transform: rotate(0deg); } to { transform: rotate(90deg); } }
            @keyframes cmove { from { transform: translateX(0px); } to { transform: translateX(20px); } }
            g { transform-box: fill-box; transform-origin: 50% 50%; animation: grot 1s linear forwards; }
            rect { animation: cmove 1s linear forwards; }
        </style>
        <g><rect x="10" y="10" width="10" height="10" fill="#ff0000"/></g>
    </svg>"##;
    let pctf_asset = compile_svg(parent_child_tf_svg, CompileOptions::default()).unwrap();
    assert!(
        matches!(pctf_asset.payload, IrPayload::BakedFrames { .. }),
        "parent fill-box with child transform animation must fall back to BakedFrames"
    );

    let from_by_pct_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="20" viewBox="0 0 100 20">
        <rect x="0" y="0" width="10" height="20" fill="#ff0000">
            <animate attributeName="x" from="10" by="50%" dur="1s" fill="freeze"/>
        </rect>
    </svg>"##;
    let fbp_end = sample_svg_at(from_by_pct_svg, 1.0, None);
    assert!(
        fbp_end.contains("x=\"60\""),
        "from=10 by=50% on viewBox width=100 must reach x=60: {fbp_end}"
    );

    let to_rot_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">
        <rect x="0" y="0" width="10" height="10" transform="rotate(90)" fill="#ff0000">
            <animateTransform attributeName="transform" type="rotate" to="180 50 50" dur="1s" fill="freeze"/>
        </rect>
    </svg>"##;
    let tr_t0 = sample_svg_at(to_rot_svg, 0.0, None);
    assert!(
        tr_t0.contains("rotate(90 0 0)") || tr_t0.contains("rotate(90)"),
        "to-only 3-arg rotate on 1-arg base must keep pivot (0, 0) at t=0: {tr_t0}"
    );

    let rev_cycle_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
        <rect width="10" height="10"><animate id="a" begin="a.end;0s" attributeName="x" from="0" to="10" dur="0.5s"/></rect>
    </svg>"##;
    let rc_spec = inspect_svg_animation(rev_cycle_svg).expect("reversed begin cycle");
    assert!(rc_spec.loops(), "begin=\"a.end;0s\" must be detected as a loop");

    let multi_seed_cycle_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
        <rect width="10" height="10"><animate id="a" begin="0s;0.5s;a.begin+2s" attributeName="x" from="0" to="10" dur="0.2s"/></rect>
    </svg>"##;
    let msc_mid = sample_svg_at(multi_seed_cycle_svg, 0.6, None);
    assert!(
        msc_mid.contains("x=\"5\""),
        "second seed begin 0.5s on cyclic head must remain active at 0.6s: {msc_mid}"
    );

    let wna_cycle_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
        <rect width="10" height="10">
            <animate id="a" begin="0s;a.end" attributeName="y" from="0" to="10" dur="1s"/>
            <animate begin="a.begin" restart="whenNotActive" attributeName="x" from="0" to="20" dur="2s"/>
        </rect>
    </svg>"##;
    let wna_15 = sample_svg_at(wna_cycle_svg, 1.5, None);
    assert!(
        wna_15.contains("x=\"15\""),
        "restart=whenNotActive dur=2s listener on 1s loop must continue to x=15 at t=1.5s, not restart at 1s: {wna_15}"
    );

    let bad_rd_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
        <rect width="10" height="10"><animate attributeName="x" from="0" to="10" dur="1s" repeatDur="invalid"/></rect>
    </svg>"##;
    let brd_spec = inspect_svg_animation(bad_rd_svg).expect("invalid repeatDur animation");
    assert!(
        !brd_spec.loops(),
        "invalid repeatDur must not turn a finite animation into an infinite loop"
    );

    let fast_cycle_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
        <rect width="10" height="10"><animate id="a" begin="0s;a.end" attributeName="x" from="0" to="10" dur="50ms"/></rect>
    </svg>"##;
    let fc_spec = inspect_svg_animation(fast_cycle_svg).expect("50ms cyclic animation");
    assert!(fc_spec.loops(), "50ms self-loop must remain Loop");

    let mixed_px_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24Px" height="24pX" viewBox="0 0 24 24">
        <rect x="0" y="0" width="24" height="24" fill="#ff0000">
            <animateTransform attributeName="transform" type="translate" from="0 0" to="8 0" dur="1s"/>
        </rect>
    </svg>"##;
    let (bleed_frames, bleed_margin) = sample_svg_frames_with_bleed(mixed_px_svg, 4, None);
    assert!(bleed_margin > 0.0, "overflowing rect must expand bleed, got {bleed_margin}");
    assert!(
        !bleed_frames[0].contains("width=\"24Px\""),
        "mixed-case 24Px width must be scaled when bleed expands: {}",
        bleed_frames[0]
    );

    // 12. Post-fix cross-review regressions:
    // 12a. `replace_current_color_fast` preserves `class="icon currentColor"`, `[class~="currentColor"]`, and `begin="currentColor.click"`.
    let cls_cc_svg = r##"<svg xmlns="http://www.w3.org/2000/svg"><style>[class~="currentColor"]{fill:red}</style><rect id="currentColor" class="icon currentColor" fill="currentColor" width="10" height="10"><animate begin="currentColor.click" attributeName="x" to="5" dur="1s"/></rect></svg>"##;
    let cls_cc_out = vecanim::replace_current_color_fast(cls_cc_svg, Rgb::new(0, 0, 0));
    assert!(
        cls_cc_out.contains(r#"[class~="currentColor"]"#),
        "CSS attr selector class~=currentColor must be preserved: {cls_cc_out}"
    );
    assert!(
        cls_cc_out.contains(r#"class="icon currentColor""#),
        "multi-token class attr must be preserved: {cls_cc_out}"
    );
    assert!(
        cls_cc_out.contains(r#"begin="currentColor.click""#),
        "SMIL event id reference currentColor.click must be preserved: {cls_cc_out}"
    );
    assert!(
        cls_cc_out.contains(r##"fill="#000000""##),
        "fill=currentColor must still be replaced: {cls_cc_out}"
    );

    // 12b. CSS escaped quote outside string (`.foo\'bar`) does not swallow following paint rules.
    let esc_q_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
        <style>.foo\'bar { fill: #000; } .icon { fill: #000; }</style>
        <rect class="icon" width="24" height="24"/>
    </svg>"##;
    let esc_q_norm = normalize_monochrome(esc_q_svg).expect("monochrome svg");
    assert!(
        esc_q_norm.contains(".icon { fill: currentColor; }"),
        "escaped quote in selector must not skip subsequent paint rules: {esc_q_norm}"
    );

    // 12c. Root <svg marker-start="none" marker-end="url(#arr)"> falls back to BakedFrames.
    let root_m2_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32" viewBox="0 0 32 32" marker-start="none" marker-end="url(#arr)">
        <defs><marker id="arr" markerWidth="6" markerHeight="6" refX="3" refY="3"><circle cx="3" cy="3" r="3" fill="#ff0000"/></marker></defs>
        <path d="M4 16 H24" stroke="#000" stroke-width="2"/>
    </svg>"##;
    let rm2_asset = compile_svg(root_m2_svg, CompileOptions::default()).unwrap();
    assert!(
        matches!(rm2_asset.payload, IrPayload::BakedFrames { .. }),
        "marker-start=none must not mask marker-end=url(...)"
    );

    // 12d. `restart="whenNotActive"` with `dur="70ms"` on `10ms` period triggers exactly at `70ms` (integer tick ceil-div, not f64 7.000000000000001 -> 8).
    let wna_exact_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 20">
        <rect width="10" height="10">
            <animate id="a" begin="0s;a.end" attributeName="y" from="0" to="10" dur="10ms"/>
            <animate begin="a.begin" restart="whenNotActive" attributeName="x" from="0" to="70" dur="70ms"/>
        </rect>
    </svg>"##;
    let wna_75 = sample_svg_at(wna_exact_svg, 0.075, None);
    assert!(
        wna_75.contains("x=\"5\""),
        "70ms dur on 10ms period must restart at 70ms -> x=5 at 75ms: {wna_75}"
    );

    // 12e. `transform-origin: calc(50% + 10px) 50%` with non-zero viewBox origin `100 200 400 200` applies viewBox origin (`100 + 200 + 10 = 310`).
    let calc_nz_vb_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="200" viewBox="100 200 400 200">
        <style>@keyframes r { from { transform: rotate(180deg); } to { transform: rotate(180deg); } } rect { transform-box: view-box; transform-origin: calc(50% + 10px) 50%; animation: r 1s linear forwards; }</style>
        <rect x="310" y="290" width="20" height="20" fill="#ff0000"/>
    </svg>"##;
    let cnz_asset = compile_svg(calc_nz_vb_svg, CompileOptions::default()).unwrap();
    let cnz_px = rasterize_rgba(
        &cnz_asset,
        400,
        200,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    // Rotating [310..330, 290..310] 180deg around (310, 300) moves it to [290..310, 290..310] -> viewBox x=300 maps to pixel x=200, y=300 maps to pixel y=100.
    assert_eq!(
        &cnz_px[(100 * 400 + 200) * 4..(100 * 400 + 200) * 4 + 4],
        &[255, 0, 0, 255],
        "calc(50% + 10px) origin on viewBox(100,200,400,200) must pivot at (310, 300)"
    );
}

#[test]
fn round23_full_review_p1_p2_regressions() {
    use vecanim_compiler::svg::{ensure_view_box, recolor_adaptive, supports_color_adaptive};
    use vecanim_compiler::svg_anim::{inspect_svg_animation, sample_svg_at};
    use vecanim_ir::{Easing, IrClipItem, IrClipPath, IrLineCap, IrLineJoin, PlaybackOptions, invert_affine};

    // 1. Non-finite Rect dimensions with non-axis-aligned transform inside OBB clip must not panic.
    let nan_scene = IrScene {
        gradients: Vec::new(),
        clip_paths: vec![IrClipPath {
            user_space_on_use: false,
            transform: IDENTITY_TRANSFORM,
            items: vec![IrClipItem {
                geom: IrGeom::Rect {
                    x: 0.0,
                    y: 0.0,
                    w: 1.0,
                    h: 1.0,
                    rx: 0.0,
                    ry: 0.0,
                },
                even_odd: false,
                transform: IDENTITY_TRANSFORM,
            }],
        }],
        nodes: vec![
            IrNode::Group(IrGroup {
                transform: IDENTITY_TRANSFORM,
                opacity: 1.0,
                visible: true,
                clip_id: Some(0),
                mask_id: None,
                children: 1..2,
            }),
            IrNode::Shape(IrShape {
                geom: IrGeom::Rect {
                    x: 0.0,
                    y: 0.0,
                    w: f32::NAN,
                    h: 10.0,
                    rx: 1.0,
                    ry: 1.0,
                },
                fill: IrPaint::Solid(IrColor::rgba(255, 0, 0, 255)),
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
                opacity: 1.0,
                transform: [0.0, 1.0, -1.0, 0.0, 10.0, 0.0],
                visible: true,
                clip_id: None,
                mask_id: None,
            }),
        ],
        masks: Vec::new(),
        root_children: 0..1,
        static_pose_time_ms: None,
        static_overrides: Vec::new(),
        tracks: Vec::new(),
    };
    let nan_asset = CompiledAsset {
        flags: AssetFlags::default(),
        view_box: [0.0, 0.0, 20.0, 20.0],
        width: Some(20.0),
        height: Some(20.0),
        anim: None,
        payload: IrPayload::Vector(nan_scene),
    };
    let _ = rasterize_rgba(&nan_asset, 20, 20, RenderOptions::default()).unwrap();
    let nan_bytes = nan_asset.encode();
    let mut nan_px = vec![0u8; 20 * 20 * 4];
    let mut cells = vec![CellNode::default(); 512];
    let mut ov = vec![NodeOverride::default(); 8];
    let mut clip = vec![0u8; 20 * 20];
    {
        let mut s = Rgba8888Surface::new(20, 20, &mut nan_px).unwrap();
        render_stream(
            &AssetRef::parse(&nan_bytes).unwrap(),
            RenderOptions::default(),
            &mut s,
            &mut cells,
            &mut ov,
            Some(&mut clip),
        )
        .unwrap();
    }

    // 2. Cyclic VA01 group children `0..2` terminates in O(1) without exponential blowup.
    let cyc_scene = IrScene {
        gradients: Vec::new(),
        clip_paths: Vec::new(),
        nodes: vec![
            IrNode::Group(IrGroup {
                transform: IDENTITY_TRANSFORM,
                opacity: 1.0,
                visible: true,
                clip_id: None,
                mask_id: None,
                children: 0..2,
            }),
            IrNode::Group(IrGroup {
                transform: IDENTITY_TRANSFORM,
                opacity: 1.0,
                visible: true,
                clip_id: None,
                mask_id: None,
                children: 0..2,
            }),
        ],
        masks: Vec::new(),
        root_children: 0..1,
        static_pose_time_ms: None,
        static_overrides: Vec::new(),
        tracks: Vec::new(),
    };
    let cyc_asset = CompiledAsset {
        flags: AssetFlags::default(),
        view_box: [0.0, 0.0, 16.0, 16.0],
        width: Some(16.0),
        height: Some(16.0),
        anim: None,
        payload: IrPayload::Vector(cyc_scene),
    };
    let _ = rasterize_rgba(&cyc_asset, 16, 16, RenderOptions::default()).unwrap();
    let cyc_bytes = cyc_asset.encode();
    let mut cyc_px = vec![0u8; 16 * 16 * 4];
    {
        let mut s = Rgba8888Surface::new(16, 16, &mut cyc_px).unwrap();
        render_stream(
            &AssetRef::parse(&cyc_bytes).unwrap(),
            RenderOptions::default(),
            &mut s,
            &mut cells,
            &mut ov,
            None,
        )
        .unwrap();
    }

    // 3. 5-deep nested non-inverted alpha masks with empty M5 hide the root shape instead of leaking visible.
    let mk_rect = |mask_id: Option<u16>| {
        IrNode::Shape(IrShape {
            geom: IrGeom::Rect {
                x: 0.0,
                y: 0.0,
                w: 16.0,
                h: 16.0,
                rx: 0.0,
                ry: 0.0,
            },
            fill: IrPaint::Solid(IrColor::rgba(255, 0, 0, 255)),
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
            opacity: 1.0,
            transform: IDENTITY_TRANSFORM,
            visible: true,
            clip_id: None,
            mask_id,
        })
    };
    let deep_mask_asset = CompiledAsset {
        flags: AssetFlags::default(),
        view_box: [0.0, 0.0, 16.0, 16.0],
        width: Some(16.0),
        height: Some(16.0),
        anim: None,
        payload: IrPayload::Vector(IrScene {
            gradients: Vec::new(),
            clip_paths: Vec::new(),
            nodes: vec![
                mk_rect(Some(0)),
                mk_rect(Some(1)),
                mk_rect(Some(2)),
                mk_rect(Some(3)),
                mk_rect(Some(4)),
            ],
            masks: vec![
                IrMask {
                    alpha_mask: true,
                    inverted: false,
                    mask_units_user_space: true,
                    content_units_user_space: true,
                    bounds: None,
                    children: 1..2,
                },
                IrMask {
                    alpha_mask: true,
                    inverted: false,
                    mask_units_user_space: true,
                    content_units_user_space: true,
                    bounds: None,
                    children: 2..3,
                },
                IrMask {
                    alpha_mask: true,
                    inverted: false,
                    mask_units_user_space: true,
                    content_units_user_space: true,
                    bounds: None,
                    children: 3..4,
                },
                IrMask {
                    alpha_mask: true,
                    inverted: false,
                    mask_units_user_space: true,
                    content_units_user_space: true,
                    bounds: None,
                    children: 4..5,
                },
                IrMask {
                    alpha_mask: true,
                    inverted: false,
                    mask_units_user_space: true,
                    content_units_user_space: true,
                    bounds: None,
                    children: 0..0,
                },
            ],
            root_children: 0..1,
            static_pose_time_ms: None,
            static_overrides: Vec::new(),
            tracks: Vec::new(),
        }),
    };
    let dm_px = rasterize_rgba(&deep_mask_asset, 16, 16, RenderOptions::default()).unwrap();
    assert_eq!(
        dm_px[(8 * 16 + 8) * 4 + 3],
        0,
        "5-deep nested mask ending in empty mask must hide root shape"
    );

    // 4. `invert_affine` handles micro uniform scale `1e-7`, `Easing::invert` is accurate near steep origin, `PlaybackOptions::is_default` is tight.
    let inv = invert_affine([1e-7, 0.0, 0.0, 1e-7, 0.0, 0.0]).expect("non-singular scale(1e-7) must invert");
    assert!((inv[0] - 1e7).abs() < 1.0 && (inv[3] - 1e7).abs() < 1.0);
    let steep = Easing::CubicBezier(0.0, 1.0, 0.0, 1.0);
    let inv_x = steep.invert(0.01);
    let eval_y = steep.evaluate(inv_x);
    assert!(
        (eval_y - 0.01).abs() < 5e-4,
        "steep cubic-bezier invert(0.01) -> x={inv_x} -> y={eval_y}"
    );
    let non_def = PlaybackOptions {
        start_frame: 0.001,
        end_frame: 0.999,
        speed: 1.005,
        ..PlaybackOptions::default()
    };
    assert!(
        !non_def.is_default(),
        "non-trivial playback trim/speed must not report is_default()"
    );

    // 5. Scaled-up micro dashes render visibly; degenerate zero-height OBB gradient stroke renders transparent.
    let micro_dash_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="4" viewBox="0 0 20 4">
        <path d="M0 0.0000002 H0.000002" transform="scale(10000000)" fill="none" stroke="#000000" stroke-width="0.0000002" stroke-linecap="butt" stroke-dasharray="0.0000005 0.0000005"/>
    </svg>"##;
    let md_asset = compile_svg(micro_dash_svg, CompileOptions::default()).unwrap();
    let md_px = rasterize_rgba(&md_asset, 20, 4, RenderOptions::default()).unwrap();
    assert_eq!(md_px[(2 * 20 + 2) * 4 + 3], 255, "scaled micro dash [0,5) must be visible");
    assert_eq!(md_px[(2 * 20 + 7) * 4 + 3], 0, "scaled micro gap [5,10) must be transparent");
    assert_eq!(md_px[(2 * 20 + 12) * 4 + 3], 255, "scaled micro dash [10,15) must be visible");

    let zero_obb_line_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10" viewBox="0 0 20 10">
        <defs><linearGradient id="g"><stop offset="0" stop-color="#ff0000"/><stop offset="1" stop-color="#0000ff"/></linearGradient></defs>
        <line x1="2" y1="5" x2="18" y2="5" stroke="url(#g)" stroke-width="4"/>
    </svg>"##;
    let zol_asset = compile_svg(zero_obb_line_svg, CompileOptions::default()).unwrap();
    let zol_px = rasterize_rgba(&zol_asset, 20, 10, RenderOptions::default()).unwrap();
    assert_eq!(
        zol_px[(5 * 20 + 10) * 4 + 3],
        0,
        "zero-height OBB gradient line must not paint solid fallback"
    );

    // 6. Malformed `/` attr does not infinite-loop; deep `var()` and deep CSS parens do not stack-overflow.
    let _ = recolor_adaptive(r#"<svg / fill="var(--x,red)"/>"#, Rgb::new(0, 0, 0));
    let deep_var = format!(
        r#"<svg><rect width="1" height="1" fill="{}red{}"/></svg>"#,
        "var(--x,".repeat(5000),
        ")".repeat(5000)
    );
    let _ = supports_color_adaptive(&deep_var);
    let deep_css = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg"><style>rect{{animation:f({})/*c*/{}}}</style><rect width="1" height="1"/></svg>"#,
        "(".repeat(5000),
        ")".repeat(5000)
    );
    let _ = inspect_svg_animation(&deep_css);

    // 7. SMIL colon clocks, unquoted `@keyframes none`, non-ASCII custom prop, CSS escape in var(), XML-encoded quotes in var(), lowercase `viewbox`.
    let colon_clock_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20">
        <rect x="0" y="0" width="10" height="10"><animate attributeName="x" from="0" to="10" begin="00:00:01.0" dur="00:02.5" fill="freeze"/></rect>
    </svg>"##;
    let cc_mid = sample_svg_at(colon_clock_svg, 2.25, None);
    assert!(
        cc_mid.contains("x=\"5\""),
        "SMIL HH:MM:SS and MM:SS.frac clocks must evaluate x=5 at 2.25s: {cc_mid}"
    );

    let kf_none_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20">
        <style>@keyframes none { from { opacity: 0 } to { opacity: 1 } } rect { animation-name: "none"; animation-duration: 1s; }</style>
        <rect width="10" height="10"/>
    </svg>"##;
    assert!(
        inspect_svg_animation(kf_none_svg).is_none(),
        "unquoted @keyframes none must be ignored"
    );

    let uni_var_svg = r##"<svg xmlns="http://www.w3.org/2000/svg"><rect width="10" height="10" style="--色currentColor:red;fill:var(--色currentColor,blue)"/></svg>"##;
    let uni_recolored = recolor_adaptive(uni_var_svg, Rgb::new(0, 255, 0));
    assert!(
        uni_recolored.contains("var(--色currentColor,blue)"),
        "non-ASCII custom prop containing currentColor must not be corrupted: {uni_recolored}"
    );

    let esc_var_svg = r##"<svg xmlns="http://www.w3.org/2000/svg"><rect width="10" height="10" style="--ink:red;fill:var(--\69 nk,blue);stroke:currentColor"/></svg>"##;
    let esc_recolored = recolor_adaptive(esc_var_svg, Rgb::new(0, 255, 0));
    assert!(
        esc_recolored.contains(r"var(--\69 nk,blue)"),
        "CSS-escaped defined custom prop must not be replaced by fallback: {esc_recolored}"
    );

    let quoted_var_svg = r##"<svg xmlns="http://www.w3.org/2000/svg"><text style="font-family:&quot;var(--x,Arial)&quot;;fill:currentColor">A</text></svg>"##;
    let qv_recolored = recolor_adaptive(quoted_var_svg, Rgb::new(0, 255, 0));
    assert!(
        qv_recolored.contains("var(--x,Arial)"),
        "XML-encoded CSS string var() must not be expanded: {qv_recolored}"
    );

    let lower_vb = ensure_view_box(
        r#"<svg width="24" height="24" viewbox="0 0 12 12"><rect width="24" height="24"/></svg>"#,
    );
    assert!(
        lower_vb.contains("viewBox=\"0 0 24 24\""),
        "invalid lowercase viewbox must not block injecting valid viewBox: {lower_vb}"
    );

    // 9. `svg_lower`: radialGradient fr fallback, SVG 2 ellipse auto ry, negative stroke-width ignored, opacity:initial, stop inherit.
    let fr_grad_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40" viewBox="0 0 40 40">
        <defs><radialGradient id="rg" r="50%" fr="25%"><stop offset="0" stop-color="#ff0000"/><stop offset="1" stop-color="#0000ff"/></radialGradient></defs>
        <rect width="40" height="40" fill="url(#rg)"/>
    </svg>"##;
    assert!(matches!(
        compile_svg(fr_grad_svg, CompileOptions::default())
            .unwrap()
            .payload,
        IrPayload::BakedFrames { .. }
    ));

    let auto_ell_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20">
        <ellipse cx="10" cy="10" rx="5" fill="#ff0000"/>
    </svg>"##;
    let ae_px = rasterize_rgba(
        &compile_svg(auto_ell_svg, CompileOptions::default()).unwrap(),
        20,
        20,
        RenderOptions::default(),
    )
    .unwrap();
    assert_eq!(
        &ae_px[(10 * 20 + 10) * 4..(10 * 20 + 10) * 4 + 4],
        &[255, 0, 0, 255],
        "ellipse omitting ry must default ry=rx"
    );

    let neg_sw_and_init_op_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20">
        <g stroke="#ff0000" stroke-width="4"><path d="M2 5 H18" stroke-width="-1"/></g>
        <rect x="2" y="12" width="16" height="6" fill="#00ff00" opacity="0" style="opacity:initial"/>
    </svg>"##;
    let nso_px = rasterize_rgba(
        &compile_svg(neg_sw_and_init_op_svg, CompileOptions::default()).unwrap(),
        20,
        20,
        RenderOptions::default(),
    )
    .unwrap();
    assert_eq!(
        &nso_px[(5 * 20 + 10) * 4..(5 * 20 + 10) * 4 + 4],
        &[255, 0, 0, 255],
        "negative stroke-width must be ignored and inherit 4"
    );
    assert_eq!(
        &nso_px[(15 * 20 + 10) * 4..(15 * 20 + 10) * 4 + 4],
        &[0, 255, 0, 255],
        "opacity:initial must override opacity=0"
    );

    let stop_inh_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20">
        <defs><linearGradient id="si" stop-color="#ff0000" stop-opacity="0.5"><stop offset="0" stop-color="inherit" stop-opacity="inherit"/><stop offset="1" stop-color="inherit" stop-opacity="inherit"/></linearGradient></defs>
        <rect width="20" height="20" fill="url(#si)"/>
    </svg>"##;
    let si_px = rasterize_rgba(
        &compile_svg(stop_inh_svg, CompileOptions::default()).unwrap(),
        20,
        20,
        RenderOptions::default(),
    )
    .unwrap();
    assert_eq!(si_px[(10 * 20 + 10) * 4], 255, "stop-color=inherit must inherit red");
    assert!(
        (si_px[(10 * 20 + 10) * 4 + 3] as i32 - 128).abs() <= 2,
        "stop-opacity=inherit must inherit 0.5"
    );

    // 10. `svg_anim`: 106ms single loop, CSS visibility transition, root viewBox + % transform fallback, animateMotion mpath + discrete, bad attrName, extra anim name, skew(), cross-svg from+by, small arc bbox, polygon miter stroke-box, 66-deep sync chain.
    let p106_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><circle r="5"><animate attributeName="opacity" values="0;1" dur="106ms" repeatCount="indefinite"/></circle></svg>"##;
    let p106_spec = inspect_svg_animation(p106_svg).unwrap();
    assert!(
        (p106_spec.duration_ms() - 106.0).abs() < 0.5,
        "single 106ms loop must not round to 110ms, got {}",
        p106_spec.duration_ms()
    );

    let vis_trans_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20">
        <style>@keyframes rev { from { visibility: hidden } to { visibility: visible } } rect { animation: rev 1s linear forwards; }</style>
        <rect width="20" height="20" fill="#ff0000"/>
    </svg>"##;
    let vt_asset = compile_svg(vis_trans_svg, CompileOptions::default()).unwrap();
    let vt_mid = rasterize_rgba(
        &vt_asset,
        20,
        20,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        &vt_mid[(10 * 20 + 10) * 4..(10 * 20 + 10) * 4 + 4],
        &[255, 0, 0, 255],
        "CSS visibility hidden->visible must be visible at 500ms"
    );

    let vb_pct_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
        <animate attributeName="viewBox" values="0 0 100 100;0 0 200 200" dur="1s" fill="freeze"/>
        <style>@keyframes mv { from { transform: translateX(0%) } to { transform: translateX(50%) } } rect { transform-box: view-box; animation: mv 1s linear forwards; }</style>
        <rect width="10" height="10" fill="#ff0000"/>
    </svg>"##;
    assert!(matches!(
        compile_svg(vb_pct_svg, CompileOptions::default())
            .unwrap()
            .payload,
        IrPayload::BakedFrames { .. }
    ));

    let mpath_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 100 20">
        <defs><path id="mp" d="M0 0 L100 0"/></defs>
        <circle r="5"><animateMotion dur="2s"><mpath xlink:href="#mp"/></animateMotion></circle>
    </svg>"##;
    let mp_mid = sample_svg_at(mpath_svg, 1.0, None);
    assert!(
        mp_mid.contains("translate(50 0)"),
        "animateMotion <mpath> must move to (50, 0): {mp_mid}"
    );

    let disc_mot_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 20">
        <circle r="5"><animateMotion path="M0 0 L100 0" dur="2s" calcMode="discrete"/></circle>
    </svg>"##;
    let dm_mid = sample_svg_at(disc_mot_svg, 0.5, None);
    assert!(
        dm_mid.contains("translate(0 0)"),
        "animateMotion calcMode=discrete must hold (0, 0) at 0.5s: {dm_mid}"
    );

    let bad_attr_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><circle r="5"><set attributeName="bad name" to="1" dur="1s"/></circle></svg>"##;
    let ba_out = sample_svg_at(bad_attr_svg, 0.5, None);
    assert!(
        resvg::usvg::Tree::from_str(
            &ba_out,
            &resvg::usvg::Options::default(),
            &resvg::usvg::Resolvers::default()
        )
        .is_ok(),
        "invalid attributeName must not produce malformed XML: {ba_out}"
    );

    let extra_name_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
        <style>@keyframes fade { from { opacity: 1 } to { opacity: 0 } } rect { animation: fade 1s linear extra; }</style>
        <rect width="10" height="10"/>
    </svg>"##;
    assert!(
        inspect_svg_animation(extra_name_svg).is_none(),
        "extra animation name in shorthand must be rejected"
    );

    let skew_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="40" viewBox="0 0 100 40">
        <style>@keyframes sk { from { transform: translateX(0px) skew(45deg, 0deg) } to { transform: translateX(20px) skew(45deg, 0deg) } } rect { animation: sk 1s linear forwards; }</style>
        <rect width="20" height="20" fill="#ff0000"/>
    </svg>"##;
    let sk_end = sample_svg_at(skew_svg, 1.0, None);
    assert!(
        sk_end.contains("matrix(1 0 1 1 0 0)"),
        "CSS skew(45deg, 0deg) must not be dropped: {sk_end}"
    );

    let cross_vb_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 200">
        <svg width="100" height="100" viewBox="0 0 100 100"><rect id="r" width="10" height="10"/></svg>
        <animate href="#r" attributeName="x" from="10" by="50%" dur="2s" fill="freeze"/>
    </svg>"##;
    let cvb_end = sample_svg_at(cross_vb_svg, 2.0, None);
    assert!(
        cvb_end.contains("x=\"60\""),
        "cross-svg href from+by % must use target svg viewBox 100 -> x=60: {cvb_end}"
    );

    let small_arc_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="200" viewBox="0 0 .02 .02">
        <style>@keyframes mv { from { transform: translateY(0%) } to { transform: translateY(100%) } } path { transform-box: fill-box; animation: mv 1s linear forwards; }</style>
        <path d="M.005 .01 A.005 .005 0 0 1 .015 .01 Z"/>
    </svg>"##;
    let sa_end = sample_svg_at(small_arc_svg, 1.0, None);
    assert!(
        sa_end.contains("translate(0 0.005)"),
        "small-viewBox arc fill-box height must be 0.005: {sa_end}"
    );

    let poly_miter_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="200" viewBox="0 0 200 200">
        <style>@keyframes mv { from { transform: translateY(0%) } to { transform: translateY(100%) } } polygon { transform-box: stroke-box; animation: mv 1s linear forwards; }</style>
        <polygon points="50,30 30,70 70,70" stroke="black" stroke-width="10" stroke-linejoin="miter" stroke-miterlimit="4"/>
    </svg>"##;
    let pm_end = sample_svg_at(poly_miter_svg, 1.0, None);
    assert!(
        pm_end.contains("translate(0 56.18"),
        "polygon stroke-box must include top miter tip (~56.18): {pm_end}"
    );

    let mut deep_chain =
        String::from(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><circle r="5">"#);
    for i in (1..=65).rev() {
        deep_chain.push_str(&format!(
            r#"<set id="a{i}" attributeName="opacity" to="0" begin="a{}.end" dur="100ms"/>"#,
            i - 1
        ));
    }
    deep_chain
        .push_str(r#"<set id="a0" attributeName="opacity" to="0" begin="0s" dur="100ms"/></circle></svg>"#);
    let dc_655 = sample_svg_at(&deep_chain, 6.55, None);
    assert!(
        dc_655.contains("opacity=\"0\""),
        "66-step reverse-order SMIL sync chain must resolve a65 at 6.55s: {dc_655}"
    );

    // 11. Post-fix regressions: 40-deep var() resolves completely; discrete animateMotion hits intermediate vertices; 64 shapes sharing 64-shape mask all render.
    let deep40_var = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="{}currentColor{}"/></svg>"#,
        "var(--a, ".repeat(40),
        ")".repeat(40)
    );
    assert!(
        supports_color_adaptive(&deep40_var),
        "40-deep var() fallback must resolve completely to currentColor"
    );

    let disc_multi_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 20">
        <circle r="5"><animateMotion path="M0 0 L50 0 L100 0" dur="3s" calcMode="discrete" fill="freeze"/></circle>
    </svg>"##;
    let dmm_mid = sample_svg_at(disc_multi_svg, 1.5, None);
    assert!(
        dmm_mid.contains("translate(50 0)"),
        "discrete animateMotion M0 0 L50 0 L100 0 must hit (50, 0) at 1.5s: {dmm_mid}"
    );

    let mut shared_mask_nodes = Vec::with_capacity(128);
    for i in 0..64 {
        shared_mask_nodes.push(IrNode::Shape(IrShape {
            geom: IrGeom::Rect {
                x: i as f32,
                y: 0.0,
                w: 1.0,
                h: 4.0,
                rx: 0.0,
                ry: 0.0,
            },
            fill: IrPaint::Solid(IrColor::rgba(255, 0, 0, 255)),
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
            opacity: 1.0,
            transform: IDENTITY_TRANSFORM,
            visible: true,
            clip_id: None,
            mask_id: Some(0),
        }));
    }
    for i in 0..64 {
        shared_mask_nodes.push(IrNode::Shape(IrShape {
            geom: IrGeom::Rect {
                x: i as f32,
                y: 0.0,
                w: 1.0,
                h: 4.0,
                rx: 0.0,
                ry: 0.0,
            },
            fill: IrPaint::Solid(IrColor::rgba(255, 255, 255, 255)),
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
            opacity: 1.0,
            transform: IDENTITY_TRANSFORM,
            visible: true,
            clip_id: None,
            mask_id: None,
        }));
    }
    let shared_mask_asset = CompiledAsset {
        flags: AssetFlags::default(),
        view_box: [0.0, 0.0, 64.0, 4.0],
        width: Some(64.0),
        height: Some(4.0),
        anim: None,
        payload: IrPayload::Vector(IrScene {
            gradients: Vec::new(),
            clip_paths: Vec::new(),
            nodes: shared_mask_nodes,
            masks: vec![IrMask {
                alpha_mask: true,
                inverted: false,
                mask_units_user_space: true,
                content_units_user_space: true,
                bounds: None,
                children: 64..128,
            }],
            root_children: 0..64,
            static_pose_time_ms: None,
            static_overrides: Vec::new(),
            tracks: Vec::new(),
        }),
    };
    let sm_px = rasterize_rgba(&shared_mask_asset, 64, 4, RenderOptions::default()).unwrap();
    assert_eq!(
        &sm_px[(2 * 64 + 63) * 4..(2 * 64 + 63) * 4 + 4],
        &[255, 0, 0, 255],
        "64th shape sharing 64-shape mask must not be dropped by visit budget"
    );
}

#[test]
fn round24_full_review_p1_p2_regressions() {
    // 1. solve_cubic_bezier exact midpoint at flat inflection (1, 0, 0, 1) & tiny span evaluate_ratio_f64.
    assert_eq!(
        vecanim_ir::solve_cubic_bezier(0.5, 1.0, 0.0, 0.0, 1.0),
        0.5,
        "midpoint of flat-inflection bezier must be exact 0.5"
    );
    assert!(
        (vecanim_ir::IrSegEasing::Linear.evaluate_ratio_f64(5e-8, 1e-7) - 0.5).abs() < 1e-6,
        "evaluate_ratio_f64 must evaluate positive sub-1e-7 spans accurately"
    );

    // 2. replace_current_color_fast must preserve XML text node content while replacing attrs & <style>.
    let text_svg = r##"<svg xmlns="http://www.w3.org/2000/svg"><style>path{stroke:currentColor}</style><text fill="currentColor">currentColor</text></svg>"##;
    let replaced = vecanim::replace_current_color_fast(text_svg, Rgb::new(0x12, 0x34, 0x56));
    assert!(
        replaced.contains(r##"stroke:#123456"##)
            && replaced.contains(r##"fill="#123456""##)
            && replaced.contains(">currentColor</text>"),
        "replace_current_color_fast must preserve text content: {replaced}"
    );

    // 3. Deeply nested @media and <g> must not stack overflow.
    let deep_media = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><style>{}rect{{fill:red}}{}</style><rect width="10" height="10"/></svg>"##,
        "@media all{".repeat(500),
        "}".repeat(500)
    );
    let _ = compile_svg(&deep_media, CompileOptions::default()).unwrap();
    let _ = vecanim_compiler::svg_anim::sample_svg_at(&deep_media, 0.0, None);

    let deep_groups = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">{}<rect width="10" height="10"/>{}</svg>"##,
        "<g>".repeat(500),
        "</g>".repeat(500)
    );
    let _ = vecanim_compiler::svg_anim::sample_svg_at(&deep_groups, 0.0, None);

    // 4. CSS `initial` resets inherited properties in svg_lower (visibility, fill-rule, stroke-linecap, clip-rule, paint-order, fill-opacity).
    let init_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 60 20">
        <defs><clipPath id="cp" clip-rule="evenodd"><path d="M0 0 H20 V20 H0 Z M4 4 H16 V16 H4 Z" style="clip-rule:initial"/></clipPath></defs>
        <g visibility="hidden" fill-opacity="0" fill-rule="evenodd" stroke-linecap="round" paint-order="stroke fill">
            <path d="M0 0 H20 V20 H0 Z M4 4 H16 V16 H4 Z" fill="#00ff00" style="visibility:initial;fill-opacity:initial;fill-rule:initial" clip-path="url(#cp)"/>
            <rect x="25" y="4" width="12" height="12" fill="#0000ff" stroke="#ff0000" stroke-width="6" style="visibility:initial;fill-opacity:initial;paint-order:initial"/>
        </g>
    </svg>"##;
    let init_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(init_svg, CompileOptions::default()).unwrap()).unwrap();
    let init_px = rasterize_rgba(&init_asset, 60, 20, RenderOptions::default()).unwrap();
    // Center of first path (10,10): both fill-rule:initial & clip-rule:initial => nonzero => opaque green.
    assert_eq!(&init_px[(10 * 60 + 10) * 4..(10 * 60 + 10) * 4 + 4], &[0, 255, 0, 255]);
    // Border of second rect (25,10): paint-order:initial => fill then stroke => red stroke on top.
    assert_eq!(&init_px[(10 * 60 + 25) * 4..(10 * 60 + 25) * 4 + 4], &[255, 0, 0, 255]);

    // 5. `<style>rect{fill:&#35;000}</style>` entity-encoded color rewrites cleanly to currentColor; `ensure_view_box` decodes entities.
    let ent_style_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="&#50;4" height="&#50;4"><style>rect{fill:&#35;000}</style><rect width="24" height="24"/></svg>"##;
    let vb_ensured = vecanim_compiler::svg::ensure_view_box(ent_style_svg);
    assert!(
        vb_ensured.contains(r##"viewBox="0 0 24 24""##),
        "ensure_view_box must decode numeric entities: {vb_ensured}"
    );
    let ent_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(ent_style_svg, CompileOptions::default()).unwrap())
            .unwrap();
    let ent_px = rasterize_rgba(
        &ent_asset,
        24,
        24,
        RenderOptions {
            color: Some(Rgb::new(0x10, 0x80, 0xf0)),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(&ent_px[(12 * 24 + 12) * 4..(12 * 24 + 12) * 4 + 4], &[0x10, 0x80, 0xf0, 255]);

    // 6. CSS `calc(10px+ 5px)` rejected; `@keyframes initial` rejected while `@keyframes "initial"` accepted.
    let bad_calc_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 20"><rect style="x:calc(10px+ 5px)" width="10" height="20" fill="red"/></svg>"##;
    let bad_calc_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(bad_calc_svg, CompileOptions::default()).unwrap())
            .unwrap();
    let bc_px = rasterize_rgba(&bad_calc_asset, 40, 20, RenderOptions::default()).unwrap();
    assert_eq!(
        bc_px[(10 * 40 + 5) * 4],
        255,
        "invalid calc(10px+ 5px) must be ignored leaving x=0"
    );

    let kw_kf_bad = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><style>@keyframes initial{from{opacity:0}to{opacity:0}}rect{animation:initial 1s linear forwards}</style><rect width="20" height="20" fill="red"/></svg>"##;
    assert!(
        vecanim_compiler::svg_anim::inspect_svg_animation(kw_kf_bad).is_none(),
        "unquoted @keyframes initial must be rejected"
    );
    let kw_kf_quoted = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><style>@keyframes "initial"{from{opacity:0}to{opacity:1}}rect{animation:"initial" 1s linear forwards}</style><rect width="20" height="20" fill="red"/></svg>"##;
    assert!(
        vecanim_compiler::svg_anim::inspect_svg_animation(kw_kf_quoted).is_some(),
        "quoted @keyframes \"initial\" must be accepted"
    );

    // 7. CSS `visibility` missing implicit `to`, `visibility` with `steps(2,end)`, and `display: none -> inline`.
    let vis_impl_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><style>@keyframes s{from{visibility:hidden}}rect{animation:s 1s linear forwards}</style><rect width="20" height="20" fill="red"/></svg>"##;
    let vis_impl_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(vis_impl_svg, CompileOptions::default()).unwrap())
            .unwrap();
    let vi_mid = rasterize_rgba(
        &vis_impl_asset,
        20,
        20,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        vi_mid[(10 * 20 + 10) * 4 + 3],
        255,
        "visibility missing implicit to must be visible at 500ms"
    );

    let vis_steps_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><style>@keyframes s{from{visibility:hidden}to{visibility:visible}}rect{animation:s 1s steps(2,end) forwards}</style><rect width="20" height="20" fill="red"/></svg>"##;
    let vis_steps_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(vis_steps_svg, CompileOptions::default()).unwrap())
            .unwrap();
    let vs_250 = rasterize_rgba(
        &vis_steps_asset,
        20,
        20,
        RenderOptions {
            time_ms: Some(250),
            ..Default::default()
        },
    )
    .unwrap();
    let vs_750 = rasterize_rgba(
        &vis_steps_asset,
        20,
        20,
        RenderOptions {
            time_ms: Some(750),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        vs_250[(10 * 20 + 10) * 4 + 3],
        0,
        "visibility steps(2,end) must be hidden at 250ms"
    );
    assert_eq!(
        vs_750[(10 * 20 + 10) * 4 + 3],
        255,
        "visibility steps(2,end) must be visible at 750ms"
    );

    let disp_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><style>@keyframes s{from{display:none}to{display:inline}}rect{animation:s 1s linear forwards}</style><rect width="20" height="20" fill="red"/></svg>"##;
    let disp_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(disp_svg, CompileOptions::default()).unwrap()).unwrap();
    let d_mid = rasterize_rgba(
        &disp_asset,
        20,
        20,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        d_mid[(10 * 20 + 10) * 4 + 3],
        255,
        "display none->inline must be visible at 500ms"
    );

    // 8. CSS `matrix()` 180deg decomposition interpolation + mismatched transform list length padding.
    let mat_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="-50 -50 100 100"><style>@keyframes turn{from{transform:matrix(1,0,0,1,0,0)}to{transform:matrix(-1,0,0,-1,0,0)}}rect{animation:turn 1s linear forwards}</style><rect x="10" y="5" width="20" height="10" fill="red"/></svg>"##;
    let mat_mid_svg = vecanim_compiler::svg_anim::sample_svg_at(mat_svg, 0.5, None);
    let mat_mid_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(&mat_mid_svg, CompileOptions::default()).unwrap())
            .unwrap();
    let mat_px = rasterize_rgba(&mat_mid_asset, 100, 100, RenderOptions::default()).unwrap();
    let lit_mat_pixels = mat_px.as_chunks::<4>().0.iter().filter(|p| p[3] > 128).count();
    assert!(
        lit_mat_pixels >= 150,
        "matrix() 180deg midframe must preserve area (~200px), got {lit_mat_pixels}"
    );

    let diff_tf_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><style>@keyframes mv{from{transform:translateX(0px)}to{transform:translateX(40px) scale(2)}}rect{animation:mv 1s linear forwards}</style><rect width="10" height="10" fill="red"/></svg>"##;
    let diff_q = vecanim_compiler::svg_anim::sample_svg_at(diff_tf_svg, 0.25, None);
    assert!(
        diff_q.contains("translate(10 0)") && diff_q.contains("scale(1.25)"),
        "mismatched transform lists must pad shorter list with identity: {diff_q}"
    );

    // 9. CSS animation shorthand: reject duplicate string names & treat `none` as fill-mode before `forwards` name.
    let dup_str_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><style>@keyframes fade{from{opacity:1}to{opacity:0}}rect{animation:1s linear "fade" "extra"}</style><rect width="20" height="20"/></svg>"##;
    assert!(
        vecanim_compiler::svg_anim::inspect_svg_animation(dup_str_svg).is_none(),
        "duplicate string animation names in shorthand must invalidate declaration"
    );
    let none_fwd_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><style>@keyframes forwards{from{opacity:1}to{opacity:0}}rect{animation:1s linear none forwards}</style><rect width="20" height="20"/></svg>"##;
    let nf_mid = vecanim_compiler::svg_anim::sample_svg_at(none_fwd_svg, 0.5, None);
    assert!(
        nf_mid.contains("opacity:0.5") || nf_mid.contains("opacity=\"0.5\""),
        "`none forwards` shorthand must parse `forwards` as animation-name: {nf_mid}"
    );

    // 10. SMIL regressions: animateMotion from/to, spline, discrete parent bbox, closed path stroke-box miter,
    // accumulate="sum", color from+by, translate from+by arity, discrete to-only keyTimes, animateColor, discard, dual-cycle syncbase.
    let motion_ft = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><circle r="5"><animateMotion from="10,10" to="90,10" dur="2s"/></circle></svg>"##;
    assert!(vecanim_compiler::svg_anim::inspect_svg_animation(motion_ft).is_some());
    let motion_ft_mid = vecanim_compiler::svg_anim::sample_svg_at(motion_ft, 1.0, None);
    assert!(
        motion_ft_mid.contains("translate(50 10)"),
        "animateMotion from/to midpoint: {motion_ft_mid}"
    );

    let motion_sp = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 20"><circle r="2"><animateMotion path="M0 10 L100 10" dur="2s" calcMode="spline" keyTimes="0;1" keySplines="0.333333 0 0.666667 0"/></circle></svg>"##;
    let motion_sp_mid = vecanim_compiler::svg_anim::sample_svg_at(motion_sp, 1.0, None);
    assert!(
        motion_sp_mid.contains("translate(12.5"),
        "animateMotion spline midpoint (~12.5): {motion_sp_mid}"
    );

    let motion_disc_bbox = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 300 100"><style>@keyframes turn{from{transform:rotate(180deg)}to{transform:rotate(180deg)}}g{transform-box:fill-box;transform-origin:center;animation:turn 1s linear forwards}</style><g><rect width="20" height="20"><animateMotion path="M0 0 L100 0" calcMode="discrete" dur="1s"/></rect></g></svg>"##;
    let mdb_q = vecanim_compiler::svg_anim::sample_svg_at(motion_disc_bbox, 0.25, None);
    assert!(
        mdb_q.contains("translate(10 10)") && !mdb_q.contains("translate(35 10)"),
        "discrete animateMotion parent bbox origin must stay at (10,10): {mdb_q}"
    );

    let closed_miter = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 400 200"><style>@keyframes mv{from{transform:translateX(100%)}to{transform:translateX(100%)}}path{transform-box:stroke-box;animation:mv 1s linear forwards}</style><path d="M50 50 L150 100 L50 150 Z" fill="none" stroke="black" stroke-width="20" stroke-linejoin="miter" stroke-miterlimit="4"/></svg>"##;
    let cm_mid = vecanim_compiler::svg_anim::sample_svg_at(closed_miter, 0.5, None);
    assert!(
        cm_mid.contains("132.36"),
        "closed straight path stroke-box must include miter spike (~132.36): {cm_mid}"
    );

    let acc_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 10"><rect width="2" height="2"><animate attributeName="x" from="0" to="10" dur="1s" repeatCount="3" accumulate="sum"/></rect></svg>"##;
    let acc_mid = vecanim_compiler::svg_anim::sample_svg_at(acc_svg, 1.5, None);
    assert!(
        acc_mid.contains(r##"x="15""##),
        "accumulate=sum at t=1.5s must yield x=15: {acc_mid}"
    );

    let col_by_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10"><animate attributeName="fill" from="#400000" by="#004000" dur="1s" fill="freeze"/></rect></svg>"##;
    let col_by_end = vecanim_compiler::svg_anim::sample_svg_at(col_by_svg, 2.0, None);
    assert!(
        col_by_end.contains("#404000"),
        "color from+by must sum RGB components to #404000: {col_by_end}"
    );

    let tr_by_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect width="5" height="5"><animateTransform attributeName="transform" type="translate" from="20" by="10 30" dur="1s" fill="freeze"/></rect></svg>"##;
    let tr_by_end = vecanim_compiler::svg_anim::sample_svg_at(tr_by_svg, 2.0, None);
    assert!(
        tr_by_end.contains("translate(30 30)"),
        "translate from+by mismatched arity must freeze at (30,30): {tr_by_end}"
    );

    let to_disc_kt = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 10"><rect x="0" width="5" height="5"><animate attributeName="x" to="80" dur="1s" calcMode="discrete" keyTimes="0;0.8"/></rect></svg>"##;
    let tdk_06 = vecanim_compiler::svg_anim::sample_svg_at(to_disc_kt, 0.6, None);
    let tdk_09 = vecanim_compiler::svg_anim::sample_svg_at(to_disc_kt, 0.9, None);
    assert!(
        tdk_06.contains(r##"x="0""##),
        "discrete to-only keyTimes=0;0.8 at 0.6s must stay 0: {tdk_06}"
    );
    assert!(
        tdk_09.contains(r##"x="80""##),
        "discrete to-only keyTimes=0;0.8 at 0.9s must jump to 80: {tdk_09}"
    );

    let anim_col_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="red"><animateColor attributeName="fill" from="red" to="blue" dur="1s" fill="freeze"/></rect></svg>"##;
    let anim_col_end = vecanim_compiler::svg_anim::sample_svg_at(anim_col_svg, 2.0, None);
    assert!(
        anim_col_end.contains("blue") || anim_col_end.contains("#0000ff"),
        "animateColor must freeze at blue: {anim_col_end}"
    );

    let discard_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="red"><discard begin="1s"/></rect></svg>"##;
    assert!(vecanim_compiler::svg_anim::inspect_svg_animation(discard_svg).is_some());
    let disc_before = vecanim_compiler::svg_anim::sample_svg_at(discard_svg, 0.5, None);
    let disc_after = vecanim_compiler::svg_anim::sample_svg_at(discard_svg, 2.0, None);
    assert!(
        disc_before.contains("<rect"),
        "element must remain before discard begin: {disc_before}"
    );
    assert!(
        !disc_after.contains("<rect"),
        "element must be removed after discard begin: {disc_after}"
    );

    let dual_cyc = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="black"><set id="a" attributeName="opacity" to="1" begin="0s;a.end" dur="1s"/><set id="b" attributeName="stroke-width" to="1" begin="0s;b.end" dur="2s"/><set attributeName="fill" to="red" begin="a.begin;b.begin" dur="0.25s"/></rect></svg>"##;
    let dc_1125 = vecanim_compiler::svg_anim::sample_svg_at(dual_cyc, 1.125, None);
    assert!(
        dc_1125.contains(r##"fill="red""##),
        "dual-cycle syncbase must fire on shorter 1s period at 1.125s: {dc_1125}"
    );
}

#[test]
fn round25_full_review_p1_p2_regressions() {
    // 1. IR lerp_f32 extreme finite range & Easing::invert extreme overshoot cubic-bezier.
    let mid_val = vecanim_ir::lerp_f32(-f32::MAX, f32::MAX, 0.5);
    assert!(
        mid_val.is_finite() && mid_val.abs() < 1e30,
        "lerp_f32(-MAX, MAX, 0.5) must stay finite (~0), got {mid_val}"
    );
    let overshoot_inv = vecanim_ir::Easing::CubicBezier(0.0, 1e9, 0.0, 1e9).invert(0.5);
    assert!(
        overshoot_inv.is_finite() && (0.0..=1.0).contains(&overshoot_inv),
        "overshoot invert must be finite in [0,1], got {overshoot_inv}"
    );

    // 2. Paint: scale(1e-13) linear gradient with x2=1e14 + near-boundary radial focal point.
    let tiny_scale_grad = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20">
        <defs>
            <linearGradient id="g" gradientUnits="userSpaceOnUse" x1="0" y1="0" x2="1e14" y2="0">
                <stop offset="0" stop-color="red"/>
                <stop offset="1" stop-color="blue"/>
            </linearGradient>
        </defs>
        <g transform="scale(1e-13 1)"><rect width="2e14" height="20" fill="url(#g)"/></g>
    </svg>"##;
    let tsg_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(tiny_scale_grad, CompileOptions::default()).unwrap())
            .unwrap();
    let tsg_px = rasterize_rgba(&tsg_asset, 20, 20, RenderOptions::default()).unwrap();
    assert!(tsg_px[(10 * 20 + 1) * 4] > 180, "scaled linear gradient left side must be red");
    assert!(
        tsg_px[(10 * 20 + 18) * 4 + 2] > 180,
        "scaled linear gradient right side must be blue"
    );

    let near_rad = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20">
        <defs>
            <radialGradient id="rg" gradientUnits="userSpaceOnUse" cx="10" cy="10" r="10" fx="19.9975" fy="10">
                <stop offset="0" stop-color="red"/>
                <stop offset="1" stop-color="blue"/>
            </radialGradient>
        </defs>
        <rect width="20" height="20" fill="url(#rg)"/>
    </svg>"##;
    let nr_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(near_rad, CompileOptions::default()).unwrap()).unwrap();
    let nr_px = rasterize_rgba(&nr_asset, 20, 20, RenderOptions::default()).unwrap();
    assert!(
        nr_px[(10 * 20 + 19) * 4] > 100,
        "near-boundary radial focal must preserve red near right edge"
    );

    // 3. Rasterizer extreme diagonal clipping & stroke large dashoffset (2^60).
    let extreme_diag = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20">
        <path d="M-1e9 -1e9 L1e9 1e9 L1e9 1e9 M-1e9 -1e9 L1e9 1e9 L-1e9 1e9 Z" fill="red"/>
    </svg>"##;
    let ed_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(extreme_diag, CompileOptions::default()).unwrap())
            .unwrap();
    let ed_px = rasterize_rgba(&ed_asset, 20, 20, RenderOptions::default()).unwrap();
    assert_eq!(
        ed_px[(15 * 20 + 5) * 4],
        255,
        "lower-left triangle of extreme diagonal must be filled"
    );
    assert_eq!(
        ed_px[(5 * 20 + 15) * 4 + 3],
        0,
        "upper-right outside extreme diagonal must remain empty"
    );

    let huge_dash = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 20">
        <line x1="0" y1="10" x2="40" y2="10" stroke="red" stroke-width="6" stroke-dasharray="10 10" stroke-dashoffset="1152921504606846976"/>
    </svg>"##;
    let hd_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(huge_dash, CompileOptions::default()).unwrap()).unwrap();
    let hd_px = rasterize_rgba(&hd_asset, 40, 20, RenderOptions::default()).unwrap();
    let lit_cols = (0..40).filter(|&x| hd_px[(10 * 40 + x) * 4 + 3] > 200).count();
    assert!(
        (16..=24).contains(&lit_cols),
        "2^60 dashoffset must still draw alternating 10/10 dashes (~20px), got {lit_cols}"
    );

    // 4. CSS: deep nesting preserves tail, empty quoted `@keyframes ""`, SMIL huge hours saturation.
    let deep_css_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><style>@keyframes f{{from{{opacity:0}}to{{opacity:1}}}}rect{{animation:f 1s linear forwards}}{}rect{{fill:red !important}}{}</style><rect width="20" height="20"/></svg>"##,
        "@media all{".repeat(65),
        "}".repeat(65)
    );
    let deep_sampled = vecanim_compiler::svg_anim::sample_svg_at(&deep_css_svg, 0.5, None);
    assert!(
        deep_sampled.contains("fill:red"),
        "deep CSS nesting must preserve rules instead of dropping block body: {deep_sampled}"
    );
    let empty_kf = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><style>@keyframes ""{from{opacity:0}to{opacity:1}}rect{animation:"" 1s linear forwards}</style><rect width="20" height="20" fill="red"/></svg>"##;
    assert!(
        vecanim_compiler::svg_anim::inspect_svg_animation(empty_kf).is_some(),
        "empty quoted @keyframes \"\" must be accepted"
    );
    let huge_hours_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect width="20" height="20" fill="red"><set attributeName="fill" to="blue" begin="0s" dur="{}:00:00"/></rect></svg>"##,
        "9".repeat(50)
    );
    let hh_sampled = vecanim_compiler::svg_anim::sample_svg_at(&huge_hours_svg, 1.0, None);
    assert!(
        hh_sampled.contains("blue") || hh_sampled.contains("#0000ff"),
        "valid SMIL DIGIT+ hours overflowing u128 must saturate to finite max ticks: {hh_sampled}"
    );

    // 5. svg_lower: multi-byte UTF-8 CSS value no-panic, negative stroke-width ignored, font-size em/ex,
    // objectBoundingBox clipPath % units, xml-entity var() fallback, case-sensitive width/height, escaped url().
    let utf8_css_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect width="20" height="20" fill="red" style="width:中文"/></svg>"##;
    let utf8_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(utf8_css_svg, CompileOptions::default()).unwrap())
            .unwrap();
    let utf8_px = rasterize_rgba(&utf8_asset, 20, 20, RenderOptions::default()).unwrap();
    assert_eq!(
        utf8_px[(10 * 20 + 10) * 4],
        255,
        "multi-byte UTF-8 CSS length must not panic and must fall back to attr"
    );

    let neg_sw_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><line x1="0" y1="10" x2="20" y2="10" stroke="red" stroke-width="8" style="stroke-width:-1"/></svg>"##;
    let nsw_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(neg_sw_svg, CompileOptions::default()).unwrap()).unwrap();
    let nsw_px = rasterize_rgba(&nsw_asset, 20, 20, RenderOptions::default()).unwrap();
    assert_eq!(
        nsw_px[(10 * 20 + 10) * 4],
        255,
        "negative style stroke-width must be ignored preserving stroke-width=8"
    );

    let em_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 20">
        <g font-size="32px"><rect width="1em" height="10" fill="red"/></g>
        <rect x="0" y="10" width="1em" height="10" fill="blue"/>
    </svg>"##;
    let em_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(em_svg, CompileOptions::default()).unwrap()).unwrap();
    let em_px = rasterize_rgba(&em_asset, 64, 20, RenderOptions::default()).unwrap();
    assert_eq!(em_px[(5 * 64 + 28) * 4], 255, "1em under font-size:32px must span 32px");
    assert_eq!(
        em_px[(15 * 64 + 28) * 4 + 3],
        0,
        "sibling after font-size:32px group must restore default 16px font-size"
    );

    let obb_clip_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
        <defs><clipPath id="c" clipPathUnits="objectBoundingBox"><rect x="0" y="0" width="50%" height="100%"/></clipPath></defs>
        <rect width="100" height="100" fill="red" clip-path="url(#c)"/>
    </svg>"##;
    let obb_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(obb_clip_svg, CompileOptions::default()).unwrap())
            .unwrap();
    let obb_px = rasterize_rgba(&obb_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        obb_px[(50 * 100 + 25) * 4],
        255,
        "left half of objectBoundingBox 50% clipPath must be visible"
    );
    assert_eq!(
        obb_px[(50 * 100 + 75) * 4 + 3],
        0,
        "right half of objectBoundingBox 50% clipPath must be clipped"
    );

    let ent_var_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><style>rect{fill:&#32;var(--x,red)}</style><rect width="20" height="20"/></svg>"##;
    let ev_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(ent_var_svg, CompileOptions::default()).unwrap())
            .unwrap();
    let ev_px = rasterize_rgba(&ev_asset, 20, 20, RenderOptions::default()).unwrap();
    assert_eq!(
        ev_px[(10 * 20 + 10) * 4],
        255,
        "XML-entity-prefixed var(--x,red) must resolve fallback red"
    );

    let case_wh = r##"<svg xmlns="http://www.w3.org/2000/svg" WIDTH="100" width="10" height="10"><rect width="10" height="10" fill="red"/></svg>"##;
    let cwh_vb = vecanim_compiler::svg::ensure_view_box(case_wh);
    assert!(
        cwh_vb.contains(r##"viewBox="0 0 10 10""##),
        "ensure_view_box must ignore uppercase WIDTH: {cwh_vb}"
    );

    let esc_url_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect width="20" height="20" fill="url(#a\() currentColor"/></svg>"##;
    assert!(
        vecanim_compiler::svg::supports_color_adaptive(esc_url_svg),
        "escaped parenthesis inside url(#a\\() must not truncate fallback currentColor"
    );

    // 6. CSS visibility step-start & high-count steps(3000, end), plus CSS transform shared-prefix interpolation.
    let step_start_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><style>@keyframes s{from{visibility:visible}to{visibility:hidden}}rect{animation:s 1s step-start forwards}</style><rect width="20" height="20" fill="red"/></svg>"##;
    let ss_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(step_start_svg, CompileOptions::default()).unwrap())
            .unwrap();
    let ss_t0 = rasterize_rgba(
        &ss_asset,
        20,
        20,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        ss_t0[(10 * 20 + 10) * 4 + 3],
        0,
        "visibility visible->hidden with step-start must hide immediately at t=0"
    );

    let hi_steps_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><style>@keyframes s{from{visibility:hidden}to{visibility:visible}}rect{animation:s 1s steps(3000,end) forwards}</style><rect width="20" height="20" fill="red"/></svg>"##;
    let hs_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(hi_steps_svg, CompileOptions::default()).unwrap())
            .unwrap();
    let hs_t0 = rasterize_rgba(
        &hs_asset,
        20,
        20,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let hs_t100 = rasterize_rgba(
        &hs_asset,
        20,
        20,
        RenderOptions {
            time_ms: Some(100),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        hs_t0[(10 * 20 + 10) * 4 + 3],
        0,
        "steps(3000,end) hidden->visible must stay hidden at t=0"
    );
    assert_eq!(
        hs_t100[(10 * 20 + 10) * 4 + 3],
        255,
        "steps(3000,end) hidden->visible must become visible after step 1"
    );

    let prefix_tf_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><style>@keyframes spin{from{transform:rotate(0deg) translateX(0px)}to{transform:rotate(360deg) scale(1)}}rect{animation:spin 1s linear forwards}</style><rect width="10" height="10" fill="red"/></svg>"##;
    let ptf_mid = vecanim_compiler::svg_anim::sample_svg_at(prefix_tf_svg, 0.5, None);
    assert!(
        ptf_mid.contains("rotate(180)"),
        "shared transform prefix rotate(0)->rotate(360) must interpolate to rotate(180) at t=0.5: {ptf_mid}"
    );

    // 7. SMIL animateMotion: keyPoints, paced ignores keyTimes, accumulate="sum", tiny-chord arc,
    // 1e2.5 tokenization, discrete quadratic tangent, 2-vertex polygon pathLength.
    let kp_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 20"><circle r="2"><animateMotion path="M0 10 L100 10" keyPoints="1;0" keyTimes="0;1" calcMode="linear" dur="1s"/></circle></svg>"##;
    let kp_q = vecanim_compiler::svg_anim::sample_svg_at(kp_svg, 0.25, None);
    assert!(
        kp_q.contains("translate(75 10)"),
        "keyPoints=1;0 at t=0.25 must be at x=75: {kp_q}"
    );

    let paced_kt_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 20"><circle r="2"><animateMotion path="M0 10 L100 10" calcMode="paced" keyTimes="0;0.9" dur="1s"/></circle></svg>"##;
    let pkt_mid = vecanim_compiler::svg_anim::sample_svg_at(paced_kt_svg, 0.5, None);
    assert!(
        pkt_mid.contains("translate(50 10)"),
        "calcMode=paced must ignore keyTimes and reach x=50 at t=0.5: {pkt_mid}"
    );

    let mot_acc_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 300 20"><circle r="2"><animateMotion path="M0 10 L100 10" dur="1s" repeatCount="3" accumulate="sum"/></circle></svg>"##;
    let ma_15 = vecanim_compiler::svg_anim::sample_svg_at(mot_acc_svg, 1.5, None);
    assert!(
        ma_15.contains("translate(150 20)"),
        "animateMotion accumulate=sum at t=1.5s must add end point (100,10): {ma_15}"
    );

    let tiny_arc_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="-250 -250 500 500"><circle r="2"><animateMotion path="M0 0 A100 100 0 1 1 0.000001 0" dur="1s"/></circle></svg>"##;
    let ta_mid = vecanim_compiler::svg_anim::sample_svg_at(tiny_arc_svg, 0.5, None);
    assert!(
        !ta_mid.contains("translate(0 0)"),
        "near-closed large arc must not be dropped as zero-length: {ta_mid}"
    );

    let sci_dot_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 20"><circle r="2"><animateMotion path="M0 0 L1e2.5" dur="1s" fill="freeze"/></circle></svg>"##;
    let sd_end = vecanim_compiler::svg_anim::sample_svg_at(sci_dot_svg, 1.0, None);
    assert!(
        sd_end.contains("translate(100 0.5)"),
        "L1e2.5 must parse as x=100, y=0.5: {sd_end}"
    );

    let quad_disc_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect width="4" height="4"><animateMotion path="M0 0 Q0 100 100 100" rotate="auto" calcMode="discrete" dur="1s"/></rect></svg>"##;
    let qd_t0 = vecanim_compiler::svg_anim::sample_svg_at(quad_disc_svg, 0.1, None);
    assert!(
        qd_t0.contains("rotate(90)"),
        "discrete quadratic start tangent must be 90deg (not 45deg chord): {qd_t0}"
    );

    let poly2_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><polygon points="0,10 10,10" pathLength="100" fill="none" stroke="red" stroke-width="6" stroke-dasharray="50 50"/></svg>"##;
    let p2_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(poly2_svg, CompileOptions::default()).unwrap()).unwrap();
    let p2_px = rasterize_rgba(&p2_asset, 20, 20, RenderOptions::default()).unwrap();
    assert_eq!(
        p2_px[(10 * 20 + 7) * 4],
        255,
        "2-vertex polygon perimeter must include closing edge (20/100=0.2 -> dash 10 covering x=7)"
    );
}

#[test]
fn round26_full_review_p1_p2_regressions() {
    // 1. IR: CubicBezier evaluate_ms f64 precision & FloatList overshoot parity between alloc & stream.
    let cb = vecanim_ir::IrSegEasing::CubicBezier([1.0, 0.0, 0.0, 1.0]);
    let cb_t = cb.evaluate_ms(16_777_217, 33_554_432);
    let cb_x = vecanim_ir::lerp_f32(-4096.0, 4096.0, cb_t);
    assert!(cb_x > 15.0, "evaluate_ms must keep f64 precision (~24), got {cb_x}");

    // 2. Tiny-scale quad extrema + tiny-length linear gradient + huge K=2^60 raster clip + tiny all-zero dash + high miterlimit.
    let tiny_quad_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128">
        <g opacity="0.5"><path transform="scale(1 281474976710656)" d="M0 0 Q64 4.547473508864641e-13 128 0 Z" fill="red"/></g>
    </svg>"##;
    let tq_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(tiny_quad_svg, CompileOptions::default()).unwrap())
            .unwrap();
    let tq_px = rasterize_rgba(&tq_asset, 128, 128, RenderOptions::default()).unwrap();
    assert!(
        tq_px[(32 * 128 + 64) * 4 + 3] > 100,
        "scaled tiny quad extrema must not clip offscreen group"
    );

    let short_grad_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16">
        <defs><linearGradient id="g" gradientUnits="userSpaceOnUse" x1="0" y1="0" x2="1e-13" y2="0">
            <stop offset="0" stop-color="red"/><stop offset="1" stop-color="blue"/>
        </linearGradient></defs>
        <rect width="16" height="16" fill="url(#g)"/>
    </svg>"##;
    let sg_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(short_grad_svg, CompileOptions::default()).unwrap())
            .unwrap();
    let sg_px = rasterize_rgba(&sg_asset, 16, 16, RenderOptions::default()).unwrap();
    assert_eq!(
        sg_px[(8 * 16 + 8) * 4 + 2],
        255,
        "short 1e-13 linear gradient must render blue past x2"
    );

    let zero_tiny_dash = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 16">
        <path d="M0 8 H32" fill="none" stroke="black" stroke-width="4" stroke-linecap="butt" stroke-dasharray="0 5e-10"/>
    </svg>"##;
    let ztd_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(zero_tiny_dash, CompileOptions::default()).unwrap())
            .unwrap();
    let ztd_px = rasterize_rgba(&ztd_asset, 32, 16, RenderOptions::default()).unwrap();
    assert_eq!(
        ztd_px[(8 * 32 + 16) * 4 + 3],
        0,
        "all-zero tiny dasharray with butt cap must remain invisible"
    );

    let hi_miter_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 16">
        <path d="M2 8 H18 L2 8.015625" fill="none" stroke="red" stroke-width="4" stroke-linejoin="miter" stroke-miterlimit="3000"/>
    </svg>"##;
    let hm_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(hi_miter_svg, CompileOptions::default()).unwrap())
            .unwrap();
    let hm_px = rasterize_rgba(&hm_asset, 32, 16, RenderOptions::default()).unwrap();
    assert!(hm_px[(8 * 32 + 24) * 4] > 200, "miter-limit=3000 sharp spike must reach x=24");

    // 3. CSS & SVG: unquoted `[id=currentColor]`, `calc(1px /**/ + 2px)`, `var(--a\,b,red)`, DOCTYPE subset,
    // mask/clipPath/gradient font-size isolation, font-size=0, transform-box:fill-box without transform-origin,
    // foreign namespace `<ext:rect>`, invalid `stroke-miterlimit:0`, `<style media="not all">`.
    let attr_sel_cc = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><style>[id=currentColor]{fill:currentColor}</style><rect id="currentColor" width="16" height="16"/></svg>"##;
    let asc_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(attr_sel_cc, CompileOptions::default()).unwrap())
            .unwrap();
    let asc_out = vecanim::emit_svg(
        &asc_asset,
        vecanim::RenderOptions {
            color: Some(vecanim_ir::Rgb::new(255, 0, 0)),
            ..Default::default()
        },
    );
    assert!(
        asc_out.contains("#ff0000") && !asc_out.contains("[id=#ff0000]"),
        "unquoted CSS attr selector must not be rewritten: {asc_out}"
    );

    let calc_cmt_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect width="calc(10px /**/ + 10px)" height="20" fill="red"/></svg>"##;
    let cc_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(calc_cmt_svg, CompileOptions::default()).unwrap())
            .unwrap();
    let cc_px = rasterize_rgba(&cc_asset, 20, 20, RenderOptions::default()).unwrap();
    assert_eq!(
        cc_px[(10 * 20 + 15) * 4],
        255,
        "calc with comment between spaces must evaluate to 20px"
    );

    let esc_var_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect width="20" height="20" style="fill:var(--a\,b,red)"/></svg>"##;
    let ev_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(esc_var_svg, CompileOptions::default()).unwrap())
            .unwrap();
    let ev_px = rasterize_rgba(&ev_asset, 20, 20, RenderOptions::default()).unwrap();
    assert_eq!(
        ev_px[(10 * 20 + 10) * 4],
        255,
        "escaped comma in var(--a\\,b,red) must resolve red"
    );

    let dtd_svg = r##"<!DOCTYPE svg [<!ENTITY x "<svg width='1' height='1'/>">]><svg width="20" height="10"><rect width="20" height="10" fill="red"/></svg>"##;
    let dtd_vb = vecanim_compiler::svg::ensure_view_box(dtd_svg);
    assert!(
        dtd_vb.contains(r##"viewBox="0 0 20 10""##) && !dtd_vb.contains(r##"viewBox="0 0 1 1""##),
        "DOCTYPE internal subset must be skipped: {dtd_vb}"
    );

    let mask_fs_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
        <mask id="m" font-size="8" mask-type="alpha"><rect width="64" height="64" fill="white"/></mask>
        <rect width="1em" height="16" font-size="32" fill="red" mask="url(#m)"/>
    </svg>"##;
    let mfs_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(mask_fs_svg, CompileOptions::default()).unwrap())
            .unwrap();
    let mfs_px = rasterize_rgba(&mfs_asset, 64, 64, RenderOptions::default()).unwrap();
    assert_eq!(
        mfs_px[(8 * 64 + 24) * 4],
        255,
        "mask font-size=8 must not pollute masked rect font-size=32"
    );

    let clip_fs_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
        <clipPath id="c"><rect width="1em" height="64" font-size="8"/></clipPath>
        <rect width="64" height="64" font-size="32" fill="red" clip-path="url(#c)"/>
    </svg>"##;
    let cfs_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(clip_fs_svg, CompileOptions::default()).unwrap())
            .unwrap();
    let cfs_px = rasterize_rgba(&cfs_asset, 64, 64, RenderOptions::default()).unwrap();
    assert_eq!(cfs_px[(32 * 64 + 4) * 4], 255, "clipPath 1em@8px must include x=4");
    assert_eq!(cfs_px[(32 * 64 + 16) * 4 + 3], 0, "clipPath 1em@8px must clip x=16");

    let fs_zero_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><rect width="1em" height="16" font-size="0" fill="red"/></svg>"##;
    let fsz_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(fs_zero_svg, CompileOptions::default()).unwrap())
            .unwrap();
    let fsz_px = rasterize_rgba(&fsz_asset, 32, 32, RenderOptions::default()).unwrap();
    assert_eq!(fsz_px[(8 * 32 + 8) * 4 + 3], 0, "font-size=0 must resolve 1em to 0");

    let ext_ns_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:ext="urn:example" viewBox="0 0 32 32"><ext:rect width="32" height="32" fill="red"/></svg>"##;
    let ens_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(ext_ns_svg, CompileOptions::default()).unwrap()).unwrap();
    let ens_px = rasterize_rgba(&ens_asset, 32, 32, RenderOptions::default()).unwrap();
    assert_eq!(
        ens_px[(16 * 32 + 16) * 4 + 3],
        0,
        "foreign namespace <ext:rect> must not render"
    );

    let bad_ml_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 48">
        <path d="M10 40 L16 8 L22 40" fill="none" stroke="red" stroke-width="2" stroke-linejoin="miter" stroke-miterlimit="10" style="stroke-miterlimit:0"/>
    </svg>"##;
    let bml_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(bad_ml_svg, CompileOptions::default()).unwrap()).unwrap();
    let bml_px = rasterize_rgba(&bml_asset, 32, 48, RenderOptions::default()).unwrap();
    assert!(
        bml_px[(4 * 32 + 16) * 4] > 100,
        "invalid style stroke-miterlimit:0 must preserve attr stroke-miterlimit=10"
    );

    // 4. SMIL & CSS anim regressions: short discard + loop -> IntroLoop, max="1s", animateMotion values linear + keyPoints accumulate,
    // foreign <f:discard>, local xmlns:xl on <set>, unbound href="#missing" rest anchor, media="not all", scale tiny non-uniform,
    // translate3d->scale(1), visibility steps(3,jump-end) ceil & negative-y cubic-bezier.
    let short_disc_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20">
        <rect width="20" height="20"><discard begin="0.04s"/></rect>
        <circle cx="10" cy="10" r="5"><animate attributeName="opacity" values="0;1" dur="1s" repeatCount="indefinite"/></circle>
    </svg>"##;
    let sd_spec = vecanim_compiler::svg_anim::inspect_svg_animation(short_disc_svg).unwrap();
    assert!(
        matches!(sd_spec.mode, vecanim_ir::PlaybackMode::IntroLoop { .. }),
        "short discard + loop must produce IntroLoop"
    );

    let smil_max_svg = r##"<svg xmlns="http://www.w3.org/2000/svg"><rect width="20" height="20"><set attributeName="opacity" to="0" dur="2s" max="1s"/></rect></svg>"##;
    let sm_15 = vecanim_compiler::svg_anim::sample_svg_at(smil_max_svg, 1.5, None);
    assert!(
        !sm_15.contains(r##"opacity="0""##),
        "SMIL max=1s must end set before t=1.5s: {sm_15}"
    );

    let mot_val_lin = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 20"><circle r="3" cy="10"><animateMotion values="0,0;10,0;100,0" calcMode="linear" dur="2s"/></circle></svg>"##;
    let mvl_mid = vecanim_compiler::svg_anim::sample_svg_at(mot_val_lin, 1.0, None);
    assert!(
        mvl_mid.contains("translate(10 0)"),
        "linear animateMotion values midpoint must hit second value (10,0): {mvl_mid}"
    );

    let mot_kp_acc = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 160 20"><circle r="3" cy="10"><animateMotion path="M0 0 L100 0" calcMode="linear" keyPoints="0;0.5" keyTimes="0;1" dur="1s" repeatCount="2" accumulate="sum"/></circle></svg>"##;
    let mka_15 = vecanim_compiler::svg_anim::sample_svg_at(mot_kp_acc, 1.5, None);
    assert!(
        mka_15.contains("translate(75 0)"),
        "animateMotion accumulate with keyPoints=0;0.5 at t=1.5s must be 75: {mka_15}"
    );

    let foreign_disc = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:f="urn:foreign"><rect width="20" height="20"><f:discard begin="1s"/></rect></svg>"##;
    let fd_15 = vecanim_compiler::svg_anim::sample_svg_at(foreign_disc, 1.5, None);
    assert!(
        fd_15.contains("<rect"),
        "foreign <f:discard> must not remove SVG <rect>: {fd_15}"
    );

    let local_xl_svg = r##"<svg xmlns="http://www.w3.org/2000/svg"><defs><rect id="r" width="20" height="20"/></defs><use><set xmlns:xl="http://www.w3.org/1999/xlink" attributeName="xl:href" to="#r" dur="1s"/></use></svg>"##;
    let lxl_mid = vecanim_compiler::svg_anim::sample_svg_at(local_xl_svg, 0.5, None);
    assert!(
        lxl_mid.contains(r##"href="#r""##) && !lxl_mid.contains("xl:href"),
        "local xl:href must normalize cleanly to valid XML: {lxl_mid}"
    );

    let unbound_pose = r##"<svg xmlns="http://www.w3.org/2000/svg"><circle cx="10" cy="10" r="5"><animate attributeName="opacity" values="1;0" dur="1s" repeatCount="indefinite"/></circle><animate href="#missing" attributeName="r" values="0;10" dur="1s" repeatCount="indefinite"/></svg>"##;
    assert_eq!(
        vecanim_compiler::svg_anim::inspect_svg_rest_anchor(unbound_pose, None),
        vecanim_ir::RestAnchor::Start
    );

    let media_not_all = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><style>@keyframes fade{from{opacity:0}to{opacity:1}}rect{animation:fade 2s linear}</style><style media="not all">@keyframes fade{from{opacity:1}to{opacity:1}}</style><rect width="100" height="100"/></svg>"##;
    let mna_mid = vecanim_compiler::svg_anim::sample_svg_at(media_not_all, 1.0, None);
    assert!(
        mna_mid.contains("opacity:0.5") || mna_mid.contains("opacity=\"0.5\""),
        "style media='not all' must be ignored: {mna_mid}"
    );

    let tiny_scale_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 150 150"><style>@keyframes rz{to{transform:scale(0.00004,0.00012)}}rect{transform-origin:0 0;animation:rz 1s linear forwards}</style><rect width="1000000" height="1000000"/></svg>"##;
    let ts_end = vecanim_compiler::svg_anim::sample_svg_at(tiny_scale_svg, 1.0, None);
    assert!(
        ts_end.contains("0.00012"),
        "non-uniform tiny scale must not collapse to uniform: {ts_end}"
    );

    let t3d_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><style>@keyframes mv{from{transform:translate3d(80px,0px,0px)}to{transform:scale(1)}}rect{animation:mv 1s linear forwards}</style><rect width="10" height="10" fill="red"/></svg>"##;
    let t3d_mid = vecanim_compiler::svg_anim::sample_svg_at(t3d_svg, 0.5, None);
    assert!(
        t3d_mid.contains("40"),
        "translate3d(80,0,0)->scale(1) midpoint must translate by 40: {t3d_mid}"
    );

    let vis_neg_cb = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><style>@keyframes show{from{visibility:hidden}to{visibility:visible}}rect{animation:show 1s cubic-bezier(.25,-1,.75,-1) forwards}</style><rect width="20" height="20" fill="red"/></svg>"##;
    let vnc_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(vis_neg_cb, CompileOptions::default()).unwrap()).unwrap();
    let vnc_500 = rasterize_rgba(
        &vnc_asset,
        20,
        20,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        vnc_500[(10 * 20 + 10) * 4 + 3],
        0,
        "negative-y cubic-bezier visibility must stay hidden at 500ms"
    );

    let vis_s3 = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><style>@keyframes show{from{visibility:hidden}to{visibility:visible}}rect{animation:show 1s steps(3,jump-end) forwards}</style><rect width="20" height="20" fill="red"/></svg>"##;
    let vs3_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(vis_s3, CompileOptions::default()).unwrap()).unwrap();
    let vs3_333 = rasterize_rgba(
        &vs3_asset,
        20,
        20,
        RenderOptions {
            time_ms: Some(333),
            ..Default::default()
        },
    )
    .unwrap();
    let vs3_334 = rasterize_rgba(
        &vs3_asset,
        20,
        20,
        RenderOptions {
            time_ms: Some(334),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        vs3_333[(10 * 20 + 10) * 4 + 3],
        0,
        "steps(3,jump-end) must stay hidden at 333ms"
    );
    assert_eq!(
        vs3_334[(10 * 20 + 10) * 4 + 3],
        255,
        "steps(3,jump-end) must become visible at 334ms"
    );
}

#[test]
fn round27_full_review_p1_p2_regressions() {
    // 1. IR: Steps 0.7/1.4 boundary, Easing::invert overshoot, exact miterlimit=1.25, Unicode href currentColor.
    let step6 = vecanim_ir::IrSegEasing::Steps(6, vecanim_ir::IrStepPos::JumpEnd);
    let r_step = step6.evaluate_ratio_f64(0.7, 1.4);
    assert!(
        (r_step - 0.5).abs() < 1e-6,
        "Steps(6, JumpEnd) at 0.7/1.4 must be 0.5, got {r_step}"
    );

    let cb_over = vecanim_ir::Easing::CubicBezier(0.25, 2.0, 0.75, 1.0);
    let y_over = cb_over.evaluate(0.5);
    assert!((y_over - 1.25).abs() < 1e-4, "expected overshoot 1.25, got {y_over}");
    let x_inv = cb_over.invert(y_over);
    assert!(
        (x_inv - 0.5).abs() < 1e-3,
        "Easing::invert(1.25) must recover x=0.5, got {x_inv}"
    );

    let exact_miter = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 160">
        <path d="M20 120 L100 60 L180 120" fill="none" stroke="red" stroke-width="80" stroke-linejoin="miter" stroke-miterlimit="1.25"/>
    </svg>"##;
    let em_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(exact_miter, CompileOptions::default()).unwrap())
            .unwrap();
    let em_px = rasterize_rgba(&em_asset, 200, 160, RenderOptions::default()).unwrap();
    assert!(
        em_px[(15 * 200 + 100) * 4] > 200,
        "exact miter-limit=1.25 tip at (100,15) must not bevel"
    );

    let uni_href = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><defs><rect id="图currentColor" width="20" height="20" fill="currentColor"/></defs><use href="#图currentColor"/></svg>"##;
    let uh_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(uni_href, CompileOptions::default()).unwrap()).unwrap();
    let uh_out = vecanim::emit_svg(
        &uh_asset,
        vecanim::RenderOptions {
            color: Some(vecanim_ir::Rgb::new(255, 0, 0)),
            ..Default::default()
        },
    );
    assert!(
        !uh_out.contains("#图#ff0000"),
        "Unicode id/href containing currentColor must not be corrupted: {uh_out}"
    );

    // 2. CSS & SVG: `a:link`, `maskContentUnits="objectBoundingBox"` %, `transform-origin: 1em`,
    // `<style type="text/plain">`, `<m:style>`, CSS `translate: 32px 0`, `BakedFrames` CSS stroke flag,
    // `var(--dash,8 ).5`, `#a\'b`, `v&#97;r(--ink,red)`, `dur="1 s"` rejected.
    let link_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><style>a:link > rect{fill:red}</style><a href="https://example.org/"><rect width="20" height="20"/></a></svg>"##;
    let lk_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(link_svg, CompileOptions::default()).unwrap()).unwrap();
    let lk_px = rasterize_rgba(&lk_asset, 20, 20, RenderOptions::default()).unwrap();
    assert_eq!(lk_px[(10 * 20 + 10) * 4], 255, "a:link must match <a href>");

    let obb_mask_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
        <defs><mask id="m" maskContentUnits="objectBoundingBox" mask-type="alpha"><rect width="50%" height="1" fill="white"/></mask></defs>
        <rect width="100" height="100" fill="red" mask="url(#m)"/>
    </svg>"##;
    let om_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(obb_mask_svg, CompileOptions::default()).unwrap())
            .unwrap();
    let om_px = rasterize_rgba(&om_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        om_px[(50 * 100 + 25) * 4],
        255,
        "maskContentUnits=objectBoundingBox 50% must show left half"
    );
    assert_eq!(
        om_px[(50 * 100 + 75) * 4 + 3],
        0,
        "maskContentUnits=objectBoundingBox 50% must hide right half"
    );

    let to_em_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 80 40">
        <rect x="34" y="10" width="6" height="8" font-size="32px" transform-origin="1em 0" transform="scale(2 1)" fill="red"/>
    </svg>"##;
    let te_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(to_em_svg, CompileOptions::default()).unwrap()).unwrap();
    let te_px = rasterize_rgba(&te_asset, 80, 40, RenderOptions::default()).unwrap();
    assert_eq!(
        te_px[(14 * 80 + 40) * 4],
        255,
        "transform-origin:1em@32px must place rect at [36,48]"
    );
    assert_eq!(
        te_px[(14 * 80 + 58) * 4 + 3],
        0,
        "transform-origin must not use 16px placing rect at [52,64]"
    );

    let non_css_style = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:m="urn:meta" viewBox="0 0 20 20">
        <metadata><m:style>rect{opacity:0}</m:style></metadata>
        <style type="text/plain">rect{opacity:0}</style>
        <rect width="20" height="20" fill="red"/>
    </svg>"##;
    let ncs_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(non_css_style, CompileOptions::default()).unwrap())
            .unwrap();
    let ncs_px = rasterize_rgba(&ncs_asset, 20, 20, RenderOptions::default()).unwrap();
    assert_eq!(
        ncs_px[(10 * 20 + 10) * 4],
        255,
        "foreign <m:style> and type=text/plain must be ignored"
    );

    let ind_tr_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 24"><rect width="16" height="16" style="translate:32px 0;fill:red"/></svg>"##;
    let it_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(ind_tr_svg, CompileOptions::default()).unwrap()).unwrap();
    let it_px = rasterize_rgba(&it_asset, 64, 24, RenderOptions::default()).unwrap();
    assert_eq!(
        it_px[(8 * 64 + 40) * 4],
        255,
        "CSS individual translate:32px 0 must shift rect to [32,48]"
    );

    let baked_css_stroke = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M2 12H22" style="fill:none;stroke:currentColor;stroke-width:4"/></svg>"##;
    let bcs_asset = CompiledAsset::decode(
        &compile_svg_to_bytes(
            baked_css_stroke,
            CompileOptions {
                no_derivatives: false,
                prefer_vector: false,
            },
        )
        .unwrap(),
    )
    .unwrap();
    assert!(
        bcs_asset.flags.contains(vecanim_ir::AssetFlags::HAS_STROKE_WIDTH),
        "BakedFrames must detect CSS stroke"
    );

    let esc_sel_cc = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><style>#a\'b{fill:currentColor}</style><rect id="a'b" width="10" height="10"/></svg>"##;
    assert!(
        vecanim_compiler::svg::supports_color_adaptive(esc_sel_cc),
        "escaped quote in selector must not skip currentColor"
    );

    let bad_clock_ws = r##"<svg xmlns="http://www.w3.org/2000/svg"><rect width="10" height="10"><animate attributeName="opacity" from="0" to="1" dur="1 s"/></rect></svg>"##;
    assert!(
        vecanim_compiler::svg_anim::inspect_svg_animation(bad_clock_ws).is_none(),
        "dur='1 s' with space before unit must be rejected"
    );

    // 3. SMIL & CSS anim regressions: duplicate xlink prefix a:href/b:href, restart=whenNotActive + max,
    // accumulate="sum" with % viewBox, mpath overrides by, foreign <m:animate> schedule, short one-shot <set> + loop,
    // mismatched keyTimes invalidation, multi-subpath straight stroke-box, <switch> ref-box, animation-direction:initial,
    // visibility positive-everywhere negative-y2 bezier, skew(45deg), vertical matrix flip, arc flag interp, implicit repeated L.
    let dup_pfx = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:a="http://www.w3.org/1999/xlink" xmlns:b="http://www.w3.org/1999/xlink"><defs><circle id="p" r="5"/><circle id="q" r="10"/></defs><use a:href="#p"><set attributeName="a:href" to="#p"/><set attributeName="b:href" to="#q"/></use></svg>"##;
    let dp_mid = vecanim_compiler::svg_anim::sample_svg_at(dup_pfx, 0.5, None);
    assert!(
        dp_mid.contains("#q") && !dp_mid.contains("#p\" b:href"),
        "duplicate xlink prefixes must collapse cleanly: {dp_mid}"
    );

    let max_cycle = r##"<svg xmlns="http://www.w3.org/2000/svg"><rect width="10" height="10"><animate id="a" attributeName="opacity" values="0;1" dur="4s" max="1s" begin="0s;a.end+1s" restart="whenNotActive"/></rect></svg>"##;
    let mc_spec = vecanim_compiler::svg_anim::inspect_svg_animation(max_cycle).unwrap();
    assert!(mc_spec.loops(), "restart=whenNotActive with max=1s must detect 2s loop");

    let acc_pct = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100"><rect width="10" height="10"><animate attributeName="x" values="10px;50%" calcMode="discrete" dur="1s" repeatCount="2" accumulate="sum"/></rect></svg>"##;
    let ap_125 = vecanim_compiler::svg_anim::sample_svg_at(acc_pct, 1.25, None);
    assert!(
        ap_125.contains(r##"x="110""##),
        "accumulate=sum % must use actual viewBox width 200 -> 110: {ap_125}"
    );

    let mpath_by = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><defs><path id="p" d="M0 0 L0 40"/></defs><circle r="4"><animateMotion path="M0 0 L80 0" dur="1s"/><animateMotion by="10 0" dur="1s"><mpath href="#p"/></animateMotion></circle></svg>"##;
    let mb_mid = vecanim_compiler::svg_anim::sample_svg_at(mpath_by, 0.5, None);
    assert!(
        mb_mid.contains("translate(0 20)") && !mb_mid.contains("translate(40 0)"),
        "mpath must override by additive mode: {mb_mid}"
    );

    let foreign_sched = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:m="urn:meta"><metadata><m:animate id="ghost" dur="1s"/></metadata><rect width="10" height="10"><discard begin="ghost.end"/></rect></svg>"##;
    let fs_15 = vecanim_compiler::svg_anim::sample_svg_at(foreign_sched, 1.5, None);
    assert!(
        fs_15.contains("<rect"),
        "foreign <m:animate> must not fire ghost.end syncbase: {fs_15}"
    );

    let short_set_loop = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect width="10" height="10" fill="blue"><set attributeName="fill" to="red" begin="20ms" dur="20ms"/><animate attributeName="x" values="0;50;0" dur="1s" repeatCount="indefinite"/></rect></svg>"##;
    assert!(matches!(
        vecanim_compiler::svg_anim::inspect_svg_animation(short_set_loop)
            .unwrap()
            .mode,
        vecanim_ir::PlaybackMode::IntroLoop { .. }
    ));

    let bad_kt = r##"<svg xmlns="http://www.w3.org/2000/svg"><rect x="5" width="10" height="10"><animate attributeName="x" values="0;50;100" keyTimes="0;1" calcMode="discrete" dur="1s"/></rect></svg>"##;
    assert!(
        vecanim_compiler::svg_anim::inspect_svg_animation(bad_kt).is_none(),
        "mismatched keyTimes length must invalidate animation"
    );

    let multi_sub_sb = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100"><style>@keyframes mv{from{transform:translateX(0%)}to{transform:translateX(100%)}}path{transform-box:stroke-box;animation:mv 2s linear}</style><path d="M20 20H60 M20 60H60" stroke="black" stroke-width="20" stroke-linecap="butt"/></svg>"##;
    let msb_mid = vecanim_compiler::svg_anim::sample_svg_at(multi_sub_sb, 1.0, None);
    assert!(
        msb_mid.contains("translate(20 0)"),
        "multi-subpath straight butt stroke-box width=40 -> translate(20 0): {msb_mid}"
    );

    let dir_init = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><style>@keyframes fade{from{opacity:0}to{opacity:1}}rect{animation:fade 2s linear reverse}#r{animation-direction:initial}</style><rect id="r" width="20" height="20"/></svg>"##;
    let di_05 = vecanim_compiler::svg_anim::sample_svg_at(dir_init, 0.5, None);
    assert!(
        di_05.contains("opacity:0.25") || di_05.contains("opacity=\"0.25\""),
        "animation-direction:initial must reset reverse: {di_05}"
    );

    let vis_pos_neg_y2 = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><style>@keyframes show{from{visibility:hidden}to{visibility:visible}}rect{animation:show 1s cubic-bezier(.5,.5,.5,-.1) forwards}</style><rect width="20" height="20" fill="red"/></svg>"##;
    let vpny_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(vis_pos_neg_y2, CompileOptions::default()).unwrap())
            .unwrap();
    let vpny_500 = rasterize_rgba(
        &vpny_asset,
        20,
        20,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        vpny_500[(10 * 20 + 10) * 4 + 3],
        255,
        "positive-everywhere bezier with y2=-0.1 must be visible at 500ms"
    );

    let skew_mm = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><style>@keyframes mv{from{transform:skew(45deg)}to{transform:translateX(0px)}}rect{animation:mv 1s linear}</style><rect width="20" height="60"/></svg>"##;
    let smm_mid = vecanim_compiler::svg_anim::sample_svg_at(skew_mm, 0.5, None);
    assert!(
        !smm_mid.contains("matrix(1 0 0 1 0 0)"),
        "skew(45deg)->translateX(0) must keep skew at 500ms: {smm_mid}"
    );

    let vflip = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="-100 -100 200 200"><style>@keyframes flip{from{transform:matrix(1,0,0,1,0,0)}to{transform:matrix(1,0,0,-1,0,0)}}rect{animation:flip 1s linear}</style><rect x="20" width="60" height="20"/></svg>"##;
    let vf_25 = vecanim_compiler::svg_anim::sample_svg_at(vflip, 0.25, None);
    assert!(
        vf_25.contains("matrix(1 0 0 0.5 0 0)"),
        "vertical flip matrix(1,0,0,-1) at t=0.25 must be matrix(1 0 0 0.5 0 0): {vf_25}"
    );

    let arc_flag_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 120"><path d="M10 60 A50 50 0 0 0 110 60" pathLength="100"><animate attributeName="d" dur="1s" from="M10 60 A50 50 0 0 0 110 60" to="M10 60 A50 50 0 0 1 110 60"/></path></svg>"##;
    let af_25 = vecanim_compiler::svg_anim::sample_svg_at(arc_flag_svg, 0.25, None);
    assert!(af_25.contains("0 0 1 110"), "arc flag 0->1 at t=0.25 must be 1: {af_25}");

    let rep_l_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><path d="M0 0 L20 0 20 80 Z" pathLength="100"><animate attributeName="d" dur="1s" from="M0 0 L20 0 20 80 Z" to="M0 0 L80 0 L80 80 Z"/></path></svg>"##;
    let rl_25 = vecanim_compiler::svg_anim::sample_svg_at(rep_l_svg, 0.25, None);
    assert!(
        rl_25.contains("35"),
        "implicit repeated L must interpolate smoothly to 35 at t=0.25: {rl_25}"
    );
}

#[test]
fn round28_full_review_p1_p2_regressions() {
    use vecanim_ir::{
        AnimationSpec, AssetFlags, CompiledAsset, IrAnimHeader, IrChannel, IrColor, IrDirection, IrGeom,
        IrGradient, IrGradientKind, IrGradientStop, IrKeyframe, IrLineCap, IrLineJoin, IrMask, IrNode,
        IrPaint, IrPayload, IrScene, IrSegEasing, IrShape, IrSpreadMethod, IrStepPos, IrTrack, IrTrackTiming,
        IrTrackValue, IrTransformOp, PlaybackMode, RestAnchor,
    };

    // 1. Steps exact rational boundary (0.23983 / 0.827 == 29 / 100) via FMA TwoProd.
    let st = IrSegEasing::Steps(100, IrStepPos::JumpEnd);
    assert!((st.evaluate_ratio_f64(0.23983, 0.827) - 0.29).abs() < 1e-6);

    // 2. CubicBezier f64 solve precision near vertical tangent.
    let cb = IrSegEasing::CubicBezier([1.0, -1.0, 0.0, 2.0]);
    let cb_v = cb.evaluate_f64(0.50000002);
    assert!(cb_v > 0.504 && cb_v < 0.507, "expected ~0.5051, got {cb_v}");

    // 3. Mixed Scalar/Vec3 Rotate keyframes interpolate smoothly in both alloc & stream.
    let rot_scene = IrScene {
        root_children: 0..1,
        nodes: vec![IrNode::Shape(IrShape {
            geom: IrGeom::Rect {
                x: 10.0,
                y: -2.0,
                w: 10.0,
                h: 4.0,
                rx: 0.0,
                ry: 0.0,
            },
            fill: IrPaint::Solid(IrColor::rgba(255, 0, 0, 255)),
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
            transform: vecanim_ir::IDENTITY_TRANSFORM,
            opacity: 1.0,
            visible: true,
            clip_id: None,
            mask_id: None,
        })],
        gradients: Vec::new(),
        clip_paths: Vec::new(),
        masks: Vec::new(),
        tracks: vec![IrTrack {
            target_node: 0,
            channel: IrChannel::Transform {
                op: IrTransformOp::Rotate,
                origin: [0.0, 0.0],
                additive: false,
            },
            timing: IrTrackTiming {
                begin_ms: 0,
                dur_ms: 1000,
                cycle_period_ms: None,
                active_dur_ms: Some(1000),
                fill_forwards: true,
                fill_backwards: false,
                open_start_closed_end: false,
                direction: IrDirection::Normal,
            },
            keyframes: vec![
                IrKeyframe {
                    time_ms: 0,
                    easing: IrSegEasing::Linear,
                    value: IrTrackValue::Scalar(0.0),
                },
                IrKeyframe {
                    time_ms: 1000,
                    easing: IrSegEasing::Linear,
                    value: IrTrackValue::Vec3([90.0, 0.0, 0.0]),
                },
            ],
        }],
        static_pose_time_ms: None,
        static_overrides: Vec::new(),
    };
    let rot_asset = CompiledAsset {
        view_box: [-25.0, -25.0, 50.0, 50.0],
        width: Some(50.0),
        height: Some(50.0),
        flags: AssetFlags(AssetFlags::ANIMATED),
        anim: Some(IrAnimHeader {
            spec: AnimationSpec::new(
                PlaybackMode::OneShot {
                    duration_ms: 1000.0,
                    reset_on_end: true,
                },
                10,
            ),
            rest_anchor: RestAnchor::Start,
            loop_steady_offset_ms: 0,
            bleed_fraction: 0.0,
        }),
        payload: IrPayload::Vector(rot_scene),
    };
    let rot_bytes = rot_asset.encode();
    let rot_alloc = rasterize_rgba(
        &rot_asset,
        50,
        50,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    let mut stream_pm = vecanim::Pixmap::new(50, 50).unwrap();
    let mut cells = vec![vecanim::CellNode::default(); 2048];
    let mut ovs = vec![vecanim_ir::NodeOverride::default(); 4];
    vecanim::render_stream(
        &vecanim_ir::AssetRef::parse(&rot_bytes).unwrap(),
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
        &mut stream_pm,
        &mut cells,
        &mut ovs,
        None,
    )
    .unwrap();
    let rot_stream = stream_pm.into_straight_rgba();
    assert_eq!(
        rot_alloc, rot_stream,
        "mixed Scalar/Vec3 Rotate must match between alloc and stream"
    );
    // At 45deg, point (15, 0) rotates to ~(10.6, 10.6) -> pixel (35, 35) red, not horizontal (40, 25).
    assert!(rot_alloc[(35 * 50 + 35) * 4] > 200, "45deg rotated rect must cover (35,35)");
    assert_eq!(rot_alloc[(25 * 50 + 40) * 4 + 3], 0, "45deg rotated rect must not stay at 0deg");

    // 4. Zero-height line with objectBoundingBox clipPath preserves stroke.
    let zero_h_clip = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16">
        <defs><clipPath id="c" clipPathUnits="objectBoundingBox"><rect width="1" height="1"/></clipPath></defs>
        <line x1="2" y1="8" x2="14" y2="8" stroke="red" stroke-width="4" clip-path="url(#c)"/>
    </svg>"##;
    let zhc_asset = compile_svg(zero_h_clip, CompileOptions::default()).unwrap();
    let zhc_px = rasterize_rgba(&zhc_asset, 16, 16, RenderOptions::default()).unwrap();
    assert_eq!(&zhc_px[(8 * 16 + 8) * 4..(8 * 16 + 8) * 4 + 4], &[255, 0, 0, 255]);

    // 5. Inverted mask emit_svg with maskUnits=objectBoundingBox + maskContentUnits=userSpaceOnUse.
    let inv_mask_scene = IrScene {
        root_children: 0..1,
        nodes: vec![
            IrNode::Shape(IrShape {
                geom: IrGeom::Rect {
                    x: 0.0,
                    y: 0.0,
                    w: 100.0,
                    h: 100.0,
                    rx: 0.0,
                    ry: 0.0,
                },
                fill: IrPaint::Solid(IrColor::rgba(255, 0, 0, 255)),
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
                transform: vecanim_ir::IDENTITY_TRANSFORM,
                opacity: 1.0,
                visible: true,
                clip_id: None,
                mask_id: Some(0),
            }),
            IrNode::Shape(IrShape {
                geom: IrGeom::Rect {
                    x: 0.0,
                    y: 0.0,
                    w: 20.0,
                    h: 100.0,
                    rx: 0.0,
                    ry: 0.0,
                },
                fill: IrPaint::Solid(IrColor::rgba(255, 255, 255, 255)),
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
                transform: vecanim_ir::IDENTITY_TRANSFORM,
                opacity: 1.0,
                visible: true,
                clip_id: None,
                mask_id: None,
            }),
        ],
        gradients: Vec::new(),
        clip_paths: Vec::new(),
        masks: vec![IrMask {
            alpha_mask: true,
            inverted: true,
            mask_units_user_space: false,
            content_units_user_space: true,
            bounds: Some([0.0, 0.0, 1.0, 1.0]),
            children: 1..2,
        }],
        tracks: Vec::new(),
        static_pose_time_ms: None,
        static_overrides: Vec::new(),
    };
    let inv_mask_asset = CompiledAsset {
        view_box: [0.0, 0.0, 100.0, 100.0],
        width: Some(100.0),
        height: Some(100.0),
        flags: AssetFlags::default(),
        anim: None,
        payload: IrPayload::Vector(inv_mask_scene),
    };
    let inv_svg = vecanim::emit_svg(&inv_mask_asset, RenderOptions::default());
    let inv_resvg = render_resvg_rgba(&inv_svg, 100, 100);
    assert_eq!(inv_resvg[(50 * 100 + 10) * 4 + 3], 0, "left 20px must be masked out");
    assert_eq!(inv_resvg[(50 * 100 + 60) * 4 + 3], 255, "right 80px must remain visible");

    // 6. Diagonal transformed linear gradient hard stop at t=0.5 has no sqrt normalization drift.
    let grad_scene = IrScene {
        root_children: 0..1,
        nodes: vec![IrNode::Shape(IrShape {
            geom: IrGeom::Rect {
                x: 0.0,
                y: 0.0,
                w: 17.0,
                h: 32.0,
                rx: 0.0,
                ry: 0.0,
            },
            fill: IrPaint::Gradient(0),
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
            transform: vecanim_ir::IDENTITY_TRANSFORM,
            opacity: 1.0,
            visible: true,
            clip_id: None,
            mask_id: None,
        })],
        gradients: vec![IrGradient {
            kind: IrGradientKind::Linear {
                x1: 0.0,
                y1: 0.0,
                x2: 8.0,
                y2: 8.0,
            },
            user_space_on_use: true,
            spread: IrSpreadMethod::Pad,
            transform: [1.0, -1.0, 1.0, 1.0, 0.5, 0.0],
            stops: vec![
                IrGradientStop {
                    offset: 0.5,
                    color: IrColor::rgba(0, 0, 0, 255),
                    opacity: 1.0,
                },
                IrGradientStop {
                    offset: 0.5,
                    color: IrColor::rgba(255, 255, 255, 255),
                    opacity: 1.0,
                },
            ],
        }],
        clip_paths: Vec::new(),
        masks: Vec::new(),
        tracks: Vec::new(),
        static_pose_time_ms: None,
        static_overrides: Vec::new(),
    };
    let grad_asset = CompiledAsset {
        view_box: [0.0, 0.0, 17.0, 32.0],
        width: Some(17.0),
        height: Some(32.0),
        flags: AssetFlags::default(),
        anim: None,
        payload: IrPayload::Vector(grad_scene),
    };
    let grad_px = rasterize_rgba(&grad_asset, 17, 32, RenderOptions::default()).unwrap();
    assert_eq!(
        &grad_px[(16 * 17 + 8) * 4..(16 * 17 + 8) * 4 + 4],
        &[255, 255, 255, 255],
        "col 8 at exact t=0.5 must use second stop (white)"
    );

    // 7. replace_current_color_fast preserves external href URLs containing `currentColor`.
    let img_href = r#"<svg><image href="https://example.org/currentColor/a.png"/></svg>"#;
    assert_eq!(vecanim::replace_current_color_fast(img_href, Rgb::new(255, 0, 0)), img_href);

    // 8. SVG lowering regressions: <use> shadow scoping, mask inherit opacity, calc opacity/font-size,
    //    invalid CSS transform unit rejection, foreign-ns <x:stop>, @media all baked stroke flag.
    let use_shadow = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
        <style>defs rect { opacity: 0 }</style>
        <defs><rect id="r" width="24" height="24" fill="red"/></defs>
        <use href="#r"/>
    </svg>"##;
    let us_px = rasterize_rgba(
        &compile_svg(use_shadow, CompileOptions::default()).unwrap(),
        24,
        24,
        RenderOptions::default(),
    )
    .unwrap();
    assert_eq!(
        &us_px[(12 * 24 + 12) * 4..(12 * 24 + 12) * 4 + 4],
        &[255, 0, 0, 255],
        "<use> shadow instance must not match defs ancestor selector"
    );

    let mask_inh_op = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
        <mask id="m" mask-type="alpha" opacity="0"><rect width="24" height="24" opacity="inherit" fill="white"/></mask>
        <rect width="24" height="24" fill="red" mask="url(#m)"/>
    </svg>"##;
    let mio_px = rasterize_rgba(
        &compile_svg(mask_inh_op, CompileOptions::default()).unwrap(),
        24,
        24,
        RenderOptions::default(),
    )
    .unwrap();
    assert_eq!(
        mio_px[(12 * 24 + 12) * 4 + 3],
        0,
        "mask child opacity=inherit must inherit mask opacity=0"
    );

    let calc_op = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" fill="red" opacity="0" style="opacity:calc(0.5 + 0.5)"/></svg>"##;
    let co_px = rasterize_rgba(
        &compile_svg(calc_op, CompileOptions::default()).unwrap(),
        24,
        24,
        RenderOptions::default(),
    )
    .unwrap();
    assert_eq!(&co_px[(12 * 24 + 12) * 4..(12 * 24 + 12) * 4 + 4], &[255, 0, 0, 255]);

    let calc_fs = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><rect style="font-size:calc(16px + 16px)" width="1em" height="1em" fill="red"/></svg>"##;
    let cfs_px = rasterize_rgba(
        &compile_svg(calc_fs, CompileOptions::default()).unwrap(),
        32,
        32,
        RenderOptions::default(),
    )
    .unwrap();
    assert_eq!(&cfs_px[(24 * 32 + 24) * 4..(24 * 32 + 24) * 4 + 4], &[255, 0, 0, 255]);

    let bad_tf = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" fill="red" style="transform:translateX(90deg)"/></svg>"##;
    let bt_px = rasterize_rgba(
        &compile_svg(bad_tf, CompileOptions::default()).unwrap(),
        24,
        24,
        RenderOptions::default(),
    )
    .unwrap();
    assert_eq!(&bt_px[(12 * 24 + 12) * 4..(12 * 24 + 12) * 4 + 4], &[255, 0, 0, 255]);

    let foreign_stop = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:x="urn:example" viewBox="0 0 100 20">
        <linearGradient id="g"><stop offset="0" stop-color="red"/><x:stop offset=".5" stop-color="white"/><stop offset="1" stop-color="blue"/></linearGradient>
        <rect width="100" height="20" fill="url(#g)"/>
    </svg>"##;
    let fs_px = rasterize_rgba(
        &compile_svg(foreign_stop, CompileOptions::default()).unwrap(),
        100,
        20,
        RenderOptions::default(),
    )
    .unwrap();
    assert!(
        fs_px[(10 * 100 + 50) * 4 + 1] < 20,
        "foreign <x:stop> must be ignored (no white midpoint)"
    );

    let media_stroke = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><style>@media all { path { stroke: currentColor } }</style><path d="M0 12H24"/></svg>"##;
    let ms_baked = compile_svg(
        media_stroke,
        CompileOptions {
            prefer_vector: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        ms_baked.flags.contains(AssetFlags::HAS_STROKE_WIDTH),
        "baked mode must detect stroke inside @media all"
    );

    // 9. SMIL & CSS animation regressions.
    let und_ns = r##"<svg xmlns="http://www.w3.org/2000/svg"><rect width="10" height="10"><set attributeName="p:x" to="5" dur="1s"/></rect></svg>"##;
    let und_sampled = vecanim_compiler::svg_anim::sample_svg_at(und_ns, 0.5, None);
    assert!(
        !und_sampled.contains("p:x="),
        "undeclared namespace prefix must be dropped: {und_sampled}"
    );

    let set_motion = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 50 50"><rect width="10" height="10"><set attributeName="transform" to="scale(2)" dur="1s"/><animateMotion path="M0 0 L20 0" dur="1s"/></rect></svg>"##;
    let sm_mid = vecanim_compiler::svg_anim::sample_svg_at(set_motion, 0.5, None);
    assert!(
        sm_mid.contains("scale(2)") && sm_mid.contains("translate(10"),
        "animateMotion must compose with <set transform>: {sm_mid}"
    );

    let nested_w = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100"><svg width="100"><rect width="10" height="10"><animate attributeName="x" from="10px" by="50%" dur="1s" fill="freeze"/></rect></svg></svg>"##;
    let nw_end = vecanim_compiler::svg_anim::sample_svg_at(nested_w, 1.5, None);
    assert!(
        nw_end.contains(r#"x="60""#),
        "nested svg width=100 must resolve 50% to 50 -> x=60: {nw_end}"
    );

    let multi_cyc = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 20"><rect width="10" height="10"><animate id="a" attributeName="x" from="0" to="80" begin="0s;a.end+1s;a.end+2s" dur="1s"/></rect></svg>"##;
    let mc_25 = vecanim_compiler::svg_anim::sample_svg_at(multi_cyc, 2.5, None);
    assert!(
        mc_25.contains(r#"x="40""#),
        "multi-cycle back-edge a.end+1s must fire at 2.5s -> x=40: {mc_25}"
    );

    let href_dash = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><path id="p" d="M0 10H20" stroke="black" stroke-dasharray="20 20" stroke-dashoffset="20"/><animate href="#p" attributeName="stroke-dashoffset" values="20;0" dur="1s" repeatCount="indefinite"/></svg>"##;
    assert_eq!(
        vecanim_compiler::svg_anim::inspect_svg_rest_anchor(href_dash, None),
        RestAnchor::LoopPhase(0.35)
    );

    let bad_kt_lin = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 20"><rect width="10" height="10"><animate attributeName="x" values="0;80" keyTimes="0;0.5" calcMode="linear" dur="1s"/></rect></svg>"##;
    let bkl = vecanim_compiler::svg_anim::sample_svg_at(bad_kt_lin, 0.75, None);
    assert!(
        !bkl.contains(r#"x="80""#),
        "invalid linear keyTimes ending at 0.5 must be ignored: {bkl}"
    );

    let dur_indef = r##"<svg xmlns="http://www.w3.org/2000/svg"><rect width="10" height="10" fill="black"><animate attributeName="fill" values="red;blue" dur="indefinite" end="2s"/></rect></svg>"##;
    let di_10 = vecanim_compiler::svg_anim::sample_svg_at(dur_indef, 1.0, None);
    assert!(
        di_10.contains("red"),
        "dur=indefinite with end=2s must hold first value red at 1s: {di_10}"
    );

    let anim_init = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><style>@keyframes fade{from{opacity:0}to{opacity:1}}rect{animation:fade 2s linear}#r{animation:initial}</style><rect id="r" width="20" height="20"/></svg>"##;
    let ai_1 = vecanim_compiler::svg_anim::sample_svg_at(anim_init, 1.0, None);
    assert!(!ai_1.contains("opacity"), "animation:initial must reset animation: {ai_1}");

    let bad_kf_sel = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><style>@keyframes fade{from,to{opacity:1}50%,bogus{opacity:0}}rect{animation:fade 2s linear}</style><rect width="20" height="20"/></svg>"##;
    let bks_1 = vecanim_compiler::svg_anim::sample_svg_at(bad_kf_sel, 1.0, None);
    assert!(
        !bks_1.contains("opacity=\"0\"") && !bks_1.contains("opacity:0"),
        "invalid selector list `50%, bogus` must discard block: {bks_1}"
    );

    let z_open_tail = r##"<svg xmlns="http://www.w3.org/2000/svg" width="250" height="80"><style>@keyframes move{from{transform:translateX(0%)}to{transform:translateX(200%)}}path{transform-box:stroke-box;animation:move 2s linear}</style><path d="M20 20 H40 V40 H20 Z H100" fill="none" stroke="black" stroke-width="20" stroke-linecap="square" stroke-linejoin="bevel"/></svg>"##;
    let zot_1 = vecanim_compiler::svg_anim::sample_svg_at(z_open_tail, 1.0, None);
    assert!(
        zot_1.contains("translate(100 0)"),
        "Z followed by H100 must include square cap width=100 -> translate(100 0): {zot_1}"
    );

    let anim_orig_box = r##"<svg xmlns="http://www.w3.org/2000/svg" width="300" height="100"><style>@keyframes move{from{transform:translateX(0%)}to{transform:translateX(200%)}}@keyframes pivot{from{transform-origin:0px 0px}to{transform-origin:100px 0px}}g{transform-box:fill-box;animation:move 2s linear}#r{transform:scale(2);animation:pivot 2s linear}</style><g><rect width="10" height="10"/><rect id="r" x="50" width="10" height="10"/></g></svg>"##;
    let aob_1 = vecanim_compiler::svg_anim::sample_svg_at(anim_orig_box, 1.0, None);
    assert!(
        aob_1.contains("translate(70 0)"),
        "animated child transform-origin must yield parent fill-box width=70: {aob_1}"
    );

    let sw_ext = r##"<svg xmlns="http://www.w3.org/2000/svg" width="300" height="100"><style>@keyframes move{from{transform:translateX(0%)}to{transform:translateX(200%)}}g{transform-box:fill-box;animation:move 2s linear}</style><g><switch><rect requiredExtensions="urn:example:unsupported" width="100" height="10"/><rect width="20" height="10"/></switch></g></svg>"##;
    let swe_1 = vecanim_compiler::svg_anim::sample_svg_at(sw_ext, 1.0, None);
    assert!(
        swe_1.contains("translate(20 0)"),
        "<switch> must skip unsupported requiredExtensions -> translate(20 0): {swe_1}"
    );

    let vis_twice = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><style>@keyframes show{from{visibility:hidden}to{visibility:visible}}rect{animation:show 1s cubic-bezier(.25,.5,.75,-1) forwards}</style><rect width="20" height="20" fill="red"/></svg>"##;
    let vt_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(vis_twice, CompileOptions::default()).unwrap()).unwrap();
    let vt_500 = rasterize_rgba(
        &vt_asset,
        20,
        20,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        vt_500[(10 * 20 + 10) * 4 + 3],
        0,
        "double-crossing overshoot cubic-bezier must hide rect at 500ms"
    );

    let opp_flip = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="-50 -50 100 100"><style>@keyframes flip{from{transform:matrix(-1,0,0,1,0,0)}to{transform:matrix(1,0,0,-1,0,0)}}rect{animation:flip 1s linear forwards}</style><rect x="5" y="5" width="20" height="10" fill="red"/></svg>"##;
    let of_mid = vecanim_compiler::svg_anim::sample_svg_at(opp_flip, 0.5, None);
    assert!(
        !of_mid.contains("matrix(0 0 0 0"),
        "opposite-axis reflections must not degenerate at t=0.5: {of_mid}"
    );

    let calc_rot = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="-50 -50 100 100"><style>@keyframes spin{from{transform:rotate(0deg)}to{transform:rotate(calc(0.5turn))}}rect{animation:spin 1s linear forwards}</style><rect x="10" y="-5" width="20" height="10" fill="red"/></svg>"##;
    let cr_asset = compile_svg(calc_rot, CompileOptions::default()).unwrap();
    let cr_500 = rasterize_rgba(
        &cr_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        &cr_500[(70 * 100 + 50) * 4..(70 * 100 + 50) * 4 + 4],
        &[255, 0, 0, 255],
        "rotate(calc(0.5turn)) at 500ms must rotate 90deg to (0, +20)"
    );
}

#[test]
fn round29_full_review_p1_p2_regressions() {
    use vecanim_ir::{
        AnimationSpec, AssetFlags, CompiledAsset, IrAnimHeader, IrColor, IrError, IrGeom, IrLineCap,
        IrLineJoin, IrMask, IrNode, IrPaint, IrPayload, IrScene, IrShape, PlaybackMode, RestAnchor,
    };

    // 1. Reverse finished Steps(1, JumpStart) holds initial keyframe 0.0 instead of jumping to 1.0.
    let rev_step_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20">
        <style>@keyframes fade { from { opacity: 0 } to { opacity: 1 } }
        rect { animation: fade 1s steps(1, jump-start) reverse forwards }</style>
        <rect width="20" height="20" fill="red"/>
    </svg>"##;
    let rs_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(rev_step_svg, CompileOptions::default()).unwrap())
            .unwrap();
    let rs_end = rasterize_rgba(
        &rs_asset,
        20,
        20,
        RenderOptions {
            time_ms: Some(1500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        rs_end[(10 * 20 + 10) * 4 + 3],
        0,
        "reverse finished steps(1, jump-start) must hold opacity 0"
    );

    // 2. Vector anim metadata with frame_count > 2048 roundtrips cleanly.
    let big_meta_asset = CompiledAsset {
        view_box: [0.0, 0.0, 10.0, 10.0],
        width: Some(10.0),
        height: Some(10.0),
        flags: AssetFlags(AssetFlags::ANIMATED),
        anim: Some(IrAnimHeader {
            spec: AnimationSpec::new(PlaybackMode::Loop { duration_ms: 1000.0 }, 5000),
            rest_anchor: RestAnchor::Start,
            loop_steady_offset_ms: 0,
            bleed_fraction: 0.0,
        }),
        payload: IrPayload::Vector(IrScene {
            root_children: 0..0,
            nodes: Vec::new(),
            gradients: Vec::new(),
            clip_paths: Vec::new(),
            masks: Vec::new(),
            tracks: Vec::new(),
            static_pose_time_ms: None,
            static_overrides: Vec::new(),
        }),
    };
    let bm_bytes = big_meta_asset.encode();
    let bm_decoded =
        CompiledAsset::decode(&bm_bytes).expect("vector anim header with frame_count=5000 must decode");
    assert_eq!(bm_decoded.anim.unwrap().spec.frame_count, 5000);

    // 3. Out-of-bounds clip_id / mask_id / gradient_id rejected during decode_scene.
    let bad_mask_scene = IrScene {
        root_children: 0..1,
        nodes: vec![IrNode::Shape(IrShape {
            geom: IrGeom::Rect {
                x: 0.0,
                y: 0.0,
                w: 10.0,
                h: 10.0,
                rx: 0.0,
                ry: 0.0,
            },
            fill: IrPaint::Solid(IrColor::rgba(255, 0, 0, 255)),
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
            transform: vecanim_ir::IDENTITY_TRANSFORM,
            opacity: 1.0,
            visible: true,
            clip_id: None,
            mask_id: Some(7),
        })],
        gradients: Vec::new(),
        clip_paths: Vec::new(),
        masks: Vec::new(),
        tracks: Vec::new(),
        static_pose_time_ms: None,
        static_overrides: Vec::new(),
    };
    let bad_mask_bytes = CompiledAsset {
        view_box: [0.0, 0.0, 10.0, 10.0],
        width: Some(10.0),
        height: Some(10.0),
        flags: AssetFlags(0),
        anim: None,
        payload: IrPayload::Vector(bad_mask_scene),
    }
    .encode();
    assert_eq!(CompiledAsset::decode(&bad_mask_bytes).unwrap_err(), IrError::InvalidRange);

    // 4. Inverted mask emit_svg with maskUnits=userSpaceOnUse + maskContentUnits=objectBoundingBox
    //    preserves thick stroke extending outside [0, 1] OBB.
    let inv_user_obb = IrScene {
        root_children: 0..1,
        nodes: vec![
            IrNode::Shape(IrShape {
                geom: IrGeom::Rect {
                    x: 40.0,
                    y: 40.0,
                    w: 20.0,
                    h: 20.0,
                    rx: 0.0,
                    ry: 0.0,
                },
                fill: IrPaint::None,
                fill_opacity: 1.0,
                fill_rule_evenodd: false,
                stroke: IrPaint::Solid(IrColor::rgba(255, 0, 0, 255)),
                stroke_opacity: 1.0,
                stroke_width: 40.0,
                stroke_linecap: IrLineCap::Butt,
                stroke_linejoin: IrLineJoin::Miter,
                stroke_miterlimit: 4.0,
                stroke_dasharray: Vec::new(),
                stroke_dashoffset: 0.0,
                paint_order_stroke_first: false,
                transform: vecanim_ir::IDENTITY_TRANSFORM,
                opacity: 1.0,
                visible: true,
                clip_id: None,
                mask_id: Some(0),
            }),
            IrNode::Shape(IrShape {
                geom: IrGeom::Rect {
                    x: 0.0,
                    y: 0.0,
                    w: 0.5,
                    h: 1.0,
                    rx: 0.0,
                    ry: 0.0,
                },
                fill: IrPaint::Solid(IrColor::rgba(255, 255, 255, 255)),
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
                transform: vecanim_ir::IDENTITY_TRANSFORM,
                opacity: 1.0,
                visible: true,
                clip_id: None,
                mask_id: None,
            }),
        ],
        gradients: Vec::new(),
        clip_paths: Vec::new(),
        masks: vec![IrMask {
            children: 1..2,
            alpha_mask: false,
            inverted: true,
            mask_units_user_space: true,
            content_units_user_space: false,
            bounds: Some([0.0, 0.0, 100.0, 100.0]),
        }],
        tracks: Vec::new(),
        static_pose_time_ms: None,
        static_overrides: Vec::new(),
    };
    let inv_uo_asset = CompiledAsset {
        view_box: [0.0, 0.0, 100.0, 100.0],
        width: Some(100.0),
        height: Some(100.0),
        flags: AssetFlags(0),
        anim: None,
        payload: IrPayload::Vector(inv_user_obb),
    };
    let inv_uo_svg = vecanim::emit_svg(&inv_uo_asset, RenderOptions::default());
    let tree = resvg::usvg::Tree::from_str(
        &inv_uo_svg,
        &resvg::usvg::Options::default(),
        &resvg::usvg::Resolvers::default(),
    )
    .unwrap();
    let mut pm = resvg::tiny_skia::Pixmap::new(100, 100).unwrap();
    resvg::render(&tree, resvg::tiny_skia::Transform::identity(), &mut pm.as_mut());
    let px = pm.pixel(70, 50).unwrap();
    assert!(
        px.red() > 200 && px.alpha() > 200,
        "stroke outside [0,1] OBB must stay visible at (70,50): {px:?} in {inv_uo_svg}"
    );

    // 5. Sub-50ms baked loop wraps at exact duration_ms (20ms), not clamped 50ms.
    let sub50_baked = CompiledAsset {
        view_box: [0.0, 0.0, 10.0, 10.0],
        width: Some(10.0),
        height: Some(10.0),
        flags: AssetFlags(AssetFlags::ANIMATED),
        anim: Some(IrAnimHeader {
            spec: AnimationSpec::new(PlaybackMode::Loop { duration_ms: 20.0 }, 2),
            rest_anchor: RestAnchor::Start,
            loop_steady_offset_ms: 0,
            bleed_fraction: 0.0,
        }),
        payload: IrPayload::BakedFrames {
            static_svg: r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="red"/></svg>"##.to_owned(),
            anim_frames: vec![
                (0, r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="red"/></svg>"##.to_owned()),
                (10, r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="blue"/></svg>"##.to_owned()),
            ],
        },
    };
    let s20 = vecanim::emit_svg(
        &sub50_baked,
        RenderOptions {
            time_ms: Some(20),
            ..Default::default()
        },
    );
    assert!(
        s20.contains("red"),
        "20ms baked loop at t=20ms must wrap to frame 0 (red), got: {s20}"
    );

    // 6. svg_lower regressions: translateX(50%), rotate(100grad), mask-image, gradient CSS transform, requiredExtensions.
    let pct_tf = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect width="40" height="40" fill="red" style="transform:translateX(50%)"/></svg>"##;
    let pct_asset = compile_svg(pct_tf, CompileOptions::default()).unwrap();
    assert!(
        matches!(pct_asset.payload, IrPayload::BakedFrames { .. }),
        "translateX(50%) must fall back to BakedFrames instead of silently dropping transform"
    );
    assert!(vecanim::emit_svg(&pct_asset, RenderOptions::default()).contains("translateX(50%)"));

    let grad_rot = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect width="40" height="10" fill="red" style="transform-origin:0px 0px;transform:rotate(100grad)"/></svg>"##;
    let gr_asset = compile_svg(grad_rot, CompileOptions::default()).unwrap();
    let gr_px = rasterize_rgba(&gr_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        gr_px[(5 * 100 + 25) * 4 + 3],
        0,
        "rotate(100grad) = 90deg must move rect off +X axis"
    );

    let mask_img_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect width="20" height="20" fill="red" style="mask-image:linear-gradient(transparent,transparent)"/></svg>"##;
    let mi_asset = compile_svg(mask_img_svg, CompileOptions::default()).unwrap();
    assert!(
        matches!(mi_asset.payload, IrPayload::BakedFrames { .. }),
        "mask-image must fall back to BakedFrames"
    );

    let grad_css_tf = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><defs><linearGradient id="g" style="transform:translate(1,0)"><stop offset="0" stop-color="red"/><stop offset="1" stop-color="blue"/></linearGradient></defs><rect width="100" height="100" fill="url(#g)"/></svg>"##;
    let gct_asset = compile_svg(grad_css_tf, CompileOptions::default()).unwrap();
    let gct_px = rasterize_rgba(&gct_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        &gct_px[(50 * 100 + 50) * 4..(50 * 100 + 50) * 4 + 4],
        &[255, 0, 0, 255],
        "CSS transform on linearGradient must shift start to x=1 -> solid red"
    );

    let req_ext_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect width="20" height="20" fill="red" requiredExtensions="http://example.com/ext"/></svg>"##;
    let re_asset = compile_svg(req_ext_svg, CompileOptions::default()).unwrap();
    let re_px = rasterize_rgba(&re_asset, 20, 20, RenderOptions::default()).unwrap();
    assert_eq!(re_px[(10 * 20 + 10) * 4 + 3], 0, "requiredExtensions element must be skipped");

    // 7. SMIL fixes: restart=whenNotActive cycle period, cyclic end="a.end", omitted dur, animated root width without viewBox.
    let wna_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 20"><circle cx="10" cy="10" r="5"><set id="a" attributeName="fill" to="red" begin="0s;a.end" dur="1s"/><animate attributeName="cx" from="10" to="90" begin="a.begin" dur="2s" restart="whenNotActive"/></circle></svg>"##;
    let wna_spec = vecanim_compiler::svg_anim::inspect_svg_animation(wna_svg).expect("wna animated");
    match wna_spec.mode {
        PlaybackMode::Loop { duration_ms } => {
            assert!((duration_ms - 2000.0).abs() <= 1.0, "expected 2000ms loop, got {duration_ms}")
        },
        other => panic!("expected Loop 2000ms, got {other:?}"),
    }

    let cyc_end_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect width="20" height="20"><set id="a" attributeName="fill" to="red" begin="0s;a.end+1s" dur="1s"/><set attributeName="opacity" to="0" begin="2.5s" end="a.end"/></rect></svg>"##;
    let ce_35 = vecanim_compiler::svg_anim::sample_svg_at(cyc_end_svg, 3.5, None);
    assert!(
        !ce_35.contains("opacity=\"0\"") && !ce_35.contains("opacity:0"),
        "end=a.end must terminate at 3s so visible at 3.5s: {ce_35}"
    );

    let omit_dur_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect width="20" height="20"><animate attributeName="opacity" values="0" end="2s"/></rect></svg>"##;
    assert!(
        vecanim_compiler::svg_anim::inspect_svg_animation(omit_dur_svg).is_some(),
        "omitted dur must default to indefinite"
    );
    let od_10 = vecanim_compiler::svg_anim::sample_svg_at(omit_dur_svg, 1.0, None);
    assert!(
        od_10.contains("opacity=\"0\""),
        "omitted dur with end=2s must apply opacity=0 at 1s: {od_10}"
    );

    let anim_root_w = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><set attributeName="width" to="200" dur="2s"/><rect x="0" y="0" width="20" height="20"/></svg>"##;
    let arw_10 = vecanim_compiler::svg_anim::sample_svg_at(anim_root_w, 1.0, None);
    assert!(
        arw_10.contains(r#"viewBox="0 0 200 100""#),
        "animated root width without viewBox must synthesize matching viewBox: {arw_10}"
    );

    // 8. 40-deep nested fill-box groups complete rapidly (polynomial, not 2^40 hang).
    let deep_fb = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><style>g{{transform-box:fill-box;transform:translateX(1px)}}#a{{animation:move 2s linear}}@keyframes move{{from{{transform:translateX(0%)}}to{{transform:translateX(100%)}}}}</style><g id="a">{}<rect width="10" height="10"/>{}</g></svg>"##,
        "<g>".repeat(40),
        "</g>".repeat(40),
    );
    let dfb_10 = vecanim_compiler::svg_anim::sample_svg_at(&deep_fb, 1.0, None);
    assert!(
        dfb_10.contains("translate("),
        "40-deep nested fill-box must evaluate cleanly: {dfb_10}"
    );

    // 9. animation-iteration-count: initial, <switch> first display:none child, descendant XML transform + transform-origin.
    let iter_init = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><style>rect{animation:fade 2s linear infinite forwards;animation-iteration-count:initial}@keyframes fade{from{opacity:0}to{opacity:1}}</style><rect width="20" height="20"/></svg>"##;
    let ii_25 = vecanim_compiler::svg_anim::sample_svg_at(iter_init, 2.5, None);
    assert!(
        ii_25.contains("opacity=\"1\"") || ii_25.contains("opacity:1"),
        "animation-iteration-count:initial must finish at 2s and hold 1 at 2.5s: {ii_25}"
    );

    let sw_none = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 300 100"><style>#a{transform-box:fill-box;animation:move 2s linear}@keyframes move{from{transform:translateX(0%)}to{transform:translateX(100%)}}</style><g id="a"><rect width="20" height="20"/><switch><rect display="none" width="10" height="10"/><rect width="200" height="20"/></switch></g></svg>"##;
    let swn_10 = vecanim_compiler::svg_anim::sample_svg_at(sw_none, 1.0, None);
    assert!(
        swn_10.contains("translate(10 0)"),
        "<switch> first matching display=none child must stop switch selection -> width 20 -> translate(10 0): {swn_10}"
    );

    let xml_tf_orig = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 400 100"><style>#a{transform-box:fill-box;animation:move 2s linear}@keyframes move{from{transform:translateX(0%)}to{transform:translateX(100%)}}</style><g id="a"><rect width="10" height="10"/><rect x="100" width="20" height="10" transform="scale(2)" style="transform-origin:100px 0px"/></g></svg>"##;
    let xto_10 = vecanim_compiler::svg_anim::sample_svg_at(xml_tf_orig, 1.0, None);
    assert!(
        xto_10.contains("translate(70 0)"),
        "descendant XML transform with transform-origin must yield parent fill-box width=140 -> translate(70 0): {xto_10}"
    );

    // 10. Narrow double-crossing visibility cubic-bezier, translateX/translate3d + rotate(360deg), stacked CSS opacity with omitted 0%.
    let narrow_vis = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><style>@keyframes show{from{visibility:hidden}to{visibility:visible}}rect{animation:show 10s cubic-bezier(0,.587,1,-.885) forwards}</style><rect width="20" height="20" fill="red"/></svg>"##;
    let nv_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(narrow_vis, CompileOptions::default()).unwrap()).unwrap();
    let nv_6043 = rasterize_rgba(
        &nv_asset,
        20,
        20,
        RenderOptions {
            time_ms: Some(6043),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        nv_6043[(10 * 20 + 10) * 4 + 3],
        0,
        "analytic extrema must detect narrow visibility dip at 6043ms"
    );

    let tf3d_spin = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><style>@keyframes spin{from{transform:translateX(0px) rotate(0deg)}to{transform:translate3d(10px,0px,0px) rotate(360deg)}}circle{transform-origin:50px 50px;animation:spin 2s linear forwards}</style><circle cx="70" cy="50" r="5" fill="red"/></svg>"##;
    let t3d_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(tf3d_spin, CompileOptions::default()).unwrap()).unwrap();
    let t3d_1000 = rasterize_rgba(
        &t3d_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(1000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        &t3d_1000[(50 * 100 + 35) * 4..(50 * 100 + 35) * 4 + 4],
        &[255, 0, 0, 255],
        "translateX/translate3d + rotate(360deg) at 1000ms must place circle at (35,50)"
    );
    assert_eq!(t3d_1000[(50 * 100 + 75) * 4 + 3], 0, "circle must not stay at (75,50)");

    let stacked_op = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><style>@keyframes hide{from{opacity:0}to{opacity:0}}@keyframes reveal{to{opacity:1}}rect{animation:hide 2s linear, reveal 2s linear}</style><rect width="20" height="20" fill="red" opacity="1"/></svg>"##;
    let so_asset =
        CompiledAsset::decode(&compile_svg_to_bytes(stacked_op, CompileOptions::default()).unwrap()).unwrap();
    assert!(
        matches!(so_asset.payload, IrPayload::BakedFrames { .. }),
        "stacked CSS opacity animation with omitted 0% must fall back to BakedFrames"
    );
    let so_svg = vecanim::emit_svg(
        &so_asset,
        RenderOptions {
            time_ms: Some(1000),
            ..Default::default()
        },
    );
    let so_tree = resvg::usvg::Tree::from_str(
        &so_svg,
        &resvg::usvg::Options::default(),
        &resvg::usvg::Resolvers::default(),
    )
    .unwrap();
    let mut so_pm = resvg::tiny_skia::Pixmap::new(20, 20).unwrap();
    resvg::render(&so_tree, resvg::tiny_skia::Transform::identity(), &mut so_pm.as_mut());
    let a = so_pm.pixel(10, 10).unwrap().alpha();
    assert!(
        (i32::from(a) - 128).abs() <= 16,
        "stacked CSS opacity animation with omitted 0% must interpolate from underlying 0 -> 1 (~128 alpha at 1s), got {a} in {so_svg}"
    );
}

#[test]
fn round30_full_review_p1_p2_regressions() {
    use vecanim_ir::{
        AnimationSpec, AssetFlags, CompiledAsset, IrAnimHeader, IrChannel, IrColor, IrDirection, IrError,
        IrGeom, IrKeyframe, IrLineCap, IrLineJoin, IrMask, IrNode, IrPaint, IrPayload, IrScene, IrSegEasing,
        IrShape, IrStaticOverride, IrStepPos, IrTrack, IrTrackTiming, IrTrackValue, PlaybackMode, RestAnchor,
    };

    // 1. Short-period Loop (25ms) samples [0, 13] ms instead of clamping to 50ms.
    let short_h = IrAnimHeader {
        spec: AnimationSpec::new(PlaybackMode::Loop { duration_ms: 25.0 }, 2),
        loop_steady_offset_ms: 0,
        rest_anchor: RestAnchor::Start,
        bleed_fraction: 0.0,
    };
    assert_eq!(short_h.sample_time_ms_for_frame(0, 2), 0);
    assert_eq!(short_h.sample_time_ms_for_frame(1, 2), 13);

    // 2. Reverse fractional repeat end with Steps(2, JumpNone) uses before-flag -> 0.0.
    let rev_frac_scene = IrScene {
        root_children: 0..1,
        nodes: vec![IrNode::Shape(IrShape {
            geom: IrGeom::Rect {
                x: 0.0,
                y: 0.0,
                w: 10.0,
                h: 10.0,
                rx: 0.0,
                ry: 0.0,
            },
            fill: IrPaint::Solid(IrColor::rgba(255, 0, 0, 255)),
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
            transform: vecanim_ir::IDENTITY_TRANSFORM,
            opacity: 1.0,
            visible: true,
            clip_id: None,
            mask_id: None,
        })],
        gradients: Vec::new(),
        clip_paths: Vec::new(),
        masks: Vec::new(),
        tracks: vec![IrTrack {
            target_node: 0,
            channel: IrChannel::Opacity,
            timing: IrTrackTiming {
                begin_ms: 0,
                dur_ms: 1000,
                cycle_period_ms: None,
                active_dur_ms: Some(500),
                fill_forwards: true,
                fill_backwards: false,
                open_start_closed_end: false,
                direction: IrDirection::Reverse,
            },
            keyframes: vec![
                IrKeyframe {
                    time_ms: 0,
                    easing: IrSegEasing::Steps(2, IrStepPos::JumpNone),
                    value: IrTrackValue::Scalar(0.0),
                },
                IrKeyframe {
                    time_ms: 1000,
                    easing: IrSegEasing::Linear,
                    value: IrTrackValue::Scalar(1.0),
                },
            ],
        }],
        static_pose_time_ms: None,
        static_overrides: Vec::new(),
    };
    let rf_eval = rev_frac_scene.eval_at([0.0, 0.0, 10.0, 10.0], 600);
    if let IrNode::Shape(s) = &rf_eval.nodes[0] {
        assert!(
            s.opacity < 0.01,
            "reverse fractional end at Steps(2,JumpNone) must hold 0.0, got {}",
            s.opacity
        );
    }

    // 3. Zero-duration hold track with finite active_dur_ms applies during [begin, begin + active_dur).
    let hold_timing = IrTrackTiming {
        begin_ms: 100,
        dur_ms: 0,
        cycle_period_ms: None,
        active_dur_ms: Some(500),
        fill_forwards: false,
        fill_backwards: false,
        open_start_closed_end: false,
        direction: IrDirection::Normal,
    };
    assert_eq!(vecanim_ir::eval_track_time(hold_timing, 300), Some(0));
    assert_eq!(vecanim_ir::eval_track_time(hold_timing, 600), None);

    // 4. Out-of-bounds static_overrides / tracks target_node rejected by decode.
    let bad_ov_scene = IrScene {
        root_children: 0..1,
        nodes: vec![IrNode::Shape(IrShape {
            geom: IrGeom::Rect {
                x: 0.0,
                y: 0.0,
                w: 10.0,
                h: 10.0,
                rx: 0.0,
                ry: 0.0,
            },
            fill: IrPaint::Solid(IrColor::rgba(255, 0, 0, 255)),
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
            transform: vecanim_ir::IDENTITY_TRANSFORM,
            opacity: 1.0,
            visible: true,
            clip_id: None,
            mask_id: None,
        })],
        gradients: Vec::new(),
        clip_paths: Vec::new(),
        masks: Vec::new(),
        tracks: Vec::new(),
        static_pose_time_ms: None,
        static_overrides: vec![IrStaticOverride {
            target_node: 1,
            channel: IrChannel::Opacity,
            value: IrTrackValue::Scalar(0.0),
        }],
    };
    let bad_ov_bytes = CompiledAsset {
        view_box: [0.0, 0.0, 10.0, 10.0],
        width: Some(10.0),
        height: Some(10.0),
        flags: AssetFlags(0),
        anim: None,
        payload: IrPayload::Vector(bad_ov_scene),
    }
    .encode();
    assert_eq!(CompiledAsset::decode(&bad_ov_bytes).unwrap_err(), IrError::InvalidRange);

    // 5. Inverted mask emit_svg covers translated target's local coordinate system [1000, 1100].
    let inv_local_scene = IrScene {
        root_children: 0..1,
        nodes: vec![
            IrNode::Shape(IrShape {
                geom: IrGeom::Rect {
                    x: 1000.0,
                    y: 0.0,
                    w: 100.0,
                    h: 100.0,
                    rx: 0.0,
                    ry: 0.0,
                },
                fill: IrPaint::Solid(IrColor::rgba(255, 0, 0, 255)),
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
                transform: [1.0, 0.0, 0.0, 1.0, -1000.0, 0.0],
                opacity: 1.0,
                visible: true,
                clip_id: None,
                mask_id: Some(0),
            }),
            IrNode::Shape(IrShape {
                geom: IrGeom::Rect {
                    x: 1000.0,
                    y: 0.0,
                    w: 50.0,
                    h: 100.0,
                    rx: 0.0,
                    ry: 0.0,
                },
                fill: IrPaint::Solid(IrColor::rgba(255, 255, 255, 255)),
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
                transform: vecanim_ir::IDENTITY_TRANSFORM,
                opacity: 1.0,
                visible: true,
                clip_id: None,
                mask_id: None,
            }),
        ],
        gradients: Vec::new(),
        clip_paths: Vec::new(),
        masks: vec![IrMask {
            children: 1..2,
            alpha_mask: true,
            inverted: true,
            mask_units_user_space: false,
            content_units_user_space: true,
            bounds: Some([0.0, 0.0, 1.0, 1.0]),
        }],
        tracks: Vec::new(),
        static_pose_time_ms: None,
        static_overrides: Vec::new(),
    };
    let il_svg = vecanim::emit_svg(
        &CompiledAsset {
            view_box: [0.0, 0.0, 100.0, 100.0],
            width: Some(100.0),
            height: Some(100.0),
            flags: AssetFlags(0),
            anim: None,
            payload: IrPayload::Vector(inv_local_scene),
        },
        RenderOptions::default(),
    );
    let il_tree = resvg::usvg::Tree::from_str(
        &il_svg,
        &resvg::usvg::Options::default(),
        &resvg::usvg::Resolvers::default(),
    )
    .unwrap();
    let mut il_pm = resvg::tiny_skia::Pixmap::new(100, 100).unwrap();
    resvg::render(&il_tree, resvg::tiny_skia::Transform::identity(), &mut il_pm.as_mut());
    assert_eq!(il_pm.pixel(25, 50).unwrap().alpha(), 0, "left half masked out");
    assert!(il_pm.pixel(75, 50).unwrap().red() > 200, "right half visible red: {il_svg}");

    // 6. replace_current_color_fast protects url(#paint:currentColor) and [fill=currentColor] selector.
    let url_cc = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><defs><linearGradient id="paint:currentColor"><stop stop-color="red"/></linearGradient></defs><rect width="20" height="20" fill="url(#paint:currentColor)"/></svg>"##;
    assert_eq!(vecanim::replace_current_color_fast(url_cc, Rgb::new(0, 0, 0)), url_cc);
    let sel_cc = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><style>[fill=currentColor]{fill:none;stroke:currentColor;stroke-width:4}</style><rect x="2" y="2" width="16" height="16" fill="currentColor"/></svg>"##;
    let sel_out = vecanim::replace_current_color_fast(sel_cc, Rgb::new(255, 0, 0));
    assert!(
        sel_out.contains(r#"fill="currentColor""#) && sel_out.contains(r##"color="#ff0000""##),
        "must preserve [fill=currentColor] match via root color attr: {sel_out}"
    );

    // 7. svg_lower: gradient cache per viewBox, translateX(3em), clipPath <use> shadow, mask-mode:alpha, systemLanguage.
    let grad_mask_vb = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><defs><linearGradient id="g" gradientUnits="userSpaceOnUse"><stop stop-color="red"/><stop offset="1" stop-color="blue"/></linearGradient><mask id="m" maskContentUnits="objectBoundingBox" mask-type="alpha"><rect width="1" height="1" fill="url(#g)"/></mask></defs><g mask="url(#m)"><rect width="100" height="100" fill="url(#g)"/></g></svg>"##;
    let gmv_asset = compile_svg(grad_mask_vb, CompileOptions::default()).unwrap();
    let gmv_px = rasterize_rgba(&gmv_asset, 100, 100, RenderOptions::default()).unwrap();
    let mid = &gmv_px[(50 * 100 + 50) * 4..(50 * 100 + 50) * 4 + 4];
    assert!(
        mid[0] > 80 && mid[2] > 80,
        "mid-x gradient must blend red+blue, not collapse to blue: {mid:?}"
    );

    let em_tf = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect width="30" height="100" font-size="20" style="transform:translateX(3em)"/></svg>"##;
    let et_asset = compile_svg(em_tf, CompileOptions::default()).unwrap();
    assert!(
        matches!(et_asset.payload, IrPayload::BakedFrames { .. }),
        "translateX(3em) must fall back cleanly instead of dropping"
    );

    let clip_use_shadow = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><style>#source rect{transform:scale(0.1)}</style><defs><g id="source"><rect id="box" width="100" height="100"/></g><clipPath id="c"><use href="#box"/></clipPath></defs><rect width="100" height="100" fill="red" clip-path="url(#c)"/></svg>"##;
    let cus_asset = compile_svg(clip_use_shadow, CompileOptions::default()).unwrap();
    let cus_px = rasterize_rgba(&cus_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        &cus_px[(50 * 100 + 50) * 4..(50 * 100 + 50) * 4 + 4],
        &[255, 0, 0, 255],
        "clipPath <use> must not match #source ancestor"
    );

    let mask_mode_alpha = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><defs><mask id="m"><rect width="20" height="20" fill="black"/></mask></defs><rect width="20" height="20" fill="red" mask="url(#m)" style="mask-mode:alpha"/></svg>"##;
    let mma_asset = compile_svg(mask_mode_alpha, CompileOptions::default()).unwrap();
    let mma_px = rasterize_rgba(&mma_asset, 20, 20, RenderOptions::default()).unwrap();
    assert_eq!(
        &mma_px[(10 * 20 + 10) * 4..(10 * 20 + 10) * 4 + 4],
        &[255, 0, 0, 255],
        "mask-mode:alpha must keep black mask opaque"
    );

    let sys_lang = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect width="20" height="20" fill="blue"/><rect width="20" height="20" fill="red" systemLanguage="fr"/></svg>"##;
    let sl_asset = compile_svg(sys_lang, CompileOptions::default()).unwrap();
    let sl_px = rasterize_rgba(&sl_asset, 20, 20, RenderOptions::default()).unwrap();
    assert_eq!(
        &sl_px[(10 * 20 + 10) * 4..(10 * 20 + 10) * 4 + 4],
        &[0, 0, 255, 255],
        "systemLanguage=fr must be skipped in default en locale"
    );

    // 8. svg_anim: accumulate=sum rotate loop period, cyclic end propagation, discarded xlink:href anim,
    //    nested <svg> from+by %, omitted dur + repeatDur, sheared rect stroke-box, discrete keyPoints,
    //    <switch> systemLanguage, stacked CSS transform, root viewBox + % geom, cubic extrema f64, invisible rect bleed.
    let acc_rot = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="-50 -50 100 100"><rect x="10" y="-5" width="30" height="10"><animateTransform attributeName="transform" type="rotate" from="0" to="90" dur="1s" repeatCount="indefinite" accumulate="sum"/></rect></svg>"##;
    let ar_spec = vecanim_compiler::svg_anim::inspect_svg_animation(acc_rot).unwrap();
    match ar_spec.mode {
        PlaybackMode::Loop { duration_ms } => {
            assert!((duration_ms - 4000.0).abs() <= 1.0, "expected 4000ms loop, got {duration_ms}")
        },
        other => panic!("expected 4000ms loop, got {other:?}"),
    }

    let cyc_prop = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect width="20" height="20"><set id="a" attributeName="fill" to="red" begin="0s;a.end" dur="1s"/><set id="b" attributeName="stroke" to="blue" begin="1.5s" dur="10s" end="a.begin"/><set attributeName="visibility" to="hidden" begin="b.end" dur="1s"/></rect></svg>"##;
    let cp_25 = vecanim_compiler::svg_anim::sample_svg_at(cyc_prop, 2.5, None);
    assert!(
        cp_25.contains("visibility=\"hidden\""),
        "b.end=2s must hide rect at 2.5s: {cp_25}"
    );

    let disc_ext = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 20 20"><rect id="r" width="20" height="20"/><g><discard begin="1s"/><set xlink:href="#r" attributeName="visibility" to="hidden" begin="2s" dur="2s"/></g></svg>"##;
    let de_25 = vecanim_compiler::svg_anim::sample_svg_at(disc_ext, 2.5, None);
    assert!(
        !de_25.contains("hidden"),
        "discarded subtree must not hide external #r: {de_25}"
    );

    let nested_by = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100"><svg x="10" width="20" height="20" viewBox="0 0 20 20"><rect width="20" height="20"/><animate attributeName="x" from="10px" by="50%" dur="1s" fill="freeze"/></svg></svg>"##;
    let nb_15 = vecanim_compiler::svg_anim::sample_svg_at(nested_by, 1.5, None);
    assert!(
        nb_15.contains(r#"x="110""#),
        "nested svg x by=50% must use parent viewBox 200 -> 110: {nb_15}"
    );

    let omit_dur_rd = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect width="20" height="20"><animate id="a" attributeName="opacity" from="1" to="0.5" repeatDur="2s"/><set attributeName="visibility" to="hidden" begin="a.end" dur="2s"/></rect></svg>"##;
    let odr_30 = vecanim_compiler::svg_anim::sample_svg_at(omit_dur_rd, 3.0, None);
    assert!(
        odr_30.contains("hidden"),
        "omitted dur + repeatDur=2s must trigger a.end=2s: {odr_30}"
    );

    let sheared_rect = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 500 150"><style>@keyframes move{from{transform:translateX(0%)}to{transform:translateX(200%)}}g{transform-box:stroke-box;animation:move 2s linear}</style><g><rect x="30" y="30" width="60" height="60" stroke="black" stroke-width="60" transform="matrix(1 0 1 1 0 0)"/></g></svg>"##;
    let sr_10 = vecanim_compiler::svg_anim::sample_svg_at(sheared_rect, 1.0, None);
    assert!(
        sr_10.contains("translate(240 0)"),
        "sheared rect stroke-box width=240 -> translate(240 0): {sr_10}"
    );

    let disc_kp = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 40"><style>@keyframes move{from{transform:translateX(0%)}to{transform:translateX(100%)}}g{transform-box:fill-box;animation:move 2s linear}</style><g><rect width="10" height="10"/><rect width="10" height="10"><animateMotion path="M0 0 L100 0" calcMode="discrete" keyTimes="0;0.5;1" keyPoints="0;0.5;1" dur="2s"/></rect></g></svg>"##;
    let dk_15 = vecanim_compiler::svg_anim::sample_svg_at(disc_kp, 1.5, None);
    assert!(
        dk_15.contains("translate(45 0)"),
        "discrete animateMotion with keyPoints=0.5 must place rect at x=50 -> translate(45 0): {dk_15}"
    );

    let sw_lang = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 40"><style>@keyframes move{from{transform:translateX(0%)}to{transform:translateX(100%)}}g{transform-box:fill-box;animation:move 2s linear}</style><g><switch><rect systemLanguage="fr" width="180" height="20"/><rect width="20" height="20"/></switch></g></svg>"##;
    let swl_10 = vecanim_compiler::svg_anim::sample_svg_at(sw_lang, 1.0, None);
    assert!(
        swl_10.contains("translate(10 0)"),
        "<switch> must skip systemLanguage=fr -> translate(10 0): {swl_10}"
    );

    let stacked_tf = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><style>@keyframes a{from{transform:translateX(0px)}to{transform:translateX(80px)}}@keyframes b{to{transform:translateX(20px)}}rect{animation:a 2s linear both, b 2s linear both}</style><rect width="10" height="10" fill="red"/></svg>"##;
    let stf_asset = compile_svg(stacked_tf, CompileOptions::default()).unwrap();
    assert!(matches!(stf_asset.payload, IrPayload::BakedFrames { .. }));
    let stf_10 = vecanim_compiler::svg_anim::sample_svg_at(stacked_tf, 1.0, None);
    assert!(
        stf_10.contains("translate(30 0)"),
        "stacked CSS transform at 1s must interpolate 40 -> 20 = 30px: {stf_10}"
    );

    let vb_pct = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100"><animate attributeName="viewBox" values="0 0 100 100;0 0 200 200" dur="2s" fill="freeze"/><circle cx="50%" cy="50%" r="5" fill="red"/></svg>"##;
    let vp_asset = compile_svg(vb_pct, CompileOptions::default()).unwrap();
    assert!(
        matches!(vp_asset.payload, IrPayload::BakedFrames { .. }),
        "animated root viewBox with % circle must fall back to BakedFrames"
    );

    let cubic_bleed = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 50"><path d="M0 0.1 C0 100 100 100 100 0.1 Z"><animate attributeName="opacity" values="1;0.5;1" dur="2s"/></path></svg>"##;
    let cb_asset = compile_svg(cubic_bleed, CompileOptions::default()).unwrap();
    assert!(
        cb_asset.anim.unwrap().bleed_fraction > 0.4,
        "near-quadratic cubic extrema must compute bleed > 0.4"
    );

    let invis_bleed = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect x="-50" width="200" height="100" fill="none"/><circle cx="50" cy="50" r="40"><animate attributeName="opacity" values="1;0.5;1" dur="2s"/></circle></svg>"##;
    let ib_asset = compile_svg(invis_bleed, CompileOptions::default()).unwrap();
    assert_eq!(
        ib_asset.anim.unwrap().bleed_fraction,
        0.0,
        "fill=none unstroked rect must not inflate bleed"
    );
}

#[test]
fn round31_full_review_p1_p2_regressions() {
    use vecanim::{RenderOptions, Rgb, rasterize_rgba};
    use vecanim_compiler::{CompileOptions, compile_svg};
    use vecanim_ir::{
        AnimationSpec, CompiledAsset, IrDirection, IrPayload, IrTrackTiming, PlaybackMode, PlaybackOptions,
        RepeatMode, clip_playback_spec, eval_track_time,
    };

    // 1. IrChannel::ViewBox sentinel target_node = u32::MAX survives VA01 encode/decode roundtrip.
    let anim_vb = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40" viewBox="0 0 40 40"><animate attributeName="viewBox" values="0 0 40 40;20 0 40 40" dur="1s" fill="freeze"/><rect x="20" width="20" height="40" fill="red"/></svg>"##;
    let vb_asset = compile_svg(anim_vb, CompileOptions::default()).unwrap();
    assert!(
        matches!(vb_asset.payload, IrPayload::Vector(_)),
        "expected Vector for animated viewBox"
    );
    let vb_bytes = vb_asset.encode();
    let vb_dec =
        CompiledAsset::decode(&vb_bytes).expect("decode animated viewBox must allow target_node == u32::MAX");
    let vb_end = rasterize_rgba(
        &vb_dec,
        40,
        40,
        RenderOptions {
            time_ms: Some(1000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        &vb_end[(20 * 40 + 5) * 4..(20 * 40 + 5) * 4 + 4],
        &[255, 0, 0, 255],
        "viewBox shifted to x=20 must show red at left"
    );

    // 2. IrTrackTiming dur_ms == 0 with open_start_closed_end: true activates on (begin, begin + active_dur].
    let zero_dur_timing = IrTrackTiming {
        begin_ms: 1000,
        dur_ms: 0,
        active_dur_ms: Some(500),
        cycle_period_ms: None,
        direction: IrDirection::Normal,
        fill_forwards: false,
        fill_backwards: false,
        open_start_closed_end: true,
    };
    assert!(
        eval_track_time(zero_dur_timing, 1000).is_none(),
        "open_start_closed_end must not activate at exact begin"
    );
    assert_eq!(
        eval_track_time(zero_dur_timing, 1200),
        Some(0),
        "open_start_closed_end dur==0 must activate inside (1000, 1500]"
    );
    assert_eq!(
        eval_track_time(zero_dur_timing, 1500),
        Some(0),
        "open_start_closed_end dur==0 must activate at closed end 1500"
    );
    assert!(eval_track_time(zero_dur_timing, 1501).is_none(), "must deactivate after 1500");

    // 3. clip_playback_spec preserves Phased when untrimmed with RepeatMode::Auto.
    let phased = AnimationSpec::new(
        PlaybackMode::Phased {
            forward_ms: 400.0,
            reverse_ms: 200.0,
            forward_count: 10,
        },
        15,
    );
    let (clipped, _) = clip_playback_spec(
        phased,
        PlaybackOptions {
            speed: 2.0,
            repeat: RepeatMode::Auto,
            ..Default::default()
        },
    );
    match clipped.mode {
        PlaybackMode::Phased {
            forward_ms,
            reverse_ms,
            forward_count,
        } => {
            assert!(
                (forward_ms - 200.0).abs() < 1e-3 && (reverse_ms - 100.0).abs() < 1e-3 && forward_count == 10
            );
        },
        other => panic!("expected Phased to be preserved, got {other:?}"),
    }

    // 4. Runtime replace_current_color_fast handles whitespace around `=` in root `color = "..."` and existing `style="..."` without `color`.
    let ws_color = r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10" color = "black"><style>[fill=currentColor]{stroke:currentColor}</style><rect width="10" height="10" fill="currentColor"/></svg>"##;
    let rec_ws = vecanim::replace_current_color_fast(ws_color, Rgb::new(255, 0, 0));
    assert!(
        rec_ws.contains(r##"color = "#ff0000""##) || rec_ws.contains(r##"color="#ff0000""##),
        "must update root color in place: {rec_ws}"
    );
    assert!(!rec_ws.contains("black"), "must replace black in root color: {rec_ws}");
    let root_style = r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10" style="display:block"><style>[fill=currentColor]{stroke:currentColor}</style><rect width="10" height="10" fill="currentColor"/></svg>"##;
    let rec_rs = vecanim::replace_current_color_fast(root_style, Rgb::new(0, 255, 0));
    assert!(
        rec_rs.contains("color:#00ff00"),
        "must inject color:#00ff00 into root style without color: {rec_rs}"
    );

    // 5. svg_lower: clipPath & mask cache keyed per viewBox, CSS skew(), root mask-image fallback, supported requiredFeatures.
    let clip_vb = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><defs><clipPath id="c"><rect width="50%" height="100%"/></clipPath><mask id="m" maskContentUnits="objectBoundingBox" mask-type="alpha"><rect width="1" height="1" clip-path="url(#c)" fill="white"/></mask></defs><g mask="url(#m)"><rect width="100" height="100" fill="red" clip-path="url(#c)"/></g></svg>"##;
    let cv_asset = compile_svg(clip_vb, CompileOptions::default()).unwrap();
    let cv_px = rasterize_rgba(&cv_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        &cv_px[(50 * 100 + 25) * 4..(50 * 100 + 25) * 4 + 4],
        &[255, 0, 0, 255],
        "clipPath cached per viewBox must keep x=25 visible"
    );

    let skew_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect x="10" y="10" width="20" height="20" fill="red" style="transform:skew(45deg, 0deg)"/></svg>"##;
    let sk_asset = compile_svg(skew_svg, CompileOptions::default()).unwrap();
    assert!(
        matches!(sk_asset.payload, IrPayload::Vector(_)),
        "CSS skew() should lower to Vector"
    );

    let root_mi = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" style="mask-image:linear-gradient(black,transparent)"><rect width="20" height="20" fill="red"/></svg>"##;
    let rmi_asset = compile_svg(root_mi, CompileOptions::default()).unwrap();
    assert!(
        matches!(rmi_asset.payload, IrPayload::BakedFrames { .. }),
        "root mask-image must fall back to BakedFrames"
    );

    let req_feat = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect width="20" height="20" fill="red" requiredFeatures="http://www.w3.org/TR/SVG11/feature#Shape"/></svg>"##;
    let rf_asset = compile_svg(req_feat, CompileOptions::default()).unwrap();
    let rf_px = rasterize_rgba(&rf_asset, 20, 20, RenderOptions::default()).unwrap();
    assert_eq!(
        &rf_px[(10 * 20 + 10) * 4..(10 * 20 + 10) * 4 + 4],
        &[255, 0, 0, 255],
        "standard SVG11 feature#Shape must render"
    );

    // 6. svg_anim: non-cyclic instance on cyclic node not expanded in end=, whenNotActive end= truncation,
    //    animated transform-origin, 5deg accumulate rotate, IntroLoop delay coverage, animation-play-state: inherit,
    //    requiredExtensions outside <switch>, <use stroke-width=initial>, singular matrix discrete, % stroke-width & fill-opacity=0 bleed.
    let non_cyc_end = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect width="20" height="20"><set id="a" attributeName="x" to="0" begin="0s;a.end+1s" dur="1s"/><set id="b" attributeName="y" to="0" begin="0.5s;a.begin" dur="0.2s"/><set attributeName="fill" to="red" begin="1.2s" dur="10s" end="b.begin"/></rect></svg>"##;
    let nce_17 = vecanim_compiler::svg_anim::sample_svg_at(non_cyc_end, 1.7, None);
    assert!(
        nce_17.contains("fill=\"red\""),
        "non-cyclic 0.5s on b must not repeat at 2.5s or truncate 1.7s: {nce_17}"
    );

    let wna_end = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect width="20" height="20"><set id="a" attributeName="x" to="0" begin="0s;a.end" dur="1s"/><set id="b" attributeName="fill" to="red" begin="a.begin" dur="5s" end="a.end" restart="whenNotActive"/></rect></svg>"##;
    let wna_15 = vecanim_compiler::svg_anim::sample_svg_at(wna_end, 1.5, None);
    assert!(
        wna_15.contains("fill=\"red\""),
        "whenNotActive truncated by end=a.end must restart every 1s: {wna_15}"
    );

    let anim_origin = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><style>@keyframes k{from{transform-origin:0px 0px;transform:rotate(0deg)}to{transform-origin:100px 0px;transform:rotate(180deg)}}rect{animation:k 2s linear both}</style><rect width="10" height="10" fill="red"/></svg>"##;
    let ao_10 = vecanim_compiler::svg_anim::sample_svg_at(anim_origin, 1.0, None);
    assert!(
        ao_10.contains("translate(50 0)"),
        "animated transform-origin at 1s must pivot at (50, 0): {ao_10}"
    );

    let acc5 = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="-50 -50 100 100"><rect x="10" y="-5" width="30" height="10"><animateTransform attributeName="transform" type="rotate" from="0" to="5" dur="0.1s" repeatCount="indefinite" accumulate="sum"/></rect></svg>"##;
    let acc5_spec = vecanim_compiler::svg_anim::inspect_svg_animation(acc5).unwrap();
    match acc5_spec.mode {
        PlaybackMode::Loop { duration_ms } => assert!(
            (duration_ms - 7200.0).abs() <= 2.0,
            "5deg * 72 = 360deg -> 7200ms, got {duration_ms}"
        ),
        other => panic!("expected 7200ms loop, got {other:?}"),
    }

    let delayed_intro = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect width="20" height="20"><animate attributeName="opacity" from="0" to="1" dur="1s" fill="freeze"/><animateTransform attributeName="transform" type="rotate" from="0" to="360" begin="4s" dur="1s" repeatCount="indefinite"/></rect></svg>"##;
    let di_spec = vecanim_compiler::svg_anim::inspect_svg_animation(delayed_intro).unwrap();
    match di_spec.mode {
        PlaybackMode::IntroLoop { intro_ms, .. } => assert!(
            intro_ms >= 3999.0,
            "IntroLoop intro_ms must cover delayed loop start 4000ms, got {intro_ms}"
        ),
        other => panic!("expected IntroLoop, got {other:?}"),
    }

    let play_inh = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><style>@keyframes m{from{opacity:0}to{opacity:1}}g{animation-play-state:paused}rect{animation:m 2s linear both;animation-play-state:inherit}</style><g><rect width="20" height="20"/></g></svg>"##;
    let pi_10 = vecanim_compiler::svg_anim::sample_svg_at(play_inh, 1.0, None);
    assert!(
        pi_10.contains("opacity=\"0\""),
        "animation-play-state:inherit from paused parent must hold at t=0: {pi_10}"
    );

    let req_ext_ref = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 40"><style>@keyframes move{from{transform:translateX(0%)}to{transform:translateX(100%)}}g{transform-box:fill-box;animation:move 2s linear}</style><g><rect requiredExtensions="http://example.com/ext" width="180" height="20"/><rect width="20" height="20"/></g></svg>"##;
    let rer_10 = vecanim_compiler::svg_anim::sample_svg_at(req_ext_ref, 1.0, None);
    assert!(
        rer_10.contains("translate(10 0)"),
        "requiredExtensions rect outside <switch> must be skipped in fill-box: {rer_10}"
    );

    let use_sw_init = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 200"><style>@keyframes move{from{transform:translateX(0%)}to{transform:translateX(100%)}}use{transform-box:stroke-box;animation:move 2s linear}</style><defs stroke="black" stroke-width="80"><rect id="r" x="50" y="50" width="20" height="20"/></defs><use href="#r" stroke="black" stroke-width="initial"/></svg>"##;
    let usi_10 = vecanim_compiler::svg_anim::sample_svg_at(use_sw_init, 1.0, None);
    assert!(
        usi_10.contains("translate(10.5 0)"),
        "<use stroke-width=initial> must reset to 1 (width 21 -> 10.5), not inherit 80 from <defs>: {usi_10}"
    );

    let singular_mat = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><style>@keyframes m{from{transform:matrix(0,0,0,0,0,0)}to{transform:matrix(1,0,0,1,20,0)}}rect{animation:m 2s linear both}</style><rect width="10" height="10" fill="red"/></svg>"##;
    let sm_04 = vecanim_compiler::svg_anim::sample_svg_at(singular_mat, 0.4, None);
    assert!(
        sm_04.contains("matrix(0 0 0 0 0 0)") || sm_04.contains("matrix(0,0,0,0,0,0)"),
        "singular matrix must interpolate discretely before t=0.5: {sm_04}"
    );

    let fo_zero_bleed = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect x="-50" width="200" height="100" fill="red" fill-opacity="0"/><circle cx="50" cy="50" r="40"><animate attributeName="opacity" values="1;0.5;1" dur="2s"/></circle></svg>"##;
    let fzb_asset = compile_svg(fo_zero_bleed, CompileOptions::default()).unwrap();
    assert_eq!(
        fzb_asset.anim.unwrap().bleed_fraction,
        0.0,
        "fill-opacity=0 unstroked rect must not inflate bleed"
    );

    let pct_sw_bleed = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect x="10" y="10" width="80" height="80" fill="none" stroke="red" stroke-width="50%"><animate attributeName="opacity" values="1;0.5;1" dur="2s"/></rect></svg>"##;
    let psb_asset = compile_svg(pct_sw_bleed, CompileOptions::default()).unwrap();
    assert!(
        psb_asset.anim.unwrap().bleed_fraction > 0.1,
        "50% stroke-width on 80x80 rect in 100x100 viewBox must compute positive bleed"
    );
}

#[test]
fn round32_full_review_p1_p2_regressions() {
    use vecanim::{RenderOptions, Rgb, rasterize_rgba};
    use vecanim_compiler::{CompileOptions, compile_svg};
    use vecanim_ir::{AnimationSpec, IrAnimHeader, IrPayload, PlaybackMode, RestAnchor};

    // 1. Short Phased / IntroLoop (< 50ms) sample_time_ms_for_frame preserves exact authored phase timestamps.
    let short_phased = IrAnimHeader {
        spec: AnimationSpec::new(
            PlaybackMode::Phased {
                forward_ms: 20.0,
                reverse_ms: 60.0,
                forward_count: 2,
            },
            4,
        ),
        loop_steady_offset_ms: 0,
        rest_anchor: RestAnchor::Start,
        bleed_fraction: 0.0,
    };
    let times = [0, 1, 2, 3].map(|i| short_phased.sample_time_ms_for_frame(i, 4));
    assert_eq!(times, [0, 20, 50, 80], "short Phased must not clamp forward_ms to 50ms");

    // 2. replace_current_color_fast: root `style="color:black"` + `[fill=currentColor]` selector, and `<image href="data:image/svg+xml,...fill='currentColor'...">`.
    let root_col_sel = r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32" style="color:black"><style>[fill=currentColor]{display:none}</style><rect width="32" height="32" fill="currentColor"/></svg>"##;
    let rcs_out = vecanim::replace_current_color_fast(root_col_sel, Rgb::new(255, 0, 0));
    assert!(
        rcs_out.contains(r#"fill="currentColor""#) && rcs_out.contains("color:#ff0000"),
        "must override root inline style color without mutating [fill=currentColor]: {rcs_out}"
    );

    let img_data = r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><image width="32" height="32" href="data:image/svg+xml,%3Csvg%20xmlns='http://www.w3.org/2000/svg'%20width='32'%20height='32'%3E%3Crect%20width='32'%20height='32'%20fill='currentColor'/%3E%3C/svg%3E"/></svg>"##;
    assert_eq!(
        vecanim::replace_current_color_fast(img_data, Rgb::new(255, 0, 0)),
        img_data,
        "must not mutate currentColor inside href data URI"
    );

    // 3. svg_lower: transform calc() falls back to BakedFrames, mask-image:none cancels mask attr, non-zero viewBox origin absolute transform-origin.
    let tf_calc = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect x="-40" width="40" height="100" style="transform:translateX(calc(50px - 10px))"/></svg>"##;
    let tc_asset = compile_svg(tf_calc, CompileOptions::default()).unwrap();
    assert!(
        matches!(tc_asset.payload, IrPayload::BakedFrames { .. }),
        "CSS transform calc() must fall back to BakedFrames instead of dropping transform"
    );

    let mask_none = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><defs><mask id="m" mask-type="alpha"><rect width="20" height="100" fill="white"/></mask></defs><rect width="100" height="100" fill="red" mask="url(#m)" style="mask-image:none"/></svg>"##;
    let mn_asset = compile_svg(mask_none, CompileOptions::default()).unwrap();
    let mn_px = rasterize_rgba(&mn_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        &mn_px[(50 * 100 + 80) * 4..(50 * 100 + 80) * 4 + 4],
        &[255, 0, 0, 255],
        "mask-image:none must cancel mask presentation attribute"
    );

    let nz_vb_orig = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="100 100 100 100"><rect x="110" y="110" width="30" height="30" fill="red" style="transform:rotate(180deg);transform-origin:50px 50px"/></svg>"##;
    let nvo_asset = compile_svg(nz_vb_orig, CompileOptions::default()).unwrap();
    let nvo_px = rasterize_rgba(&nvo_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        &nvo_px[(75 * 100 + 75) * 4..(75 * 100 + 75) * 4 + 4],
        &[255, 0, 0, 255],
        "transform-origin:50px 50px in viewBox 100 100 100 100 must pivot at (150,150)"
    );

    // 4. svg_anim: accumulate=sum dashoffset period, exhausted end=1s, OBB gradient by=50%,
    //    transform-origin-only animation, sample_svg_frames(1), discrete arc motion, animation:inherit,
    //    child implicit from inheriting animated parent stroke-width, SMIL rotate transform-origin,
    //    tiny scale formatting, bare trailing M0 0 bleed.
    let acc_dash = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 10"><path d="M0 5H100" stroke="black" stroke-width="6" stroke-dasharray="20 20"><animate attributeName="stroke-dashoffset" from="0" to="10" dur="1s" repeatCount="indefinite" accumulate="sum"/></path></svg>"##;
    match vecanim_compiler::svg_anim::inspect_svg_animation(acc_dash)
        .unwrap()
        .mode
    {
        PlaybackMode::Loop { duration_ms } => assert!(
            (duration_ms - 4000.0).abs() <= 2.0,
            "dash period 40 / step 10 -> 4000ms loop, got {duration_ms}"
        ),
        other => panic!("expected 4000ms loop, got {other:?}"),
    }

    let exh_end = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect width="20" height="20"><set attributeName="opacity" to="0" begin="0s;2s" end="1s" dur="5s"/></rect></svg>"##;
    let ee_25 = vecanim_compiler::svg_anim::sample_svg_at(exh_end, 2.5, None);
    assert!(
        !ee_25.contains("opacity=\"0\""),
        "exhausted finite end=1s must not start second begin=2s: {ee_25}"
    );

    let obb_grad_by = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><defs><linearGradient id="g" x1="0" x2="0.2"><stop stop-color="red"/><stop offset="1" stop-color="blue"/><animate attributeName="x2" from="0.2" by="50%" dur="1s" fill="freeze"/></linearGradient></defs><rect width="100" height="100" fill="url(#g)"/></svg>"##;
    let ogb_15 = vecanim_compiler::svg_anim::sample_svg_at(obb_grad_by, 1.5, None);
    assert!(
        ogb_15.contains(r#"x2="0.7""#),
        "OBB linearGradient by=50% must add 0.5 -> 0.7: {ogb_15}"
    );

    let orig_only = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><style>@keyframes pivot{from{transform-origin:0px 0px}to{transform-origin:100px 100px}}</style><rect x="10" y="10" width="20" height="20" transform="rotate(180)" style="animation:pivot 2s linear forwards"/></svg>"##;
    let oo_10 = vecanim_compiler::svg_anim::sample_svg_at(orig_only, 1.0, None);
    assert!(
        oo_10.contains("translate(50 50)"),
        "transform-origin-only animation must wrap static rotate(180) around (50,50): {oo_10}"
    );

    let one_frame_svg = r##"<svg xmlns="http://www.w3.org/2000/svg"><rect width="10" height="10"><animate attributeName="opacity" from="0" to="1" dur="1s" fill="freeze"/></rect></svg>"##;
    assert_eq!(vecanim_compiler::svg_anim::sample_svg_frames(one_frame_svg, 1, None).len(), 1);
    assert_eq!(vecanim_compiler::svg_anim::sample_svg_frames(one_frame_svg, 0, None).len(), 0);

    let disc_arc = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 80"><circle r="5"><animateMotion dur="2s" calcMode="discrete" path="M10 60 A50 50 0 0 1 110 60"/></circle></svg>"##;
    let da_08 = vecanim_compiler::svg_anim::sample_svg_at(disc_arc, 0.8, None);
    assert!(
        da_08.contains("translate(10 60)"),
        "discrete arc motion at 0.8s must stay at start (10,60): {da_08}"
    );

    let anim_inh = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 30"><style>@keyframes move{from{transform:translateX(0px)}to{transform:translateX(60px)}}g{animation:move 2s linear}rect{animation:inherit}</style><g><rect width="20" height="20"/></g></svg>"##;
    let ai_10 = vecanim_compiler::svg_anim::sample_svg_at(anim_inh, 1.0, None);
    assert_eq!(
        ai_10.matches("translate(30 0)").count(),
        2,
        "animation:inherit must apply move to both <g> and <rect>: {ai_10}"
    );

    let child_sw_inh = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100"><style>@keyframes wide{from,to{stroke-width:40}}@keyframes hold{to{stroke-width:40}}</style><g style="transform-box:stroke-box;transform:translateX(100%)"><g stroke="black" stroke-width="0" style="animation:wide 2s linear"><rect x="30" y="30" width="40" height="40" style="animation:hold 2s linear"/></g></g></svg>"##;
    let csi_10 = vecanim_compiler::svg_anim::sample_svg_at(child_sw_inh, 1.0, None);
    assert!(
        csi_10.contains("stroke-width=\"40\"") || csi_10.contains("stroke-width:40"),
        "child implicit from must inherit parent animated stroke-width=40: {csi_10}"
    );

    let smil_orig = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect x="65" y="45" width="10" height="10" fill="red" transform-origin="50 50"><animateTransform attributeName="transform" type="rotate" from="0" to="180" dur="2s" fill="freeze"/></rect></svg>"##;
    let so_asset = compile_svg(smil_orig, CompileOptions::default()).unwrap();
    let so_1000 = rasterize_rgba(
        &so_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(1000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        &so_1000[(70 * 100 + 50) * 4..(70 * 100 + 50) * 4 + 4],
        &[255, 0, 0, 255],
        "SMIL rotate with transform-origin=50 50 must place rect center at (50,70)"
    );

    let tiny_scale = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1"><style>@keyframes grow{from{transform:scale(0.0002)}to{transform:scale(0.0004) translateX(0px)}}rect{animation:grow 2s linear infinite}</style><rect width="2000" height="2000"/></svg>"##;
    let ts_10 = vecanim_compiler::svg_anim::sample_svg_at(tiny_scale, 1.0, None);
    assert!(
        (ts_10.contains("0.0003") || ts_10.contains("0.0002999")) && !ts_10.contains("scale(0)"),
        "tiny scale 0.0003 must not round to 0: {ts_10}"
    );

    let bare_m = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="100 100 24 24"><path d="M102 102h20v20h-20z M0 0"><animate attributeName="opacity" values="0.5;1;0.5" dur="2s" repeatCount="indefinite"/></path></svg>"##;
    let bm_asset = compile_svg(bare_m, CompileOptions::default()).unwrap();
    assert_eq!(
        bm_asset.anim.unwrap().bleed_fraction,
        0.0,
        "bare trailing M0 0 must not inflate bleed_fraction"
    );
}

#[test]
fn round33_full_review_p1_p2_regressions() {
    use vecanim_ir::{
        AssetFlags, AssetRef, CompiledAsset, IDENTITY_TRANSFORM, IrChannel, IrColor, IrDirection, IrError,
        IrGeom, IrKeyframe, IrLineCap, IrLineJoin, IrNode, IrPaint, IrPayload, IrScene, IrSegEasing, IrShape,
        IrStaticOverride, IrTrack, IrTrackTiming, IrTrackValue,
    };

    // 1. Decoder & AssetRef reject keyframes with `time_ms > timing.dur_ms` AND `ViewBox` on non-root target_node.
    let bad_kf_asset = CompiledAsset {
        flags: AssetFlags::default(),
        view_box: [0.0, 0.0, 24.0, 24.0],
        width: Some(24.0),
        height: Some(24.0),
        anim: None,
        payload: IrPayload::Vector(IrScene {
            gradients: Vec::new(),
            clip_paths: Vec::new(),
            masks: Vec::new(),
            nodes: Vec::new(),
            root_children: 0..0,
            static_pose_time_ms: None,
            static_overrides: Vec::new(),
            tracks: vec![IrTrack {
                target_node: u32::MAX,
                channel: IrChannel::ViewBox,
                timing: IrTrackTiming {
                    begin_ms: 0,
                    dur_ms: 1000,
                    active_dur_ms: Some(1000),
                    cycle_period_ms: None,
                    fill_forwards: true,
                    fill_backwards: false,
                    open_start_closed_end: false,
                    direction: IrDirection::Normal,
                },
                keyframes: vec![
                    IrKeyframe {
                        time_ms: 0,
                        easing: IrSegEasing::Linear,
                        value: IrTrackValue::Vec4([0.0, 0.0, 24.0, 24.0]),
                    },
                    IrKeyframe {
                        time_ms: 2000,
                        easing: IrSegEasing::Linear,
                        value: IrTrackValue::Vec4([48.0, 0.0, 24.0, 24.0]),
                    },
                ],
            }],
        }),
    };
    let bad_kf_bytes = bad_kf_asset.encode();
    assert_eq!(CompiledAsset::decode(&bad_kf_bytes), Err(IrError::InvalidRange));
    assert_eq!(AssetRef::parse(&bad_kf_bytes).unwrap_err(), IrError::InvalidRange);

    let bad_vb_asset = CompiledAsset {
        flags: AssetFlags::default(),
        view_box: [0.0, 0.0, 24.0, 24.0],
        width: Some(24.0),
        height: Some(24.0),
        anim: None,
        payload: IrPayload::Vector(IrScene {
            gradients: Vec::new(),
            clip_paths: Vec::new(),
            masks: Vec::new(),
            nodes: vec![IrNode::Shape(IrShape {
                geom: IrGeom::Rect {
                    x: 0.0,
                    y: 0.0,
                    w: 24.0,
                    h: 24.0,
                    rx: 0.0,
                    ry: 0.0,
                },
                fill: IrPaint::Solid(IrColor::rgba(255, 0, 0, 255)),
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
            })],
            root_children: 0..1,
            static_pose_time_ms: None,
            static_overrides: vec![IrStaticOverride {
                target_node: 0,
                channel: IrChannel::ViewBox,
                value: IrTrackValue::Vec4([100.0, 100.0, 24.0, 24.0]),
            }],
            tracks: Vec::new(),
        }),
    };
    let bad_vb_bytes = bad_vb_asset.encode();
    assert_eq!(CompiledAsset::decode(&bad_vb_bytes), Err(IrError::InvalidRange));
    assert_eq!(AssetRef::parse(&bad_vb_bytes).unwrap_err(), IrError::InvalidRange);

    // 2. Runtime `replace_current_color_fast`: nested `@media` attr selector, `[style=...]` preservation, `@keyframes currentColor`.
    let nested_sel = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><style>@media all { rect[fill=currentColor] { opacity: 0 } }</style><rect width="64" height="64" fill="currentColor"/></svg>"##;
    let ns_out = vecanim::replace_current_color_fast(nested_sel, Rgb::new(0, 0, 255));
    assert!(
        ns_out.contains(r#"fill="currentColor""#) && ns_out.contains(r##"color="#0000ff""##),
        "nested @media [fill=currentColor] must inject root color: {ns_out}"
    );

    let style_sel = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" style="fill:currentColor"><style>svg[style="fill:currentColor"] rect { opacity: 0 }</style><rect width="64" height="64"/></svg>"##;
    let ss_out = vecanim::replace_current_color_fast(style_sel, Rgb::new(0, 0, 255));
    assert!(
        ss_out.contains(r#"style="fill:currentColor""#) && ss_out.contains(r##"color="#0000ff""##),
        "[style=...] must preserve root style attr and inject color attr: {ss_out}"
    );

    let kf_cc = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><style>@keyframes currentColor { from { opacity: 0 } to { opacity: 1 } } rect { opacity: 0; animation: currentColor 1s infinite; }</style><rect width="64" height="64" fill="currentColor"/></svg>"##;
    let kfc_out = vecanim::replace_current_color_fast(kf_cc, Rgb::new(0, 0, 255));
    assert!(
        kfc_out.contains("@keyframes currentColor") && kfc_out.contains("animation: currentColor"),
        "must preserve @keyframes/animation name currentColor: {kfc_out}"
    );
    assert!(
        kfc_out.contains(r##"fill="#0000ff""##),
        "must still recolor fill=currentColor: {kfc_out}"
    );

    // 3. svg_lower: `mask` shorthand resets `mask-mode`, `color-interpolation="linearRGB"` falls back, `rem` font-size, `all:initial`.
    let mask_reset = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><defs><mask id="m"><rect width="100" height="100" fill="black"/></mask></defs><rect width="100" height="100" fill="red" style="mask-mode:alpha;mask:url(#m)"/></svg>"##;
    let mr_asset = compile_svg(mask_reset, CompileOptions::default()).unwrap();
    let mr_px = rasterize_rgba(&mr_asset, 20, 20, RenderOptions::default()).unwrap();
    assert_eq!(
        mr_px[(10 * 20 + 10) * 4 + 3],
        0,
        "mask shorthand must reset mask-mode:alpha to match-source luminance (black -> transparent)"
    );

    let lin_rgb = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><defs><linearGradient id="g" color-interpolation="linearRGB"><stop offset="0" stop-color="red"/><stop offset="1" stop-color="blue"/></linearGradient></defs><rect width="100" height="100" fill="url(#g)"/></svg>"##;
    let lr_asset = compile_svg(lin_rgb, CompileOptions::default()).unwrap();
    assert!(
        matches!(lr_asset.payload, IrPayload::BakedFrames { .. }),
        "linearRGB gradient must fall back to BakedFrames"
    );

    let rem_fs = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" font-size="10px"><rect width="1em" height="100" style="font-size:4rem" fill="red"/></svg>"##;
    let rf_asset = compile_svg(rem_fs, CompileOptions::default()).unwrap();
    let rf_px = rasterize_rgba(&rf_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        &rf_px[(50 * 100 + 35) * 4..(50 * 100 + 35) * 4 + 4],
        &[255, 0, 0, 255],
        "4rem with root 10px -> width 40px must cover x=35"
    );
    assert_eq!(
        rf_px[(50 * 100 + 45) * 4 + 3],
        0,
        "4rem -> width 40px must be transparent at x=45"
    );

    let all_init = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect width="100" height="100" fill="blue"/><g display="none" style="all:initial"><rect width="100" height="100" fill="red"/></g></svg>"##;
    let ai_asset = compile_svg(all_init, CompileOptions::default()).unwrap();
    let ai_px = rasterize_rgba(&ai_asset, 20, 20, RenderOptions::default()).unwrap();
    assert_eq!(
        &ai_px[(10 * 20 + 10) * 4..(10 * 20 + 10) * 4 + 4],
        &[255, 0, 0, 255],
        "all:initial must reset display:none so red rect renders over blue"
    );

    // 4. svg_anim: finite cyclic SMIL `end="3s"`, stale syncbase removal, adjacent `begin/end` reuse,
    // `animation:inherit;animation-duration:4s`, `animation-direction:inherit`, OBB gradient additive SMIL,
    // local stroke-width precedence over inherited stroke-width, `<switch>` discarded child,
    // SMIL fill-box dynamic ref-box fallback, child `display` dynamic ref-box fallback, and unstroked `<line>` bleed.
    let finite_cycle = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect width="20" height="20"><set id="a" attributeName="opacity" to="0" begin="0s;a.end+1s" dur="1s" end="3s"/></rect></svg>"##;
    let fc_spec = vecanim_compiler::svg_anim::inspect_svg_animation(finite_cycle).unwrap();
    assert!(!fc_spec.loops(), "finite end=3s cycle must be OneShot, not Loop: {fc_spec:?}");
    let fc_45 = vecanim_compiler::svg_anim::sample_svg_at(finite_cycle, 4.5, None);
    assert!(
        !fc_45.contains(r#"opacity="0""#),
        "after end=3s rect must remain visible at 4.5s: {fc_45}"
    );

    let stale_sync = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect width="20" height="20" opacity="0"><set id="a" attributeName="x" to="1" begin="2s" end="z.begin" dur="1s"/><set id="b" attributeName="y" to="1" begin="a.begin" dur="1s"/><set attributeName="opacity" to="1" begin="b.begin" dur="5s"/><set id="z" attributeName="x" to="0" begin="1s" dur="0.5s"/></rect></svg>"##;
    let ss_30 = vecanim_compiler::svg_anim::sample_svg_at(stale_sync, 3.0, None);
    assert!(
        !ss_30.contains(r#"opacity="1""#),
        "stale b.begin must be removed when a has no valid interval: {ss_30}"
    );

    let adj_iv = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect width="20" height="20" opacity="0"><set attributeName="opacity" to="1" begin="0s;1s" end="1s;2s"/></rect></svg>"##;
    let ai_spec = vecanim_compiler::svg_anim::inspect_svg_animation(adj_iv).unwrap();
    assert!(
        (ai_spec.duration_ms() - 2000.0).abs() < 10.0,
        "adjacent intervals [0,1) and [1,2) must span 2s: {ai_spec:?}"
    );
    let ai_15 = vecanim_compiler::svg_anim::sample_svg_at(adj_iv, 1.5, None);
    assert!(
        ai_15.contains(r#"opacity="1""#),
        "second adjacent interval [1,2) must be active at 1.5s: {ai_15}"
    );

    let inh_override = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><style>@keyframes fade { from { opacity: 1 } to { opacity: 0 } }</style><g style="animation:fade 1s linear"><rect width="20" height="20" style="animation:inherit;animation-duration:4s"/></g></svg>"##;
    let io_spec = vecanim_compiler::svg_anim::inspect_svg_animation(inh_override).unwrap();
    assert!(
        (io_spec.duration_ms() - 4000.0).abs() < 10.0,
        "animation-duration:4s after animation:inherit must keep 4s: {io_spec:?}"
    );
    let io_20 = vecanim_compiler::svg_anim::sample_svg_at(inh_override, 2.0, None);
    assert!(
        io_20.contains(r#"opacity="0.5""#),
        "rect must have opacity=0.5 at t=2s: {io_20}"
    );

    let dir_inh = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><style>@keyframes fade { from { opacity: 0 } to { opacity: 1 } }</style><g style="animation-direction:reverse"><rect width="100" height="100" style="animation:fade 4s linear infinite;animation-direction:inherit"/></g></svg>"##;
    let di_10 = vecanim_compiler::svg_anim::sample_svg_at(dir_inh, 1.0, None);
    assert!(
        di_10.contains(r#"opacity="0.75""#),
        "animation-direction:inherit must inherit reverse -> opacity 0.75 at t=1s: {di_10}"
    );

    let obb_grad = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><defs><linearGradient id="g" x2="100%"><stop offset="0" stop-color="red"/><stop offset="1" stop-color="blue"/><set attributeName="x1" to="25%" dur="2s"/><animate attributeName="x1" from="0" to="0.5" additive="sum" dur="2s"/></linearGradient></defs><rect width="100" height="100" fill="url(#g)"/></svg>"##;
    let og_10 = vecanim_compiler::svg_anim::sample_svg_at(obb_grad, 1.0, None);
    assert!(
        og_10.contains(r#"x1="0.5""#),
        "OBB linearGradient additive x1 must be 0.25+0.25=0.5, not 25.25: {og_10}"
    );

    let local_sw = r##"<svg xmlns="http://www.w3.org/2000/svg" width="250" height="120"><style>@keyframes slide { from { transform:translateX(0%) } to { transform:translateX(200%) } } @keyframes widen { to { stroke-width:30px } }</style><g style="transform-box:stroke-box;animation:slide 2s linear infinite"><g stroke-width="100"><rect x="30" y="40" width="40" height="40" stroke="black" stroke-width="10" style="animation:widen 2s linear infinite"/></g></g></svg>"##;
    let lsw_10 = vecanim_compiler::svg_anim::sample_svg_at(local_sw, 1.0, None);
    assert!(
        lsw_10.contains("translate(60 0)"),
        "local stroke-width=10->30 gives sw=20, stroke-box width=60 -> translate(60 0): {lsw_10}"
    );

    let sw_disc = r##"<svg xmlns="http://www.w3.org/2000/svg" width="240" height="100"><style>@keyframes slide { from { transform:translateX(0%) } to { transform:translateX(200%) } }</style><g style="transform-box:fill-box;animation:slide 2s linear infinite"><rect width="10" height="10"/><switch><rect width="10" height="40"><discard begin="0.5s"/></rect><rect width="80" height="40"/></switch></g></svg>"##;
    let swd_10 = vecanim_compiler::svg_anim::sample_svg_at(sw_disc, 1.0, None);
    assert!(
        swd_10.contains("translate(80 0)"),
        "discarded first switch child must fall through to 80px fallback -> translate(80 0): {swd_10}"
    );

    let smil_dyn_orig = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 100"><rect x="40" y="40" width="20" height="20" fill="red" style="transform-box:fill-box;transform-origin:center"><animate attributeName="x" values="40;80" dur="1s"/><animateTransform attributeName="transform" type="rotate" values="0;360" dur="1s"/></rect></svg>"##;
    let sdo_asset = compile_svg(smil_dyn_orig, CompileOptions::default()).unwrap();
    assert!(
        matches!(sdo_asset.payload, IrPayload::BakedFrames { .. }),
        "SMIL transform with dynamic fill-box must fall back to BakedFrames"
    );
    let sdo_svg_500 = vecanim_compiler::svg_anim::sample_svg_at(smil_dyn_orig, 0.5, None);
    let sdo_500 = render_resvg_rgba(&sdo_svg_500, 120, 100);
    assert_eq!(
        &sdo_500[(50 * 120 + 70) * 4..(50 * 120 + 70) * 4 + 4],
        &[255, 0, 0, 255],
        "SMIL fill-box center must track animated x -> center at (70,50)"
    );
    assert_eq!(
        sdo_500[(50 * 120 + 30) * 4 + 3],
        0,
        "SMIL fill-box center must not stay pinned at initial (50,50) placing rect at (30,50)"
    );

    let disp_dyn = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 40"><style>@keyframes move { from { transform: translateX(0%) } to { transform: translateX(100%) } } g { transform-box: fill-box; animation: move 1s linear }</style><g><rect width="20" height="20" fill="red"/><rect x="60" width="20" height="20" fill="blue"><set attributeName="display" to="none" begin="0.5s" dur="0.5s"/></rect></g></svg>"##;
    let dd_asset = compile_svg(disp_dyn, CompileOptions::default()).unwrap();
    assert!(
        matches!(dd_asset.payload, IrPayload::BakedFrames { .. }),
        "child display animation under fill-box must fall back to BakedFrames"
    );
    let dd_svg_750 = vecanim_compiler::svg_anim::sample_svg_at(disp_dyn, 0.75, None);
    let dd_750 = render_resvg_rgba(&dd_svg_750, 200, 40);
    assert_eq!(
        &dd_750[(10 * 200 + 25) * 4..(10 * 200 + 25) * 4 + 4],
        &[255, 0, 0, 255],
        "child display:none shrinks fill-box to 20 -> rect at x=15..35"
    );
    assert_eq!(
        dd_750[(10 * 200 + 70) * 4 + 3],
        0,
        "must not use stale 80px fill-box placing rect at x=60..80"
    );

    let unstroked_line = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect x="10" y="10" width="80" height="80"><animate attributeName="opacity" values="0.5;1" dur="1s"/></rect><line x1="0" y1="0" x2="200" y2="50"/></svg>"##;
    let ul_asset = compile_svg(unstroked_line, CompileOptions::default()).unwrap();
    assert_eq!(
        ul_asset.anim.unwrap().bleed_fraction,
        0.0,
        "unstroked <line> has zero visual area and must not inflate bleed_fraction"
    );
}

#[test]
fn round34_full_review_p1_p2_regressions() {
    use vecanim_ir::{
        AssetFlags, AssetRef, CompiledAsset, IDENTITY_TRANSFORM, IrChannel, IrColor, IrDirection, IrGeom,
        IrKeyframe, IrLineCap, IrLineJoin, IrNode, IrPaint, IrPayload, IrScene, IrSegEasing, IrShape,
        IrTrack, IrTrackTiming, IrTrackValue, NodeOverride,
    };

    // 1. StrokeDasharray different-length interpolation (owned + zero-alloc streaming parity).
    let dash_scene = IrScene {
        gradients: Vec::new(),
        clip_paths: Vec::new(),
        masks: Vec::new(),
        nodes: vec![IrNode::Shape(IrShape {
            geom: IrGeom::Line {
                x1: 0.0,
                y1: 10.0,
                x2: 100.0,
                y2: 10.0,
            },
            fill: IrPaint::None,
            fill_opacity: 1.0,
            fill_rule_evenodd: false,
            stroke: IrPaint::Solid(IrColor::rgba(0, 0, 0, 255)),
            stroke_opacity: 1.0,
            stroke_width: 2.0,
            stroke_linecap: IrLineCap::Butt,
            stroke_linejoin: IrLineJoin::Miter,
            stroke_miterlimit: 4.0,
            stroke_dasharray: vec![2.0, 2.0],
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
        tracks: vec![IrTrack {
            target_node: 0,
            channel: IrChannel::StrokeDasharray,
            timing: IrTrackTiming {
                begin_ms: 0,
                dur_ms: 1000,
                active_dur_ms: Some(1000),
                cycle_period_ms: None,
                fill_forwards: true,
                fill_backwards: false,
                open_start_closed_end: false,
                direction: IrDirection::Normal,
            },
            keyframes: vec![
                IrKeyframe {
                    time_ms: 0,
                    easing: IrSegEasing::Linear,
                    value: IrTrackValue::FloatList(vec![2.0, 2.0]),
                },
                IrKeyframe {
                    time_ms: 1000,
                    easing: IrSegEasing::Linear,
                    value: IrTrackValue::FloatList(vec![10.0, 10.0, 20.0, 20.0]),
                },
            ],
        }],
    };
    let eval_500 = dash_scene.eval_at([0.0, 0.0, 100.0, 20.0], 500);
    let IrNode::Shape(ref sh500) = eval_500.nodes[0] else {
        panic!("expected shape")
    };
    assert_eq!(sh500.stroke_dasharray, vec![6.0, 6.0, 11.0, 11.0]);
    let dash_bytes = CompiledAsset {
        flags: AssetFlags::default(),
        view_box: [0.0, 0.0, 100.0, 20.0],
        width: Some(100.0),
        height: Some(20.0),
        anim: None,
        payload: IrPayload::Vector(dash_scene),
    }
    .encode();
    let streamed = AssetRef::parse(&dash_bytes).unwrap();
    let mut ovs = [NodeOverride::default(); 1];
    streamed
        .scene
        .eval_overrides_into(streamed.view_box, Some(500), &mut ovs)
        .unwrap();
    let stream_da: Vec<f32> = ovs[0].stroke_dasharray.unwrap().collect();
    assert_eq!(stream_da, vec![6.0, 6.0, 11.0, 11.0]);

    // 2. Runtime `replace_current_color_fast`: `&quot;` inside `url()`, bare `[color]` selector, `<![CDATA[` `@keyframes currentColor`.
    let url_ent = r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><defs><linearGradient id="g:currentColor"><stop stop-color="blue"/><stop offset="1" stop-color="green"/></linearGradient></defs><rect width="32" height="32" fill="url(&quot;#g:currentColor&quot;) none"/></svg>"##;
    let ue_out = vecanim::replace_current_color_fast(url_ent, Rgb::new(255, 0, 0));
    assert!(
        ue_out.contains("url(&quot;#g:currentColor&quot;)"),
        "must not rewrite currentColor inside entity-quoted url(): {ue_out}"
    );

    let bare_color_sel = r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><style>[color] [fill=currentColor] { display: none }</style><rect width="32" height="32" fill="currentColor"/></svg>"##;
    let bcs_out = vecanim::replace_current_color_fast(bare_color_sel, Rgb::new(255, 0, 0));
    assert!(
        !bcs_out.contains(r##"color="#ff0000""##),
        "must not inject color attribute when [color] selector exists: {bcs_out}"
    );
    assert!(
        bcs_out.contains(r##"style="color:#ff0000""##),
        "must inject style=color:#ff0000 instead: {bcs_out}"
    );

    let cdata_kf = r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><style><![CDATA[@keyframes currentColor { from { opacity: 0 } to { opacity: 1 } } rect { opacity: 0; animation: currentColor 1s infinite }]]></style><rect width="32" height="32" fill="currentColor"/></svg>"##;
    let ckf_out = vecanim::replace_current_color_fast(cdata_kf, Rgb::new(255, 0, 0));
    assert!(
        ckf_out.contains("@keyframes currentColor"),
        "must preserve @keyframes currentColor right after <![CDATA[: {ckf_out}"
    );
    assert!(ckf_out.contains(r##"fill="#ff0000""##), "must still recolor fill: {ckf_out}");

    // 4. svg_lower: non-ASCII font-size must not panic, CSS `width:2rem`, root `font-size="2rem"` not doubled, gradient `color:initial`.
    let non_ascii_fs = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" font-size="１px"><rect width="24" height="24" fill="red"/></svg>"##;
    assert!(
        compile_svg(non_ascii_fs, CompileOptions::default()).is_ok(),
        "non-ASCII font-size must not panic"
    );

    let css_rem_w = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32" font-size="16px"><rect height="32" fill="red" style="width:2rem"/></svg>"##;
    let crw_asset = compile_svg(css_rem_w, CompileOptions::default()).unwrap();
    let crw_px = rasterize_rgba(&crw_asset, 32, 32, RenderOptions::default()).unwrap();
    assert_eq!(
        &crw_px[(16 * 32 + 24) * 4..(16 * 32 + 24) * 4 + 4],
        &[255, 0, 0, 255],
        "style=width:2rem must parse as 32px"
    );

    let root_rem_grad = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 16" font-size="2rem"><defs><linearGradient id="g" gradientUnits="userSpaceOnUse" x2="1em"><stop offset="0" stop-color="red"/><stop offset="1" stop-color="blue"/></linearGradient></defs><rect width="64" height="16" fill="url(#g)"/></svg>"##;
    let rrg_asset = compile_svg(root_rem_grad, CompileOptions::default()).unwrap();
    let rrg_px = rasterize_rgba(&rrg_asset, 64, 16, RenderOptions::default()).unwrap();
    assert_eq!(
        &rrg_px[(8 * 64 + 48) * 4..(8 * 64 + 48) * 4 + 4],
        &[0, 0, 255, 255],
        "root font-size=2rem -> 32px (not 64px), so x=48 must be pure blue"
    );

    let grad_color_init = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs color="transparent"><linearGradient id="g" style="color:initial"><stop offset="0" stop-color="currentColor"/><stop offset="1" stop-color="currentColor"/></linearGradient></defs><rect width="24" height="24" fill="url(#g)"/></svg>"##;
    let gci_asset = compile_svg(grad_color_init, CompileOptions::default()).unwrap();
    let gci_px = rasterize_rgba(&gci_asset, 24, 24, RenderOptions::default()).unwrap();
    assert_eq!(
        &gci_px[(12 * 24 + 12) * 4..(12 * 24 + 12) * 4 + 4],
        &[0, 0, 0, 255],
        "gradient style=color:initial must reset transparent to opaque black"
    );

    // 5. svg_anim: finite cycle alongside infinite cycle, cyclic end == begin expansion, dynamic viewBox from+by,
    // inline CSS dash static pose, linear/discrete animateMotion, `<use>` shadow stroke-box,
    // SMIL viewBox-% origin fallback, small CSS matrix precision, and anisotropic `<line>` bleed.
    let fin_plus_inf = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect width="100" height="100"><set id="a" attributeName="opacity" to="0" begin="0s;a.end+1s" dur="1s" end="5s"/><set id="b" attributeName="fill" to="red" begin="0s;b.end" dur="1s"/></rect></svg>"##;
    let fpi_45 = vecanim_compiler::svg_anim::sample_svg_at(fin_plus_inf, 4.5, None);
    assert!(
        fpi_45.contains(r#"opacity="0""#),
        "finite cycle third interval [4,5) must survive alongside infinite cycle b: {fpi_45}"
    );

    let cyc_end_adj = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect width="100" height="100"><set id="a" attributeName="fill" to="red" begin="0s;a.end" dur="1s"/><set attributeName="opacity" to="0" begin="0s;1s" end="a.end"/></rect></svg>"##;
    let cea_15 = vecanim_compiler::svg_anim::sample_svg_at(cyc_end_adj, 1.5, None);
    assert!(
        cea_15.contains(r#"opacity="0""#),
        "second interval [1,2) must pick cyclic a.end=2s when 1s was consumed: {cea_15}"
    );

    let dyn_vb_by = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><set attributeName="viewBox" to="0 0 200 100"/><rect width="20" height="20"><animate attributeName="x" from="50%" by="20px" dur="1s" fill="freeze"/></rect></svg>"##;
    let dvb_15 = vecanim_compiler::svg_anim::sample_svg_at(dyn_vb_by, 1.5, None);
    assert!(
        dvb_15.contains(r#"x="120""#),
        "from=50% by=20px under animated viewBox=200 must resolve to x=120: {dvb_15}"
    );

    let inline_dash_static = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 20"><path d="M0 10H100" stroke="black" stroke-width="4" style="stroke-dasharray:100 100;stroke-dashoffset:100"><animate attributeName="stroke-dashoffset" values="100;0;100" dur="2s" repeatCount="indefinite"/></path></svg>"##;
    assert!(
        vecanim_compiler::svg_anim::sample_static_pose(inline_dash_static, None).is_some(),
        "inline CSS stroke-dasharray must trigger mid-cycle static pose"
    );

    let lin_motion = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 220 20"><style>@keyframes shift { from { transform: translateX(0%) } to { transform: translateX(200%) } } g { transform-box: fill-box; animation: shift 2s linear }</style><g><rect width="10" height="10"/><rect width="10" height="10"><animateMotion path="M0 0 L10 0 L100 0" calcMode="linear" keyTimes="0;0.5;1" dur="2s"/></rect></g></svg>"##;
    let lm_10 = vecanim_compiler::svg_anim::sample_svg_at(lin_motion, 1.0, None);
    assert!(
        lm_10.contains("translate(20 0)"),
        "linear animateMotion at t=1s must reach x=10 -> group width 20 -> translate(20 0): {lm_10}"
    );

    let disc_acc_motion = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 300 20"><style>@keyframes shift { from, to { transform: translateX(100%) } } g { transform-box: fill-box; animation: shift 3s linear }</style><g><rect width="10" height="10"/><rect width="10" height="10"><animateMotion path="M0 0 L100 0" calcMode="discrete" keyTimes="0;0.5" dur="1s" repeatCount="3" accumulate="sum"/></rect></g></svg>"##;
    let dam_125 = vecanim_compiler::svg_anim::sample_svg_at(disc_acc_motion, 1.25, None);
    assert!(
        dam_125.contains("translate(110 0)"),
        "discrete accumulate=sum at t=1.25s must accumulate 100 -> group width 110: {dam_125}"
    );

    let use_defs_sw = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 160 100"><style>@keyframes shift { from { transform: translateX(0%) } to { transform: translateX(200%) } } g { transform-box: stroke-box; animation: shift 2s linear }</style><defs stroke-width="40"><rect id="r" x="30" y="30" width="20" height="20" stroke="black"/></defs><g><use href="#r"/></g></svg>"##;
    let udsw_10 = vecanim_compiler::svg_anim::sample_svg_at(use_defs_sw, 1.0, None);
    assert!(
        udsw_10.contains("translate(21 0)"),
        "<use> must inherit default stroke-width=1, not <defs> stroke-width=40: {udsw_10}"
    );

    let smil_vb_orig = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><animate attributeName="viewBox" values="0 0 100 100;0 0 200 200" dur="2s"/><rect x="55" y="55" width="10" height="10" fill="red" transform-origin="50% 50%"><animateTransform attributeName="transform" type="rotate" values="0;360" dur="2s"/></rect></svg>"##;
    let svo_asset = compile_svg(smil_vb_orig, CompileOptions::default()).unwrap();
    assert!(
        matches!(svo_asset.payload, IrPayload::BakedFrames { .. }),
        "SMIL rotate with %-origin under root viewBox anim must fall back to BakedFrames"
    );
    let svo_10 = vecanim_compiler::svg_anim::sample_svg_at(smil_vb_orig, 1.0, None);
    assert!(
        svo_10.contains("translate(75 75)"),
        "at t=1s viewBox=150 -> 50% 50% origin must be (75,75): {svo_10}"
    );

    let small_mat = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 1 1"><style>@keyframes move { from { transform: matrix(0.0004,0,0,0.0004,0,0) } to { transform: matrix(0.0004,0,0,0.0004,0.2,0) } } rect { animation: move 2s linear infinite }</style><rect width="2000" height="2000" fill="red"/></svg>"##;
    let sm_10 = vecanim_compiler::svg_anim::sample_svg_at(small_mat, 1.0, None);
    assert!(
        sm_10.contains("0.0004"),
        "small matrix scale 0.0004 must not round to 0: {sm_10}"
    );

    let small_mismatch = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><style>@keyframes grow { from { transform: scale(0.0001) } to { transform: translateX(20px) } } rect { animation: grow 2s linear infinite }</style><rect width="80" height="80" fill="red"/></svg>"##;
    let smm_08 = vecanim_compiler::svg_anim::sample_svg_at(small_mismatch, 0.8, None);
    let smm_px = render_resvg_rgba(&smm_08, 100, 100);
    assert_eq!(
        &smm_px[(20 * 100 + 20) * 4..(20 * 100 + 20) * 4 + 4],
        &[255, 0, 0, 255],
        "mismatched scale(0.0001)->translateX(20px) at 0.8s must interpolate smoothly (width ~32, x ~8)"
    );

    let aniso_line = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><line x1="1" y1="50" x2="9" y2="50" transform="scale(10 1)" stroke="black" stroke-width="20" stroke-linecap="butt"><animate attributeName="opacity" values="1;0.5;1" dur="2s" repeatCount="indefinite"/></line></svg>"##;
    let al_asset = compile_svg(aniso_line, CompileOptions::default()).unwrap();
    assert_eq!(
        al_asset.anim.unwrap().bleed_fraction,
        0.0,
        "anisotropically scaled butt-cap horizontal line inside viewBox must have bleed_fraction=0"
    );
}

#[test]
fn round35_full_review_p1_p2_regressions() {
    use vecanim_ir::{
        AssetFlags, AssetRef, CompiledAsset, IDENTITY_TRANSFORM, IrChannel, IrColor, IrDirection, IrGeom,
        IrKeyframe, IrLineCap, IrLineJoin, IrNode, IrPaint, IrPayload, IrScene, IrSegEasing, IrShape,
        IrTrack, IrTrackTiming, IrTrackValue, NodeOverride, PlaybackMode,
    };

    // 1. StrokeDasharray discrete midpoint (`none` <-> `[2.0, 18.0]` flips at t >= 0.5 in owned + streaming).
    let dash_scene = IrScene {
        gradients: Vec::new(),
        clip_paths: Vec::new(),
        masks: Vec::new(),
        root_children: 0..1,
        nodes: vec![IrNode::Shape(IrShape {
            transform: IDENTITY_TRANSFORM,
            opacity: 1.0,
            visible: true,
            clip_id: None,
            mask_id: None,
            geom: IrGeom::Line {
                x1: 0.0,
                y1: 10.0,
                x2: 100.0,
                y2: 10.0,
            },
            fill: IrPaint::None,
            fill_opacity: 1.0,
            fill_rule_evenodd: false,
            stroke: IrPaint::Solid(IrColor::rgba(0, 0, 0, 255)),
            stroke_opacity: 1.0,
            stroke_width: 4.0,
            stroke_linecap: IrLineCap::Butt,
            stroke_linejoin: IrLineJoin::Miter,
            stroke_miterlimit: 4.0,
            stroke_dasharray: Vec::new(),
            stroke_dashoffset: 0.0,
            paint_order_stroke_first: false,
        })],
        static_pose_time_ms: None,
        static_overrides: Vec::new(),
        tracks: vec![IrTrack {
            target_node: 0,
            channel: IrChannel::StrokeDasharray,
            timing: IrTrackTiming {
                begin_ms: 0,
                dur_ms: 1000,
                active_dur_ms: Some(1000),
                cycle_period_ms: None,
                direction: IrDirection::Normal,
                fill_forwards: false,
                fill_backwards: false,
                open_start_closed_end: false,
            },
            keyframes: vec![
                IrKeyframe {
                    time_ms: 0,
                    value: IrTrackValue::FloatList(Vec::new()),
                    easing: IrSegEasing::Linear,
                },
                IrKeyframe {
                    time_ms: 1000,
                    value: IrTrackValue::FloatList(vec![2.0, 18.0]),
                    easing: IrSegEasing::Linear,
                },
            ],
        }],
    };
    let eval_750 = dash_scene.eval_at([0.0, 0.0, 100.0, 20.0], 750);
    let IrNode::Shape(ref sh_750) = eval_750.nodes[0] else {
        panic!("expected shape");
    };
    assert_eq!(sh_750.stroke_dasharray, vec![2.0, 18.0]);
    let dash_bytes = CompiledAsset {
        flags: AssetFlags::default(),
        view_box: [0.0, 0.0, 100.0, 20.0],
        width: Some(100.0),
        height: Some(20.0),
        anim: None,
        payload: IrPayload::Vector(dash_scene),
    }
    .encode();
    let streamed = AssetRef::parse(&dash_bytes).unwrap();
    let mut ovs = [NodeOverride::default(); 1];
    streamed
        .scene
        .eval_overrides_into(streamed.view_box, Some(750), &mut ovs)
        .unwrap();
    let stream_da: Vec<f32> = ovs[0].stroke_dasharray.unwrap().collect();
    assert_eq!(stream_da, vec![2.0, 18.0]);

    // 2. Runtime `replace_current_color_fast`: CDATA attribute selector and quoted `animation-name: "currentColor"`.
    let cdata_attr_sel = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><style><![CDATA[[fill=currentColor]{display:none}]]></style><rect width="100" height="100" fill="currentColor"/></svg>"##;
    let cas_out = vecanim::replace_current_color_fast(cdata_attr_sel, Rgb::new(255, 0, 0));
    assert!(
        cas_out.contains(r##"fill="currentColor""##),
        "CDATA [fill=currentColor] selector must preserve fill=currentColor and inject root color: {cas_out}"
    );
    assert!(
        cas_out.contains(r##"color="#ff0000""##),
        "must inject root color=#ff0000: {cas_out}"
    );

    let quoted_anim = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><style>@keyframes currentColor { from { opacity: 0 } to { opacity: 1 } } rect { animation-name: "currentColor"; animation-duration: 2s; animation-iteration-count: infinite; }</style><rect width="100" height="100" fill="currentColor"/></svg>"##;
    let qa_out = vecanim::replace_current_color_fast(quoted_anim, Rgb::new(255, 0, 0));
    assert!(
        qa_out.contains(r##"animation-name: "currentColor""##),
        "quoted animation-name must not be recolored: {qa_out}"
    );
    assert!(qa_out.contains(r##"fill="#ff0000""##), "fill must still be recolored: {qa_out}");

    // 3. svg_lower: root `font-size:40px;stroke-width:1rem`, root `scale:0.5` default 50% 50% origin,
    // `transform-box:fill-box` with `%` cancelling to identity, and `all:unset` resetting XML `x`/`y`.
    let root_rem_sw = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" style="font-size:40px;stroke-width:1rem"><path d="M10 50H90" stroke="red"/></svg>"##;
    let rrs_asset = compile_svg(root_rem_sw, CompileOptions::default()).unwrap();
    let rrs_px = rasterize_rgba(&rrs_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        &rrs_px[(33 * 100 + 50) * 4..(33 * 100 + 50) * 4 + 4],
        &[255, 0, 0, 255],
        "1rem stroke-width on root with font-size:40px must reach y=33 (40px wide)"
    );

    let root_scale = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100" style="scale:0.5"><rect width="100" height="100" fill="red"/></svg>"##;
    let rs_asset = compile_svg(root_scale, CompileOptions::default()).unwrap();
    let rs_px = rasterize_rgba(&rs_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        &rs_px[(10 * 100 + 10) * 4..(10 * 100 + 10) * 4 + 4],
        &[0, 0, 0, 0],
        "root scale(0.5) centered at 50% 50% must leave (10,10) empty"
    );
    assert_eq!(
        &rs_px[(50 * 100 + 50) * 4..(50 * 100 + 50) * 4 + 4],
        &[255, 0, 0, 255],
        "root scale(0.5) centered at 50% 50% must fill (50,50)"
    );
    assert_eq!(
        &rs_px[(70 * 100 + 70) * 4..(70 * 100 + 70) * 4 + 4],
        &[255, 0, 0, 255],
        "root scale(0.5) centered at 50% 50% must fill (70,70)"
    );

    let cancel_fillbox = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect x="40" y="20" width="20" height="20" fill="red" style="transform-box:fill-box;translate:50%;transform:translateX(-50px)"/></svg>"##;
    let cf_asset = compile_svg(cancel_fillbox, CompileOptions::default()).unwrap();
    assert!(
        matches!(cf_asset.payload, IrPayload::BakedFrames { .. }),
        "fill-box with % translate cancelling viewBox matrix must fall back to BakedFrames"
    );

    let all_unset_geom = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect x="70" y="70" width="20" height="20" style="all:unset;width:20px;height:20px;fill:red"/></svg>"##;
    let aug_asset = compile_svg(all_unset_geom, CompileOptions::default()).unwrap();
    let aug_px = rasterize_rgba(&aug_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        &aug_px[(10 * 100 + 10) * 4..(10 * 100 + 10) * 4 + 4],
        &[255, 0, 0, 255],
        "all:unset must reset XML x/y to (0,0)"
    );
    assert_eq!(
        &aug_px[(80 * 100 + 80) * 4..(80 * 100 + 80) * 4 + 4],
        &[0, 0, 0, 0],
        "all:unset must not draw at old (70,70)"
    );

    // 4. svg_anim: finite downstream `<set end="2.5s">` of cyclic `a`, `<animateMotion>` preserving static CSS transform,
    // nested `<discard>` inside already-discarded group, `patternTransform` `accumulate="sum"` period,
    // duplicate `keyTimes` freeze, `animateMotion` interior corner tangent, single-keyword `transform-origin:top` under viewBox anim,
    // and `fill="transparent"` excluded from bleed.
    let finite_downstream = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 20"><circle cx="10" cy="10" r="8" fill="blue"><animate id="a" attributeName="cx" values="10;90" begin="0s;a.end" dur="1s"/><set attributeName="fill" to="red" begin="a.begin" end="2.5s"/></circle></svg>"##;
    let fd_info = vecanim_compiler::svg_anim::inspect_svg_animation(finite_downstream).unwrap();
    assert!(
        matches!(fd_info.mode, PlaybackMode::IntroLoop { intro_ms, loop_ms, .. } if intro_ms >= 2499.0 && (loop_ms - 1000.0).abs() < 1.0),
        "finite downstream <set end=2.5s> of cyclic 1s anim must produce IntroLoop(2500, 1000): {:?}",
        fd_info.mode
    );
    let fd_30 = vecanim_compiler::svg_anim::sample_svg_at(finite_downstream, 3.0, None);
    assert!(
        fd_30.contains(r##"fill="blue""##),
        "at t=3.0s <set end=2.5s> must have reverted to blue: {fd_30}"
    );

    let motion_static_css = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 40"><style>.shift { transform: matrix(1,0,0,1,40,0); }</style><rect class="shift" width="10" height="10" fill="red"><animateMotion path="M0 0 L20 0" dur="2s"/></rect><rect class="shift" y="20" width="10" height="10" fill="blue"/></svg>"##;
    let msc_10 = vecanim_compiler::svg_anim::sample_svg_at(motion_static_css, 1.0, None);
    let msc_px = render_resvg_rgba(&msc_10, 100, 40);
    assert_eq!(
        &msc_px[(5 * 100 + 55) * 4..(5 * 100 + 55) * 4 + 4],
        &[255, 0, 0, 255],
        "animateMotion must preserve static CSS translate(40,0) -> x=50..60 at t=1s: {msc_10}"
    );
    assert_eq!(
        &msc_px[(5 * 100 + 15) * 4..(5 * 100 + 15) * 4 + 4],
        &[0, 0, 0, 0],
        "rect must not sit at x=10..20: {msc_10}"
    );

    let nested_discard = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 100 100"><rect id="r" width="100" height="100" fill="red"/><g id="timers"><discard xlink:href="#r" begin="2s"/></g><discard xlink:href="#timers" begin="1s"/></svg>"##;
    let nd_30 = vecanim_compiler::svg_anim::sample_svg_at(nested_discard, 3.0, None);
    let nd_px = render_resvg_rgba(&nd_30, 100, 100);
    assert_eq!(
        &nd_px[(50 * 100 + 50) * 4..(50 * 100 + 50) * 4 + 4],
        &[255, 0, 0, 255],
        "discard inside already-discarded #timers must not discard #r at t=3s: {nd_30}"
    );

    let pat_acc = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 20"><defs><pattern id="p" patternUnits="userSpaceOnUse" width="40" height="20"><rect width="10" height="20" fill="red"/><animateTransform attributeName="patternTransform" type="translate" from="0 0" to="10 0" dur="1s" repeatCount="indefinite" accumulate="sum"/></pattern></defs><rect width="120" height="20" fill="url(#p)"/></svg>"##;
    let pa_info = vecanim_compiler::svg_anim::inspect_svg_animation(pat_acc).unwrap();
    assert!(
        matches!(pa_info.mode, PlaybackMode::Loop { duration_ms } if (duration_ms - 4000.0).abs() < 1.0),
        "accumulate=sum patternTransform translate 10 on width=40 must expand period to 4000ms: {:?}",
        pa_info.mode
    );

    let dup_kt = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 40"><circle cx="20" cy="20" r="10"><animate attributeName="cx" values="20;20;180;180" keyTimes="0;0.5;0.5;1" dur="2s" repeatCount="0.5" fill="freeze"/><animate attributeName="opacity" from="1" to="0.8" dur="4s"/></circle></svg>"##;
    let dkt_20 = vecanim_compiler::svg_anim::sample_svg_at(dup_kt, 2.0, None);
    assert!(
        dkt_20.contains(r##"cx="180""##),
        "frozen duplicate keyTime at 0.5 must hold post-jump value 180: {dkt_20}"
    );

    let corner_motion = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 140 140"><path d="M-10 -6 L10 0 L-10 6 Z"><animateMotion path="M20 20 H100 V100" calcMode="linear" keyTimes="0;0.25;0.75;1" keyPoints="0;0.5;0.5;1" rotate="auto" dur="4s"/></path></svg>"##;
    let cm_20 = vecanim_compiler::svg_anim::sample_svg_at(corner_motion, 2.0, None);
    assert!(
        cm_20.contains("rotate(90)"),
        "animateMotion corner dwell at (100,20) must use outgoing 90deg tangent: {cm_20}"
    );

    let top_origin_vb = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><style>@keyframes grow { from { transform: scale(1) } to { transform: scale(2) } } rect { transform-box: view-box; transform-origin: top; animation: grow 2s linear forwards; }</style><animate attributeName="viewBox" values="0 0 100 100;0 0 300 300" dur="2s" fill="freeze"/><rect x="80" y="10" width="20" height="20" fill="red"/></svg>"##;
    let tov_asset = compile_svg(top_origin_vb, CompileOptions::default()).unwrap();
    assert!(
        matches!(tov_asset.payload, IrPayload::BakedFrames { .. }),
        "single-keyword transform-origin:top under root viewBox anim must fall back to BakedFrames"
    );

    let transparent_bleed = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect x="-60" width="220" height="100" fill="transparent"/><circle cx="50" cy="50" r="30"><animate attributeName="r" values="30;40;30" dur="2s" repeatCount="indefinite"/></circle></svg>"##;
    let tb_asset = compile_svg(transparent_bleed, CompileOptions::default()).unwrap();
    assert_eq!(
        tb_asset.anim.unwrap().bleed_fraction,
        0.0,
        "fill=transparent rect must not inflate bleed_fraction"
    );
}

#[test]
fn round36_full_review_p1_p2_regressions() {
    use vecanim_ir::{IrPayload, PlaybackMode};

    // 1. vecanim/src/svg.rs: namespace-prefixed `<s:style>` and `svg { color: inherit }` override protection.
    let ns_style = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:s="http://www.w3.org/2000/svg" width="32" height="32"><s:style>[fill=currentColor]{display:none}</s:style><rect width="32" height="32" fill="currentColor"/></svg>"##;
    let ns_out = vecanim::replace_current_color_fast(ns_style, Rgb::new(255, 0, 0));
    assert!(
        ns_out.contains(r##"fill="currentColor""##),
        "prefixed <s:style> [fill=currentColor] must preserve fill=currentColor: {ns_out}"
    );
    assert!(
        ns_out.contains(r##"color="#ff0000""##),
        "must inject root color=#ff0000: {ns_out}"
    );

    let sheet_color = r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><style>svg { color: inherit } [fill=currentColor] { opacity: 0.5 }</style><rect width="32" height="32" fill="currentColor"/></svg>"##;
    let sc_out = vecanim::replace_current_color_fast(sheet_color, Rgb::new(255, 0, 0));
    assert!(
        sc_out.contains(r##"style="color:#ff0000""##),
        "must inject inline style=color:#ff0000 to beat svg {{ color: inherit }}: {sc_out}"
    );

    // 2. svg_lower: `translate3d(60px,0,0)`, gradient `transform-origin:50px 50px`, and `width:min(80px,100%)`.
    let t3d = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect width="30" height="30" fill="red" style="transform:translate3d(60px,0,0)"/></svg>"##;
    let t3d_asset = compile_svg(t3d, CompileOptions::default()).unwrap();
    let t3d_px = rasterize_rgba(&t3d_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        &t3d_px[(15 * 100 + 75) * 4..(15 * 100 + 75) * 4 + 4],
        &[255, 0, 0, 255],
        "translate3d(60px,0,0) must place rect at x=60..90"
    );
    assert_eq!(
        &t3d_px[(15 * 100 + 15) * 4..(15 * 100 + 15) * 4 + 4],
        &[0, 0, 0, 0],
        "translate3d(60px,0,0) must not leave rect at x=0..30"
    );

    let grad_orig = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><defs><linearGradient id="g" gradientUnits="userSpaceOnUse" x1="0" y1="0" x2="100" y2="0" style="transform:rotate(180deg);transform-origin:50px 50px"><stop offset="0" stop-color="red"/><stop offset="1" stop-color="blue"/></linearGradient></defs><rect width="100" height="100" fill="url(#g)"/></svg>"##;
    let go_asset = compile_svg(grad_orig, CompileOptions::default()).unwrap();
    let go_px = rasterize_rgba(&go_asset, 100, 100, RenderOptions::default()).unwrap();
    let left_px = &go_px[(50 * 100 + 10) * 4..(50 * 100 + 10) * 4 + 4];
    let right_px = &go_px[(50 * 100 + 90) * 4..(50 * 100 + 90) * 4 + 4];
    assert!(
        left_px[2] > left_px[0] * 3,
        "rotated gradient around (50,50) must be blue on left: {left_px:?}"
    );
    assert!(
        right_px[0] > right_px[2] * 3,
        "rotated gradient around (50,50) must be red on right: {right_px:?}"
    );

    let min_w = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect height="80" fill="red" style="width:min(80px,100%)"/></svg>"##;
    let mw_asset = compile_svg(min_w, CompileOptions::default()).unwrap();
    let mw_px = rasterize_rgba(&mw_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        &mw_px[(40 * 100 + 70) * 4..(40 * 100 + 70) * 4 + 4],
        &[255, 0, 0, 255],
        "width:min(80px,100%) must draw 80x80 rect"
    );
    assert_eq!(
        &mw_px[(40 * 100 + 90) * 4..(40 * 100 + 90) * 4 + 4],
        &[0, 0, 0, 0],
        "width:min(80px,100%) must stop at x=80"
    );

    // 3. svg_anim: cyclic `end="a.end"` on downstream `<set>`, chained finite-end propagation `a -> b -> set`,
    // `restart="always"` with `repeatCount="indefinite"` period `2s`, CSS `stroke-dasharray: 40` -> implicit `none`,
    // discrete `animateMotion` 22 keyTimes without float-floor off-by-one, `rgb(255,0,0)` no-panic bleed,
    // SMIL `scale` under `transform-box:fill-box` default origin `(40,40)`, and top-level `<symbol>` excluded from bleed.
    let cyc_end = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect width="50" height="50" fill="black"><animate id="a" attributeName="x" from="0" to="50" begin="0s;a.end+0.5s" dur="0.5s"/><set attributeName="fill" to="red" begin="a.begin" end="a.end"/></rect></svg>"##;
    let ce_125 = vecanim_compiler::svg_anim::sample_svg_at(cyc_end, 1.25, None);
    assert!(
        ce_125.contains(r##"fill="red""##),
        "cyclic downstream <set begin=a.begin end=a.end> must be red at t=1.25s: {ce_125}"
    );

    let chain_fin = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect width="40" height="40" fill="black"><animate id="a" attributeName="x" from="0" to="50" begin="0s;a.end" dur="1s"/><animate id="b" attributeName="y" from="0" to="50" begin="a.begin" dur="0.5s" end="2.5s"/><set attributeName="fill" to="red" begin="b.begin" dur="0.5s" end="2.5s"/></rect></svg>"##;
    let cf_125 = vecanim_compiler::svg_anim::sample_svg_at(chain_fin, 1.25, None);
    assert!(
        cf_125.contains(r##"fill="red""##),
        "chained finite-end <set begin=b.begin> must be red at t=1.25s: {cf_125}"
    );

    let restart_inf = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect width="10" height="10"><animate id="a" attributeName="x" from="0" to="90" begin="0s;a.begin+2s" dur="3s" repeatCount="indefinite" restart="always"/></rect></svg>"##;
    let ri_info = vecanim_compiler::svg_anim::inspect_svg_animation(restart_inf).unwrap();
    assert!(
        matches!(ri_info.mode, PlaybackMode::Loop { duration_ms } if (duration_ms - 2000.0).abs() < 1.0),
        "restart=always periodic begin 0s;a.begin+2s must report 2000ms loop: {:?}",
        ri_info.mode
    );

    let css_da_none = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 20"><style>@keyframes reveal { from { stroke-dasharray: 40; } } path { animation: reveal 2s linear forwards; }</style><path d="M0 10H200" stroke="black" stroke-width="4"/></svg>"##;
    let cdn_15 = vecanim_compiler::svg_anim::sample_svg_at(css_da_none, 1.5, None);
    assert!(
        cdn_15.contains(r##"stroke-dasharray="none""##),
        "implicit CSS to-keyframe for stroke-dasharray must be none at t=1.5s: {cdn_15}"
    );

    let disc_22 = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 320 20"><circle r="5"><animateMotion dur="2s" calcMode="discrete" path="M10 10 H20 30 40 50 60 70 80 90 100 110 120 130 230 240 250 260 270 280 290 300 310" keyTimes="0;0.02;0.04;0.06;0.08;0.10;0.12;0.14;0.16;0.18;0.20;0.22;0.24;0.30;0.80;0.82;0.84;0.86;0.88;0.90;0.92;0.94"/></circle></svg>"##;
    let d22_10 = vecanim_compiler::svg_anim::sample_svg_at(disc_22, 1.0, None);
    assert!(
        d22_10.contains("translate(230 10)"),
        "discrete animateMotion at t=1s (idx 13) must land at (230,10), not (130,10): {d22_10}"
    );

    let rgb_no_panic = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><circle cx="30" cy="50" r="10" fill="rgb(255,0,0)"><animate attributeName="cx" from="30" to="70" dur="1s"/></circle></svg>"##;
    let rnp_asset = compile_svg(rgb_no_panic, CompileOptions::default()).unwrap();
    let rnp_px = rasterize_rgba(
        &rnp_asset,
        100,
        100,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        &rnp_px[(50 * 100 + 50) * 4..(50 * 100 + 50) * 4 + 4],
        &[255, 0, 0, 255],
        "rgb(255,0,0) animated circle must compile without panic and render at (50,50)"
    );

    let smil_fb_scale = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 120"><rect x="40" y="40" width="20" height="20" fill="red" style="transform-box:fill-box"><animateTransform attributeName="transform" type="scale" from="1" to="2" dur="1s" fill="freeze"/></rect></svg>"##;
    let sfs_asset = compile_svg(smil_fb_scale, CompileOptions::default()).unwrap();
    let sfs_px = rasterize_rgba(
        &sfs_asset,
        120,
        120,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        &sfs_px[(45 * 100 / 100 * 120 + 45) * 4..(45 * 120 + 45) * 4 + 4],
        &[255, 0, 0, 255],
        "SMIL scale under fill-box default origin (40,40) at 500ms must cover (45,45)"
    );
    assert_eq!(
        &sfs_px[(80 * 120 + 80) * 4..(80 * 120 + 80) * 4 + 4],
        &[0, 0, 0, 0],
        "SMIL scale under fill-box at 500ms must end at (70,70), not reach (80,80)"
    );

    let sym_bleed = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><symbol id="icon" viewBox="0 0 512 512"><rect width="512" height="512"/></symbol><circle cx="12" cy="12" r="6"><animate attributeName="r" from="6" to="10" dur="1s"/></circle></svg>"##;
    let sb_asset = compile_svg(sym_bleed, CompileOptions::default()).unwrap();
    assert!(matches!(sb_asset.payload, IrPayload::Vector(_)));
    assert_eq!(
        sb_asset.anim.unwrap().bleed_fraction,
        0.0,
        "uninstantiated top-level <symbol> must not inflate bleed_fraction"
    );
}

#[test]
fn round37_full_review_p1_p2_regressions() {
    use vecanim_ir::PlaybackMode;

    // 1. vecanim/src/svg.rs: `[fill^="current"]` attr selector conflict and `@keyframes /* comment */ currentColor`.
    let prefix_sel = r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><style>[fill^="current"]{display:none}</style><rect width="32" height="32" fill="currentColor"/></svg>"##;
    let ps_out = vecanim::replace_current_color_fast(prefix_sel, Rgb::new(255, 0, 0));
    assert!(
        ps_out.contains(r##"fill="currentColor""##),
        "[fill^=\"current\"] must preserve fill=currentColor: {ps_out}"
    );
    assert!(
        ps_out.contains(r##"color="#ff0000""##),
        "must inject root color=#ff0000: {ps_out}"
    );

    let kf_comment = r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><style>@keyframes /* fade */ currentColor{from{opacity:0}to{opacity:1}}rect{animation:currentColor 1s}</style><rect width="32" height="32" fill="currentColor"/></svg>"##;
    let kc_out = vecanim::replace_current_color_fast(kf_comment, Rgb::new(255, 0, 0));
    assert!(
        kc_out.contains("@keyframes /* fade */ currentColor{"),
        "comment before @keyframes name must not rewrite keyframe name: {kc_out}"
    );
    assert!(
        kc_out.contains(r##"fill="#ff0000""##),
        "paint currentColor must still be replaced: {kc_out}"
    );

    // 2. svg_lower: `width: calc(100% - 150px)`, planar `matrix3d(...)`, and derived gradient `gradientTransform` beating base `style="transform:none"`.
    let calc_sub = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 300 100"><rect height="80" fill="red" style="width:calc(100% - 150px)"/></svg>"##;
    let cs_asset = compile_svg(calc_sub, CompileOptions::default()).unwrap();
    let cs_px = rasterize_rgba(&cs_asset, 300, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        &cs_px[(40 * 300 + 140) * 4..(40 * 300 + 140) * 4 + 4],
        &[255, 0, 0, 255],
        "width:calc(100% - 150px) on 300px viewBox must reach x=140"
    );
    assert_eq!(
        &cs_px[(40 * 300 + 160) * 4..(40 * 300 + 160) * 4 + 4],
        &[0, 0, 0, 0],
        "width:calc(100% - 150px) must stop at x=150"
    );

    let m3d = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect width="30" height="30" fill="red" style="transform:matrix3d(1,0,0,0,0,1,0,0,0,0,1,0,60,0,0,1)"/></svg>"##;
    let m3d_asset = compile_svg(m3d, CompileOptions::default()).unwrap();
    let m3d_px = rasterize_rgba(&m3d_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        &m3d_px[(15 * 100 + 75) * 4..(15 * 100 + 75) * 4 + 4],
        &[255, 0, 0, 255],
        "planar matrix3d translate(60,0) must paint (75,15)"
    );
    assert_eq!(
        &m3d_px[(15 * 100 + 15) * 4..(15 * 100 + 15) * 4 + 4],
        &[0, 0, 0, 0],
        "planar matrix3d translate(60,0) must clear (15,15)"
    );

    let grad_derived_tf = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><defs><linearGradient id="base" style="transform:none"><stop offset="0" stop-color="red"/><stop offset="1" stop-color="blue"/></linearGradient><linearGradient id="g" href="#base" gradientTransform="translate(1,0)"/></defs><rect width="100" height="100" fill="url(#g)"/></svg>"##;
    let gdt_asset = compile_svg(grad_derived_tf, CompileOptions::default()).unwrap();
    let gdt_px = rasterize_rgba(&gdt_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        &gdt_px[(50 * 100 + 50) * 4..(50 * 100 + 50) * 4 + 4],
        &[255, 0, 0, 255],
        "derived gradientTransform must beat base style=transform:none"
    );

    // 3. svg_anim: finite-end stops cycle propagation to downstream `c`; simultaneous `href` + `xlink:href` SMIL emits valid XML;
    // `<animateMotion><mpath href="#p"/>` tracks animated `d`; exact round-cap semicircle `stroke-box`; coincident arc omitted;
    // non-ASCII hex no-panic; zero-radius animated `<circle>` & nested `<svg viewBox>` & `stroke-width="0.5in"` bleed bounds.
    let finite_stop = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect width="40" height="40"><animate id="a" attributeName="x" from="0" to="50" begin="0s;a.end" dur="1s"/><animate id="b" attributeName="y" from="0" to="50" begin="a.begin" dur="0.5s" end="2.5s"/><set id="c" attributeName="fill" to="red" begin="b.begin" dur="4s"/></rect></svg>"##;
    let fs_info = vecanim_compiler::svg_anim::inspect_svg_animation(finite_stop).unwrap();
    assert!(
        matches!(fs_info.mode, PlaybackMode::IntroLoop { intro_ms, loop_ms, .. } if (intro_ms - 6000.0).abs() < 1.0 && (loop_ms - 1000.0).abs() < 1.0),
        "finite end on b must prevent c from becoming cyclic, yielding IntroLoop(6000, 1000): {:?}",
        fs_info.mode
    );

    let dual_href = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 20 20"><defs><rect id="a" width="20" height="20" fill="red"/><rect id="b" width="20" height="20" fill="blue"/></defs><use><set attributeName="href" to="#a" dur="2s"/><set attributeName="xlink:href" to="#b" dur="2s"/></use></svg>"##;
    let dh_10 = vecanim_compiler::svg_anim::sample_svg_at(dual_href, 1.0, None);
    let dh_px = render_resvg_rgba(&dh_10, 20, 20);
    assert_eq!(
        &dh_px[(10 * 20 + 10) * 4..(10 * 20 + 10) * 4 + 4],
        &[255, 0, 0, 255],
        "simultaneous href + xlink:href SMIL must emit valid XML without duplicate href: {dh_10}"
    );

    let anim_mpath = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 40"><defs><path id="p" d="M0 20 L0 20"><animate attributeName="d" from="M0 20 L0 20" to="M100 20 L100 20" dur="2s"/></path></defs><circle r="5" fill="red"><animateMotion dur="2s"><mpath href="#p"/></animateMotion></circle></svg>"##;
    let am_10 = vecanim_compiler::svg_anim::sample_svg_at(anim_mpath, 1.0, None);
    assert!(
        am_10.contains("translate(50 20)"),
        "animateMotion <mpath> must evaluate animated d on #p at t=1s: {am_10}"
    );

    let semi_cap = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 120"><style>@keyframes m{from{transform:translateX(0%)}to{transform:translateX(200%)}}g{transform-box:stroke-box;animation:m 2s linear}</style><g><polyline points="50,40 52,40 28,50" stroke="black" stroke-width="52" stroke-linecap="round" stroke-linejoin="bevel" fill="none"/></g></svg>"##;
    let sc_10 = vecanim_compiler::svg_anim::sample_svg_at(semi_cap, 1.0, None);
    assert!(
        sc_10.contains("translate(60 0)"),
        "exact round-cap semicircle stroke-box width must be 60 -> translate(60 0): {sc_10}"
    );

    let coinc_arc = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 140 40"><circle r="4"><animateMotion path="M10 20 A10 10 0 0 1 10 20 L110 20" dur="2s"/></circle></svg>"##;
    let ca_10 = vecanim_compiler::svg_anim::sample_svg_at(coinc_arc, 1.0, None);
    assert!(
        ca_10.contains("translate(60 20)"),
        "coincident-endpoint arc must be omitted so midpoint is (60,20): {ca_10}"
    );

    let utf8_hex = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect width="20" height="20" fill="#ff000０"><animate attributeName="opacity" from="1" to="0.5" dur="1s"/></rect></svg>"##;
    let uh_asset = compile_svg(utf8_hex, CompileOptions::default()).unwrap();
    assert!(uh_asset.anim.is_some());

    let zero_r_bleed = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><circle cx="-200" cy="50" r="0"><animate attributeName="opacity" from="1" to="0.5" dur="1s"/></circle></svg>"##;
    let zrb_asset = compile_svg(zero_r_bleed, CompileOptions::default()).unwrap();
    assert_eq!(
        zrb_asset.anim.unwrap().bleed_fraction,
        0.0,
        "unrendered r=0 circle must not inflate bleed_fraction"
    );

    let nested_svg_bleed = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><svg width="100" height="100" viewBox="0 0 1000 1000"><rect width="1000" height="1000"><animate attributeName="opacity" from="1" to="0.5" dur="1s"/></rect></svg></svg>"##;
    let nsb_asset = compile_svg(nested_svg_bleed, CompileOptions::default()).unwrap();
    assert_eq!(
        nsb_asset.anim.unwrap().bleed_fraction,
        0.0,
        "nested <svg viewBox=0 0 1000 1000> fit into 100x100 must have bleed_fraction == 0"
    );

    let inch_sw_bleed = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect x="5" y="5" width="90" height="90" fill="none" stroke="black" stroke-width="0.5in"><animate attributeName="opacity" from="1" to="0.5" dur="1s"/></rect></svg>"##;
    let isb_asset = compile_svg(inch_sw_bleed, CompileOptions::default()).unwrap();
    assert!(
        isb_asset.anim.unwrap().bleed_fraction > 0.15,
        "stroke-width=0.5in (48px) must report bleed > 0.15, got {}",
        isb_asset.anim.unwrap().bleed_fraction
    );
}

#[test]
fn round38_full_review_p1_p2_regressions() {
    use vecanim_ir::{
        IrChannel, IrColor, IrDirection, IrGeom, IrKeyframe, IrLineCap, IrLineJoin, IrNode, IrPaint, IrScene,
        IrSegEasing, IrShape, IrTrack, IrTrackTiming, IrTrackValue, PlaybackMode,
    };

    // 1. vecanim-ir: zero-duration Reverse track uses last keyframe during fill_backwards and first keyframe at/after end.
    let zero_rev_scene = IrScene {
        root_children: 0..1,
        nodes: vec![IrNode::Shape(IrShape {
            geom: IrGeom::Rect {
                x: 0.0,
                y: 0.0,
                w: 10.0,
                h: 10.0,
                rx: 0.0,
                ry: 0.0,
            },
            fill: IrPaint::Solid(IrColor::rgba(255, 0, 0, 255)),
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
            transform: vecanim_ir::IDENTITY_TRANSFORM,
            opacity: 1.0,
            visible: true,
            clip_id: None,
            mask_id: None,
        })],
        gradients: Vec::new(),
        clip_paths: Vec::new(),
        masks: Vec::new(),
        tracks: vec![IrTrack {
            target_node: 0,
            channel: IrChannel::Opacity,
            timing: IrTrackTiming {
                begin_ms: 1000,
                dur_ms: 0,
                cycle_period_ms: None,
                active_dur_ms: Some(0),
                fill_forwards: true,
                fill_backwards: true,
                open_start_closed_end: false,
                direction: IrDirection::Reverse,
            },
            keyframes: vec![
                IrKeyframe {
                    time_ms: 0,
                    easing: IrSegEasing::Linear,
                    value: IrTrackValue::Scalar(0.0),
                },
                IrKeyframe {
                    time_ms: 0,
                    easing: IrSegEasing::Linear,
                    value: IrTrackValue::Scalar(1.0),
                },
            ],
        }],
        static_pose_time_ms: None,
        static_overrides: Vec::new(),
    };
    let ev_500 = zero_rev_scene.eval_at([0.0, 0.0, 10.0, 10.0], 500);
    let ev_1000 = zero_rev_scene.eval_at([0.0, 0.0, 10.0, 10.0], 1000);
    let ev_2000 = zero_rev_scene.eval_at([0.0, 0.0, 10.0, 10.0], 2000);
    if let IrNode::Shape(s) = &ev_500.nodes[0] {
        assert!(
            (s.opacity - 1.0).abs() < 1e-4,
            "zero-dur Reverse fill_backwards must hold 1.0, got {}",
            s.opacity
        );
    }
    if let IrNode::Shape(s) = &ev_1000.nodes[0] {
        assert!(
            s.opacity.abs() < 1e-4,
            "zero-dur Reverse at 1000ms must hold 0.0, got {}",
            s.opacity
        );
    }
    if let IrNode::Shape(s) = &ev_2000.nodes[0] {
        assert!(
            s.opacity.abs() < 1e-4,
            "zero-dur Reverse fill_forwards must hold 0.0, got {}",
            s.opacity
        );
    }

    // 2. vecanim/src/svg.rs: `[fill^="#"]` selector protection and `data-*` attribute preservation.
    let hash_sel = r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><style>[fill^="#"]{display:none}</style><rect width="32" height="32" fill="currentColor"/></svg>"##;
    let hs_out = vecanim::replace_current_color_fast(hash_sel, Rgb::new(255, 0, 0));
    assert!(
        hs_out.contains(r##"fill="currentColor""##) && hs_out.contains(r##"color="#ff0000""##),
        "[fill^=\"#\"] must keep fill=currentColor and inject root color: {hs_out}"
    );

    let data_attr = r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><style>rect{display:none}[data-color=currentColor]{display:inline}</style><rect width="32" height="32" data-color="currentColor" fill="currentColor"/></svg>"##;
    let da_out = vecanim::replace_current_color_fast(data_attr, Rgb::new(255, 0, 0));
    assert!(
        da_out.contains(r##"data-color="currentColor""##),
        "data-* attribute must not be rewritten: {da_out}"
    );
    assert!(
        da_out.contains(r##"fill="#ff0000""##),
        "fill attribute must be replaced: {da_out}"
    );

    // 3. svg_lower: `translateX(min(60px, 80px))`, gradient `<stop color="initial">`, empty `requiredExtensions=""` / `requiredFeatures=""`.
    let tf_min = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect width="20" height="100" fill="red" style="transform:translateX(min(60px, 80px))"/></svg>"##;
    let tm_asset = compile_svg(tf_min, CompileOptions::default()).unwrap();
    let tm_svg = vecanim::emit_svg(&tm_asset, RenderOptions::default());
    assert!(
        tm_svg.contains("translateX(min(60px, 80px))") || tm_svg.contains("translate(60"),
        "translateX(min(60px, 80px)) must not be silently dropped: {tm_svg}"
    );

    let stop_init = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><defs><linearGradient id="g" color="transparent"><stop offset="0" color="initial" stop-color="currentColor"/><stop offset="1" color="initial" stop-color="currentColor"/></linearGradient></defs><rect width="100" height="100" fill="url(#g)"/></svg>"##;
    let si_asset = compile_svg(stop_init, CompileOptions::default()).unwrap();
    let si_px = rasterize_rgba(
        &si_asset,
        100,
        100,
        RenderOptions {
            color: Some(Rgb::new(0, 0, 0)),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        &si_px[(50 * 100 + 50) * 4..(50 * 100 + 50) * 4 + 4],
        &[0, 0, 0, 255],
        "stop color=initial must not inherit transparent from gradient"
    );

    let empty_req = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect width="20" height="20" fill="red" requiredExtensions=""/><rect width="20" height="20" fill="blue" requiredFeatures=""/></svg>"##;
    let er_asset = compile_svg(empty_req, CompileOptions::default()).unwrap();
    let er_px = rasterize_rgba(&er_asset, 20, 20, RenderOptions::default()).unwrap();
    assert_eq!(
        er_px[(10 * 20 + 10) * 4 + 3],
        0,
        "empty requiredExtensions/requiredFeatures must evaluate false"
    );

    // 4. svg_anim: periodic restart truncates syncbase `pulse.end`; `whenNotActive` period propagates to indirect `c`;
    // mixed one-shot + cyclic begin enters IntroLoop; CSS implicit transform keyframe preserves underlying SMIL transform;
    // discrete animateMotion interior corner uses outgoing tangent; dynamic nested `<svg preserveAspectRatio>` in ref-box;
    // 270deg arc `pathLength` dash accuracy; `step-start` visibility delay backwards-fill; planar `matrix3d` in `@keyframes`;
    // nested `<svg overflow="hidden">` bleed; miter polyline bleed; round-cap diagonal line zero excess bleed.
    let per_trunc = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect id="box" width="24" height="24"><set id="tick" attributeName="fill" to="red" begin="0s;tick.end" dur="1s"/><animate id="pulse" attributeName="opacity" from="1" to="0.5" begin="tick.begin" dur="4s"/></rect><discard href="#box" begin="pulse.end"/></svg>"##;
    let pt_15 = vecanim_compiler::svg_anim::sample_svg_at(per_trunc, 1.5, None);
    assert!(
        !pt_15.contains("<rect"),
        "periodic restart of pulse at 1s must trigger discard at 1s so rect is gone at 1.5s: {pt_15}"
    );

    let wna_chain = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24"><set id="a" attributeName="fill" to="red" begin="0s;a.end" dur="1s"/><set id="b" attributeName="stroke" to="black" begin="a.begin" dur="1.5s" restart="whenNotActive"/><set id="c" attributeName="stroke-width" to="1" begin="b.begin" dur="0.25s"/><set attributeName="opacity" to="0" begin="c.begin" dur="0.5s" end="1.75s"/></rect></svg>"##;
    let wc_125 = vecanim_compiler::svg_anim::sample_svg_at(wna_chain, 1.25, None);
    assert!(
        !wc_125.contains(r##"opacity="0""##),
        "whenNotActive 2s period must propagate through c so no spurious 1s instance occurs at 1.25s: {wc_125}"
    );

    let mixed_oneshot = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24"><set id="tick" attributeName="fill" to="red" begin="0s;tick.end" dur="1s"/><set attributeName="opacity" to="0" begin="0.5s;tick.begin" dur="0.2s"/></rect></svg>"##;
    let mo_spec = vecanim_compiler::svg_anim::inspect_svg_animation(mixed_oneshot).unwrap();
    assert!(
        matches!(mo_spec.mode, PlaybackMode::IntroLoop { .. }),
        "mixed one-shot + cyclic begin must be IntroLoop, not pure Loop: {:?}",
        mo_spec.mode
    );

    let smil_css_rb = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 40"><style>@keyframes move{to{transform:translateX(80px)}}@keyframes shift{from,to{transform:translateX(100%)}}g{transform-box:fill-box;animation:shift 2s linear}#b{animation:move 2s linear}</style><g><rect width="10" height="10"/><rect id="b" width="10" height="10"><animateTransform attributeName="transform" type="translate" from="80 0" to="80 0" dur="2s"/></rect></g></svg>"##;
    let scr_10 = vecanim_compiler::svg_anim::sample_svg_at(smil_css_rb, 1.0, None);
    assert!(
        scr_10.contains("translate(90 0)"),
        "implicit CSS keyframe must inherit underlying SMIL translate(80,0) -> parent width 90: {scr_10}"
    );

    let disc_corner = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 120"><rect width="20" height="4"><animateMotion path="M10 10 H90 V90" calcMode="discrete" rotate="auto" dur="3s"/></rect></svg>"##;
    let dc_15 = vecanim_compiler::svg_anim::sample_svg_at(disc_corner, 1.5, None);
    assert!(
        dc_15.contains("rotate(90)"),
        "discrete animateMotion at corner (90,10) must use outgoing 90deg tangent: {dc_15}"
    );

    let dyn_par = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 420 120"><style>@keyframes shift{from,to{transform:translateX(100%)}}g{transform-box:fill-box;animation:shift 2s linear}</style><g><rect width="10" height="10"/><svg width="200" height="100" viewBox="0 0 100 100" preserveAspectRatio="xMinYMid meet"><set attributeName="preserveAspectRatio" to="xMaxYMid meet" begin="0s" dur="2s"/><rect width="100" height="100"/></svg></g></svg>"##;
    let dp_10 = vecanim_compiler::svg_anim::sample_svg_at(dyn_par, 1.0, None);
    assert!(
        dp_10.contains("translate(200 0)"),
        "dynamic preserveAspectRatio=xMaxYMid must place child at x=100..200 -> parent translate(200 0): {dp_10}"
    );

    let arc_pl = r##"<svg xmlns="http://www.w3.org/2000/svg" width="820" height="820" viewBox="0 0 820 820"><path d="M810 410 A400 400 0 1 1 410 10" fill="none" stroke="black" stroke-width="6" pathLength="300" stroke-dasharray="1 1"/></svg>"##;
    let apl_asset = compile_svg(arc_pl, CompileOptions::default()).unwrap();
    let apl_out = vecanim::emit_svg(&apl_asset, RenderOptions::default());
    let da_start = apl_out.find("stroke-dasharray=\"").unwrap() + "stroke-dasharray=\"".len();
    let da_str = &apl_out[da_start..da_start + apl_out[da_start..].find('"').unwrap()];
    let dash_val: f32 = da_str
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        (dash_val - std::f32::consts::TAU).abs() < 0.005,
        "270deg arc R=400 pathLength=300 dash must be ~TAU, got {dash_val}"
    );

    let step_start_vis = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><style>@keyframes show{from{visibility:hidden}to{visibility:visible}}rect{animation:show 1s step-start 2s both}</style><rect width="20" height="20" fill="red"/></svg>"##;
    let ssv_asset = compile_svg(step_start_vis, CompileOptions::default()).unwrap();
    let ssv_delay = rasterize_rgba(
        &ssv_asset,
        20,
        20,
        RenderOptions {
            time_ms: Some(1000),
            ..Default::default()
        },
    )
    .unwrap();
    let ssv_active = rasterize_rgba(
        &ssv_asset,
        20,
        20,
        RenderOptions {
            time_ms: Some(2000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        ssv_delay[(10 * 20 + 10) * 4 + 3],
        0,
        "step-start visibility with 2s delay + both must stay hidden during delay"
    );
    assert_eq!(
        ssv_active[(10 * 20 + 10) * 4 + 3],
        255,
        "step-start visibility must become visible immediately at 2000ms"
    );

    let m3d_kf = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><style>@keyframes move{from{transform:translateX(0px)}to{transform:matrix3d(1,0,0,0,0,1,0,0,0,0,1,0,80,0,0,1)}}rect{animation:move 1s linear forwards}</style><rect width="20" height="20" fill="red"/></svg>"##;
    let m3k_mid = vecanim_compiler::svg_anim::sample_svg_at(m3d_kf, 0.5, None);
    let m3k_px = render_resvg_rgba(&m3k_mid, 100, 100);
    assert_eq!(
        &m3k_px[(10 * 100 + 50) * 4..(10 * 100 + 50) * 4 + 4],
        &[255, 0, 0, 255],
        "matrix3d(tx=80) at 0.5s must translate to x=40..60: {m3k_mid}"
    );

    let nested_clip_bleed = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><svg width="100" height="100" overflow="hidden"><rect width="200" height="100"><animate attributeName="x" values="0;-100" dur="1s" fill="freeze"/></rect></svg></svg>"##;
    let ncb_asset = compile_svg(nested_clip_bleed, CompileOptions::default()).unwrap();
    assert_eq!(
        ncb_asset.anim.unwrap().bleed_fraction,
        0.0,
        "nested <svg overflow=hidden> must clip bleed to 0"
    );

    let miter_bleed = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><polyline points="30,75 50,15 70,75" fill="none" stroke="black" stroke-width="20" stroke-linejoin="miter" stroke-miterlimit="4"><animate attributeName="opacity" values="0.5;1" dur="1s"/></polyline></svg>"##;
    let mb_asset = compile_svg(miter_bleed, CompileOptions::default()).unwrap();
    assert!(
        mb_asset.anim.unwrap().bleed_fraction > 0.16,
        "sharp miter tip extending to y=-16.6 must report bleed > 0.16, got {}",
        mb_asset.anim.unwrap().bleed_fraction
    );

    let diag_round_line = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><line x1="25" y1="25" x2="75" y2="75" stroke="black" stroke-width="50" stroke-linecap="round"><animate attributeName="opacity" values="0.5;1" dur="1s"/></line></svg>"##;
    let drl_asset = compile_svg(diag_round_line, CompileOptions::default()).unwrap();
    assert_eq!(
        drl_asset.anim.unwrap().bleed_fraction,
        0.0,
        "diagonal line with round caps fitting exactly [0,100]^2 must report bleed == 0"
    );
}

#[test]
fn round39_full_review_p1_p2_regressions() {
    use vecanim_ir::{
        AnimationSpec, IrAnimHeader, IrColor, IrPayload, PlaybackMode, PlaybackOptions, RestAnchor,
        lerp_color,
    };

    // 1. vecanim-ir: IntroLoop with intro_frames=0 samples [0, 500]; effective_duration_secs 20ms at 0.1x = 0.2s; premultiplied lerp_color.
    let zero_intro_h = IrAnimHeader {
        spec: AnimationSpec::new(
            PlaybackMode::IntroLoop {
                intro_ms: 0.0,
                loop_ms: 1000.0,
                intro_frames: 0,
            },
            2,
        ),
        loop_steady_offset_ms: 0,
        rest_anchor: RestAnchor::Start,
        bleed_fraction: 0.0,
    };
    assert_eq!(zero_intro_h.sample_time_ms_for_frame(0, 2), 0);
    assert_eq!(zero_intro_h.sample_time_ms_for_frame(1, 2), 500);

    let short_spec = AnimationSpec::new(PlaybackMode::Loop { duration_ms: 20.0 }, 2);
    let slow_opts = PlaybackOptions {
        speed: 0.1,
        ..PlaybackOptions::default()
    };
    assert!(
        (slow_opts.effective_duration_secs(short_spec) - 0.2).abs() < 1e-4,
        "20ms at 0.1x speed must be 0.2s"
    );

    let premul_mid =
        lerp_color(IrColor::rgba(255, 0, 0, 0), IrColor::rgba(0, 0, 255, 255), 0.5).resolve([0; 4]);
    assert_eq!(
        premul_mid,
        [0, 0, 255, 128],
        "premultiplied color lerp must not bleed transparent red into blue"
    );

    // 2. vecanim/src/svg.rs: `[data-fill="currentColor"]` untouched, `[style*="fill:#"]` protected via root color, unrelated `[fill="#00ff00"]` does not block direct replacement.
    let data_sel = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><style>[data-fill="currentColor"]{display:none}</style><rect data-fill="currentColor" width="100" height="100" fill="currentColor"/></svg>"##;
    let ds_out = vecanim::replace_current_color_fast(data_sel, Rgb::new(255, 0, 0));
    assert!(
        ds_out.contains(r##"[data-fill="currentColor"]"##)
            && ds_out.contains(r##"data-fill="currentColor""##),
        "CSS/XML data-* attr selector must stay intact: {ds_out}"
    );
    assert!(
        ds_out.contains(r##"fill="#ff0000""##),
        "fill attr must still be recolored: {ds_out}"
    );

    let style_hash_sel = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><style>[style*="fill:#"]{display:none}</style><rect width="100" height="100" style="fill:currentColor"/></svg>"##;
    let shs_out = vecanim::replace_current_color_fast(style_hash_sel, Rgb::new(255, 0, 0));
    assert!(
        shs_out.contains(r##"style="fill:currentColor""##) && shs_out.contains(r##"color="#ff0000""##),
        "[style*=\"fill:#\"] must use root color injection: {shs_out}"
    );

    let green_sel = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><style>[fill="#00ff00"]{display:none}</style><rect width="100" height="100" color="blue" fill="currentColor"/></svg>"##;
    let gs_out = vecanim::replace_current_color_fast(green_sel, Rgb::new(255, 0, 0));
    assert!(
        gs_out.contains(r##"fill="#ff0000""##),
        "unrelated [fill=\"#00ff00\"] must allow direct #ff0000 replacement: {gs_out}"
    );

    // 3. svg_lower: gradient template `href` inherits referencing `color`, `rotate3d(0,0,1,180deg)`, `scale3d(1,1,0)` singular, `width:min(20px,-2px)` clamps to 0.
    let grad_href_cc = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><defs><linearGradient id="a" color="red"><stop offset="0" stop-color="currentColor"/><stop offset="1" stop-color="currentColor"/></linearGradient><linearGradient id="b" href="#a" color="blue"/></defs><rect width="100" height="100" fill="url(#b)"/></svg>"##;
    let ghc_asset = compile_svg(grad_href_cc, CompileOptions::default()).unwrap();
    let ghc_px = rasterize_rgba(&ghc_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        &ghc_px[(50 * 100 + 50) * 4..(50 * 100 + 50) * 4 + 4],
        &[0, 0, 255, 255],
        "inherited stops must inherit color=blue from referencing gradient #b"
    );

    let rot3d = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect x="10" y="10" width="30" height="20" fill="red" style="transform-origin:50px 50px;transform:rotate3d(0,0,1,180deg)"/></svg>"##;
    let r3d_asset = compile_svg(rot3d, CompileOptions::default()).unwrap();
    let r3d_px = rasterize_rgba(&r3d_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        &r3d_px[(80 * 100 + 75) * 4..(80 * 100 + 75) * 4 + 4],
        &[255, 0, 0, 255],
        "rotate3d(0,0,1,180deg) around (50,50) must move rect to [60,90]x[70,90]"
    );
    assert_eq!(r3d_px[(20 * 100 + 25) * 4 + 3], 0, "original rect location must be empty");

    let sc3d_zero = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect width="20" height="20" fill="red" style="transform:scale3d(1,1,0)"/></svg>"##;
    let s3z_asset = compile_svg(sc3d_zero, CompileOptions::default()).unwrap();
    let s3z_px = rasterize_rgba(&s3z_asset, 20, 20, RenderOptions::default()).unwrap();
    assert_eq!(
        s3z_px[(10 * 20 + 10) * 4 + 3],
        0,
        "singular scale3d(1,1,0) must not render rect"
    );

    let neg_min_w = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect width="20" height="20" fill="red" style="width:min(20px,-2px)"/></svg>"##;
    let nmw_asset = compile_svg(neg_min_w, CompileOptions::default()).unwrap();
    let nmw_px = rasterize_rgba(&nmw_asset, 20, 20, RenderOptions::default()).unwrap();
    assert_eq!(
        nmw_px[(10 * 20 + 10) * 4 + 3],
        0,
        "width:min(20px,-2px) must clamp to 0 instead of falling back to XML width=20"
    );

    // 4. svg_anim: `<mpath>` to path with SMIL-only `d`, infinite `<animateMotion>` `restart=always` 2s loop,
    // SMIL `<set attributeName="transform-origin">`, radialGradient `fx` `% + px` additive, static rest-anchor default `x=0`,
    // 30-deep `<use>` chain polynomial time, `transform:none !important` beating SMIL in ref-box,
    // `stroke-width="10%"` under animated viewBox, `translateX(0px) -> rotate(360deg)` implicit 0%,
    // straight `<path>` miter bleed, and compact negative `<polygon points="10-20 ...">` bleed.
    let smil_mpath_only = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><defs><path id="p"><set attributeName="d" to="M10 50H90"/></path></defs><circle r="5"><animateMotion begin="1s" dur="2s"><mpath href="#p"/></animateMotion></circle></svg>"##;
    let smo_20 = vecanim_compiler::svg_anim::sample_svg_at(smil_mpath_only, 2.0, None);
    assert!(
        smo_20.contains("translate(50 50)"),
        "mpath to path with SMIL-only d must reach (50,50) at 2s: {smo_20}"
    );

    let inf_mot_restart = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><circle r="5"><animateMotion id="m" path="M10 50H90" begin="0s;m.begin+2s" dur="5s" repeatCount="indefinite"/></circle></svg>"##;
    let imr_spec = vecanim_compiler::svg_anim::inspect_svg_animation(inf_mot_restart).unwrap();
    assert!(
        matches!(imr_spec.mode, PlaybackMode::Loop { duration_ms } if (duration_ms - 2000.0).abs() < 1.0),
        "infinite animateMotion with periodic restart every 2s must report Loop 2000ms: {:?}",
        imr_spec.mode
    );

    let smil_origin_set = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><circle cx="70" cy="50" r="5" transform-origin="10px 10px"><set attributeName="transform-origin" to="50px 50px"/><animateTransform attributeName="transform" type="rotate" from="0" to="180" dur="2s"/></circle></svg>"##;
    let sos_10 = vecanim_compiler::svg_anim::sample_svg_at(smil_origin_set, 1.0, None);
    assert!(
        sos_10.contains("translate(50 50)"),
        "SMIL <set transform-origin=50px 50px> must pivot at (50,50): {sos_10}"
    );

    let fx_pct_add = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><defs><radialGradient id="g" gradientUnits="userSpaceOnUse" cx="50" cy="50" r="50" fy="50"><stop stop-color="white"/><stop offset="1" stop-color="black"/><set attributeName="fx" to="50%"/><animate attributeName="fx" from="0" to="20" dur="2s" additive="sum"/></radialGradient></defs><rect width="100" height="100" fill="url(#g)"/></svg>"##;
    let fpa_10 = vecanim_compiler::svg_anim::sample_svg_at(fx_pct_add, 1.0, None);
    assert!(fpa_10.contains(r##"fx="60""##), "fx=50% + 10 must equal 60: {fpa_10}");

    let anim_x_freeze = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect width="20" height="20"><animate attributeName="x" from="0" to="80" dur="1s" fill="freeze"/></rect></svg>"##;
    let static_x_default = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect width="20" height="20"/></svg>"##;
    assert_eq!(
        vecanim_compiler::svg_anim::inspect_svg_rest_anchor(anim_x_freeze, Some(static_x_default)),
        RestAnchor::Start,
        "omitted static x defaults to 0 matching from=0 -> RestAnchor::Start"
    );

    let mut use_chain = String::from(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100"><style>use{transform-box:fill-box;transform:translateX(10%)}g{transform-box:fill-box;animation:slide 2s linear}@keyframes slide{from{transform:translateX(0%)}to{transform:translateX(100%)}}</style><defs><rect id="u0" width="10" height="10"/>"##,
    );
    for i in 1..30 {
        use std::fmt::Write;
        let _ = write!(use_chain, r##"<use id="u{i}" href="#u{}"/>"##, i - 1);
    }
    use_chain.push_str(r##"</defs><g><use href="#u29"/></g></svg>"##);
    let uc_10 = vecanim_compiler::svg_anim::sample_svg_at(&use_chain, 1.0, None);
    assert!(
        uc_10.contains("translate("),
        "30-level <use> chain must finish in polynomial time: {uc_10}"
    );

    let imp_none_rb = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100"><style>g{transform-box:fill-box;animation:slide 2s linear}@keyframes slide{from{transform:translateX(0%)}to{transform:translateX(100%)}}</style><g><rect width="40" height="20" style="transform:none !important"><animateTransform attributeName="transform" type="scale" from="1" to="5" dur="2s"/></rect></g></svg>"##;
    let inr_10 = vecanim_compiler::svg_anim::sample_svg_at(imp_none_rb, 1.0, None);
    assert!(
        inr_10.contains("translate(20 0)"),
        "transform:none !important must block SMIL scale in parent ref-box -> translate(20 0): {inr_10}"
    );

    let pct_sw_vb = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100"><animate attributeName="viewBox" values="0 0 100 100;0 0 200 200" dur="1s" fill="freeze"/><line x1="10" y1="50" x2="90" y2="50" stroke="black" stroke-width="10%"/></svg>"##;
    let psv_asset = compile_svg(pct_sw_vb, CompileOptions::default()).unwrap();
    assert!(
        matches!(psv_asset.payload, IrPayload::BakedFrames { .. }),
        "percentage stroke-width under animated root viewBox must fall back to BakedFrames"
    );

    let impl_tx_rot = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><style>rect{transform:translateX(0px);transform-origin:50px 50px;animation:spin 1s linear both}@keyframes spin{to{transform:rotate(360deg)}}</style><rect x="70" y="45" width="20" height="10" fill="red"/></svg>"##;
    let itr_asset = compile_svg(impl_tx_rot, CompileOptions::default()).unwrap();
    assert!(
        matches!(itr_asset.payload, IrPayload::BakedFrames { .. }),
        "translateX(0px) -> rotate(360deg) function-list mismatch must fall back to BakedFrames"
    );
    let itr_mid_svg = vecanim_compiler::svg_anim::sample_svg_at(impl_tx_rot, 0.5, None);
    let itr_mid_asset = compile_svg(&itr_mid_svg, CompileOptions::default()).unwrap();
    let itr_mid = rasterize_rgba(&itr_mid_asset, 100, 100, RenderOptions::default()).unwrap();
    assert_eq!(
        &itr_mid[(50 * 100 + 80) * 4..(50 * 100 + 80) * 4 + 4],
        &[255, 0, 0, 255],
        "translateX(0px) -> rotate(360deg) matrix interpolation must keep rect at (80,50)"
    );
    assert_eq!(itr_mid[(50 * 100 + 20) * 4 + 3], 0, "must not rotate to (20,50)");

    let path_miter_bleed = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><path d="M26 82 L50 12 L74 82" fill="none" stroke="black" stroke-width="20" stroke-linejoin="miter" stroke-miterlimit="4"><animate attributeName="opacity" values="0.5;1" dur="1s"/></path></svg>"##;
    let pmb_asset = compile_svg(path_miter_bleed, CompileOptions::default()).unwrap();
    assert!(
        pmb_asset.anim.unwrap().bleed_fraction > 0.18,
        "straight path sharp miter bleed must be > 0.18, got {}",
        pmb_asset.anim.unwrap().bleed_fraction
    );

    let compact_neg_poly = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><polygon points="10-20 90-20 50,80"><animate attributeName="opacity" values="0.5;1" dur="1s"/></polygon></svg>"##;
    let cnp_asset = compile_svg(compact_neg_poly, CompileOptions::default()).unwrap();
    assert!(
        cnp_asset.anim.unwrap().bleed_fraction > 0.19,
        "compact negative polygon y=-20 must report bleed > 0.19, got {}",
        cnp_asset.anim.unwrap().bleed_fraction
    );
}

#[test]
fn real_asset_svg_and_runtime_regressions() {
    // 1. `<clipPath clipPathUnits="objectBoundingBox" transform="...">` applies `cp.transform`
    // in parent user space before the OBB matrix (matching resvg in both alloc and stream paths).
    let obb_clip_tx = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
        <defs><clipPath id="c" clipPathUnits="objectBoundingBox" transform="translate(30, 0)">
            <rect x="0" y="0" width="0.5" height="1"/>
        </clipPath></defs>
        <rect x="10" y="10" width="80" height="80" fill="red" clip-path="url(#c)"/>
    </svg>"##;
    let oct_asset = compile_svg(obb_clip_tx, CompileOptions::default()).unwrap();
    let oct_got = rasterize_rgba(&oct_asset, 100, 100, RenderOptions::default()).unwrap();
    let oct_ref = render_resvg_rgba(obb_clip_tx, 100, 100);
    assert!(premul_mae(&oct_got, &oct_ref) < 0.5, "OBB clipPath transform must match resvg");
    // Clipped x range is [10 + 30, 10 + 30 + 0.5*80] = [40, 80].
    assert_eq!(oct_got[(50 * 100 + 25) * 4 + 3], 0, "x=25 must be clipped out");
    assert_eq!(
        &oct_got[(50 * 100 + 60) * 4..(50 * 100 + 60) * 4 + 4],
        &[255, 0, 0, 255],
        "x=60 must be visible"
    );

    // 2. Unbounded `userSpaceOnUse` mask `emit_svg` emits explicit mask region covering geometry
    // beyond SVG's default `[-10%, 110%]` mask box.
    let unbounded_mask_scene = IrScene {
        root_children: 0..1,
        nodes: vec![
            IrNode::Shape(IrShape {
                geom: IrGeom::Rect {
                    x: -40.0,
                    y: 10.0,
                    w: 180.0,
                    h: 80.0,
                    rx: 0.0,
                    ry: 0.0,
                },
                fill: IrPaint::Solid(IrColor::rgba(0, 180, 0, 255)),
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
                mask_id: Some(0),
            }),
            IrNode::Shape(IrShape {
                geom: IrGeom::Rect {
                    x: -40.0,
                    y: 10.0,
                    w: 180.0,
                    h: 80.0,
                    rx: 0.0,
                    ry: 0.0,
                },
                fill: IrPaint::Solid(IrColor::rgba(255, 255, 255, 255)),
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
            }),
        ],
        gradients: Vec::new(),
        clip_paths: Vec::new(),
        masks: vec![IrMask {
            children: 1..2,
            alpha_mask: true,
            inverted: false,
            mask_units_user_space: true,
            content_units_user_space: true,
            bounds: None,
        }],
        tracks: Vec::new(),
        static_pose_time_ms: None,
        static_overrides: Vec::new(),
    };
    let um_asset = CompiledAsset {
        view_box: [-50.0, 0.0, 200.0, 100.0],
        width: Some(200.0),
        height: Some(100.0),
        flags: AssetFlags::default(),
        anim: None,
        payload: IrPayload::Vector(unbounded_mask_scene),
    };
    let um_svg = emit_svg(&um_asset, RenderOptions::default());
    assert!(
        um_svg.contains(r##"maskUnits="userSpaceOnUse""##) && um_svg.contains(r##"width=""##),
        "unbounded userSpaceOnUse mask must emit explicit region attrs: {um_svg}"
    );
    let um_got = rasterize_rgba(&um_asset, 100, 50, RenderOptions::default()).unwrap();
    let um_ref = render_resvg_rgba(&um_svg, 100, 50);
    assert!(
        premul_mae(&um_got, &um_ref) < 0.5,
        "unbounded userSpaceOnUse mask emit_svg must match rasterizer"
    );

    // 3. Curved stroke ribbon AA avoids double-counted coverage across cubic curves (kubai-line).
    let curved_stroke = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000000" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round">
        <path d="M12 3C7 3 3 7 3 12s4 9 9 9 9-4 9-9-4-9-9-9Z"/>
        <path d="M8 14c1.2 2 6.8 2 8 0"/>
    </svg>"##;
    let cs_asset = compile_svg(curved_stroke, CompileOptions::default()).unwrap();
    let cs_got = rasterize_rgba(&cs_asset, 64, 64, RenderOptions::default()).unwrap();
    let cs_ref = render_resvg_rgba(curved_stroke, 64, 64);
    assert!(
        premul_mae(&cs_got, &cs_ref) < 1.2,
        "curved stroke ribbon AA must match resvg closely, mae={}",
        premul_mae(&cs_got, &cs_ref)
    );

    // 4. `to`-only SMIL `<animate>` lowers natively to Vector IR (line-md pattern).
    let to_only_smil = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
        <path stroke-dasharray="20" stroke-dashoffset="20" d="M2 12H22">
            <animate attributeName="stroke-dashoffset" to="0" dur="0.4s" fill="freeze"/>
        </path>
    </svg>"##;
    let tos_asset = compile_svg(to_only_smil, CompileOptions::default()).unwrap();
    assert!(
        matches!(tos_asset.payload, IrPayload::Vector(_)),
        "to-only SMIL animate must lower to Vector IR"
    );
    let tos_0 = rasterize_rgba(
        &tos_asset,
        24,
        24,
        RenderOptions {
            time_ms: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let tos_mid = rasterize_rgba(
        &tos_asset,
        24,
        24,
        RenderOptions {
            time_ms: Some(200),
            ..Default::default()
        },
    )
    .unwrap();
    let tos_end = rasterize_rgba(
        &tos_asset,
        24,
        24,
        RenderOptions {
            time_ms: Some(400),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(tos_0[(12 * 24 + 6) * 4 + 3], 0, "t=0 must be undrawn");
    assert!(
        tos_mid[(12 * 24 + 6) * 4 + 3] > 200 && tos_mid[(12 * 24 + 18) * 4 + 3] == 0,
        "t=200ms must draw first half"
    );
    assert!(tos_end[(12 * 24 + 18) * 4 + 3] > 200, "t=400ms must draw full line");

    // 5. `href` takes precedence over `xlink:href`, and duplicate IDs resolve to first in document order.
    let href_and_dup = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 40 20">
        <defs>
            <rect id="wrong" width="16" height="16" fill="red"/>
            <rect id="right" width="16" height="16" fill="lime"/>
            <rect id="dup" width="16" height="16" fill="blue"/>
            <rect id="dup" width="16" height="16" fill="red"/>
        </defs>
        <use x="2" y="2" xlink:href="#wrong" href="#right"/>
        <use x="22" y="2" href="#dup"/>
    </svg>"##;
    let hd_asset = compile_svg(href_and_dup, CompileOptions::default()).unwrap();
    let hd_px = rasterize_rgba(&hd_asset, 40, 20, RenderOptions::default()).unwrap();
    assert_eq!(
        &hd_px[(10 * 40 + 10) * 4..(10 * 40 + 10) * 4 + 4],
        &[0, 255, 0, 255],
        "href must take precedence over xlink:href"
    );
    assert_eq!(
        &hd_px[(10 * 40 + 30) * 4..(10 * 40 + 30) * 4 + 4],
        &[0, 0, 255, 255],
        "duplicate ID must resolve to first element"
    );

    // 6. Empty gradient fallback color/currentColor, cross-type gradient href, and invalid XML gradientTransform="none".
    let grad_edge = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 60 20" color="blue">
        <defs>
            <linearGradient id="empty"/>
            <radialGradient id="src" cx="0.2" cy="0.2" r="0.8" gradientTransform="translate(0.5, 0)">
                <stop offset="0" stop-color="lime"/><stop offset="1" stop-color="lime"/>
            </radialGradient>
            <linearGradient id="cross" href="#src" gradientTransform="none"/>
        </defs>
        <rect x="0" y="0" width="20" height="20" fill="url(#empty) green"/>
        <rect x="20" y="0" width="20" height="20" fill="url(#empty) currentColor"/>
        <rect x="40" y="0" width="20" height="20" fill="url(#cross)"/>
    </svg>"##;
    let ge_asset = compile_svg(grad_edge, CompileOptions::default()).unwrap();
    let ge_px = rasterize_rgba(&ge_asset, 60, 20, RenderOptions::default()).unwrap();
    assert_eq!(
        &ge_px[(10 * 60 + 10) * 4..(10 * 60 + 10) * 4 + 4],
        &[0, 128, 0, 255],
        "0-stop gradient must use fallback color"
    );
    assert_eq!(
        &ge_px[(10 * 60 + 30) * 4..(10 * 60 + 30) * 4 + 4],
        &[0, 0, 255, 255],
        "0-stop gradient must use currentColor fallback"
    );
    assert_eq!(
        &ge_px[(10 * 60 + 50) * 4..(10 * 60 + 50) * 4 + 4],
        &[0, 255, 0, 255],
        "cross-type gradient href with gradientTransform=none must inherit stops"
    );

    // 7. Negative `<ellipse rx>` mirrors valid `ry`; root `systemLanguage` mismatch renders empty.
    let neg_ellipse = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 40">
        <ellipse cx="20" cy="20" rx="-5" ry="12" fill="red"/>
    </svg>"##;
    let ne_asset = compile_svg(neg_ellipse, CompileOptions::default()).unwrap();
    let ne_px = rasterize_rgba(&ne_asset, 40, 40, RenderOptions::default()).unwrap();
    assert_eq!(
        &ne_px[(20 * 40 + 28) * 4..(20 * 40 + 28) * 4 + 4],
        &[255, 0, 0, 255],
        "negative rx must mirror ry=12"
    );

    let root_lang = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" systemLanguage="xx-ZZ"><rect width="20" height="20" fill="red"/></svg>"##;
    let rl_asset = compile_svg(root_lang, CompileOptions::default()).unwrap();
    let rl_px = rasterize_rgba(&rl_asset, 20, 20, RenderOptions::default()).unwrap();
    assert!(
        rl_px.as_chunks::<4>().0.iter().all(|p| p[3] == 0),
        "mismatched root systemLanguage must render empty"
    );

    // 8. `<mask maskUnits="objectBoundingBox">` on a horizontal `<line>` masks out the degenerate bbox;
    // `emit_svg` preserves `opacity="0"` shape so OBB clip-path matches resvg.
    let line_mask = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 40">
        <mask id="m"><rect width="40" height="40" fill="white"/></mask>
        <line x1="2" y1="20" x2="38" y2="20" stroke="green" stroke-width="6" mask="url(#m)"/>
    </svg>"##;
    let lm_asset = compile_svg(line_mask, CompileOptions::default()).unwrap();
    let lm_px = rasterize_rgba(&lm_asset, 40, 40, RenderOptions::default()).unwrap();
    assert!(
        lm_px.as_chunks::<4>().0.iter().all(|p| p[3] == 0),
        "OBB mask on 0-height horizontal line must render empty"
    );

    let op0_bbox = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
        <clipPath id="c" clipPathUnits="objectBoundingBox"><circle cx="0.5" cy="0.5" r="0.45"/></clipPath>
        <g clip-path="url(#c)">
            <rect x="10" y="10" width="80" height="80" fill="red" opacity="0"/>
            <rect x="20" y="20" width="60" height="60" fill="green"/>
        </g>
    </svg>"##;
    let ob_asset = compile_svg(op0_bbox, CompileOptions::default()).unwrap();
    let ob_got = rasterize_rgba(&ob_asset, 100, 100, RenderOptions::default()).unwrap();
    let ob_emit = emit_svg(&ob_asset, RenderOptions::default());
    let ob_ref = render_resvg_rgba(&ob_emit, 100, 100);
    assert!(
        premul_mae(&ob_got, &ob_ref) < 0.5,
        "emit_svg must preserve opacity=0 OBB contribution: {ob_emit}"
    );
}

#[test]
fn tiled_half_band_rendering_matches_full_surface() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 36 36">
        <defs>
            <linearGradient id="g" x1="0" y1="0" x2="1" y2="1">
                <stop offset="0" stop-color="#ff6b2b"/>
                <stop offset="1" stop-color="#38bdf8"/>
            </linearGradient>
            <mask id="m" maskUnits="userSpaceOnUse" x="-10" y="-10" width="60" height="60">
                <rect x="-10" y="-10" width="60" height="60" fill="white"/>
                <circle cx="22" cy="18" r="7" fill="black"/>
            </mask>
        </defs>
        <g transform="rotate(-12 18 18)" mask="url(#m)">
            <rect x="4" y="6" width="24" height="24" rx="5" fill="url(#g)" stroke="#ffffff" stroke-width="2"/>
            <path d="M8 14 C12 8 24 8 28 18 C24 28 12 28 8 22 Z" fill="none" stroke="#fbbf24" stroke-width="2.2" stroke-linejoin="round"/>
        </g>
    </svg>"##;
    let bytes = compile_svg_to_bytes(svg, CompileOptions::default()).unwrap();
    let asset = CompiledAsset::decode(&bytes).unwrap();

    let mut full = vec![0x1082u16; 128 * 128];
    let mut full_surf = Rgb565Surface::new(128, 128, &mut full).unwrap();
    let mut scratch = vecanim::RenderScratch::with_capacity(2048, 2, 128 * 128);
    assert!(vecanim::render_asset_with_scratch(
        &asset,
        RenderOptions::default(),
        &mut full_surf,
        &mut scratch
    ));

    let mut tiled = vec![0x1082u16; 128 * 128];
    let (top, bot) = tiled.split_at_mut(128 * 64);
    let mut top_surf = Rgb565Surface::new(128, 64, top).unwrap();
    let mut bot_surf = Rgb565Surface::new(128, 64, bot).unwrap();
    let mut s0 = vecanim::RenderScratch::with_capacity(1024, 1, 128 * 64);
    let mut s1 = vecanim::RenderScratch::with_capacity(1024, 1, 128 * 64);
    assert!(vecanim::render_asset_tile_with_scratch(
        &asset,
        128,
        128,
        0,
        0,
        RenderOptions::default(),
        &mut top_surf,
        &mut s0
    ));
    assert!(vecanim::render_asset_tile_with_scratch(
        &asset,
        128,
        128,
        0,
        64,
        RenderOptions::default(),
        &mut bot_surf,
        &mut s1
    ));
    let mut diffs = 0usize;
    let mut max_lsb_diff = 0u8;
    for (&a, &b) in full.iter().zip(tiled.iter()) {
        if a != b {
            diffs += 1;
            let lsb = ((a >> 11) as u8)
                .abs_diff((b >> 11) as u8)
                .max((((a >> 5) & 0x3F) as u8).abs_diff(((b >> 5) & 0x3F) as u8))
                .max(((a & 0x1F) as u8).abs_diff((b & 0x1F) as u8));
            max_lsb_diff = max_lsb_diff.max(lsb);
        }
    }
    assert!(
        diffs <= 32 && max_lsb_diff <= 1,
        "stitched 128x64 tiles diverged beyond 1 RGB565 LSB: diffs={diffs} max_lsb_diff={max_lsb_diff}"
    );

    // Also verify zero-alloc `render_stream_tile` parity on a mask-free stroked SVG.
    let stream_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
        <path d="M4 12 C6 4 18 4 20 12 C18 20 6 20 4 12 Z" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>
    </svg>"##;
    let sbytes = compile_svg_to_bytes(stream_svg, CompileOptions::default()).unwrap();
    let aref = AssetRef::parse(&sbytes).unwrap();
    let opts = RenderOptions {
        color: Some(Rgb::new(0x38, 0xBD, 0xF8)),
        ..Default::default()
    };
    let mut s_full = vec![0u16; 128 * 128];
    let mut s_tiled = vec![0u16; 128 * 128];
    let mut c_full = [CellNode::default(); 512];
    let mut ov = [vecanim::NodeOverride::default(); 16];
    let mut sf = Rgb565Surface::new(128, 128, &mut s_full).unwrap();
    render_stream(&aref, opts, &mut sf, &mut c_full, &mut ov, None).unwrap();
    let (st, sb) = s_tiled.split_at_mut(128 * 64);
    let mut st_surf = Rgb565Surface::new(128, 64, st).unwrap();
    let mut sb_surf = Rgb565Surface::new(128, 64, sb).unwrap();
    vecanim::render_stream_tile(&aref, 128, 128, 0, 0, opts, &mut st_surf, &mut c_full, &mut ov, None)
        .unwrap();
    vecanim::render_stream_tile(&aref, 128, 128, 0, 64, opts, &mut sb_surf, &mut c_full, &mut ov, None)
        .unwrap();
    let mut s_diffs = 0usize;
    let mut s_max = 0u8;
    for (&a, &b) in s_full.iter().zip(s_tiled.iter()) {
        if a != b {
            s_diffs += 1;
            let [ar, ag, ab] = vecanim::rgb565_to_rgb888(a);
            let [br, bg, bb] = vecanim::rgb565_to_rgb888(b);
            s_max = s_max.max(ar.abs_diff(br).max(ag.abs_diff(bg)).max(ab.abs_diff(bb)));
        }
    }
    assert!(s_diffs <= 32 && s_max <= 8, "stream tile mismatch: diffs={s_diffs} max={s_max}");
}

#[test]
fn joint_review_core_regressions() {
    use vecanim::{
        RenderScratch, Rgb565Surface, Rgba8888Surface, SpanCallbackSurface, eval_asset_into,
        render_asset_tile_with_scratch, render_asset_with_scratch,
    };
    use vecanim_ir::{
        IrChannel, IrDirection, IrKeyframe, IrNode, IrPayload, IrSegEasing, IrStaticOverride, IrTrack,
        IrTrackTiming, IrTrackValue,
    };

    // #1: Steep 2-stop Pad linear gradient (`o1 - o0 = 1/256`, `f_dx = 256`) must not overflow i32.
    let steep_grad_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="1" viewBox="0 0 8 1">
        <defs>
            <linearGradient id="g" gradientUnits="userSpaceOnUse" x1="2" y1="0" x2="3" y2="0" spreadMethod="pad">
                <stop offset="0" stop-color="#000000"/>
                <stop offset="0.00390625" stop-color="#ffffff"/>
            </linearGradient>
        </defs>
        <rect width="8" height="1" fill="url(#g)"/>
    </svg>"##;
    let steep_asset = compile_svg(steep_grad_svg, CompileOptions::default()).unwrap();
    let steep_rgba = rasterize_rgba(&steep_asset, 8, 1, RenderOptions::default()).unwrap();
    assert_eq!(&steep_rgba[0..4], &[0, 0, 0, 255]);
    assert_eq!(&steep_rgba[7 * 4..8 * 4], &[255, 255, 255, 255]);

    // #2: Repeat linear gradient must not invert column 9 via incremental f32 drift.
    let repeat_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="1" viewBox="0 0 16 1">
        <defs>
            <linearGradient id="g" gradientUnits="userSpaceOnUse" x1="0.5" y1="0" x2="3.5" y2="0" spreadMethod="repeat">
                <stop offset="0" stop-color="#000000"/>
                <stop offset="1" stop-color="#ffffff"/>
            </linearGradient>
        </defs>
        <rect width="16" height="1" fill="url(#g)"/>
    </svg>"##;
    let repeat_asset = compile_svg(repeat_svg, CompileOptions::default()).unwrap();
    let repeat_rgba = rasterize_rgba(&repeat_asset, 16, 1, RenderOptions::default()).unwrap();
    assert_eq!(&repeat_rgba[9 * 4..10 * 4], &[0, 0, 0, 255], "repeat col 9 must stay black");

    // #3: Uniform-white group mask on RGB565 must preserve full-canvas vs tile compositing parity.
    let mut white_rects = String::new();
    for _ in 0..64 {
        white_rects.push_str(
            r##"<rect x="0" y="0" width="8" height="4" fill="#ffffff" fill-opacity="0.0117647"/>"##,
        );
    }
    let mask_rgb565_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="4" viewBox="0 0 8 4">
            <defs><mask id="m" maskUnits="userSpaceOnUse" x="0" y="0" width="8" height="4">
                <rect x="0" y="0" width="4" height="4" fill="#ffffff"/>
            </mask></defs>
            <g mask="url(#m)">{white_rects}</g>
        </svg>"##
    );
    let mask_asset = compile_svg(&mask_rgb565_svg, CompileOptions::default()).unwrap();
    let mut full_565 = vec![0u16; 8 * 4];
    let mut tile_565 = vec![0u16; 4 * 4];
    let mut s_full = RenderScratch::with_capacity(512, 2, 64);
    let mut s_tile = RenderScratch::with_capacity(512, 2, 64);
    render_asset_with_scratch(
        &mask_asset,
        RenderOptions::default(),
        &mut Rgb565Surface::new(8, 4, &mut full_565).unwrap(),
        &mut s_full,
    );
    render_asset_tile_with_scratch(
        &mask_asset,
        8,
        4,
        0,
        0,
        RenderOptions::default(),
        &mut Rgb565Surface::new(4, 4, &mut tile_565).unwrap(),
        &mut s_tile,
    );
    assert_ne!(full_565[0], 0, "masked offscreen accumulation must produce non-black gray");
    assert_eq!(tile_565[0], full_565[0], "left-half tile must match full-canvas RGB565 pixel");

    // #4: Switching from static pose (`static_overrides`) to animated evaluation reusing `scratch_nodes`.
    let mut reuse_asset = compile_svg(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4" viewBox="0 0 4 4">
            <rect x="0" y="0" width="2" height="4" fill="#ff0000"/>
            <rect x="2" y="0" width="2" height="4" fill="#00ff00"/>
        </svg>"##,
        CompileOptions::default(),
    )
    .unwrap();
    if let IrPayload::Vector(ref mut scene) = reuse_asset.payload {
        scene.static_overrides.push(IrStaticOverride {
            target_node: 0,
            channel: IrChannel::Visibility,
            value: IrTrackValue::Scalar(0.0),
        });
        scene.tracks.push(IrTrack {
            target_node: 1,
            channel: IrChannel::Opacity,
            timing: IrTrackTiming {
                begin_ms: 0,
                dur_ms: 1000,
                cycle_period_ms: None,
                active_dur_ms: Some(1000),
                fill_forwards: true,
                fill_backwards: true,
                open_start_closed_end: false,
                direction: IrDirection::Normal,
            },
            keyframes: vec![
                IrKeyframe {
                    time_ms: 0,
                    value: IrTrackValue::Scalar(1.0),
                    easing: IrSegEasing::Linear,
                },
                IrKeyframe {
                    time_ms: 1000,
                    value: IrTrackValue::Scalar(0.5),
                    easing: IrSegEasing::Linear,
                },
            ],
        });
    }
    let mut scratch_nodes: Vec<IrNode> = Vec::new();
    {
        let ev_static = eval_asset_into(&reuse_asset, RenderOptions::default(), &mut scratch_nodes).unwrap();
        let IrNode::Shape(s0) = &ev_static.nodes[0] else {
            panic!("expected shape 0")
        };
        assert!(!s0.visible);
    }
    {
        let ev_anim = eval_asset_into(
            &reuse_asset,
            RenderOptions {
                time_ms: Some(0),
                ..Default::default()
            },
            &mut scratch_nodes,
        )
        .unwrap();
        let IrNode::Shape(s0) = &ev_anim.nodes[0] else {
            panic!("expected shape 0")
        };
        assert!(s0.visible, "node 0 static override must not leak into animated evaluation");
    }

    // #11: High-winding path (32,768 overlapping subpaths) must fall back to i64 instead of wrapping to 0.
    let mut high_d = String::with_capacity(32_768 * 14);
    for _ in 0..32_768 {
        high_d.push_str("M0 0H4V1H0Z");
    }
    let high_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="1" viewBox="0 0 4 1"><path d="{high_d}" fill="#000000"/></svg>"##
    );
    let high_asset = compile_svg(&high_svg, CompileOptions::default()).unwrap();
    let high_rgba = rasterize_rgba(&high_asset, 4, 1, RenderOptions::default()).unwrap();
    assert_eq!(
        &high_rgba[0..4],
        &[0, 0, 0, 255],
        "32768 overlapping subpaths must remain opaque"
    );

    // #12: Reusing `cells` after catching a panic inside a span callback must not panic out-of-bounds.
    let rect_bytes = compile_svg_to_bytes(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="2" viewBox="0 0 8 2"><rect x="0" y="0" width="7" height="2" fill="#000000"/></svg>"##,
        CompileOptions::default(),
    )
    .unwrap();
    let full3_bytes = compile_svg_to_bytes(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="3" height="3" viewBox="0 0 3 3"><rect x="0" y="0" width="3" height="3" fill="#ff0000"/></svg>"##,
        CompileOptions::default(),
    )
    .unwrap();
    let mut cells = [CellNode::default(); 8];
    let mut ov = [vecanim::NodeOverride::default(); 4];
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut cb = SpanCallbackSurface::new(8, 2, |_, _, _, _, _| panic!("boom"));
        let _ = render_stream(
            &AssetRef::parse(&rect_bytes).unwrap(),
            RenderOptions::default(),
            &mut cb,
            &mut cells,
            &mut ov,
            None,
        );
    }));
    assert!(caught.is_err());
    let mut out3 = vec![0u8; 3 * 3 * 4];
    let mut s3 = Rgba8888Surface::new(3, 3, &mut out3).unwrap();
    render_stream(
        &AssetRef::parse(&full3_bytes).unwrap(),
        RenderOptions::default(),
        &mut s3,
        &mut cells,
        &mut ov,
        None,
    )
    .unwrap();
    assert_eq!(&out3[0..4], &[255, 0, 0, 255]);

    // #13: Non-orthogonal sheared miter join must not be prematurely clipped off the top edge.
    let miter_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
        <path d="M-100 0 L0 0 L0 -100" fill="none" stroke="#000000" stroke-width="48" stroke-linejoin="miter" stroke-miterlimit="1.5" transform="matrix(0.5 1 -0.5 1 32 -44)"/>
    </svg>"##;
    let miter_asset = compile_svg(miter_svg, CompileOptions::default()).unwrap();
    let miter_rgba = rasterize_rgba(&miter_asset, 64, 64, RenderOptions::default()).unwrap();
    assert!(
        miter_rgba[(64 + 32) * 4 + 3] > 0,
        "visible miter apex at (32,1) must not be clipped"
    );

    // #14: Rotated zero-length square linecap in device-space stroke mode must preserve 45 deg rotation.
    let dot_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
        <path d="M0 0 L0 0" fill="none" stroke="#000000" stroke-width="20" stroke-linecap="square" transform="translate(32 32) rotate(45)"/>
    </svg>"##;
    let dot_asset = compile_svg(dot_svg, CompileOptions::default()).unwrap();
    let dot_rgba = rasterize_rgba(&dot_asset, 64, 64, RenderOptions::default()).unwrap();
    assert_eq!(
        dot_rgba[(32 * 64 + 44) * 4 + 3],
        255,
        "rotated 45-deg square cap corner (44,32) must be filled"
    );
    assert_eq!(
        dot_rgba[(23 * 64 + 23) * 4 + 3],
        0,
        "unrotated square corner (23,23) must stay empty"
    );

    // #15: Band/tile Y-clipping must not change EvenOdd coverage vs full-canvas render.
    let mut eo_d = String::new();
    for _ in 0..128 {
        eo_d.push_str("M1.5 0L1.5078125 3H4V0Z");
    }
    let eo_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="3" viewBox="0 0 4 3"><path d="{eo_d}" fill="#000000" fill-rule="evenodd"/></svg>"##
    );
    let eo_asset = compile_svg(&eo_svg, CompileOptions::default()).unwrap();
    let mut eo_full = vec![0u8; 4 * 3 * 4];
    let mut eo_tile = vec![0u8; 4 * 2 * 4];
    let mut es0 = RenderScratch::with_capacity(512, 1, 64);
    let mut es1 = RenderScratch::with_capacity(512, 1, 64);
    render_asset_with_scratch(
        &eo_asset,
        RenderOptions::default(),
        &mut Rgba8888Surface::new(4, 3, &mut eo_full).unwrap(),
        &mut es0,
    );
    render_asset_tile_with_scratch(
        &eo_asset,
        4,
        3,
        0,
        1,
        RenderOptions::default(),
        &mut Rgba8888Surface::new(4, 2, &mut eo_tile).unwrap(),
        &mut es1,
    );
    assert_eq!(
        &eo_tile[0..4 * 2 * 4],
        &eo_full[4 * 4..4 * 3 * 4],
        "tiled EvenOdd coverage must be bit-identical to full canvas"
    );

    // #16: Low-alpha colored luminance mask (128x red @ 1/255) must not quantize to zero.
    let mut red_rects = String::new();
    for _ in 0..128 {
        red_rects.push_str(
            r##"<rect x="0" y="0" width="4" height="4" fill="#ff0000" fill-opacity="0.00392157"/>"##,
        );
    }
    let luma_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4" viewBox="0 0 4 4">
            <defs><mask id="m" maskUnits="userSpaceOnUse" x="0" y="0" width="4" height="4">{red_rects}</mask></defs>
            <rect width="4" height="4" fill="#ffffff" mask="url(#m)"/>
        </svg>"##
    );
    let luma_asset = compile_svg(&luma_svg, CompileOptions::default()).unwrap();
    let luma_rgba = rasterize_rgba(&luma_asset, 4, 4, RenderOptions::default()).unwrap();
    assert!(
        luma_rgba[3] >= 20,
        "128x low-alpha red luminance mask must accumulate (~27), got {}",
        luma_rgba[3]
    );

    // #17: CubicBezier solver with near-vertical tangent must not exit prematurely on small X residual.
    let y = IrSegEasing::CubicBezier([0.0, 4096.0, 0.0, 4096.0]).evaluate_f64(2.0_f64.powi(-42));
    assert!(
        (y - 0.7499542).abs() < 1e-3,
        "CubicBezier near-vertical tangent returned {y}, expected ~0.75"
    );
}

#[test]
fn va01_v5_interframe_codecs_lz4_and_v4_compat() {
    use vecanim::{
        BlockCompression, CodecConfig, OwnedStreamCodecScratch, PathCodec, StreamCodecScratch, VA01_VERSION,
        render_stream_with_codec,
    };
    use vecanim_ir::{
        AnimationSpec, AssetFlags, IDENTITY_TRANSFORM, IrAnimHeader, IrChannel, IrColor, IrDirection,
        IrError, IrGeom, IrKeyframe, IrLineCap, IrLineJoin, IrNode, IrPaint, IrPathCmd, IrPayload, IrScene,
        IrSegEasing, IrShape, IrTrack, IrTrackTiming, IrTrackValue, PlaybackMode, RestAnchor, lz4,
    };

    // 1. LZ4 pure-Rust `#![no_std]` block roundtrip (literals, overlapping RLE, large repeats, corrupt inputs).
    let mut lz4_inputs: Vec<Vec<u8>> = vec![vec![], b"hello".to_vec(), vec![0xAA; 4096], b"ABCD".repeat(512)];
    let mut mixed = Vec::new();
    for i in 0u32..1024 {
        mixed.extend_from_slice(&(i % 17).to_le_bytes());
        mixed.push((i.wrapping_mul(31) & 0xFF) as u8);
    }
    lz4_inputs.push(mixed);
    for input in &lz4_inputs {
        let comp = lz4::compress_block(input);
        let mut out = vec![0u8; input.len()];
        let n = lz4::decompress_block(&comp, &mut out).expect("lz4 decompress");
        assert_eq!(n, input.len());
        assert_eq!(&out, input);
    }
    // Truncated / malformed LZ4 block must return an error without panicking.
    let mut small_out = [0u8; 8];
    assert!(lz4::decompress_block(&[0xF0, 0x01, 0x02], &mut small_out).is_err());
    assert!(lz4::decompress_block(&[0x0F, 0x00, 0x00], &mut small_out).is_err());

    // 2. CodecConfig byte roundtrip & reserved-bit rejection.
    for cfg in [
        CodecConfig::RAW,
        CodecConfig::QPATH_INTRA,
        CodecConfig::QPATH_GOP_1HOP,
        CodecConfig::QPATH_GOP_CHAIN,
        CodecConfig::QPATH_GOP_1HOP_LZ4,
        CodecConfig::QPATH_GOP_CHAIN_LZ4,
    ] {
        let b = cfg.to_byte();
        assert_eq!(CodecConfig::from_byte(b).unwrap(), cfg);
    }
    assert_eq!(
        CodecConfig::from_byte(0b0010_1000),
        Err(IrError::InvalidTag("block_compression", 0b0010_1000))
    );

    // 3. Backwards compatibility with VA01 v4 binary header (no codec byte at offset 5).
    let v4_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
        <circle cx="16" cy="16" r="10" fill="#ff6b2b"/>
    </svg>"##;
    let v5_bytes = compile_svg_to_bytes(v4_svg, CompileOptions::default()).unwrap();
    assert_eq!(v5_bytes[4], VA01_VERSION);
    assert_eq!(v5_bytes[5], CodecConfig::RAW.to_byte());
    let mut v4_bytes = Vec::with_capacity(v5_bytes.len() - 1);
    v4_bytes.extend_from_slice(&v5_bytes[..4]);
    v4_bytes.push(4);
    v4_bytes.extend_from_slice(&v5_bytes[6..]);

    let (dec_v4, ver_v4, codec_v4) = CompiledAsset::decode_with_header(&v4_bytes).unwrap();
    assert_eq!(ver_v4, 4);
    assert_eq!(codec_v4, CodecConfig::RAW);
    let ref_v4 = AssetRef::parse(&v4_bytes).unwrap();
    assert_eq!(ref_v4.version, 4);
    assert_eq!(ref_v4.codec, CodecConfig::RAW);
    let px_v5 =
        rasterize_rgba(&CompiledAsset::decode(&v5_bytes).unwrap(), 32, 32, RenderOptions::default()).unwrap();
    let px_v4 = rasterize_rgba(&dec_v4, 32, 32, RenderOptions::default()).unwrap();
    assert_eq!(px_v4, px_v5);

    // 4. Multi-track 20-frame animation exercising Keep, Translate, MorphDelta, New, and Empty across 4 GOPs (gop_size=6).
    let make_rect_contour = |x: f32, y: f32, w: f32, h: f32| -> Vec<IrPathCmd> {
        vec![
            IrPathCmd::MoveTo(x, y),
            IrPathCmd::LineTo(x + w, y),
            IrPathCmd::LineTo(x + w, y + h),
            IrPathCmd::LineTo(x, y + h),
            IrPathCmd::Close,
        ]
    };
    let make_curve_contour = |dx: f32, dy: f32, bulge: f32| -> Vec<IrPathCmd> {
        vec![
            IrPathCmd::MoveTo(10.0 + dx, 10.0 + dy),
            IrPathCmd::CubicTo(
                20.0 + dx,
                4.0 + dy - bulge,
                36.0 + dx,
                4.0 + dy + bulge,
                46.0 + dx,
                10.0 + dy,
            ),
            IrPathCmd::QuadTo(50.0 + dx, 26.0 + dy, 46.0 + dx, 42.0 + dy),
            IrPathCmd::LineTo(10.0 + dx, 42.0 + dy),
            IrPathCmd::Close,
        ]
    };

    let mut track_a_kfs = Vec::new();
    let mut track_b_kfs = Vec::new();
    let frame_count = 20u32;
    let dur_ms = (frame_count - 1) * 100;
    for f in 0..frame_count {
        let t_ms = f * 100;
        let mut cmds_a = Vec::new();
        // Contour 0: static (Keep)
        cmds_a.extend(make_rect_contour(4.0, 4.0, 12.0, 12.0));
        // Contour 1: rigid translation every frame (Translate)
        let shift = (f as f32) * 0.75;
        cmds_a.extend(make_rect_contour(20.0 + shift, 8.0 + shift * 0.5, 10.0, 10.0));
        // Contour 2: same-topology Bezier deformation (MorphDelta) or New every 5th frame
        if f % 5 == 4 {
            cmds_a.extend(make_rect_contour(12.0, 32.0, 24.0, 18.0));
        } else {
            cmds_a.extend(make_curve_contour(0.5 * (f as f32), 10.0, (f % 4) as f32 * 1.25));
        }
        track_a_kfs.push(IrKeyframe {
            time_ms: t_ms,
            value: IrTrackValue::PathCmds(cmds_a),
            easing: IrSegEasing::Discrete,
        });

        // Track B: sparse mid-tone layer (empty on some frames to test 0-contour GOP frames).
        let cmds_b = if f % 3 == 0 {
            Vec::new()
        } else {
            make_rect_contour(6.0 + (f as f32) * 0.5, 44.0, 30.0, 12.0)
        };
        track_b_kfs.push(IrKeyframe {
            time_ms: t_ms,
            value: IrTrackValue::PathCmds(cmds_b),
            easing: IrSegEasing::Discrete,
        });
    }

    let make_shape = |fill: IrColor, fill_opacity: f32| {
        IrNode::Shape(IrShape {
            geom: IrGeom::Path(Vec::new()),
            fill: IrPaint::Solid(fill),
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
    let asset = CompiledAsset {
        flags: AssetFlags(AssetFlags::ANIMATED | AssetFlags::LOOPS | AssetFlags::SUPPORTS_COLOR),
        view_box: [0.0, 0.0, 64.0, 64.0],
        width: Some(64.0),
        height: Some(64.0),
        anim: Some(IrAnimHeader {
            spec: AnimationSpec::new(
                PlaybackMode::Loop {
                    duration_ms: dur_ms as f32,
                },
                frame_count as usize,
            ),
            loop_steady_offset_ms: 0,
            rest_anchor: RestAnchor::Start,
            bleed_fraction: 0.0,
        }),
        payload: IrPayload::Vector(IrScene {
            gradients: Vec::new(),
            clip_paths: Vec::new(),
            masks: Vec::new(),
            nodes: vec![
                make_shape(IrColor::rgba(0x70, 0x70, 0x80, 0xFF), 0.5),
                make_shape(IrColor::CurrentColor, 1.0),
            ],
            root_children: 0..2,
            static_pose_time_ms: Some(300),
            static_overrides: Vec::new(),
            tracks: vec![
                IrTrack {
                    target_node: 0,
                    channel: IrChannel::PathMorph,
                    timing,
                    keyframes: track_b_kfs,
                },
                IrTrack {
                    target_node: 1,
                    channel: IrChannel::PathMorph,
                    timing,
                    keyframes: track_a_kfs,
                },
            ],
        }),
    };

    let raw_bytes = asset.encode_with_codec(CodecConfig::RAW, 6);
    let sample_times = [0u32, 100, 350, 500, 600, 900, 1200, 1750, 1900, 200];

    let all_codecs = [
        CodecConfig::RAW,
        CodecConfig::QPATH_INTRA,
        CodecConfig::QPATH_GOP_1HOP,
        CodecConfig::QPATH_GOP_CHAIN,
        CodecConfig::QPATH_GOP_1HOP_LZ4,
        CodecConfig::QPATH_GOP_CHAIN_LZ4,
        CodecConfig {
            path_codec: PathCodec::QPathIntra,
            block: BlockCompression::Lz4,
            quant_shift: 2,
        },
    ];

    for codec in all_codecs {
        let encoded = asset.encode_with_codec(codec, 6);
        assert_eq!(encoded[4], VA01_VERSION);
        assert_eq!(encoded[5], codec.to_byte());
        if codec.path_codec != PathCodec::RawF32 {
            assert!(
                encoded.len() < raw_bytes.len(),
                "compressed codec {} ({} B) must be smaller than raw ({} B)",
                codec.label(),
                encoded.len(),
                raw_bytes.len()
            );
        }

        let (decoded, ver, dec_codec) = CompiledAsset::decode_with_header(&encoded).unwrap();
        assert_eq!(ver, VA01_VERSION);
        assert_eq!(dec_codec, codec);
        let aref = AssetRef::parse(&encoded).unwrap();
        assert_eq!(aref.version, VA01_VERSION);
        assert_eq!(aref.codec, codec);

        let mut cells = vec![CellNode::default(); 2048];
        let mut owned_scratch = OwnedStreamCodecScratch::new(64 * 1024, 1024, 128);

        // Verify scratch requirement enforcement.
        if codec.requires_stream_scratch() {
            let mut tmp = vec![0u8; 64 * 64 * 4];
            let mut surf = Rgba8888Surface::new(64, 64, &mut tmp).unwrap();
            let mut ov = [vecanim::NodeOverride::default(); 4];
            let err = render_stream(
                &aref,
                RenderOptions {
                    time_ms: Some(200),
                    ..Default::default()
                },
                &mut surf,
                &mut cells,
                &mut ov,
                None,
            )
            .unwrap_err();
            assert_eq!(err, IrError::CodecRequiresScratch);

            // Undersized scratch must return `ScratchTooSmall`.
            let mut tiny_lz4 = [0u8; 4];
            let mut tiny_out = [IrPathCmd::Close; 2];
            let mut tiny_wa = [vecanim::QPathCmd::Close; 2];
            let mut tiny_wb = [vecanim::QPathCmd::Close; 2];
            let mut tiny_sa = [(0u32, 0u32); 1];
            let mut tiny_sb = [(0u32, 0u32); 1];
            let mut tiny_sc = StreamCodecScratch::new(
                &mut tiny_lz4,
                &mut tiny_out,
                &mut tiny_wa,
                &mut tiny_wb,
                &mut tiny_sa,
                &mut tiny_sb,
            );
            let mut ov2 = [vecanim::NodeOverride::default(); 4];
            let err2 = render_stream_with_codec(
                &aref,
                RenderOptions {
                    time_ms: Some(200),
                    ..Default::default()
                },
                &mut surf,
                &mut cells,
                &mut ov2,
                None,
                Some(&mut tiny_sc),
            )
            .unwrap_err();
            assert_eq!(err2, IrError::ScratchTooSmall);
        }

        // Verify bit-identical pixel parity across all GOPs (forward & random O(log G) seeks).
        for &t_ms in &sample_times {
            let opts = RenderOptions {
                time_ms: Some(t_ms),
                color: Some(Rgb::new(0xF4, 0xF3, 0xEE)),
                ..Default::default()
            };
            let alloc_px = rasterize_rgba(&decoded, 64, 64, opts).unwrap();
            let mut stream_px = vec![0u8; 64 * 64 * 4];
            {
                let mut surf = Rgba8888Surface::new(64, 64, &mut stream_px).unwrap();
                if codec.requires_stream_scratch() {
                    owned_scratch
                        .with_scratch(|sc| {
                            let mut ov = [vecanim::NodeOverride::default(); 4];
                            render_stream_with_codec(
                                &aref,
                                opts,
                                &mut surf,
                                &mut cells,
                                &mut ov,
                                None,
                                Some(sc),
                            )
                        })
                        .unwrap();
                } else {
                    let mut ov = [vecanim::NodeOverride::default(); 4];
                    render_stream(&aref, opts, &mut surf, &mut cells, &mut ov, None).unwrap();
                }
            }
            vecanim::unpremultiply_rgba_slice(&mut stream_px);
            assert_eq!(
                stream_px,
                alloc_px,
                "codec {} stream vs alloc pixel mismatch at t_ms={t_ms}",
                codec.label()
            );
        }
    }
}

#[test]
fn va01_v5_review_regressions_close_overflow_before_start_precision_and_lz4() {
    use vecanim::ir::{
        AssetFlags, AssetRef, BlockCompression, CodecConfig, CompiledAsset, IDENTITY_TRANSFORM, IrChannel,
        IrColor, IrDirection, IrError, IrGeom, IrKeyframe, IrLineCap, IrLineJoin, IrNode, IrPaint, IrPathCmd,
        IrPayload, IrScene, IrSegEasing, IrShape, IrTrack, IrTrackTiming, IrTrackValue,
        OwnedStreamCodecScratch, PathCodec, lz4,
    };
    use vecanim::{RenderOptions, Rgba8888Surface, rasterize_rgba, render_stream_with_codec};

    // 1. LZ4 empty block & truncated match nibble boundaries.
    let empty_comp = lz4::compress_block(&[]);
    assert_eq!(empty_comp, vec![0x00], "empty LZ4 block must be [0x00]");
    assert_eq!(lz4::decompress_block(&empty_comp, &mut []).unwrap(), 0);
    assert_eq!(
        lz4::decompress_block(&[0x01], &mut [0u8; 8]).unwrap_err(),
        IrError::InvalidCompressedBlock,
        "truncated non-zero match nibble must be rejected"
    );

    // 2. Close followed directly by LineTo without MoveTo must preserve the subpath segment.
    let close_then_line = vec![
        IrPathCmd::MoveTo(10.0, 10.0),
        IrPathCmd::LineTo(40.0, 10.0),
        IrPathCmd::LineTo(40.0, 40.0),
        IrPathCmd::Close,
        IrPathCmd::LineTo(10.0, 50.0),
        IrPathCmd::LineTo(50.0, 50.0),
        IrPathCmd::Close,
    ];
    let make_single_track = |kfs: Vec<IrKeyframe>, timing: IrTrackTiming| CompiledAsset {
        flags: AssetFlags(AssetFlags::ANIMATED),
        view_box: [0.0, 0.0, 64.0, 64.0],
        width: Some(64.0),
        height: Some(64.0),
        anim: None,
        payload: IrPayload::Vector(IrScene {
            gradients: Vec::new(),
            clip_paths: Vec::new(),
            masks: Vec::new(),
            nodes: vec![IrNode::Shape(IrShape {
                geom: IrGeom::Path(close_then_line.clone()),
                fill: IrPaint::Solid(IrColor::rgba(255, 255, 255, 255)),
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
            })],
            root_children: 0..1,
            static_pose_time_ms: None,
            static_overrides: Vec::new(),
            tracks: vec![IrTrack {
                target_node: 0,
                channel: IrChannel::PathMorph,
                timing,
                keyframes: kfs,
            }],
        }),
    };

    let timing_base = IrTrackTiming {
        begin_ms: 0,
        dur_ms: 200,
        cycle_period_ms: None,
        active_dur_ms: None,
        fill_forwards: true,
        fill_backwards: true,
        open_start_closed_end: false,
        direction: IrDirection::Normal,
    };
    let asset_close = make_single_track(
        vec![
            IrKeyframe {
                time_ms: 0,
                value: IrTrackValue::PathCmds(close_then_line.clone()),
                easing: IrSegEasing::Discrete,
            },
            IrKeyframe {
                time_ms: 100,
                value: IrTrackValue::PathCmds(close_then_line.clone()),
                easing: IrSegEasing::Discrete,
            },
        ],
        timing_base,
    );
    let ref_px = rasterize_rgba(
        &asset_close,
        64,
        64,
        RenderOptions {
            time_ms: Some(100),
            ..Default::default()
        },
    )
    .unwrap();
    for codec in [
        CodecConfig::QPATH_INTRA,
        CodecConfig::QPATH_GOP_1HOP,
        CodecConfig::QPATH_GOP_CHAIN_LZ4,
    ] {
        let bytes = asset_close.encode_with_codec(codec, 8);
        let decoded = CompiledAsset::decode(&bytes).unwrap();
        let got_px = rasterize_rgba(
            &decoded,
            64,
            64,
            RenderOptions {
                time_ms: Some(100),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(got_px, ref_px, "Close+LineTo mismatch for {}", codec.label());
    }

    // 3. Extreme opposite-sign coordinates must not overflow i32; fall back cleanly to raw track.
    let extreme_cmds = vec![
        IrPathCmd::MoveTo(-5_000_000.0, 5_000_000.0),
        IrPathCmd::LineTo(5_000_000.0, -5_000_000.0),
        IrPathCmd::Close,
    ];
    let extreme_asset = make_single_track(
        vec![IrKeyframe {
            time_ms: 0,
            value: IrTrackValue::PathCmds(extreme_cmds.clone()),
            easing: IrSegEasing::Discrete,
        }],
        timing_base,
    );
    let q8_codec = CodecConfig {
        path_codec: PathCodec::QPathGopChain,
        block: BlockCompression::None,
        quant_shift: 8,
    };
    let extreme_bytes = extreme_asset.encode_with_codec(q8_codec, 8);
    let extreme_decoded = CompiledAsset::decode(&extreme_bytes).expect("must decode raw fallback");
    let IrPayload::Vector(ref sc) = extreme_decoded.payload else {
        panic!("expected vector");
    };
    assert_eq!(sc.tracks[0].keyframes[0].value, IrTrackValue::PathCmds(extreme_cmds));

    // 4. `is_before_start` with duplicate t=0 keyframes under `fill_backwards = true`.
    let frame_a = vec![
        IrPathCmd::MoveTo(4.0, 4.0),
        IrPathCmd::LineTo(28.0, 4.0),
        IrPathCmd::LineTo(28.0, 28.0),
        IrPathCmd::Close,
    ];
    let frame_b = vec![
        IrPathCmd::MoveTo(36.0, 36.0),
        IrPathCmd::LineTo(60.0, 36.0),
        IrPathCmd::LineTo(60.0, 60.0),
        IrPathCmd::Close,
    ];
    let dup_timing = IrTrackTiming {
        begin_ms: 500,
        dur_ms: 200,
        cycle_period_ms: None,
        active_dur_ms: None,
        fill_forwards: true,
        fill_backwards: true,
        open_start_closed_end: false,
        direction: IrDirection::Normal,
    };
    let dup_asset = make_single_track(
        vec![
            IrKeyframe {
                time_ms: 0,
                value: IrTrackValue::PathCmds(frame_a),
                easing: IrSegEasing::Discrete,
            },
            IrKeyframe {
                time_ms: 0,
                value: IrTrackValue::PathCmds(frame_b),
                easing: IrSegEasing::Discrete,
            },
        ],
        dup_timing,
    );
    let raw_before = rasterize_rgba(
        &dup_asset,
        64,
        64,
        RenderOptions {
            time_ms: Some(100),
            ..Default::default()
        },
    )
    .unwrap();
    let raw_at = rasterize_rgba(
        &dup_asset,
        64,
        64,
        RenderOptions {
            time_ms: Some(500),
            ..Default::default()
        },
    )
    .unwrap();
    assert_ne!(
        raw_before, raw_at,
        "before-start and at-start must select different duplicate t=0 frames"
    );

    let mut owned_sc = OwnedStreamCodecScratch::new(32 * 1024, 512, 64);
    let mut cells = vec![vecanim::CellNode::default(); 2048];
    for codec in [CodecConfig::QPATH_GOP_1HOP, CodecConfig::QPATH_GOP_CHAIN_LZ4] {
        let bytes = dup_asset.encode_with_codec(codec, 8);
        let aref = AssetRef::parse(&bytes).unwrap();
        for (t_ms, expected) in [(100u32, &raw_before), (500u32, &raw_at)] {
            let mut px = vec![0u8; 64 * 64 * 4];
            {
                let mut surf = Rgba8888Surface::new(64, 64, &mut px).unwrap();
                let opts = RenderOptions {
                    time_ms: Some(t_ms),
                    ..Default::default()
                };
                owned_sc
                    .with_scratch(|sc| {
                        let mut ov = [vecanim::NodeOverride::default(); 2];
                        render_stream_with_codec(&aref, opts, &mut surf, &mut cells, &mut ov, None, Some(sc))
                    })
                    .unwrap();
            }
            vecanim::unpremultiply_rgba_slice(&mut px);
            assert_eq!(
                &px,
                expected,
                "before_start duplicate t=0 mismatch for {} at t={t_ms}",
                codec.label()
            );
        }
    }

    // 5. Integer-domain chained P-frame accuracy on large-to-small jumps at quant_shift=8.
    let big_kf = vec![
        IrPathCmd::MoveTo(1_000_000.0, 0.0),
        IrPathCmd::LineTo(1_000_001.0, 0.0),
        IrPathCmd::Close,
    ];
    let small_kf = vec![
        IrPathCmd::MoveTo(0.00390625, 0.0), // exact 1/256
        IrPathCmd::LineTo(0.0078125, 0.0),  // exact 2/256
        IrPathCmd::Close,
    ];
    let prec_asset = make_single_track(
        vec![
            IrKeyframe {
                time_ms: 0,
                value: IrTrackValue::PathCmds(big_kf),
                easing: IrSegEasing::Discrete,
            },
            IrKeyframe {
                time_ms: 100,
                value: IrTrackValue::PathCmds(small_kf.clone()),
                easing: IrSegEasing::Discrete,
            },
        ],
        timing_base,
    );
    let prec_bytes = prec_asset.encode_with_codec(q8_codec, 8);
    let prec_dec = CompiledAsset::decode(&prec_bytes).unwrap();
    let IrPayload::Vector(ref psc) = prec_dec.payload else {
        panic!("expected vector");
    };
    assert_eq!(
        psc.tracks[0].keyframes[1].value,
        IrTrackValue::PathCmds(small_kf),
        "integer-domain chained P-frame must preserve exact 1/256 precision after large jump"
    );
}

#[test]
fn joint_review_strips_right_overflow_lz4_scratch_switch_and_try_capacity_regressions() {
    use vecanim::{
        CodecConfig, OwnedStreamCodecScratch, PreparedVectorStrips, eval_asset_into, render_stream_with_codec,
    };

    // 1. Fallible scratch constructors must reject overflowing / >256MB capacities cleanly.
    assert!(RenderScratch::try_with_capacity(usize::MAX, 2, 1024).is_none());
    let mut small_sc = RenderScratch::try_with_capacity(256, 2, 1024).expect("valid capacity");
    assert!(!small_sc.try_reserve_pixmap(usize::MAX));

    // 2. PreparedVectorStrips (full `prepare` AND parallel 2-half `prepare_strip_range`) must
    //    preserve full horizontal spans for shapes crossing or overflowing the right viewport edge,
    //    regardless of clockwise or counter-clockwise winding order.
    for d_attr in [
        "M -40 -10 L 300 -10 L 300 138 L -40 138 Z",
        "M -40 -10 L -40 138 L 300 138 L 300 -10 Z",
        "M 16 8 L 300 8 L 300 120 L 16 120 Z",
        "M 16 8 L 16 120 L 300 120 L 300 8 Z",
        "M 0 0 L 128 0 L 128 128 L 0 128 Z",
    ] {
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128">
                <path d="{d_attr}" fill="#ff3366"/>
            </svg>"##
        );
        let asset = compile_svg(&svg, CompileOptions::default()).unwrap();
        let opts = RenderOptions::default();
        let expected = rasterize_rgba(&asset, 128, 128, opts).unwrap();

        let mut scratch_nodes = Vec::new();
        let ev = eval_asset_into(&asset, opts, &mut scratch_nodes).unwrap();

        // Single-pass prepare across 4x32 strips
        let mut strips_full = PreparedVectorStrips::new();
        assert!(strips_full.prepare(&asset, &ev, 128, 128, 32, opts));
        let mut got_full = vec![0u8; 128 * 128 * 4];
        let mut cells = vec![CellNode::default(); 2048];
        for s_idx in 0..4 {
            let slice = &mut got_full[s_idx * 128 * 32 * 4..(s_idx + 1) * 128 * 32 * 4];
            let mut surf = Rgba8888Surface::new(128, 32, slice).unwrap();
            strips_full.render_strip(s_idx, &mut surf, &mut cells);
            surf.unpremultiply_in_place();
        }
        assert_eq!(got_full, expected, "PreparedVectorStrips::prepare mismatch on {d_attr}");

        // Parallel-style 2-half `prepare_strip_range(first=0, count=2)` + `prepare_strip_range(first=2, count=2)`
        let mut strips_a = PreparedVectorStrips::new();
        let mut strips_b = PreparedVectorStrips::new();
        assert!(strips_a.prepare_strip_range(&asset, &ev, None, 128, 128, 32, 0, 2, opts));
        assert!(strips_b.prepare_strip_range(&asset, &ev, None, 128, 128, 32, 2, 2, opts));
        let mut got_halves = vec![0u8; 128 * 128 * 4];
        for s_idx in 0..4 {
            let slice = &mut got_halves[s_idx * 128 * 32 * 4..(s_idx + 1) * 128 * 32 * 4];
            let mut surf = Rgba8888Surface::new(128, 32, slice).unwrap();
            if s_idx < 2 {
                strips_a.render_strip(s_idx, &mut surf, &mut cells);
            } else {
                strips_b.render_strip(s_idx - 2, &mut surf, &mut cells);
            }
            surf.unpremultiply_in_place();
        }
        assert_eq!(
            got_halves, expected,
            "PreparedVectorStrips::prepare_strip_range mismatch on {d_attr}"
        );

        // Overflowing strip_height * strip_end must never panic in u32 multiplication.
        let mut strips_huge = PreparedVectorStrips::new();
        let _ =
            strips_huge.prepare_strip_range(&asset, &ev, None, 64, 3_000_000_000, 2_500_000_000, 0, 2, opts);
    }

    // 3. Reusing one `OwnedStreamCodecScratch` across distinct `QPATH_GOP_CHAIN_LZ4` assets
    //    (even when loaded sequentially into the exact same buffer address!) must never hit stale LZ4 blocks.
    let svg_a = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
        <path fill="#ff0000" d="M8 8 L56 8 L56 56 L8 56 Z">
            <animate attributeName="d" dur="1s" repeatCount="indefinite"
                values="M8 8 L56 8 L56 56 L8 56 Z; M16 16 L48 16 L48 48 L16 48 Z; M8 8 L56 8 L56 56 L8 56 Z"/>
        </path>
    </svg>"##;
    let svg_b = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
        <path fill="#0000ff" d="M32 4 L60 60 L4 60 Z">
            <animate attributeName="d" dur="1s" repeatCount="indefinite"
                values="M32 4 L60 60 L4 60 Z; M32 18 L46 46 L18 46 Z; M32 4 L60 60 L4 60 Z"/>
        </path>
    </svg>"##;
    let bytes_a = compile_svg(svg_a, CompileOptions::default())
        .unwrap()
        .encode_with_codec(CodecConfig::QPATH_GOP_CHAIN_LZ4, 2);
    let bytes_b = compile_svg(svg_b, CompileOptions::default())
        .unwrap()
        .encode_with_codec(CodecConfig::QPATH_GOP_CHAIN_LZ4, 2);

    let render_fresh = |va: &[u8], t_ms: u32| -> Vec<u8> {
        let mut fresh_sc = OwnedStreamCodecScratch::new(64 * 1024, 1024, 128);
        let mut cells = vec![CellNode::default(); 2048];
        let mut px = vec![0u8; 64 * 64 * 4];
        let aref = AssetRef::parse(va).unwrap();
        {
            let mut surf = Rgba8888Surface::new(64, 64, &mut px).unwrap();
            fresh_sc
                .with_scratch(|sc| {
                    let mut ov = [NodeOverride::default(); 8];
                    render_stream_with_codec(
                        &aref,
                        RenderOptions {
                            time_ms: Some(t_ms),
                            ..Default::default()
                        },
                        &mut surf,
                        &mut cells,
                        &mut ov,
                        None,
                        Some(sc),
                    )
                })
                .unwrap();
            surf.unpremultiply_in_place();
        }
        px
    };

    let expected_a = render_fresh(&bytes_a, 450);
    let expected_b = render_fresh(&bytes_b, 450);
    assert_ne!(expected_a, expected_b);

    // Share one scratch AND overwrite a single fixed-capacity buffer in-place (`same_addr_buf`)
    // so `comp.as_ptr()` can even collide across A -> B -> A!
    let mut shared_sc = OwnedStreamCodecScratch::new(64 * 1024, 1024, 128);
    let mut same_addr_buf = vec![0u8; bytes_a.len().max(bytes_b.len()) + 64];
    let mut cells = vec![CellNode::default(); 2048];

    for (src, expected) in [
        (&bytes_a, &expected_a),
        (&bytes_b, &expected_b),
        (&bytes_a, &expected_a),
    ] {
        same_addr_buf[..src.len()].copy_from_slice(src);
        let aref = AssetRef::parse(&same_addr_buf[..src.len()]).unwrap();
        let mut px = vec![0u8; 64 * 64 * 4];
        {
            let mut surf = Rgba8888Surface::new(64, 64, &mut px).unwrap();
            shared_sc
                .with_scratch(|sc| {
                    let mut ov = [NodeOverride::default(); 8];
                    render_stream_with_codec(
                        &aref,
                        RenderOptions {
                            time_ms: Some(450),
                            ..Default::default()
                        },
                        &mut surf,
                        &mut cells,
                        &mut ov,
                        None,
                        Some(sc),
                    )
                })
                .unwrap();
            surf.unpremultiply_in_place();
        }
        assert_eq!(&px, expected, "LZ4 stream scratch reuse produced stale cross-asset frame");
    }
}

#[test]
fn round22_qpath_lz4_cache_corruption_truncation_and_thin_strips_regressions() {
    use vecanim::{
        AssetRef, CellNode, CodecConfig, CompiledAsset, NodeOverride, OwnedStreamCodecScratch,
        PreparedVectorStrips, RenderOptions, RenderScratch, Rgba8888Surface, eval_asset_into,
        render_asset_with_scratch, render_stream_with_codec,
    };

    // 1. Mid-block LZ4 decompression failure on GOP 1 must NEVER leave GOP 0's cache tag valid
    //    over partially overwritten `lz4_buf` bytes.
    let two_gop_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
        <path fill="#ff3366" d="M6 6 L58 6 L58 58 L6 58 Z">
            <animate attributeName="d" dur="1s" calcMode="discrete" repeatCount="indefinite"
                values="M6 6 L58 6 L58 58 L6 58 Z;
                        M10 10 L54 10 L54 54 L10 54 Z;
                        M18 6 L46 6 L58 58 L6 58 Z;
                        M6 18 L58 18 L46 54 L18 54 Z"/>
        </path>
    </svg>"##;
    let valid_lz4 = compile_svg(two_gop_svg, CompileOptions::default())
        .unwrap()
        .encode_with_codec(CodecConfig::QPATH_GOP_CHAIN_LZ4, 2);
    // Corrupt the tail of the second GOP's LZ4 payload (at the end of the file) so literal bytes
    // are written into slot 0 before LZ4 fails with `InvalidCompressedBlock`.
    let mut half_corrupt = valid_lz4.clone();
    let tail = half_corrupt.len();
    for b in &mut half_corrupt[tail - 6..tail] {
        *b = 0xFF;
    }

    let aref = AssetRef::parse(&half_corrupt).expect("header + seek table remain structurally valid");
    let mut shared_sc = OwnedStreamCodecScratch::new(64 * 1024, 1024, 128);
    let mut cells = vec![CellNode::default(); 2048];
    let render_at = |t_ms: u32,
                     sc: &mut OwnedStreamCodecScratch,
                     cells: &mut [CellNode]|
     -> Result<Vec<u8>, vecanim::IrError> {
        let mut px = vec![0u8; 64 * 64 * 4];
        let mut surf = Rgba8888Surface::new(64, 64, &mut px).unwrap();
        sc.with_scratch(|s| {
            let mut ov = [NodeOverride::default(); 8];
            render_stream_with_codec(
                &aref,
                RenderOptions {
                    time_ms: Some(t_ms),
                    ..Default::default()
                },
                &mut surf,
                cells,
                &mut ov,
                None,
                Some(s),
            )
        })?;
        surf.unpremultiply_in_place();
        Ok(px)
    };

    let frame0_first = render_at(0, &mut shared_sc, &mut cells).expect("GOP 0 at t=0ms must succeed");
    assert!(
        render_at(800, &mut shared_sc, &mut cells).is_err(),
        "corrupted GOP 1 at t=800ms must fail"
    );
    let frame0_after = render_at(0, &mut shared_sc, &mut cells)
        .expect("GOP 0 must re-decompress cleanly after GOP 1 LZ4 failure");
    assert_eq!(frame0_first, frame0_after);

    // 2. Truncated QPath contour bytes and reserved 2-bit segment tag `3` must return `Err`
    //    in BOTH `CompiledAsset::decode` and zero-alloc `render_stream_with_codec`.
    let qpath_va = compile_svg(two_gop_svg, CompileOptions::default())
        .unwrap()
        .encode_with_codec(CodecConfig::QPATH_INTRA, 4);
    assert!(CompiledAsset::decode(&qpath_va).is_ok());
    // Corrupt the last coordinate delta byte of the final frame into an incomplete varint (`0x80`).
    let mut truncated_delta_va = qpath_va.clone();
    let last_idx = truncated_delta_va.len() - 1;
    truncated_delta_va[last_idx] = 0x80;
    assert!(
        CompiledAsset::decode(&truncated_delta_va).is_err(),
        "CompiledAsset::decode must reject truncated QPath varint delta"
    );
    let trunc_aref = AssetRef::parse(&truncated_delta_va).unwrap();
    let mut dummy_px = vec![0u8; 64 * 64 * 4];
    let mut dummy_surf = Rgba8888Surface::new(64, 64, &mut dummy_px).unwrap();
    let mut ov = [NodeOverride::default(); 8];
    assert!(
        render_stream_with_codec(
            &trunc_aref,
            RenderOptions {
                time_ms: Some(850),
                ..Default::default()
            },
            &mut dummy_surf,
            &mut cells,
            &mut ov,
            None,
            None,
        )
        .is_err(),
        "zero-alloc stream renderer must reject truncated QPath contour"
    );

    // 3. Thin closed quadratic/cubic curves resting on a horizontal chord (`sagitta < 0.42 px`)
    //    must subdivide and produce non-empty AA coverage in `PreparedVectorStrips` matching `render_asset`.
    let thin_arc_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
        <path fill="#ffffff" d="M 4 32 Q 32 32.75 60 32 Z"/>
        <path fill="#38bdf8" d="M 4 48 C 20 48.45 44 48.45 60 48 Z"/>
    </svg>"##;
    let thin_asset = compile_svg(thin_arc_svg, CompileOptions::default()).unwrap();
    let mut sc = RenderScratch::default();
    let mut expected_px = vec![0u8; 64 * 64 * 4];
    {
        let mut s = Rgba8888Surface::new(64, 64, &mut expected_px).unwrap();
        assert!(render_asset_with_scratch(
            &thin_asset,
            RenderOptions::default(),
            &mut s,
            &mut sc
        ));
    }
    let lit_ref = expected_px.as_chunks::<4>().0.iter().filter(|p| p[3] > 0).count();
    assert!(
        lit_ref >= 40,
        "reference render_asset must rasterize thin horizontal-chord arcs, got {lit_ref}"
    );

    let mut ev_nodes = Vec::new();
    let ev = eval_asset_into(&thin_asset, RenderOptions::default(), &mut ev_nodes).unwrap();
    let mut strips = PreparedVectorStrips::new();
    assert!(strips.prepare(&thin_asset, &ev, 64, 64, 16, RenderOptions::default()));
    let mut strip_px = vec![0u8; 64 * 64 * 4];
    for si in 0..4 {
        let band = &mut strip_px[si * 64 * 16 * 4..(si + 1) * 64 * 16 * 4];
        let mut s = Rgba8888Surface::new(64, 16, band).unwrap();
        strips.render_strip(si, &mut s, &mut cells);
    }
    let lit_strips = strip_px.as_chunks::<4>().0.iter().filter(|p| p[3] > 0).count();
    assert_eq!(
        lit_strips, lit_ref,
        "PreparedVectorStrips must preserve thin horizontal-chord curves without dropping to 0 pixels"
    );
    for (a, b) in strip_px.iter().zip(expected_px.iter()) {
        assert!(
            a.abs_diff(*b) <= 2,
            "thin horizontal-chord curve channel diff too large: {a} vs {b}"
        );
    }
}

#[test]
fn joint_review_bezier_sliver_scurve_reverse_gop_unused_mask_and_stream_caps() {
    use vecanim::{PreparedVectorStrips, eval_asset_into, render_stream_with_codec};
    use vecanim_ir::{
        BlockCompression, CodecConfig, IrChannel, IrKeyframe, IrPathCmd, IrSegEasing, IrTrack, IrTrackValue,
        OwnedStreamCodecScratch, PathCodec, StreamSceneCaps,
    };

    // 1. Thin vertical closed quadratic (`M32 2 Q32.45 32 32 62Z`) & horizontal closed S-curve
    //    cubic (`M2 32 C22 32.6 42 31.4 62 32Z`) must not collapse to 0 pixels in full, stream, or strips.
    for (name, path_d) in [
        ("vertical_thin_quad", "M32 2 Q32.45 32 32 62Z"),
        ("horizontal_s_cubic", "M2 32 C22 32.6 42 31.4 62 32Z"),
    ] {
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><path fill="#ffffff" d="{path_d}"/></svg>"##
        );
        let bytes = compile_svg_to_bytes(&svg, CompileOptions::default()).unwrap();
        let asset = CompiledAsset::decode(&bytes).unwrap();
        let aref = AssetRef::parse(&bytes).unwrap();
        let mut sc = RenderScratch::default();

        let mut full_px = vec![0u8; 64 * 64 * 4];
        {
            let mut s = Rgba8888Surface::new(64, 64, &mut full_px).unwrap();
            assert!(render_asset_with_scratch(&asset, RenderOptions::default(), &mut s, &mut sc));
        }
        let lit_full = full_px.as_chunks::<4>().0.iter().filter(|p| p[3] > 0).count();
        assert!(lit_full >= 50, "{name} vanished in render_asset: lit={lit_full}");

        let mut stream_px = vec![0u8; 64 * 64 * 4];
        let mut cells = [CellNode::default(); 1024];
        {
            let mut s = Rgba8888Surface::new(64, 64, &mut stream_px).unwrap();
            render_stream(&aref, RenderOptions::default(), &mut s, &mut cells, &mut [], None).unwrap();
        }
        assert_eq!(stream_px, full_px, "{name} stream must match full render bit-for-bit");

        let mut ev_nodes = Vec::new();
        let ev = eval_asset_into(&asset, RenderOptions::default(), &mut ev_nodes).unwrap();
        let mut strips = PreparedVectorStrips::new();
        assert!(strips.prepare(&asset, &ev, 64, 64, 16, RenderOptions::default()));
        let mut strip_px = vec![0u8; 64 * 64 * 4];
        for si in 0..4 {
            let band = &mut strip_px[si * 64 * 16 * 4..(si + 1) * 64 * 16 * 4];
            let mut s = Rgba8888Surface::new(64, 16, band).unwrap();
            strips.render_strip(si, &mut s, &mut cells);
        }
        assert_eq!(
            strip_px, full_px,
            "{name} PreparedVectorStrips must match full render bit-for-bit"
        );
    }

    // 2. Reverse & AlternateReverse discrete PathMorph tracks with pre-start `fill_backwards = true`
    //    must select the `local_ms = dur_ms` keyframe across multiple GOPs under all 6 VA01 v5 codecs.
    let rect_cmds = |x0: f32, x1: f32| -> Vec<IrPathCmd> {
        vec![
            IrPathCmd::MoveTo(x0, 8.0),
            IrPathCmd::LineTo(x1, 8.0),
            IrPathCmd::LineTo(x1, 56.0),
            IrPathCmd::LineTo(x0, 56.0),
            IrPathCmd::Close,
        ]
    };
    for direction in [IrDirection::Reverse, IrDirection::AlternateReverse] {
        let base_scene = IrScene {
            gradients: Vec::new(),
            clip_paths: Vec::new(),
            masks: Vec::new(),
            nodes: vec![IrNode::Shape(IrShape {
                geom: IrGeom::Path(rect_cmds(0.0, 8.0)),
                fill: IrPaint::Solid(IrColor::Rgba(0xFF00_00FF)),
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
            })],
            root_children: 0..1,
            static_pose_time_ms: Some(0),
            static_overrides: Vec::new(),
            tracks: vec![IrTrack {
                target_node: 0,
                channel: IrChannel::PathMorph,
                timing: IrTrackTiming {
                    begin_ms: 100,
                    dur_ms: 400,
                    cycle_period_ms: None,
                    active_dur_ms: Some(400),
                    fill_forwards: true,
                    fill_backwards: true,
                    open_start_closed_end: false,
                    direction,
                },
                keyframes: vec![
                    IrKeyframe {
                        time_ms: 0,
                        value: IrTrackValue::PathCmds(rect_cmds(0.0, 12.0)),
                        easing: IrSegEasing::Discrete,
                    },
                    IrKeyframe {
                        time_ms: 100,
                        value: IrTrackValue::PathCmds(rect_cmds(12.0, 24.0)),
                        easing: IrSegEasing::Discrete,
                    },
                    IrKeyframe {
                        time_ms: 200,
                        value: IrTrackValue::PathCmds(rect_cmds(24.0, 36.0)),
                        easing: IrSegEasing::Discrete,
                    },
                    IrKeyframe {
                        time_ms: 300,
                        value: IrTrackValue::PathCmds(rect_cmds(36.0, 48.0)),
                        easing: IrSegEasing::Discrete,
                    },
                    IrKeyframe {
                        time_ms: 400,
                        value: IrTrackValue::PathCmds(rect_cmds(48.0, 64.0)),
                        easing: IrSegEasing::Discrete,
                    },
                ],
            }],
        };
        let src_asset = CompiledAsset {
            flags: AssetFlags(AssetFlags::ANIMATED),
            view_box: [0.0, 0.0, 64.0, 64.0],
            width: Some(64.0),
            height: Some(64.0),
            anim: None,
            payload: IrPayload::Vector(base_scene),
        };
        for path_codec in [
            PathCodec::QPathIntra,
            PathCodec::QPathGop1Hop,
            PathCodec::QPathGopChain,
        ] {
            for block in [BlockCompression::None, BlockCompression::Lz4] {
                let codec = CodecConfig {
                    path_codec,
                    block,
                    quant_shift: 4,
                };
                let encoded = src_asset.encode_with_codec(codec, 2);
                let decoded = CompiledAsset::decode(&encoded).unwrap();
                let aref = AssetRef::parse(&encoded).unwrap();
                let mut codec_scratch = OwnedStreamCodecScratch::new(64 * 1024, 256, 32);
                let mut cells = [CellNode::default(); 512];
                for t_ms in [0u32, 50, 99, 100, 250, 500] {
                    let opts = RenderOptions {
                        time_ms: Some(t_ms),
                        ..Default::default()
                    };
                    let expected = rasterize_rgba(&decoded, 64, 64, opts).unwrap();
                    if t_ms < 100 {
                        // During pre-start `fill_backwards`, Reverse/AlternateReverse holds `dur_ms` (x in 48..64).
                        assert_eq!(
                            &expected[(32 * 64 + 54) * 4..(32 * 64 + 54) * 4 + 4],
                            &[255, 0, 0, 255],
                            "owned decode at t={t_ms} ({direction:?}) must render end frame x=48..64"
                        );
                        assert_eq!(expected[(32 * 64 + 4) * 4 + 3], 0);
                    }
                    let mut got = vec![0u8; 64 * 64 * 4];
                    codec_scratch.with_scratch(|sc| {
                        let mut ov = [NodeOverride::default(); 4];
                        let mut surf = Rgba8888Surface::new(64, 64, &mut got).unwrap();
                        render_stream_with_codec(&aref, opts, &mut surf, &mut cells, &mut ov, None, Some(sc))
                            .unwrap();
                        surf.unpremultiply_in_place();
                    });
                    assert_eq!(
                        got, expected,
                        "stream GOP decode mismatch at t={t_ms} for {direction:?} {codec:?}"
                    );
                }
            }
        }
    }

    // 3. Unreferenced `<defs><mask>` must NOT set `AssetFlags::NEEDS_RASTER` on lowered Vector IR.
    let unused_mask_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
        <defs><mask id="unused"><rect width="24" height="24" fill="#fff"/></mask></defs>
        <rect x="4" y="4" width="16" height="16" fill="#ff0000"/>
    </svg>"##;
    let um_bytes = compile_svg_to_bytes(unused_mask_svg, CompileOptions::default()).unwrap();
    let um_asset = CompiledAsset::decode(&um_bytes).unwrap();
    assert!(matches!(um_asset.payload, IrPayload::Vector(_)));
    assert!(!um_asset.needs_raster(), "unreferenced <mask> must not set NEEDS_RASTER");

    // 4. `SceneRef::stream_caps` and `IrScene::stream_caps` must agree across foldable vs non-foldable
    //    translucent groups and single vs nested `<clipPath>`.
    for (label, svg, expected_caps) in [
        (
            "single_leaf_translucent_group",
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><g opacity="0.5"><rect width="24" height="24" fill="#ff0000"/></g></svg>"##,
            StreamSceneCaps {
                has_nested_clips: false,
                has_isolated_group_opacity: false,
            },
        ),
        (
            "multi_leaf_translucent_group",
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><g opacity="0.5"><rect width="16" height="16" fill="#ff0000"/><rect x="8" y="8" width="16" height="16" fill="#00ff00"/></g></svg>"##,
            StreamSceneCaps {
                has_nested_clips: false,
                has_isolated_group_opacity: true,
            },
        ),
        (
            "fill_and_stroke_translucent_group",
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><g opacity="0.5"><rect x="4" y="4" width="16" height="16" fill="#ff0000" stroke="#00ff00" stroke-width="4"/></g></svg>"##,
            StreamSceneCaps {
                has_nested_clips: false,
                has_isolated_group_opacity: true,
            },
        ),
        (
            "single_clip",
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><clipPath id="c1"><rect width="12" height="24"/></clipPath></defs><g clip-path="url(#c1)"><rect width="24" height="24" fill="#ff0000"/></g></svg>"##,
            StreamSceneCaps {
                has_nested_clips: false,
                has_isolated_group_opacity: false,
            },
        ),
        (
            "nested_clip",
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><clipPath id="c1"><rect width="16" height="24"/></clipPath><clipPath id="c2"><rect width="24" height="16"/></clipPath></defs><g clip-path="url(#c1)"><g clip-path="url(#c2)"><rect width="24" height="24" fill="#ff0000"/></g></g></svg>"##,
            StreamSceneCaps {
                has_nested_clips: true,
                has_isolated_group_opacity: false,
            },
        ),
    ] {
        let bytes = compile_svg_to_bytes(svg, CompileOptions::default()).unwrap();
        let asset = CompiledAsset::decode(&bytes).unwrap();
        let IrPayload::Vector(ref sc) = asset.payload else {
            panic!("{label}: expected Vector payload");
        };
        let aref = AssetRef::parse(&bytes).unwrap();
        assert_eq!(sc.stream_caps(), expected_caps, "{label} IrScene::stream_caps");
        assert_eq!(
            aref.scene.stream_caps().unwrap(),
            expected_caps,
            "{label} SceneRef::stream_caps"
        );
    }
}

#[test]
fn hollow_small_radius_strokes_and_anisotropic_curves_match_resvg() {
    // Radii r=6, r=5, r=4 on a 24x24 viewBox rendered at 64x64 map to 16.0, 13.33, 10.67 px,
    // which previously fell inside the coarse STROKE_FLATNESS=0.32 band and shrunk inward by ~0.3 px.
    // Compare directly against a 16x16 analytical annulus ground truth (exact to < 1/256).
    let size = 64u32;
    let scale = size as f32 / 24.0;
    let sw = 1.5f32;
    for r_user in [6.0f32, 5.0, 4.0] {
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24">
                <circle cx="12" cy="12" r="{r_user}" fill="none" stroke="#38bdf8" stroke-width="{sw}"/>
            </svg>"##
        );
        let asset = compile_svg(&svg, CompileOptions::default()).unwrap();
        let got = rasterize_rgba(&asset, size, size, RenderOptions::default()).unwrap();

        let cx = 12.0 * scale;
        let cy = 12.0 * scale;
        let r_dev = r_user * scale;
        let hw_dev = 0.5 * sw * scale;
        let r_in_sq = (r_dev - hw_dev) * (r_dev - hw_dev);
        let r_out_sq = (r_dev + hw_dev) * (r_dev + hw_dev);

        let mut max_alpha_diff = 0u8;
        let mut alpha_err_sum = 0u64;
        for py in 0..size {
            for px in 0..size {
                let mut inside = 0u32;
                for sy in 0..16u32 {
                    let y = py as f32 + (sy as f32 + 0.5) / 16.0 - cy;
                    for sx in 0..16u32 {
                        let x = px as f32 + (sx as f32 + 0.5) / 16.0 - cx;
                        let d2 = x * x + y * y;
                        if d2 >= r_in_sq && d2 <= r_out_sq {
                            inside += 1;
                        }
                    }
                }
                let exact_a = ((inside * 255 + 128) / 256) as u8;
                let got_a = got[((py * size + px) * 4 + 3) as usize];
                let diff = got_a.abs_diff(exact_a);
                max_alpha_diff = max_alpha_diff.max(diff);
                alpha_err_sum += diff as u64;
            }
        }
        let alpha_mae = alpha_err_sum as f64 / (size * size) as f64;
        assert!(
            max_alpha_diff <= 42 && alpha_mae <= 0.50,
            "r={r_user} (R_dev={r_dev:.2}): analytical annulus max_alpha_diff={max_alpha_diff}, alpha_mae={alpha_mae:.4}"
        );
        assert_matches_resvg("hollow_circle_stroke", &svg, size, RenderOptions::default(), 0.75);
    }

    let hollow_rrect = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24">
        <rect x="2" y="2" width="20" height="20" rx="5" fill="none" stroke="#38bdf8" stroke-width="1.5"/>
    </svg>"##;
    assert_matches_resvg("hollow_rrect_48", hollow_rrect, 48, RenderOptions::default(), 1.25);
    assert_matches_resvg("hollow_rrect_64", hollow_rrect, 64, RenderOptions::default(), 1.25);

    let hollow_arc = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24">
        <path d="M12 8 A4 4 0 1 1 8 12" fill="none" stroke="#fb923c" stroke-width="1.5" stroke-linecap="round"/>
    </svg>"##;
    assert_matches_resvg("hollow_arc_48", hollow_arc, 48, RenderOptions::default(), 0.75);
    assert_matches_resvg("hollow_arc_64", hollow_arc, 64, RenderOptions::default(), 0.75);

    // Non-similarity (anisotropic scale) stroke + dashed curve in user space at high scale.
    let anisotropic_and_dashed = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24">
        <g transform="translate(12 12) scale(1.25 0.75) translate(-12 -12)">
            <circle cx="12" cy="12" r="6" fill="none" stroke="#e2e8f0" stroke-width="1.5"/>
        </g>
        <path d="M3 18 C8 16.5 16 19.5 21 18" fill="none" stroke="#22c55e" stroke-width="1.5" stroke-dasharray="3 1.5"/>
    </svg>"##;
    assert_matches_resvg(
        "anisotropic_and_dashed_strokes",
        anisotropic_and_dashed,
        96,
        RenderOptions::default(),
        1.0,
    );
}
