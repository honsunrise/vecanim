//! Zero-parse canonical SVG emitter for [`CompiledAsset`] (`#[cfg(feature = "svg")]`).

use alloc::borrow::ToOwned;
use alloc::string::String;
use core::fmt::Write as _;
use core::ops::Range;

use libm::fabsf;

use vecanim_ir::{
    AssetFlags, BAKED_COLOR_SLOT, CompiledAsset, EvaluatedScene, IDENTITY_TRANSFORM, IrAnimHeader,
    IrColor, IrGeom, IrGradientKind, IrLineCap, IrLineJoin, IrNode, IrPaint, IrPathCmd, IrPayload,
    IrSpreadMethod, MAX_TREE_DEPTH, PlaybackMode, Rgb, secs_to_ms_round,
};

use crate::engine::{RenderOptions, expand_view_box_in_place};

/// Emits a clean, standalone canonical SVG document from `asset` without parsing XML.
///
/// Supports both [`IrPayload::Vector`] (zero-parse emission at static or animated timestamp)
/// and [`IrPayload::BakedFrames`] (returns the nearest pre-baked frame with optional colour substitution).
pub fn emit_svg(asset: &CompiledAsset, opts: RenderOptions) -> String {
    let effective_color = if asset.is_no_derivatives() {
        None
    } else if opts.white_tint_mask {
        Some(Rgb::new(255, 255, 255))
    } else {
        opts.color
    };
    let stroke_override = if asset.is_no_derivatives() {
        None
    } else {
        opts.stroke_width.filter(|w| w.is_finite() && *w > 0.0)
    };

    match &asset.payload {
        IrPayload::BakedFrames {
            static_svg,
            anim_frames,
        } => {
            let base = match opts.resolved_time_ms() {
                Some(t_ms) if !anim_frames.is_empty() => {
                    nearest_baked_frame(anim_frames, asset.anim, t_ms)
                }
                _ => static_svg.as_str(),
            };
            if base.contains(BAKED_COLOR_SLOT) {
                let replacement = match effective_color {
                    Some(rgb) if asset.supports_color() => Some(rgb.hex()),
                    _ => None,
                };
                let token = replacement.as_deref().unwrap_or("currentColor");
                base.replace(BAKED_COLOR_SLOT, token)
            } else if !asset.flags.contains(AssetFlags::BAKED_COLOR_SLOTS)
                && let Some(rgb) = effective_color
                && asset.supports_color()
            {
                replace_current_color_fast(base, rgb)
            } else {
                base.to_owned()
            }
        }
        IrPayload::Vector(scene) => {
            let mut eval = match opts.resolved_time_ms() {
                Some(t_ms) => scene.eval_at(asset.view_box, t_ms),
                None => scene.eval_static(asset.view_box),
            };
            if opts.apply_bleed
                && let Some(anim) = asset.anim
            {
                expand_view_box_in_place(&mut eval.view_box, anim.bleed_fraction);
            }
            format_evaluated_svg(asset, &eval, effective_color, stroke_override)
        }
    }
}

/// Fast ASCII case-insensitive word-bounded replacement of `currentColor` for standalone SVG strings.
///
/// Assets compiled by `vecanim-compiler` into [`IrPayload::BakedFrames`] pre-encode verified
/// color substitution sites with [`BAKED_COLOR_SLOT`] so [`emit_svg`] performs zero XML/CSS parsing.
pub fn replace_current_color_fast(markup: &str, color: Rgb) -> String {
    const NEEDLE: &[u8] = b"currentcolor";
    let bytes = markup.as_bytes();
    if bytes.len() < NEEDLE.len() {
        return markup.to_owned();
    }
    if !bytes.contains(&b'<') {
        return replace_current_color_in_slice(markup, color, false)
            .unwrap_or_else(|| markup.to_owned());
    }
    // If `<style>` contains an attribute selector referencing `currentColor` (e.g.
    // `[fill=currentColor]`), rewriting XML attributes would break selector matching;
    // inject `color="#rrggbb"` on the root `<svg>` element instead when safe.
    let attr_sel = style_current_color_attr_selectors(markup, color);
    if attr_sel.any_paint
        && let Some(injected) = inject_root_color_attr_fast(
            markup,
            color,
            attr_sel.style_attr,
            attr_sel.color_attr,
            attr_sel.sheet_color_decl,
        )
    {
        return injected;
    }
    let mut hex: Option<String> = None;
    let mut out = String::new();
    let mut i = 0usize;
    let mut copied = 0usize;
    let mut style_depth = 0usize;

    let push_replaced = |out: &mut String,
                         copied: &mut usize,
                         hex: &mut Option<String>,
                         seg_start: usize,
                         seg_end: usize,
                         check_id_attr: bool| {
        let seg = &markup[seg_start..seg_end];
        if seg.len() < NEEDLE.len() {
            return;
        }
        let seg_bytes = seg.as_bytes();
        let mut j = 0usize;
        while j + NEEDLE.len() <= seg_bytes.len() {
            if seg_bytes[j..j + NEEDLE.len()].eq_ignore_ascii_case(NEEDLE) {
                let abs_pos = seg_start + j;
                let before_ok = abs_pos == 0
                    || !(!bytes[abs_pos - 1].is_ascii()
                        || bytes[abs_pos - 1].is_ascii_alphanumeric()
                        || bytes[abs_pos - 1] == b'-'
                        || bytes[abs_pos - 1] == b'_'
                        || bytes[abs_pos - 1] == b'#'
                        || bytes[abs_pos - 1] == b'.');
                let after_idx = abs_pos + NEEDLE.len();
                let after_ok = after_idx == bytes.len()
                    || !(!bytes[after_idx].is_ascii()
                        || bytes[after_idx].is_ascii_alphanumeric()
                        || bytes[after_idx] == b'-'
                        || bytes[after_idx] == b'_'
                        || bytes[after_idx] == b'.');
                if before_ok
                    && after_ok
                    && !is_inside_url_func(bytes, abs_pos)
                    && !is_css_animation_name_context(bytes, abs_pos)
                    && (!check_id_attr || !is_xml_id_attr_value(bytes, abs_pos))
                {
                    if out.is_empty() {
                        out.reserve(markup.len());
                    }
                    let hex_str = hex.get_or_insert_with(|| color.hex());
                    out.push_str(&markup[*copied..abs_pos]);
                    out.push_str(hex_str);
                    *copied = after_idx;
                    j += NEEDLE.len();
                    continue;
                }
            }
            j += 1;
        }
    };

    while i < bytes.len() {
        let Some(rel) = markup[i..].find('<') else {
            if style_depth > 0 {
                push_replaced(&mut out, &mut copied, &mut hex, i, bytes.len(), true);
            }
            break;
        };
        let pos = i + rel;
        if style_depth > 0 && pos > i {
            push_replaced(&mut out, &mut copied, &mut hex, i, pos, true);
        }
        if markup[pos..].starts_with("<!--") {
            i = markup[pos + 4..]
                .find("-->")
                .map_or(bytes.len(), |p| pos + 4 + p + 3);
            continue;
        }
        if markup[pos..].starts_with("<![CDATA[") {
            if let Some(p) = markup[pos + 9..].find("]]>") {
                let cdata_start = pos + 9;
                let cdata_end = cdata_start + p;
                if style_depth > 0 {
                    push_replaced(&mut out, &mut copied, &mut hex, cdata_start, cdata_end, true);
                }
                i = cdata_end + 3;
            } else {
                break;
            }
            continue;
        }
        if markup[pos..].starts_with("<?") || markup[pos..].starts_with("<!") {
            i = markup[pos..]
                .find('>')
                .map_or(bytes.len(), |p| pos + p + 1);
            continue;
        }

        // Scan element tag, tracking quoted attribute values.
        let mut cur = pos + 1;
        let closing = bytes.get(cur) == Some(&b'/');
        if closing {
            cur += 1;
        }
        let name_start = cur;
        while cur < bytes.len()
            && !bytes[cur].is_ascii_whitespace()
            && bytes[cur] != b'>'
            && bytes[cur] != b'/'
        {
            cur += 1;
        }
        let raw_name = &markup[name_start..cur];
        let local_name = raw_name.rsplit_once(':').map_or(raw_name, |(_, l)| l);
        let is_style = local_name.eq_ignore_ascii_case("style");
        let mut quote: Option<u8> = None;
        let mut val_start = 0usize;
        let mut self_closing = false;
        while cur < bytes.len() {
            let b = bytes[cur];
            match quote {
                Some(q) if b == q => {
                    if !closing {
                        push_replaced(&mut out, &mut copied, &mut hex, val_start, cur, true);
                    }
                    quote = None;
                }
                Some(_) => {}
                None if b == b'"' || b == b'\'' => {
                    quote = Some(b);
                    val_start = cur + 1;
                }
                None if b == b'>' => {
                    self_closing = !closing && cur > pos + 1 && bytes[cur - 1] == b'/';
                    cur += 1;
                    break;
                }
                None => {}
            }
            cur += 1;
        }
        if is_style {
            if closing {
                style_depth = style_depth.saturating_sub(1);
            } else if !self_closing {
                style_depth += 1;
            }
        }
        i = cur;
    }
    if copied == 0 {
        return markup.to_owned();
    }
    out.push_str(&markup[copied..]);
    out
}

fn replace_current_color_in_slice(markup: &str, color: Rgb, check_id_attr: bool) -> Option<String> {
    const NEEDLE: &[u8] = b"currentcolor";
    let bytes = markup.as_bytes();
    let mut hex: Option<String> = None;
    let mut out = String::new();
    let mut i = 0usize;
    let mut copied = 0usize;
    while i + NEEDLE.len() <= bytes.len() {
        if bytes[i..i + NEEDLE.len()].eq_ignore_ascii_case(NEEDLE) {
            let before_ok = i == 0
                || !(bytes[i - 1].is_ascii_alphanumeric()
                    || bytes[i - 1] == b'-'
                    || bytes[i - 1] == b'_'
                    || bytes[i - 1] == b'#'
                    || bytes[i - 1] == b'.');
            let after_idx = i + NEEDLE.len();
            let after_ok = after_idx == bytes.len()
                || !(bytes[after_idx].is_ascii_alphanumeric()
                    || bytes[after_idx] == b'-'
                    || bytes[after_idx] == b'_'
                    || bytes[after_idx] == b'.');
            if before_ok && after_ok && (!check_id_attr || !is_xml_id_attr_value(bytes, i)) {
                if out.is_empty() {
                    out.reserve(markup.len());
                }
                let hex_str = hex.get_or_insert_with(|| color.hex());
                out.push_str(&markup[copied..i]);
                out.push_str(hex_str);
                i = after_idx;
                copied = after_idx;
                continue;
            }
        }
        i += 1;
    }
    if copied == 0 {
        return None;
    }
    out.push_str(&markup[copied..]);
    Some(out)
}

fn is_xml_id_attr_value(bytes: &[u8], pos: usize) -> bool {
    // First locate the enclosing XML opening tag (`<`) before `pos` and scan its attributes
    // forward with proper outer-quote matching so inner quotes (e.g. `href="data:image/svg+xml,...fill='currentColor'..."`)
    // never misattribute `pos` to an inner string instead of the enclosing XML attribute.
    let mut lt = pos;
    while lt > 0 && bytes[lt] != b'<' && bytes[lt] != b'>' {
        lt -= 1;
    }
    if bytes.get(lt) == Some(&b'<') {
        let mut a = lt + 1;
        while a < pos && !bytes[a].is_ascii_whitespace() && bytes[a] != b'/' && bytes[a] != b'>' {
            a += 1;
        }
        while a < pos {
            while a < pos && bytes[a].is_ascii_whitespace() {
                a += 1;
            }
            let ns = a;
            while a < pos
                && !bytes[a].is_ascii_whitespace()
                && bytes[a] != b'='
                && bytes[a] != b'/'
                && bytes[a] != b'>'
            {
                a += 1;
            }
            let attr = &bytes[ns..a];
            if a == ns {
                a += 1;
                continue;
            }
            while a < pos && bytes[a].is_ascii_whitespace() {
                a += 1;
            }
            if a >= pos || bytes[a] != b'=' {
                continue;
            }
            a += 1;
            while a < pos && bytes[a].is_ascii_whitespace() {
                a += 1;
            }
            if a >= pos {
                break;
            }
            if bytes[a] == b'"' || bytes[a] == b'\'' {
                let q = bytes[a];
                let vs = a + 1;
                let mut ve = vs;
                while ve < bytes.len() && bytes[ve] != q {
                    ve += 1;
                }
                if pos >= vs && pos < ve {
                    return attr.eq_ignore_ascii_case(b"id")
                        || attr.eq_ignore_ascii_case(b"xml:id")
                        || attr.eq_ignore_ascii_case(b"class")
                        || attr.eq_ignore_ascii_case(b"name")
                        || attr.eq_ignore_ascii_case(b"href")
                        || attr.eq_ignore_ascii_case(b"xlink:href")
                        || (attr.len() >= 5 && attr[..5].eq_ignore_ascii_case(b"data-"));
                }
                a = (ve + 1).min(bytes.len());
            } else {
                let vs = a;
                let mut ve = vs;
                while ve < bytes.len() && !bytes[ve].is_ascii_whitespace() && bytes[ve] != b'>' {
                    ve += 1;
                }
                if pos >= vs && pos < ve {
                    return attr.eq_ignore_ascii_case(b"id")
                        || attr.eq_ignore_ascii_case(b"xml:id")
                        || attr.eq_ignore_ascii_case(b"class")
                        || attr.eq_ignore_ascii_case(b"name")
                        || attr.eq_ignore_ascii_case(b"href")
                        || attr.eq_ignore_ascii_case(b"xlink:href")
                        || (attr.len() >= 5 && attr[..5].eq_ignore_ascii_case(b"data-"));
                }
                a = ve;
            }
        }
    }
    let mut k = pos;
    while k > 0
        && !matches!(
            bytes[k - 1],
            b'"' | b'\'' | b'<' | b'>' | b'=' | b';' | b'{' | b'}' | b'[' | b']'
        )
    {
        k -= 1;
    }
    if k == 0 {
        return false;
    }
    let quoted = bytes[k - 1] == b'"' || bytes[k - 1] == b'\'';
    if quoted {
        k -= 1;
        while k > 0 && bytes[k - 1].is_ascii_whitespace() {
            k -= 1;
        }
    }
    if k == 0 || bytes[k - 1] != b'=' {
        return false;
    }
    k -= 1;
    if k > 0 && matches!(bytes[k - 1], b'~' | b'|' | b'^' | b'$' | b'*') {
        k -= 1;
    }
    while k > 0 && bytes[k - 1].is_ascii_whitespace() {
        k -= 1;
    }
    let name_end = k;
    while k > 0
        && (bytes[k - 1].is_ascii_alphanumeric()
            || bytes[k - 1] == b'-'
            || bytes[k - 1] == b'_'
            || bytes[k - 1] == b':'
            || bytes[k - 1] == b'|')
    {
        k -= 1;
    }
    let mut b = k;
    while b > 0 && bytes[b - 1].is_ascii_whitespace() {
        b -= 1;
    }
    if b > 0 && bytes[b - 1] == b'[' && k < name_end {
        return true;
    }
    if !quoted {
        return false;
    }
    let attr = &bytes[k..name_end];
    attr.eq_ignore_ascii_case(b"id")
        || attr.eq_ignore_ascii_case(b"xml:id")
        || attr.eq_ignore_ascii_case(b"class")
        || attr.eq_ignore_ascii_case(b"name")
        || attr.eq_ignore_ascii_case(b"href")
        || attr.eq_ignore_ascii_case(b"xlink:href")
        || (attr.len() >= 5 && attr[..5].eq_ignore_ascii_case(b"data-"))
}

/// Returns `true` when `abs_pos` lies inside a CSS `url(...)` argument (such as `url(#paint:currentColor)`),
/// skipping over XML character/entity references like `&quot;` or `&#34;` whose trailing `;` is not a
/// CSS declaration terminator.
fn is_inside_url_func(bytes: &[u8], abs_pos: usize) -> bool {
    let mut j = abs_pos;
    while j > 0 {
        j -= 1;
        match bytes[j] {
            b'(' => {
                if j >= 3
                    && bytes[j - 3..j].eq_ignore_ascii_case(b"url")
                    && (j == 3
                        || !(bytes[j - 4].is_ascii_alphanumeric()
                            || bytes[j - 4] == b'-'
                            || bytes[j - 4] == b'_'))
                {
                    return true;
                }
                return false;
            }
            b';' => {
                // Skip backward over XML entities (`&quot;`, `&apos;`, `&#34;`, `&#x22;`).
                let mut k = j;
                while k > 0 && j - k <= 12 {
                    k -= 1;
                    let b = bytes[k];
                    if b == b'&' {
                        j = k;
                        break;
                    }
                    if !(b.is_ascii_alphanumeric() || b == b'#') {
                        return false;
                    }
                }
                if bytes[j] != b'&' {
                    return false;
                }
            }
            b')' | b'<' | b'>' => return false,
            _ => {}
        }
    }
    false
}

/// Returns `true` when `pos` sits inside a CSS `@keyframes <name>` prelude or an
/// `animation` / `animation-name` declaration value, where `currentColor` is a `<custom-ident>`
/// animation name rather than a color keyword.
fn is_css_animation_name_context(bytes: &[u8], pos: usize) -> bool {
    let mut scan_pos = pos;
    if scan_pos > 0
        && matches!(bytes[scan_pos - 1], b'"' | b'\'')
        && bytes.get(pos + 12) == Some(&bytes[scan_pos - 1])
    {
        scan_pos -= 1;
    }
    let mut start = scan_pos;
    while start > 0 {
        let b = bytes[start - 1];
        if matches!(b, b';' | b'{' | b'}' | b'<' | b'>' | b'"' | b'\'') {
            break;
        }
        start -= 1;
    }
    let mut slice = &bytes[start..scan_pos];
    if slice.len() >= 8 && slice[..8].eq_ignore_ascii_case(b"![CDATA[") {
        slice = &slice[8..];
    }
    let mut s = 0usize;
    while s < slice.len() {
        while s < slice.len() && slice[s].is_ascii_whitespace() {
            s += 1;
        }
        if s + 1 < slice.len() && slice[s] == b'/' && slice[s + 1] == b'*' {
            s += 2;
            while s + 1 < slice.len() && !(slice[s] == b'*' && slice[s + 1] == b'/') {
                s += 1;
            }
            s = (s + 2).min(slice.len());
            continue;
        }
        break;
    }
    let prefix = &slice[s..];
    if let Some(colon) = prefix.iter().position(|&b| b == b':') {
        let mut prop_end = colon;
        while prop_end > 0 && prefix[prop_end - 1].is_ascii_whitespace() {
            prop_end -= 1;
        }
        let prop = &prefix[..prop_end];
        return prop.eq_ignore_ascii_case(b"animation")
            || prop.eq_ignore_ascii_case(b"animation-name")
            || prop.eq_ignore_ascii_case(b"-webkit-animation")
            || prop.eq_ignore_ascii_case(b"-webkit-animation-name");
    }
    // Check `@keyframes` / `@-webkit-keyframes` followed by ASCII whitespace and/or CSS comments.
    for kw in [&b"@keyframes"[..], &b"@-webkit-keyframes"[..]] {
        if prefix.len() > kw.len() && prefix[..kw.len()].eq_ignore_ascii_case(kw) {
            let mut k = kw.len();
            let mut saw_sep = false;
            while k < prefix.len() {
                if prefix[k].is_ascii_whitespace() {
                    saw_sep = true;
                    k += 1;
                } else if k + 1 < prefix.len() && prefix[k] == b'/' && prefix[k + 1] == b'*' {
                    saw_sep = true;
                    k += 2;
                    while k + 1 < prefix.len() && !(prefix[k] == b'*' && prefix[k + 1] == b'/') {
                        k += 1;
                    }
                    k = (k + 2).min(prefix.len());
                } else {
                    break;
                }
            }
            if saw_sep && k == prefix.len() {
                return true;
            }
        }
    }
    false
}

#[derive(Default)]
struct CurrentColorAttrSelectors {
    any_paint: bool,
    style_attr: bool,
    color_attr: bool,
    sheet_color_decl: bool,
}

fn find_next_style_open(lower: &str, from: usize) -> Option<(usize, usize)> {
    let bytes = lower.as_bytes();
    let mut i = from;
    while let Some(rel) = lower[i..].find('<') {
        let tag_start = i + rel;
        let next = tag_start + 1;
        if next >= bytes.len() {
            break;
        }
        if bytes[next] == b'!' || bytes[next] == b'?' || bytes[next] == b'/' {
            i = next;
            continue;
        }
        let mut name_end = next;
        while name_end < bytes.len()
            && !bytes[name_end].is_ascii_whitespace()
            && bytes[name_end] != b'>'
            && bytes[name_end] != b'/'
        {
            name_end += 1;
        }
        let full_name = &lower[next..name_end];
        let local = full_name.rsplit_once(':').map_or(full_name, |(_, l)| l);
        if local == "style" {
            let gt = lower[name_end..].find('>')?;
            let close_pos = name_end + gt;
            if close_pos > tag_start && bytes[close_pos - 1] == b'/' {
                i = close_pos + 1;
                continue;
            }
            return Some((tag_start, close_pos + 1));
        }
        i = name_end;
    }
    None
}

fn find_style_close(lower: &str, from: usize) -> Option<(usize, usize)> {
    let bytes = lower.as_bytes();
    let mut i = from;
    while let Some(rel) = lower[i..].find("</") {
        let close_start = i + rel;
        let mut name_start = close_start + 2;
        while name_start < bytes.len() && bytes[name_start].is_ascii_whitespace() {
            name_start += 1;
        }
        let mut name_end = name_start;
        while name_end < bytes.len()
            && !bytes[name_end].is_ascii_whitespace()
            && bytes[name_end] != b'>'
        {
            name_end += 1;
        }
        let full_name = &lower[name_start..name_end];
        let local = full_name.rsplit_once(':').map_or(full_name, |(_, l)| l);
        if local == "style" {
            let after = lower[name_end..].find('>').map_or(bytes.len(), |g| name_end + g + 1);
            return Some((close_start, after));
        }
        i = name_end;
    }
    None
}

/// Scans `<style>` blocks (including namespace-prefixed `<s:style>` and nested at-rules such as
/// `@media` / `@supports`) for attribute selectors targeting a paint/color/style attribute with
/// `currentColor` as well as stylesheet `color:` declarations.
fn style_current_color_attr_selectors(markup: &str, color: Rgb) -> CurrentColorAttrSelectors {
    let mut found = CurrentColorAttrSelectors::default();
    let hex_owned = color.hex();
    let hex = hex_owned.as_str();
    let lower = markup.to_ascii_lowercase();
    let mut pos = 0usize;
    while let Some((_, body_start)) = find_next_style_open(&lower, pos) {
        let Some((body_end, after_close)) = find_style_close(&lower, body_start) else {
            break;
        };
        let body_str = &lower[body_start..body_end];
        let body = body_str.as_bytes();
        let mut bracket_start: Option<usize> = None;
        let mut brace_depth = 0usize;
        let mut i = 0usize;
        while i < body.len() {
            if bracket_start.is_none()
                && i + 9 <= body.len()
                && &body[i..i + 9] == b"<![cdata["
            {
                i += 9;
                continue;
            }
            if bracket_start.is_none()
                && i + 3 <= body.len()
                && &body[i..i + 3] == b"]]>"
            {
                i += 3;
                continue;
            }
            if i + 1 < body.len() && body[i] == b'/' && body[i + 1] == b'*' {
                i += 2;
                while i + 1 < body.len() && !(body[i] == b'*' && body[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(body.len());
                continue;
            }
            if bracket_start.is_none() && (body[i] == b'"' || body[i] == b'\'') {
                let q = body[i];
                i += 1;
                while i < body.len() {
                    if body[i] == b'\\' && i + 1 < body.len() {
                        i += 2;
                        continue;
                    }
                    if body[i] == q {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                continue;
            }
            if brace_depth > 0
                && bracket_start.is_none()
                && !found.sheet_color_decl
                && i + 5 <= body.len()
                && &body[i..i + 5] == b"color"
            {
                let before_ok = i == 0
                    || matches!(body[i - 1], b'{' | b';' | b' ' | b'\t' | b'\r' | b'\n');
                if before_ok {
                    let mut c = i + 5;
                    while c < body.len() && body[c].is_ascii_whitespace() {
                        c += 1;
                    }
                    if c < body.len() && body[c] == b':' {
                        found.sheet_color_decl = true;
                    }
                }
            }
            match body[i] {
                b'{' => {
                    bracket_start = None;
                    brace_depth += 1;
                }
                b'}' => {
                    bracket_start = None;
                    brace_depth = brace_depth.saturating_sub(1);
                }
                b'[' if bracket_start.is_none() => bracket_start = Some(i + 1),
                b']' => {
                    if let Some(bs) = bracket_start.take() {
                        let inner = body_str[bs..i].trim();
                        let attr_name = inner
                            .split(|c: char| {
                                c.is_ascii_whitespace()
                                    || matches!(c, '=' | '~' | '|' | '^' | '$' | '*')
                            })
                            .next()
                            .unwrap_or("");
                        if attr_name == "style" {
                            found.style_attr = true;
                        } else if attr_name == "color" {
                            found.color_attr = true;
                        }
                        let is_paint_attr = matches!(
                            attr_name,
                            "fill"
                                | "stroke"
                                | "color"
                                | "stop-color"
                                | "flood-color"
                                | "lighting-color"
                                | "style"
                        );
                        if is_paint_attr
                            && attr_selector_could_match_current_color(attr_name, inner, hex)
                        {
                            found.any_paint = true;
                        }
                    }
                }
                _ => {}
            }
            i += 1;
        }
        pos = after_close;
    }
    found
}

fn attr_selector_could_match_current_color(attr_name: &str, inner_lower: &str, hex: &str) -> bool {
    if inner_lower.contains("currentcolor") {
        return true;
    }
    let Some(eq_idx) = inner_lower.find('=') else {
        return false;
    };
    let op_byte = inner_lower.as_bytes().get(eq_idx.wrapping_sub(1)).copied();
    let rhs = inner_lower[eq_idx + 1..].trim();
    let val = if let Some(rest) = rhs.strip_prefix('"') {
        rest.split('"').next().unwrap_or("")
    } else if let Some(rest) = rhs.strip_prefix('\'') {
        rest.split('\'').next().unwrap_or("")
    } else {
        rhs.split_whitespace().next().unwrap_or("")
    };
    if val.is_empty() {
        return false;
    }
    if attr_name == "style" && (val.contains('#') || val.contains("currentcolor")) {
        return true;
    }
    match op_byte {
        Some(b'^') => "currentcolor".starts_with(val) || hex.starts_with(val),
        Some(b'$') => "currentcolor".ends_with(val) || hex.ends_with(val),
        Some(b'*') => "currentcolor".contains(val) || hex.contains(val),
        Some(b'~') | Some(b'|') => val == "currentcolor" || val == hex,
        Some(_) => val == "currentcolor" || val == hex,
        None => false,
    }
}

/// Injects `color="#rrggbb"` onto the root `<svg ...>` open tag without breaking attribute
/// selectors targeting `style` or `color`.
fn inject_root_color_attr_fast(
    markup: &str,
    color: Rgb,
    avoid_style_attr: bool,
    avoid_color_attr: bool,
    prefer_style_attr: bool,
) -> Option<String> {
    let bytes = markup.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let rel = markup[i..].find('<')?;
        let pos = i + rel;
        if markup[pos..].starts_with("<!--") {
            i = markup[pos + 4..].find("-->").map_or(bytes.len(), |p| pos + 4 + p + 3);
            continue;
        }
        if markup[pos..].starts_with("<?") {
            i = markup[pos + 2..].find("?>").map_or(bytes.len(), |p| pos + 2 + p + 2);
            continue;
        }
        if markup[pos..].starts_with("<!") {
            i = markup[pos + 2..].find('>').map_or(bytes.len(), |p| pos + 2 + p + 1);
            continue;
        }
        let mut end = pos + 1;
        let mut quote: Option<u8> = None;
        while end < bytes.len() {
            let b = bytes[end];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                quote = Some(b);
            } else if b == b'>' {
                break;
            }
            end += 1;
        }
        if end >= bytes.len() {
            return None;
        }
        let tag = &markup[pos + 1..end];
        let name_end = tag
            .find(|c: char| c.is_ascii_whitespace() || c == '/')
            .unwrap_or(tag.len());
        let name = &tag[..name_end];
        let local = name.rsplit(':').next().unwrap_or(name);
        if !local.eq_ignore_ascii_case("svg") {
            return None;
        }
        let body_end = if tag.ends_with('/') {
            tag.len().saturating_sub(1)
        } else {
            tag.len()
        };
        let tbytes = tag.as_bytes();
        let mut a = name_end;
        let mut color_val_range: Option<(usize, usize)> = None;
        let mut style_val_range: Option<(usize, usize)> = None;
        while a < body_end {
            while a < body_end && tbytes[a].is_ascii_whitespace() {
                a += 1;
            }
            if a >= body_end {
                break;
            }
            let attr_start = a;
            while a < body_end && !tbytes[a].is_ascii_whitespace() && tbytes[a] != b'=' {
                a += 1;
            }
            let attr_name = &tag[attr_start..a];
            if a == attr_start {
                a += 1;
                continue;
            }
            while a < body_end && tbytes[a].is_ascii_whitespace() {
                a += 1;
            }
            if a >= body_end || tbytes[a] != b'=' {
                continue;
            }
            a += 1;
            while a < body_end && tbytes[a].is_ascii_whitespace() {
                a += 1;
            }
            if a >= body_end {
                break;
            }
            let (vs, ve, next_a) = if tbytes[a] == b'"' || tbytes[a] == b'\'' {
                let q = tbytes[a];
                let s = a + 1;
                let mut e = s;
                while e < body_end && tbytes[e] != q {
                    e += 1;
                }
                (s, e, (e + 1).min(body_end))
            } else {
                let s = a;
                let mut e = s;
                while e < body_end && !tbytes[e].is_ascii_whitespace() {
                    e += 1;
                }
                (s, e, e)
            };
            if attr_name.eq_ignore_ascii_case("color") {
                color_val_range = Some((pos + 1 + vs, pos + 1 + ve));
            } else if attr_name.eq_ignore_ascii_case("style") {
                style_val_range = Some((pos + 1 + vs, pos + 1 + ve));
            }
            a = next_a;
        }
        let hex = color.hex();
        let style_declares_color = style_val_range.is_some_and(|(ss, se)| {
            markup[ss..se].split(';').any(|decl| {
                decl.split_once(':')
                    .is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case("color"))
            })
        });
        if let Some((ss, se)) = style_val_range {
            if !avoid_style_attr {
                let st_val = &markup[ss..se];
                let has_important_color = st_val.split(';').any(|decl| {
                    decl.split_once(':').is_some_and(|(k, v)| {
                        k.trim().eq_ignore_ascii_case("color")
                            && v.to_ascii_lowercase().contains("!important")
                    })
                });
                if has_important_color {
                    // Root inline `color: ... !important` cannot be overridden cleanly without
                    // breaking `[attr=currentColor]` selectors; preserve markup intact.
                    return Some(markup.to_owned());
                }
                let mut out = String::with_capacity(markup.len() + 20);
                out.push_str(&markup[..se]);
                if !st_val.trim_end().is_empty() && !st_val.trim_end().ends_with(';') {
                    out.push(';');
                }
                out.push_str("color:");
                out.push_str(&hex);
                out.push_str(&markup[se..]);
                return Some(out);
            }
            if style_declares_color || avoid_color_attr {
                return Some(markup.to_owned());
            }
        }
        if avoid_color_attr || (prefer_style_attr && !avoid_style_attr) {
            if avoid_style_attr || (avoid_color_attr && color_val_range.is_some()) {
                return Some(markup.to_owned());
            }
            let insert_at = if markup[pos..=end].ends_with("/>") {
                end - 1
            } else {
                end
            };
            let mut out = String::with_capacity(markup.len() + 24);
            out.push_str(&markup[..insert_at]);
            out.push_str(" style=\"color:");
            out.push_str(&hex);
            out.push('"');
            out.push_str(&markup[insert_at..]);
            return Some(out);
        }
        if let Some((cs, ce)) = color_val_range {
            let mut out = String::with_capacity(markup.len() + 8);
            out.push_str(&markup[..cs]);
            out.push_str(&hex);
            out.push_str(&markup[ce..]);
            return Some(out);
        }
        let insert_at = if markup[pos..=end].ends_with("/>") {
            end - 1
        } else {
            end
        };
        let mut out = String::with_capacity(markup.len() + 16);
        out.push_str(&markup[..insert_at]);
        out.push_str(" color=\"");
        out.push_str(&hex);
        out.push('"');
        out.push_str(&markup[insert_at..]);
        return Some(out);
    }
    None
}

fn nearest_baked_frame(
    frames: &[(u32, String)],
    anim: Option<IrAnimHeader>,
    time_ms: u32,
) -> &str {
    let t = u64::from(time_ms);
    let (slice, query, wrap_period) = match anim {
        Some(header) => match header.spec.mode {
            PlaybackMode::Loop { duration_ms } => {
                let dur = u64::from(secs_to_ms_round(f64::from(duration_ms) / 1000.0)).max(1);
                let offset = u64::from(header.loop_steady_offset_ms);
                let rem = if t >= offset {
                    (t - offset) % dur
                } else {
                    (dur - ((offset - t) % dur)) % dur
                };
                (frames, offset + rem, Some(dur))
            }
            PlaybackMode::IntroLoop {
                intro_ms,
                loop_ms,
                intro_frames,
            } => {
                let intro_dur = u64::from(secs_to_ms_round(f64::from(intro_ms) / 1000.0)).max(1);
                let intro_n = intro_frames.clamp(1, frames.len().saturating_sub(1).max(1));
                let base = u64::from(header.loop_steady_offset_ms).max(intro_dur);
                if t < intro_dur || intro_n >= frames.len() {
                    (&frames[..intro_n.min(frames.len())], t, None)
                } else if t < base {
                    (frames, t, None)
                } else {
                    let loop_dur =
                        u64::from(secs_to_ms_round(f64::from(loop_ms) / 1000.0)).max(1);
                    let rem = (t - base) % loop_dur;
                    (&frames[intro_n..], base + rem, Some(loop_dur))
                }
            }
            _ => (frames, t, None),
        },
        None => (frames, t, None),
    };

    let mut best_idx = 0usize;
    let mut best_dist = u64::MAX;
    for (i, (ft, _)) in slice.iter().enumerate() {
        let mut d = u64::from(*ft).abs_diff(query);
        if let Some(period) = wrap_period {
            let wrap_d = period.abs_diff(d);
            if wrap_d < d {
                d = wrap_d;
            }
        }
        if d < best_dist {
            best_dist = d;
            best_idx = i;
        }
    }
    slice[best_idx].1.as_str()
}

fn format_evaluated_svg(
    asset: &CompiledAsset,
    eval: &EvaluatedScene<'_>,
    color: Option<Rgb>,
    stroke_override: Option<f32>,
) -> String {
    let scene = eval.scene;
    let [vx, vy, vw, vh] = eval.view_box;
    let mut out = String::with_capacity(256 + eval.nodes.len() * 64);
    out.push_str(r#"<svg xmlns="http://www.w3.org/2000/svg""#);
    if let Some(w) = asset.width {
        out.push_str(r#" width=""#);
        push_num(&mut out, w);
        out.push('"');
    }
    if let Some(h) = asset.height {
        out.push_str(r#" height=""#);
        push_num(&mut out, h);
        out.push('"');
    }
    out.push_str(r#" viewBox=""#);
    push_num(&mut out, vx);
    out.push(' ');
    push_num(&mut out, vy);
    out.push(' ');
    push_num(&mut out, vw);
    out.push(' ');
    push_num(&mut out, vh);
    out.push_str(r#"">"#);

    if !scene.gradients.is_empty() || !scene.clip_paths.is_empty() || !scene.masks.is_empty() {
        out.push_str("<defs>");
        for (i, g) in scene.gradients.iter().enumerate() {
            match g.kind {
                IrGradientKind::Linear { x1, y1, x2, y2 } => {
                    let _ = write!(out, r#"<linearGradient id="g{i}""#);
                    write_attr_num(&mut out, "x1", x1);
                    write_attr_num(&mut out, "y1", y1);
                    write_attr_num(&mut out, "x2", x2);
                    write_attr_num(&mut out, "y2", y2);
                }
                IrGradientKind::Radial { cx, cy, r, fx, fy } => {
                    let _ = write!(out, r#"<radialGradient id="g{i}""#);
                    write_attr_num(&mut out, "cx", cx);
                    write_attr_num(&mut out, "cy", cy);
                    write_attr_num(&mut out, "r", r);
                    write_attr_num(&mut out, "fx", fx);
                    write_attr_num(&mut out, "fy", fy);
                }
            }
            if g.user_space_on_use {
                out.push_str(r#" gradientUnits="userSpaceOnUse""#);
            }
            match g.spread {
                IrSpreadMethod::Pad => {}
                IrSpreadMethod::Reflect => out.push_str(r#" spreadMethod="reflect""#),
                IrSpreadMethod::Repeat => out.push_str(r#" spreadMethod="repeat""#),
            }
            if g.transform != IDENTITY_TRANSFORM {
                out.push_str(r#" gradientTransform=""#);
                push_matrix(&mut out, g.transform);
                out.push('"');
            }
            out.push('>');
            for st in &g.stops {
                out.push_str(r#"<stop offset=""#);
                push_num(&mut out, st.offset);
                out.push_str(r#"" stop-color=""#);
                let (hex, a) = format_ir_color(st.color, color);
                out.push_str(&hex);
                out.push('"');
                let eff_op = st.opacity * a;
                if fabsf(eff_op - 1.0) > 1e-4 {
                    out.push_str(r#" stop-opacity=""#);
                    push_num(&mut out, eff_op);
                    out.push('"');
                }
                out.push_str("/>");
            }
            match g.kind {
                IrGradientKind::Linear { .. } => out.push_str("</linearGradient>"),
                IrGradientKind::Radial { .. } => out.push_str("</radialGradient>"),
            }
        }

        for (i, cp) in scene.clip_paths.iter().enumerate() {
            let _ = write!(out, r#"<clipPath id="c{i}""#);
            if !cp.user_space_on_use {
                out.push_str(r#" clipPathUnits="objectBoundingBox""#);
            }
            if cp.transform != IDENTITY_TRANSFORM {
                out.push_str(r#" transform=""#);
                push_matrix(&mut out, cp.transform);
                out.push('"');
            }
            out.push('>');
            for item in &cp.items {
                emit_geom_open(&mut out, &item.geom);
                if item.even_odd {
                    out.push_str(r#" clip-rule="evenodd""#);
                }
                if item.transform != IDENTITY_TRANSFORM {
                    out.push_str(r#" transform=""#);
                    push_matrix(&mut out, item.transform);
                    out.push('"');
                }
                out.push_str("/>");
            }
            out.push_str("</clipPath>");
        }

        let mut scene_user_bounds: Option<[f32; 4]> = None;
        for (i, m) in scene.masks.iter().enumerate() {
            let mut inverted_user_bounds: Option<[f32; 4]> = None;
            if m.inverted {
                let [fx, fy, fw, fh] = if !m.content_units_user_space {
                    if !m.mask_units_user_space {
                        m.bounds.unwrap_or([-0.1, -0.1, 1.2, 1.2])
                    } else {
                        // `maskUnits="userSpaceOnUse"` with `maskContentUnits="objectBoundingBox"`:
                        // project the user-space mask bounds into each target's OBB coordinates so
                        // thick strokes extending past `[0, 1]` are not clipped by the invert filter.
                        let [ux, uy, uw, uh] = m.bounds.unwrap_or([vx, vy, vw, vh]);
                        let mut ox0 = -0.1f32;
                        let mut oy0 = -0.1f32;
                        let mut ox1 = 1.1f32;
                        let mut oy1 = 1.1f32;
                        for node in eval.nodes.iter() {
                            let (node_mid, bbox) = match node {
                                IrNode::Shape(s) => {
                                    (s.mask_id, crate::engine::ir_geom_tight_bounds(&s.geom))
                                }
                                IrNode::Group(g) => (
                                    g.mask_id,
                                    crate::engine::eval_range_device_bounds(
                                        eval,
                                        g.children.clone(),
                                        IDENTITY_TRANSFORM,
                                        None,
                                        0,
                                    ),
                                ),
                            };
                            if node_mid == Some(i as u16)
                                && let Some([bx0, by0, bx1, by1]) = bbox
                            {
                                let bw = bx1 - bx0;
                                let bh = by1 - by0;
                                if bw > 1e-4 && bh > 1e-4 {
                                    ox0 = ox0.min((ux - bx0) / bw);
                                    oy0 = oy0.min((uy - by0) / bh);
                                    ox1 = ox1.max((ux + uw - bx0) / bw);
                                    oy1 = oy1.max((uy + uh - by0) / bh);
                                }
                            }
                        }
                        [ox0, oy0, (ox1 - ox0).max(1.2), (oy1 - oy0).max(1.2)]
                    }
                } else if let Some(b) = m.bounds.filter(|_| m.mask_units_user_space) {
                    b
                } else {
                    let [sx, sy, sw, sh] = *scene_user_bounds.get_or_insert_with(|| {
                        let mut x0 = vx;
                        let mut y0 = vy;
                        let mut x1 = vx + vw;
                        let mut y1 = vy + vh;
                        if let Some([bx0, by0, bx1, by1]) = crate::engine::eval_range_device_bounds(
                            eval,
                            scene.root_children.clone(),
                            IDENTITY_TRANSFORM,
                            stroke_override,
                            0,
                        ) {
                            x0 = x0.min(bx0);
                            y0 = y0.min(by0);
                            x1 = x1.max(bx1);
                            y1 = y1.max(by1);
                        }
                        let pad_x = ((x1 - x0) * 0.25).max(1.0);
                        let pad_y = ((y1 - y0) * 0.25).max(1.0);
                        [
                            x0 - pad_x,
                            y0 - pad_y,
                            (x1 - x0) + 2.0 * pad_x,
                            (y1 - y0) + 2.0 * pad_y,
                        ]
                    });
                    // `filterUnits="userSpaceOnUse"` inside a mask executes in each masked
                    // target's local coordinate system (before the target's own transform),
                    // so include referencing targets' local bounds and mask children bounds.
                    let mut x0 = sx;
                    let mut y0 = sy;
                    let mut x1 = sx + sw;
                    let mut y1 = sy + sh;
                    let mut expanded = false;
                    for node in eval.nodes.iter() {
                        let (node_mid, bbox) = match node {
                            IrNode::Shape(s) => {
                                let b = crate::engine::ir_geom_tight_bounds(&s.geom).map(
                                    |[bx0, by0, bx1, by1]| {
                                        let half_sw = if matches!(s.stroke, IrPaint::None) {
                                            0.0
                                        } else {
                                            stroke_override.unwrap_or(s.stroke_width).max(0.0) * 0.5
                                        };
                                        [bx0 - half_sw, by0 - half_sw, bx1 + half_sw, by1 + half_sw]
                                    },
                                );
                                (s.mask_id, b)
                            }
                            IrNode::Group(g) => (
                                g.mask_id,
                                crate::engine::eval_range_device_bounds(
                                    eval,
                                    g.children.clone(),
                                    IDENTITY_TRANSFORM,
                                    stroke_override,
                                    0,
                                ),
                            ),
                        };
                        if node_mid == Some(i as u16)
                            && let Some([bx0, by0, bx1, by1]) = bbox
                        {
                            x0 = x0.min(bx0);
                            y0 = y0.min(by0);
                            x1 = x1.max(bx1);
                            y1 = y1.max(by1);
                            expanded = true;
                        }
                    }
                    if let Some([bx0, by0, bx1, by1]) = crate::engine::eval_range_device_bounds(
                        eval,
                        m.children.clone(),
                        IDENTITY_TRANSFORM,
                        stroke_override,
                        0,
                    ) {
                        x0 = x0.min(bx0);
                        y0 = y0.min(by0);
                        x1 = x1.max(bx1);
                        y1 = y1.max(by1);
                        expanded = true;
                    }
                    if expanded {
                        let pad_x = ((x1 - x0) * 0.1).max(1.0);
                        let pad_y = ((y1 - y0) * 0.1).max(1.0);
                        [
                            x0 - pad_x,
                            y0 - pad_y,
                            (x1 - x0) + 2.0 * pad_x,
                            (y1 - y0) + 2.0 * pad_y,
                        ]
                    } else {
                        [sx, sy, sw, sh]
                    }
                };
                if m.content_units_user_space {
                    inverted_user_bounds = Some([fx, fy, fw, fh]);
                }
                let _ = write!(out, r#"<filter id="mi{i}" filterUnits="userSpaceOnUse""#);
                write_attr_num(&mut out, "x", fx);
                write_attr_num(&mut out, "y", fy);
                write_attr_num(&mut out, "width", fw);
                write_attr_num(&mut out, "height", fh);
                out.push_str(r#" color-interpolation-filters="sRGB">"#);
                if m.alpha_mask {
                    out.push_str(
                        r#"<feColorMatrix type="matrix" values="0 0 0 0 1 0 0 0 0 1 0 0 0 0 1 0 0 0 -1 1"/>"#,
                    );
                } else {
                    out.push_str(
                        r##"<feFlood flood-color="#000" flood-opacity="1" result="bg"/><feComposite in="SourceGraphic" in2="bg" operator="over" result="comp"/><feColorMatrix in="comp" type="matrix" values="-0.2126 -0.7152 -0.0722 0 1 -0.2126 -0.7152 -0.0722 0 1 -0.2126 -0.7152 -0.0722 0 1 0 0 0 0 1"/>"##,
                    );
                }
                out.push_str("</filter>");
            }
            let _ = write!(out, r#"<mask id="m{i}""#);
            if m.alpha_mask {
                out.push_str(r#" mask-type="alpha" style="mask-type:alpha""#);
            }
            if m.mask_units_user_space {
                out.push_str(r#" maskUnits="userSpaceOnUse""#);
            }
            if !m.content_units_user_space {
                out.push_str(r#" maskContentUnits="objectBoundingBox""#);
            }
            if let Some([mx, my, mw, mh]) = m.bounds {
                write_attr_num(&mut out, "x", mx);
                write_attr_num(&mut out, "y", my);
                write_attr_num(&mut out, "width", mw);
                write_attr_num(&mut out, "height", mh);
            } else if m.mask_units_user_space {
                // `IrMask::bounds == None` is unbounded in `vecanim`, whereas omitting
                // `x/y/width/height` on `maskUnits="userSpaceOnUse"` in SVG clips to
                // `[-10%, -10%, 120%, 120%]` of the viewport (chopping off negative local
                // coordinates inside transformed Lottie groups). Emit explicit bounds
                // covering both the viewBox and the mask's own local geometry.
                let mut x0 = vx;
                let mut y0 = vy;
                let mut x1 = vx + vw;
                let mut y1 = vy + vh;
                if let Some([mx0, my0, mx1, my1]) = crate::engine::eval_range_device_bounds(
                    eval,
                    m.children.clone(),
                    IDENTITY_TRANSFORM,
                    stroke_override,
                    0,
                ) && mx0.is_finite()
                    && my0.is_finite()
                    && mx1.is_finite()
                    && my1.is_finite()
                {
                    x0 = x0.min(mx0);
                    y0 = y0.min(my0);
                    x1 = x1.max(mx1);
                    y1 = y1.max(my1);
                }
                if m.inverted {
                    let sb = *scene_user_bounds.get_or_insert_with(|| {
                        let [mut sx0, mut sy0, mut sx1, mut sy1] = [vx, vy, vx + vw, vy + vh];
                        if let Some([bx0, by0, bx1, by1]) = crate::engine::eval_range_device_bounds(
                            eval,
                            scene.root_children.clone(),
                            IDENTITY_TRANSFORM,
                            stroke_override,
                            0,
                        ) && bx0.is_finite()
                            && by0.is_finite()
                            && bx1.is_finite()
                            && by1.is_finite()
                        {
                            sx0 = sx0.min(bx0);
                            sy0 = sy0.min(by0);
                            sx1 = sx1.max(bx1);
                            sy1 = sy1.max(by1);
                        }
                        [sx0, sy0, sx1 - sx0, sy1 - sy0]
                    });
                    x0 = x0.min(sb[0]);
                    y0 = y0.min(sb[1]);
                    x1 = x1.max(sb[0] + sb[2]);
                    y1 = y1.max(sb[1] + sb[3]);
                    if let Some([fx, fy, fw, fh]) = inverted_user_bounds {
                        x0 = x0.min(fx);
                        y0 = y0.min(fy);
                        x1 = x1.max(fx + fw);
                        y1 = y1.max(fy + fh);
                    }
                }
                let pad = (x1 - x0).max(y1 - y0).max(1.0) * 0.05 + 2.0;
                write_attr_num(&mut out, "x", x0 - pad);
                write_attr_num(&mut out, "y", y0 - pad);
                write_attr_num(&mut out, "width", (x1 - x0) + 2.0 * pad);
                write_attr_num(&mut out, "height", (y1 - y0) + 2.0 * pad);
            }
            out.push('>');
            if m.inverted {
                let _ = write!(out, r#"<g filter="url(#mi{i})">"#);
                emit_node_range(&mut out, eval, m.children.clone(), color, stroke_override, 0);
                out.push_str("</g>");
            } else {
                emit_node_range(&mut out, eval, m.children.clone(), color, stroke_override, 0);
            }
            out.push_str("</mask>");
        }

        out.push_str("</defs>");
    }

    emit_node_range(
        &mut out,
        eval,
        scene.root_children.clone(),
        color,
        stroke_override,
        0,
    );
    out.push_str("</svg>");
    out
}

fn emit_node_range(
    out: &mut String,
    eval: &EvaluatedScene<'_>,
    range: Range<u32>,
    color: Option<Rgb>,
    stroke_override: Option<f32>,
    depth: u8,
) {
    if depth > MAX_TREE_DEPTH.saturating_mul(2) {
        return;
    }
    let start = range.start as usize;
    let end = (range.end as usize).min(eval.nodes.len());
    for idx in start..end {
        match &eval.nodes[idx] {
            IrNode::Group(g) => {
                if !g.visible {
                    continue;
                }
                out.push_str("<g");
                if g.transform != IDENTITY_TRANSFORM {
                    out.push_str(r#" transform=""#);
                    push_matrix(out, g.transform);
                    out.push('"');
                }
                if fabsf(g.opacity - 1.0) > 1e-4 {
                    out.push_str(r#" opacity=""#);
                    push_num(out, g.opacity);
                    out.push('"');
                }
                if let Some(cid) = g.clip_id {
                    let _ = write!(out, r#" clip-path="url(#c{cid})""#);
                }
                if let Some(mid) = g.mask_id {
                    let _ = write!(out, r#" mask="url(#m{mid})""#);
                }
                out.push('>');
                emit_node_range(out, eval, g.children.clone(), color, stroke_override, depth + 1);
                out.push_str("</g>");
            }
            IrNode::Shape(s) => {
                if !s.visible {
                    continue;
                }
                emit_geom_open(out, &s.geom);
                match s.fill {
                    IrPaint::None => out.push_str(r#" fill="none""#),
                    IrPaint::Solid(c) => {
                        let (val, a) = format_ir_color(c, color);
                        out.push_str(r#" fill=""#);
                        out.push_str(&val);
                        out.push('"');
                        let eff_op = s.fill_opacity * a;
                        if fabsf(eff_op - 1.0) > 1e-4 {
                            out.push_str(r#" fill-opacity=""#);
                            push_num(out, eff_op);
                            out.push('"');
                        }
                    }
                    IrPaint::Gradient(id) => {
                        let _ = write!(out, r#" fill="url(#g{id})""#);
                        if fabsf(s.fill_opacity - 1.0) > 1e-4 {
                            out.push_str(r#" fill-opacity=""#);
                            push_num(out, s.fill_opacity);
                            out.push('"');
                        }
                    }
                }
                if s.fill_rule_evenodd {
                    out.push_str(r#" fill-rule="evenodd""#);
                }
                if !matches!(s.stroke, IrPaint::None) {
                    match s.stroke {
                        IrPaint::Solid(c) => {
                            let (val, a) = format_ir_color(c, color);
                            out.push_str(r#" stroke=""#);
                            out.push_str(&val);
                            out.push('"');
                            let eff_op = s.stroke_opacity * a;
                            if fabsf(eff_op - 1.0) > 1e-4 {
                                out.push_str(r#" stroke-opacity=""#);
                                push_num(out, eff_op);
                                out.push('"');
                            }
                        }
                        IrPaint::Gradient(id) => {
                            let _ = write!(out, r#" stroke="url(#g{id})""#);
                            if fabsf(s.stroke_opacity - 1.0) > 1e-4 {
                                out.push_str(r#" stroke-opacity=""#);
                                push_num(out, s.stroke_opacity);
                                out.push('"');
                            }
                        }
                        IrPaint::None => {}
                    }
                    let sw = stroke_override.unwrap_or(s.stroke_width);
                    out.push_str(r#" stroke-width=""#);
                    push_num(out, sw);
                    out.push('"');
                    match s.stroke_linecap {
                        IrLineCap::Butt => {}
                        IrLineCap::Round => out.push_str(r#" stroke-linecap="round""#),
                        IrLineCap::Square => out.push_str(r#" stroke-linecap="square""#),
                    }
                    match s.stroke_linejoin {
                        IrLineJoin::Miter => {}
                        IrLineJoin::Round => out.push_str(r#" stroke-linejoin="round""#),
                        IrLineJoin::Bevel => out.push_str(r#" stroke-linejoin="bevel""#),
                    }
                    if s.stroke_miterlimit != 4.0 {
                        out.push_str(r#" stroke-miterlimit=""#);
                        push_num(out, s.stroke_miterlimit);
                        out.push('"');
                    }
                    if !s.stroke_dasharray.is_empty() {
                        out.push_str(r#" stroke-dasharray=""#);
                        for (i, d) in s.stroke_dasharray.iter().enumerate() {
                            if i > 0 {
                                out.push(' ');
                            }
                            push_num(out, *d);
                        }
                        out.push('"');
                    }
                    if s.stroke_dashoffset != 0.0 {
                        out.push_str(r#" stroke-dashoffset=""#);
                        push_num(out, s.stroke_dashoffset);
                        out.push('"');
                    }
                }
                if s.paint_order_stroke_first {
                    out.push_str(r#" paint-order="stroke fill""#);
                }
                if s.transform != IDENTITY_TRANSFORM {
                    out.push_str(r#" transform=""#);
                    push_matrix(out, s.transform);
                    out.push('"');
                }
                if fabsf(s.opacity - 1.0) > 1e-4 {
                    out.push_str(r#" opacity=""#);
                    push_num(out, s.opacity);
                    out.push('"');
                }
                if let Some(cid) = s.clip_id {
                    let _ = write!(out, r#" clip-path="url(#c{cid})""#);
                }
                if let Some(mid) = s.mask_id {
                    let _ = write!(out, r#" mask="url(#m{mid})""#);
                }
                out.push_str("/>");
            }
        }
    }
}

fn emit_geom_open(out: &mut String, geom: &IrGeom) {
    match geom {
        IrGeom::Path(cmds) => {
            out.push_str(r#"<path d=""#);
            for (i, cmd) in cmds.iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                match *cmd {
                    IrPathCmd::MoveTo(x, y) => {
                        out.push('M');
                        push_num(out, x);
                        out.push(' ');
                        push_num(out, y);
                    }
                    IrPathCmd::LineTo(x, y) => {
                        out.push('L');
                        push_num(out, x);
                        out.push(' ');
                        push_num(out, y);
                    }
                    IrPathCmd::QuadTo(x1, y1, x, y) => {
                        out.push('Q');
                        push_num(out, x1);
                        out.push(' ');
                        push_num(out, y1);
                        out.push(' ');
                        push_num(out, x);
                        out.push(' ');
                        push_num(out, y);
                    }
                    IrPathCmd::CubicTo(x1, y1, x2, y2, x, y) => {
                        out.push('C');
                        push_num(out, x1);
                        out.push(' ');
                        push_num(out, y1);
                        out.push(' ');
                        push_num(out, x2);
                        out.push(' ');
                        push_num(out, y2);
                        out.push(' ');
                        push_num(out, x);
                        out.push(' ');
                        push_num(out, y);
                    }
                    IrPathCmd::Close => out.push('Z'),
                }
            }
            out.push('"');
        }
        IrGeom::Rect { x, y, w, h, rx, ry } => {
            out.push_str("<rect");
            if *x != 0.0 {
                write_attr_num(out, "x", *x);
            }
            if *y != 0.0 {
                write_attr_num(out, "y", *y);
            }
            write_attr_num(out, "width", *w);
            write_attr_num(out, "height", *h);
            if *rx > 0.0 && *ry > 0.0 {
                write_attr_num(out, "rx", *rx);
                if *rx != *ry {
                    write_attr_num(out, "ry", *ry);
                }
            }
        }
        IrGeom::Circle { cx, cy, r } => {
            out.push_str("<circle");
            write_attr_num(out, "cx", *cx);
            write_attr_num(out, "cy", *cy);
            write_attr_num(out, "r", *r);
        }
        IrGeom::Ellipse { cx, cy, rx, ry } => {
            out.push_str("<ellipse");
            write_attr_num(out, "cx", *cx);
            write_attr_num(out, "cy", *cy);
            write_attr_num(out, "rx", *rx);
            write_attr_num(out, "ry", *ry);
        }
        IrGeom::Line { x1, y1, x2, y2 } => {
            out.push_str("<line");
            write_attr_num(out, "x1", *x1);
            write_attr_num(out, "y1", *y1);
            write_attr_num(out, "x2", *x2);
            write_attr_num(out, "y2", *y2);
        }
    }
}

fn write_attr_num(out: &mut String, name: &str, val: f32) {
    out.push(' ');
    out.push_str(name);
    out.push_str(r#"=""#);
    push_num(out, val);
    out.push('"');
}

fn format_ir_color(c: IrColor, current_override: Option<Rgb>) -> (String, f32) {
    match c {
        IrColor::CurrentColor => match current_override {
            Some(rgb) => (rgb.hex(), 1.0),
            None => ("currentColor".to_owned(), 1.0),
        },
        IrColor::Rgba(v) => {
            let [r, g, b, a] = IrColor::Rgba(v).resolve([0; 4]);
            (Rgb::new(r, g, b).hex(), f32::from(a) / 255.0)
        }
    }
}

fn push_matrix(out: &mut String, m: [f32; 6]) {
    out.push_str("matrix(");
    for (i, v) in m.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        push_num(out, *v);
    }
    out.push(')');
}

fn push_num(out: &mut String, v: f32) {
    if !v.is_finite() || v == 0.0 {
        out.push('0');
        return;
    }
    let _ = write!(out, "{v}");
}
