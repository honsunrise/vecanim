//! Converts Nano Banana concept art + artist-split Live2D layers (`sora_layers/*.png`) into
//! 18 clean semantic cel-shaded Bézier SVG layers and a fully rigged 2.5D Live2D vector puppet
//! (`puppet_vector.va`, 0 bitmap textures).
//!
//! Pipeline:
//! 1. Decode `1024x1024` chroma-key (`#00FF00`) PNG layers with edge green-spill suppression.
//! 2. Auto-align every layer (`dx, dy`) against `concept.png` via foreground overlap correlation.
//! 3. Split semantic Live2D parts:
//!    - `back_hair`, `body_neck`, `face_base`
//!    - `eye_l_sclera`, `eye_r_sclera`, `eye_l_iris`, `eye_r_iris`, `eye_l_lash`, `eye_r_lash`
//!    - `brow_l`, `brow_r`, `blink_l`, `blink_r`
//!    - `mouth_closed`, `mouth_open`
//!    - `side_hair_l`, `side_hair_r`, `bangs`, `ahoge`
//! 4. Trace each layer's cel-shaded regions into watertight stacked cubic Bézier SVG paths
//!    (total silhouette base fill -> cel shadows/highlights -> crisp anime lineart on top).

use std::collections::HashMap;
use std::fs;
use std::io::Cursor;
use std::path::Path;

use serde_json::json;
use vecanim_compiler::{RigCompileOptions, compile_vector_rig_to_bytes, encode_rgba_png};

#[derive(Clone)]
struct RgbaImg {
    w: usize,
    h: usize,
    data: Vec<u8>,
}

impl RgbaImg {
    fn blank(w: usize, h: usize) -> Self {
        Self {
            w,
            h,
            data: vec![0u8; w * h * 4],
        }
    }

    #[inline]
    fn px(&self, x: usize, y: usize) -> [u8; 4] {
        let o = (y * self.w + x) * 4;
        [self.data[o], self.data[o + 1], self.data[o + 2], self.data[o + 3]]
    }

    #[inline]
    fn set(&mut self, x: usize, y: usize, c: [u8; 4]) {
        let o = (y * self.w + x) * 4;
        self.data[o..o + 4].copy_from_slice(&c);
    }

    fn shifted(&self, dx: i32, dy: i32) -> Self {
        if dx == 0 && dy == 0 {
            return self.clone();
        }
        let mut out = Self::blank(self.w, self.h);
        for y in 0..self.h {
            let sy = y as i32 - dy;
            if sy < 0 || sy >= self.h as i32 {
                continue;
            }
            for x in 0..self.w {
                let sx = x as i32 - dx;
                if sx < 0 || sx >= self.w as i32 {
                    continue;
                }
                out.set(x, y, self.px(sx as usize, sy as usize));
            }
        }
        out
    }

    fn downsample2x(&self) -> Self {
        let nw = self.w / 2;
        let nh = self.h / 2;
        let mut out = Self::blank(nw, nh);
        for y in 0..nh {
            for x in 0..nw {
                let mut ra = 0u32;
                let mut ga = 0u32;
                let mut ba = 0u32;
                let mut aa = 0u32;
                for dy in 0..2 {
                    for dx in 0..2 {
                        let c = self.px(x * 2 + dx, y * 2 + dy);
                        let a = c[3] as u32;
                        ra += c[0] as u32 * a;
                        ga += c[1] as u32 * a;
                        ba += c[2] as u32 * a;
                        aa += a;
                    }
                }
                if aa < 16 {
                    out.set(x, y, [0, 0, 0, 0]);
                } else {
                    out.set(
                        x,
                        y,
                        [
                            ((ra + aa / 2) / aa).min(255) as u8,
                            ((ga + aa / 2) / aa).min(255) as u8,
                            ((ba + aa / 2) / aa).min(255) as u8,
                            ((aa + 2) / 4).min(255) as u8,
                        ],
                    );
                }
            }
        }
        out
    }

    fn composite_over(&mut self, top: &Self) {
        for i in 0..(self.w * self.h) {
            let o = i * 4;
            let sa = top.data[o + 3] as u32;
            if sa == 0 {
                continue;
            }
            if sa == 255 || self.data[o + 3] == 0 {
                self.data[o..o + 4].copy_from_slice(&top.data[o..o + 4]);
                continue;
            }
            let da = self.data[o + 3] as u32;
            let inv = 255 - sa;
            let out_a = sa + (da * inv + 127) / 255;
            if out_a == 0 {
                continue;
            }
            for c in 0..3 {
                let s = top.data[o + c] as u32 * sa;
                let d = self.data[o + c] as u32 * da * inv / 255;
                self.data[o + c] = ((s + d + out_a / 2) / out_a).min(255) as u8;
            }
            self.data[o + 3] = out_a.min(255) as u8;
        }
    }
}

fn load_chroma_png(path: &Path) -> RgbaImg {
    let bytes = fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let mut decoder = png::Decoder::new(Cursor::new(&bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().expect("png info");
    let mut buf = vec![0u8; reader.output_buffer_size().expect("buf size")];
    let info = reader.next_frame(&mut buf).expect("png frame");
    let w = info.width as usize;
    let h = info.height as usize;
    let src = &buf[..info.buffer_size()];
    let mut rgba = Vec::with_capacity(w * h * 4);
    match info.color_type {
        png::ColorType::Rgba => rgba.extend_from_slice(&src[..w * h * 4]),
        png::ColorType::Rgb => {
            for c in src[..w * h * 3].as_chunks::<3>().0 {
                rgba.extend_from_slice(&[c[0], c[1], c[2], 255]);
            }
        },
        other => panic!("unexpected png color type {other:?}"),
    }

    // Chroma-key #00FF00 background with clean edge green-spill suppression while respecting
    // existing RGBA transparency (never resurrecting originally transparent pixels).
    for px in rgba.as_chunks_mut::<4>().0 {
        let orig_a = px[3];
        if orig_a == 0 {
            continue;
        }
        let r = px[0] as i32;
        let g = px[1] as i32;
        let b = px[2] as i32;
        let max_rb = r.max(b);
        let green_excess = g - max_rb;
        if green_excess > 52 && g > 95 {
            // Pure or strongly keyed green background.
            *px = [0, 0, 0, 0];
        } else if green_excess > 12 && g > 55 {
            // Semi-transparent anti-aliased edge pixel: modulate original alpha and despill green.
            let t = ((green_excess - 12) as f32 / (52 - 12) as f32).clamp(0.0, 1.0);
            let chroma_a = ((1.0 - t) * 255.0).round() as u32;
            let a = ((orig_a as u32 * chroma_a + 127) / 255).min(255) as u8;
            let clean_g = max_rb.min(g) as u8;
            *px = [px[0], clean_g, px[2], a];
        } else if green_excess > 4 && g > 45 {
            // Subtle green bounce on foreground edge: suppress green spill without hurting alpha.
            px[1] = (max_rb + (green_excess / 4)).min(255) as u8;
        }
    }

    // Preserve smooth 8-bit anti-aliased alpha for subpixel Marching Squares while bleeding
    // opaque interior RGB outward into semi-transparent edge pixels so K-means never sees
    // green-mixed desaturated fringes along the outer silhouette.
    let mut img = RgbaImg { w, h, data: rgba };
    let copy = img.data.clone();
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let o = (y * w + x) * 4;
            let a = copy[o + 3];
            if a == 0 || a == 255 {
                continue;
            }
            if a < 24 {
                img.data[o..o + 4].copy_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            // Pick the darkest opaque 3x3 neighbor (preserves crisp dark anime outlines).
            let mut best: Option<[u8; 3]> = None;
            let mut best_luma = u32::MAX;
            for dy in -1i32..=1 {
                for dx in -1i32..=1 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let no = (((y as i32 + dy) as usize) * w + (x as i32 + dx) as usize) * 4;
                    if copy[no + 3] >= 240 {
                        let l = copy[no] as u32 * 77 + copy[no + 1] as u32 * 150 + copy[no + 2] as u32 * 29;
                        if l < best_luma {
                            best_luma = l;
                            best = Some([copy[no], copy[no + 1], copy[no + 2]]);
                        }
                    }
                }
            }
            if let Some(rgb) = best {
                img.data[o] = rgb[0];
                img.data[o + 1] = rgb[1];
                img.data[o + 2] = rgb[2];
                // Keep smooth subpixel alpha (do NOT binarize to 255!).
                img.data[o + 3] = a;
            } else if a < 140 {
                img.data[o..o + 4].copy_from_slice(&[0, 0, 0, 0]);
            }
        }
    }
    img
}

/// Aligns `layer` to `concept` within `[-max_shift, +max_shift]` by minimizing RGB L1 difference
/// on overlapping opaque pixels (sampled every 4px for instant speed).
fn align_layer(concept: &RgbaImg, layer: &RgbaImg, max_shift: i32, y_min: usize, y_max: usize) -> (i32, i32) {
    let mut best_dx = 0i32;
    let mut best_dy = 0i32;
    let mut best_score = u64::MAX;

    for dy in (-max_shift..=max_shift).step_by(2) {
        for dx in (-max_shift..=max_shift).step_by(2) {
            let score = alignment_cost(concept, layer, dx, dy, y_min, y_max, 4);
            if score < best_score {
                best_score = score;
                best_dx = dx;
                best_dy = dy;
            }
        }
    }
    // Fine 1px refinement around coarse optimum.
    let (cdx, cdy) = (best_dx, best_dy);
    best_score = u64::MAX;
    for dy in (cdy - 2)..=(cdy + 2) {
        for dx in (cdx - 2)..=(cdx + 2) {
            let score = alignment_cost(concept, layer, dx, dy, y_min, y_max, 2);
            if score < best_score {
                best_score = score;
                best_dx = dx;
                best_dy = dy;
            }
        }
    }
    (best_dx, best_dy)
}

fn alignment_cost(
    concept: &RgbaImg,
    layer: &RgbaImg,
    dx: i32,
    dy: i32,
    y_min: usize,
    y_max: usize,
    step: usize,
) -> u64 {
    let mut diff = 0u64;
    let mut count = 0u64;
    for y in (y_min..y_max.min(concept.h)).step_by(step) {
        let sy = y as i32 - dy;
        if sy < 0 || sy >= layer.h as i32 {
            continue;
        }
        for x in (0..concept.w).step_by(step) {
            let sx = x as i32 - dx;
            if sx < 0 || sx >= layer.w as i32 {
                continue;
            }
            let lc = layer.px(sx as usize, sy as usize);
            if lc[3] < 220 {
                continue;
            }
            let cc = concept.px(x, y);
            if cc[3] < 220 {
                diff += 200;
            } else {
                diff += lc[0].abs_diff(cc[0]) as u64
                    + lc[1].abs_diff(cc[1]) as u64
                    + lc[2].abs_diff(cc[2]) as u64;
            }
            count += 1;
        }
    }
    if count < 50 {
        u64::MAX
    } else {
        (diff * 1000) / count
    }
}

/// Extrudes the top neck silhouette of `body` upward by `extend_px` behind the face so extreme
/// pitch-up or head tilt never exposes a detached flat neck cut below the chin.
fn extend_neck_cap_upward(body: &mut RgbaImg, extend_px: usize) {
    let w = body.w;
    let h = body.h;
    // Scan the central neck zone (`x in 410..614`, `y in 560..690`) column by column.
    for x in 410..614.min(w) {
        let mut top_y: Option<usize> = None;
        for y in 560..690.min(h) {
            if body.px(x, y)[3] >= 220 {
                top_y = Some(y);
                break;
            }
        }
        let Some(ty) = top_y else {
            continue;
        };
        // Sample clean interior neck color 6px below the top edge (skipping any dark top cap line).
        let sample_y = (ty + 8).min(h - 1);
        let fill = body.px(x, sample_y);
        if fill[3] < 220 {
            continue;
        }
        // Clear any dark horizontal cap line right at `ty..ty+6` and extrude clean neck skin upward.
        for y in ty.saturating_sub(extend_px)..(ty + 6).min(h) {
            let cur = body.px(x, y);
            // Preserve the vertical outer left/right neck outlines (dark pixels near the edges).
            let is_outer_edge = body.px(x.saturating_sub(3), sample_y)[3] < 128
                || body.px((x + 3).min(w - 1), sample_y)[3] < 128;
            if is_outer_edge && y >= ty {
                continue;
            }
            if y < ty || (cur[0] < 180 && !is_outer_edge) {
                body.set(x, y, [fill[0], fill[1], fill[2], 255]);
            }
        }
    }
}

/// Keeps only 8-connected non-transparent blobs in `img` that touch a disk of radius `radius`
/// centered at `(cx, cy)`, eliminating detached jawline/chin diff fragments below the mouth.
fn keep_components_near_point(img: &mut RgbaImg, cx: usize, cy: usize, radius: usize) {
    let w = img.w;
    let h = img.h;
    let mut visited = vec![false; w * h];
    let mut keep = vec![false; w * h];
    let r2 = (radius * radius) as i64;
    let mut stack = Vec::new();

    for sy in 0..h {
        for sx in 0..w {
            let start = sy * w + sx;
            if visited[start] || img.data[start * 4 + 3] < 24 {
                continue;
            }
            stack.clear();
            stack.push((sx, sy));
            visited[start] = true;
            let mut comp = Vec::new();
            let mut touches_core = false;

            while let Some((x, y)) = stack.pop() {
                comp.push(y * w + x);
                let dx = x as i64 - cx as i64;
                let dy = y as i64 - cy as i64;
                if dx * dx + dy * dy <= r2 {
                    touches_core = true;
                }
                let x0 = x.saturating_sub(1);
                let x1 = (x + 1).min(w - 1);
                let y0 = y.saturating_sub(1);
                let y1 = (y + 1).min(h - 1);
                for ny in y0..=y1 {
                    for nx in x0..=x1 {
                        let ni = ny * w + nx;
                        if !visited[ni] && img.data[ni * 4 + 3] >= 24 {
                            visited[ni] = true;
                            stack.push((nx, ny));
                        }
                    }
                }
            }
            if touches_core {
                for idx in comp {
                    keep[idx] = true;
                }
            }
        }
    }

    for (i, &k) in keep.iter().enumerate() {
        if !k {
            let o = i * 4;
            img.data[o..o + 4].copy_from_slice(&[0, 0, 0, 0]);
        }
    }
}

/// Extracts pixels from `src` that differ significantly from `base` within `[x0..x1, y0..y1]`
/// and lie inside `face` skin (and outside `occluder` hair if provided).
#[allow(clippy::too_many_arguments)]
fn extract_diff_region(
    src: &RgbaImg,
    base: &RgbaImg,
    occluder: Option<&RgbaImg>,
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
    thresh: i32,
) -> RgbaImg {
    let mut out = RgbaImg::blank(src.w, src.h);
    for y in y0..y1.min(src.h) {
        for x in x0..x1.min(src.w) {
            if base.px(x, y)[3] < 200 {
                continue;
            }
            if let Some(occ) = occluder
                && occ.px(x, y)[3] > 210
            {
                continue;
            }
            let s = src.px(x, y);
            let b = base.px(x, y);
            if s[3] < 120 {
                continue;
            }
            let d = (s[0] as i32 - b[0] as i32).abs()
                + (s[1] as i32 - b[1] as i32).abs()
                + (s[2] as i32 - b[2] as i32).abs();
            if d >= thresh {
                out.set(x, y, [s[0], s[1], s[2], 255]);
            } else if d >= thresh / 2 {
                let a = (((d - thresh / 2) * 255) / (thresh - thresh / 2).max(1)).clamp(0, 255) as u8;
                out.set(x, y, [s[0], s[1], s[2], a]);
            }
        }
    }
    out
}

/// Splits one extracted open eye into `(sclera, iris, lashes)` using color & spatial separation:
/// - `iris`: blue/cyan/dark-pupil + interior white catchlights inside the iris disk
/// - `sclera`: clean continuous white eye area behind the iris (filled smoothly under iris)
/// - `lashes`: dark upper/lower eyelash lines and eyelid crease outside the iris disk
fn split_eye_parts(
    eye_img: &RgbaImg,
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
) -> (RgbaImg, RgbaImg, RgbaImg) {
    let w = eye_img.w;
    let h = eye_img.h;

    // 1. Find iris centroid & radius from blue/cyan chroma pixels (`b > r + 14`).
    let mut bx_sum = 0f64;
    let mut by_sum = 0f64;
    let mut b_cnt = 0f64;
    for y in y0..y1 {
        for x in x0..x1 {
            let c = eye_img.px(x, y);
            if c[3] > 180 && (c[2] as i32 - c[0] as i32) > 16 {
                bx_sum += x as f64;
                by_sum += y as f64;
                b_cnt += 1.0;
            }
        }
    }
    let (icx, icy) = if b_cnt > 20.0 {
        (bx_sum / b_cnt, by_sum / b_cnt)
    } else {
        ((x0 + x1) as f64 * 0.5, (y0 + y1) as f64 * 0.5)
    };
    let mut r_max = 26.0f64;
    for y in y0..y1 {
        for x in x0..x1 {
            let c = eye_img.px(x, y);
            if c[3] > 180 && (c[2] as i32 - c[0] as i32) > 22 {
                let d = ((x as f64 - icx).powi(2) + (y as f64 - icy).powi(2)).sqrt();
                if d < 52.0 && d > r_max {
                    r_max = d;
                }
            }
        }
    }
    let iris_r = (r_max + 2.5).min(46.0);

    let mut sclera = RgbaImg::blank(w, h);
    let mut iris = RgbaImg::blank(w, h);
    let mut lashes = RgbaImg::blank(w, h);

    for y in y0..y1 {
        for x in x0..x1 {
            let c = eye_img.px(x, y);
            if c[3] < 40 {
                continue;
            }
            let dx = x as f64 - icx;
            let dy = y as f64 - icy;
            let dist = (dx * dx + dy * dy).sqrt();
            let luma = (c[0] as u32 * 77 + c[1] as u32 * 150 + c[2] as u32 * 29) >> 8;
            let blue_dom = c[2] as i32 - c[0] as i32;
            let is_white_sclera = luma > 185 && blue_dom.abs() < 26 && (c[0] as i32 - c[1] as i32).abs() < 24;

            // Pixels inside the iris circle (excluding upper lash arch right at the very top).
            let in_iris = dist <= iris_r && (blue_dom > 10 || dist <= iris_r * 0.86);
            // Upper lashes are warm dark brown/charcoal (`r >= b`) near top/sides of eye.
            let is_warm_lash =
                luma < 145 && (c[0] as i32 >= c[2] as i32 - 4) && dy < 8.0 && dist > iris_r * 0.62;

            if is_warm_lash {
                lashes.set(x, y, c);
            } else if in_iris {
                iris.set(x, y, c);
                // Also fill white sclera behind the iris so eye gaze movement reveals clean white sclera!
                if dy > -iris_r * 0.72 {
                    sclera.set(x, y, [248, 249, 253, 255]);
                }
            } else if is_white_sclera && dy > -iris_r * 0.85 && dy < iris_r * 1.15 {
                sclera.set(x, y, c);
            } else if luma < 165 {
                lashes.set(x, y, c);
            }
        }
    }

    (sclera, iris, lashes)
}

/// Splits `front_hair` cleanly into seamless `(front_hair_body, ahoge)`.
/// Rather than slicing horizontally across the side hair locks, the entire crown + bangs +
/// hairpin + side locks stays one seamless cel-vector piece deformed continuously by a 3x3
/// `WarpGrid`, while `ahoge` is separated above the crown with a hidden root overlap tucked
/// behind `front_hair_body`.
fn split_front_hair(front: &RgbaImg) -> (RgbaImg, RgbaImg, [f32; 2]) {
    let w = front.w;
    let h = front.h;
    let mut hair_body = RgbaImg::blank(w, h);
    let mut ahoge = RgbaImg::blank(w, h);

    // Find the exact Y where the narrow ahoge stem meets the widening rounded crown dome.
    // Scan upward from the mid-crown (y=220) to find the last row with span > 95px, so a wide
    // curved ahoge tip near the top can never trigger early!
    let mut dome_top_y = 138usize;
    for y in (40..220).rev() {
        let mut span = 0usize;
        for x in 360..664 {
            if front.px(x, y)[3] > 180 {
                span += 1;
            }
        }
        if span <= 95 {
            dome_top_y = y + 1;
            break;
        }
    }

    // Measure the exact narrow ahoge stem center just above the crown dome.
    let probe_y = dome_top_y.saturating_sub(4);
    let mut root_x0 = w;
    let mut root_x1 = 0usize;
    for x in 430..580 {
        if front.px(x, probe_y)[3] > 140 {
            root_x0 = root_x0.min(x);
            root_x1 = root_x1.max(x);
        }
    }
    if root_x0 >= root_x1 {
        root_x0 = 482;
        root_x1 = 508;
    }
    let root_cx = (root_x0 + root_x1) / 2;
    let stem_half_w = ((root_x1 - root_x0) / 2).clamp(6, 11);

    // Keep the entire rounded crown dome unbroken in `hair_body`.
    // Put ONLY pixels strictly inside the ahoge bounding box above `dome_top_y` into `ahoge`,
    // plus a narrow tapered root wedge tucked behind the dome center.
    let ahoge_root_depth = 14usize;
    let ahoge_root_end = (dome_top_y + ahoge_root_depth).min(h);
    for y in 0..h {
        for x in 0..w {
            let c = front.px(x, y);
            if c[3] < 20 {
                continue;
            }
            if y < dome_top_y && (440..=610).contains(&x) {
                ahoge.set(x, y, c);
            } else {
                hair_body.set(x, y, c);
                if y < ahoge_root_end {
                    let dy = y - dome_top_y;
                    let half =
                        stem_half_w.saturating_sub((dy * stem_half_w.saturating_sub(2)) / ahoge_root_depth);
                    if x.abs_diff(root_cx) <= half {
                        ahoge.set(x, y, c);
                    }
                }
            }
        }
    }

    // Remove any disconnected stray flecks from `ahoge`, keeping only the single connected
    // ahoge component anchored at `(root_cx, probe_y)`.
    keep_components_near_point(&mut ahoge, root_cx, probe_y, 24);

    let scale = 240.0 / w as f32;
    let pivot = [root_cx as f32 * scale, (dome_top_y as f32 + 2.0) * scale];
    (hair_body, ahoge, pivot)
}

/// Removes soft airbrushed cheek blush from `face` (replacing those pixels with uniform base skin
/// so K-means creates zero posterized blush rings) and returns smooth native SVG `<radialGradient>`
/// cheek blush elements positioned at the exact detected blush centroids.
fn extract_smooth_face_and_blush_svg(face: &RgbaImg) -> (RgbaImg, String) {
    use std::fmt::Write;
    let w = face.w;
    let h = face.h;

    // Sample clean base skin RGB from the nose bridge / lower forehead region.
    let mut sr = 0u64;
    let mut sg = 0u64;
    let mut sb = 0u64;
    let mut scnt = 0u64;
    for y in 460..535 {
        for x in 468..556 {
            let c = face.px(x, y);
            if c[3] > 230 && c[0] > 235 && c[1] > 215 && c[2] > 195 {
                sr += c[0] as u64;
                sg += c[1] as u64;
                sb += c[2] as u64;
                scnt += 1;
            }
        }
    }
    let base_skin = if scnt > 20 {
        [(sr / scnt) as u8, (sg / scnt) as u8, (sb / scnt) as u8]
    } else {
        [255, 240, 230]
    };

    let mut clean = face.clone();
    let mut blush_shapes = String::new();

    for (idx, (x0, x1)) in [(335usize, 465usize), (559usize, 689usize)]
        .into_iter()
        .enumerate()
    {
        let mut wx = 0.0f64;
        let mut wy = 0.0f64;
        let mut wsum = 0.0f64;
        for y in 480..595 {
            for x in x0..x1 {
                let c = face.px(x, y);
                if c[3] < 220 {
                    continue;
                }
                // Detect warm rosy blush (higher red-minus-green/blue than base skin, still bright).
                let dr = base_skin[0] as i32 - c[0] as i32;
                let dg = base_skin[1] as i32 - c[1] as i32;
                let db = base_skin[2] as i32 - c[2] as i32;
                let warmth = (dg + db) / 2 - dr;
                if c[0] > 220 && warmth > 5 && dg > 3 && dr < 24 {
                    let wt = warmth as f64;
                    wx += x as f64 * wt;
                    wy += y as f64 * wt;
                    wsum += wt;
                    // Blend blush pixels cleanly back to base skin for flat cel K-means.
                    clean.set(x, y, [base_skin[0], base_skin[1], base_skin[2], c[3]]);
                }
            }
        }
        let (cx, cy) = if wsum > 40.0 {
            ((wx / wsum) as f32 * 240.0 / w as f32, (wy / wsum) as f32 * 240.0 / h as f32)
        } else {
            (if idx == 0 { 93.0 } else { 147.0 }, 125.0)
        };
        // Smooth 4-ring concentric solid-alpha blush (eliminates per-pixel radialGradient sqrtf
        // on embedded MCUs while producing a soft rosy falloff).
        for (rx, ry, op) in [
            (12.2f32, 7.0f32, 0.07f32),
            (9.4, 5.4, 0.08),
            (6.8, 3.9, 0.09),
            (4.2, 2.4, 0.09),
        ] {
            let _ = write!(
                blush_shapes,
                r##"<ellipse cx="{cx:.2}" cy="{cy:.2}" rx="{rx:.1}" ry="{ry:.1}" fill="#FF8C82" fill-opacity="{op:.2}"/>"##
            );
        }
    }

    (clean, blush_shapes)
}

// ── Stacked Cel-Shaded Smooth Bézier Vectorizer ──────────────────────────────

type Point = (f32, f32);
type EdgeKey = (bool, u16, u16);

/// Traces `mask >= 128` via subpixel Marching Squares and emits one unified `<path>` element
/// elements (one per outer contour + its direct interior holes), enabling O(1) tile/band culling
/// and `FillRule::Winding` (`nonzero`) fast-sweeps for hole-free contours.
fn emit_traced_mask_svg_paths(
    mask: &[u8],
    w: usize,
    h: usize,
    scale_to_vb: f32,
    tol: f32,
    min_area: f32,
    hex: &str,
    out_svg: &mut String,
) {
    use std::fmt::Write;
    let pw = w + 2;
    let ph = h + 2;
    let mut padded = vec![0u8; pw * ph];
    let mut count = 0usize;
    for y in 0..h {
        for x in 0..w {
            let v = mask[y * w + x];
            padded[(y + 1) * pw + (x + 1)] = v;
            if v >= 128 {
                count += 1;
            }
        }
    }
    if count < 4 {
        return;
    }

    let mut adj: HashMap<EdgeKey, Vec<(EdgeKey, Point, Point)>> = HashMap::new();
    let mut edge_count = 0usize;
    let sample = |gx: usize, gy: usize| -> f32 { padded[gy * pw + gx] as f32 };
    let interp = |v0: f32, v1: f32| -> f32 {
        let denom = v1 - v0;
        if denom.abs() < 1e-3 {
            0.5
        } else {
            ((128.0 - v0) / denom).clamp(0.05, 0.95)
        }
    };

    for gy in 0..(ph - 1) {
        for gx in 0..(pw - 1) {
            let v_tl = sample(gx, gy);
            let v_tr = sample(gx + 1, gy);
            let v_br = sample(gx + 1, gy + 1);
            let v_bl = sample(gx, gy + 1);
            let c = ((v_tl >= 128.0) as u8)
                | (((v_tr >= 128.0) as u8) << 1)
                | (((v_br >= 128.0) as u8) << 2)
                | (((v_bl >= 128.0) as u8) << 3);
            if c == 0 || c == 15 {
                continue;
            }
            let x0 = gx as f32 - 0.5;
            let y0 = gy as f32 - 0.5;
            let cl = |px: f32, py: f32| (px.clamp(0.0, w as f32), py.clamp(0.0, h as f32));
            let e_top = (false, gx as u16, gy as u16);
            let e_right = (true, (gx + 1) as u16, gy as u16);
            let e_bot = (false, gx as u16, (gy + 1) as u16);
            let e_left = (true, gx as u16, gy as u16);
            let p_top = || cl(x0 + interp(v_tl, v_tr), y0);
            let p_right = || cl(x0 + 1.0, y0 + interp(v_tr, v_br));
            let p_bot = || cl(x0 + interp(v_bl, v_br), y0 + 1.0);
            let p_left = || cl(x0, y0 + interp(v_tl, v_bl));
            let mut push = |a: EdgeKey, pa: Point, b: EdgeKey, pb: Point| {
                adj.entry(a).or_default().push((b, pa, pb));
                edge_count += 1;
            };
            match c {
                1 => push(e_top, p_top(), e_left, p_left()),
                2 => push(e_right, p_right(), e_top, p_top()),
                3 => push(e_right, p_right(), e_left, p_left()),
                4 => push(e_bot, p_bot(), e_right, p_right()),
                5 => {
                    if 0.25 * (v_tl + v_tr + v_br + v_bl) >= 128.0 {
                        push(e_top, p_top(), e_right, p_right());
                        push(e_bot, p_bot(), e_left, p_left());
                    } else {
                        push(e_top, p_top(), e_left, p_left());
                        push(e_bot, p_bot(), e_right, p_right());
                    }
                },
                6 => push(e_bot, p_bot(), e_top, p_top()),
                7 => push(e_bot, p_bot(), e_left, p_left()),
                8 => push(e_left, p_left(), e_bot, p_bot()),
                9 => push(e_top, p_top(), e_bot, p_bot()),
                10 => {
                    if 0.25 * (v_tl + v_tr + v_br + v_bl) >= 128.0 {
                        push(e_right, p_right(), e_bot, p_bot());
                        push(e_left, p_left(), e_top, p_top());
                    } else {
                        push(e_right, p_right(), e_top, p_top());
                        push(e_left, p_left(), e_bot, p_bot());
                    }
                },
                11 => push(e_right, p_right(), e_bot, p_bot()),
                12 => push(e_left, p_left(), e_right, p_right()),
                13 => push(e_top, p_top(), e_right, p_right()),
                14 => push(e_left, p_left(), e_top, p_top()),
                _ => {},
            }
        }
    }

    let mut keys: Vec<EdgeKey> = adj.keys().copied().collect();
    keys.sort_unstable();
    let mut rings: Vec<(Vec<Point>, [f32; 4], f32)> = Vec::new();
    for sk in keys {
        while let Some(first) = adj.get_mut(&sk).and_then(Vec::pop) {
            let mut ring = Vec::with_capacity(64);
            ring.push(first.1);
            let mut ck = first.0;
            let mut lp = first.2;
            let mut steps = 0;
            while ck != sk && steps <= edge_count {
                steps += 1;
                if dist_sq(*ring.last().unwrap(), lp) > 1e-4 {
                    ring.push(lp);
                }
                let Some(next) = adj.get_mut(&ck).and_then(Vec::pop) else {
                    break;
                };
                ck = next.0;
                lp = next.2;
            }
            if ring.len() > 2 && dist_sq(ring[0], *ring.last().unwrap()) <= 1e-4 {
                ring.pop();
            }
            let abs_area = poly_area(&ring).abs();
            if ring.len() < 3 || abs_area < min_area {
                continue;
            }
            let mut min_x = f32::INFINITY;
            let mut min_y = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let mut max_y = f32::NEG_INFINITY;
            for &(rx, ry) in &ring {
                min_x = min_x.min(rx);
                min_y = min_y.min(ry);
                max_x = max_x.max(rx);
                max_y = max_y.max(ry);
            }
            rings.push((ring, [min_x, min_y, max_x, max_y], abs_area));
        }
    }
    if rings.is_empty() {
        return;
    }

    // Partition small left/right disjoint contours across X (`cx < 120` vs `cx >= 120`) so
    // `SparseDenseRasterizer` gets tight X bounding widths instead of sweeping empty center gaps,
    // while keeping total IrShape count compact (~52 shapes).
    rings.sort_by(|a, b| b.2.total_cmp(&a.2));
    let max_xf = w as f32;
    let max_yf = h as f32;
    let mid_x = (w as f32) * 0.5;
    let mut left_d = String::new();
    let mut right_d = String::new();
    let mut span_d = String::new();
    let mut left_n = 0usize;
    let mut right_n = 0usize;
    let mut span_n = 0usize;

    for (ring, bb, _) in &rings {
        if bb[2] <= mid_x + 8.0 {
            emit_ring_svg(ring, max_xf, max_yf, scale_to_vb, tol, &mut left_d);
            left_n += 1;
        } else if bb[0] >= mid_x - 8.0 {
            emit_ring_svg(ring, max_xf, max_yf, scale_to_vb, tol, &mut right_d);
            right_n += 1;
        } else {
            emit_ring_svg(ring, max_xf, max_yf, scale_to_vb, tol, &mut span_d);
            span_n += 1;
        }
    }

    // Only emit left/right split when there are no center-spanning outer contours whose holes
    // might fall entirely on one side!
    if span_n == 0 {
        for (d, cnt) in [(&left_d, left_n), (&right_d, right_n)] {
            if cnt == 1 {
                let _ = write!(out_svg, r#"<path d="{d}" fill="{hex}"/>"#);
            } else if cnt > 1 {
                let _ = write!(out_svg, r#"<path d="{d}" fill="{hex}" fill-rule="evenodd"/>"#);
            }
        }
    } else {
        span_d.push_str(&left_d);
        span_d.push_str(&right_d);
        let total = span_n + left_n + right_n;
        if total == 1 {
            let _ = write!(out_svg, r#"<path d="{span_d}" fill="{hex}"/>"#);
        } else {
            let _ = write!(out_svg, r#"<path d="{span_d}" fill="{hex}" fill-rule="evenodd"/>"#);
        }
    }
}

fn smooth_scalar_field(src: &[u8], w: usize, h: usize, passes: usize) -> Vec<u8> {
    if passes == 0 || w < 3 || h < 3 {
        return src.to_vec();
    }
    let mut cur = src.to_vec();
    let mut tmp = vec![0u8; w * h];
    for _ in 0..passes {
        // Horizontal [1, 2, 1] / 4
        for y in 0..h {
            let row = y * w;
            tmp[row] = cur[row];
            tmp[row + w - 1] = cur[row + w - 1];
            for x in 1..w - 1 {
                let s = cur[row + x - 1] as u32 + (cur[row + x] as u32) * 2 + cur[row + x + 1] as u32;
                tmp[row + x] = ((s + 2) >> 2) as u8;
            }
        }
        // Vertical [1, 2, 1] / 4
        cur[..w].copy_from_slice(&tmp[..w]);
        cur[(h - 1) * w..].copy_from_slice(&tmp[(h - 1) * w..]);
        for y in 1..h - 1 {
            let row = y * w;
            for x in 0..w {
                let s = tmp[row - w + x] as u32 + (tmp[row + x] as u32) * 2 + tmp[row + w + x] as u32;
                cur[row + x] = ((s + 2) >> 2) as u8;
            }
        }
    }
    cur
}

fn emit_ring_svg(raw: &[Point], max_x: f32, max_y: f32, sc: f32, tol: f32, out: &mut String) {
    use std::fmt::Write;
    let n = raw.len();
    let mut ring = raw.to_vec();
    if n >= 8 {
        let mut tmp = vec![(0.0f32, 0.0f32); n];
        for weight in [0.38f32, -0.36f32, 0.32f32, -0.30f32, 0.24f32, -0.22f32] {
            for i in 0..n {
                let p = ring[(i + n - 1) % n];
                let c = ring[i];
                let nx = ring[(i + 1) % n];
                let cand = (
                    (c.0 + weight * (0.5 * (p.0 + nx.0) - c.0)).clamp(0.0, max_x),
                    (c.1 + weight * (0.5 * (p.1 + nx.1) - c.1)).clamp(0.0, max_y),
                );
                let dx = cand.0 - raw[i].0;
                let dy = cand.1 - raw[i].1;
                let d2 = dx * dx + dy * dy;
                tmp[i] = if d2 <= 0.65 * 0.65 {
                    cand
                } else {
                    let k = 0.65 / d2.sqrt();
                    (raw[i].0 + dx * k, raw[i].1 + dy * k)
                };
            }
            core::mem::swap(&mut ring, &mut tmp);
        }
    }

    // Two-scale corner detection (rejects residual pixel-grid micro-bends while keeping sharp tips).
    let k_med = (n / 14).clamp(4, 6).min(n / 2).max(1);
    let k_fine = 3usize.min(n / 2).max(1);
    let mut score = vec![0.0f32; n];
    for i in 0..n {
        let c = ring[i];
        let v1m = norm((c.0 - ring[(i + n - k_med) % n].0, c.1 - ring[(i + n - k_med) % n].1));
        let v2m = norm((ring[(i + k_med) % n].0 - c.0, ring[(i + k_med) % n].1 - c.1));
        let dm = v1m.0 * v2m.0 + v1m.1 * v2m.1;
        let v1f = norm((c.0 - ring[(i + n - k_fine) % n].0, c.1 - ring[(i + n - k_fine) % n].1));
        let v2f = norm((ring[(i + k_fine) % n].0 - c.0, ring[(i + k_fine) % n].1 - c.1));
        let df = v1f.0 * v2f.0 + v1f.1 * v2f.1;
        if (dm < 0.32 && df < 0.60) || df < -0.25 {
            score[i] = (1.0 - dm).max(1.0 - df);
        }
    }
    let mut corners = Vec::new();
    for i in 0..n {
        let s = score[i];
        if s <= 0.0 {
            continue;
        }
        let mut peak = true;
        for d in 1..=k_fine {
            if score[(i + n - d) % n] > s || score[(i + d) % n] >= s {
                peak = false;
                break;
            }
        }
        if peak {
            corners.push(i);
        }
    }
    let smooth_closed = corners.is_empty();
    if smooth_closed {
        corners.push(0);
        corners.push(n / 2);
    }

    let p0 = ring[corners[0]];
    let _ = write!(out, "M{:.2} {:.2}", p0.0 * sc, p0.1 * sc);
    let ns = corners.len();
    for s in 0..ns {
        let i0 = corners[s];
        let i1 = corners[(s + 1) % ns];
        let mut span = Vec::new();
        let mut idx = i0;
        loop {
            span.push(ring[idx]);
            if idx == i1 && span.len() > 1 {
                break;
            }
            idx = (idx + 1) % n;
            if span.len() > n + 1 {
                break;
            }
        }
        if span.len() < 2 {
            continue;
        }
        let tl = if smooth_closed {
            let st = (n / 16).clamp(1, 3);
            let a = ring[(i0 + n - st) % n];
            let b = ring[(i0 + st) % n];
            norm((b.0 - a.0, b.1 - a.1))
        } else {
            span_tan(&span, true)
        };
        let tr = if smooth_closed {
            let st = (n / 16).clamp(1, 3);
            let a = ring[(i1 + n - st) % n];
            let b = ring[(i1 + st) % n];
            norm((a.0 - b.0, a.1 - b.1))
        } else {
            span_tan(&span, false)
        };
        fit_cubic_svg(&span, tl, tr, tol * tol, sc, 0, out);
    }
    out.push('Z');
}

fn span_tan(pts: &[Point], start: bool) -> Point {
    let n = pts.len();
    if n <= 2 {
        return if start {
            norm((pts[n - 1].0 - pts[0].0, pts[n - 1].1 - pts[0].1))
        } else {
            norm((pts[0].0 - pts[n - 1].0, pts[0].1 - pts[n - 1].1))
        };
    }
    if start {
        let d1 = (pts[1].0 - pts[0].0, pts[1].1 - pts[0].1);
        let d2 = (pts[2].0 - pts[0].0, pts[2].1 - pts[0].1);
        norm((0.65 * d1.0 + 0.175 * d2.0, 0.65 * d1.1 + 0.175 * d2.1))
    } else {
        let d1 = (pts[n - 2].0 - pts[n - 1].0, pts[n - 2].1 - pts[n - 1].1);
        let d2 = (pts[n - 3].0 - pts[n - 1].0, pts[n - 3].1 - pts[n - 1].1);
        norm((0.65 * d1.0 + 0.175 * d2.0, 0.65 * d1.1 + 0.175 * d2.1))
    }
}

fn fit_cubic_svg(pts: &[Point], tl: Point, tr: Point, tol_sq: f32, sc: f32, depth: u8, out: &mut String) {
    use std::fmt::Write;
    let n = pts.len();
    let p0 = pts[0];
    let p3 = pts[n - 1];
    if n <= 2 {
        let _ = write!(out, "L{:.2} {:.2}", p3.0 * sc, p3.1 * sc);
        return;
    }
    let mut max_line = 0.0f32;
    for &p in &pts[1..n - 1] {
        max_line = max_line.max(pt_seg_dist_sq(p, p0, p3));
    }
    let line_tol_sq = (tol_sq * 0.52).max((0.26 / sc) * (0.26 / sc));
    if max_line <= line_tol_sq {
        let _ = write!(out, "L{:.2} {:.2}", p3.0 * sc, p3.1 * sc);
        return;
    }
    let mut u = vec![0.0f32; n];
    for i in 1..n {
        u[i] = u[i - 1] + dist_sq(pts[i - 1], pts[i]).sqrt();
    }
    let total = u[n - 1];
    if total <= 1e-4 {
        let _ = write!(out, "L{:.2} {:.2}", p3.0 * sc, p3.1 * sc);
        return;
    }
    for v in &mut u[1..] {
        *v /= total;
    }
    let bez = gen_cubic(pts, &u, tl, tr);
    let mut max_err = 0.0f32;
    let mut split = n / 2;
    for i in 1..n - 1 {
        let q = eval_cubic(bez, u[i]);
        let d = dist_sq(q, pts[i]);
        if d >= max_err {
            max_err = d;
            split = i;
        }
    }
    if max_err <= tol_sq || depth >= 8 || split == 0 || split >= n - 1 {
        let _ = write!(
            out,
            "C{:.2} {:.2} {:.2} {:.2} {:.2} {:.2}",
            bez[1].0 * sc,
            bez[1].1 * sc,
            bez[2].0 * sc,
            bez[2].1 * sc,
            bez[3].0 * sc,
            bez[3].1 * sc
        );
        return;
    }
    let tc = norm((pts[split + 1].0 - pts[split - 1].0, pts[split + 1].1 - pts[split - 1].1));
    fit_cubic_svg(&pts[..=split], tl, (-tc.0, -tc.1), tol_sq, sc, depth + 1, out);
    fit_cubic_svg(&pts[split..], tc, tr, tol_sq, sc, depth + 1, out);
}

fn gen_cubic(pts: &[Point], u: &[f32], tl: Point, tr: Point) -> [Point; 4] {
    let p0 = pts[0];
    let p3 = pts[pts.len() - 1];
    let (mut c00, mut c01, mut c11, mut x0, mut x1) = (0.0f32, 0.0, 0.0, 0.0, 0.0);
    for (i, &p) in pts.iter().enumerate() {
        let t = u[i];
        let s = 1.0 - t;
        let b0 = s * s * s;
        let b1 = 3.0 * s * s * t;
        let b2 = 3.0 * s * t * t;
        let b3 = t * t * t;
        let a1 = (tl.0 * b1, tl.1 * b1);
        let a2 = (tr.0 * b2, tr.1 * b2);
        c00 += a1.0 * a1.0 + a1.1 * a1.1;
        c01 += a1.0 * a2.0 + a1.1 * a2.1;
        c11 += a2.0 * a2.0 + a2.1 * a2.1;
        let tmp = (
            p.0 - (p0.0 * (b0 + b1) + p3.0 * (b2 + b3)),
            p.1 - (p0.1 * (b0 + b1) + p3.1 * (b2 + b3)),
        );
        x0 += a1.0 * tmp.0 + a1.1 * tmp.1;
        x1 += a2.0 * tmp.0 + a2.1 * tmp.1;
    }
    let det = c00 * c11 - c01 * c01;
    let chord = dist_sq(p0, p3).sqrt();
    let def = chord / 3.0;
    let (al, ar) = if det.abs() > 1e-6 {
        let al = (x0 * c11 - x1 * c01) / det;
        let ar = (c00 * x1 - c01 * x0) / det;
        if al < 1e-4 * chord || ar < 1e-4 * chord || al > chord * 1.4 || ar > chord * 1.4 {
            (def, def)
        } else {
            (al, ar)
        }
    } else {
        (def, def)
    };
    [
        p0,
        (p0.0 + tl.0 * al, p0.1 + tl.1 * al),
        (p3.0 + tr.0 * ar, p3.1 + tr.1 * ar),
        p3,
    ]
}

fn eval_cubic(b: [Point; 4], t: f32) -> Point {
    let s = 1.0 - t;
    let (s2, t2) = (s * s, t * t);
    let (b0, b1, b2, b3) = (s2 * s, 3.0 * s2 * t, 3.0 * s * t2, t2 * t);
    (
        b0 * b[0].0 + b1 * b[1].0 + b2 * b[2].0 + b3 * b[3].0,
        b0 * b[0].1 + b1 * b[1].1 + b2 * b[2].1 + b3 * b[3].1,
    )
}

#[inline]
fn norm(v: Point) -> Point {
    let l = (v.0 * v.0 + v.1 * v.1).sqrt();
    if l <= 1e-6 { (1.0, 0.0) } else { (v.0 / l, v.1 / l) }
}

#[inline]
fn dist_sq(a: Point, b: Point) -> f32 {
    (a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)
}

fn pt_seg_dist_sq(p: Point, a: Point, b: Point) -> f32 {
    let (vx, vy) = (b.0 - a.0, b.1 - a.1);
    let l2 = vx * vx + vy * vy;
    if l2 <= 1e-6 {
        return dist_sq(p, a);
    }
    let t = (((p.0 - a.0) * vx + (p.1 - a.1) * vy) / l2).clamp(0.0, 1.0);
    dist_sq(p, (a.0 + vx * t, a.1 + vy * t))
}

fn poly_area(pts: &[Point]) -> f32 {
    let mut a = 0.0f32;
    for i in 0..pts.len() {
        let p0 = pts[i];
        let p1 = pts[(i + 1) % pts.len()];
        a += p0.0 * p1.1 - p1.0 * p0.1;
    }
    0.5 * a
}

struct CelTraceOpts<'a> {
    k_colors: usize,
    pivot: [f32; 2],
    tol: f32,
    min_area: f32,
    single_ink: bool,
    preserve_bright_stripes: bool,
    extra_svg: &'a str,
}

/// Vectorizes a clean cel-shaded RGBA layer into a stacked watertight multi-color SVG string
/// in `viewBox="0 0 240 240"` (shifted by optional `pivot` so the layer rotates cleanly around
/// its anatomical joint).
fn vectorize_cel_layer_to_svg(img: &RgbaImg, opts: &CelTraceOpts<'_>) -> String {
    use std::fmt::Write;
    let w = img.w;
    let h = img.h;
    let sc = 240.0 / (w as f32);
    let pivot = opts.pivot;

    // Collect foreground pixels & continuous 0..255 anti-aliased alpha field for smooth
    // subpixel Marching Squares contours.
    let mut fg_pixels: Vec<[f32; 3]> = Vec::new();
    let mut full_mask = vec![0u8; w * h];
    let mut alpha_field = vec![0u8; w * h];
    let mut luma_map = vec![255u8; w * h];
    for i in 0..(w * h) {
        let a = img.data[i * 4 + 3];
        alpha_field[i] = a;
        if a >= 120 {
            full_mask[i] = 255;
            let r = img.data[i * 4] as f32;
            let g = img.data[i * 4 + 1] as f32;
            let b = img.data[i * 4 + 2] as f32;
            luma_map[i] = (0.299 * r + 0.587 * g + 0.114 * b).round().clamp(0.0, 255.0) as u8;
            if a >= 180 {
                fg_pixels.push([r, g, b]);
            }
        }
    }
    if fg_pixels.len() < 4 {
        return r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 240"></svg>"##.to_string();
    }

    let mut svg = String::with_capacity(8192);
    svg.push_str(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 240">"##);
    if pivot[0].abs() > 1e-3 || pivot[1].abs() > 1e-3 {
        let _ = write!(svg, r#"<g transform="translate({:.2} {:.2})">"#, -pivot[0], -pivot[1]);
    }

    // Single-ink mode for crisp anime line layers (eyelashes, brows, blink arcs, closed smile):
    // measure the rich dark core ink color from the darkest 35% of pixels so anti-aliased skin
    // fringe never washes out the stroke color, and trace the smooth alpha field directly.
    if opts.single_ink {
        fg_pixels.sort_by(|a, b| (a[0] + a[1] + a[2]).total_cmp(&(b[0] + b[1] + b[2])));
        let take = (fg_pixels.len() * 35 / 100).max(1);
        let mut sum = [0.0f64; 3];
        for p in &fg_pixels[..take] {
            sum[0] += p[0] as f64;
            sum[1] += p[1] as f64;
            sum[2] += p[2] as f64;
        }
        let hex = format!(
            "#{:02X}{:02X}{:02X}",
            (sum[0] / take as f64).round().clamp(0.0, 255.0) as u8,
            (sum[1] / take as f64).round().clamp(0.0, 255.0) as u8,
            (sum[2] / take as f64).round().clamp(0.0, 255.0) as u8
        );
        // Trace the smooth continuous 0..255 alpha field (1-pass mild smooth) for zero stair-steps.
        let smooth_alpha = smooth_scalar_field(&alpha_field, w, h, 1);
        emit_traced_mask_svg_paths(&smooth_alpha, w, h, sc, opts.tol, opts.min_area, &hex, &mut svg);
        if !opts.extra_svg.is_empty() {
            svg.push_str(opts.extra_svg);
        }
        if pivot[0].abs() > 1e-3 || pivot[1].abs() > 1e-3 {
            svg.push_str("</g>");
        }
        svg.push_str("</svg>");
        return svg;
    }

    // Deterministic farthest-point seeding (seeded with darkest ink).
    let k = opts.k_colors.clamp(1, 12).min(fg_pixels.len());
    let mut centers: Vec<[f32; 3]> = Vec::with_capacity(k);
    let darkest = fg_pixels
        .iter()
        .copied()
        .min_by(|a, b| (a[0] + a[1] + a[2]).total_cmp(&(b[0] + b[1] + b[2])))
        .unwrap();
    centers.push(darkest);
    let stride = (fg_pixels.len() / 4096).max(1);
    while centers.len() < k {
        let mut best_p = fg_pixels[0];
        let mut best_d = -1.0f32;
        for &p in fg_pixels.iter().step_by(stride) {
            let md = centers
                .iter()
                .map(|c| (p[0] - c[0]).powi(2) + (p[1] - c[1]).powi(2) + (p[2] - c[2]).powi(2))
                .fold(f32::INFINITY, f32::min);
            if md > best_d {
                best_d = md;
                best_p = p;
            }
        }
        if best_d < 81.0 {
            break;
        }
        centers.push(best_p);
    }

    // 8 Lloyd iterations for clean cel cluster centroids.
    let kc = centers.len();
    for _ in 0..8 {
        let mut sums = vec![[0.0f64; 3]; kc];
        let mut cnts = vec![0u64; kc];
        for &p in fg_pixels.iter().step_by(stride) {
            let mut bi = 0;
            let mut bd = f32::INFINITY;
            for (ci, c) in centers.iter().enumerate() {
                let d = (p[0] - c[0]).powi(2) + (p[1] - c[1]).powi(2) + (p[2] - c[2]).powi(2);
                if d < bd {
                    bd = d;
                    bi = ci;
                }
            }
            sums[bi][0] += p[0] as f64;
            sums[bi][1] += p[1] as f64;
            sums[bi][2] += p[2] as f64;
            cnts[bi] += 1;
        }
        for ci in 0..kc {
            if cnts[ci] > 0 {
                centers[ci] = [
                    (sums[ci][0] / cnts[ci] as f64) as f32,
                    (sums[ci][1] / cnts[ci] as f64) as f32,
                    (sums[ci][2] / cnts[ci] as f64) as f32,
                ];
            }
        }
    }

    // Assign every foreground pixel to nearest cel cluster.
    let mut labels = vec![u8::MAX; w * h];
    for i in 0..(w * h) {
        if full_mask[i] == 0 {
            continue;
        }
        let p = [
            img.data[i * 4] as f32,
            img.data[i * 4 + 1] as f32,
            img.data[i * 4 + 2] as f32,
        ];
        let mut bi = 0;
        let mut bd = f32::INFINITY;
        for (ci, c) in centers.iter().enumerate() {
            let d = (p[0] - c[0]).powi(2) + (p[1] - c[1]).powi(2) + (p[2] - c[2]).powi(2);
            if d < bd {
                bd = d;
                bi = ci;
            }
        }
        labels[i] = bi as u8;
    }

    let darkest_idx = (0..kc)
        .min_by(|&a, &b| {
            let la = centers[a][0] * 0.3 + centers[a][1] * 0.59 + centers[a][2] * 0.11;
            let lb = centers[b][0] * 0.3 + centers[b][1] * 0.59 + centers[b][2] * 0.11;
            la.total_cmp(&lb)
        })
        .unwrap();
    let darkest_luma =
        centers[darkest_idx][0] * 0.3 + centers[darkest_idx][1] * 0.59 + centers[darkest_idx][2] * 0.11;
    let brightest_idx = (0..kc)
        .max_by(|&a, &b| {
            let la = centers[a][0] * 0.3 + centers[a][1] * 0.59 + centers[a][2] * 0.11;
            let lb = centers[b][0] * 0.3 + centers[b][1] * 0.59 + centers[b][2] * 0.11;
            la.total_cmp(&lb)
        })
        .unwrap();
    let brightest_luma =
        centers[brightest_idx][0] * 0.3 + centers[brightest_idx][1] * 0.59 + centers[brightest_idx][2] * 0.11;
    let keep_dark_lines = kc > 1 && darkest_luma < 110.0;
    let keep_bright_lines = opts.preserve_bright_stripes && kc > 1 && brightest_luma > 205.0;

    // 2 passes of 3x3 majority/mode smoothing to remove anti-alias speckles while preserving
    // thin connected anime lineart and (when requested) bright sailor collar stripes.
    if kc > 1 {
        let mut next = labels.clone();
        for _ in 0..2 {
            for y in 1..h - 1 {
                for x in 1..w - 1 {
                    let i = y * w + x;
                    let cur = labels[i];
                    if cur == u8::MAX {
                        continue;
                    }
                    let mut hist = [0u8; 16];
                    for dy in -1i32..=1 {
                        for dx in -1i32..=1 {
                            let ni = ((y as i32 + dy) as usize) * w + (x as i32 + dx) as usize;
                            let nl = labels[ni];
                            if nl != u8::MAX && (nl as usize) < 16 {
                                hist[nl as usize] += 1;
                            }
                        }
                    }
                    if keep_dark_lines && cur as usize == darkest_idx && hist[darkest_idx] >= 2 {
                        next[i] = cur;
                        continue;
                    }
                    if keep_bright_lines && cur as usize == brightest_idx && hist[brightest_idx] >= 2 {
                        next[i] = cur;
                        continue;
                    }
                    let mut best_l = cur;
                    let mut best_c = hist[cur as usize];
                    for (ci, &cnt) in hist.iter().enumerate().take(kc) {
                        if cnt > best_c {
                            best_c = cnt;
                            best_l = ci as u8;
                        }
                    }
                    next[i] = best_l;
                }
            }
            core::mem::swap(&mut labels, &mut next);
        }

        // 1-pass 1px gap-bridging close on thin dark anime lineart and bright collar stripes.
        next.copy_from_slice(&labels);
        for y in 1..h - 1 {
            for x in 1..w - 1 {
                let i = y * w + x;
                if full_mask[i] == 0 {
                    continue;
                }
                if keep_dark_lines && labels[i] as usize != darkest_idx && luma_map[i] < 160 {
                    let dl = darkest_idx as u8;
                    let bridge = (labels[i - 1] == dl && labels[i + 1] == dl)
                        || (labels[i - w] == dl && labels[i + w] == dl)
                        || (labels[i - w - 1] == dl && labels[i + w + 1] == dl)
                        || (labels[i - w + 1] == dl && labels[i + w - 1] == dl);
                    if bridge {
                        next[i] = dl;
                        continue;
                    }
                }
                if keep_bright_lines && labels[i] as usize != brightest_idx && luma_map[i] > 150 {
                    let bl = brightest_idx as u8;
                    let bridge = (labels[i - 1] == bl && labels[i + 1] == bl)
                        || (labels[i - w] == bl && labels[i + w] == bl)
                        || (labels[i - w - 1] == bl && labels[i + w + 1] == bl)
                        || (labels[i - w + 1] == bl && labels[i + w - 1] == bl);
                    if bridge {
                        next[i] = bl;
                    }
                }
            }
        }
        labels = next;
    }

    let mut area_cnt = vec![0usize; kc];
    for &l in &labels {
        if l != u8::MAX && (l as usize) < kc {
            area_cnt[l as usize] += 1;
        }
    }

    let mut order: Vec<usize> = (0..kc).filter(|&ci| area_cnt[ci] >= 4).collect();
    if order.is_empty() {
        if pivot[0].abs() > 1e-3 || pivot[1].abs() > 1e-3 {
            svg.push_str("</g>");
        }
        svg.push_str("</svg>");
        return svg;
    }
    let dominant = *order.iter().max_by_key(|&&ci| area_cnt[ci]).unwrap();
    let ink_on_top = keep_dark_lines && darkest_idx != dominant;

    order.sort_by(|&a, &b| {
        if a == dominant {
            return std::cmp::Ordering::Less;
        }
        if b == dominant {
            return std::cmp::Ordering::Greater;
        }
        if ink_on_top {
            if a == darkest_idx {
                return std::cmp::Ordering::Greater;
            }
            if b == darkest_idx {
                return std::cmp::Ordering::Less;
            }
        }
        area_cnt[b].cmp(&area_cnt[a])
    });

    for &ci in &order {
        let c = centers[ci];
        let hex = format!(
            "#{:02X}{:02X}{:02X}",
            c[0].round().clamp(0.0, 255.0) as u8,
            c[1].round().clamp(0.0, 255.0) as u8,
            c[2].round().clamp(0.0, 255.0) as u8
        );
        let scalar_field: Vec<u8> = if ci == dominant {
            // Trace the true continuous anti-aliased alpha field for the outer silhouette
            // (1 mild pass removes residual JPEG micro-jitter without rounding sharp tips).
            smooth_scalar_field(&alpha_field, w, h, 1)
        } else {
            let mut m = vec![0u8; w * h];
            for i in 0..(w * h) {
                if labels[i] as usize == ci {
                    m[i] = 255;
                }
            }
            // Gently dilate non-ink color fills by 1px inside full_mask so adjacent cel bands
            // overlap cleanly under lineart with zero hairline cracks, then convert binary 0/255
            // masks into smooth continuous subpixel scalar fields before Marching Squares.
            if !(ink_on_top && ci == darkest_idx) {
                let mut dil = m.clone();
                for y in 1..h - 1 {
                    for x in 1..w - 1 {
                        let i = y * w + x;
                        if m[i] == 0
                            && full_mask[i] == 255
                            && (m[i - 1] == 255 || m[i + 1] == 255 || m[i - w] == 255 || m[i + w] == 255)
                        {
                            dil[i] = 255;
                        }
                    }
                }
                // Clip smooth scalar field against the outer alpha silhouette so internal bands
                // never bleed past the smooth outer boundary.
                let mut sm = smooth_scalar_field(&dil, w, h, 2);
                for (v, &a) in sm.iter_mut().zip(alpha_field.iter()) {
                    *v = (*v).min(a);
                }
                sm
            } else {
                // Gently boost smoothed thin dark lineart so 1px strokes (Peak=127 after [1,2,1]/4)
                // stay continuous and smooth above the 128 Marching Squares isovalue instead of
                // breaking into dots.
                let mut sm = smooth_scalar_field(&m, w, h, 1);
                for (v, &a) in sm.iter_mut().zip(alpha_field.iter()) {
                    let boosted = ((*v as u32 * 5 + 2) / 4).min(255) as u8;
                    *v = boosted.min(a);
                }
                sm
            }
        };
        let layer_min_area = if ink_on_top && ci == darkest_idx {
            (opts.min_area * 0.45).max(0.6)
        } else {
            opts.min_area
        };
        emit_traced_mask_svg_paths(&scalar_field, w, h, sc, opts.tol, layer_min_area, &hex, &mut svg);
        // Inject extra SVG elements (e.g. smooth radial cheek blush) right after the skin base
        // so dark jawline/nose lineart still sits cleanly on top of the blush!
        if ci == dominant && !opts.extra_svg.is_empty() {
            svg.push_str(opts.extra_svg);
        }
    }

    if pivot[0].abs() > 1e-3 || pivot[1].abs() > 1e-3 {
        svg.push_str("</g>");
    }
    svg.push_str("</svg>");
    svg
}

/// Builds Sora (`puppet_vector.va`) from the Nano Banana split layers in `layers_dir`
/// (full desktop/WebAssembly fidelity).
pub fn build_sora_from_layers(layers_dir: &Path, debug_dir: Option<&Path>) -> Vec<u8> {
    build_sora_from_layers_ex(layers_dir, debug_dir, false)
}

/// Builds Sora (`puppet_vector.va`) with optional `mcu_compact` simplification for embedded
/// 1:1 native-pixel real-time rendering (reduces redundant tiny cubic Bézier segments ~3-4x
/// while preserving silhouette and cel-shaded anime fidelity at 400-480px).
pub fn build_sora_from_layers_ex(layers_dir: &Path, debug_dir: Option<&Path>, mcu_compact: bool) -> Vec<u8> {
    let concept = load_chroma_png(&layers_dir.join("concept.png"));
    let raw_body = load_chroma_png(&layers_dir.join("body_neck.png"));
    let raw_back = load_chroma_png(&layers_dir.join("back_hair.png"));
    let raw_face = load_chroma_png(&layers_dir.join("face_base.png"));
    let raw_front = load_chroma_png(&layers_dir.join("front_hair.png"));
    let raw_expr = load_chroma_png(&layers_dir.join("expr_blink_open.png"));

    let (bdx, bdy) = align_layer(&concept, &raw_body, 16, 650, 1020);
    let (hdx, hdy) = align_layer(&concept, &raw_back, 16, 200, 740);
    let (fdx, fdy) = align_layer(&concept, &raw_face, 16, 480, 680);
    let (frdx, frdy) = align_layer(&concept, &raw_front, 16, 120, 720);
    let (edx, edy) = align_layer(&concept, &raw_expr, 16, 120, 960);
    println!(
        "Sora layer alignment: body=({bdx},{bdy}) back=({hdx},{hdy}) face=({fdx},{fdy}) front=({frdx},{frdy}) expr=({edx},{edy})"
    );

    let mut body = raw_body.shifted(bdx, bdy);
    extend_neck_cap_upward(&mut body, 36);
    let back = raw_back.shifted(hdx, hdy);
    let face = raw_face.shifted(fdx, fdy);
    let front = raw_front.shifted(frdx, frdy);
    let expr = raw_expr.shifted(edx, edy);

    // Split front hair seamlessly into unified `front_hair` (warped smoothly by 3x3 WarpGrid) + `ahoge`.
    let (front_hair, ahoge, ahoge_pivot) = split_front_hair(&front);
    let (face_clean, blush_svg) = extract_smooth_face_and_blush_svg(&face);

    // Extract eyes, eyebrows, blink arcs, and open/closed mouths by diffing against `face`.
    let eye_l_raw = extract_diff_region(&concept, &face, Some(&front_hair), 330, 395, 480, 520, 42);
    let eye_r_raw = extract_diff_region(&concept, &face, Some(&front_hair), 544, 395, 694, 520, 42);
    let (eye_l_sclera, eye_l_iris, eye_l_lash) = split_eye_parts(&eye_l_raw, 330, 395, 480, 520);
    let (eye_r_sclera, eye_r_iris, eye_r_lash) = split_eye_parts(&eye_r_raw, 544, 395, 694, 520);

    let brow_l = extract_diff_region(&concept, &face, Some(&front_hair), 340, 345, 470, 405, 36);
    let brow_r = extract_diff_region(&concept, &face, Some(&front_hair), 554, 345, 684, 405, 36);

    let blink_l = extract_diff_region(&expr, &face, Some(&front_hair), 330, 405, 480, 510, 42);
    let blink_r = extract_diff_region(&expr, &face, Some(&front_hair), 544, 405, 694, 510, 42);

    let mut mouth_closed = extract_diff_region(&concept, &face, None, 462, 550, 562, 606, 32);
    let mut mouth_open = extract_diff_region(&expr, &face, None, 456, 542, 568, 614, 34);
    // Keep only connected components anchored near the mouth core so tiny chin/jawline
    // outline shifts between `expr_blink_open` and `face_base` never leak as floating marks.
    keep_components_near_point(&mut mouth_closed, 512, 578, 22);
    keep_components_near_point(&mut mouth_open, 512, 578, 28);

    // Save RGBA reconstruction debug check when requested.
    if let Some(dir) = debug_dir {
        let mut comp_open = RgbaImg::blank(1024, 1024);
        for l in [
            &back,
            &body,
            &face,
            &eye_l_sclera,
            &eye_r_sclera,
            &eye_l_iris,
            &eye_r_iris,
            &eye_l_lash,
            &eye_r_lash,
            &brow_l,
            &brow_r,
            &mouth_closed,
            &ahoge,
            &front_hair,
        ] {
            comp_open.composite_over(l);
        }
        let mut comp_blink = RgbaImg::blank(1024, 1024);
        for l in [
            &back,
            &body,
            &face,
            &blink_l,
            &blink_r,
            &brow_l,
            &brow_r,
            &mouth_open,
            &ahoge,
            &front_hair,
        ] {
            comp_blink.composite_over(l);
        }
        let c0 = concept.downsample2x();
        let c1 = comp_open.downsample2x();
        let c2 = comp_blink.downsample2x();
        let mut strip = vec![0u8; 512 * 3 * 512 * 4];
        for (col, im) in [&c0, &c1, &c2].into_iter().enumerate() {
            for y in 0..512 {
                let src_row = &im.data[y * 512 * 4..(y + 1) * 512 * 4];
                let dst = (y * 1536 + col * 512) * 4;
                strip[dst..dst + 512 * 4].copy_from_slice(src_row);
            }
        }
        let png = encode_rgba_png(&strip, 1536, 512).expect("debug strip png");
        fs::write(dir.join("sora_rgba_split_check.png"), png).expect("write split check");
    }

    // Trace all key visible layers at native 1024x1024 with smooth continuous scalar fields so
    // thin 1.5-2px anime lines (hair strands, collarbone, undershirt neckline) remain unbroken
    // instead of fracturing into dots at 512x512; keep `back_hair` at 512x512 for compact size.
    let ds = |im: &RgbaImg| im.downsample2x();
    let tol_mul = if mcu_compact { 2.15 } else { 1.0 };
    let area_mul = if mcu_compact { 2.5 } else { 1.0 };
    let trace_cel = |im: &RgbaImg, k: usize, pivot: [f32; 2], tol: f32, min_area: f32| {
        vectorize_cel_layer_to_svg(
            im,
            &CelTraceOpts {
                k_colors: k,
                pivot,
                tol: tol * tol_mul,
                min_area: min_area * area_mul,
                single_ink: false,
                preserve_bright_stripes: false,
                extra_svg: "",
            },
        )
    };
    let trace_ink = |im: &RgbaImg, pivot: [f32; 2], tol: f32, min_area: f32| {
        vectorize_cel_layer_to_svg(
            im,
            &CelTraceOpts {
                k_colors: 1,
                pivot,
                tol: tol * tol_mul,
                min_area: min_area * area_mul,
                single_ink: true,
                preserve_bright_stripes: false,
                extra_svg: "",
            },
        )
    };

    let body_src;
    let face_src;
    let front_src;
    let ahoge_src;
    let (body_ref, face_ref, front_ref, ahoge_ref) = if mcu_compact {
        body_src = ds(&body);
        face_src = ds(&face_clean);
        front_src = ds(&front_hair);
        ahoge_src = ds(&ahoge);
        (&body_src, &face_src, &front_src, &ahoge_src)
    } else {
        (&body, &face_clean, &front_hair, &ahoge)
    };

    let svg_back = trace_cel(&ds(&back), if mcu_compact { 3 } else { 6 }, [0.0, 0.0], 0.85, 3.5);
    let svg_body = vectorize_cel_layer_to_svg(
        body_ref,
        &CelTraceOpts {
            k_colors: if mcu_compact { 4 } else { 7 },
            pivot: [0.0, 0.0],
            tol: if mcu_compact { 2.25 } else { 1.35 },
            min_area: if mcu_compact { 12.0 } else { 10.0 },
            single_ink: false,
            preserve_bright_stripes: true,
            extra_svg: "",
        },
    );
    let svg_face = vectorize_cel_layer_to_svg(
        face_ref,
        &CelTraceOpts {
            k_colors: if mcu_compact { 3 } else { 4 },
            pivot: [0.0, 0.0],
            tol: if mcu_compact { 2.10 } else { 1.15 },
            min_area: if mcu_compact { 10.0 } else { 8.0 },
            single_ink: false,
            preserve_bright_stripes: false,
            extra_svg: &blush_svg,
        },
    );
    let svg_sclera_l = trace_cel(&eye_l_sclera, 2, [0.0, 0.0], 0.85, 2.5);
    let svg_sclera_r = trace_cel(&eye_r_sclera, 2, [0.0, 0.0], 0.85, 2.5);
    let svg_iris_l = trace_cel(&eye_l_iris, if mcu_compact { 3 } else { 6 }, [0.0, 0.0], 0.78, 2.0);
    let svg_iris_r = trace_cel(&eye_r_iris, if mcu_compact { 3 } else { 6 }, [0.0, 0.0], 0.78, 2.0);
    let svg_lash_l = trace_ink(&eye_l_lash, [0.0, 0.0], 0.80, 2.0);
    let svg_lash_r = trace_ink(&eye_r_lash, [0.0, 0.0], 0.80, 2.0);
    let svg_brow_l = trace_ink(&brow_l, [0.0, 0.0], 0.80, 1.6);
    let svg_brow_r = trace_ink(&brow_r, [0.0, 0.0], 0.80, 1.6);
    let svg_blink_l = trace_ink(&blink_l, [0.0, 0.0], 0.80, 2.0);
    let svg_blink_r = trace_ink(&blink_r, [0.0, 0.0], 0.80, 2.0);
    let svg_mouth_c = trace_ink(&mouth_closed, [120.0, 136.0], 0.75, 1.2);
    let svg_mouth_o = trace_cel(&mouth_open, if mcu_compact { 3 } else { 4 }, [120.0, 136.0], 0.75, 1.6);
    let svg_front_hair = trace_cel(
        front_ref,
        if mcu_compact { 5 } else { 10 },
        [0.0, 0.0],
        if mcu_compact { 1.15 } else { 1.40 },
        if mcu_compact { 5.5 } else { 11.0 },
    );
    let svg_ahoge = trace_cel(ahoge_ref, if mcu_compact { 3 } else { 4 }, ahoge_pivot, 0.90, 3.0);

    // Order layers strictly descending by resting `z_sort` (60.0 -> 8.0) so `eval_vector_scene_into`
    // sees `already_ordered == true` with zero root reordering overhead on resting frames.
    let all_layers: [(&str, &str); 17] = [
        ("back_hair", &svg_back),
        ("body_neck", &svg_body),
        ("face_base", &svg_face),
        ("eye_l_sclera", &svg_sclera_l),
        ("eye_r_sclera", &svg_sclera_r),
        ("eye_l_iris", &svg_iris_l),
        ("eye_r_iris", &svg_iris_r),
        ("mouth_closed", &svg_mouth_c),
        ("mouth_open", &svg_mouth_o),
        ("eye_l_lash", &svg_lash_l),
        ("eye_r_lash", &svg_lash_r),
        ("blink_l", &svg_blink_l),
        ("blink_r", &svg_blink_r),
        ("brow_l", &svg_brow_l),
        ("brow_r", &svg_brow_r),
        ("ahoge", &svg_ahoge),
        ("front_hair", &svg_front_hair),
    ];

    let total_svg: usize = all_layers.iter().map(|(_, s)| s.len()).sum();
    println!(
        "Sora 17-layer SVG sizes: total={} B (front={} body={} back={} face={})",
        total_svg,
        svg_front_hair.len(),
        svg_body.len(),
        svg_back.len(),
        svg_face.len(),
    );

    let rig_json = json!({
        "name": "Sora — Nano Banana 17-Layer Vector Anime Puppet",
        "nodes": [
            { "name": "root", "translation": [0.0, 0.0] },
            { "name": "body_pivot", "parent": "root", "translation": [120.0, 232.0] },
            { "name": "body_space", "parent": "body_pivot", "translation": [-120.0, -232.0] },
            { "name": "torso_breath_pivot", "parent": "body_space", "translation": [120.0, 238.0] },
            { "name": "torso_breath_space", "parent": "torso_breath_pivot", "translation": [-120.0, -238.0] },
            { "name": "body_neck", "parent": "torso_breath_space", "layer": "body_neck", "z_sort": 50.0 },
            { "name": "head_pivot", "parent": "body_space", "translation": [120.0, 152.0] },
            { "name": "head_space", "parent": "head_pivot", "translation": [-120.0, -152.0] },
            { "name": "head_top_driver", "parent": "head_space", "translation": [120.0, 48.0] },
            { "name": "back_hair", "parent": "head_space", "layer": "back_hair", "z_sort": 60.0 },
            { "name": "face_base", "parent": "head_space", "layer": "face_base", "z_sort": 30.0 },
            { "name": "eye_l_sclera", "parent": "head_space", "layer": "eye_l_sclera", "z_sort": 25.0 },
            { "name": "eye_r_sclera", "parent": "head_space", "layer": "eye_r_sclera", "z_sort": 25.0 },
            { "name": "eye_l_iris", "parent": "head_space", "layer": "eye_l_iris", "z_sort": 23.0 },
            { "name": "eye_r_iris", "parent": "head_space", "layer": "eye_r_iris", "z_sort": 23.0 },
            { "name": "eye_l_lash", "parent": "head_space", "layer": "eye_l_lash", "z_sort": 20.0 },
            { "name": "eye_r_lash", "parent": "head_space", "layer": "eye_r_lash", "z_sort": 20.0 },
            { "name": "blink_l", "parent": "head_space", "layer": "blink_l", "z_sort": 19.0, "opacity": 0.0 },
            { "name": "blink_r", "parent": "head_space", "layer": "blink_r", "z_sort": 19.0, "opacity": 0.0 },
            { "name": "brow_l", "parent": "head_space", "layer": "brow_l", "z_sort": 18.0 },
            { "name": "brow_r", "parent": "head_space", "layer": "brow_r", "z_sort": 18.0 },
            { "name": "mouth_closed", "parent": "head_space", "layer": "mouth_closed", "translation": [120.0, 136.0], "z_sort": 21.0 },
            { "name": "mouth_open", "parent": "head_space", "layer": "mouth_open", "translation": [120.0, 136.0], "z_sort": 20.5, "opacity": 0.0 },
            { "name": "ahoge", "parent": "head_space", "layer": "ahoge", "translation": [ahoge_pivot[0], ahoge_pivot[1]], "z_sort": 9.5 },
            { "name": "front_hair", "parent": "head_space", "layer": "front_hair", "z_sort": 8.0 },
            {
                "name": "front_hair_warp",
                "parent": "head_space",
                "warp": {
                    "cols": 3,
                    "rows": 3,
                    "bounds": [42.0, 26.0, 198.0, 182.0],
                    "targets": ["front_hair"]
                }
            },
            {
                "name": "back_hair_warp",
                "parent": "head_space",
                "warp": {
                    "cols": 2,
                    "rows": 2,
                    "bounds": [40.0, 28.0, 200.0, 186.0],
                    "targets": ["back_hair"]
                }
            }
        ],
        "params": [
            {
                "name": "Head::YawPitch",
                "is_2d": true,
                "min": [-1.0, -1.0],
                "max": [1.0, 1.0],
                "default": [0.0, 0.0],
                "axis_x": [0.0, 0.5, 1.0],
                "axis_y": [0.0, 0.5, 1.0],
                "bindings": [
                    { "node": "head_pivot", "target": "transform.t.x", "interpolate": "Cubic", "scalars": [-1.8, 0.0, 1.8, -2.2, 0.0, 2.2, -1.8, 0.0, 1.8] },
                    { "node": "head_pivot", "target": "transform.t.y", "interpolate": "Cubic", "scalars": [-1.6, -2.2, -1.6, 0.0, 0.0, 0.0, 2.2, 2.8, 2.2] },
                    { "node": "head_pivot", "target": "transform.r.z", "interpolate": "Cubic", "scalars": [-0.075, 0.0, 0.075, -0.09, 0.0, 0.09, -0.065, 0.0, 0.065] },
                    { "node": "back_hair", "target": "transform.t.x", "scalars": [0.8, 0.0, -0.8, 1.0, 0.0, -1.0, 0.8, 0.0, -0.8] },
                    { "node": "eye_l_sclera", "target": "transform.t.x", "scalars": [-3.0, 0.0, 3.0, -3.6, 0.0, 3.6, -3.0, 0.0, 3.0] },
                    { "node": "eye_r_sclera", "target": "transform.t.x", "scalars": [-3.0, 0.0, 3.0, -3.6, 0.0, 3.6, -3.0, 0.0, 3.0] },
                    { "node": "eye_l_sclera", "target": "transform.t.y", "scalars": [-1.8, -2.4, -1.8, 0.0, 0.0, 0.0, 2.0, 2.6, 2.0] },
                    { "node": "eye_r_sclera", "target": "transform.t.y", "scalars": [-1.8, -2.4, -1.8, 0.0, 0.0, 0.0, 2.0, 2.6, 2.0] },
                    { "node": "eye_l_iris", "target": "transform.t.x", "scalars": [-3.0, 0.0, 3.0, -3.6, 0.0, 3.6, -3.0, 0.0, 3.0] },
                    { "node": "eye_r_iris", "target": "transform.t.x", "scalars": [-3.0, 0.0, 3.0, -3.6, 0.0, 3.6, -3.0, 0.0, 3.0] },
                    { "node": "eye_l_iris", "target": "transform.t.y", "scalars": [-1.8, -2.4, -1.8, 0.0, 0.0, 0.0, 2.0, 2.6, 2.0] },
                    { "node": "eye_r_iris", "target": "transform.t.y", "scalars": [-1.8, -2.4, -1.8, 0.0, 0.0, 0.0, 2.0, 2.6, 2.0] },
                    { "node": "eye_l_lash", "target": "transform.t.x", "scalars": [-3.2, 0.0, 3.2, -3.8, 0.0, 3.8, -3.2, 0.0, 3.2] },
                    { "node": "eye_r_lash", "target": "transform.t.x", "scalars": [-3.2, 0.0, 3.2, -3.8, 0.0, 3.8, -3.2, 0.0, 3.2] },
                    { "node": "eye_l_lash", "target": "transform.t.y", "scalars": [-2.0, -2.6, -2.0, 0.0, 0.0, 0.0, 2.2, 2.8, 2.2] },
                    { "node": "eye_r_lash", "target": "transform.t.y", "scalars": [-2.0, -2.6, -2.0, 0.0, 0.0, 0.0, 2.2, 2.8, 2.2] },
                    { "node": "blink_l", "target": "transform.t.x", "scalars": [-3.2, 0.0, 3.2, -3.8, 0.0, 3.8, -3.2, 0.0, 3.2] },
                    { "node": "blink_r", "target": "transform.t.x", "scalars": [-3.2, 0.0, 3.2, -3.8, 0.0, 3.8, -3.2, 0.0, 3.2] },
                    { "node": "blink_l", "target": "transform.t.y", "scalars": [-2.0, -2.6, -2.0, 0.0, 0.0, 0.0, 2.2, 2.8, 2.2] },
                    { "node": "blink_r", "target": "transform.t.y", "scalars": [-2.0, -2.6, -2.0, 0.0, 0.0, 0.0, 2.2, 2.8, 2.2] },
                    { "node": "brow_l", "target": "transform.t.x", "scalars": [-3.4, 0.0, 3.4, -4.0, 0.0, 4.0, -3.4, 0.0, 3.4] },
                    { "node": "brow_r", "target": "transform.t.x", "scalars": [-3.4, 0.0, 3.4, -4.0, 0.0, 4.0, -3.4, 0.0, 3.4] },
                    { "node": "brow_l", "target": "transform.t.y", "scalars": [-2.8, -3.4, -2.8, 0.0, 0.0, 0.0, 1.8, 2.4, 1.8] },
                    { "node": "brow_r", "target": "transform.t.y", "scalars": [-2.8, -3.4, -2.8, 0.0, 0.0, 0.0, 1.8, 2.4, 1.8] },
                    { "node": "mouth_closed", "target": "transform.t.x", "scalars": [-2.8, 0.0, 2.8, -3.3, 0.0, 3.3, -2.8, 0.0, 2.8] },
                    { "node": "mouth_open", "target": "transform.t.x", "scalars": [-2.8, 0.0, 2.8, -3.3, 0.0, 3.3, -2.8, 0.0, 2.8] },
                    { "node": "mouth_closed", "target": "transform.t.y", "scalars": [-1.6, -2.0, -1.6, 0.0, 0.0, 0.0, 1.8, 2.2, 1.8] },
                    { "node": "mouth_open", "target": "transform.t.y", "scalars": [-1.6, -2.0, -1.6, 0.0, 0.0, 0.0, 1.8, 2.2, 1.8] },
                    { "node": "front_hair", "target": "transform.t.x", "scalars": [-2.8, 0.0, 2.8, -3.4, 0.0, 3.4, -2.8, 0.0, 2.8] },
                    { "node": "front_hair", "target": "transform.t.y", "scalars": [-1.2, -1.6, -1.2, 0.0, 0.0, 0.0, 1.2, 1.6, 1.2] },
                    { "node": "ahoge", "target": "transform.t.x", "scalars": [-2.8, 0.0, 2.8, -3.4, 0.0, 3.4, -2.8, 0.0, 2.8] },
                    { "node": "ahoge", "target": "transform.t.y", "scalars": [-1.2, -1.6, -1.2, 0.0, 0.0, 0.0, 1.2, 1.6, 1.2] }
                ]
            },
            {
                "name": "Eye::Gaze",
                "is_2d": true,
                "min": [-1.0, -1.0],
                "max": [1.0, 1.0],
                "default": [0.0, 0.0],
                "axis_x": [0.0, 1.0],
                "axis_y": [0.0, 1.0],
                "bindings": [
                    { "node": "eye_l_iris", "target": "transform.t.x", "scalars": [-1.9, 1.9, -1.9, 1.9] },
                    { "node": "eye_r_iris", "target": "transform.t.x", "scalars": [-1.9, 1.9, -1.9, 1.9] },
                    { "node": "eye_l_iris", "target": "transform.t.y", "scalars": [-1.2, -1.2, 1.2, 1.2] },
                    { "node": "eye_r_iris", "target": "transform.t.y", "scalars": [-1.2, -1.2, 1.2, 1.2] }
                ]
            },
            {
                "name": "Eye::Blink",
                "is_2d": false,
                "min": [0.0, 0.0],
                "max": [1.0, 0.0],
                "default": [0.0, 0.0],
                "axis_x": [0.0, 0.65, 1.0],
                "bindings": [
                    { "node": "eye_l_sclera", "target": "opacity", "interpolate": "Nearest", "scalars": [1.0, 1.0, 0.0] },
                    { "node": "eye_r_sclera", "target": "opacity", "interpolate": "Nearest", "scalars": [1.0, 1.0, 0.0] },
                    { "node": "eye_l_iris", "target": "opacity", "interpolate": "Nearest", "scalars": [1.0, 1.0, 0.0] },
                    { "node": "eye_r_iris", "target": "opacity", "interpolate": "Nearest", "scalars": [1.0, 1.0, 0.0] },
                    { "node": "eye_l_lash", "target": "opacity", "interpolate": "Nearest", "scalars": [1.0, 1.0, 0.0] },
                    { "node": "eye_r_lash", "target": "opacity", "interpolate": "Nearest", "scalars": [1.0, 1.0, 0.0] },
                    { "node": "blink_l", "target": "opacity", "additive": true, "interpolate": "Nearest", "scalars": [0.0, 0.0, 1.0] },
                    { "node": "blink_r", "target": "opacity", "additive": true, "interpolate": "Nearest", "scalars": [0.0, 0.0, 1.0] },
                    { "node": "eye_l_lash", "target": "transform.t.y", "scalars": [0.0, 2.2, 3.2] },
                    { "node": "eye_r_lash", "target": "transform.t.y", "scalars": [0.0, 2.2, 3.2] },
                    { "node": "brow_l", "target": "transform.t.y", "scalars": [0.0, 1.2, 2.0] },
                    { "node": "brow_r", "target": "transform.t.y", "scalars": [0.0, 1.2, 2.0] }
                ]
            },
            {
                "name": "Mouth::Open",
                "is_2d": false,
                "min": [0.0, 0.0],
                "max": [1.0, 0.0],
                "default": [0.0, 0.0],
                "axis_x": [0.0, 0.08, 0.22, 1.0],
                "bindings": [
                    { "node": "mouth_closed", "target": "opacity", "interpolate": "Nearest", "scalars": [1.0, 0.0, 0.0, 0.0] },
                    { "node": "mouth_open", "target": "opacity", "additive": true, "interpolate": "Nearest", "scalars": [0.0, 1.0, 1.0, 1.0] },
                    { "node": "mouth_open", "target": "transform.s.y", "scalars": [0.16, 0.24, 0.48, 1.06] },
                    { "node": "brow_l", "target": "transform.t.y", "scalars": [0.0, -0.2, -0.5, -1.4] },
                    { "node": "brow_r", "target": "transform.t.y", "scalars": [0.0, -0.2, -0.5, -1.4] }
                ]
            },
            {
                "name": "Breath",
                "is_2d": false,
                "min": [-1.0, 0.0],
                "max": [1.0, 0.0],
                "default": [0.0, 0.0],
                "axis_x": [0.0, 1.0],
                "bindings": [
                    { "node": "torso_breath_pivot", "target": "transform.s.y", "scalars": [0.992, 1.008] },
                    { "node": "torso_breath_pivot", "target": "transform.s.x", "scalars": [0.997, 1.003] }
                ]
            },
            {
                "name": "Body::Sway",
                "is_2d": false,
                "min": [-1.0, 0.0],
                "max": [1.0, 0.0],
                "default": [0.0, 0.0],
                "axis_x": [0.0, 1.0],
                "bindings": [
                    { "node": "body_pivot", "target": "transform.r.z", "scalars": [-0.03, 0.03] },
                    { "node": "body_pivot", "target": "transform.t.x", "scalars": [-1.8, 1.8] }
                ]
            },
            {
                "name": "HairPhysics",
                "is_2d": true,
                "min": [-1.0, -1.0],
                "max": [1.0, 1.0],
                "default": [0.0, 0.0],
                "axis_x": [0.0, 1.0],
                "axis_y": [0.0, 1.0],
                "bindings": [
                    { "node": "ahoge", "target": "transform.r.z", "scalars": [-0.18, 0.18, -0.18, 0.18] },
                    {
                        "node": "front_hair_warp",
                        "target": "deform",
                        "deform": [
                            [[0.0, 0.0], [0.0, 0.0], [0.0, 0.0], [-2.2, -0.8], [-1.4, -0.5], [-2.2, -0.8], [-6.2, -2.0], [-4.2, -1.4], [-6.2, -2.0]],
                            [[0.0, 0.0], [0.0, 0.0], [0.0, 0.0], [2.2, -0.8], [1.4, -0.5], [2.2, -0.8], [6.2, -2.0], [4.2, -1.4], [6.2, -2.0]],
                            [[0.0, 0.0], [0.0, 0.0], [0.0, 0.0], [-2.2, 1.0], [-1.4, 0.7], [-2.2, 1.0], [-6.2, 2.8], [-4.2, 2.0], [-6.2, 2.8]],
                            [[0.0, 0.0], [0.0, 0.0], [0.0, 0.0], [2.2, 1.0], [1.4, 0.7], [2.2, 1.0], [6.2, 2.8], [4.2, 2.0], [6.2, 2.8]]
                        ]
                    },
                    {
                        "node": "back_hair_warp",
                        "target": "deform",
                        "deform": [
                            [[0.0, 0.0], [0.0, 0.0], [-7.0, -2.0], [-7.0, -2.0]],
                            [[0.0, 0.0], [0.0, 0.0], [7.0, -2.0], [7.0, -2.0]],
                            [[0.0, 0.0], [0.0, 0.0], [-7.0, 3.0], [-7.0, 3.0]],
                            [[0.0, 0.0], [0.0, 0.0], [7.0, 3.0], [7.0, 3.0]]
                        ]
                    }
                ]
            }
        ],
        "physics": [
            {
                "model": "SpringPendulum",
                "driver_node": "head_top_driver",
                "output_param": "HairPhysics",
                "output_axis": 2,
                "gravity": 9.8,
                "length": 44.0,
                "frequency": 2.0,
                "angle_damping": 0.38,
                "length_damping": 0.42,
                "output_scale": [2.2, 1.8]
            }
        ]
    })
    .to_string();

    compile_vector_rig_to_bytes(
        &all_layers,
        [0.0, 0.0, 240.0, 240.0],
        &rig_json,
        RigCompileOptions::default(),
    )
    .expect("compile Nano Banana Sora vector rig")
}
